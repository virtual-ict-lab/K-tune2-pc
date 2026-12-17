//! Small thread pool that downloads and downsizes thumbnails.

use crate::worker::{Poster, UiMsg};
use image::imageops::FilterType;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Lazily loaded row lists (thumbnails only for rows near the visible range).
pub const LISTS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ThumbTarget {
    /// Library playlists.
    Playlist { gen: u64, index: usize },
    /// Sidebar (pinned / recent playlists).
    Recent { gen: u64, index: usize },
    Home { gen: u64, shelf: usize, index: usize },
    /// Card on an artist page.
    Artist { gen: u64, shelf: usize, index: usize },
    /// Row of a lazy list: 0 = playlist tracks, 1 = search results, 2 = queue.
    Row { list: usize, gen: u64, index: usize },
    Art { token: u64 },
    /// Playlist page header.
    Header { gen: u64 },
    /// Account profile picture (accounts list row).
    Account { gen: u64, index: usize },
}

struct Job {
    url: String,
    size: u32,
    target: ThumbTarget,
}

type Gens = Arc<[AtomicU64; LISTS]>;
type Visible = Arc<Mutex<[(usize, usize); LISTS]>>;

pub struct Pool {
    tx: Sender<Job>,
    gens: Gens,
    visible: Visible,
}

impl Pool {
    pub fn new(threads: usize, post: Poster) -> Self {
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let gens: Gens = Arc::new(std::array::from_fn(|_| AtomicU64::new(0)));
        let visible: Visible = Arc::new(Mutex::new([(0, 0); LISTS]));
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .build();
        for i in 0..threads {
            let (rx, post, agent) = (rx.clone(), post.clone(), agent.clone());
            let (gens, visible) = (gens.clone(), visible.clone());
            std::thread::Builder::new()
                .name(format!("thumb-{i}"))
                .spawn(move || loop {
                    let job = match rx.lock().unwrap().recv() {
                        Ok(j) => j,
                        Err(_) => break,
                    };
                    // Skip track thumbnails that scrolled far away or belong to an old list.
                    if let ThumbTarget::Row { list, gen, index } = job.target {
                        let (first, last) = visible.lock().unwrap()[list];
                        if gen != gens[list].load(Ordering::Relaxed) || index + 20 < first || index > last + 20 {
                            post(UiMsg::ThumbSkipped { target: job.target, url: job.url, size: job.size, failed: false });
                            continue;
                        }
                    }
                    match fetch(&agent, &job.url, job.size) {
                        Ok(buf) => post(UiMsg::Thumb { target: job.target, url: job.url, buf }),
                        Err(_) => post(UiMsg::ThumbSkipped { target: job.target, url: job.url, size: job.size, failed: true }),
                    }
                })
                .expect("spawn thumb thread");
        }
        Pool { tx, gens, visible }
    }

    pub fn request(&self, url: String, size: u32, target: ThumbTarget) {
        let _ = self.tx.send(Job { url, size, target });
    }

    pub fn set_gen(&self, list: usize, gen: u64) {
        self.gens[list].store(gen, Ordering::Relaxed);
    }

    pub fn set_visible(&self, list: usize, first: usize, last: usize) {
        self.visible.lock().unwrap()[list] = (first, last);
    }
}

fn fetch(agent: &ureq::Agent, url: &str, size: u32) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let resp = agent.get(url).call().map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    resp.into_reader().take(4 << 20).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let mut img = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
    // Video thumbnails (4:3 with letterbox) -> keep the 16:9 area first.
    let ratio = img.width() as f32 / img.height().max(1) as f32;
    if url.contains("i.ytimg.com") && (ratio - 4.0 / 3.0).abs() < 0.05 {
        let h = img.width() * 9 / 16;
        img = img.crop_imm(0, (img.height() - h) / 2, img.width(), h);
    }
    // Keep the aspect ratio (the UI fits the whole picture); only shrink to `size` on the long side.
    if img.width().max(img.height()) > size {
        img = img.resize(size, size, FilterType::Triangle);
    }
    let rgba = img.to_rgba8();
    Ok(SharedPixelBuffer::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height()))
}
