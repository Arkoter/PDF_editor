//! Opening, saving and editing the document, with undo / redo.

use super::{MAX_UNDO, MAX_UNDO_BYTES, OpenDoc, PdfEditorApp, Pending, UndoEntry};
use crate::engine::{self, EditOutcome, RunId, Style};
use crate::history::Patch;
use crate::i18n::T;
use crate::search;
use lopdf::{Document, ObjectId};
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

impl PdfEditorApp {
    /// Open `path` (or ask for a file), after asking to save unsaved changes.
    pub(super) fn request_open(&mut self, path: Option<PathBuf>) {
        if self.doc.as_ref().is_some_and(|d| d.dirty) {
            self.pending = Some(Pending::Open(path));
        } else {
            self.do_open(path);
        }
    }

    pub(super) fn do_open(&mut self, path: Option<PathBuf>) {
        let path = path.or_else(|| {
            rfd::FileDialog::new()
                .set_title(T::OpenDialogTitle.get())
                .add_filter(T::PdfFilter.get(), &["pdf", "PDF"])
                .pick_file()
        });
        if let Some(path) = path {
            self.open_path(&path);
        }
    }

    pub(super) fn open_path(&mut self, path: &Path) {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => return self.notify(T::CannotReadFile.fill(&[&e]), true),
        };
        let doc = match Document::load_mem(&bytes) {
            Ok(d) => d,
            Err(e) => return self.notify(T::UnreadablePdf.fill(&[&e]), true),
        };
        let page_ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
        if page_ids.is_empty() {
            return self.notify(T::NoPages.get(), true);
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
            None => doc.runs = doc.page_ids.iter().map(|id| engine::page_runs(&doc.doc, *id)).collect(),
        }
    }

    /// Save to the document's file, or to a chosen one. Returns whether it was saved.
    pub(super) fn save(&mut self, save_as: bool) -> bool {
        let Some(doc) = &self.doc else { return false };
        let path = match (&doc.path, save_as) {
            (Some(p), false) => Some(p.clone()),
            _ => rfd::FileDialog::new()
                .set_title(T::SaveDialogTitle.get())
                .add_filter(T::PdfFilter.get(), &["pdf"])
                .set_file_name(doc.name.clone())
                .save_file(),
        };
        let Some(mut path) = path else { return false };
        if path.extension().is_none() {
            path.set_extension("pdf");
        }
        if let Err(e) = engine::save(&doc.doc, &path) {
            self.notify(T::SaveFailed.fill(&[&e]), true);
            return false;
        }
        let Some(doc) = &mut self.doc else { return false };
        doc.dirty = false;
        doc.name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        doc.path = Some(path);
        let msg = T::Saved.fill(&[&doc.name]);
        self.notify(msg, false);
        true
    }

    pub(super) fn undo(&mut self) {
        let Some(doc) = &mut self.doc else { return };
        let Some(entry) = doc.undo.pop() else { return };
        let page = entry.page;
        doc.redo.push(UndoEntry {
            patch: entry.patch.apply(&mut doc.doc),
            page,
        });
        doc.dirty = true;
        self.editing = None;
        self.refresh(page);
    }

    pub(super) fn redo(&mut self) {
        let Some(doc) = &mut self.doc else { return };
        let Some(entry) = doc.redo.pop() else { return };
        let page = entry.page;
        doc.undo.push(UndoEntry {
            patch: entry.patch.apply(&mut doc.doc),
            page,
        });
        doc.dirty = true;
        self.editing = None;
        self.refresh(page);
    }

    /// Record the change from `before` to the current document. Only the
    /// objects that changed are kept, and old steps are dropped beyond
    /// `MAX_UNDO` steps or `MAX_UNDO_BYTES`.
    fn push_undo(doc: &mut OpenDoc, before: &Document, page: Option<usize>) {
        let patch = Patch::between(before, &doc.doc);
        if patch.is_empty() {
            return;
        }
        doc.undo.push(UndoEntry { patch, page });
        let mut total: usize = doc.undo.iter().map(|e| e.patch.size()).sum();
        while doc.undo.len() > MAX_UNDO || (total > MAX_UNDO_BYTES && doc.undo.len() > 1) {
            total -= doc.undo.remove(0).patch.size();
        }
        doc.redo.clear();
        doc.dirty = true;
    }

    pub(super) fn apply_edit(&mut self, page: usize, id: RunId, text: &str, style: Option<&Style>) {
        let Some(doc) = &mut self.doc else { return };
        let before = doc.doc.clone();
        match engine::edit_run(&mut doc.doc, doc.page_ids[page], id, text, style) {
            Ok(outcome) => {
                Self::push_undo(doc, &before, id.stream.is_none().then_some(page));
                drop(before);
                // A form may be drawn on several pages: refresh them all.
                self.refresh(if id.stream.is_none() { Some(page) } else { None });
                let (mut msg, warn) = match outcome {
                    EditOutcome::SameFont => (T::TextEdited.get().to_string(), false),
                    EditOutcome::SystemFont(font) => (T::TextEditedSystemFont.fill(&[&font]), false),
                    EditOutcome::Substituted(font) => (T::TextEditedSubstituted.fill(&[&font]), true),
                    EditOutcome::Styled(font) => (T::TextEditedStyled.fill(&[&font]), false),
                };
                if id.stream.is_some() {
                    msg.push(' ');
                    msg += T::SharedElementEdited.get();
                }
                self.notify(msg, warn);
            }
            Err(e) => {
                // The edit may have stopped half-way: put the document back.
                doc.doc = before;
                self.notify(e.to_string(), true);
            }
        }
    }

    pub(super) fn replace_all(&mut self) {
        if self.find.is_empty() {
            return;
        }
        let Some(doc) = &mut self.doc else { return };
        let before = doc.doc.clone();
        let stats = search::replace_in_document(
            &mut doc.doc,
            &doc.page_ids,
            &doc.runs,
            &self.find,
            &self.replace,
            self.case_sensitive,
        );
        if stats.replaced == 0 {
            // Nothing changed: the document is still `before`.
            let failed = stats.errors > 0;
            self.notify(if failed { T::NoReplacementPossible } else { T::NoMatch }.get(), failed);
            return;
        }
        Self::push_undo(doc, &before, None);
        self.editing = None;
        self.refresh(None);
        let mut msg = T::ReplacedCount.fill(&[&stats.replaced]);
        if stats.substituted > 0 {
            msg += &T::ReplacedSubstituted.fill(&[&stats.substituted]);
        }
        if stats.errors > 0 {
            msg += &T::ReplacedErrors.fill(&[&stats.errors]);
        }
        self.notify(msg, false);
    }
}
