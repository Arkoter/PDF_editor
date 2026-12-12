//! Interface tests: the application is driven without a window (egui_kittest)
//! on a small generated PDF: editing, the formatting bar, undo and saving.

use super::*;
use eframe::egui::{Event, Key, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use egui_phosphor::regular as icons;
use lopdf::content::{Content, Operation};
use lopdf::{Object, Stream, dictionary};
use std::path::Path;

/// A fresh folder holding a one-page PDF: "Bonjour le monde" in Helvetica 24 pt.
fn sample_pdf(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pdf-editor-ui-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
    });
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 24.into()]),
            Operation::new("Td", vec![100.into(), 600.into()]),
            Operation::new("Tj", vec![Object::string_literal("Bonjour le monde")]),
            Operation::new("ET", vec![]),
        ],
    };
    let content = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => content,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
    });
    doc.objects.insert(
        pages,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let path = dir.join("sample.pdf");
    doc.save(&path).unwrap();
    path
}

fn open(path: &Path) -> Harness<'static, PdfEditorApp> {
    let path = path.to_path_buf();
    let mut h = Harness::builder()
        .with_size(vec2(1280.0, 860.0))
        .build_eframe(move |cc| PdfEditorApp::new(cc, Some(path)));
    h.run_steps(3);
    h
}

fn first_run(h: &Harness<'_, PdfEditorApp>) -> TextRun {
    h.state().doc.as_ref().unwrap().runs[0][0].clone()
}

/// Click the run in the list of texts of the page: opens the inline editor.
fn start_editing(h: &mut Harness<'_, PdfEditorApp>) {
    let text = first_run(h).text;
    h.get_by_label(&text).click();
    h.run_steps(3);
    assert!(h.state().editing.is_some(), "the editor did not open");
}

/// Press and release the mouse at `pos`.
fn click_at(h: &mut Harness<'_, PdfEditorApp>, pos: egui::Pos2) {
    h.hover_at(pos);
    h.run_steps(1);
    h.drag_at(pos);
    h.run_steps(1);
    h.drop_at(pos);
    h.run_steps(2);
}

#[test]
fn formatting_bar_restyles_the_text() {
    let path = sample_pdf("restyle");
    let mut h = open(&path);
    start_editing(&mut h);

    // Clicking in the bar does not end the edit.
    h.get_by_label(icons::TEXT_B).click();
    h.run_steps(2);
    let ed = h.state().editing.as_ref().expect("the bar closed the editor");
    assert!(ed.style.bold);

    h.get_by_label(icons::CHECK).click();
    h.run_steps(2);
    assert!(h.state().editing.is_none());
    let run = first_run(&h);
    assert_eq!(run.text, "Bonjour le monde");
    assert_eq!(run.font_name, "Helvetica-Bold");
    let doc = h.state().doc.as_ref().unwrap();
    assert!(doc.dirty);
    assert_eq!(doc.undo.len(), 1);

    h.state_mut().undo();
    assert_eq!(first_run(&h).font_name, "Helvetica");
    h.state_mut().redo();
    assert_eq!(first_run(&h).font_name, "Helvetica-Bold");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn escape_cancels_the_edit() {
    let path = sample_pdf("escape");
    let mut h = open(&path);
    start_editing(&mut h);
    h.event(Event::Text(" !".into()));
    h.run_steps(2);
    assert_ne!(
        h.state().editing.as_ref().unwrap().text,
        "Bonjour le monde",
        "typing did not reach the editor"
    );
    h.key_press(Key::Escape);
    h.run_steps(2);
    assert!(h.state().editing.is_none());
    assert_eq!(first_run(&h).text, "Bonjour le monde");
    assert!(h.state().doc.as_ref().unwrap().undo.is_empty());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// A click outside the editor applies the edit; saving writes it to the file.
#[test]
fn click_outside_applies_and_save_writes_it() {
    let path = sample_pdf("outside");
    let mut h = open(&path);
    start_editing(&mut h);
    h.event(Event::Text(" !".into()));
    h.run_steps(2);
    let typed = h.state().editing.as_ref().unwrap().text.clone();

    // In the viewer, left of the page.
    click_at(&mut h, pos2(165.0, 780.0));
    assert!(h.state().editing.is_none(), "the click outside did not apply the edit");
    assert_eq!(first_run(&h).text, typed);

    assert!(h.state_mut().save(false));
    assert!(!h.state().doc.as_ref().unwrap().dirty);
    let saved = Document::load(&path).unwrap();
    let page = *saved.get_pages().values().next().unwrap();
    assert_eq!(crate::engine::page_runs(&saved, page)[0].text, typed);
    // Nothing but the PDF in the folder: the temporary file was renamed.
    let files: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(files, ["sample.pdf"]);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// The toolbar keeps as many labels as fit: all of them in the default window
/// (even in French, whose labels are longer), those of the main buttons in a
/// smaller one, none in a narrow one.
#[test]
fn toolbar_keeps_the_labels_that_fit() {
    use crate::i18n::T;
    let path = sample_pdf("toolbar");
    let labelled = |icon: &str, text: T| format!("{icon}  {text}");
    for (width, open_label, boxes_label) in [(1280.0, true, true), (1000.0, true, false), (700.0, false, false)] {
        let p = path.clone();
        let mut h = Harness::builder()
            .with_size(vec2(width, 860.0))
            .build_eframe(move |cc| PdfEditorApp::new(cc, Some(p)));
        // A few frames: each width not measured yet is tried once.
        h.run_steps(6);
        let shown = |label: String| h.query_by_label(&label).is_some();
        assert_eq!(
            shown(labelled(icons::FOLDER_OPEN, T::Open)),
            open_label,
            "{width} px: label of Open"
        );
        assert_eq!(
            shown(labelled(icons::BOUNDING_BOX, T::TextBoxes)),
            boxes_label,
            "{width} px: label of Text boxes"
        );
        if !open_label {
            assert!(shown(icons::FOLDER_OPEN.to_string()), "{width} px: icon of Open");
        }
    }
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
