//! Undo / redo without copies of the whole document.
//!
//! An edit changes a few objects of the document (a content stream, a font,
//! some resources) and adds a few. A [`Patch`] keeps only the previous value of
//! those objects: applying it restores them, and gives back the patch that
//! redoes the edit.

use lopdf::{Dictionary, Document, Object, ObjectId};

/// The previous state of the objects an edit changed.
#[derive(Debug, Default)]
pub struct Patch {
    /// Previous value of each changed object (`None`: it did not exist).
    objects: Vec<(ObjectId, Option<Object>)>,
    max_id: u32,
    trailer: Option<Dictionary>,
}

impl Patch {
    /// The patch that turns `after` back into `before`.
    pub fn between(before: &Document, after: &Document) -> Patch {
        let mut objects = Vec::new();
        for (id, old) in &before.objects {
            if after.objects.get(id) != Some(old) {
                objects.push((*id, Some(old.clone())));
            }
        }
        for id in after.objects.keys() {
            if !before.objects.contains_key(id) {
                objects.push((*id, None));
            }
        }
        Patch {
            objects,
            max_id: before.max_id,
            trailer: (before.trailer != after.trailer).then(|| before.trailer.clone()),
        }
    }

    /// Number of objects the patch restores.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    /// Whether the patch changes nothing.
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty() && self.trailer.is_none()
    }

    /// Approximate memory kept by the patch, in bytes.
    pub fn size(&self) -> usize {
        fn size(o: &Object) -> usize {
            match o {
                Object::String(s, _) | Object::Name(s) => s.len() + 16,
                Object::Array(a) => a.iter().map(size).sum::<usize>() + 16,
                Object::Dictionary(d) => d.iter().map(|(k, v)| k.len() + size(v)).sum::<usize>() + 16,
                Object::Stream(s) => s.content.len() + s.dict.iter().map(|(k, v)| k.len() + size(v)).sum::<usize>(),
                _ => 16,
            }
        }
        self.objects.iter().map(|(_, o)| o.as_ref().map_or(16, size)).sum()
    }

    /// Apply the patch to `doc`; returns the patch that undoes this.
    pub fn apply(self, doc: &mut Document) -> Patch {
        let mut inverse = Vec::with_capacity(self.objects.len());
        for (id, old) in self.objects {
            let current = match old {
                Some(o) => doc.objects.insert(id, o),
                None => doc.objects.remove(&id),
            };
            inverse.push((id, current));
        }
        let max_id = std::mem::replace(&mut doc.max_id, self.max_id);
        let trailer = self.trailer.map(|t| std::mem::replace(&mut doc.trailer, t));
        Patch {
            objects: inverse,
            max_id,
            trailer,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine;
    use lopdf::dictionary;

    fn sample() -> (Document, ObjectId) {
        let mut doc = Document::with_version("1.5");
        let pages = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
        });
        let content = doc.add_object(lopdf::Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf 72 700 Td (Avant) Tj ET".to_vec(),
        ));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        doc.objects.insert(
            pages,
            Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        (doc, page)
    }

    fn text(doc: &Document, page: ObjectId) -> String {
        engine::page_runs(doc, page).into_iter().map(|r| r.text).collect()
    }

    #[test]
    fn undoes_and_redoes_an_edit() {
        let (mut doc, page) = sample();
        let before = doc.clone();
        let id = engine::page_runs(&doc, page)[0].id;
        // "→" is not in the font: a font is added, and the content rewritten.
        engine::replace_run(&mut doc, page, id, "Après →").unwrap();
        let after = doc.clone();
        let patch = Patch::between(&before, &doc);
        assert!(!patch.is_empty());
        assert!(patch.objects.len() < doc.objects.len(), "the patch holds every object");

        let redo = patch.apply(&mut doc);
        assert_eq!(text(&doc, page), "Avant");
        assert!(doc.objects == before.objects && doc.max_id == before.max_id);

        let undo = redo.apply(&mut doc);
        assert_eq!(text(&doc, page), "Après ?");
        assert!(doc.objects == after.objects && doc.max_id == after.max_id);

        undo.apply(&mut doc);
        assert!(doc.objects == before.objects);
    }

    #[test]
    fn no_change_no_patch() {
        let (doc, _) = sample();
        let patch = Patch::between(&doc, &doc.clone());
        assert!(patch.is_empty());
        assert_eq!(patch.size(), 0);
    }

    #[test]
    fn restores_the_trailer() {
        let (mut doc, _) = sample();
        let before = doc.clone();
        doc.trailer.set("Info", Object::Null);
        let patch = Patch::between(&before, &doc);
        assert!(!patch.is_empty());
        patch.apply(&mut doc);
        assert!(doc.trailer == before.trailer);
    }
}
