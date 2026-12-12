//! Tests on real documents: every PDF of the `tests/` folder (or of the folder
//! named by `PDF_FIXTURES`).
//!
//! That folder holds private files: it is listed in `.gitignore` and must never
//! be pushed. Without it (in CI for example), these tests check nothing and pass.
//!
//! * `cargo test fixtures -- --nocapture`: run them, with a summary per file.
//! * `cargo test fixtures::dump -- --ignored`: also write, for each file, page 1
//!   with every detected text box drawn in red, to `target/fixtures-out/`.

use crate::engine::{self, EditOutcome, TextRun};
use crate::render;
use crate::search;
use hayro::hayro_syntax::Pdf;
use lopdf::{Document, ObjectId};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;

/// Pages checked per document, to keep the tests fast on long files.
const MAX_PAGES: usize = 12;

struct Fixture {
    name: String,
    bytes: Vec<u8>,
}

impl Fixture {
    fn load(&self) -> Document {
        Document::load_mem(&self.bytes).unwrap_or_else(|e| panic!("lopdf cannot read it: {e}"))
    }
}

fn fixtures_dir() -> PathBuf {
    std::env::var_os("PDF_FIXTURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests"))
}

fn fixtures() -> Vec<Fixture> {
    let Ok(entries) = std::fs::read_dir(fixtures_dir()) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pdf")))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|p| Fixture {
            name: p.file_name().unwrap().to_string_lossy().into_owned(),
            bytes: std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())),
        })
        .collect()
}

fn out_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("fixtures-out");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run `check` on every fixture, then fail with the list of every file that
/// failed (a panic in one file does not hide the others).
fn for_each_fixture(test: &str, check: impl Fn(&Fixture)) {
    let all = fixtures();
    if all.is_empty() {
        eprintln!("[{test}] no PDF in {}: skipped", fixtures_dir().display());
        return;
    }
    let mut failures = Vec::new();
    for f in &all {
        if let Err(e) = catch_unwind(AssertUnwindSafe(|| check(f))) {
            let msg = e
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            failures.push(format!("  {}: {msg}", f.name));
        }
    }
    assert!(
        failures.is_empty(),
        "[{test}] {} of {} file(s) failed:\n{}",
        failures.len(),
        all.len(),
        failures.join("\n")
    );
}

fn page_ids(doc: &Document) -> Vec<ObjectId> {
    doc.get_pages().values().copied().collect()
}

fn texts(runs: &[TextRun]) -> Vec<String> {
    runs.iter().map(|r| r.text.clone()).collect()
}

/// Render page `index` of serialized PDF `bytes` at `scale`; returns the image size and its pixels.
fn render_page(bytes: Vec<u8>, index: usize, scale: f32) -> ([usize; 2], Vec<u8>) {
    let pdf = Pdf::new(Arc::new(bytes)).unwrap_or_else(|e| panic!("hayro cannot read it: {e:?}"));
    let page = pdf
        .pages()
        .get(index)
        .unwrap_or_else(|| panic!("hayro has no page {}", index + 1));
    let cache = hayro::RenderCache::new();
    let (_, size, rgba) = render::rasterize(page, &cache, &Default::default(), &Default::default(), scale, None);
    (size, rgba)
}

fn is_blank(rgba: &[u8]) -> bool {
    let (pixels, _) = rgba.as_chunks::<4>();
    pixels.iter().all(|p| p[0] > 250 && p[1] > 250 && p[2] > 250)
}

/// Runs a test edit can use: decoded, with some visible text.
fn editable(runs: &[TextRun]) -> impl Iterator<Item = &TextRun> {
    runs.iter().filter(|r| r.editable && r.text.trim().chars().count() >= 3)
}

#[test]
fn analyses_every_page() {
    for_each_fixture("analyses_every_page", |f| {
        let doc = f.load();
        let ids = page_ids(&doc);
        assert!(!ids.is_empty(), "no pages");
        let (mut runs_total, mut editable_total, mut in_forms) = (0, 0, 0);
        for (i, &id) in ids.iter().enumerate() {
            let (w, h) = engine::page_geom(&doc, id).view_size();
            assert!(
                w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0,
                "page {}: size {w} x {h}",
                i + 1
            );
            let runs = engine::page_runs(&doc, id);
            for r in &runs {
                assert_eq!(r.ops.first(), Some(&r.id.op), "page {}: run {:?}", i + 1, r.text);
                let [x0, y0, x1, y1] = r.bbox;
                assert!(
                    r.bbox.iter().all(|v| v.is_finite()) && x0 <= x1 && y0 <= y1,
                    "page {}: bad box {:?} for {:?}",
                    i + 1,
                    r.bbox,
                    r.text
                );
                assert!(
                    r.font_size.is_finite() && r.font_size >= 0.0,
                    "page {}: font size {}",
                    i + 1,
                    r.font_size
                );
            }
            // Fonts but no text: the text is most likely there but not found
            // (it was the case of content streams with `/Filter []`).
            let fonts = doc.get_page_fonts(id).map(|f| f.len()).unwrap_or(0);
            assert!(
                fonts == 0 || !runs.is_empty(),
                "page {}: {fonts} font(s) but no text found",
                i + 1
            );
            runs_total += runs.len();
            in_forms += runs.iter().filter(|r| r.in_form()).count();
            editable_total += runs.iter().filter(|r| r.editable).count();
        }
        eprintln!(
            "{}: {} page(s), {runs_total} text run(s), {editable_total} editable, {in_forms} in form XObjects",
            f.name,
            ids.len()
        );
    });
}

#[test]
fn renders_every_page() {
    for_each_fixture("renders_every_page", |f| {
        let doc = f.load();
        let n = page_ids(&doc).len();
        let pdf = Pdf::new(Arc::new(f.bytes.clone())).unwrap_or_else(|e| panic!("hayro cannot read it: {e:?}"));
        assert_eq!(pdf.pages().len(), n, "lopdf and hayro disagree on the page count");
        let cache = hayro::RenderCache::new();
        let mut drawn = 0;
        for (i, page) in pdf.pages().iter().take(MAX_PAGES).enumerate() {
            let (_, size, rgba) = render::rasterize(page, &cache, &Default::default(), &Default::default(), 0.5, None);
            assert!(size[0] > 0 && size[1] > 0, "page {}: empty image", i + 1);
            assert_eq!(rgba.len(), size[0] * size[1] * 4, "page {}: image size", i + 1);
            drawn += usize::from(!is_blank(&rgba));
        }
        assert!(drawn > 0, "every page rendered blank");
    });
}

/// Rewriting a run with its own text changes nothing.
#[test]
fn identity_edit_keeps_the_text() {
    for_each_fixture("identity_edit_keeps_the_text", |f| {
        let doc = f.load();
        for (i, &id) in page_ids(&doc).iter().enumerate().take(MAX_PAGES) {
            let runs = engine::page_runs(&doc, id);
            let Some(run) = editable(&runs).next() else { continue };
            let mut copy = doc.clone();
            let outcome =
                engine::replace_run(&mut copy, id, run.id, &run.text).unwrap_or_else(|e| panic!("page {}: {e}", i + 1));
            assert_eq!(outcome, EditOutcome::SameFont, "page {}: {:?}", i + 1, run.text);
            assert_eq!(
                texts(&engine::page_runs(&copy, id)),
                texts(&runs),
                "page {}: the text changed",
                i + 1
            );
        }
    });
}

/// Edited text is found again after saving and reloading, and the page still renders.
#[test]
fn edits_survive_a_round_trip() {
    const NEW: &str = "Ã‰ditÃ© â€“ 2026 âœ“";
    for_each_fixture("edits_survive_a_round_trip", |f| {
        let doc = f.load();
        let ids = page_ids(&doc);
        let mut outcomes = [0usize; 3];
        for (i, &id) in ids.iter().enumerate().take(MAX_PAGES) {
            let runs = engine::page_runs(&doc, id);
            // A plain run, and one merged from several pieces when there is one.
            let plain = editable(&runs).next();
            let merged = editable(&runs).find(|r| r.ops.len() > 1);
            for run in plain.into_iter().chain(merged) {
                let ctx = format!("page {}, {:?}", i + 1, run.text);
                let mut copy = doc.clone();
                let outcome = engine::replace_run(&mut copy, id, run.id, NEW).unwrap_or_else(|e| panic!("{ctx}: {e}"));
                let exact = !matches!(outcome, EditOutcome::Substituted(_));
                outcomes[match outcome {
                    EditOutcome::SameFont | EditOutcome::Styled(_) => 0,
                    EditOutcome::SystemFont(_) => 1,
                    EditOutcome::Substituted(_) => 2,
                }] += 1;
                let has_new = |runs: &[TextRun]| runs.iter().any(|r| r.text.contains(NEW));
                if exact {
                    assert!(
                        has_new(&engine::page_runs(&copy, id)),
                        "{ctx}: new text not found ({outcome:?})"
                    );
                }

                let bytes = engine::to_bytes(&copy).unwrap_or_else(|e| panic!("{ctx}: {e}"));
                let reloaded = Document::load_mem(&bytes).unwrap_or_else(|e| panic!("{ctx}: cannot reload: {e}"));
                let reloaded_ids = page_ids(&reloaded);
                assert_eq!(reloaded_ids.len(), ids.len(), "{ctx}: page count changed");
                if exact {
                    assert!(
                        has_new(&engine::page_runs(&reloaded, reloaded_ids[i])),
                        "{ctx}: lost after reloading"
                    );
                }
                let (_, rgba) = render_page(bytes, i, 0.5);
                assert!(!is_blank(&rgba), "{ctx}: the edited page renders blank");
            }
        }
        eprintln!(
            "{}: {} edit(s) with the same font, {} with the system font, {} substituted",
            f.name, outcomes[0], outcomes[1], outcomes[2]
        );
    });
}

/// Saving (with pruning and compression) keeps every page and every text.
#[test]
fn save_keeps_the_content() {
    for_each_fixture("save_keeps_the_content", |f| {
        let doc = f.load();
        let path = out_dir().join(format!("saved-{}", f.name));
        engine::save(&doc, &path).unwrap_or_else(|e| panic!("cannot save: {e}"));
        let saved = Document::load(&path).unwrap_or_else(|e| panic!("cannot reload: {e}"));
        let (before, after) = (page_ids(&doc), page_ids(&saved));
        assert_eq!(before.len(), after.len(), "page count changed");
        for (i, (&a, &b)) in before.iter().zip(&after).enumerate().take(MAX_PAGES) {
            assert_eq!(
                texts(&engine::page_runs(&doc, a)),
                texts(&engine::page_runs(&saved, b)),
                "page {}: the text changed",
                i + 1
            );
        }
        let _ = std::fs::remove_file(&path);
    });
}

/// "Replace all" of a word of the document rewrites every editable run holding it.
#[test]
fn replace_all_rewrites_every_match() {
    for_each_fixture("replace_all_rewrites_every_match", |f| {
        let mut doc = f.load();
        let ids: Vec<ObjectId> = page_ids(&doc).into_iter().take(MAX_PAGES).collect();
        let runs: Vec<Vec<TextRun>> = ids.iter().map(|&id| engine::page_runs(&doc, id)).collect();
        // A word of the document (letters only, so that it is not part of a number).
        let Some(word) = runs.iter().flatten().filter(|r| r.editable).find_map(|r| {
            r.text
                .split_whitespace()
                .find(|w| w.chars().count() >= 4 && w.chars().all(char::is_alphabetic))
        }) else {
            return; // no text to search for (scanned document)
        };
        let word = word.to_string();
        // Distinct runs: a form shown on several pages is one run, changed once.
        let count = |runs: &[Vec<TextRun>]| {
            runs.iter()
                .enumerate()
                .flat_map(|(page, runs)| runs.iter().map(move |r| (page, r)))
                .filter(|(_, r)| r.editable && search::contains(&r.text, &word, true))
                .map(|(page, r)| (r.id.stream.is_none().then_some(page), r.id))
                .collect::<std::collections::HashSet<_>>()
                .len()
        };
        let before = count(&runs);
        let stats = search::replace_in_document(&mut doc, &ids, &runs, &word, "X", true);
        assert_eq!(stats.replaced + stats.errors, before, "{word:?}: {stats:?}");
        assert_eq!(stats.errors, 0, "{word:?}: {stats:?}");
        let after: Vec<Vec<TextRun>> = ids.iter().map(|&id| engine::page_runs(&doc, id)).collect();
        assert_eq!(count(&after), 0, "{word:?} is still in the document ({stats:?})");
        engine::to_bytes(&doc).unwrap_or_else(|e| panic!("cannot serialize: {e}"));
    });
}

/// Write page 1 of each file with its text boxes drawn in red, for a visual check.
#[test]
#[ignore]
fn dump() {
    let dir = out_dir();
    for_each_fixture("dump", |f| {
        let doc = f.load();
        let id = page_ids(&doc)[0];
        let geom = engine::page_geom(&doc, id);
        let runs = engine::page_runs(&doc, id);
        let scale = 2.0;
        let (size, mut rgba) = render_page(f.bytes.clone(), 0, scale);
        let (w, h) = (size[0] as i64, size[1] as i64);
        let mut put = |x: f64, y: f64| {
            let (x, y) = ((x * scale as f64) as i64, (y * scale as f64) as i64);
            if x >= 0 && y >= 0 && x < w && y < h {
                let i = ((y * w + x) * 4) as usize;
                rgba[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
            }
        };
        for r in &runs {
            let v = geom.rect_to_view(r.bbox);
            for k in 0..=500 {
                let t = k as f64 / 500.0;
                put(v[0] + (v[2] - v[0]) * t, v[1]);
                put(v[0] + (v[2] - v[0]) * t, v[3]);
                put(v[0], v[1] + (v[3] - v[1]) * t);
                put(v[2], v[1] + (v[3] - v[1]) * t);
            }
        }
        let mut pixmap = hayro::vello_cpu::Pixmap::new(size[0] as u16, size[1] as u16);
        pixmap.data_as_u8_slice_mut().copy_from_slice(&rgba);
        let png = pixmap.into_png().unwrap_or_else(|e| panic!("png: {e:?}"));
        let out = dir.join(format!("{}.page1.png", f.name.trim_end_matches(".pdf")));
        std::fs::write(&out, png).unwrap();
        eprintln!("{} -> {}", f.name, out.display());
    });
}

/// An undo step keeps only what the edit changed, and restores the document exactly.
#[test]
fn undo_keeps_only_the_changes() {
    for_each_fixture("undo_keeps_only_the_changes", |f| {
        let mut doc = f.load();
        let ids = page_ids(&doc);
        let Some((page, run)) = ids.iter().find_map(|&id| {
            engine::page_runs(&doc, id)
                .into_iter()
                .find(|r| r.editable)
                .map(|r| (id, r))
        }) else {
            return; // nothing to edit
        };
        let before = doc.clone();
        engine::replace_run(&mut doc, page, run.id, "Édité – 2026").unwrap_or_else(|e| panic!("{e}"));
        let patch = crate::history::Patch::between(&before, &doc);
        let kept = patch.size();
        let whole: usize = before.objects.len();
        eprintln!(
            "{}: undo step keeps {} KB ({} object(s) changed of {whole}), the file is {} KB",
            f.name,
            kept / 1024,
            patch.len(),
            f.bytes.len() / 1024
        );
        assert!(
            patch.len() * 4 < whole.max(8),
            "{} of {whole} objects kept",
            patch.len()
        );
        let redo = patch.apply(&mut doc);
        assert!(doc.objects == before.objects, "undo did not restore the document");
        redo.apply(&mut doc);
        assert!(
            engine::page_runs(&doc, page).iter().any(|r| r.text.contains("Édité")),
            "redo lost the edit"
        );
    });
}
