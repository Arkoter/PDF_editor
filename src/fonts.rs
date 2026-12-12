//! System fonts: finds the installed font matching a PDF font name, and embeds
//! a subset of it (only the glyphs needed) as a Type 0 / Identity-H font.
//!
//! PDF files usually embed only the glyphs they use. When a new character is
//! not in that subset, the text is redrawn with the same font taken from the
//! system, so it keeps its look.

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use ttf_parser::{Face, GlyphId, OutlineBuilder, PlatformId, name_id};

#[derive(Clone, Debug)]
pub struct SystemFont {
    pub path: PathBuf,
    pub index: u32,
    pub ps_name: String,
    pub full_name: String,
    pub families: Vec<String>,
    pub bold: bool,
    pub italic: bool,
}

/// Index of the installed fonts, built once (the first call scans the font folders).
pub fn system_fonts() -> &'static [SystemFont] {
    static INDEX: OnceLock<Vec<SystemFont>> = OnceLock::new();
    INDEX.get_or_init(scan)
}

fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(windows) {
        let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
        dirs.push(Path::new(&windir).join("Fonts"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(Path::new(&local).join("Microsoft\\Windows\\Fonts"));
        }
    } else {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        dirs.extend([
            PathBuf::from("/usr/share/fonts"),
            PathBuf::from("/usr/local/share/fonts"),
            PathBuf::from("/Library/Fonts"),
            PathBuf::from("/System/Library/Fonts"),
            home.join(".fonts"),
            home.join(".local/share/fonts"),
            home.join("Library/Fonts"),
        ]);
    }
    dirs
}

fn scan() -> Vec<SystemFont> {
    let mut files = Vec::new();
    let mut stack = font_dirs();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc"))
            {
                files.push(p);
            }
        }
    }

    let mut fonts = Vec::new();
    for path in files {
        let Ok(data) = std::fs::read(&path) else { continue };
        let count = ttf_parser::fonts_in_collection(&data).unwrap_or(1);
        for index in 0..count {
            let Ok(face) = Face::parse(&data, index) else { continue };
            let name = |id: u16| {
                face.names()
                    .into_iter()
                    .filter(|n| n.name_id == id)
                    .filter_map(|n| Some((n.language_id != 0x0409, n.to_string()?)))
                    .min_by_key(|(not_english, _)| *not_english)
                    .map(|(_, s)| s)
            };
            let mut families: Vec<String> = [name_id::TYPOGRAPHIC_FAMILY, name_id::FAMILY]
                .into_iter()
                .filter_map(name)
                .collect();
            families.dedup();
            fonts.push(SystemFont {
                path: path.clone(),
                index,
                ps_name: name(name_id::POST_SCRIPT_NAME).unwrap_or_default(),
                full_name: name(name_id::FULL_NAME).unwrap_or_default(),
                families,
                bold: face.is_bold(),
                italic: face.is_italic(),
            });
        }
    }
    fonts
}

fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Remove the decorations producers add to names: `ArialMT`, `TimesNewRomanPS-BoldMT`.
fn strip_decorations(s: &str) -> String {
    let mut n = norm(&s.replace("PS-", "-"));
    for suffix in ["psmt", "mt"] {
        if let Some(stripped) = n.strip_suffix(suffix) {
            n = stripped.to_string();
            break;
        }
    }
    n
}

/// The installed font best matching the PDF font name `base` (e.g. `ABCDEF+Calibri-Bold`).
pub fn find(base: &str) -> Option<&'static SystemFont> {
    let base = match base.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 => rest,
        _ => base,
    };
    if base.is_empty() {
        return None;
    }
    let fonts = system_fonts();
    let wanted = norm(base);
    // 1. Same PostScript or full name ("Calibri-Bold" / "Calibri Bold").
    if let Some(f) = fonts
        .iter()
        .find(|f| norm(&f.ps_name) == wanted || norm(&f.full_name) == wanted)
    {
        return Some(f);
    }
    // 2. Same names without decorations ("Arial,Bold" / "Arial-BoldMT").
    let wanted = strip_decorations(base);
    if let Some(f) = fonts
        .iter()
        .find(|f| strip_decorations(&f.ps_name) == wanted || strip_decorations(&f.full_name) == wanted)
    {
        return Some(f);
    }
    // 3. Same family with the same weight and slant.
    let lower = base.to_ascii_lowercase();
    let bold = ["bold", "black", "heavy", "semibold", "demi"]
        .iter()
        .any(|k| lower.contains(k));
    let italic = lower.contains("italic") || lower.contains("oblique");
    let family = strip_decorations(base.split(['-', ',']).next().unwrap_or(base));
    fonts
        .iter()
        .find(|f| f.bold == bold && f.italic == italic && f.families.iter().any(|fam| strip_decorations(fam) == family))
}

/// Names of the installed font families, sorted, without duplicates.
pub fn families() -> &'static [String] {
    static FAMILIES: OnceLock<Vec<String>> = OnceLock::new();
    FAMILIES.get_or_init(|| {
        let mut names: Vec<String> = system_fonts()
            .iter()
            .filter_map(|f| f.families.first().cloned())
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        names
    })
}

/// The face of `family` closest to the requested weight and slant.
pub fn face(family: &str, bold: bool, italic: bool) -> Option<&'static SystemFont> {
    system_fonts()
        .iter()
        .filter(|f| f.families.iter().any(|fam| fam.eq_ignore_ascii_case(family)))
        .min_by_key(|f| {
            // Weight and slant first; then the plainest face (no "Light", "Condensed"…).
            let style = (f.bold != bold) as usize * 2 + (f.italic != italic) as usize;
            (style, f.full_name.len())
        })
}

/// Embed in `doc` a subset of `font` containing the characters of `text`.
/// Returns the font object and the encoded text, or `None` when the font
/// cannot draw some of the characters.
pub fn embed(doc: &mut Document, font: &SystemFont, text: &str) -> Option<(ObjectId, Vec<u8>)> {
    let data = std::fs::read(&font.path).ok()?;
    let face = Face::parse(&data, font.index).ok()?;
    let mut remapper = subsetter::GlyphRemapper::new();
    let mut gids = Vec::new();
    for ch in text.chars() {
        let gid = face.glyph_index(ch).filter(|g| g.0 != 0)?;
        gids.push((ch, remapper.remap(gid.0)));
    }
    let program = subsetter::subset(&data, font.index, &remapper).ok()?;

    let upem = face.units_per_em().max(1) as f64;
    let scale = |v: f64| (v * 1000.0 / upem).round() as i64;
    let mut bytes = Vec::new();
    let mut to_unicode: BTreeMap<u16, char> = BTreeMap::new();
    for (ch, new) in &gids {
        bytes.extend_from_slice(&new.to_be_bytes());
        to_unicode.insert(*new, *ch);
    }
    // Widths, indexed by the new glyph ids (old ids come out in new-id order).
    let widths: Vec<Object> = remapper
        .remapped_gids()
        .map(|old| Object::Integer(scale(face.glyph_hor_advance(GlyphId(old)).unwrap_or(0) as f64)))
        .collect();

    let truetype = face.tables().glyf.is_some();
    let tag: String = {
        let mut h: u64 = 1469598103934665603;
        for b in text.bytes().chain(font.ps_name.bytes()) {
            h = (h ^ b as u64).wrapping_mul(1099511628211);
        }
        (0..6).map(|i| (b'A' + ((h >> (i * 5)) % 26) as u8) as char).collect()
    };
    let ps_name = if font.ps_name.is_empty() {
        "Font".to_string()
    } else {
        font.ps_name.clone()
    };
    let base_font = format!("{tag}+{ps_name}");

    let mut file_dict = Dictionary::new();
    if truetype {
        file_dict.set("Length1", Object::Integer(program.len() as i64));
    } else {
        file_dict.set("Subtype", Object::Name(b"OpenType".to_vec()));
    }
    let mut file = Stream::new(file_dict, program);
    let _ = file.compress();
    let file_id = doc.add_object(file);

    let bbox = face.global_bounding_box();
    let mut flags = 32; // non-symbolic
    if font.italic {
        flags |= 64;
    }
    if face.is_monospaced() {
        flags |= 1;
    }
    let descriptor = Dictionary::from_iter(vec![
        ("Type", Object::Name(b"FontDescriptor".to_vec())),
        ("FontName", Object::Name(base_font.clone().into_bytes())),
        ("Flags", Object::Integer(flags)),
        (
            "FontBBox",
            Object::Array(vec![
                Object::Integer(scale(bbox.x_min as f64)),
                Object::Integer(scale(bbox.y_min as f64)),
                Object::Integer(scale(bbox.x_max as f64)),
                Object::Integer(scale(bbox.y_max as f64)),
            ]),
        ),
        ("ItalicAngle", Object::Real(face.italic_angle() as f64)),
        ("Ascent", Object::Integer(scale(face.ascender() as f64))),
        ("Descent", Object::Integer(scale(face.descender() as f64))),
        (
            "CapHeight",
            Object::Integer(scale(face.capital_height().unwrap_or(face.ascender()) as f64)),
        ),
        ("StemV", Object::Integer(if font.bold { 140 } else { 80 })),
        (
            if truetype { "FontFile2" } else { "FontFile3" },
            Object::Reference(file_id),
        ),
    ]);
    let descriptor_id = doc.add_object(descriptor);

    let mut cid_font = Dictionary::from_iter(vec![
        ("Type", Object::Name(b"Font".to_vec())),
        (
            "Subtype",
            Object::Name(if truetype {
                b"CIDFontType2".to_vec()
            } else {
                b"CIDFontType0".to_vec()
            }),
        ),
        ("BaseFont", Object::Name(base_font.clone().into_bytes())),
        (
            "CIDSystemInfo",
            Object::Dictionary(Dictionary::from_iter(vec![
                ("Registry", Object::String(b"Adobe".to_vec(), StringFormat::Literal)),
                ("Ordering", Object::String(b"Identity".to_vec(), StringFormat::Literal)),
                ("Supplement", Object::Integer(0)),
            ])),
        ),
        ("FontDescriptor", Object::Reference(descriptor_id)),
        ("W", Object::Array(vec![Object::Integer(0), Object::Array(widths)])),
    ]);
    if truetype {
        cid_font.set("CIDToGIDMap", Object::Name(b"Identity".to_vec()));
    }
    let cid_font_id = doc.add_object(cid_font);

    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let entries: Vec<_> = to_unicode.iter().collect();
    for chunk in entries.chunks(100) {
        cmap += &format!("{} beginbfchar\n", chunk.len());
        for (gid, ch) in chunk {
            let utf16: String = ch
                .encode_utf16(&mut [0; 2])
                .iter()
                .map(|u| format!("{u:04X}"))
                .collect();
            cmap += &format!("<{gid:04X}> <{utf16}>\n");
        }
        cmap += "endbfchar\n";
    }
    cmap += "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n";
    let mut cmap_stream = Stream::new(Dictionary::new(), cmap.into_bytes());
    let _ = cmap_stream.compress();
    let cmap_id = doc.add_object(cmap_stream);

    let type0 = Dictionary::from_iter(vec![
        ("Type", Object::Name(b"Font".to_vec())),
        ("Subtype", Object::Name(b"Type0".to_vec())),
        ("BaseFont", Object::Name(base_font.into_bytes())),
        ("Encoding", Object::Name(b"Identity-H".to_vec())),
        ("DescendantFonts", Object::Array(vec![Object::Reference(cid_font_id)])),
        ("ToUnicode", Object::Reference(cmap_id)),
    ]);
    Some((doc.add_object(type0), bytes))
}

// ---------------------------------------------------------------------------
// Glyph presence in embedded font programs
// ---------------------------------------------------------------------------

struct NullBuilder;
impl OutlineBuilder for NullBuilder {
    fn move_to(&mut self, _: f32, _: f32) {}
    fn line_to(&mut self, _: f32, _: f32) {}
    fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {}
    fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
    fn close(&mut self) {}
}

/// Look up the glyph drawn for `code` (`ch` is the character it stands for) in
/// the embedded TrueType program `data`: `Some(Some(advance))` when present
/// (advance in thousandths of an em), `Some(None)` when missing, `None` when
/// this cannot be told (unsupported font program or mapping).
pub fn program_glyph(data: &[u8], cid_identity: bool, code: u32, ch: Option<char>) -> Option<Option<f64>> {
    let face = Face::parse(data, 0).ok()?;
    let gid = if cid_identity {
        GlyphId(u16::try_from(code).ok()?)
    } else {
        let cmap = face.tables().cmap?;
        let mut found = None;
        for st in cmap.subtables {
            found = match (st.platform_id, st.encoding_id) {
                (PlatformId::Windows, 0) => st.glyph_index(0xF000 + code).or_else(|| st.glyph_index(code)),
                (PlatformId::Macintosh, 0) => st.glyph_index(code),
                _ if st.is_unicode() => ch.and_then(|c| st.glyph_index(c as u32)),
                _ => None,
            };
            if found.is_some() {
                break;
            }
        }
        found?
    };
    if gid.0 == 0 || gid.0 >= face.number_of_glyphs() {
        return Some(None);
    }
    let present = ch.is_some_and(char::is_whitespace) || face.outline_glyph(gid, &mut NullBuilder).is_some();
    let advance = face.glyph_hor_advance(gid).unwrap_or(0) as f64 * 1000.0 / face.units_per_em().max(1) as f64;
    Some(present.then_some(advance))
}
