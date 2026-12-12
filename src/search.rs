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
    for (&page_id, page_runs) in page_ids.iter().zip(runs) {
        // Back to front: a replacement may shift the operators after it.
        for run in page_runs.iter().rev() {
            if !run.editable || !contains(&run.text, find, case_sensitive) {
                continue;
            }
            let new = replace_matches(&run.text, find, with, case_sensitive);
            match engine::replace_run(doc, page_id, run.op_index, &new) {
                Ok(EditOutcome::SameFont | EditOutcome::SystemFont(_)) => stats.replaced += 1,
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
