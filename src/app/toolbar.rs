//! Toolbar (top) and status bar (bottom).

use super::PdfEditorApp;
use super::style::{ACCENT, apply_style};
use crate::i18n::{self, Lang, T};
use eframe::egui::{self, Align, RichText, Ui};
use egui_phosphor::regular as icons;

impl PdfEditorApp {
    pub(super) fn toolbar(&mut self, ui: &mut Ui) {
        // Room kept on the right for the language, the theme button and some of the file name.
        const RIGHT_RESERVE: f32 = 230.0;
        // The most labels that fit: a width not measured yet is tried (and
        // measured) once, the labels move to the tooltips when they do not fit.
        let room = ui.available_width() - RIGHT_RESERVE;
        let density = [Density::Full, Density::Primary]
            .into_iter()
            .find(|d| {
                let w = self.toolbar_widths[*d as usize];
                w == 0.0 || w <= room
            })
            .unwrap_or(Density::Icons);
        let label = |icon: &str, text: T, primary: bool| -> String {
            if density.shows(primary) {
                format!("{icon}  {text}")
            } else {
                icon.to_owned()
            }
        };
        let tip = |text: T, shortcut: &str, primary: bool| -> String {
            if density.shows(primary) {
                shortcut.to_owned()
            } else {
                format!("{text} ({shortcut})")
            }
        };
        let compact = density == Density::Icons;

        ui.horizontal_centered(|ui| {
            let left = ui.scope(|ui| {
                let logo_text = if density != Density::Full {
                    icons::NOTE_PENCIL.to_owned()
                } else {
                    format!("{}  PDF Studio", icons::NOTE_PENCIL)
                };
                let logo = ui.label(RichText::new(logo_text).strong().size(17.0).color(ACCENT));
                if density != Density::Full {
                    logo.on_hover_text("PDF Studio");
                }
                ui.add_space(if compact { 6.0 } else { 12.0 });

                if ui
                    .button(label(icons::FOLDER_OPEN, T::Open, true))
                    .on_hover_text(tip(T::Open, "Ctrl+O", true))
                    .clicked()
                {
                    self.request_open(None);
                }
                let has_doc = self.doc.is_some();
                let dirty = self.doc.as_ref().is_some_and(|d| d.dirty);
                if ui
                    .add_enabled(
                        has_doc,
                        egui::Button::new(label(icons::FLOPPY_DISK, T::Save, true)).selected(dirty),
                    )
                    .on_hover_text(tip(T::Save, "Ctrl+S", true))
                    .clicked()
                {
                    self.save(false);
                }
                if ui
                    .add_enabled(
                        has_doc,
                        egui::Button::new(label(icons::FLOPPY_DISK_BACK, T::SaveAs, false)),
                    )
                    .on_hover_text(tip(T::SaveAs, T::ShortcutSaveAs.get(), false))
                    .clicked()
                {
                    self.save(true);
                }
                ui.separator();

                let can_undo = self.doc.as_ref().is_some_and(|d| !d.undo.is_empty());
                let can_redo = self.doc.as_ref().is_some_and(|d| !d.redo.is_empty());
                if ui
                    .add_enabled(
                        can_undo,
                        egui::Button::new(label(icons::ARROW_COUNTER_CLOCKWISE, T::Undo, false)),
                    )
                    .on_hover_text(format!("{} (Ctrl+Z)", T::Undo))
                    .clicked()
                {
                    self.undo();
                }
                if ui
                    .add_enabled(
                        can_redo,
                        egui::Button::new(label(icons::ARROW_CLOCKWISE, T::Redo, false)),
                    )
                    .on_hover_text(format!("{} (Ctrl+Y)", T::Redo))
                    .clicked()
                {
                    self.redo();
                }
                ui.separator();

                ui.add_enabled_ui(has_doc, |ui| {
                    if ui
                        .button(icons::MAGNIFYING_GLASS_MINUS)
                        .on_hover_text(format!("{} (Ctrl+-)", T::ZoomOut))
                        .clicked()
                    {
                        self.set_zoom(self.zoom / 1.2);
                    }
                    ui.label(RichText::new(format!("{:>3.0} %", self.zoom * 100.0)).monospace());
                    if ui
                        .button(icons::MAGNIFYING_GLASS_PLUS)
                        .on_hover_text(format!("{} (Ctrl++)", T::ZoomIn))
                        .clicked()
                    {
                        self.set_zoom(self.zoom * 1.2);
                    }
                    if ui
                        .button(label(icons::ARROWS_OUT_LINE_HORIZONTAL, T::Fit, false))
                        .on_hover_text(T::FitWidth.get())
                        .clicked()
                    {
                        self.fit_width();
                    }
                    ui.separator();
                    ui.toggle_value(&mut self.show_boxes, label(icons::BOUNDING_BOX, T::TextBoxes, false))
                        .on_hover_text(T::TextBoxesHint.get());
                });
            });
            self.toolbar_widths[density as usize] = left.response.rect.width();

            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let icon = if self.dark { icons::SUN } else { icons::MOON };
                if ui.button(icon).on_hover_text(T::ToggleTheme.get()).clicked() {
                    self.dark = !self.dark;
                    apply_style(ui.ctx(), self.dark);
                }
                if language_selector(ui) {
                    // The labels changed length: measure the toolbar again.
                    self.toolbar_widths = [0.0; 3];
                }
                if let Some(doc) = &self.doc {
                    ui.add_space(8.0);
                    let title = if doc.dirty {
                        RichText::new(format!("{} {}", icons::DOT_OUTLINE, doc.name))
                            .strong()
                            .color(ACCENT)
                    } else {
                        RichText::new(&doc.name).strong()
                    };
                    // Truncated with "…" to the room left, so it never covers the buttons.
                    let hover = doc
                        .path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| doc.name.clone());
                    ui.add(egui::Label::new(title).truncate()).on_hover_text(hover);
                }
            });
        });
    }

    pub(super) fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let weak = ui.visuals().weak_text_color();
            match (&self.hover_info, &self.doc, &self.editing) {
                (_, _, Some(_)) => {
                    ui.label(RichText::new(format!("{}  {}", icons::PENCIL_SIMPLE, T::StatusEditing)).color(ACCENT));
                }
                (Some(info), _, _) => {
                    ui.label(RichText::new(info).color(weak));
                }
                (None, Some(_), _) => {
                    ui.label(RichText::new(T::StatusClickToEdit.get()).color(weak));
                }
                _ => {
                    ui.label(RichText::new(T::StatusNoDocument.get()).color(weak));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                if let Some(doc) = &self.doc {
                    ui.label(T::PageOf.fill(&[&(self.current_page + 1), &doc.page_count()]));
                    ui.separator();
                    let n: usize = doc.runs.iter().map(Vec::len).sum();
                    ui.label(RichText::new(T::TextBoxCount.fill(&[&n])).color(weak));
                }
            });
        });
    }
}

/// Returns whether the language was changed.
/// How many labels the toolbar shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Density {
    /// Icons only.
    Icons = 0,
    /// Labels on the main buttons (open, save).
    Primary = 1,
    /// Every label.
    Full = 2,
}

impl Density {
    /// Whether a button (`primary` or not) shows its label.
    fn shows(self, primary: bool) -> bool {
        self == Density::Full || (self == Density::Primary && primary)
    }
}

fn language_selector(ui: &mut Ui) -> bool {
    let mut lang = i18n::lang();
    egui::ComboBox::from_id_salt("language")
        .selected_text(lang.code())
        .width(52.0)
        .show_ui(ui, |ui| {
            for l in Lang::ALL {
                ui.selectable_value(&mut lang, l, l.code());
            }
        })
        .response
        .on_hover_text(T::Language.get());
    let changed = lang != i18n::lang();
    if changed {
        i18n::set_lang(lang);
    }
    changed
}
