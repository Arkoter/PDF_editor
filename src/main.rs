#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod engine;
mod fonts;
mod history;
mod i18n;
mod render;
mod search;

#[cfg(test)]
mod fixtures;

use eframe::egui;

fn main() -> eframe::Result {
    // Index the installed fonts in the background: needed when an edit uses
    // characters missing from the font embedded in the PDF.
    std::thread::spawn(|| fonts::system_fonts().len());
    let initial = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("PDF Studio")
            .with_inner_size([1280.0, 860.0])
            .with_min_inner_size([760.0, 480.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "PDF Studio",
        options,
        Box::new(move |cc| Ok(Box::new(app::PdfEditorApp::new(cc, initial)))),
    )
}
