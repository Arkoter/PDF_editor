//! The application window: state shared by the views, and the frame loop.
//!
//! * `document`: opening, saving, editing, undo / redo.
//! * `input`: keyboard shortcuts, dropped files, images from the renderer.
//! * `toolbar`, `panels`, `viewer`, `dialogs`: the parts of the window.
//! * `style`: colours and theme.

mod dialogs;
mod document;
mod input;
mod panels;
mod style;
mod toolbar;
mod viewer;

#[cfg(test)]
mod tests;

use crate::engine::{PageGeom, RunId, Style, TextRun};
use crate::history::Patch;
use crate::i18n;
use crate::render::{Kind, Region, Renderer};
use eframe::egui::{self, Color32, Frame, Margin, Rect, TextureHandle, Ui, Vec2, vec2};
use lopdf::{Document, ObjectId};
use std::collections::HashSet;
use std::path::PathBuf;
use style::apply_style;

const PAGE_GAP: f32 = 36.0;
const MARGIN: f32 = 32.0;
const THUMB_W: f32 = 112.0;
const MAX_UNDO: usize = 200;
/// Memory the undo steps may keep (they hold only the objects each edit changed).
const MAX_UNDO_BYTES: usize = 256 << 20;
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
        painter.image(self.tex.id(), rect, style::unit_uv(), Color32::WHITE);
    }

    /// The pixels of the page this image covers: `[x0, y0, x1, y1]`.
    fn region(&self) -> Region {
        [
            self.origin[0],
            self.origin[1],
            self.origin[0] + self.size[0] as u32,
            self.origin[1] + self.size[1] as u32,
        ]
    }
}

/// An undoable change: what restores the document, and the page it changed
/// (`None`: possibly all of them).
struct UndoEntry {
    patch: Patch,
    page: Option<usize>,
}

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

    fn run(&self, page: usize, id: RunId) -> Option<&TextRun> {
        self.runs.get(page)?.iter().find(|r| r.id == id)
    }
}

struct Editing {
    page: usize,
    id: RunId,
    text: String,
    original: String,
    /// Look chosen in the formatting bar, and the look of the run.
    style: Style,
    original_style: Style,
    /// Size of the run, in points (the bar shows it multiplied by `style.scale`).
    font_size: f64,
    request_focus: bool,
}

impl Editing {
    /// The new look of the text, if it was changed.
    fn changed_style(&self) -> Option<Style> {
        (self.style != self.original_style).then(|| self.style.clone())
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Texts,
    Search,
}

/// What to do once the user has answered the "unsaved changes" dialog.
enum Pending {
    Open(Option<PathBuf>),
    Close,
}

/// Requests made while drawing, carried out at the end of the frame.
enum Action {
    StartEdit {
        page: usize,
        id: RunId,
    },
    ApplyEdit {
        page: usize,
        id: RunId,
        text: String,
        style: Option<Style>,
    },
    CancelEdit,
    GoToPage(usize),
    GoToRun {
        page: usize,
        id: RunId,
    },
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
    /// Width the toolbar buttons take at each `toolbar::Density` (measured; 0: not yet),
    /// to show as many labels as fit.
    toolbar_widths: [f32; 3],
    dark: bool,
    editing: Option<Editing>,
    selected: Option<(usize, RunId)>,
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
        i18n::init_from_system();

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
            toolbar_widths: [0.0; 3],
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

    fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(Toast {
            text: text.into(),
            error,
            until: 0.0,
        });
    }

    fn process_actions(&mut self) {
        let actions = std::mem::take(&mut self.actions);
        // Apply edits first: starting a new edit must see the updated page.
        let mut edited_pages = HashSet::new();
        let mut edited_all = false;
        for a in &actions {
            if let Action::ApplyEdit { page, id, text, style } = a {
                let changed = self.editing.as_ref().is_some_and(|e| e.original != *text) || style.is_some();
                self.editing = None;
                if changed {
                    self.apply_edit(*page, *id, text, style.as_ref());
                    edited_pages.insert(*page);
                    // A form may be drawn on any page.
                    edited_all |= id.stream.is_some();
                }
            }
        }
        for a in actions {
            match a {
                Action::ApplyEdit { .. } => {}
                Action::CancelEdit => self.editing = None,
                Action::StartEdit { page, id } => {
                    if edited_all || edited_pages.contains(&page) {
                        continue; // operator indices may have moved: click again
                    }
                    let Some(run) = self.doc.as_ref().and_then(|d| d.run(page, id)) else {
                        continue;
                    };
                    if !run.editable {
                        self.notify(i18n::T::UnsupportedEncoding.get(), true);
                        continue;
                    }
                    let text = run.text.clone();
                    let style = Style::of(run);
                    let font_size = run.font_size;
                    self.selected = Some((page, id));
                    self.editing = Some(Editing {
                        page,
                        id,
                        original: text.clone(),
                        text,
                        original_style: style.clone(),
                        style,
                        font_size,
                        request_focus: true,
                    });
                }
                Action::GoToPage(p) => {
                    self.pending_scroll = Some(self.page_top(p) - MARGIN / 2.0);
                }
                Action::GoToRun { page, id } => {
                    let Some(doc) = &self.doc else { continue };
                    if let Some(run) = doc.run(page, id) {
                        let r = doc.geoms[page].rect_to_view(run.bbox);
                        let y = self.page_top(page) + r[1] as f32 * self.zoom;
                        self.pending_scroll = Some((y - 160.0).max(0.0));
                        self.selected = Some((page, id));
                    }
                }
            }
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

        let canvas = if self.dark {
            Color32::from_rgb(30, 31, 36)
        } else {
            Color32::from_rgb(228, 230, 237)
        };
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
