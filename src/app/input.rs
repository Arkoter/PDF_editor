//! Keyboard shortcuts, dropped files, closing the window, and the images
//! coming back from the renderer.

use super::{PageTex, PdfEditorApp, Pending, Tab};
use crate::i18n::T;
use crate::render::{Kind, Message};
use eframe::egui::{self, Id, Key, Modifiers, TextureOptions};
use std::path::PathBuf;

impl PdfEditorApp {
    /// Store the pages rendered since the last frame as textures.
    pub(super) fn poll_renderer(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.renderer.results.try_recv() {
            match msg {
                Message::LoadFailed(e) => self.notify(T::RenderFailed.fill(&[&e]), true),
                Message::Rendered(r) => {
                    let Some(doc) = &mut self.doc else { continue };
                    if r.generation != doc.generation || r.page >= doc.page_count() {
                        continue;
                    }
                    let image = egui::ColorImage::from_rgba_premultiplied(r.size, &r.rgba);
                    let tex = ctx.load_texture(format!("page-{}-{:?}", r.page, r.kind), image, TextureOptions::LINEAR);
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

    pub(super) fn handle_input(&mut self, ctx: &egui::Context) {
        // Files dropped on the window.
        let dropped: Option<PathBuf> = ctx.input(|i| {
            i.raw.dropped_files.iter().find_map(|f| {
                let p = f.path();
                (!p.as_os_str().is_empty()).then(|| p.to_path_buf())
            })
        });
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
}
