//! Page rasterization on a background thread (hayro, pure Rust).

use eframe::egui;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Page,
    Thumb,
}

enum Job {
    Load { generation: u64, data: Arc<Vec<u8>> },
    Render { generation: u64, page: usize, scale: f32, kind: Kind },
}

pub struct Rendered {
    pub generation: u64,
    pub page: usize,
    pub kind: Kind,
    pub scale: f32,
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
}

pub enum Message {
    Rendered(Rendered),
    LoadFailed(String),
}

pub struct Renderer {
    jobs: Sender<Job>,
    pub results: Receiver<Message>,
}

impl Renderer {
    pub fn new(ctx: egui::Context) -> Self {
        let (job_tx, job_rx) = channel::<Job>();
        let (res_tx, res_rx) = channel::<Message>();
        std::thread::Builder::new()
            .name("pdf-render".into())
            .spawn(move || worker(job_rx, res_tx, ctx))
            .expect("failed to start the render thread");
        Renderer {
            jobs: job_tx,
            results: res_rx,
        }
    }

    pub fn load(&self, generation: u64, data: Arc<Vec<u8>>) {
        let _ = self.jobs.send(Job::Load { generation, data });
    }

    pub fn render(&self, generation: u64, page: usize, scale: f32, kind: Kind) {
        let _ = self.jobs.send(Job::Render {
            generation,
            page,
            scale,
            kind,
        });
    }
}

fn worker(jobs: Receiver<Job>, results: Sender<Message>, ctx: egui::Context) {
    let settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let mut pdf: Option<(u64, Pdf)> = None;
    let mut queue: VecDeque<(u64, usize, f32, Kind)> = VecDeque::new();

    loop {
        // Block for one job when idle, then drain everything that is waiting.
        if queue.is_empty() {
            match jobs.recv() {
                Ok(job) => handle(job, &mut pdf, &mut queue, &results),
                Err(_) => return,
            }
        }
        while let Ok(job) = jobs.try_recv() {
            handle(job, &mut pdf, &mut queue, &results);
        }

        // Most recent requests first: they match what is on screen now.
        let Some((generation, page, scale, kind)) = queue.pop_back() else { continue };
        let Some((current, doc)) = &pdf else { continue };
        if *current != generation {
            continue;
        }
        let Some(p) = doc.pages().get(page) else { continue };

        let cache = RenderCache::new();
        let pixmap = hayro::render(
            p,
            &cache,
            &settings,
            &render_settings,
            &PixmapSettings {
                x_scale: scale,
                y_scale: scale,
                bg_color: WHITE,
            },
        );
        let size = [pixmap.width() as usize, pixmap.height() as usize];
        // The background is opaque, so premultiplied == straight alpha.
        let rgba = pixmap.data_as_u8_slice().to_vec();
        let _ = results.send(Message::Rendered(Rendered {
            generation,
            page,
            kind,
            scale,
            size,
            rgba,
        }));
        ctx.request_repaint();
    }
}

fn handle(
    job: Job,
    pdf: &mut Option<(u64, Pdf)>,
    queue: &mut VecDeque<(u64, usize, f32, Kind)>,
    results: &Sender<Message>,
) {
    match job {
        Job::Load { generation, data } => {
            queue.clear();
            match Pdf::new(data) {
                Ok(doc) => *pdf = Some((generation, doc)),
                Err(e) => {
                    *pdf = None;
                    let _ = results.send(Message::LoadFailed(format!("{e:?}")));
                }
            }
        }
        Job::Render {
            generation,
            page,
            scale,
            kind,
        } => {
            queue.retain(|j| !(j.1 == page && j.3 == kind));
            queue.push_back((generation, page, scale, kind));
        }
    }
}
