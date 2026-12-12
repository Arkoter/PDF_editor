//! Text search (optionally case-insensitive, Unicode-aware) and replacement
//! across a whole document.

use crate::engine::{self, EditOutcome, TextRun};
use lopdf::{Document, ObjectId};

/// `s` cut to `max` characters, with "…" when it was longer.
pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

fn chars_eq(a: char, b: char, case_sensitive: bool) -> bool {
    a == b || (!case_sensitive && a.to_lowercase().eq(b.to_lowercase()))
}

/// Byte range of the first match of `needle` in `hay` at or after `from`.
pub fn find_match(hay: &str, needle: &str, case_sensitive: bool, from: usize) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    for (start, _) in hay[from..].char_indices().map(|(i, c)| (i + from, c)) {
        let mut hay_chars = hay[start..].char_indices();
        let mut end = start;
        let mut ok = true;
        for n in needle.chars() {
            match hay_chars.next() {
                Some((i, h)) if chars_eq(h, n, case_sensitive) => end = start + i + h.len_utf8(),
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            return Some((start, end));
        }
    }
    None
}

/// Whether `needle` occurs in `hay`.
pub fn contains(hay: &str, needle: &str, case_sensitive: bool) -> bool {
    find_match(hay, needle, case_sensitive, 0).is_some()
}

/// `hay` with every match of `needle` replaced by `with`.
pub fn replace_matches(hay: &str, needle: &str, with: &str, case_sensitive: bool) -> String {
    let mut out = String::new();
    let mut pos = 0;
    while let Some((s, e)) = find_match(hay, needle, case_sensitive, pos) {
        out.push_str(&hay[pos..s]);
        out.push_str(with);
        pos = e;
    }
    out.push_str(&hay[pos..]);
    out
}

/// What a "replace all" did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReplaceStats {
    /// Runs rewritten.
    pub replaced: usize,
    /// Among them, runs redrawn with a similar standard font.
    pub substituted: usize,
    /// Runs that could not be rewritten.
    pub errors: usize,
}

/// Replace every match of `find` by `with` in the editable runs of every page.
/// `runs` are the runs of each page of `page_ids`, as found before the change.
pub fn replace_in_document(
    doc: &mut Document,
    page_ids: &[ObjectId],
    runs: &[Vec<TextRun>],
    find: &str,
    with: &str,
    case_sensitive: bool,
) -> ReplaceStats {
    let mut stats = ReplaceStats::default();
    if find.is_empty() {
        return stats;
    }
    // A form drawn several times (on one page or on several) is changed once.
    let mut done = std::collections::HashSet::new();
    for (&page_id, page_runs) in page_ids.iter().zip(runs) {
        // Back to front: a replacement may shift the operators after it.
        for run in page_runs.iter().rev() {
            // Page content is per page; a form is the same wherever it is drawn.
            let key = (run.id.stream.is_none().then_some(page_id), run.id);
            if !run.editable || !contains(&run.text, find, case_sensitive) || !done.insert(key) {
                continue;
            }
            let new = replace_matches(&run.text, find, with, case_sensitive);
            match engine::replace_run(doc, page_id, run.id, &new) {
                Ok(EditOutcome::SameFont | EditOutcome::SystemFont(_) | EditOutcome::Styled(_)) => stats.replaced += 1,
                Ok(EditOutcome::Substituted(_)) => {
                    stats.replaced += 1;
                    stats.substituted += 1;
                }
                Err(_) => stats.errors += 1,
            }
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Object, Stream, dictionary};

    /// Two pages with the same content ("Total HT" at the same operator), and
    /// the same form, drawing "Société Exemple", at the top of each.
    fn two_pages() -> (Document, Vec<ObjectId>) {
        let mut doc = Document::with_version("1.5");
        let pages = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
        });
        let form = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 600.into(), 50.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
            },
            // "Société" in WinAnsi.
            b"BT /F1 10 Tf 72 20 Td (Soci\xE9t\xE9 Exemple) Tj ET".to_vec(),
        ));
        let mut ids = Vec::new();
        for _ in 0..2 {
            let content = doc.add_object(Stream::new(
                dictionary! {},
                b"q 1 0 0 1 0 742 cm /Fm1 Do Q BT /F1 12 Tf 72 600 Td (Total HT) Tj ET".to_vec(),
            ));
            ids.push(doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages, "Contents" => content,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "F1" => font },
                    "XObject" => dictionary! { "Fm1" => form },
                },
            }));
        }
        let kids: Vec<Object> = ids.iter().map(|&id| id.into()).collect();
        doc.objects.insert(
            pages,
            Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2 }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        (doc, ids)
    }

    fn texts(doc: &Document, ids: &[ObjectId]) -> Vec<Vec<String>> {
        ids.iter()
            .map(|&id| engine::page_runs(doc, id).into_iter().map(|r| r.text).collect())
            .collect()
    }

    #[test]
    fn replaces_on_every_page_and_in_shared_forms() {
        let (mut doc, ids) = two_pages();
        assert_eq!(
            texts(&doc, &ids),
            [["Société Exemple", "Total HT"], ["Société Exemple", "Total HT"]]
        );
        let runs: Vec<Vec<TextRun>> = ids.iter().map(|&id| engine::page_runs(&doc, id)).collect();
        // Same operator on both pages, but two different page contents.
        assert_eq!(runs[0][1].id, runs[1][1].id);

        let stats = replace_in_document(&mut doc, &ids, &runs, "HT", "TTC", true);
        assert_eq!(
            stats,
            ReplaceStats {
                replaced: 2,
                substituted: 0,
                errors: 0
            }
        );
        let runs: Vec<Vec<TextRun>> = ids.iter().map(|&id| engine::page_runs(&doc, id)).collect();
        // The form is shared: changed once, on both pages.
        let stats = replace_in_document(&mut doc, &ids, &runs, "Exemple", "Démo", true);
        assert_eq!(
            stats,
            ReplaceStats {
                replaced: 1,
                substituted: 0,
                errors: 0
            }
        );
        assert_eq!(
            texts(&doc, &ids),
            [["Société Démo", "Total TTC"], ["Société Démo", "Total TTC"]]
        );

        // The edited form still renders.
        let bytes = engine::to_bytes(&doc).unwrap();
        let pdf = hayro::hayro_syntax::Pdf::new(std::sync::Arc::new(bytes)).unwrap();
        let cache = hayro::RenderCache::new();
        let (_, _, rgba) = crate::render::rasterize(
            &pdf.pages()[1],
            &cache,
            &Default::default(),
            &Default::default(),
            1.0,
            None,
        );
        assert!(rgba.chunks(4).any(|p| p[0] < 128), "page 2 renders blank");
    }

    #[test]
    fn case_insensitive_replace() {
        assert_eq!(replace_matches("Été et ÉTÉ", "été", "hiver", false), "hiver et hiver");
        assert_eq!(replace_matches("Été et ÉTÉ", "été", "hiver", true), "Été et ÉTÉ");
        assert_eq!(replace_matches("abc", "b", "", true), "ac");
    }

    #[test]
    fn finds_byte_ranges() {
        assert_eq!(find_match("à la plage", "la", true, 0), Some((3, 5)));
        assert_eq!(find_match("à la plage", "la", true, 4), Some((7, 9)));
        assert_eq!(find_match("abc", "", true, 0), None);
        assert_eq!(find_match("abc", "abcd", true, 0), None);
        assert!(contains("Prix TTC", "ttc", false));
        assert!(!contains("Prix TTC", "ttc", true));
    }

    #[test]
    fn truncates_on_characters() {
        assert_eq!(truncate("éèà", 3), "éèà");
        assert_eq!(truncate("éèàù", 2), "éè…");
    }
}
