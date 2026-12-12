//! PDF engine: finds the text runs of a page (with their position on the page)
//! and rewrites the content stream to replace the text of a run.
//!
//! A "run" is one text-showing operator (`Tj`, `TJ`, `'` or `"`) of the page
//! content stream. Replacing the text of a run first tries to re-encode the new
//! text with the original font; when the font cannot draw some of the new
//! characters (for example a subset font), the original glyphs are removed and
//! the new text is drawn on top with a similar standard PDF font.

use crate::i18n::T;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Encoding, Object, ObjectId, StringFormat};
use std::collections::{BTreeMap, HashMap};

// ---------------------------------------------------------------------------
// Matrices
// ---------------------------------------------------------------------------

/// A PDF affine matrix `[a b c d e f]` (row-vector convention: `p' = p × M`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat(pub [f64; 6]);

impl Mat {
    pub const IDENTITY: Mat = Mat([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    pub fn translate(tx: f64, ty: f64) -> Mat {
        Mat([1.0, 0.0, 0.0, 1.0, tx, ty])
    }

    /// `self × other`: apply `self` first, then `other`.
    pub fn then(&self, o: &Mat) -> Mat {
        let [a, b, c, d, e, f] = self.0;
        let [a2, b2, c2, d2, e2, f2] = o.0;
        Mat([
            a * a2 + b * c2,
            a * b2 + b * d2,
            c * a2 + d * c2,
            c * b2 + d * d2,
            e * a2 + f * c2 + e2,
            e * b2 + f * d2 + f2,
        ])
    }

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }

    fn inverse(&self) -> Option<Mat> {
        let [a, b, c, d, e, f] = self.0;
        let det = a * d - b * c;
        if det.abs() < 1e-12 {
            return None;
        }
        let (ia, ib, ic, id) = (d / det, -b / det, -c / det, a / det);
        Some(Mat([ia, ib, ic, id, -(e * ia + f * ic), -(e * ib + f * id)]))
    }

    fn to_operands(self) -> Vec<Object> {
        self.0.iter().map(|v| real(*v)).collect()
    }
}

fn real(v: f64) -> Object {
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e12 {
        Object::Integer(v.round() as i64)
    } else {
        Object::Real(v)
    }
}

fn num(o: &Object) -> Option<f64> {
    match o {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(*r),
        _ => None,
    }
}

fn deref<'a>(doc: &'a Document, o: &'a Object) -> &'a Object {
    let mut cur = o;
    for _ in 0..16 {
        match cur {
            Object::Reference(id) => match doc.get_object(*id) {
                Ok(next) => cur = next,
                Err(_) => return cur,
            },
            _ => return cur,
        }
    }
    cur
}

fn dict_get<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    d.get(key).ok().map(|o| deref(doc, o))
}

fn dict_num(doc: &Document, d: &Dictionary, key: &[u8]) -> Option<f64> {
    dict_get(doc, d, key).and_then(num)
}

fn dict_name(doc: &Document, d: &Dictionary, key: &[u8]) -> Option<String> {
    match dict_get(doc, d, key) {
        Some(Object::Name(n)) => Some(String::from_utf8_lossy(n).into_owned()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Page geometry
// ---------------------------------------------------------------------------

/// Visible area of a page and its rotation, used to map PDF user space to the
/// on-screen view (points, y pointing down, rotation applied).
#[derive(Clone, Copy, Debug)]
pub struct PageGeom {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub rotate: i32,
}

impl PageGeom {
    fn base_size(&self) -> (f64, f64) {
        (self.x1 - self.x0, self.y1 - self.y0)
    }

    /// Size of the page as displayed (rotation applied), in points.
    pub fn view_size(&self) -> (f64, f64) {
        let (w, h) = self.base_size();
        if self.rotate % 180 == 0 { (w, h) } else { (h, w) }
    }

    /// Map a point in PDF user space to view space (points, origin top-left).
    pub fn to_view(self, x: f64, y: f64) -> (f64, f64) {
        let (w, h) = self.base_size();
        let u = x - self.x0;
        let v = h - (y - self.y0);
        match self.rotate {
            90 => (h - v, u),
            180 => (w - u, h - v),
            270 => (v, w - u),
            _ => (u, v),
        }
    }

    /// Map a user-space rectangle `[x0, y0, x1, y1]` to a view-space rectangle.
    pub fn rect_to_view(&self, r: [f64; 4]) -> [f64; 4] {
        let a = self.to_view(r[0], r[1]);
        let b = self.to_view(r[2], r[3]);
        [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)]
    }
}

/// Look up a page attribute, following the `/Parent` chain for inherited ones.
fn inherited<'a>(doc: &'a Document, page_id: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut id = page_id;
    for _ in 0..64 {
        let d = doc.get_dictionary(id).ok()?;
        if let Some(o) = dict_get(doc, d, key) {
            return Some(o);
        }
        id = d.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

fn rect_of(doc: &Document, o: &Object) -> Option<[f64; 4]> {
    let arr = o.as_array().ok()?;
    if arr.len() != 4 {
        return None;
    }
    let v: Vec<f64> = arr.iter().filter_map(|o| num(deref(doc, o))).collect();
    if v.len() != 4 {
        return None;
    }
    Some([v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
}

pub fn page_geom(doc: &Document, page_id: ObjectId) -> PageGeom {
    let media = inherited(doc, page_id, b"MediaBox")
        .and_then(|o| rect_of(doc, o))
        .unwrap_or([0.0, 0.0, 612.0, 792.0]);
    let crop = inherited(doc, page_id, b"CropBox")
        .and_then(|o| rect_of(doc, o))
        .map(|c| {
            [
                c[0].max(media[0]),
                c[1].max(media[1]),
                c[2].min(media[2]),
                c[3].min(media[3]),
            ]
        })
        .filter(|c| c[2] > c[0] && c[3] > c[1])
        .unwrap_or(media);
    let rotate = inherited(doc, page_id, b"Rotate")
        .and_then(num)
        .map(|r| (r as i32).rem_euclid(360) / 90 * 90)
        .unwrap_or(0);
    PageGeom {
        x0: crop[0],
        y0: crop[1],
        x1: crop[2],
        y1: crop[3],
        rotate,
    }
}

// ---------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------

/// Widths (Helvetica AFM) of the printable ASCII characters 32..=126.
const HELVETICA_WIDTHS: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556, 556, 556, 556,
    556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833,
    722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556,
    556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334,
    260, 334, 584,
];

/// Approximate width (fraction of an em) of a glyph of a standard font that
/// comes without a `/Widths` array.
fn standard_width(base: &str, code: u32) -> f64 {
    let b = base.to_ascii_lowercase();
    if b.contains("courier") || b.contains("mono") {
        return 0.6;
    }
    let w = if (32..=126).contains(&code) {
        HELVETICA_WIDTHS[(code - 32) as usize] as f64 / 1000.0
    } else {
        0.556
    };
    if b.contains("times") { w * 0.92 } else { w }
}

/// Whether a font can draw a given code.
enum Glyph {
    Missing,
    Present,
    /// Present in the font program, but its declared width must be set (thousandths of an em).
    NeedsWidth(f64),
}

#[derive(Clone, Debug)]
pub struct FontInfo {
    pub base_name: String,
    two_byte: bool,
    widths: HashMap<u32, f64>,
    default_width: f64,
    has_widths: bool,
    ascent: f64,
    descent: f64,
    embedded: bool,
    /// Embedded TrueType program, used to check which glyphs it really has.
    program: Option<std::sync::Arc<Vec<u8>>>,
    /// Type 0 font whose codes are glyph ids (Identity CIDToGIDMap).
    cid_identity: bool,
}

impl FontInfo {
    fn from_dict(doc: &Document, font: &Dictionary) -> FontInfo {
        let subtype = dict_name(doc, font, b"Subtype").unwrap_or_default();
        let base_name = dict_name(doc, font, b"BaseFont")
            .unwrap_or_else(|| if subtype == "Type3" { "Type3".into() } else { "?".into() });
        let mut widths = HashMap::new();
        let mut default_width;
        let mut has_widths = false;
        let fd: Option<&Dictionary>;
        let two_byte = subtype == "Type0";
        let mut cid_identity = false;

        if two_byte {
            let desc = dict_get(doc, font, b"DescendantFonts")
                .and_then(|o| o.as_array().ok())
                .and_then(|a| a.first())
                .map(|o| deref(doc, o))
                .and_then(|o| o.as_dict().ok());
            default_width = 1.0;
            fd = None.or_else(|| {
                desc.and_then(|d| dict_get(doc, d, b"FontDescriptor"))
                    .and_then(|o| o.as_dict().ok())
            });
            if let Some(desc) = desc {
                cid_identity = dict_name(doc, desc, b"Subtype").as_deref() == Some("CIDFontType2")
                    && matches!(dict_get(doc, desc, b"CIDToGIDMap"), None | Some(Object::Name(_)));
                if let Some(dw) = dict_num(doc, desc, b"DW") {
                    default_width = dw / 1000.0;
                }
                if let Some(Object::Array(w)) = dict_get(doc, desc, b"W") {
                    has_widths = true;
                    let w: Vec<&Object> = w.iter().map(|o| deref(doc, o)).collect();
                    let mut i = 0;
                    while i < w.len() {
                        let Some(first) = num(w[i]) else { break };
                        match w.get(i + 1) {
                            Some(Object::Array(list)) => {
                                for (k, v) in list.iter().enumerate() {
                                    if let Some(v) = num(deref(doc, v)) {
                                        widths.insert(first as u32 + k as u32, v / 1000.0);
                                    }
                                }
                                i += 2;
                            }
                            Some(o) => {
                                let (Some(last), Some(v)) = (num(o), w.get(i + 2).and_then(|o| num(o))) else {
                                    break;
                                };
                                for c in first as u32..=(last as u32).min(first as u32 + 65535) {
                                    widths.insert(c, v / 1000.0);
                                }
                                i += 3;
                            }
                            None => break,
                        }
                    }
                }
            }
        } else {
            fd = dict_get(doc, font, b"FontDescriptor").and_then(|o| o.as_dict().ok());
            // Type 3 glyph widths are expressed in glyph space, mapped by /FontMatrix.
            let scale = if subtype == "Type3" {
                dict_get(doc, font, b"FontMatrix")
                    .and_then(|o| o.as_array().ok())
                    .and_then(|a| a.first())
                    .and_then(|o| num(deref(doc, o)))
                    .unwrap_or(0.001)
            } else {
                0.001
            };
            default_width = fd
                .and_then(|fd| dict_num(doc, fd, b"MissingWidth"))
                .map(|w| w * scale)
                .unwrap_or(0.0);
            let first = dict_num(doc, font, b"FirstChar").unwrap_or(0.0) as u32;
            if let Some(Object::Array(w)) = dict_get(doc, font, b"Widths") {
                has_widths = true;
                for (k, v) in w.iter().enumerate() {
                    if let Some(v) = num(deref(doc, v)) {
                        widths.insert(first + k as u32, v * scale);
                    }
                }
            }
        }

        let embedded = fd.is_some_and(|fd| fd.has(b"FontFile") || fd.has(b"FontFile2") || fd.has(b"FontFile3"))
            || subtype == "Type3";
        let program = fd
            .and_then(|fd| dict_get(doc, fd, b"FontFile2"))
            .and_then(|o| o.as_stream().ok())
            .map(|s| s.decompressed_content().unwrap_or_else(|_| s.content.clone()))
            .map(std::sync::Arc::new);
        let mut ascent = fd.and_then(|fd| dict_num(doc, fd, b"Ascent")).unwrap_or(0.0) / 1000.0;
        let mut descent = fd.and_then(|fd| dict_num(doc, fd, b"Descent")).unwrap_or(0.0) / 1000.0;
        if !(0.3..=1.5).contains(&ascent) || subtype == "Type3" {
            ascent = 0.8;
        }
        if !(-0.6..=-0.05).contains(&descent) || subtype == "Type3" {
            descent = -0.2;
        }

        FontInfo {
            base_name,
            two_byte,
            widths,
            default_width,
            has_widths,
            ascent,
            descent,
            embedded,
            program,
            cid_identity,
        }
    }

    fn codes(&self, bytes: &[u8]) -> Vec<u32> {
        if self.two_byte {
            bytes
                .chunks(2)
                .map(|c| {
                    if c.len() == 2 {
                        (c[0] as u32) << 8 | c[1] as u32
                    } else {
                        c[0] as u32
                    }
                })
                .collect()
        } else {
            bytes.iter().map(|b| *b as u32).collect()
        }
    }

    fn width(&self, code: u32) -> f64 {
        if let Some(w) = self.widths.get(&code) {
            return *w;
        }
        if !self.has_widths && !self.two_byte {
            return standard_width(&self.base_name, code);
        }
        self.default_width
    }

    /// Whether the font can draw `code` (standing for `ch`). Checked in the
    /// embedded program when possible; otherwise a guess: subset fonts usually
    /// give a width of 0 to the glyphs that were left out.
    fn glyph(&self, code: u32, ch: Option<char>) -> Glyph {
        if let Some(program) = &self.program
            && (!self.two_byte || self.cid_identity)
        {
            match crate::fonts::program_glyph(program, self.cid_identity, code, ch) {
                Some(None) => return Glyph::Missing,
                Some(Some(advance)) => {
                    if !self.has_widths {
                        return Glyph::Present;
                    }
                    // The glyph is there, but a subset often declares a
                    // width of 0 (or none) for the codes it did not use.
                    return match self.widths.get(&code) {
                        Some(w) if *w > 0.0 => Glyph::Present,
                        Some(_) if self.two_byte => Glyph::Missing,
                        _ => Glyph::NeedsWidth(advance),
                    };
                }
                None => {}
            }
        }
        if !self.embedded || self.two_byte || !self.has_widths {
            return Glyph::Present;
        }
        if self.widths.get(&code).is_some_and(|w| *w > 0.0) {
            Glyph::Present
        } else {
            Glyph::Missing
        }
    }

    /// Display name without the subset prefix (`ABCDEF+Arial` → `Arial`).
    pub fn display_name(&self) -> String {
        match self.base_name.split_once('+') {
            Some((prefix, rest)) if prefix.len() == 6 => rest.to_string(),
            _ => self.base_name.clone(),
        }
    }
}

/// The standard PDF font closest in style to `base`.
fn similar_standard_font(base: &str) -> &'static str {
    let b = base.to_ascii_lowercase();
    let bold = ["bold", "black", "heavy", "semibold", "demi"]
        .iter()
        .any(|k| b.contains(k));
    let italic = b.contains("italic") || b.contains("oblique");
    let family = if b.contains("courier") || b.contains("mono") || b.contains("consol") {
        2
    } else if b.contains("times")
        || (b.contains("serif") && !b.contains("sans"))
        || ["georgia", "garamond", "cambria", "minion", "palatino", "baskerville"]
            .iter()
            .any(|k| b.contains(k))
    {
        1
    } else {
        0
    };
    match (family, bold, italic) {
        (0, false, false) => "Helvetica",
        (0, true, false) => "Helvetica-Bold",
        (0, false, true) => "Helvetica-Oblique",
        (0, true, true) => "Helvetica-BoldOblique",
        (1, false, false) => "Times-Roman",
        (1, true, false) => "Times-Bold",
        (1, false, true) => "Times-Italic",
        (1, true, true) => "Times-BoldItalic",
        (_, false, false) => "Courier",
        (_, true, false) => "Courier-Bold",
        (_, false, true) => "Courier-Oblique",
        (_, true, true) => "Courier-BoldOblique",
    }
}

// ---------------------------------------------------------------------------
// Content analysis
// ---------------------------------------------------------------------------

/// A piece of text drawn by one text-showing operator.
#[derive(Clone, Debug)]
pub struct TextRun {
    /// Index of the (first) operator in the decoded content stream. Identifies the run.
    pub op_index: usize,
    /// All the operators merged into this run (pieces of the same line), first one first.
    pub ops: Vec<usize>,
    /// Decoded text (Unicode).
    pub text: String,
    /// Whether the text could be decoded (and so can be edited).
    pub editable: bool,
    /// Bounding box in PDF user space: `[x0, y0, x1, y1]`.
    pub bbox: [f64; 4],
    pub font_key: Vec<u8>,
    pub font_name: String,
    /// Apparent font size, in points.
    pub font_size: f64,

    // State needed to redraw the text elsewhere.
    tm: Mat,
    ctm: Mat,
    fs: f64,
    tc: f64,
    tw: f64,
    th: f64,
    rise: f64,
    advance: f64,
    fill_ops: Vec<Operation>,
    hex: bool,
}

#[derive(Clone)]
struct GState {
    ctm: Mat,
    font: Option<Vec<u8>>,
    fs: f64,
    tc: f64,
    tw: f64,
    th: f64,
    tl: f64,
    rise: f64,
    fill_ops: Vec<Operation>,
}

impl Default for GState {
    fn default() -> Self {
        GState {
            ctm: Mat::IDENTITY,
            font: None,
            fs: 0.0,
            tc: 0.0,
            tw: 0.0,
            th: 1.0,
            tl: 0.0,
            rise: 0.0,
            fill_ops: Vec::new(),
        }
    }
}

struct Analysis {
    runs: Vec<TextRun>,
    /// `q` nesting depth left open at the end of the stream.
    end_depth: usize,
    end_ctm: Mat,
}

struct FontEntry<'a> {
    info: FontInfo,
    encoding: Option<Encoding<'a>>,
}

fn load_fonts<'a>(doc: &'a Document, page_id: ObjectId) -> HashMap<Vec<u8>, FontEntry<'a>> {
    let fonts: BTreeMap<Vec<u8>, &Dictionary> = doc.get_page_fonts(page_id).unwrap_or_default();
    fonts
        .into_iter()
        .map(|(k, d)| {
            let entry = FontEntry {
                info: FontInfo::from_dict(doc, d),
                encoding: d.get_font_encoding(doc).ok(),
            };
            (k, entry)
        })
        .collect()
}

fn analyze(doc: &Document, page_id: ObjectId, ops: &[Operation]) -> Analysis {
    let fonts = load_fonts(doc, page_id);
    let mut gs = GState::default();
    let mut stack: Vec<GState> = Vec::new();
    let mut tm = Mat::IDENTITY;
    let mut tlm = Mat::IDENTITY;
    let mut runs = Vec::new();

    for (index, op) in ops.iter().enumerate() {
        let n = |i: usize| op.operands.get(i).and_then(num).unwrap_or(0.0);
        match op.operator.as_str() {
            "q" => stack.push(gs.clone()),
            "Q" => {
                if let Some(s) = stack.pop() {
                    gs = s;
                }
            }
            "cm" if op.operands.len() == 6 => {
                let m = Mat([n(0), n(1), n(2), n(3), n(4), n(5)]);
                gs.ctm = m.then(&gs.ctm);
            }
            "g" | "rg" | "k" | "cs" => gs.fill_ops = vec![op.clone()],
            "sc" | "scn" => {
                gs.fill_ops.retain(|o| o.operator == "cs");
                gs.fill_ops.push(op.clone());
            }
            "BT" => {
                tm = Mat::IDENTITY;
                tlm = Mat::IDENTITY;
            }
            "Tf" => {
                gs.font = op.operands.first().and_then(|o| o.as_name().ok()).map(|n| n.to_vec());
                gs.fs = n(1);
            }
            "Tc" => gs.tc = n(0),
            "Tw" => gs.tw = n(0),
            "Tz" => gs.th = n(0) / 100.0,
            "TL" => gs.tl = n(0),
            "Ts" => gs.rise = n(0),
            "Td" => {
                tlm = Mat::translate(n(0), n(1)).then(&tlm);
                tm = tlm;
            }
            "TD" => {
                gs.tl = -n(1);
                tlm = Mat::translate(n(0), n(1)).then(&tlm);
                tm = tlm;
            }
            "Tm" if op.operands.len() == 6 => {
                tlm = Mat([n(0), n(1), n(2), n(3), n(4), n(5)]);
                tm = tlm;
            }
            "T*" => {
                tlm = Mat::translate(0.0, -gs.tl).then(&tlm);
                tm = tlm;
            }
            "Tj" | "'" | "\"" | "TJ" => {
                if op.operator == "\"" {
                    gs.tw = n(0);
                    gs.tc = n(1);
                }
                if op.operator == "'" || op.operator == "\"" {
                    tlm = Mat::translate(0.0, -gs.tl).then(&tlm);
                    tm = tlm;
                }
                let font_key = gs.font.clone().unwrap_or_default();
                let font = fonts.get(&font_key);
                // Collect the strings (and TJ adjustments) of the operator.
                let parts: Vec<&Object> = match op.operator.as_str() {
                    "TJ" => op
                        .operands
                        .first()
                        .and_then(|o| o.as_array().ok())
                        .map(|a| a.iter().collect())
                        .unwrap_or_default(),
                    "\"" => op.operands.get(2).into_iter().collect(),
                    _ => op.operands.first().into_iter().collect(),
                };

                let mut text = String::new();
                let mut editable = font.is_some();
                let mut advance = 0.0;
                let mut hex = false;
                for part in parts {
                    match part {
                        Object::String(bytes, format) => {
                            hex |= *format == StringFormat::Hexadecimal;
                            if let Some(f) = font {
                                for code in f.info.codes(bytes) {
                                    let space = !f.info.two_byte && code == 32;
                                    advance +=
                                        (f.info.width(code) * gs.fs + gs.tc + if space { gs.tw } else { 0.0 }) * gs.th;
                                }
                                match f.encoding.as_ref().map(|e| e.bytes_to_string(bytes)) {
                                    Some(Ok(s)) => text.push_str(&s),
                                    _ => {
                                        editable = false;
                                        text.push('�');
                                    }
                                }
                            }
                        }
                        other => {
                            if let Some(adj) = num(other) {
                                advance -= adj / 1000.0 * gs.fs * gs.th;
                                // A large negative adjustment is how many producers write a space.
                                if adj < -200.0 && !text.is_empty() && !text.ends_with(' ') {
                                    text.push(' ');
                                }
                            }
                        }
                    }
                }

                let start = tm;
                tm = Mat::translate(advance, 0.0).then(&tm);

                let Some(font) = font else { continue };
                if text.trim().is_empty() {
                    continue;
                }
                let full = start.then(&gs.ctm);
                let y0 = font.info.descent * gs.fs + gs.rise;
                let y1 = font.info.ascent * gs.fs + gs.rise;
                let pts = [
                    full.apply(0.0, y0),
                    full.apply(advance, y0),
                    full.apply(0.0, y1),
                    full.apply(advance, y1),
                ];
                let bbox = [
                    pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
                    pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
                    pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
                    pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max),
                ];
                let [_, _, c, d, _, _] = full.0;
                let font_size = gs.fs.abs() * (c * c + d * d).sqrt();

                runs.push(TextRun {
                    op_index: index,
                    ops: vec![index],
                    text: text.trim_end().to_string(),
                    editable,
                    bbox,
                    font_key: font_key.clone(),
                    font_name: font.info.display_name(),
                    font_size,
                    tm: start,
                    ctm: gs.ctm,
                    fs: gs.fs,
                    tc: gs.tc,
                    tw: gs.tw,
                    th: gs.th,
                    rise: gs.rise,
                    advance,
                    fill_ops: gs.fill_ops.clone(),
                    hex,
                });
            }
            _ => {}
        }
    }

    Analysis {
        runs,
        end_depth: stack.len(),
        end_ctm: gs.ctm,
    }
}

/// Merge consecutive runs that continue each other on the same line with the
/// same font: producers often split words to kern them ("Go t" + "o class").
fn merge_runs(raw: Vec<TextRun>) -> Vec<TextRun> {
    let mut out: Vec<TextRun> = Vec::new();
    // End of the last piece of the current group, in user space before CTM.
    let mut last_end: Option<Mat> = None;
    for run in raw {
        if let (Some(group), Some(end)) = (out.last_mut(), last_end) {
            let same_style = group.font_key == run.font_key
                && (group.fs - run.fs).abs() < 1e-6
                && group.ctm == run.ctm
                && (group.th - run.th).abs() < 1e-6
                && (group.rise - run.rise).abs() < 1e-6
                && group.tm.0[..4]
                    .iter()
                    .zip(&run.tm.0[..4])
                    .all(|(a, b)| (a - b).abs() < 1e-6)
                && format!("{:?}", group.fill_ops) == format!("{:?}", run.fill_ops);
            // Offset of the new piece from the end of the previous one, in text space.
            let gap = run.tm.0[..4].iter().all(|v| v.is_finite()).then(|| {
                let lin = Mat([run.tm.0[0], run.tm.0[1], run.tm.0[2], run.tm.0[3], 0.0, 0.0]);
                lin.inverse()
                    .map(|inv| inv.apply(run.tm.0[4] - end.0[4], run.tm.0[5] - end.0[5]))
            });
            if let (true, Some(Some((gx, gy)))) = (same_style, gap) {
                let em = run.fs.abs().max(1e-6);
                if gy.abs() < 0.1 * em && gx > -0.3 * em && gx < 1.2 * em {
                    if gx > 0.15 * em && !group.text.ends_with(' ') && !run.text.starts_with(' ') {
                        group.text.push(' ');
                    }
                    group.text.push_str(&run.text);
                    group.editable &= run.editable;
                    group.ops.push(run.op_index);
                    group.bbox = [
                        group.bbox[0].min(run.bbox[0]),
                        group.bbox[1].min(run.bbox[1]),
                        group.bbox[2].max(run.bbox[2]),
                        group.bbox[3].max(run.bbox[3]),
                    ];
                    last_end = Some(Mat::translate(run.advance, 0.0).then(&run.tm));
                    continue;
                }
            }
        }
        last_end = Some(Mat::translate(run.advance, 0.0).then(&run.tm));
        out.push(run);
    }
    out
}

/// Most a page's content may decode to: protects against decompression bombs.
const MAX_CONTENT_SIZE: usize = 256 << 20;

/// The decoded operators of a page (all its content streams, in order).
///
/// Unlike `Document::get_and_decode_page_content`, a stream declaring an empty
/// filter list (`/Filter []`) is read as it is: lopdf decodes it to nothing,
/// which hid all the text of such pages.
fn page_content(doc: &Document, page_id: ObjectId) -> Result<Content, lopdf::Error> {
    let mut data = Vec::new();
    for id in doc.get_page_contents(page_id) {
        let Ok(stream) = doc.get_object(id).and_then(Object::as_stream) else {
            continue;
        };
        let remaining = MAX_CONTENT_SIZE.saturating_sub(data.len());
        if stream.filters().is_ok_and(|f| f.is_empty()) {
            data.extend_from_slice(&stream.content);
        } else {
            match stream.decompressed_content_with_limit(remaining) {
                Ok(d) => data.extend_from_slice(&d),
                Err(e @ lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded { .. })) => {
                    return Err(e);
                }
                // Unknown or broken filter: the raw bytes may still be readable.
                Err(_) => data.extend_from_slice(&stream.content),
            }
        }
        data.push(b'\n');
    }
    Content::decode(&data)
}

/// All the text runs of a page, in content-stream order.
pub fn page_runs(doc: &Document, page_id: ObjectId) -> Vec<TextRun> {
    match page_content(doc, page_id) {
        Ok(content) => merge_runs(analyze(doc, page_id, &content.operations).runs),
        Err(_) => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Editing
// ---------------------------------------------------------------------------

/// Why the document could not be changed or written.
#[derive(Debug)]
pub enum EngineError {
    UnreadableContent(lopdf::Error),
    /// The run to edit is not on the page any more.
    RunGone,
    CannotWriteContent(lopdf::Error),
    PageNotFound(lopdf::Error),
    /// Another problem in the structure of the document.
    Pdf(lopdf::Error),
    Io(std::io::Error),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::UnreadableContent(e) => f.write_str(&T::ErrUnreadableContent.fill(&[e])),
            EngineError::RunGone => f.write_str(T::ErrRunGone.get()),
            EngineError::CannotWriteContent(e) => f.write_str(&T::ErrCannotWriteContent.fill(&[e])),
            EngineError::PageNotFound(e) => f.write_str(&T::ErrPageNotFound.fill(&[e])),
            EngineError::Pdf(e) => e.fmt(f),
            EngineError::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<lopdf::Error> for EngineError {
    fn from(e: lopdf::Error) -> Self {
        EngineError::Pdf(e)
    }
}

impl From<std::io::Error> for EngineError {
    fn from(e: std::io::Error) -> Self {
        EngineError::Io(e)
    }
}

/// How a replacement was done.
#[derive(Debug, Clone, PartialEq)]
pub enum EditOutcome {
    /// The new text was written with the original font.
    SameFont,
    /// The embedded font lacked some glyphs: the text was redrawn with the
    /// same font installed on the system (named here).
    SystemFont(String),
    /// No matching font was found: the text was redrawn with a similar
    /// standard font (named here).
    Substituted(String),
}

/// Replace the text of the run at `op_index` on the page with `new_text`.
pub fn replace_run(
    doc: &mut Document,
    page_id: ObjectId,
    op_index: usize,
    new_text: &str,
) -> Result<EditOutcome, EngineError> {
    let content = page_content(doc, page_id).map_err(EngineError::UnreadableContent)?;
    let mut ops = content.operations;
    let analysis = analyze(doc, page_id, &ops);
    let group = merge_runs(analysis.runs.clone())
        .into_iter()
        .find(|r| r.op_index == op_index)
        .ok_or(EngineError::RunGone)?;
    let run = analysis
        .runs
        .iter()
        .find(|r| r.op_index == op_index)
        .cloned()
        .ok_or(EngineError::RunGone)?;

    // The whole text goes into the first piece: empty the other ones.
    for &i in &group.ops[1..] {
        let op = &mut ops[i];
        let empty = Object::String(Vec::new(), StringFormat::Literal);
        match op.operator.as_str() {
            "\"" => {
                op.operands.truncate(2);
                op.operands.push(empty);
            }
            "TJ" => {
                op.operator = "Tj".into();
                op.operands = vec![empty];
            }
            _ => op.operands = vec![empty],
        }
    }

    // 1. Try to write the text with the original font.
    let same_font_bytes = {
        let fonts = load_fonts(doc, page_id);
        fonts.get(&run.font_key).and_then(|f| {
            let enc = f.encoding.as_ref()?;
            let bytes = enc.string_to_bytes(new_text);
            let round_trip = enc.bytes_to_string(&bytes).ok()?;
            if round_trip != new_text {
                return None;
            }
            let mut fixes = BTreeMap::new();
            for c in f.info.codes(&bytes) {
                let code_bytes = if f.info.two_byte {
                    (c as u16).to_be_bytes().to_vec()
                } else {
                    vec![c as u8]
                };
                let ch = enc.bytes_to_string(&code_bytes).ok().and_then(|s| s.chars().next());
                match f.info.glyph(c, ch) {
                    Glyph::Missing => return None,
                    Glyph::Present => {}
                    Glyph::NeedsWidth(w) => {
                        fixes.insert(c, w);
                    }
                }
            }
            Some((bytes, f.info.two_byte, fixes))
        })
    };
    // Declare the widths of the glyphs the subset has but never used.
    let same_font_bytes = same_font_bytes.filter(|(_, two_byte, fixes)| {
        fixes.is_empty() || set_widths(doc, page_id, &run.font_key, *two_byte, fixes).is_some()
    });

    if let Some((bytes, two_byte, _)) = same_font_bytes {
        let format = if run.hex || two_byte {
            StringFormat::Hexadecimal
        } else {
            StringFormat::Literal
        };
        let string = Object::String(bytes, format);
        let op = &mut ops[op_index];
        match op.operator.as_str() {
            "\"" => op.operands.truncate(2),
            _ => op.operands.clear(),
        }
        if op.operator == "TJ" {
            op.operator = "Tj".into();
        }
        op.operands.push(string);
        write_content(doc, page_id, ops)?;
        return Ok(EditOutcome::SameFont);
    }

    // 2. Fallback: hide the original glyphs (keeping their advance so the rest
    //    of the line does not move) and draw the new text on top, with the same
    //    font taken from the system if installed, else a similar standard font.
    let original_name = {
        let fonts = load_fonts(doc, page_id);
        fonts
            .get(&run.font_key)
            .map(|f| f.info.base_name.clone())
            .unwrap_or_default()
    };
    let system = crate::fonts::find(&original_name).and_then(|sf| Some((sf, crate::fonts::embed(doc, sf, new_text)?)));
    let (font_key, bytes, outcome) = match system {
        Some((sf, (font_id, bytes))) => {
            let key = format!("PEdS{}", font_id.0).into_bytes();
            add_font_resource(doc, page_id, &key, font_id)?;
            let name = if sf.full_name.is_empty() {
                sf.ps_name.clone()
            } else {
                sf.full_name.clone()
            };
            (
                key,
                Object::String(bytes, StringFormat::Hexadecimal),
                EditOutcome::SystemFont(name),
            )
        }
        None => {
            let base14 = similar_standard_font(&original_name);
            let key = ensure_standard_font(doc, page_id, base14)?;
            let win_ansi = Encoding::SimpleEncoding(b"WinAnsiEncoding");
            let mut bytes = Vec::new();
            for ch in new_text.chars() {
                let s = ch.to_string();
                let b = win_ansi.string_to_bytes(&s);
                if win_ansi.bytes_to_string(&b).ok().as_deref() == Some(s.as_str()) {
                    bytes.extend(b);
                } else {
                    bytes.push(b'?');
                }
            }
            (
                key,
                Object::String(bytes, StringFormat::Literal),
                EditOutcome::Substituted(base14.to_string()),
            )
        }
    };

    let scale = run.fs * run.th;
    let skip = if scale.abs() > 1e-9 {
        -run.advance * 1000.0 / scale
    } else {
        0.0
    };
    let skip_op = Operation::new("TJ", vec![Object::Array(vec![real(skip)])]);
    let original = ops[op_index].clone();
    let replacement = match original.operator.as_str() {
        "'" => vec![Operation::new("T*", vec![]), skip_op],
        "\"" => vec![
            Operation::new("Tw", vec![original.operands[0].clone()]),
            Operation::new("Tc", vec![original.operands[1].clone()]),
            Operation::new("T*", vec![]),
            skip_op,
        ],
        _ => vec![skip_op],
    };
    ops.splice(op_index..=op_index, replacement);

    // Balance the stream so the new text is drawn in a clean graphics state.
    if !new_text.is_empty() {
        for _ in 0..analysis.end_depth {
            ops.push(Operation::new("Q", vec![]));
        }
        // The CTM left at the end of the stream is undone in the overlay's `cm`
        // (inserting a `q` at the start would shift every operator index).
        let overlay_cm = match analysis.end_ctm.inverse() {
            Some(inv) => run.ctm.then(&inv),
            None => run.ctm,
        };
        ops.push(Operation::new("q", vec![]));
        ops.push(Operation::new("cm", overlay_cm.to_operands()));
        ops.extend(run.fill_ops.iter().cloned());
        ops.push(Operation::new("BT", vec![]));
        ops.push(Operation::new("Tf", vec![Object::Name(font_key), real(run.fs)]));
        ops.push(Operation::new("Tc", vec![real(run.tc)]));
        ops.push(Operation::new("Tw", vec![real(run.tw)]));
        ops.push(Operation::new("Tz", vec![real(run.th * 100.0)]));
        ops.push(Operation::new("Ts", vec![real(run.rise)]));
        ops.push(Operation::new("Tm", run.tm.to_operands()));
        ops.push(Operation::new("Tj", vec![bytes]));
        ops.push(Operation::new("ET", vec![]));
        ops.push(Operation::new("Q", vec![]));
    }

    write_content(doc, page_id, ops)?;
    Ok(outcome)
}

/// Object id of the font registered under `key` in the page resources.
fn font_object_id(doc: &Document, page_id: ObjectId, key: &[u8]) -> Option<ObjectId> {
    let (own, inherited_ids) = doc.get_page_resources(page_id).ok()?;
    let mut dicts: Vec<&Dictionary> = own.into_iter().collect();
    dicts.extend(inherited_ids.iter().filter_map(|id| doc.get_dictionary(*id).ok()));
    dicts.into_iter().find_map(|res| {
        let fonts = dict_get(doc, res, b"Font")?.as_dict().ok()?;
        fonts.get(key).ok()?.as_reference().ok()
    })
}

/// Declare in the font dictionary the widths (thousandths of an em) of codes
/// whose glyphs exist in the embedded program but were declared with no width.
fn set_widths(
    doc: &mut Document,
    page_id: ObjectId,
    key: &[u8],
    two_byte: bool,
    fixes: &BTreeMap<u32, f64>,
) -> Option<()> {
    let font_id = font_object_id(doc, page_id, key)?;
    if two_byte {
        let desc_id = {
            let font = doc.get_dictionary(font_id).ok()?;
            dict_get(doc, font, b"DescendantFonts")?
                .as_array()
                .ok()?
                .first()?
                .as_reference()
                .ok()?
        };
        let mut extra = Vec::new();
        for (code, w) in fixes {
            extra.push(Object::Integer(*code as i64));
            extra.push(Object::Array(vec![real(w.round())]));
        }
        let entry = doc.get_dictionary(desc_id).ok()?.get(b"W").ok().cloned();
        match entry {
            Some(Object::Reference(id)) => match doc.get_object_mut(id).ok()? {
                Object::Array(a) => a.extend(extra),
                _ => return None,
            },
            Some(Object::Array(mut a)) => {
                a.extend(extra);
                doc.get_dictionary_mut(desc_id).ok()?.set("W", Object::Array(a));
            }
            None => doc.get_dictionary_mut(desc_id).ok()?.set("W", Object::Array(extra)),
            _ => return None,
        }
    } else {
        let (mut first, widths_ref, mut widths) = {
            let font = doc.get_dictionary(font_id).ok()?;
            let first = dict_num(doc, font, b"FirstChar")? as u32;
            match font.get(b"Widths").ok()? {
                Object::Reference(id) => (first, Some(*id), doc.get_object(*id).ok()?.as_array().ok()?.clone()),
                Object::Array(a) => (first, None, a.clone()),
                _ => return None,
            }
        };
        for (&code, w) in fixes {
            if code < first {
                let pad = (first - code) as usize;
                widths.splice(0..0, std::iter::repeat_n(Object::Integer(0), pad));
                first = code;
            }
            let i = (code - first) as usize;
            if i >= widths.len() {
                widths.resize(i + 1, Object::Integer(0));
            }
            widths[i] = real(w.round());
        }
        let last = first + widths.len() as u32 - 1;
        let font = doc.get_dictionary_mut(font_id).ok()?;
        font.set("FirstChar", Object::Integer(first as i64));
        font.set("LastChar", Object::Integer(last as i64));
        match widths_ref {
            Some(id) => *doc.get_object_mut(id).ok()? = Object::Array(widths),
            None => font.set("Widths", Object::Array(widths)),
        }
    }
    Some(())
}

/// Replace the page's content with `ops`, in a fresh (compressed) stream so
/// that streams shared with other pages are left untouched.
fn write_content(doc: &mut Document, page_id: ObjectId, ops: Vec<Operation>) -> Result<(), EngineError> {
    let data = Content { operations: ops }
        .encode()
        .map_err(EngineError::CannotWriteContent)?;
    let mut stream = lopdf::Stream::new(Dictionary::new(), data);
    let _ = stream.compress();
    let id = doc.add_object(stream);
    let page = doc.get_dictionary_mut(page_id).map_err(EngineError::PageNotFound)?;
    page.set("Contents", Object::Reference(id));
    Ok(())
}

/// Make sure the page resources contain the standard font `base`; return its
/// resource name.
fn ensure_standard_font(doc: &mut Document, page_id: ObjectId, base: &str) -> Result<Vec<u8>, EngineError> {
    let key = format!("PEd{}", base.replace('-', "")).into_bytes();
    if doc.get_page_fonts(page_id).unwrap_or_default().contains_key(&key) {
        return Ok(key);
    }
    let font_id = doc.add_object(Object::Dictionary(Dictionary::from_iter(vec![
        ("Type", Object::Name(b"Font".to_vec())),
        ("Subtype", Object::Name(b"Type1".to_vec())),
        ("BaseFont", Object::Name(base.as_bytes().to_vec())),
        ("Encoding", Object::Name(b"WinAnsiEncoding".to_vec())),
    ])));
    add_font_resource(doc, page_id, &key, font_id)?;
    Ok(key)
}

/// Register the font object `font_id` in the page resources under the name `key`.
fn add_font_resource(doc: &mut Document, page_id: ObjectId, key: &[u8], font_id: ObjectId) -> Result<(), EngineError> {
    // Make sure the page has its own /Resources (they may be inherited).
    let own = doc.get_dictionary(page_id)?.get(b"Resources").ok().cloned();
    let res_ref = match own {
        Some(Object::Reference(id)) => Some(id),
        Some(Object::Dictionary(_)) => None,
        _ => {
            let inherited_res = inherited(doc, page_id, b"Resources")
                .and_then(|o| o.as_dict().ok())
                .cloned()
                .unwrap_or_default();
            doc.get_dictionary_mut(page_id)?
                .set("Resources", Object::Dictionary(inherited_res));
            None
        }
    };

    let font_entry = {
        let res = match res_ref {
            Some(id) => doc.get_dictionary(id),
            None => doc.get_dictionary(page_id).and_then(|p| p.get(b"Resources")?.as_dict()),
        }?;
        res.get(b"Font").ok().cloned()
    };

    match font_entry {
        Some(Object::Reference(fid)) => {
            doc.get_dictionary_mut(fid)?
                .set(key.to_vec(), Object::Reference(font_id));
        }
        other => {
            let mut fonts = match other {
                Some(Object::Dictionary(d)) => d,
                _ => Dictionary::new(),
            };
            fonts.set(key.to_vec(), Object::Reference(font_id));
            let res = match res_ref {
                Some(id) => doc.get_dictionary_mut(id),
                None => doc
                    .get_dictionary_mut(page_id)
                    .and_then(|p| p.get_mut(b"Resources")?.as_dict_mut()),
            }?;
            res.set("Font", Object::Dictionary(fonts));
        }
    }
    Ok(())
}

/// Serialize the document to bytes.
pub fn to_bytes(doc: &Document) -> Result<Vec<u8>, EngineError> {
    let mut copy = doc.clone();
    let mut out = Vec::new();
    copy.save_to(&mut out)?;
    Ok(out)
}

/// Clean up and save the document to `path`.
pub fn save(doc: &Document, path: &std::path::Path) -> Result<(), EngineError> {
    let mut copy = doc.clone();
    copy.prune_objects();
    copy.compress();
    let mut out = Vec::new();
    copy.save_to(&mut out)?;
    Ok(std::fs::write(path, out)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    /// A one-page PDF with a non-embedded Helvetica font.
    fn sample() -> (Document, ObjectId) {
        sample_with_font("Helvetica")
    }

    fn sample_with_font(base: &str) -> (Document, ObjectId) {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => Object::Name(base.as_bytes().to_vec()),
            "Encoding" => "WinAnsiEncoding",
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
        let content_id = doc.add_object(lopdf::Stream::new(dictionary! {}, content.encode().unwrap()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content_id,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        (doc, page_id)
    }

    #[test]
    fn finds_and_replaces_text() {
        let (mut doc, page) = sample();
        let runs = page_runs(&doc, page);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "Bonjour le monde");
        assert!((runs[0].bbox[0] - 100.0).abs() < 1e-6);
        assert!((runs[0].font_size - 24.0).abs() < 1e-6);

        let outcome = replace_run(&mut doc, page, runs[0].op_index, "Salut à tous").unwrap();
        assert_eq!(outcome, EditOutcome::SameFont);
        let runs = page_runs(&doc, page);
        assert_eq!(runs[0].text, "Salut à tous");

        // Round trip through serialization.
        let bytes = to_bytes(&doc).unwrap();
        let reloaded = Document::load_mem(&bytes).unwrap();
        let page = *reloaded.get_pages().values().next().unwrap();
        assert_eq!(page_runs(&reloaded, page)[0].text, "Salut à tous");
    }

    /// lopdf decodes a stream with `/Filter []` to nothing: its text must still be found.
    #[test]
    fn reads_streams_with_an_empty_filter_list() {
        let (mut doc, page) = sample();
        let content_id = doc.get_page_contents(page)[0];
        let stream = doc.get_object_mut(content_id).unwrap().as_stream_mut().unwrap();
        stream.dict.set("Filter", Object::Array(vec![]));
        assert!(
            doc.get_and_decode_page_content(page).unwrap().operations.is_empty(),
            "lopdf was fixed"
        );
        let runs = page_runs(&doc, page);
        assert_eq!(texts_of(&runs), ["Bonjour le monde"]);
        replace_run(&mut doc, page, runs[0].op_index, "Salut").unwrap();
        assert_eq!(texts_of(&page_runs(&doc, page)), ["Salut"]);
    }

    fn texts_of(runs: &[TextRun]) -> Vec<&str> {
        runs.iter().map(|r| r.text.as_str()).collect()
    }

    #[test]
    fn uses_the_installed_font_when_glyphs_are_missing() {
        if crate::fonts::find("Arial").is_none() {
            return; // no Arial on this machine
        }
        let (mut doc, page) = sample_with_font("Arial");
        let op = page_runs(&doc, page)[0].op_index;
        let outcome = replace_run(&mut doc, page, op, "Prix → 5 €").unwrap();
        assert!(matches!(outcome, EditOutcome::SystemFont(_)), "{outcome:?}");
        let runs = page_runs(&doc, page);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "Prix → 5 €");
        assert!((runs[0].bbox[0] - 100.0).abs() < 1e-6);
        // The embedded subset can be edited again with the same font.
        let outcome = replace_run(&mut doc, page, runs[0].op_index, "5 € → Prix").unwrap();
        assert_eq!(outcome, EditOutcome::SameFont);
        let bytes = to_bytes(&doc).unwrap();
        assert!(hayro::hayro_syntax::Pdf::new(std::sync::Arc::new(bytes)).is_ok());
    }

    #[test]
    fn substitutes_when_glyphs_are_missing() {
        let (mut doc, page) = sample();
        let op = page_runs(&doc, page)[0].op_index;
        // "€" is in WinAnsi but "→" is not: the original font cannot encode it.
        let outcome = replace_run(&mut doc, page, op, "Prix → 5 €").unwrap();
        assert_eq!(outcome, EditOutcome::Substituted("Helvetica".into()));
        let runs = page_runs(&doc, page);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "Prix ? 5 €");
        assert!((runs[0].bbox[0] - 100.0).abs() < 1e-6);
    }
}
