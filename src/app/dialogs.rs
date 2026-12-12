//! Notifications (toasts) and the "unsaved changes" dialog.

use super::style::{ACCENT, DANGER, SUCCESS};
use super::{PdfEditorApp, Pending};
use crate::i18n::T;
use eframe::egui::{self, Align2, Color32, Frame, Id, Key, Margin, RichText, Shadow, vec2};
use egui_phosphor::regular as icons;

impl PdfEditorApp {
    pub(super) fn toast_ui(&mut self, ctx: &egui::Context) {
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
        let (bg, icon) = if toast.error {
            (DANGER, icons::WARNING)
        } else {
            (SUCCESS, icons::CHECK_CIRCLE)
        };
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

    pub(super) fn unsaved_modal(&mut self, ctx: &egui::Context) {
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
            ui.heading(T::UnsavedTitle.get());
            ui.add_space(6.0);
            ui.label(T::UnsavedQuestion.get());
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let save = egui::Button::new(RichText::new(T::Save.get()).color(Color32::WHITE)).fill(ACCENT);
                if ui.add(save).clicked() {
                    choice = Some(Choice::Save);
                }
                if ui.button(T::DontSave.get()).clicked() {
                    choice = Some(Choice::Discard);
                }
                if ui.button(T::Cancel.get()).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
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
