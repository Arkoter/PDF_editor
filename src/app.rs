use crate::engine::{self, EditOutcome, PageGeom, TextRun};
use crate::render::{self, Kind, Message, Region, Renderer, Request};
use egui_phosphor::regular as icons;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Key, Margin,
    Modifiers, Pos2, Rect, RichText, ScrollArea, Sense, Shadow, Stroke, TextEdit, TextureHandle,
    TextureOptions, Ui, Vec2, pos2, vec2,
};
use lopdf::{Document, ObjectId};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const ACCENT: Color32 = Color32::from_rgb(99, 102, 241);
const DANGER: Color32 = Color32::from_rgb(225, 72, 72);
const SUCCESS: Color32 = Color32::from_rgb(34, 160, 107);
const PAGE_GAP: f32 = 36.0;
const MARGIN: f32 = 32.0;
const THUMB_W: f32 = 112.0;
const MAX_UNDO: usize = 40;
/// Above this size a page is rendered at a lower resolution, and only the
/// visible part is rendered at full resolution (see `Kind::Detail`).
const MAX_PAGE_PIXELS: f32 = 6_000_000.0;
const MAX_PAGE_SIDE: f32 = 4096.0;
/// Wait for the zoom to stop changing before rendering at the new scale.
const ZOOM_SETTLE: f64 = 0.15;

struct PageTex {
    tex: TextureHandle,
    generation: u64,
    scale: f32,
    /// Position and size of the image in pixels at `scale`, within the page.
    origin: [u32; 2],
    size: [usize; 2],
}

impl PageTex {
    /// Draw the texture over the page displayed in `page_rect` at `zoom`.
    fn paint(&self, painter: &egui::Painter, page_rect: Rect, zoom: f32) {
        let k = zoom / self.scale; // points per texel
        let min = page_rect.min + vec2(self.origin[0] as f32, self.origin[1] as f32) * k;
        let rect = Rect::from_min_size(min, vec2(self.size[0] as f32, self.size[1] as f32) * k);
        painter.image(self.tex.id(), rect, unit_uv(), Color32::WHITE);
    }
}

/// A page edited by an undoable operation (`None`: possibly all of them).
type UndoEntry = (Document, Option<usize>);

struct OpenDoc {
    path: Option<PathBuf>,
    name: String,
    doc: Document,
    page_ids: Vec<ObjectId>,
    geoms: Vec<PageGeom>,
    runs: Vec<Vec<TextRun>>,
    generation: u64,
    pages: Vec<Option<PageTex>>,
    thumbs: Vec<Option<PageTex>>,
    details: Vec<Option<PageTex>>,
    detail_pending: Vec<Option<(u64, f32, Region)>>,
    requested: HashSet<(usize, Kind, u64, u32)>,
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
    dirty: bool,
}

impl OpenDoc {
    fn page_count(&self) -> usize {
        self.page_ids.len()
    }
}

struct Editing {
    page: usize,
    op_index: usize,
    text: String,
    original: String,
    request_focus: bool,
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Texts,
    Search,
}

enum Pending {
    Open(Option<PathBuf>),
    Close,
}

enum Action {
    StartEdit { page: usize, op_index: usize },
    ApplyEdit { page: usize, op_index: usize, text: String },
    CancelEdit,
    GoToPage(usize),
    GoToRun { page: usize, op_index: usize },
}

struct Toast {
    text: String,
    error: bool,
    until: f64,
}

pub struct PdfEditorApp {
    renderer: Renderer,
    doc: Option<OpenDoc>,
    next_generation: u64,
    zoom: f32,
    /// Zoom of the last frame, and when it last changed.
    last_zoom: f32,
    zoom_changed_at: f64,
    show_boxes: bool,
    /// Width the toolbar buttons take with their labels (measured), to know when to switch to icons only.
    toolbar_full_width: f32,
    dark: bool,
    editing: Option<Editing>,
    selected: Option<(usize, usize)>,
    hover_info: Option<String>,
    current_page: usize,
    scroll_offset: Vec2,
    pending_scroll: Option<f32>,
    fit_pending: bool,
    viewer_width: f32,
    tab: Tab,
    filter: String,
    find: String,
    replace: String,
    case_sensitive: bool,
    toast: Option<Toast>,
    pending: Option<Pending>,
    allow_close: bool,
    actions: Vec<Action>,
}

impl PdfEditorApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>) -> Self {
        let mut fonts = egui::FontDefinitions::default();
        egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
        cc.egui_ctx.set_fonts(fonts);

        let dark = cc.egui_ctx.global_style().visuals.dark_mode;
        apply_style(&cc.egui_ctx, dark);
        let mut app = PdfEditorApp {
            renderer: Renderer::new(cc.egui_ctx.clone()),
            doc: None,
            next_generation: 1,
            zoom: 1.0,
            last_zoom: 1.0,
            zoom_changed_at: 0.0,
            show_boxes: false,
            toolbar_full_width: 0.0,
            dark,
            editing: None,
            selected: None,
            hover_info: None,
            current_page: 0,
            scroll_offset: Vec2::ZERO,
            pending_scroll: None,
            fit_pending: false,
            viewer_width: 800.0,
            tab: Tab::Texts,
            filter: String::new(),
            find: String::new(),
            replace: String::new(),
            case_sensitive: false,
            toast: None,
            pending: None,
            allow_close: false,
            actions: Vec::new(),
        };
        if let Some(path) = initial {
            app.open_path(&path);
        }
        app
    }

    // ------------------------------------------------------------------
    // Documents
    // ------------------------------------------------------------------

    fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(Toast {
            text: text.into(),
            error,
            until: 0.0,
        });
    }

    fn request_open(&mut self, path: Option<PathBuf>) {
        if self.doc.as_ref().is_some_and(|d| d.dirty) {
            self.pending = Some(Pending::Open(path));
        } else {
            self.do_open(path);
        }
    }

    fn do_open(&mut self, path: Option<PathBuf>) {
        let path = path.or_else(|| {
            rfd::FileDialog::new()
                .set_title("Ouvrir un PDF")
                .add_filter("Documents PDF", &["pdf", "PDF"])
                .pick_file()
        });
        if let Some(path) = path {
            self.open_path(&path);
        }
    }

    fn open_path(&mut self, path: &Path) {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => return self.notify(format!("Impossible de lire le fichier : {e}"), true),
        };
        let doc = match Document::load_mem(&bytes) {
            Ok(d) => d,
            Err(e) => return self.notify(format!("PDF illisible : {e}"), true),
        };
        let page_ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
        if page_ids.is_empty() {
            return self.notify("Ce PDF ne contient aucune page.", true);
        }
        let geoms = page_ids.iter().map(|id| engine::page_geom(&doc, *id)).collect();
        let runs = page_ids.iter().map(|id| engine::page_runs(&doc, *id)).collect();
        // Encrypted files are decrypted by lopdf: render its output instead.
        let render_bytes = if doc.is_encrypted() {
            engine::to_bytes(&doc).unwrap_or(bytes)
        } else {
            bytes
        };
        let generation = self.next_generation;
        self.next_generation += 1;
        self.renderer.load(generation, Arc::new(render_bytes));
        let n = page_ids.len();
        self.doc = Some(OpenDoc {
            path: Some(path.to_path_buf()),
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "document.pdf".into()),
            doc,
            page_ids,
            geoms,
            runs,
            generation,
            pages: (0..n).map(|_| None).collect(),
            thumbs: (0..n).map(|_| None).collect(),
            details: (0..n).map(|_| None).collect(),
            detail_pending: vec![None; n],
            requested: HashSet::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            dirty: false,
        });
        self.editing = None;
        self.selected = None;
        self.current_page = 0;
        self.pending_scroll = Some(0.0);
        self.zoom = 1.0;
        self.fit_pending = true;
    }

    /// Re-render and re-analyse after the document changed. `page` is the
    /// only page that changed, when known: the others keep their images.
    fn refresh(&mut self, page: Option<usize>) {
        let generation = self.next_generation;
        self.next_generation += 1;
        let Some(doc) = &mut self.doc else { return };
        // Serialized and parsed on a background thread.
        self.renderer.load_document(generation, doc.doc.clone());
        let old = doc.generation;
        doc.generation = generation;
        doc.requested.clear();
        doc.detail_pending.iter_mut().for_each(|p| *p = None);
        match page {
            Some(p) => {
                for list in [&mut doc.pages, &mut doc.thumbs, &mut doc.details] {
                    for (i, slot) in list.iter_mut().enumerate() {
                        if let Some(t) = slot.as_mut().filter(|t| i != p && t.generation == old) {
                            t.generation = generation;
                        }
                    }
                }
                doc.runs[p] = engine::page_runs(&doc.doc, doc.page_ids[p]);
            }
            None => {
                doc.runs = doc.page_ids.iter().map(|id| engine::page_runs(&doc.doc, *id)).collect()
            }
        }
    }

    fn save(&mut self, save_as: bool) -> bool {
        let Some(doc) = &self.doc else { return false };
        let path = match (&doc.path, save_as) {
            (Some(p), false) => Some(p.clone()),
            _ => rfd::FileDialog::new()
                .set_title("Enregistrer le PDF")
                .add_filter("Documents PDF", &["pdf"])
                .set_file_name(doc.name.clone())
                .save_file(),
        };
        let Some(mut path) = path else { return false };
        if path.extension().is_none() {
            path.set_extension("pdf");
        }
        match engine::save(&doc.doc, &path) {
            Ok(()) => {
                let doc = self.doc.as_mut().unwrap();
                doc.dirty = false;
                doc.name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                doc.path = Some(path);
                let msg = format!("Enregistré : {}", doc.name);
                self.notify(msg, false);
                true
            }
            Err(e) => {
                self.notify(format!("Échec de l'enregistrement : {e}"), true);
                false
            }
        }
    }

    fn undo(&mut self) {
        let Some(doc) = &mut self.doc else { return };
        let Some((prev, page)) = doc.undo.pop() else { return };
        let cur = std::mem::replace(&mut doc.doc, prev);
        doc.redo.push((cur, page));
        doc.dirty = true;
        self.editing = None;
        self.refresh(page);
    }

    fn redo(&mut self) {
        let Some(doc) = &mut self.doc else { return };
        let Some((next, page)) = doc.redo.pop() else { return };
        let cur = std::mem::replace(&mut doc.doc, next);
        doc.undo.push((cur, page));
        doc.dirty = true;
        self.editing = None;
        self.refresh(page);
    }

    fn push_undo(doc: &mut OpenDoc, snapshot: Document, page: Option<usize>) {
        doc.undo.push((snapshot, page));
        if doc.undo.len() > MAX_UNDO {
            doc.undo.remove(0);
        }
        doc.redo.clear();
        doc.dirty = true;
    }

    fn apply_edit(&mut self, page: usize, op_index: usize, text: &str) {
        let Some(doc) = &mut self.doc else { return };
        let before = doc.doc.clone();
        match engine::replace_run(&mut doc.doc, doc.page_ids[page], op_index, text) {
            Ok(outcome) => {
                Self::push_undo(doc, before, Some(page));
                self.refresh(Some(page));
                match outcome {
                    EditOutcome::SameFont => self.notify("Texte modifié", false),
                    EditOutcome::SystemFont(font) => self.notify(
                        format!("Texte modifié avec la police {font} installée sur votre système."),
                        false,
                    ),
                    EditOutcome::Substituted(font) => self.notify(
                        format!(
                            "Police d'origine incomplète et introuvable sur le système : \
                             texte réécrit avec {font} (police proche)."
                        ),
                        true,
                    ),
                }
            }
            Err(e) => self.notify(e, true),
        }
    }

    fn replace_all(&mut self) {
        if self.find.is_empty() {
            return;
        }
        let Some(doc) = &mut self.doc else { return };
        let before = doc.doc.clone();
        let (mut count, mut substituted, mut errors) = (0, 0, 0);
        for page in 0..doc.page_count() {
            // Back to front: a replacement may shift the operators after it.
            for run in doc.runs[page].clone().iter().rev() {
                if !run.editable || find_match(&run.text, &self.find, self.case_sensitive, 0).is_none() {
                    continue;
                }
                let new = replace_matches(&run.text, &self.find, &self.replace, self.case_sensitive);
                match engine::replace_run(&mut doc.doc, doc.page_ids[page], run.op_index, &new) {
                    Ok(EditOutcome::SameFont | EditOutcome::SystemFont(_)) => count += 1,
                    Ok(EditOutcome::Substituted(_)) => {
                        count += 1;
                        substituted += 1
                    }
                    Err(_) => errors += 1,
                }
            }
        }
        if count == 0 {
            self.notify(if errors > 0 { "Aucun remplacement possible." } else { "Aucune occurrence trouvée." }, errors > 0);
            return;
        }
        Self::push_undo(doc, before, None);
        self.editing = None;
        self.refresh(None);
        let mut msg = format!("{count} texte(s) modifié(s)");
        if substituted > 0 {
            msg += &format!(", dont {substituted} avec une police proche (police d'origine introuvable)");
        }
        if errors > 0 {
            msg += &format!(", {errors} échec(s)");
        }
        self.notify(msg, false);
    }

    // ------------------------------------------------------------------
    // Event handling
    // ------------------------------------------------------------------

    fn poll_renderer(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.renderer.results.try_recv() {
            match msg {
                Message::LoadFailed(e) => self.notify(format!("Rendu impossible : {e}"), true),
                Message::Rendered(r) => {
                    let Some(doc) = &mut self.doc else { continue };
                    if r.generation != doc.generation || r.page >= doc.page_count() {
                        continue;
                    }
                    let image = egui::ColorImage::from_rgba_premultiplied(r.size, &r.rgba);
                    let tex = ctx.load_texture(
                        format!("page-{}-{:?}", r.page, r.kind),
                        image,
                        TextureOptions::LINEAR,
                    );
                    let slot = match r.kind {
                        Kind::Page => &mut doc.pages[r.page],
                        Kind::Thumb => &mut doc.thumbs[r.page],
                        Kind::Detail => {
                            let pending = &mut doc.detail_pending[r.page];
                            if pending.is_some_and(|(g, s, reg)| {
                                g == r.generation && s == r.scale && [reg[0], reg[1]] == r.origin
                            }) {
                                *pending = None;
                            }
                            &mut doc.details[r.page]
                        }
                    };
                    *slot = Some(PageTex {
                        tex,
                        generation: r.generation,
                        scale: r.scale,
                        origin: r.origin,
                        size: r.size,
                    });
                }
            }
        }
    }

    fn handle_input(&mut self, ctx: &egui::Context) {
        // Files dropped on the window.
        let dropped: Option<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| { let p = f.path(); (!p.as_os_str().is_empty()).then(|| p.to_path_buf()) }));
        if let Some(path) = dropped {
            self.request_open(Some(path));
        }

        let cmd = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, k));
        let cmd_shift = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, k));
        if cmd(Key::O) {
            self.request_open(None);
        }
        if cmd_shift(Key::S) {
            self.save(true);
        } else if cmd(Key::S) {
            self.save(false);
        }
        if self.editing.is_none() {
            if cmd_shift(Key::Z) || cmd(Key::Y) {
                self.redo();
            } else if cmd(Key::Z) {
                self.undo();
            }
        }
        if cmd(Key::F) {
            self.tab = Tab::Search;
            ctx.memory_mut(|m| m.request_focus(Id::unique("find_field")));
        }
        if cmd(Key::Plus) || cmd(Key::Equals) {
            self.set_zoom(self.zoom * 1.2);
        }
        if cmd(Key::Minus) {
            self.set_zoom(self.zoom / 1.2);
        }
        if cmd(Key::Num0) {
            self.set_zoom(1.0);
        }

        // Closing the window with unsaved changes.
        if ctx.input(|i| i.viewport().close_requested())
            && !self.allow_close
            && self.doc.as_ref().is_some_and(|d| d.dirty)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.pending = Some(Pending::Close);
        }
    }

    fn set_zoom(&mut self, zoom: f32) {
        let zoom = zoom.clamp(0.25, 5.0);
        if (zoom - self.zoom).abs() > f32::EPSILON {
            self.pending_scroll = Some(self.scroll_offset.y * zoom / self.zoom);
            self.zoom = zoom;
        }
    }

    fn fit_width(&mut self) {
        let Some(doc) = &self.doc else { return };
        let max_w = doc.geoms.iter().map(|g| g.view_size().0 as f32).fold(1.0, f32::max);
        self.set_zoom((self.viewer_width - 2.0 * MARGIN - 16.0) / max_w);
    }

    fn page_top(&self, page: usize) -> f32 {
        let Some(doc) = &self.doc else { return 0.0 };
        MARGIN
            + doc.geoms[..page]
                .iter()
                .map(|g| g.view_size().1 as f32 * self.zoom + PAGE_GAP)
                .sum::<f32>()
    }

    fn process_actions(&mut self) {
        let actions = std::mem::take(&mut self.actions);
        // Apply edits first: starting a new edit must see the updated page.
        let mut edited_pages = HashSet::new();
        for a in &actions {
            if let Action::ApplyEdit { page, op_index, text } = a {
                let changed = self.editing.as_ref().is_some_and(|e| e.original != *text);
                self.editing = None;
                if changed {
                    self.apply_edit(*page, *op_index, text);
                    edited_pages.insert(*page);
                }
            }
        }
        for a in actions {
            match a {
                Action::ApplyEdit { .. } => {}
                Action::CancelEdit => self.editing = None,
                Action::StartEdit { page, op_index } => {
                    if edited_pages.contains(&page) {
                        continue; // operator indices may have moved: click again
                    }
                    let Some(doc) = &self.doc else { continue };
                    let Some(run) = doc.runs[page].iter().find(|r| r.op_index == op_index) else { continue };
                    if !run.editable {
                        self.notify("Ce texte utilise un encodage de police non pris en charge.", true);
                        continue;
                    }
                    self.selected = Some((page, op_index));
                    self.editing = Some(Editing {
                        page,
                        op_index,
                        text: run.text.clone(),
                        original: run.text.clone(),
                        request_focus: true,
                    });
                }
                Action::GoToPage(p) => {
                    self.pending_scroll = Some(self.page_top(p) - MARGIN / 2.0);
                }
                Action::GoToRun { page, op_index } => {
                    let Some(doc) = &self.doc else { continue };
                    if let Some(run) = doc.runs[page].iter().find(|r| r.op_index == op_index) {
                        let r = doc.geoms[page].rect_to_view(run.bbox);
                        let y = self.page_top(page) + r[1] as f32 * self.zoom;
                        self.pending_scroll = Some((y - 160.0).max(0.0));
                        self.selected = Some((page, op_index));
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // UI
    // ------------------------------------------------------------------

    fn toolbar(&mut self, ui: &mut Ui) {
        // Room kept for the file name and the theme button on the right.
        const RIGHT_RESERVE: f32 = 220.0;
        // Below the width the labelled buttons need, show icons only (the label moves to the tooltip).
        let compact = self.toolbar_full_width > 0.0
            && ui.available_width() < self.toolbar_full_width + RIGHT_RESERVE;
        let label = |icon: &str, text: &str| -> String {
            if compact { icon.to_owned() } else { format!("{icon}  {text}") }
        };
        let tip = |text: &str, shortcut: &str| -> String {
            if compact { format!("{text} ({shortcut})") } else { shortcut.to_owned() }
        };

        ui.horizontal_centered(|ui| {
            let left = ui.scope(|ui| {
                let logo = ui.label(RichText::new(label(icons::NOTE_PENCIL, "PDF Studio")).strong().size(17.0).color(ACCENT));
                if compact {
                    logo.on_hover_text("PDF Studio");
                }
                ui.add_space(if compact { 6.0 } else { 12.0 });

                if ui
                    .button(label(icons::FOLDER_OPEN, "Ouvrir"))
                    .on_hover_text(tip("Ouvrir", "Ctrl+O"))
                    .clicked()
                {
                    self.request_open(None);
                }
                let has_doc = self.doc.is_some();
                let dirty = self.doc.as_ref().is_some_and(|d| d.dirty);
                if ui
                    .add_enabled(has_doc, egui::Button::new(label(icons::FLOPPY_DISK, "Enregistrer")).selected(dirty))
                    .on_hover_text(tip("Enregistrer", "Ctrl+S"))
                    .clicked()
                {
                    self.save(false);
                }
                if ui
                    .add_enabled(has_doc, egui::Button::new(label(icons::FLOPPY_DISK_BACK, "Enregistrer sous…")))
                    .on_hover_text(tip("Enregistrer sous…", "Ctrl+Maj+S"))
                    .clicked()
                {
                    self.save(true);
                }
                ui.separator();

                let can_undo = self.doc.as_ref().is_some_and(|d| !d.undo.is_empty());
                let can_redo = self.doc.as_ref().is_some_and(|d| !d.redo.is_empty());
                if ui
                    .add_enabled(can_undo, egui::Button::new(label(icons::ARROW_COUNTER_CLOCKWISE, "Annuler")))
                    .on_hover_text("Annuler (Ctrl+Z)")
                    .clicked()
                {
                    self.undo();
                }
                if ui
                    .add_enabled(can_redo, egui::Button::new(label(icons::ARROW_CLOCKWISE, "Rétablir")))
                    .on_hover_text("Rétablir (Ctrl+Y)")
                    .clicked()
                {
                    self.redo();
                }
                ui.separator();

                ui.add_enabled_ui(has_doc, |ui| {
                    if ui.button(icons::MAGNIFYING_GLASS_MINUS).on_hover_text("Zoom arrière (Ctrl+-)").clicked() {
                        self.set_zoom(self.zoom / 1.2);
                    }
                    ui.label(RichText::new(format!("{:>3.0} %", self.zoom * 100.0)).monospace());
                    if ui.button(icons::MAGNIFYING_GLASS_PLUS).on_hover_text("Zoom avant (Ctrl++)").clicked() {
                        self.set_zoom(self.zoom * 1.2);
                    }
                    if ui
                        .button(label(icons::ARROWS_OUT_LINE_HORIZONTAL, "Ajuster"))
                        .on_hover_text("Ajuster à la largeur")
                        .clicked()
                    {
                        self.fit_width();
                    }
                    ui.separator();
                    ui.toggle_value(&mut self.show_boxes, label(icons::BOUNDING_BOX, "Zones de texte"))
                        .on_hover_text("Afficher le contour de tous les textes modifiables");
                });
            });
            if !compact {
                self.toolbar_full_width = left.response.rect.width();
            }

            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let icon = if self.dark { icons::SUN } else { icons::MOON };
                if ui.button(icon).on_hover_text("Changer de thème").clicked() {
                    self.dark = !self.dark;
                    apply_style(ui.ctx(), self.dark);
                }
                if let Some(doc) = &self.doc {
                    ui.add_space(8.0);
                    let title = if doc.dirty {
                        RichText::new(format!("● {}", doc.name)).strong().color(ACCENT)
                    } else {
                        RichText::new(&doc.name).strong()
                    };
                    // Truncated with "…" to the room left, so it never covers the buttons.
                    let hover = doc.path.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| doc.name.clone());
                    ui.add(egui::Label::new(title).truncate()).on_hover_text(hover);
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let weak = ui.visuals().weak_text_color();
            match (&self.hover_info, &self.doc, &self.editing) {
                (_, _, Some(_)) => {
                    ui.label(RichText::new(format!("{}  Édition — Entrée pour valider, Échap pour annuler", icons::PENCIL_SIMPLE)).color(ACCENT));
                }
                (Some(info), _, _) => {
                    ui.label(RichText::new(info).color(weak));
                }
                (None, Some(_), _) => {
                    ui.label(RichText::new("Cliquez sur un texte pour le modifier").color(weak));
                }
                _ => {
                    ui.label(RichText::new("Aucun document").color(weak));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                if let Some(doc) = &self.doc {
                    ui.label(format!("Page {} / {}", self.current_page + 1, doc.page_count()));
                    ui.separator();
                    let n: usize = doc.runs.iter().map(Vec::len).sum();
                    ui.label(RichText::new(format!("{n} zones de texte")).color(weak));
                }
            });
        });
    }

    fn thumbnails(&mut self, ui: &mut Ui) {
        let ppp = ui.ctx().pixels_per_point();
        let current = self.current_page;
        let Some(doc) = &mut self.doc else { return };
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(8.0);
            for page in 0..doc.page_count() {
                let (w, h) = doc.geoms[page].view_size();
                let size = vec2(THUMB_W, THUMB_W * (h / w) as f32);
                ui.vertical_centered(|ui| {
                    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                    if ui.is_rect_visible(rect) {
                        let painter = ui.painter();
                        painter.rect_filled(rect, 2.0, Color32::WHITE);
                        match &doc.thumbs[page] {
                            Some(t) => {
                                painter.image(t.tex.id(), rect, unit_uv(), Color32::WHITE);
                            }
                            None => {}
                        }
                        let stale = doc.thumbs[page].as_ref().is_none_or(|t| t.generation != doc.generation);
                        if stale {
                            let scale = (THUMB_W * ppp / w as f32).max(0.05);
                            let key = (page, Kind::Thumb, doc.generation, 0);
                            if doc.requested.insert(key) {
                                self.renderer.render(Request {
                                    generation: doc.generation,
                                    page,
                                    scale,
                                    kind: Kind::Thumb,
                                    region: None,
                                });
                            }
                        }
                        let stroke = if page == current {
                            Stroke::new(2.5, ACCENT)
                        } else if resp.hovered() {
                            Stroke::new(1.5, ACCENT.gamma_multiply(0.5))
                        } else {
                            Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
                        };
                        painter.rect_stroke(rect.expand(2.0), 3.0, stroke, egui::StrokeKind::Outside);
                    }
                    if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        self.actions.push(Action::GoToPage(page));
                    }
                    let color = if page == current { ACCENT } else { ui.visuals().weak_text_color() };
                    ui.label(RichText::new(format!("{}", page + 1)).small().color(color));
                });
                ui.add_space(6.0);
            }
        });
    }

    fn side_panel(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Texts, format!("{}  Textes de la page", icons::FILE_TEXT));
            ui.selectable_value(&mut self.tab, Tab::Search, format!("{}  Rechercher", icons::MAGNIFYING_GLASS));
        });
        ui.separator();
        match self.tab {
            Tab::Texts => self.texts_tab(ui),
            Tab::Search => self.search_tab(ui),
        }
    }

    fn texts_tab(&mut self, ui: &mut Ui) {
        let Some(doc) = &self.doc else { return };
        let page = self.current_page.min(doc.page_count() - 1);
        ui.add(
            TextEdit::singleline(&mut self.filter)
                .hint_text("Filtrer…")
                .desired_width(f32::INFINITY),
        );
        ui.add_space(4.0);
        let filter = self.filter.to_lowercase();
        let runs: Vec<&TextRun> = doc.runs[page]
            .iter()
            .filter(|r| filter.is_empty() || r.text.to_lowercase().contains(&filter))
            .collect();
        ui.label(
            RichText::new(format!("Page {} — {} élément(s)", page + 1, runs.len()))
                .small()
                .color(ui.visuals().weak_text_color()),
        );
        if doc.runs[page].is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("Aucun texte modifiable sur cette page\n(page scannée ou texte vectorisé ?)")
                        .color(ui.visuals().weak_text_color()),
                );
            });
        }
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for run in runs {
                let selected = self.selected == Some((page, run.op_index));
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                let v = ui.visuals();
                let fill = if selected {
                    ACCENT.gamma_multiply(0.25)
                } else if resp.hovered() {
                    v.widgets.hovered.weak_bg_fill
                } else {
                    Color32::TRANSPARENT
                };
                let painter = ui.painter().with_clip_rect(rect);
                painter.rect_filled(rect, 5.0, fill);
                if selected {
                    painter.rect_filled(Rect::from_min_size(rect.min, vec2(3.0, rect.height())), 1.5, ACCENT);
                }
                painter.text(
                    rect.left_top() + vec2(10.0, 3.0),
                    Align2::LEFT_TOP,
                    truncate(&run.text, 70),
                    FontId::proportional(13.0),
                    if run.editable { v.strong_text_color() } else { v.weak_text_color() },
                );
                painter.text(
                    rect.left_bottom() + vec2(10.0, -3.0),
                    Align2::LEFT_BOTTOM,
                    format!("{} · {:.1} pt", run.font_name, run.font_size),
                    FontId::proportional(10.0),
                    v.weak_text_color(),
                );
                let resp = resp
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(&run.text);
                if resp.clicked() {
                    self.actions.push(Action::GoToRun { page, op_index: run.op_index });
                    self.actions.push(Action::StartEdit { page, op_index: run.op_index });
                }
            }
        });
    }

    fn search_tab(&mut self, ui: &mut Ui) {
        egui::Grid::new("search_grid").num_columns(2).spacing([8.0, 8.0]).show(ui, |ui| {
            ui.label("Rechercher");
            ui.add(
                TextEdit::singleline(&mut self.find)
                    .id(Id::unique("find_field"))
                    .hint_text("texte à trouver")
                    .desired_width(f32::INFINITY),
            );
            ui.end_row();
            ui.label("Remplacer");
            ui.add(
                TextEdit::singleline(&mut self.replace)
                    .hint_text("par…")
                    .desired_width(f32::INFINITY),
            );
            ui.end_row();
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.case_sensitive, "Respecter la casse");
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let enabled = !self.find.is_empty() && self.doc.is_some();
                let btn = egui::Button::new(RichText::new("Tout remplacer").color(Color32::WHITE)).fill(ACCENT);
                if ui.add_enabled(enabled, btn).clicked() {
                    self.replace_all();
                }
            });
        });
        ui.separator();

        let Some(doc) = &self.doc else { return };
        if self.find.is_empty() {
            ui.label(RichText::new("Saisissez un texte pour lancer la recherche.").color(ui.visuals().weak_text_color()));
            return;
        }
        let mut results = Vec::new();
        for (page, runs) in doc.runs.iter().enumerate() {
            for run in runs {
                if find_match(&run.text, &self.find, self.case_sensitive, 0).is_some() {
                    results.push((page, run));
                }
            }
        }
        ui.label(RichText::new(format!("{} résultat(s)", results.len())).strong());
        ui.add_space(4.0);
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (page, run) in results {
                let selected = self.selected == Some((page, run.op_index));
                let resp = Frame::new()
                    .inner_margin(Margin::symmetric(8, 6))
                    .corner_radius(6)
                    .fill(if selected { ACCENT.gamma_multiply(0.18) } else { ui.visuals().faint_bg_color })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(format!("Page {}", page + 1)).small().color(ACCENT));
                        ui.label(highlight(ui, &run.text, &self.find, self.case_sensitive));
                    })
                    .response
                    .interact(Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                if resp.clicked() {
                    self.actions.push(Action::GoToRun { page, op_index: run.op_index });
                }
                ui.add_space(2.0);
            }
        });
    }

    fn welcome(&mut self, ui: &mut Ui) {
        let rect = ui.max_rect();
        let card = Rect::from_center_size(rect.center(), vec2(460.0, 280.0));
        let hovering_file = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let resp = ui.interact(card, Id::unique("welcome_card"), Sense::click());
        let painter = ui.painter();
        let border = if hovering_file || resp.hovered() { ACCENT } else { ui.visuals().weak_text_color() };
        painter.rect(
            card,
            16.0,
            ui.visuals().panel_fill,
            Stroke::new(2.0, border),
            egui::StrokeKind::Inside,
        );
        painter.text(card.center() - vec2(0.0, 70.0), Align2::CENTER_CENTER, icons::FILE_PDF, FontId::proportional(64.0), ACCENT);
        painter.text(
            card.center() + vec2(0.0, 5.0),
            Align2::CENTER_CENTER,
            "Glissez un PDF ici",
            FontId::proportional(24.0),
            ui.visuals().strong_text_color(),
        );
        painter.text(
            card.center() + vec2(0.0, 40.0),
            Align2::CENTER_CENTER,
            "ou cliquez pour choisir un fichier",
            FontId::proportional(15.0),
            ui.visuals().weak_text_color(),
        );
        painter.text(
            card.center() + vec2(0.0, 95.0),
            Align2::CENTER_CENTER,
            "Ctrl+O ouvrir · Ctrl+S enregistrer · Ctrl+F rechercher",
            FontId::proportional(12.0),
            ui.visuals().weak_text_color(),
        );
        if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            self.request_open(None);
        }
    }

    fn viewer(&mut self, ui: &mut Ui) {
        let ppp = ui.ctx().pixels_per_point();
        let max_side = ui.ctx().input(|i| i.max_texture_side) as f32;
        self.viewer_width = ui.available_width();
        if std::mem::take(&mut self.fit_pending) {
            // Fit the widest page, without enlarging small documents too much.
            let max_w = self.doc.as_ref().map_or(1.0, |d| d.geoms.iter().map(|g| g.view_size().0 as f32).fold(1.0, f32::max));
            self.zoom = ((self.viewer_width - 2.0 * MARGIN - 16.0) / max_w).clamp(0.25, 1.5);
        }

        // Ctrl + mouse wheel zoom.
        if ui.ui_contains_pointer() {
            let delta = ui.ctx().input(|i| i.zoom_delta());
            if (delta - 1.0).abs() > 1e-3 {
                self.set_zoom(self.zoom * delta);
            }
        }

        let now = ui.input(|i| i.time);
        if self.zoom != self.last_zoom {
            self.last_zoom = self.zoom;
            self.zoom_changed_at = now;
        }
        let settled = now - self.zoom_changed_at >= ZOOM_SETTLE;
        if !settled {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(ZOOM_SETTLE));
        }

        let zoom = self.zoom;
        let show_boxes = self.show_boxes;
        let selected = self.selected;
        let mut hover_info = None;
        let Some(doc) = &mut self.doc else { return };

        let sizes: Vec<Vec2> = doc
            .geoms
            .iter()
            .map(|g| {
                let (w, h) = g.view_size();
                vec2(w as f32 * zoom, h as f32 * zoom)
            })
            .collect();
        let max_w = sizes.iter().map(|s| s.x).fold(0.0, f32::max);
        let total_h = 2.0 * MARGIN + sizes.iter().map(|s| s.y + PAGE_GAP).sum::<f32>() - PAGE_GAP;

        let mut area = ScrollArea::both().auto_shrink(false).id_salt("viewer");
        if let Some(y) = self.pending_scroll.take() {
            area = area.vertical_scroll_offset(y.max(0.0));
        }
        let mut current_page = self.current_page;
        let editing = &mut self.editing;
        let actions = &mut self.actions;
        let renderer = &self.renderer;

        let output = area.show(ui, |ui| {
            let content_w = (max_w + 2.0 * MARGIN).max(ui.available_width());
            let (content, _) = ui.allocate_exact_size(vec2(content_w, total_h), Sense::hover());
            let clip = ui.clip_rect();
            let mut y = content.top() + MARGIN;
            let mut best_visible = (f32::MIN, current_page);
            let mut shown = (usize::MAX, 0usize);
            // Snap to physical pixels: textures are then drawn 1:1, unblurred.
            let snap = |v: f32| (v * ppp).round() / ppp;

            for page in 0..sizes.len() {
                let size = sizes[page];
                let page_rect =
                    Rect::from_min_size(pos2(snap(content.center().x - size.x / 2.0), snap(y)), size);
                y += size.y + PAGE_GAP;
                if !clip.intersects(page_rect.expand(PAGE_GAP)) {
                    continue;
                }
                shown = (shown.0.min(page), page);
                let visible = page_rect.intersect(clip).height();
                if visible > best_visible.0 {
                    best_visible = (visible, page);
                }

                // Page and its shadow.
                let painter = ui.painter();
                painter.add(
                    Shadow {
                        offset: [0, 4],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(60),
                    }
                    .as_shape(page_rect, CornerRadius::ZERO),
                );
                painter.rect_filled(page_rect, 0.0, Color32::WHITE);
                let page_painter = painter.with_clip_rect(page_rect.intersect(clip));
                match (&doc.pages[page], &doc.thumbs[page]) {
                    (Some(t), _) | (None, Some(t)) => t.paint(&page_painter, page_rect, zoom),
                    (None, None) => {
                        painter.text(
                            page_rect.center(),
                            Align2::CENTER_CENTER,
                            "Rendu en cours…",
                            FontId::proportional(14.0),
                            Color32::GRAY,
                        );
                    }
                }
                // High resolution rendering of the visible part, when zoomed in.
                let base_scale = doc.pages[page].as_ref().map_or(0.0, |t| t.scale);
                if let Some(d) = doc.details[page].as_ref().filter(|d| d.scale > base_scale) {
                    d.paint(&page_painter, page_rect, zoom);
                }
                painter.text(
                    pos2(page_rect.center().x, page_rect.bottom() + 6.0),
                    Align2::CENTER_TOP,
                    format!("{}", page + 1),
                    FontId::proportional(11.0),
                    ui.visuals().weak_text_color(),
                );

                // Ask for a sharper rendering when needed: exactly one texel
                // per screen pixel, the whole page if it is not too large.
                let (pw, ph) = doc.geoms[page].view_size();
                let (pw, ph) = (pw as f32, ph as f32);
                let scale = ((zoom * ppp * 1000.0).round() / 1000.0).max(0.05);
                let cap = (MAX_PAGE_SIDE.min(max_side - 2.0) / pw.max(ph))
                    .min((MAX_PAGE_PIXELS / (pw * ph)).sqrt());
                let base = scale.min(cap);
                let gen_ = doc.generation;
                let needs = doc.pages[page]
                    .as_ref()
                    .is_none_or(|t| t.generation != gen_ || (t.scale - base).abs() > 1e-3);
                if needs && (settled || doc.pages[page].is_none()) {
                    let key = (page, Kind::Page, gen_, base.to_bits());
                    if doc.requested.insert(key) {
                        renderer.render(Request { generation: gen_, page, scale: base, kind: Kind::Page, region: None });
                    }
                }
                if scale > base * 1.001 {
                    let vis = page_rect.intersect(clip);
                    if settled && vis.width() > 0.0 && vis.height() > 0.0 {
                        let f = scale / zoom; // pixels per point
                        let full = render::page_pixels(pw as f64, ph as f64, scale);
                        let lo = (vis.min - page_rect.min) * f;
                        let hi = (vis.max - page_rect.min) * f;
                        let need: Region = [
                            lo.x.floor().max(0.0) as u32,
                            lo.y.floor().max(0.0) as u32,
                            (hi.x.ceil() as u32).min(full[0]),
                            (hi.y.ceil() as u32).min(full[1]),
                        ];
                        let covers = |r: &[u32; 4]| r[0] <= need[0] && r[1] <= need[1] && r[2] >= need[2] && r[3] >= need[3];
                        let region_of = |t: &PageTex| [t.origin[0], t.origin[1], t.origin[0] + t.size[0] as u32, t.origin[1] + t.size[1] as u32];
                        let have = doc.details[page]
                            .as_ref()
                            .is_some_and(|t| t.generation == gen_ && t.scale == scale && covers(&region_of(t)));
                        let pending = doc.detail_pending[page]
                            .is_some_and(|(g, s, r)| g == gen_ && s == scale && covers(&r));
                        if !have && !pending && need[2] > need[0] && need[3] > need[1] {
                            // Render a margin around the visible part so that
                            // scrolling a little does not need a new image.
                            let limit = (max_side - 2.0) as u32;
                            let (mx, my) = ((need[2] - need[0]) / 4, (need[3] - need[1]) / 4);
                            let x0 = need[0].saturating_sub(mx);
                            let y0 = need[1].saturating_sub(my);
                            let region = [x0, y0, (need[2] + mx).min(full[0]).min(x0 + limit), (need[3] + my).min(full[1]).min(y0 + limit)];
                            doc.detail_pending[page] = Some((gen_, scale, region));
                            renderer.render(Request { generation: gen_, page, scale, kind: Kind::Detail, region: Some(region) });
                        }
                    }
                } else if doc.details[page].is_some() {
                    doc.details[page] = None;
                }

                // Text runs.
                let geom = doc.geoms[page];
                let to_screen = |bbox: [f64; 4]| {
                    let r = geom.rect_to_view(bbox);
                    Rect::from_min_max(
                        page_rect.min + vec2(r[0] as f32, r[1] as f32) * zoom,
                        page_rect.min + vec2(r[2] as f32, r[3] as f32) * zoom,
                    )
                };
                let painter = ui.painter().with_clip_rect(page_rect.intersect(clip));
                for run in &doc.runs[page] {
                    let r = to_screen(run.bbox).expand(1.5);
                    let is_editing = editing.as_ref().is_some_and(|e| e.page == page && e.op_index == run.op_index);
                    if is_editing || !clip.intersects(r) {
                        continue;
                    }
                    let resp = ui.interact(r, Id::unique(("run", page, run.op_index)), Sense::click());
                    let is_selected = selected == Some((page, run.op_index));
                    if resp.hovered() {
                        painter.rect(r, 2.0, ACCENT.gamma_multiply(0.15), Stroke::new(1.5, ACCENT), egui::StrokeKind::Outside);
                        hover_info = Some(format!(
                            "{} · {:.1} pt{}",
                            run.font_name,
                            run.font_size,
                            if run.editable { "" } else { " · non modifiable" }
                        ));
                    } else if is_selected {
                        painter.rect(r, 2.0, ACCENT.gamma_multiply(0.10), Stroke::new(1.5, ACCENT), egui::StrokeKind::Outside);
                    } else if show_boxes {
                        painter.rect_stroke(r, 2.0, Stroke::new(1.0, ACCENT.gamma_multiply(0.45)), egui::StrokeKind::Outside);
                    }
                    let resp = resp.on_hover_cursor(if run.editable { CursorIcon::Text } else { CursorIcon::NotAllowed });
                    if resp.clicked() {
                        actions.push(Action::StartEdit { page, op_index: run.op_index });
                    }
                }

                // Inline editor.
                if let Some(ed) = editing.as_mut().filter(|e| e.page == page) {
                    let Some(run) = doc.runs[page].iter().find(|r| r.op_index == ed.op_index) else {
                        *editing = None;
                        continue;
                    };
                    let r = to_screen(run.bbox);
                    let font_px = (run.font_size as f32 * zoom).clamp(9.0, 160.0);
                    let galley_w = ui
                        .ctx()
                        .fonts_mut(|f| f.layout_no_wrap(ed.text.clone(), FontId::proportional(font_px), Color32::BLACK))
                        .size()
                        .x;
                    let h = font_px * 1.3 + 8.0;
                    let w = r.width().max(galley_w + 24.0).max(140.0);
                    let edit_rect = Rect::from_min_size(pos2(r.left() - 5.0, r.center().y - h / 2.0), vec2(w + 10.0, h));
                    // Hide the original text while editing.
                    ui.painter().rect_filled(r.expand(2.0), 0.0, Color32::WHITE);
                    ui.painter().add(
                        Shadow {
                            offset: [0, 3],
                            blur: 12,
                            spread: 0,
                            color: ACCENT.gamma_multiply(0.35),
                        }
                        .as_shape(edit_rect, CornerRadius::same(4)),
                    );
                    let te = ui.put(
                        edit_rect,
                        TextEdit::singleline(&mut ed.text)
                            .id(Id::unique("inline_editor"))
                            .font(FontId::proportional(font_px))
                            .text_color(Color32::BLACK)
                            .background_color(Color32::WHITE)
                            .margin(Margin::symmetric(5, 4))
                            .desired_width(w),
                    );
                    ui.painter().rect_stroke(edit_rect, 4.0, Stroke::new(2.0, ACCENT), egui::StrokeKind::Outside);
                    // Small badge with the font in use.
                    let badge = format!("{} · {:.1} pt", run.font_name, run.font_size);
                    let badge_pos = pos2(edit_rect.left(), edit_rect.top() - 4.0);
                    let galley = ui.painter().layout_no_wrap(badge, FontId::proportional(11.0), Color32::WHITE);
                    let badge_rect = Rect::from_min_size(badge_pos - vec2(0.0, galley.size().y + 6.0), galley.size() + vec2(12.0, 6.0));
                    ui.painter().rect_filled(badge_rect, 4.0, ACCENT);
                    ui.painter().galley(badge_rect.min + vec2(6.0, 3.0), galley, Color32::WHITE);

                    if ed.request_focus {
                        te.request_focus();
                        ed.request_focus = false;
                    } else if te.lost_focus() {
                        if ui.input(|i| i.key_pressed(Key::Escape)) {
                            actions.push(Action::CancelEdit);
                        } else {
                            actions.push(Action::ApplyEdit {
                                page,
                                op_index: ed.op_index,
                                text: ed.text.clone(),
                            });
                        }
                    }
                }
            }
            current_page = best_visible.1;

            // Free the images of pages far from the screen (thumbnails stay
            // and are used as placeholders).
            let (first, last) = shown;
            for p in 0..doc.page_count() {
                let near = first != usize::MAX && p + 2 >= first && p <= last + 2;
                let on_screen = first != usize::MAX && p >= first && p <= last;
                if !on_screen {
                    doc.details[p] = None;
                    doc.detail_pending[p] = None;
                }
                if !near && doc.pages[p].is_some() {
                    doc.pages[p] = None;
                    doc.requested.retain(|k| !(k.0 == p && k.1 == Kind::Page));
                }
            }
        });

        self.scroll_offset = output.state.clamped_offset();
        self.current_page = current_page;
        self.hover_info = hover_info;
    }

    fn toast_ui(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        let Some(toast) = &mut self.toast else { return };
        if toast.until == 0.0 {
            toast.until = now + if toast.error { 6.0 } else { 3.5 };
        }
        if now > toast.until {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        let (bg, icon) = if toast.error { (DANGER, icons::WARNING) } else { (SUCCESS, icons::CHECK_CIRCLE) };
        egui::Area::new(Id::unique("toast"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -48.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(bg)
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(14, 9))
                    .shadow(Shadow {
                        offset: [0, 4],
                        blur: 16,
                        spread: 0,
                        color: Color32::from_black_alpha(70),
                    })
                    .show(ui, |ui| {
                        ui.set_max_width(520.0);
                        ui.label(RichText::new(format!("{icon}  {}", toast.text)).color(Color32::WHITE));
                    });
            });
    }

    fn unsaved_modal(&mut self, ctx: &egui::Context) {
        if self.pending.is_none() {
            return;
        }
        enum Choice {
            Save,
            Discard,
            Cancel,
        }
        let mut choice = None;
        egui::Modal::new(Id::unique("unsaved")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading("Modifications non enregistrées");
            ui.add_space(6.0);
            ui.label("Voulez-vous enregistrer les modifications apportées au document ?");
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let save = egui::Button::new(RichText::new("Enregistrer").color(Color32::WHITE)).fill(ACCENT);
                if ui.add(save).clicked() {
                    choice = Some(Choice::Save);
                }
                if ui.button("Ne pas enregistrer").clicked() {
                    choice = Some(Choice::Discard);
                }
                if ui.button("Annuler").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    choice = Some(Choice::Cancel);
                }
            });
        });
        let proceed = match choice {
            None => return,
            Some(Choice::Cancel) => false,
            Some(Choice::Save) => self.save(false),
            Some(Choice::Discard) => true,
        };
        let pending = self.pending.take();
        if !proceed {
            return;
        }
        match pending {
            Some(Pending::Open(path)) => self.do_open(path),
            Some(Pending::Close) => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            None => {}
        }
    }
}

impl eframe::App for PdfEditorApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_renderer(&ctx);
        self.handle_input(&ctx);

        // Window title.
        let title = match &self.doc {
            Some(d) => format!("{}{} — PDF Studio", if d.dirty { "● " } else { "" }, d.name),
            None => "PDF Studio".into(),
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));

        let panel_fill = ui.visuals().panel_fill;
        egui::Panel::top("toolbar")
            .frame(Frame::new().fill(panel_fill).inner_margin(Margin::symmetric(12, 8)))
            .show(ui, |ui| self.toolbar(ui));
        egui::Panel::bottom("status")
            .frame(Frame::new().fill(panel_fill).inner_margin(Margin::symmetric(12, 4)))
            .show(ui, |ui| self.status_bar(ui));

        if self.doc.is_some() {
            egui::Panel::left("thumbs")
                .resizable(false)
                .exact_size(THUMB_W + 36.0)
                .frame(Frame::new().fill(panel_fill).inner_margin(Margin::symmetric(4, 4)))
                .show(ui, |ui| self.thumbnails(ui));
            egui::Panel::right("side")
                .resizable(true)
                .default_size(300.0)
                .size_range(220.0..=520.0)
                .frame(Frame::new().fill(panel_fill).inner_margin(Margin::symmetric(10, 6)))
                .show(ui, |ui| self.side_panel(ui));
        }

        let canvas = if self.dark { Color32::from_rgb(30, 31, 36) } else { Color32::from_rgb(228, 230, 237) };
        egui::CentralPanel::default()
            .frame(Frame::new().fill(canvas))
            .show(ui, |ui| {
                if self.doc.is_some() {
                    self.viewer(ui);
                } else {
                    self.welcome(ui);
                }
            });

        self.process_actions();
        self.toast_ui(&ctx);
        self.unsaved_modal(&ctx);
    }
}

// ----------------------------------------------------------------------
// Helpers
// ----------------------------------------------------------------------

fn unit_uv() -> Rect {
    Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0))
}

fn apply_style(ctx: &egui::Context, dark: bool) {
    let theme = if dark { egui::Theme::Dark } else { egui::Theme::Light };
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.selection.bg_fill = ACCENT.gamma_multiply(if dark { 0.7 } else { 0.85 });
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    v.hyperlink_color = ACCENT;
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(6);
    }
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    v.widgets.active.bg_fill = ACCENT;
    if !dark {
        v.panel_fill = Color32::from_rgb(250, 250, 252);
        v.faint_bg_color = Color32::from_rgb(241, 242, 247);
    }
    ctx.set_visuals_of(theme, v);
    ctx.set_theme(theme);
    ctx.all_styles_mut(|s| {
        s.spacing.button_padding = vec2(9.0, 4.0);
        s.spacing.item_spacing = vec2(7.0, 6.0);
    });
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

fn chars_eq(a: char, b: char, case_sensitive: bool) -> bool {
    a == b || (!case_sensitive && a.to_lowercase().eq(b.to_lowercase()))
}

/// Byte range of the first match of `needle` in `hay` at or after `from`.
fn find_match(hay: &str, needle: &str, case_sensitive: bool, from: usize) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    for (start, _) in hay[from..].char_indices().map(|(i, c)| (i + from, c)) {
        let mut hay_chars = hay[start..].char_indices();
        let mut end = start;
        let mut ok = true;
        for n in needle.chars() {
            match hay_chars.next() {
                Some((i, h)) if chars_eq(h, n, case_sensitive) => end = start + i + h.len_utf8(),
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            return Some((start, end));
        }
    }
    None
}

fn replace_matches(hay: &str, needle: &str, with: &str, case_sensitive: bool) -> String {
    let mut out = String::new();
    let mut pos = 0;
    while let Some((s, e)) = find_match(hay, needle, case_sensitive, pos) {
        out.push_str(&hay[pos..s]);
        out.push_str(with);
        pos = e;
    }
    out.push_str(&hay[pos..]);
    out
}

fn highlight(ui: &Ui, text: &str, needle: &str, case_sensitive: bool) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};
    let mut job = LayoutJob::default();
    let normal = TextFormat {
        font_id: FontId::proportional(13.0),
        color: ui.visuals().text_color(),
        ..Default::default()
    };
    let strong = TextFormat {
        background: ACCENT.gamma_multiply(0.35),
        color: ui.visuals().strong_text_color(),
        ..normal.clone()
    };
    let mut pos = 0;
    while let Some((s, e)) = find_match(text, needle, case_sensitive, pos) {
        job.append(&text[pos..s], 0.0, normal.clone());
        job.append(&text[s..e], 0.0, strong.clone());
        pos = e;
    }
    job.append(&text[pos..], 0.0, normal);
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_insensitive_replace() {
        assert_eq!(replace_matches("Été et ÉTÉ", "été", "hiver", false), "hiver et hiver");
        assert_eq!(replace_matches("Été et ÉTÉ", "été", "hiver", true), "Été et ÉTÉ");
        assert_eq!(replace_matches("abc", "b", "", true), "ac");
    }
}
