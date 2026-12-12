//! Side panels: page thumbnails (left), texts of the page and search (right).

use super::style::{ACCENT, unit_uv};
use super::{Action, PdfEditorApp, THUMB_W, Tab};
use crate::engine::TextRun;
use crate::i18n::T;
use crate::render::{Kind, Request};
use crate::search::{contains, find_match, truncate};
use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontId, Frame, Id, Margin, Rect, RichText, ScrollArea, Sense, Stroke,
    TextEdit, Ui, vec2,
};
use egui_phosphor::regular as icons;

impl PdfEditorApp {
    pub(super) fn thumbnails(&mut self, ui: &mut Ui) {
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
                        if let Some(t) = &doc.thumbs[page] {
                            painter.image(t.tex.id(), rect, unit_uv(), Color32::WHITE);
                        }
                        let stale = doc.thumbs[page].as_ref().is_none_or(|t| t.generation != doc.generation);
                        if stale && doc.requested.insert((page, Kind::Thumb, doc.generation, 0)) {
                            self.renderer.render(Request {
                                generation: doc.generation,
                                page,
                                scale: (THUMB_W * ppp / w as f32).max(0.05),
                                kind: Kind::Thumb,
                                region: None,
                            });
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
                    let color = if page == current {
                        ACCENT
                    } else {
                        ui.visuals().weak_text_color()
                    };
                    ui.label(RichText::new(format!("{}", page + 1)).small().color(color));
                });
                ui.add_space(6.0);
            }
        });
    }

    pub(super) fn side_panel(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.selectable_value(
                &mut self.tab,
                Tab::Texts,
                format!("{}  {}", icons::FILE_TEXT, T::TabPageTexts),
            );
            ui.selectable_value(
                &mut self.tab,
                Tab::Search,
                format!("{}  {}", icons::MAGNIFYING_GLASS, T::TabSearch),
            );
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
                .hint_text(T::FilterHint.get())
                .desired_width(f32::INFINITY),
        );
        ui.add_space(4.0);
        let runs: Vec<&TextRun> = doc.runs[page]
            .iter()
            .filter(|r| self.filter.is_empty() || contains(&r.text, &self.filter, false))
            .collect();
        ui.label(
            RichText::new(T::PageItems.fill(&[&(page + 1), &runs.len()]))
                .small()
                .color(ui.visuals().weak_text_color()),
        );
        if doc.runs[page].is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(T::NoEditableText.get()).color(ui.visuals().weak_text_color()));
            });
        }
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for run in runs {
                let selected = self.selected == Some((page, run.op_index));
                if run_row(ui, run, selected).clicked() {
                    self.actions.push(Action::GoToRun {
                        page,
                        op_index: run.op_index,
                    });
                    self.actions.push(Action::StartEdit {
                        page,
                        op_index: run.op_index,
                    });
                }
            }
        });
    }

    fn search_tab(&mut self, ui: &mut Ui) {
        egui::Grid::new("search_grid")
            .num_columns(2)
            .spacing([8.0, 8.0])
            .show(ui, |ui| {
                ui.label(T::Find.get());
                ui.add(
                    TextEdit::singleline(&mut self.find)
                        .id(Id::unique("find_field"))
                        .hint_text(T::FindHint.get())
                        .desired_width(f32::INFINITY),
                );
                ui.end_row();
                ui.label(T::Replace.get());
                ui.add(
                    TextEdit::singleline(&mut self.replace)
                        .hint_text(T::ReplaceHint.get())
                        .desired_width(f32::INFINITY),
                );
                ui.end_row();
            });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.case_sensitive, T::MatchCase.get());
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let enabled = !self.find.is_empty() && self.doc.is_some();
                let btn = egui::Button::new(RichText::new(T::ReplaceAll.get()).color(Color32::WHITE)).fill(ACCENT);
                if ui.add_enabled(enabled, btn).clicked() {
                    self.replace_all();
                }
            });
        });
        ui.separator();

        let Some(doc) = &self.doc else { return };
        if self.find.is_empty() {
            ui.label(RichText::new(T::TypeToSearch.get()).color(ui.visuals().weak_text_color()));
            return;
        }
        let results: Vec<(usize, &TextRun)> = doc
            .runs
            .iter()
            .enumerate()
            .flat_map(|(page, runs)| runs.iter().map(move |r| (page, r)))
            .filter(|(_, r)| contains(&r.text, &self.find, self.case_sensitive))
            .collect();
        ui.label(RichText::new(T::ResultCount.fill(&[&results.len()])).strong());
        ui.add_space(4.0);
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (page, run) in results {
                let selected = self.selected == Some((page, run.op_index));
                let resp = Frame::new()
                    .inner_margin(Margin::symmetric(8, 6))
                    .corner_radius(6)
                    .fill(if selected {
                        ACCENT.gamma_multiply(0.18)
                    } else {
                        ui.visuals().faint_bg_color
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(T::PageN.fill(&[&(page + 1)])).small().color(ACCENT));
                        ui.label(highlight(ui, &run.text, &self.find, self.case_sensitive));
                    })
                    .response
                    .interact(Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                if resp.clicked() {
                    self.actions.push(Action::GoToRun {
                        page,
                        op_index: run.op_index,
                    });
                }
                ui.add_space(2.0);
            }
        });
    }
}

/// One row of the list of texts: the text, then its font and size.
fn run_row(ui: &mut Ui, run: &TextRun, selected: bool) -> egui::Response {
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
        if run.editable {
            v.strong_text_color()
        } else {
            v.weak_text_color()
        },
    );
    painter.text(
        rect.left_bottom() + vec2(10.0, -3.0),
        Align2::LEFT_BOTTOM,
        format!("{} · {:.1} pt", run.font_name, run.font_size),
        FontId::proportional(10.0),
        v.weak_text_color(),
    );
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(&run.text)
}

/// `text` with the matches of `needle` highlighted.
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
