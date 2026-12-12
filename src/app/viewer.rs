//! The central area: the pages, their text boxes and the inline editor, or
//! the welcome card when no document is open.

use super::style::ACCENT;
use super::{Action, Editing, MARGIN, MAX_PAGE_PIXELS, MAX_PAGE_SIDE, OpenDoc, PAGE_GAP, PdfEditorApp, ZOOM_SETTLE};
use crate::engine::{FontChoice, StandardFamily, TextRun};
use crate::fonts;
use crate::i18n::T;
use crate::render::{self, Kind, Region, Renderer, Request};
use crate::search::truncate;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Key, Margin, Rect, RichText, ScrollArea, Sense,
    Shadow, Stroke, TextEdit, Ui, Vec2, pos2, vec2,
};
use egui_phosphor::regular as icons;

/// What a page needs to be drawn this frame.
struct PageView {
    page: usize,
    /// Where the page is on screen.
    rect: Rect,
    /// The visible part of the viewer.
    clip: Rect,
    zoom: f32,
}

impl PageView {
    /// On-screen rectangle of a box in PDF user space.
    fn to_screen(&self, doc: &OpenDoc, bbox: [f64; 4]) -> Rect {
        let r = doc.geoms[self.page].rect_to_view(bbox);
        Rect::from_min_max(
            self.rect.min + vec2(r[0] as f32, r[1] as f32) * self.zoom,
            self.rect.min + vec2(r[2] as f32, r[3] as f32) * self.zoom,
        )
    }
}

impl PdfEditorApp {
    pub(super) fn set_zoom(&mut self, zoom: f32) {
        let zoom = zoom.clamp(0.25, 5.0);
        if (zoom - self.zoom).abs() > f32::EPSILON {
            self.pending_scroll = Some(self.scroll_offset.y * zoom / self.zoom);
            self.zoom = zoom;
        }
    }

    /// Width of the widest page, in points.
    fn widest_page(&self) -> f32 {
        self.doc.as_ref().map_or(1.0, |d| {
            d.geoms.iter().map(|g| g.view_size().0 as f32).fold(1.0, f32::max)
        })
    }

    pub(super) fn fit_width(&mut self) {
        if self.doc.is_some() {
            self.set_zoom((self.viewer_width - 2.0 * MARGIN - 16.0) / self.widest_page());
        }
    }

    /// Top of a page in the scrolled content.
    pub(super) fn page_top(&self, page: usize) -> f32 {
        let Some(doc) = &self.doc else { return 0.0 };
        MARGIN
            + doc.geoms[..page]
                .iter()
                .map(|g| g.view_size().1 as f32 * self.zoom + PAGE_GAP)
                .sum::<f32>()
    }

    pub(super) fn welcome(&mut self, ui: &mut Ui) {
        let rect = ui.max_rect();
        let card = Rect::from_center_size(rect.center(), vec2(460.0, 280.0));
        let hovering_file = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let resp = ui.interact(card, Id::unique("welcome_card"), Sense::click());
        let painter = ui.painter();
        let v = ui.visuals();
        let border = if hovering_file || resp.hovered() {
            ACCENT
        } else {
            v.weak_text_color()
        };
        painter.rect(
            card,
            16.0,
            v.panel_fill,
            Stroke::new(2.0, border),
            egui::StrokeKind::Inside,
        );
        let c = card.center();
        let lines = [
            (-70.0, icons::FILE_PDF, 64.0, ACCENT),
            (5.0, T::DropPdfHere.get(), 24.0, v.strong_text_color()),
            (40.0, T::OrClickToChoose.get(), 15.0, v.weak_text_color()),
            (95.0, T::WelcomeShortcuts.get(), 12.0, v.weak_text_color()),
        ];
        for (dy, text, size, color) in lines {
            painter.text(
                c + vec2(0.0, dy),
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(size),
                color,
            );
        }
        if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            self.request_open(None);
        }
    }

    pub(super) fn viewer(&mut self, ui: &mut Ui) {
        let ppp = ui.ctx().pixels_per_point();
        let max_side = ui.ctx().input(|i| i.max_texture_side) as f32;
        self.viewer_width = ui.available_width();
        if std::mem::take(&mut self.fit_pending) {
            // Fit the widest page, without enlarging small documents too much.
            self.zoom = ((self.viewer_width - 2.0 * MARGIN - 16.0) / self.widest_page()).clamp(0.25, 1.5);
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
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(ZOOM_SETTLE));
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

            for (page, &size) in sizes.iter().enumerate() {
                let rect = Rect::from_min_size(pos2(snap(content.center().x - size.x / 2.0), snap(y)), size);
                y += size.y + PAGE_GAP;
                if !clip.intersects(rect.expand(PAGE_GAP)) {
                    continue;
                }
                shown = (shown.0.min(page), page);
                let visible = rect.intersect(clip).height();
                if visible > best_visible.0 {
                    best_visible = (visible, page);
                }
                let view = PageView { page, rect, clip, zoom };

                paint_page(ui, doc, &view);
                request_renders(doc, renderer, &view, ppp, max_side, settled);

                // Text boxes.
                let painter = ui.painter().with_clip_rect(rect.intersect(clip));
                for (index, run) in doc.runs[page].iter().enumerate() {
                    let r = view.to_screen(doc, run.bbox).expand(1.5);
                    let is_editing = editing.as_ref().is_some_and(|e| e.page == page && e.id == run.id);
                    if is_editing || !clip.intersects(r) {
                        continue;
                    }
                    // A form drawn twice gives two runs with the same id: the index tells them apart.
                    let resp = ui.interact(r, Id::unique(("run", page, index)), Sense::click());
                    if resp.hovered() {
                        painter.rect(
                            r,
                            2.0,
                            ACCENT.gamma_multiply(0.15),
                            Stroke::new(1.5, ACCENT),
                            egui::StrokeKind::Outside,
                        );
                        hover_info = Some(run_info(run));
                    } else if selected == Some((page, run.id)) {
                        painter.rect(
                            r,
                            2.0,
                            ACCENT.gamma_multiply(0.10),
                            Stroke::new(1.5, ACCENT),
                            egui::StrokeKind::Outside,
                        );
                    } else if show_boxes {
                        painter.rect_stroke(
                            r,
                            2.0,
                            Stroke::new(1.0, ACCENT.gamma_multiply(0.45)),
                            egui::StrokeKind::Outside,
                        );
                    }
                    let cursor = if run.editable {
                        CursorIcon::Text
                    } else {
                        CursorIcon::NotAllowed
                    };
                    if resp.on_hover_cursor(cursor).clicked() {
                        actions.push(Action::StartEdit { page, id: run.id });
                    }
                }

                if let Some(ed) = editing.as_mut().filter(|e| e.page == page) {
                    match doc.run(page, ed.id) {
                        Some(run) => inline_editor(ui, ed, run, view.to_screen(doc, run.bbox), zoom, actions),
                        None => *editing = None,
                    }
                }
            }
            current_page = best_visible.1;
            release_far_pages(doc, shown);
        });

        self.scroll_offset = output.state.clamped_offset();
        self.current_page = current_page;
        self.hover_info = hover_info;
    }
}

/// Status bar text for a hovered run.
fn run_info(run: &TextRun) -> String {
    let mut info = format!("{} · {:.1} pt", run.font_name, run.font_size);
    if !run.editable {
        info += " · ";
        info += T::NotEditable.get();
    }
    if run.in_form() {
        info += " · ";
        info += T::SharedElement.get();
    }
    info
}

/// The page, its shadow, its best image and its number.
fn paint_page(ui: &Ui, doc: &OpenDoc, view: &PageView) {
    let (page, rect) = (view.page, view.rect);
    let painter = ui.painter();
    painter.add(
        Shadow {
            offset: [0, 4],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(60),
        }
        .as_shape(rect, CornerRadius::ZERO),
    );
    painter.rect_filled(rect, 0.0, Color32::WHITE);
    let page_painter = painter.with_clip_rect(rect.intersect(view.clip));
    match (&doc.pages[page], &doc.thumbs[page]) {
        (Some(t), _) | (None, Some(t)) => t.paint(&page_painter, rect, view.zoom),
        (None, None) => {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                T::Rendering.get(),
                FontId::proportional(14.0),
                Color32::GRAY,
            );
        }
    }
    // High resolution rendering of the visible part, when zoomed in.
    let base_scale = doc.pages[page].as_ref().map_or(0.0, |t| t.scale);
    if let Some(d) = doc.details[page].as_ref().filter(|d| d.scale > base_scale) {
        d.paint(&page_painter, rect, view.zoom);
    }
    painter.text(
        pos2(rect.center().x, rect.bottom() + 6.0),
        Align2::CENTER_TOP,
        format!("{}", page + 1),
        FontId::proportional(11.0),
        ui.visuals().weak_text_color(),
    );
}

/// Ask for a sharper rendering when needed: exactly one texel per screen
/// pixel, the whole page if it is not too large, otherwise the page at a lower
/// resolution plus its visible part at full resolution.
fn request_renders(doc: &mut OpenDoc, renderer: &Renderer, view: &PageView, ppp: f32, max_side: f32, settled: bool) {
    let page = view.page;
    let (pw, ph) = doc.geoms[page].view_size();
    let (pw, ph) = (pw as f32, ph as f32);
    let scale = ((view.zoom * ppp * 1000.0).round() / 1000.0).max(0.05);
    let cap = (MAX_PAGE_SIDE.min(max_side - 2.0) / pw.max(ph)).min((MAX_PAGE_PIXELS / (pw * ph)).sqrt());
    let base = scale.min(cap);
    let generation = doc.generation;
    let needs = doc.pages[page]
        .as_ref()
        .is_none_or(|t| t.generation != generation || (t.scale - base).abs() > 1e-3);
    if needs
        && (settled || doc.pages[page].is_none())
        && doc.requested.insert((page, Kind::Page, generation, base.to_bits()))
    {
        renderer.render(Request {
            generation,
            page,
            scale: base,
            kind: Kind::Page,
            region: None,
        });
    }

    if scale <= base * 1.001 {
        doc.details[page] = None;
        return;
    }
    let vis = view.rect.intersect(view.clip);
    if !settled || vis.width() <= 0.0 || vis.height() <= 0.0 {
        return;
    }
    let f = scale / view.zoom; // pixels per point
    let full = render::page_pixels(pw as f64, ph as f64, scale);
    let lo = (vis.min - view.rect.min) * f;
    let hi = (vis.max - view.rect.min) * f;
    let need: Region = [
        lo.x.floor().max(0.0) as u32,
        lo.y.floor().max(0.0) as u32,
        (hi.x.ceil() as u32).min(full[0]),
        (hi.y.ceil() as u32).min(full[1]),
    ];
    let covers = |r: &Region| r[0] <= need[0] && r[1] <= need[1] && r[2] >= need[2] && r[3] >= need[3];
    let have = doc.details[page]
        .as_ref()
        .is_some_and(|t| t.generation == generation && t.scale == scale && covers(&t.region()));
    let pending = doc.detail_pending[page].is_some_and(|(g, s, r)| g == generation && s == scale && covers(&r));
    if have || pending || need[2] <= need[0] || need[3] <= need[1] {
        return;
    }
    // Render a margin around the visible part so that scrolling a little does
    // not need a new image.
    let limit = (max_side - 2.0) as u32;
    let (mx, my) = ((need[2] - need[0]) / 4, (need[3] - need[1]) / 4);
    let x0 = need[0].saturating_sub(mx);
    let y0 = need[1].saturating_sub(my);
    let region = [
        x0,
        y0,
        (need[2] + mx).min(full[0]).min(x0 + limit),
        (need[3] + my).min(full[1]).min(y0 + limit),
    ];
    doc.detail_pending[page] = Some((generation, scale, region));
    renderer.render(Request {
        generation,
        page,
        scale,
        kind: Kind::Detail,
        region: Some(region),
    });
}

/// Text field drawn over the run being edited (`r`: the run on screen), with
/// the formatting bar above it.
///
/// The edit is applied with Enter, the ✓ button or a click elsewhere, and
/// cancelled with Escape or the ✕ button.
fn inline_editor(ui: &mut Ui, ed: &mut Editing, run: &TextRun, r: Rect, zoom: f32, actions: &mut Vec<Action>) {
    // Before the bar is drawn: Escape or a click may close one of its popups.
    let popup_open = egui::Popup::is_any_open(ui.ctx());
    let size_pt = (ed.font_size * ed.style.scale) as f32;
    let font_px = (size_pt * zoom).clamp(9.0, 160.0);
    let [red, green, blue] = ed.style.color.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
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
            .text_color(Color32::from_rgb(red, green, blue))
            .background_color(Color32::WHITE)
            .margin(Margin::symmetric(5, 4))
            .desired_width(w),
    );
    ui.painter()
        .rect_stroke(edit_rect, 4.0, Stroke::new(2.0, ACCENT), egui::StrokeKind::Outside);

    let bar = egui::Area::new(Id::unique("format_bar"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos2(edit_rect.left(), edit_rect.top() - 6.0))
        .pivot(Align2::LEFT_BOTTOM)
        .show(ui.ctx(), |ui| format_bar(ui, ed, run));

    if ed.request_focus {
        te.request_focus();
        ed.request_focus = false;
    }
    let (enter, escape, press) = ui.input(|i| {
        let press = i.pointer.any_pressed().then(|| i.pointer.interact_pos()).flatten();
        (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape), press)
    });
    let outside = press.is_some_and(|p| !edit_rect.contains(p) && !bar.response.rect.contains(p));
    let cancel = bar.inner == Some(false) || (escape && !popup_open);
    let apply = bar.inner == Some(true) || (te.lost_focus() && enter) || (outside && !popup_open);
    if cancel {
        actions.push(Action::CancelEdit);
    } else if apply {
        actions.push(Action::ApplyEdit {
            page: ed.page,
            id: ed.id,
            text: ed.text.clone(),
            style: ed.changed_style(),
        });
    }
}

/// Font, weight, slant, size and colour of the edited text, and the buttons
/// to apply or cancel. Returns `Some(true)` to apply, `Some(false)` to cancel.
fn format_bar(ui: &mut Ui, ed: &mut Editing, run: &TextRun) -> Option<bool> {
    let mut command = None;
    Frame::popup(ui.style())
        .inner_margin(Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                font_menu(ui, ed, run);
                ui.toggle_value(&mut ed.style.bold, RichText::new(icons::TEXT_B).strong())
                    .on_hover_text(T::Bold.get());
                ui.toggle_value(&mut ed.style.italic, icons::TEXT_ITALIC)
                    .on_hover_text(T::Italic.get());
                let mut size = ed.font_size * ed.style.scale;
                let drag = egui::DragValue::new(&mut size)
                    .range(1.0..=999.0)
                    .speed(0.1)
                    .fixed_decimals(1)
                    .suffix(" pt");
                if ui.add(drag).on_hover_text(T::FontSize.get()).changed() && ed.font_size > 0.0 {
                    // Back to the original size: no change (not a rounding of it).
                    ed.style.scale = if (size - ed.font_size).abs() < 0.05 {
                        1.0
                    } else {
                        size / ed.font_size
                    };
                }
                ui.color_edit_button_rgb(&mut ed.style.color)
                    .on_hover_text(T::TextColor.get());
                if run.in_form() {
                    ui.label(RichText::new(icons::STACK).color(ACCENT))
                        .on_hover_text(T::SharedElementHint.get());
                }
                ui.separator();
                if ui.button(icons::CHECK).on_hover_text(T::ApplyEdit.get()).clicked() {
                    command = Some(true);
                }
                if ui.button(icons::X).on_hover_text(T::CancelEdit.get()).clicked() {
                    command = Some(false);
                }
            });
        });
    command
}

fn font_label(font: &FontChoice, run: &TextRun) -> String {
    match font {
        FontChoice::Original => T::FontOriginal.fill(&[&run.font_name]),
        FontChoice::Standard(family) => T::StandardFont.fill(&[&family.name()]),
        FontChoice::System(family) => family.clone(),
    }
}

/// Choice of the font: the original one, a standard PDF font or an installed one.
fn font_menu(ui: &mut Ui, ed: &mut Editing, run: &TextRun) {
    egui::ComboBox::from_id_salt("format_font")
        .selected_text(truncate(&font_label(&ed.style.font, run), 26))
        .width(180.0)
        .height(360.0)
        .show_ui(ui, |ui| {
            let mut choice = |ui: &mut Ui, font: FontChoice| {
                let label = font_label(&font, run);
                ui.selectable_value(&mut ed.style.font, font, label);
            };
            choice(ui, FontChoice::Original);
            ui.separator();
            for family in StandardFamily::ALL {
                choice(ui, FontChoice::Standard(family));
            }
            ui.separator();
            for family in fonts::families() {
                choice(ui, FontChoice::System(family.clone()));
            }
        })
        .response
        .on_hover_text(T::Font.get());
}

/// Free the images of pages far from the screen (thumbnails stay and are used
/// as placeholders). `shown`: the first and last pages drawn this frame.
fn release_far_pages(doc: &mut OpenDoc, (first, last): (usize, usize)) {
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
}
