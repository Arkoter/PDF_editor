//! Page rasterization on a pool of background threads (hayro, pure Rust).
//!
//! * Several workers render pages in parallel; each keeps one parsed copy of
//!   the document and one `RenderCache` (fonts, glyphs…) per generation, so
//!   fonts are not re-parsed for every page.
//! * Serializing an edited document (`lopdf` -> bytes) happens off the UI
//!   thread as well.
//! * Besides whole pages, workers can render a rectangular *region* of a page
//!   at high resolution: when zoomed in, only what is on screen is rasterized.

use eframe::egui;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::page::Page;
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{self, Pixmap, RenderContext};
use hayro::{RenderCache, RenderSettings};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The whole page (possibly at a reduced resolution when zoomed in a lot).
    Page,
    /// Small preview for the side bar.
    Thumb,
    /// Part of a page at full screen resolution, used when zoomed in.
    Detail,
}

/// A region of the page in pixels at the requested scale: `[x0, y0, x1, y1]`.
pub type Region = [u32; 4];

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub generation: u64,
    pub page: usize,
    pub scale: f32,
    pub kind: Kind,
    /// `None` renders the whole page.
    pub region: Option<Region>,
}

pub struct Rendered {
    pub generation: u64,
    pub page: usize,
    pub kind: Kind,
    pub scale: f32,
    /// Top-left corner of the image, in pixels at `scale`, within the page.
    pub origin: [u32; 2],
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
}

pub enum Message {
    Rendered(Rendered),
    LoadFailed(String),
}

#[derive(Default)]
struct State {
    /// The document the workers should render.
    doc: Option<(u64, Arc<Vec<u8>>)>,
    queue: Vec<Request>,
    /// Generation whose parsing failed (reported once).
    failed: Option<u64>,
}

type Shared = Arc<(Mutex<State>, Condvar)>;

pub struct Renderer {
    shared: Shared,
    results_tx: Sender<Message>,
    pub results: Receiver<Message>,
    ctx: egui::Context,
}

impl Renderer {
    pub fn new(ctx: egui::Context) -> Self {
        let (res_tx, res_rx) = channel::<Message>();
        let shared: Shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let workers = (cores.saturating_sub(1)).clamp(2, 6);
        for i in 0..workers {
            let shared = shared.clone();
            let tx = res_tx.clone();
            let ctx = ctx.clone();
            std::thread::Builder::new()
                .name(format!("pdf-render-{i}"))
                .spawn(move || worker(shared, tx, ctx))
                .expect("failed to start a render thread");
        }
        Renderer {
            shared,
            results_tx: res_tx,
            results: res_rx,
            ctx,
        }
    }

    /// Render from already serialized PDF bytes.
    pub fn load(&self, generation: u64, data: Arc<Vec<u8>>) {
        set_doc(&self.shared, generation, data);
    }

    /// Serialize `doc` on a background thread, then render from it.
    pub fn load_document(&self, generation: u64, mut doc: lopdf::Document) {
        let shared = self.shared.clone();
        let tx = self.results_tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            match doc.save_to(&mut out) {
                Ok(()) => set_doc(&shared, generation, Arc::new(out)),
                Err(e) => {
                    let _ = tx.send(Message::LoadFailed(e.to_string()));
                    ctx.request_repaint();
                }
            }
        });
    }

    pub fn render(&self, req: Request) {
        let (lock, cvar) = &*self.shared;
        let mut st = lock.lock().unwrap();
        // A newer request for the same image replaces the older one.
        st.queue.retain(|j| !(j.page == req.page && j.kind == req.kind));
        st.queue.push(req);
        cvar.notify_one();
    }
}

fn set_doc(shared: &Shared, generation: u64, data: Arc<Vec<u8>>) {
    let (lock, cvar) = &**shared;
    let mut st = lock.lock().unwrap();
    // Serializations may finish out of order: keep the newest.
    if st.doc.as_ref().is_some_and(|(g, _)| *g > generation) {
        return;
    }
    st.doc = Some((generation, data));
    st.queue.retain(|j| j.generation >= generation);
    cvar.notify_all();
}

/// Pick the next request for `generation`: on-screen images first (details,
/// then pages), thumbnails last; the most recent request first.
fn pick(st: &mut State, generation: u64) -> Option<Request> {
    st.queue.retain(|j| j.generation >= generation);
    let rank = |k: Kind| match k {
        Kind::Detail => 0,
        Kind::Page => 1,
        Kind::Thumb => 2,
    };
    let idx = st
        .queue
        .iter()
        .enumerate()
        .filter(|(_, j)| j.generation == generation)
        .min_by_key(|(i, j)| (rank(j.kind), std::cmp::Reverse(*i)))
        .map(|(i, _)| i)?;
    Some(st.queue.remove(idx))
}

fn worker(shared: Shared, results: Sender<Message>, ctx: egui::Context) {
    let (lock, cvar) = &*shared;
    let mut tried: Option<u64> = None;
    loop {
        // Wait for a document this worker has not loaded yet.
        let (generation, data) = {
            let mut st = lock.lock().unwrap();
            loop {
                match &st.doc {
                    Some((g, d)) if Some(*g) != tried => break (*g, d.clone()),
                    _ => st = cvar.wait(st).unwrap(),
                }
            }
        };
        tried = Some(generation);
        match Pdf::new(data) {
            Ok(pdf) => serve(&pdf, generation, &shared, &results, &ctx),
            Err(e) => {
                let mut st = lock.lock().unwrap();
                if st.failed != Some(generation) {
                    st.failed = Some(generation);
                    let _ = results.send(Message::LoadFailed(format!("{e:?}")));
                    ctx.request_repaint();
                }
            }
        }
    }
}

/// Render requests for one document until a newer one is loaded.
fn serve(pdf: &Pdf, generation: u64, shared: &Shared, results: &Sender<Message>, ctx: &egui::Context) {
    let (lock, cvar) = &**shared;
    let settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let cache = RenderCache::new();
    let pages = pdf.pages();
    loop {
        let req = {
            let mut st = lock.lock().unwrap();
            loop {
                if st.doc.as_ref().is_none_or(|(g, _)| *g != generation) {
                    return;
                }
                if let Some(r) = pick(&mut st, generation) {
                    break r;
                }
                st = cvar.wait(st).unwrap();
            }
        };
        let Some(page) = pages.get(req.page) else { continue };
        let (origin, size, rgba) = rasterize(page, &cache, &settings, &render_settings, req.scale, req.region);
        let _ = results.send(Message::Rendered(Rendered {
            generation,
            page: req.page,
            kind: req.kind,
            scale: req.scale,
            origin,
            size,
            rgba,
        }));
        ctx.request_repaint();
    }
}

/// Full size of a page in pixels at `scale` (rounded up).
pub fn page_pixels(w: f64, h: f64, scale: f32) -> [u32; 2] {
    [
        ((w * scale as f64).ceil() as u32).clamp(1, u16::MAX as u32),
        ((h * scale as f64).ceil() as u32).clamp(1, u16::MAX as u32),
    ]
}

/// Render `page` (or the `region` of it, in pixels at `scale`) on a white background.
/// Returns the position and size of the image within the page, and its pixels.
pub(crate) fn rasterize<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    scale: f32,
    region: Option<Region>,
) -> ([u32; 2], [usize; 2], Vec<u8>) {
    let (w, h) = page.render_dimensions();
    let full = page_pixels(w as f64, h as f64, scale);
    let [x0, y0, x1, y1] = region.unwrap_or([0, 0, full[0], full[1]]);
    let x1 = x1.clamp(x0 + 1, full[0].max(x0 + 1));
    let y1 = y1.clamp(y0 + 1, full[1].max(y0 + 1));
    let (pw, ph) = ((x1 - x0) as u16, (y1 - y0) as u16);

    let mut rctx = RenderContext::new(pw, ph);
    let transform = Affine::translate((-(x0 as f64), -(y0 as f64)))
        * Affine::scale(scale as f64)
        * page.initial_transform(true).to_kurbo();
    hayro::render_into(page, cache, settings, render_settings, &mut rctx, transform);
    rctx.flush();
    let mut pixmap = Pixmap::new(pw, ph);
    rctx.render_with(
        &mut pixmap,
        &mut vello_cpu::Resources::default(),
        vello_cpu::RasterizerSettings {
            target_init: vello_cpu::TargetInit::Clear(WHITE),
            ..Default::default()
        },
    );
    // The background is opaque, so premultiplied == straight alpha.
    let rgba = pixmap.data_as_u8_slice().to_vec();
    ([x0, y0], [pw as usize, ph as usize], rgba)
}

#[cfg(test)]
mod bench {
    use super::*;
    use std::time::Instant;

    /// `PDF_BENCH=file.pdf cargo test --release bench -- --ignored --nocapture`
    /// (without `PDF_BENCH`: the first PDF of the local `tests/` folder).
    #[test]
    #[ignore]
    fn bench() {
        let path = std::env::var_os("PDF_BENCH")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
                let mut pdfs: Vec<_> = std::fs::read_dir(&dir)
                    .map(|d| d.filter_map(|e| e.ok().map(|e| e.path())).collect())
                    .unwrap_or_default();
                pdfs.retain(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pdf")));
                pdfs.sort();
                pdfs.into_iter().next().expect("set PDF_BENCH or put a PDF in tests/")
            });
        let bytes = std::fs::read(&path).unwrap();
        let t = Instant::now();
        let doc = lopdf::Document::load_mem(&bytes).unwrap();
        println!("lopdf load: {:?}", t.elapsed());
        let t = Instant::now();
        let mut copy = doc.clone();
        println!("clone: {:?}", t.elapsed());
        let t = Instant::now();
        let mut out = Vec::new();
        copy.save_to(&mut out).unwrap();
        println!("serialize ({} MB): {:?}", out.len() / 1_000_000, t.elapsed());

        let pdf = Pdf::new(Arc::new(bytes)).unwrap();
        let n = pdf.pages().len().min(10);
        let s = InterpreterSettings::default();
        let rs = RenderSettings::default();
        let t = Instant::now();
        for p in 0..n {
            let cache = RenderCache::new();
            rasterize(&pdf.pages()[p], &cache, &s, &rs, 1.5, None);
        }
        println!("{n} pages @1.5, fresh cache each: {:?}", t.elapsed());
        let cache = RenderCache::new();
        let t = Instant::now();
        for p in 0..n {
            rasterize(&pdf.pages()[p], &cache, &s, &rs, 1.5, None);
        }
        println!("{n} pages @1.5, shared cache: {:?}", t.elapsed());
        let t = Instant::now();
        rasterize(&pdf.pages()[0], &cache, &s, &rs, 6.0, None);
        println!("page 1 @6.0 whole: {:?}", t.elapsed());
        let t = Instant::now();
        rasterize(&pdf.pages()[0], &cache, &s, &rs, 6.0, Some([800, 1000, 2600, 2300]));
        println!("page 1 @6.0 region 1800x1300: {:?}", t.elapsed());
    }
}
