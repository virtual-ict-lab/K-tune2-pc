//! Resolves YouTube video ids to direct audio stream URLs with yt-dlp, ahead of time,
//! so mpv can start (and continue gaplessly) without waiting for yt-dlp.
//!
//! yt-dlp needs ~3 s per song, which is most of the time between clicking a song and hearing
//! it. So: the song the user wants now never waits behind prefetches (it gets its own thread
//! when every worker is busy), a song already being resolved is never resolved twice, and
//! yt-dlp skips the manifests we don't use.
//!
//! Sources are tried in the user's order: the official audio on YouTube Music, the audio of
//! the music video on YouTube, or an add-on (see addons.rs). With "play as registered" the
//! only source is `AS_IS`: the entry's own video id, never another version.

use crate::addons::{self, Addon};
use crate::auth::{config_dir, cookie_path};
use crate::ytm::Client;
use crate::worker::{hide_console, ytdlp_path, Poster, UiMsg};
use std::collections::{HashSet, VecDeque};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

#[derive(Clone, Debug)]
pub struct Stream {
    pub url: String,
    pub user_agent: Option<String>,
    /// Where it came from, for the details panel.
    pub source: String,
}

/// What the sources need to know about a song.
#[derive(Clone, Debug, Default)]
pub struct SongRef {
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Seconds (0 = unknown).
    pub duration: f64,
    /// Some(true) = official audio track, Some(false) = video, None = unknown.
    pub audio: Option<bool>,
}

/// Source id of "play as registered" (not in the user's source list).
pub const AS_IS: &str = "as-is";

type Key = (String, u8);
type Job = (Key, SongRef);

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    running: HashSet<Key>,
    idle: usize,
}

struct Shared {
    queue: Mutex<Queue>,
    cv: Condvar,
    post: Poster,
    /// Names the cookie copies of extra (urgent) threads.
    extra: AtomicUsize,
    /// Enabled source ids in priority order, and the installed add-ons.
    sources: Mutex<(Vec<String>, Vec<Addon>)>,
}

/// yt-dlp format selectors for the quality setting (0 = high, 1 = standard, 2 = low).
fn format_for(quality: u8) -> &'static str {
    match quality {
        1 => "bestaudio[abr<=130]/bestaudio/best",
        2 => "worstaudio/bestaudio/best",
        _ => "bestaudio/best",
    }
}

pub struct Resolver {
    shared: Arc<Shared>,
}

impl Resolver {
    pub fn new(threads: usize, post: Poster) -> Self {
        let shared = Arc::new(Shared { queue: Mutex::default(), cv: Condvar::new(), post, extra: AtomicUsize::new(0), sources: Mutex::new((vec!["ytm".into(), "mv".into()], Vec::new())) });
        for n in 0..threads {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name(format!("resolver-{n}"))
                .spawn(move || loop {
                    let job = {
                        let mut q = shared.queue.lock().unwrap();
                        q.idle += 1;
                        let job = loop {
                            if let Some(j) = q.jobs.pop_front() {
                                break j;
                            }
                            q = shared.cv.wait(q).unwrap();
                        };
                        q.idle -= 1;
                        q.running.insert(job.0.clone());
                        job
                    };
                    run_job(&shared, job, &format!("{n}"));
                })
                .expect("spawn resolver");
        }
        Resolver { shared }
    }

    /// Sets the enabled sources (priority order) and reloads the add-on list.
    pub fn set_sources(&self, ids: Vec<String>) {
        *self.shared.sources.lock().unwrap() = (ids, addons::list());
    }

    /// `urgent` jobs jump the queue (the track the user wants to hear now).
    pub fn request(&self, song: &SongRef, quality: u8, urgent: bool) {
        let key: Key = (song.video_id.clone(), quality);
        let job: Job = (key.clone(), song.clone());
        let mut q = self.shared.queue.lock().unwrap();
        if q.running.contains(&key) {
            return; // its result is on the way
        }
        q.jobs.retain(|j| j.0 != key);
        if !urgent {
            q.jobs.push_back(job);
            self.shared.cv.notify_one();
        } else if q.idle > 0 {
            q.jobs.push_front(job);
            self.shared.cv.notify_one();
        } else {
            // Every worker is busy with prefetches: don't make the user wait for them.
            q.running.insert(key.clone());
            drop(q);
            let shared = self.shared.clone();
            let tag = format!("x{}", shared.extra.fetch_add(1, Ordering::Relaxed));
            let spawned = std::thread::Builder::new().name("resolver-urgent".into()).spawn({
                let job = job.clone();
                move || run_job(&shared, job, &tag)
            });
            if spawned.is_err() {
                let mut q = self.shared.queue.lock().unwrap();
                q.running.remove(&key);
                q.jobs.push_front(job);
                self.shared.cv.notify_one();
            }
        }
    }
}

fn run_job(shared: &Shared, job: Job, tag: &str) {
    let ((video_id, quality), song) = job;
    let result = loop {
        let (ids, addons) = shared.sources.lock().unwrap().clone();
        let result = resolve_song(&song, quality, tag, &ids, &addons);
        // The sources were changed meanwhile: this may be the wrong version of the song.
        if shared.sources.lock().unwrap().0 == ids {
            break result;
        }
    };
    shared.queue.lock().unwrap().running.remove(&(video_id.clone(), quality));
    (shared.post)(UiMsg::Resolved { video_id, quality, result });
}

pub fn source_name(id: &str) -> String {
    match id {
        AS_IS => tr!("登録されている音源", "Registered audio", "الصوت المسجَّل", "Registrita sono"),
        "ytm" => tr!("YouTube Music の公式音源", "Official YouTube Music audio", "الصوت الرسمي من YouTube Music", "Oficiala sono de YouTube Music").into(),
        "mv" => tr!("YouTube の MV の音声", "Audio of the YouTube music video", "صوت الفيديو الموسيقي على YouTube", "Sono de la muzikvideo en YouTube").into(),
        a => addons::list().into_iter().find(|x| x.id == a).map(|x| tr!("アドオン: {}", "Add-on: {}", "إضافة: {}", "Aldonaĵo: {}", x.name)).unwrap_or_else(|| a.to_string()),
    }
}

/// Tries the enabled sources in order; the error lists why each one failed.
fn resolve_song(song: &SongRef, quality: u8, tag: &str, ids: &[String], addons: &[Addon]) -> Result<Stream, String> {
    let mut errors = Vec::new();
    for id in ids {
        let r = match id.as_str() {
            AS_IS => resolve(&song.video_id, quality, tag).map(|mut s| {
                s.source = source_name(id);
                s
            }),
            "ytm" | "mv" => {
                let want_audio = id == "ytm";
                // Use the song itself when it already is the wanted kind (or unknown, for
                // the official audio); otherwise look the other version up.
                let target = match song.audio {
                    Some(a) if a == want_audio => Some(song.video_id.clone()),
                    None if want_audio => Some(song.video_id.clone()),
                    _ => Client::anonymous().find_version(&song.title, &song.artist, song.duration, want_audio),
                };
                match target {
                    Some(vid) => resolve(&vid, quality, tag).map(|mut s| {
                        s.source = if vid == song.video_id { source_name(id) } else { tr!("{}（{vid}）", "{} ({vid})", "{} ({vid})", "{} ({vid})", source_name(id)) };
                        s
                    }),
                    None if want_audio => Err(tr!("公式音源が見つかりませんでした", "No official audio found", "لم يُعثر على الصوت الرسمي", "Neniu oficiala sono trovita").into()),
                    None => Err(tr!("MV が見つかりませんでした", "No music video found", "لم يُعثر على فيديو موسيقي", "Neniu muzikvideo trovita").into()),
                }
            }
            a => match addons.iter().find(|x| x.id == a) {
                Some(addon) => {
                    let req = addons::Request {
                        video_id: &song.video_id,
                        title: &song.title,
                        artist: &song.artist,
                        album: &song.album,
                        duration: song.duration,
                        quality,
                    };
                    addons::resolve(addon, &req).map(|(url, ua)| Stream { url, user_agent: ua, source: tr!("アドオン: {}", "Add-on: {}", "إضافة: {}", "Aldonaĵo: {}", addon.name) })
                }
                None => continue, // uninstalled meanwhile
            },
        };
        match r {
            Ok(s) => return Ok(s),
            Err(e) => errors.push(format!("{}: {e}", source_name(id))),
        }
    }
    if errors.is_empty() {
        Err(tr!("曲の取得元がすべてオフになっています（設定 → 曲の取得元）", "All song sources are turned off (Settings → Song sources)", "جميع مصادر الأغاني معطّلة (الإعدادات ← مصادر الأغاني)", "Ĉiuj kantfontoj estas malŝaltitaj (Agordoj → Kantfontoj)").into())
    } else {
        let e = errors.join(" / ");
        eprintln!("resolve {}: {e}", song.video_id);
        Err(e)
    }
}

fn run_ytdlp(video_id: &str, quality: u8, cookies: Option<&std::path::Path>, lean: bool) -> Result<Stream, String> {
    let mut cmd = Command::new(ytdlp_path());
    cmd.args(["--ignore-config", "--no-warnings", "--no-playlist", "-f", format_for(quality)]);
    // (`%(http_headers.User-Agent)s` does not work: the "-" is read as a subtraction.)
    cmd.args(["--print", "urls", "--print", "%(http_headers)j", "--print", "%(available_at)s"]);
    if lean {
        // Audio comes from the plain https formats; the HLS/DASH manifests cost extra requests.
        cmd.args(["--extractor-args", "youtube:skip=hls,dash,translated_subs"]);
    }
    if let Some(c) = cookies {
        cmd.arg("--cookies").arg(c);
    }
    cmd.arg(format!("https://music.youtube.com/watch?v={video_id}"));
    hide_console(&mut cmd);
    let out = cmd.output().map_err(|e| tr!("yt-dlp を起動できません: {e}", "Cannot start yt-dlp: {e}", "تعذّر تشغيل yt-dlp: {e}", "Ne eblas lanĉi yt-dlp: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    match lines.next() {
        Some(url) if out.status.success() && url.starts_with("http") => {
            let ua = lines
                .next()
                .and_then(|h| serde_json::from_str::<serde_json::Value>(h).ok())
                .and_then(|h| h["User-Agent"].as_str().map(str::to_string));
            let available_at = lines.next().and_then(|a| a.parse::<f64>().ok());
            wait_until_usable(url, ua.as_deref(), available_at);
            Ok(Stream { url: url.to_string(), user_agent: ua, source: String::new() })
        }
        _ => {
            let err = String::from_utf8_lossy(&out.stderr);
            let line = err.lines().rev().find(|l| l.contains("ERROR")).map(|l| l.trim().to_string()).unwrap_or_else(|| tr!("不明なエラー", "Unknown error", "خطأ غير معروف", "Nekonata eraro"));
            Err(line)
        }
    }
}

/// YouTube answers 403 for a few seconds after issuing a stream URL (yt-dlp reports the
/// time as `available_at` and sleeps until then). Handing the URL to mpv too early made it
/// fail, get resolved again, fail again and skip the song. The URL usually works a little
/// before `available_at`, so probe it with a 1-byte request instead of sleeping blindly.
fn wait_until_usable(url: &str, ua: Option<&str>, available_at: Option<f64>) {
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let Some(at) = available_at.filter(|&a| a > now()) else { return };
    let deadline = at + 1.0;
    let agent = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(5)).build();
    while now() < deadline {
        let mut req = agent.get(url).set("Range", "bytes=0-0");
        if let Some(ua) = ua {
            req = req.set("User-Agent", ua);
        }
        match req.call() {
            Ok(_) => return,
            Err(ureq::Error::Status(403, _)) => {}
            Err(_) => return, // some other problem: let mpv report it
        }
        let left = deadline - now();
        if left > 0.0 {
            std::thread::sleep(std::time::Duration::from_secs_f64(left.min(0.4)));
        }
    }
}

/// Errors that another attempt (other options / without cookies) cannot fix.
fn is_final(e: &str) -> bool {
    // The prefix of both "cannot start yt-dlp" messages, in the current language.
    let cannot_start = tr!("yt-dlp を起動できません", "Cannot start yt-dlp", "تعذّر تشغيل yt-dlp", "Ne eblas lanĉi yt-dlp");
    e.contains(&cannot_start) || e.contains("Video unavailable") || e.contains("Private video")
}

fn resolve(video_id: &str, quality: u8, tag: &str) -> Result<Stream, String> {
    // yt-dlp rewrites the cookie file on exit, so every worker uses its own copy
    // to avoid concurrent writes corrupting the saved login.
    // At most two yt-dlp runs per song: logged in → anonymous, or (not logged in)
    // lean → full extraction.
    let src = cookie_path();
    let logged_in = src.exists();
    if logged_in {
        let copy = config_dir().join(format!("cookies-resolver-{tag}.txt"));
        if std::fs::copy(&src, &copy).is_ok() {
            let r = run_ytdlp(video_id, quality, Some(&copy), true);
            let _ = std::fs::remove_file(&copy);
            match &r {
                Err(e) if !is_final(e) => {}
                _ => return r,
            }
        }
    }
    // Without login (works for most public songs).
    match run_ytdlp(video_id, quality, None, true) {
        Err(e) if !logged_in && !is_final(&e) => run_ytdlp(video_id, quality, None, false).map_err(|_| e),
        r => r,
    }
}
