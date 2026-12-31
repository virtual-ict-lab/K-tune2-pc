#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[macro_use]
mod i18n;
mod addons;
mod auth;
#[cfg(windows)]
mod endsession;
mod lyrics;
mod mpv;
mod presence;
mod queue;
mod resolver;
mod single;
mod store;
mod thumbs;
#[cfg(any(windows, target_os = "macos"))]
mod tray;
mod update;
mod weblogin;
mod worker;
mod ytm;

use mpv::{Event, Mpv, PropValue};
use queue::PlayQueue;
use resolver::{Resolver, SongRef, Stream};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use store::{Saved, SavedPlaylist, EQ_BANDS};
use thumbs::{Pool, ThumbTarget, LISTS};
use worker::{ApiCmd, Comment, MpvMsg, Poster, UiMsg};
use ytm::{pick_thumb, HomeTarget, Thumb, Track};

slint::include_modules!();

const TRACK_THUMB: u32 = 80;
const PLAYLIST_THUMB: u32 = 112;
const HOME_THUMB: u32 = 160;
const HEADER_THUMB: u32 = 264;
const ART_SIZE: u32 = 544;
const AVATAR: u32 = 72;
/// Maximum number of decoded row thumbnails kept per list.
const MAX_ROW_THUMBS: usize = 300;
const MAX_IMAGE_CACHE: usize = 400;
/// googlevideo URLs expire after ~6h; re-resolve well before that.
const STREAM_TTL: Duration = Duration::from_secs(4 * 3600);
/// Songs added from "similar songs" when the queue runs out.
const AUTOPLAY_ADD: usize = 25;

const LIST_TRACKS: usize = 0;
const LIST_RESULTS: usize = 1;
const LIST_QUEUE: usize = 2;
/// Menu "list" value for the song shown in the full player.
const LIST_NOW: i32 = 3;
/// Menu "list" value for a song card on the home page; the index is shelf * HOME_STRIDE + card.
const LIST_HOME: i32 = 4;
const HOME_STRIDE: usize = 1000;
/// The same for a song card on an artist page.
const LIST_ARTIST: i32 = 5;

const PROP_TIME: u64 = 1;
const PROP_DURATION: u64 = 2;
const PROP_PAUSE: u64 = 3;
const PROP_PLAYLIST_POS: u64 = 4;
const PROP_IDLE: u64 = 5;

/// A lazily thumbnailed list model.
struct LazyList {
    gen: u64,
    thumbs: Vec<Vec<Thumb>>,
    model: Rc<VecModel<TrackItem>>,
    requested: HashSet<usize>,
    loaded: VecDeque<usize>,
    visible: (usize, usize),
}

impl Default for LazyList {
    fn default() -> Self {
        LazyList {
            gen: 0,
            thumbs: Vec::new(),
            model: Rc::new(VecModel::default()),
            requested: HashSet::new(),
            loaded: VecDeque::new(),
            visible: (0, 15),
        }
    }
}

/// What a song menu was opened for, taken when it opens: the list can change (playlist
/// reloaded, queue moved on) while the menu is shown.
struct MenuTarget {
    list: i32,
    track: Track,
    /// Queue entry (queue / now playing menus).
    uid: Option<u64>,
}

/// UI-thread state (only touched from the Slint event loop).
struct State {
    api: Sender<ApiCmd>,
    post: Poster,
    thumbs: Pool,
    resolver: Resolver,
    mpv: Option<Arc<Mpv>>,
    saved: Saved,
    save_scheduled: bool,
    images: HashMap<String, Image>,
    image_order: VecDeque<String>,
    /// Images being downloaded and every place waiting for them, so a picture shown in
    /// several places (repeated songs, queue and playlist) is downloaded once.
    thumb_wait: HashMap<String, Vec<ThumbTarget>>,

    playlists_model: Rc<VecModel<PlaylistItem>>,
    lib_gen: u64,
    recent_model: Rc<VecModel<PlaylistItem>>,
    recent_gen: u64,
    home: Vec<Vec<ytm::HomeItem>>,
    home_models: Vec<Rc<VecModel<HomeCard>>>,
    home_gen: u64,

    lists: [LazyList; LISTS],
    /// Shown playlist in display order (sorted), and in YouTube Music's order.
    page_tracks: Vec<Track>,
    page_orig: Vec<Track>,
    page_editable: bool,
    /// 0 = YouTube Music's order, see `sort_tracks`.
    page_sort: i32,
    page_info: SavedPlaylist,
    /// Artist overview: the songs are always in YouTube Music's order (most popular first).
    page_overview: bool,
    /// Song waiting for "add to playlist" (picker / new playlist dialog) and the picker's choices.
    add_vid: String,
    add_options: Vec<(String, String)>,
    page_req: u64,
    /// A reload of the shown playlist (`reload_page`) is on the way.
    page_reloading: bool,
    menu_target: Option<MenuTarget>,
    results: Vec<Track>,
    search_req: u64,

    // playback
    q: PlayQueue,
    /// Queue entry the player UI shows (the same song can be queued twice).
    shown_uid: Option<u64>,
    /// uids of the entries in mpv's playlist (current first, then the prefetched next).
    entries: Vec<u64>,
    /// uid of the song we are waiting on yt-dlp for.
    waiting: Option<u64>,
    retried: Option<u64>,
    radio_seed: Option<u64>,
    radio_wait: bool,
    streams: HashMap<(String, u8), (Stream, Instant)>,
    /// Pages the back button returns to (most recent last).
    history: Vec<i32>,
    /// Playlist / artist pages the back button returns to.
    page_back: Vec<BackPage>,
    /// The shown artist page (default for playlists).
    artist_page: ytm::PlaylistPage,
    artist_rows: Rc<VecModel<HomeShelf>>,
    /// Cards of each shelf, and the generation of their pictures.
    artist_models: Vec<(u64, Rc<VecModel<HomeCard>>)>,
    artist_gen: u64,
    /// The artists offered in the "which artist?" menu.
    artist_choices: Vec<(String, String)>,
    /// Song whose artists are being looked up.
    artist_wait: String,
    pending: HashSet<(String, u8)>,
    loudness: HashMap<String, Option<f64>>,
    loudness_req: HashSet<String>,
    views: HashMap<String, Option<u64>>,
    views_req: HashSet<String>,
    lyrics: HashMap<String, Option<lyrics::Lyrics>>,
    /// Start times of the shown synced lyrics lines, and the highlighted line.
    lyric_times: Vec<f64>,
    lyric_now: i32,
    lyrics_req: HashSet<String>,
    comments: HashMap<String, Result<Vec<Comment>, String>>,
    comments_req: HashSet<String>,
    devices: Vec<String>,
    idle: bool,
    mpv_paused: bool,
    position: f64,
    art_token: u64,
    presence: presence::Presence,
    pip: Option<PipWindow>,
    /// Sleep timer: pause at this time, or (`sleep_track`) when the playing song ends.
    sleep_until: Option<Instant>,
    sleep_track: bool,
    accounts_model: Rc<VecModel<AccountItem>>,
    accounts_gen: u64,
    toast_token: u64,
    rng: u64,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(s.borrow_mut().as_mut().expect("state not initialised")))
}

fn fmt_time(sec: f64) -> SharedString {
    let s = if sec.is_finite() && sec > 0.0 { sec as u64 } else { 0 };
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60).into()
    } else {
        format!("{}:{:02}", s / 60, s % 60).into()
    }
}

/// "4:56" / "1:02:03" -> seconds.
fn parse_duration(text: &str) -> Option<f64> {
    let mut total = 0.0;
    for part in text.trim().split(':') {
        total = total * 60.0 + part.trim().parse::<f64>().ok()?;
    }
    (total > 0.0).then_some(total)
}

fn track_item(t: &Track) -> TrackItem {
    TrackItem {
        vid: t.video_id.as_str().into(),
        title: t.title.as_str().into(),
        artist: t.artist.as_str().into(),
        album: t.album.as_str().into(),
        duration: t.duration.as_str().into(),
        thumb: Image::default(),
        divider: false,
    }
}

fn show_toast(ui: &AppWindow, msg: impl Into<SharedString>) {
    let msg = msg.into();
    // Long messages stay longer, so that they can be read.
    let secs = if msg.chars().count() > 60 { 12 } else { 4 };
    ui.global::<AppState>().set_toast(msg);
    let token = with(|s| {
        s.toast_token += 1;
        s.toast_token
    });
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_secs(secs), move || {
        if let Some(ui) = weak.upgrade() {
            if with(|s| s.toast_token == token) {
                ui.global::<AppState>().set_toast("".into());
            }
        }
    });
}

fn shuffle<T>(s: &mut State, v: &mut [T]) {
    for i in (1..v.len()).rev() {
        // xorshift64
        s.rng ^= s.rng << 13;
        s.rng ^= s.rng >> 7;
        s.rng ^= s.rng << 17;
        v.swap(i, (s.rng % (i as u64 + 1)) as usize);
    }
}

fn schedule_save() {
    if with(|s| std::mem::replace(&mut s.save_scheduled, true)) {
        return;
    }
    slint::Timer::single_shot(Duration::from_secs(2), || {
        with(|s| {
            s.save_scheduled = false;
            s.saved.save();
        })
    });
}

// ------------------------------------------------------------------ thumbnails

fn cache_key(url: &str, size: u32) -> String {
    format!("{size}|{url}")
}

/// Cached image for `thumbs` at `size`, or request it for `target`.
fn thumb_or_request(s: &mut State, thumbs: &[Thumb], size: u32, target: ThumbTarget) -> Image {
    let Some(url) = pick_thumb(thumbs, size) else { return Image::default() };
    request_image(s, url, size, target)
}

/// Cached image for `url` at `size`, or download it once for every place that asks.
fn request_image(s: &mut State, url: String, size: u32, target: ThumbTarget) -> Image {
    let key = cache_key(&url, size);
    if let Some(img) = s.images.get(&key) {
        return img.clone();
    }
    match s.thumb_wait.get_mut(&key) {
        Some(waiting) => waiting.push(target),
        None => {
            s.thumb_wait.insert(key, vec![target]);
            s.thumbs.request(url, size, target);
        }
    }
    Image::default()
}

fn thumb_size(target: &ThumbTarget) -> u32 {
    match target {
        ThumbTarget::Playlist { .. } | ThumbTarget::Recent { .. } => PLAYLIST_THUMB,
        ThumbTarget::Home { .. } | ThumbTarget::Artist { .. } => HOME_THUMB,
        ThumbTarget::Row { .. } => TRACK_THUMB,
        ThumbTarget::Art { .. } => ART_SIZE,
        ThumbTarget::Header { .. } => HEADER_THUMB,
        ThumbTarget::Account { .. } => AVATAR,
    }
}

fn remember_image(s: &mut State, key: String, img: &Image) {
    if s.images.insert(key.clone(), img.clone()).is_none() {
        s.image_order.push_back(key);
        while s.image_order.len() > MAX_IMAGE_CACHE {
            if let Some(old) = s.image_order.pop_front() {
                s.images.remove(&old);
            }
        }
    }
}

/// Replace the rows of a lazy list. Returns the new model.
fn set_list(s: &mut State, list: usize, items: Vec<TrackItem>, thumbs: Vec<Vec<Thumb>>, keep_scroll: bool) -> Rc<VecModel<TrackItem>> {
    let l = &mut s.lists[list];
    l.gen += 1;
    l.thumbs = thumbs;
    l.model = Rc::new(VecModel::from(items));
    l.requested.clear();
    l.loaded.clear();
    if !keep_scroll {
        l.visible = (0, 15);
    }
    let (gen, (first, last), model) = (l.gen, l.visible, l.model.clone());
    s.thumbs.set_gen(list, gen);
    s.thumbs.set_visible(list, first, last);
    request_visible_thumbs(s, list);
    model
}

/// Queue thumbnail downloads for the rows that are (nearly) visible.
fn request_visible_thumbs(s: &mut State, list: usize) {
    let n = s.lists[list].thumbs.len();
    if n == 0 {
        return;
    }
    let (first, last) = s.lists[list].visible;
    let end = (last + 4).min(n - 1);
    for i in first.min(end)..=end {
        if !s.lists[list].requested.insert(i) {
            continue;
        }
        let target = ThumbTarget::Row { list, gen: s.lists[list].gen, index: i };
        let th = s.lists[list].thumbs[i].clone();
        let img = thumb_or_request(s, &th, TRACK_THUMB, target);
        if img.size().width > 0 {
            set_row_thumb(s, list, i, img);
        }
    }
}

fn set_row_thumb(s: &mut State, list: usize, index: usize, img: Image) {
    let l = &mut s.lists[list];
    if let Some(mut row) = l.model.row_data(index) {
        row.thumb = img;
        l.model.set_row_data(index, row);
        l.loaded.push_back(index);
    }
    // Drop thumbnails of rows far away from the visible range.
    let (first, last) = l.visible;
    let mut guard = l.loaded.len();
    while l.loaded.len() > MAX_ROW_THUMBS && guard > 0 {
        guard -= 1;
        let Some(i) = l.loaded.pop_front() else { break };
        if i + 10 >= first && i <= last + 10 {
            l.loaded.push_back(i);
            continue;
        }
        if let Some(mut row) = l.model.row_data(i) {
            row.thumb = Image::default();
            l.model.set_row_data(i, row);
        }
        l.requested.remove(&i);
    }
}

// ------------------------------------------------------------------ audio settings

/// dynaudnorm parameters for the leveling strength (0–100 %):
/// (frame length ms, gaussian window in frames (odd), max gain factor).
/// A short window follows the song closely, so loud and quiet passages end up at about the
/// same level ("always the same volume"); stronger = shorter window and more gain.
fn level_params(strength: f32) -> (u32, u32, f32) {
    let s = (strength / 100.0).clamp(0.0, 1.0);
    let mut g = (21.0 - s * 16.0).round() as u32; // 1.05 s … 0.25 s with 50 ms frames
    if g % 2 == 0 {
        g += 1;
    }
    (50, g.max(3), 10.0 + s * 20.0)
}

fn audio_filter(st: &store::Settings) -> String {
    let mut graph: Vec<String> = Vec::new();
    if st.level {
        // r = target RMS (≈ -14 dBFS) so every passage aims at the same loudness, not just
        // the same peak; p keeps the peaks below full scale.
        let (f, g, m) = level_params(st.level_strength);
        graph.push(format!("dynaudnorm=f={f}:g={g}:m={m:.1}:p=0.95:r=0.2"));
    }
    if st.eq_enabled {
        for (f, g) in EQ_BANDS.iter().zip(&st.eq) {
            if g.abs() >= 0.5 {
                graph.push(format!("equalizer=f={f}:t=o:w=1:g={g:.0}"));
            }
        }
    }
    if st.normalize || st.eq_enabled || st.level {
        // Boosted songs / EQ must not clip.
        graph.push("alimiter=limit=0.97:level=0".into());
    }
    if graph.is_empty() {
        String::new()
    } else {
        format!("lavfi=[{}]", graph.join(","))
    }
}

/// Applies the audio settings; returns an error when mpv rejects the filter chain.
fn apply_audio(s: &State) -> Result<(), String> {
    let Some(m) = &s.mpv else { return Ok(()) };
    let st = &s.saved.settings;
    let af = m.set_property_string("af", &audio_filter(st));
    let _ = m.set_property_string("audio-channels", if st.mono { "mono" } else { "auto-safe" });
    let _ = m.set_property_string("loop-file", if st.repeat_one { "inf" } else { "no" });
    apply_gain(s);
    af
}

/// Per-song loudness normalisation through mpv's volume-gain (dB).
fn apply_gain(s: &State) {
    let Some(m) = &s.mpv else { return };
    let gain = if s.saved.settings.normalize {
        current_track(s)
            .and_then(|t| s.loudness.get(&t.video_id).copied().flatten())
            .map(|db| (-db).clamp(-15.0, 6.0))
            .unwrap_or(0.0)
    } else {
        0.0
    };
    let _ = m.set_property_f64("volume-gain", gain);
}

fn request_loudness(s: &mut State, idx: Option<usize>) {
    if !s.saved.settings.normalize {
        return;
    }
    let Some(t) = idx.and_then(|i| s.q.items.get(i)) else { return };
    let id = t.track.video_id.clone();
    if !s.loudness.contains_key(&id) && s.loudness_req.insert(id.clone()) {
        let _ = s.api.send(ApiCmd::Loudness(id));
    }
}

fn show_lyrics(ui: &AppWindow, l: Option<&lyrics::Lyrics>) {
    let g = ui.global::<AppState>();
    let (lines, synced, source) = match l {
        Some(l) => (l.lines.clone(), l.synced, l.source.clone()),
        None => (Vec::new(), false, String::new()),
    };
    let items: Vec<LyricLine> = lines.iter().map(|x| LyricLine { time: x.time as f32, text: x.text.clone().into() }).collect();
    let current = with(|s| {
        s.lyric_times = if synced { lines.iter().map(|x| x.time).collect() } else { Vec::new() };
        s.lyric_now = if synced { s.lyric_times.partition_point(|&x| x <= s.position + 0.3) as i32 - 1 } else { -1 };
        s.lyric_now
    });
    g.set_lyrics_lines(ModelRc::from(Rc::new(VecModel::from(items))));
    g.set_lyrics_synced(synced);
    g.set_lyrics_current(current);
    g.set_lyrics_source(source.into());
    g.set_lyrics_loading(false);
}

fn enabled_ids(list: &[store::SourcePref]) -> Vec<String> {
    list.iter().filter(|s| s.enabled).map(|s| s.id.clone()).collect()
}

/// What the resolver tries, in order.
fn stream_ids(st: &store::Settings) -> Vec<String> {
    if st.play_as_is { vec![resolver::AS_IS.into()] } else { enabled_ids(&st.stream_sources) }
}

/// Brings the saved source lists in line with what exists (new providers, installed or
/// removed add-ons) and hands the stream order to the resolver.
fn sync_sources(s: &mut State) {
    let mut known = store::default_stream_sources();
    known.extend(addons::list().into_iter().map(|a| store::SourcePref { id: a.id, enabled: false }));
    let st = &mut s.saved.settings;
    st.stream_sources = store::merge_sources(&st.stream_sources, &known);
    st.lyric_sources = store::merge_sources(&st.lyric_sources, &store::default_lyric_sources());
    s.resolver.set_sources(stream_ids(&s.saved.settings));
}

fn push_sources(ui: &AppWindow) {
    let (streams, lyrics_list) = with(|s| {
        sync_sources(s);
        (s.saved.settings.stream_sources.clone(), s.saved.settings.lyric_sources.clone())
    });
    let stream_items: Vec<SourceItem> = streams
        .iter()
        .map(|p| SourceItem {
            id: p.id.clone().into(),
            name: resolver::source_name(&p.id).into(),
            desc: match p.id.as_str() {
                "ytm" => tr!("YouTube Music の曲の音源（MV しかない曲は対応する曲を検索）", "Audio of the YouTube Music song (for music videos, the matching song is searched)", "صوت الأغنية من YouTube Music (للفيديوهات الموسيقية يُبحث عن الأغنية المطابقة)", "Sono de la kanto en YouTube Music (por muzikvideoj oni serĉas la respondan kanton)"),
                "mv" => tr!("YouTube の公式 MV などの動画の音声（曲の場合は MV を検索）", "Audio of the official music video etc. on YouTube (for songs, the music video is searched)", "صوت الفيديو الموسيقي الرسمي وغيره على YouTube (للأغاني يُبحث عن الفيديو الموسيقي)", "Sono de la oficiala muzikvideo ktp. en YouTube (por kantoj oni serĉas la muzikvideon)"),
                _ => tr!("インストールしたアドオン", "Installed add-on", "إضافة مثبّتة", "Instalita aldonaĵo"),
            }
            .into(),
            enabled: p.enabled,
        })
        .collect();
    let lyric_items: Vec<SourceItem> = lyrics_list
        .iter()
        .map(|p| SourceItem {
            id: p.id.clone().into(),
            name: lyrics::source_name(&p.id).into(),
            desc: lyrics::source_desc(&p.id).into(),
            enabled: p.enabled,
        })
        .collect();
    let g = ui.global::<AppState>();
    g.set_stream_sources(ModelRc::from(Rc::new(VecModel::from(stream_items))));
    g.set_lyric_sources(ModelRc::from(Rc::new(VecModel::from(lyric_items))));
}

/// A source list changed: forget results that came from the old order.
fn sources_changed(ui: &AppWindow, kind: i32) {
    with(|s| {
        if kind == 0 {
            s.streams.clear();
        } else {
            s.lyrics.clear();
            s.lyrics_req.clear();
        }
    });
    push_sources(ui);
    if kind == 1 {
        ui.global::<AppState>().invoke_want_lyrics();
    }
    schedule_save();
}

fn detail(label: impl Into<String>, value: impl Into<String>) -> DetailItem {
    DetailItem { label: label.into().into(), value: value.into().into(), header: false }
}

fn detail_header(label: impl Into<String>) -> DetailItem {
    DetailItem { label: label.into().into(), value: "".into(), header: true }
}

/// 1234567 -> "1,234,567".
fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn on_off(b: bool) -> String {
    if b { tr!("オン", "On", "مفعّل", "Ŝaltita") } else { tr!("オフ", "Off", "معطّل", "Malŝaltita") }
}

/// Builds the "details" panel of the now playing view.
fn refresh_details(ui: &AppWindow) {
    let g = ui.global::<AppState>();
    let lyrics_loading = g.get_lyrics_loading();
    let device = g.get_devices().row_data(g.get_device_index().max(0) as usize).map(|d| d.to_string()).unwrap_or_default();
    let rows = with(|s| {
        let mut v = Vec::new();
        let Some(t) = current_track(s).cloned() else { return v };
        let st = s.saved.settings.clone();
        let prop = |name: &str| s.mpv.as_ref().and_then(|m| m.get_property_string(name)).filter(|x| !x.is_empty());

        v.push(detail_header(tr!("曲", "Song", "الأغنية", "Kanto")));
        v.push(detail(tr!("タイトル", "Title", "العنوان", "Titolo"), t.title.clone()));
        v.push(detail(tr!("アーティスト", "Artist", "الفنان", "Artisto"), t.artist.clone()));
        if !t.album.is_empty() {
            v.push(detail(tr!("アルバム", "Album", "الألبوم", "Albumo"), t.album.clone()));
        }
        if !t.duration.is_empty() {
            v.push(detail(tr!("長さ", "Length", "المدة", "Daŭro"), t.duration.clone()));
        }
        v.push(detail(
            tr!("再生回数", "Plays", "مرات التشغيل", "Ludoj"),
            match s.views.get(&t.video_id) {
                Some(Some(n)) => tr!("{} 回", "{}", "{}", "{}", group_digits(*n)),
                Some(None) => tr!("取得できませんでした", "Not available", "غير متاح", "Ne disponebla"),
                None => {
                    if s.views_req.insert(t.video_id.clone()) {
                        let _ = s.api.send(ApiCmd::Views(t.video_id.clone()));
                    }
                    tr!("取得中…", "Loading…", "جارٍ التحميل…", "Ŝargante…")
                }
            },
        ));
        v.push(detail("URL", format!("https://music.youtube.com/watch?v={}", t.video_id)));
        if let Some(n) = s.q.now {
            v.push(detail(tr!("キュー", "Queue", "قائمة الانتظار", "Vico"), tr!("{} / {} 曲目", "{} of {}", "{} من {}", "{} el {}", n + 1, s.q.len())));
        }

        v.push(detail_header(tr!("歌詞", "Lyrics", "الكلمات", "Kantoteksto")));
        let lyrics = match s.lyrics.get(&t.video_id) {
            Some(Some(l)) => l.source.clone(),
            Some(None) => tr!("見つかりませんでした", "Not found", "لم يُعثر عليها", "Ne trovita").into(),
            None if lyrics_loading => tr!("取得中…", "Loading…", "جارٍ التحميل…", "Ŝargante…").into(),
            None => tr!("未取得（歌詞タブを開くと取得します）", "Not loaded yet (loaded when the Lyrics tab is opened)", "لم تُحمَّل بعد (تُحمَّل عند فتح تبويب الكلمات)", "Ankoraŭ ne ŝargita (ŝargiĝas, kiam la langeto Kantoteksto malfermiĝas)").into(),
        };
        v.push(detail(tr!("提供元", "Source", "المصدر", "Fonto"), lyrics));
        if let Some(Some(l)) = s.lyrics.get(&t.video_id) {
            v.push(detail(tr!("種類", "Kind", "النوع", "Speco"), if l.synced { tr!("同期歌詞（{} 行）", "Synced ({} lines)", "متزامنة ({} سطر)", "Sinkronigita ({} linioj)", l.lines.len()) } else { tr!("テキストのみ（{} 行）", "Plain text ({} lines)", "نص فقط ({} سطر)", "Nur teksto ({} linioj)", l.lines.len()) }));
        }
        let order: Vec<&str> = s.saved.settings.lyric_sources.iter().filter(|x| x.enabled).map(|x| lyrics::source_name(&x.id)).collect();
        v.push(detail(tr!("検索順", "Search order", "ترتيب البحث", "Serĉordo"), if order.is_empty() { tr!("すべてオフ", "All off", "الكل معطّل", "Ĉiuj malŝaltitaj").to_string() } else { order.join(" → ") }));

        v.push(detail_header(tr!("ストリーム", "Stream", "البث", "Fluo")));
        v.push(detail(tr!("取得元", "Source", "المصدر", "Fonto"), cached_stream(s, &t.video_id).map(|x| x.source).filter(|x| !x.is_empty()).unwrap_or_else(|| "—".into())));
        let codec = prop("audio-codec-name").unwrap_or_else(|| "—".into());
        let rate = prop("audio-params/samplerate").map(|r| format!(" / {r} Hz")).unwrap_or_default();
        let bitrate = prop("audio-bitrate")
            .and_then(|b| b.parse::<f64>().ok())
            .filter(|b| *b > 0.0)
            .map(|b| format!(" / {:.0} kbps", b / 1000.0))
            .unwrap_or_default();
        v.push(detail(tr!("形式", "Format", "التنسيق", "Formato"), format!("{codec}{rate}{bitrate}")));
        v.push(detail(tr!("音質の設定", "Quality setting", "إعداد الجودة", "Kvalita agordo"), [tr!("高", "High", "عالية", "Alta"), tr!("標準", "Normal", "عادية", "Normala"), tr!("低", "Low", "منخفضة", "Malalta")][quality(s) as usize].clone()));
        v.push(detail(tr!("チャンネル", "Channels", "القنوات", "Kanaloj"), if st.mono { tr!("モノラル", "Mono", "أحادي", "Monofonia") } else { tr!("ステレオ", "Stereo", "ستيريو", "Stereofonia") }));
        v.push(detail(tr!("再生デバイス", "Output device", "جهاز الإخراج", "Elira aparato"), if device.is_empty() { tr!("システムの既定", "System default", "افتراضي النظام", "Sistema defaŭlto").to_string() } else { device }));

        v.push(detail_header(tr!("音量の正規化（曲ごとの音量をそろえる）", "Normalisation (same volume for every song)", "تسوية الصوت (نفس مستوى الصوت لكل أغنية)", "Normigo (sama laŭteco por ĉiu kanto)")));
        v.push(detail(tr!("状態", "State", "الحالة", "Stato"), on_off(st.normalize)));
        match s.loudness.get(&t.video_id) {
            Some(Some(db)) => {
                v.push(detail(tr!("曲のラウドネス", "Song loudness", "جهارة الأغنية", "Laŭteco de la kanto"), tr!("基準より {db:+.1} dB", "{db:+.1} dB from the reference", "{db:+.1} dB عن المرجع", "{db:+.1} dB de la referenco")));
                let gain = if st.normalize { (-db).clamp(-15.0, 6.0) } else { 0.0 };
                v.push(detail(tr!("適用中の補正", "Applied gain", "التعويض المطبَّق", "Aplikata gajno"), format!("{gain:+.1} dB")));
            }
            Some(None) => v.push(detail(tr!("曲のラウドネス", "Song loudness", "جهارة الأغنية", "Laŭteco de la kanto"), tr!("取得できませんでした（ログイン時のみ取得できます）", "Not available (only while logged in)", "غير متاح (فقط عند تسجيل الدخول)", "Ne disponebla (nur dum ensaluto)"))),
            None if s.loudness_req.contains(&t.video_id) => v.push(detail(tr!("曲のラウドネス", "Song loudness", "جهارة الأغنية", "Laŭteco de la kanto"), tr!("取得中…", "Loading…", "جارٍ التحميل…", "Ŝargante…"))),
            None => v.push(detail(tr!("曲のラウドネス", "Song loudness", "جهارة الأغنية", "Laŭteco de la kanto"), if st.normalize { tr!("未取得（ログインが必要です）", "Not loaded (needs a login)", "لم يُحمَّل (يتطلب تسجيل الدخول)", "Ne ŝargita (bezonas ensaluton)") } else { "—".into() })),
        }

        v.push(detail_header(tr!("音量の一定化（曲の中の音量をそろえる）", "Volume levelling (even volume within a song)", "موازنة مستوى الصوت (صوت متساوٍ داخل الأغنية)", "Ebenigo de laŭteco (egala laŭteco ene de kanto)")));
        v.push(detail(tr!("状態", "State", "الحالة", "Stato"), on_off(st.level)));
        if st.level {
            let (f, g, m) = level_params(st.level_strength);
            v.push(detail(tr!("強さ", "Strength", "الشدة", "Forto"), format!("{:.0}%", st.level_strength)));
            v.push(detail(tr!("平滑化の幅", "Smoothing window", "نافذة التنعيم", "Glatiga fenestro"), tr!("約 {:.2} 秒", "about {:.2} s", "نحو {:.2} ثانية", "ĉirkaŭ {:.2} s", (f * g) as f32 / 1000.0)));
            v.push(detail(tr!("目標の音量", "Target level", "المستوى المستهدف", "Cela nivelo"), tr!("RMS -14 dBFS（ピーク -0.4 dBFS まで）", "RMS -14 dBFS (peaks up to -0.4 dBFS)", "RMS -14 dBFS (القمم حتى -0.4 dBFS)", "RMS -14 dBFS (pintoj ĝis -0.4 dBFS)")));
            v.push(detail(tr!("最大の増幅", "Maximum gain", "أقصى تضخيم", "Maksimuma gajno"), format!("+{:.1} dB", 20.0 * m.log10())));
        }

        v.push(detail_header(tr!("その他の音声処理", "Other audio processing", "معالجة صوتية أخرى", "Alia sonprilaboro")));
        let eq = if st.eq_enabled {
            let bands: Vec<String> = EQ_BANDS
                .iter()
                .zip(&st.eq)
                .filter(|(_, g)| g.abs() >= 0.5)
                .map(|(f, g)| if *f >= 1000 { format!("{}k {g:+.0}", f / 1000) } else { format!("{f} {g:+.0}") })
                .collect();
            if bands.is_empty() { tr!("オン（すべて 0 dB）", "On (all 0 dB)", "مفعّل (الكل 0 dB)", "Ŝaltita (ĉio 0 dB)").to_string() } else { tr!("オン（{}）", "On ({})", "مفعّل ({})", "Ŝaltita ({})", bands.join(", ")) }
        } else {
            tr!("オフ", "Off", "معطّل", "Malŝaltita").into()
        };
        v.push(detail(tr!("イコライザー", "Equalizer", "المعادل", "Egaligilo"), eq));
        v.push(detail(tr!("リミッター", "Limiter", "المحدِّد", "Limigilo"), if st.normalize || st.eq_enabled || st.level { tr!("オン（クリップ防止）", "On (prevents clipping)", "مفعّل (يمنع التشويه)", "Ŝaltita (malhelpas tondadon)") } else { tr!("オフ", "Off", "معطّل", "Malŝaltita") }));
        v.push(detail(tr!("1 曲リピート", "Repeat one", "تكرار أغنية واحدة", "Ripeti unu"), on_off(st.repeat_one)));
        v.push(detail(tr!("キュー終了後", "After the queue", "بعد انتهاء قائمة الانتظار", "Post la vico"), [tr!("停止する", "Stop", "إيقاف", "Halti"), tr!("キューを繰り返す", "Repeat the queue", "تكرار قائمة الانتظار", "Ripeti la vicon"), tr!("おすすめの曲を再生", "Play recommended songs", "تشغيل الأغاني المقترحة", "Ludi rekomenditajn kantojn")][st.end_action.clamp(0, 2) as usize].clone()));
        v
    });
    // Update the shown model in place: replacing it would scroll the panel back to the top
    // (it is refreshed every 2 s while open).
    let cur = g.get_details();
    match cur.as_any().downcast_ref::<VecModel<DetailItem>>() {
        Some(m) => {
            for (i, r) in rows.iter().enumerate() {
                if i < m.row_count() {
                    if m.row_data(i).as_ref() != Some(r) {
                        m.set_row_data(i, r.clone());
                    }
                } else {
                    m.push(r.clone());
                }
            }
            while m.row_count() > rows.len() {
                m.remove(m.row_count() - 1);
            }
        }
        None => g.set_details(ModelRc::from(Rc::new(VecModel::from(rows)))),
    }
}

fn refresh_devices(ui: &AppWindow) {
    let list = with(|s| s.mpv.as_ref().and_then(|m| m.get_property_string("audio-device-list")));
    let Some(json) = list else { return };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&json) else { return };
    let mut names = Vec::new();
    let mut labels: Vec<SharedString> = Vec::new();
    for d in v.as_array().into_iter().flatten() {
        let name = d["name"].as_str().unwrap_or_default().to_string();
        let label = if name == "auto" { tr!("システムの既定", "System default", "افتراضي النظام", "Sistema defaŭlto").to_string() } else { d["description"].as_str().unwrap_or(&name).to_string() };
        names.push(name);
        labels.push(label.into());
    }
    let idx = with(|s| {
        let idx = names.iter().position(|n| *n == s.saved.settings.device).unwrap_or(0);
        s.devices = names;
        idx
    });
    let g = ui.global::<AppState>();
    g.set_devices(ModelRc::from(Rc::new(VecModel::from(labels))));
    g.set_device_index(idx as i32);
}

fn set_device(ui: &AppWindow, i: usize) {
    let ok = with(|s| {
        let Some(name) = s.devices.get(i).cloned() else { return false };
        if let Some(m) = &s.mpv {
            let _ = m.set_property_string("audio-device", &name);
        }
        s.saved.settings.device = name;
        true
    });
    if ok {
        ui.global::<AppState>().set_device_index(i as i32);
        schedule_save();
    }
}

fn read_settings(ui: &AppWindow) {
    let g = ui.global::<AppState>();
    let mut lang_changed = false;
    with(|s| {
        let st = &mut s.saved.settings;
        st.normalize = g.get_normalize();
        st.level = g.get_level();
        st.level_strength = g.get_level_strength();
        st.quality = g.get_quality();
        st.eq_enabled = g.get_eq_enabled();
        st.eq = g.get_eq().iter().collect();
        st.mono = g.get_mono();
        st.discord = g.get_discord();
        st.close_to_tray = g.get_close_to_tray();
        st.theme = g.get_theme_mode().clamp(0, 2);
        let language = g.get_language_mode().clamp(0, 4);
        lang_changed = st.language != language;
        st.language = language;
        st.check_updates = g.get_check_updates();
        if st.prefer_synced != g.get_prefer_synced() {
            st.prefer_synced = g.get_prefer_synced();
            s.lyrics.clear();
            s.lyrics_req.clear();
        }
        let cur = s.q.now;
        request_loudness(s, cur);
        apply_audio(s)
    })
    .map_err(|e| show_toast(ui, tr!("音声フィルターを適用できませんでした: {e}", "Could not apply the audio filters: {e}", "تعذّر تطبيق مرشحات الصوت: {e}", "Ne eblis apliki la sonfiltrilojn: {e}")))
    .ok();
    cached_system_dark(true);
    apply_theme(ui);
    if !g.get_check_updates() {
        g.set_update_shown(false);
    }
    if lang_changed {
        set_language(ui);
    }
    schedule_save();
}

/// The language setting changed: switch the UI and redo the texts built in Rust.
fn set_language(ui: &AppWindow) {
    i18n::apply(with(|s| s.saved.settings.language));
    push_sources(ui);
    refresh_devices(ui);
    refresh_details(ui);
    #[cfg(any(windows, target_os = "macos"))]
    TRAY.with(|t| {
        if let Some(t) = &*t.borrow() {
            t.retranslate();
        }
    });
    // Shelf titles, playlist names etc. come from YouTube in the request language.
    let g = ui.global::<AppState>();
    if g.get_logged_in() {
        g.invoke_refresh();
    }
}

// ------------------------------------------------------------------ theme

fn parse_hex(s: &str) -> Option<slint::Color> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(slint::Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// Whether the OS uses a dark app theme.
#[cfg(windows)]
fn system_dark() -> bool {
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: isize,
            sub_key: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut std::ffi::c_void,
            len: *mut u32,
        ) -> i32;
    }
    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
    const RRF_RT_REG_DWORD: u32 = 0x10;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut light: u32 = 0;
    let mut len = 4u32;
    // SAFETY: valid NUL-terminated strings and a 4-byte buffer for a DWORD.
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), &mut light as *mut u32 as *mut _, &mut len)
    };
    r != 0 || light == 0
}

#[cfg(target_os = "macos")]
fn system_dark() -> bool {
    // "Dark" in dark mode; the key does not exist in light mode (the command fails).
    std::process::Command::new("defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("dark"))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn system_dark() -> bool {
    // GNOME and most desktops that follow the freedesktop "color-scheme" setting.
    let out = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    !(out.contains("light") || out.contains("default"))
}

thread_local! {
    static SYSTEM_DARK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn cached_system_dark(refresh: bool) -> bool {
    SYSTEM_DARK.with(|c| {
        if refresh || c.get().is_none() {
            c.set(Some(system_dark()));
        }
        c.get().unwrap_or(true)
    })
}

struct ThemeColors {
    dark: bool,
    accent: slint::Color,
    seek: slint::Color,
}

fn theme_colors() -> ThemeColors {
    let st = with(|s| s.saved.settings.clone());
    let dark = match st.theme {
        1 => true,
        2 => false,
        _ => cached_system_dark(false),
    };
    let accent = parse_hex(&st.accent).unwrap_or_else(|| parse_hex(store::ACCENTS[0]).unwrap());
    let text = if dark { slint::Color::from_rgb_u8(0xf2, 0xf2, 0xf4) } else { slint::Color::from_rgb_u8(0x16, 0x16, 0x1a) };
    let seek = match st.seek.as_str() {
        "" => accent,
        "text" => text,
        h => parse_hex(h).unwrap_or(accent),
    };
    ThemeColors { dark, accent, seek }
}

fn set_theme(t: Theme, c: &ThemeColors) {
    t.set_dark(c.dark);
    t.set_accent(c.accent);
    t.set_seek(c.seek);
}

/// Applies the appearance settings to the main window, the mini player and the settings page.
fn apply_theme(ui: &AppWindow) {
    let c = theme_colors();
    set_theme(ui.global::<Theme>(), &c);
    with(|s| {
        if let Some(p) = &s.pip {
            set_theme(p.global::<Theme>(), &c);
        }
    });
    let st = with(|s| s.saved.settings.clone());
    let g = ui.global::<AppState>();
    g.set_theme_mode(st.theme.clamp(0, 2));
    let accents: Vec<slint::Color> = store::ACCENTS.iter().filter_map(|h| parse_hex(h)).collect();
    g.set_accent_colors(ModelRc::from(Rc::new(VecModel::from(accents.clone()))));
    g.set_accent_index(store::ACCENTS.iter().position(|h| h.eq_ignore_ascii_case(&st.accent)).map_or(-1, |i| i as i32));
    let text = if c.dark { slint::Color::from_rgb_u8(0xf2, 0xf2, 0xf4) } else { slint::Color::from_rgb_u8(0x16, 0x16, 0x1a) };
    let mut seeks = vec![c.accent, text];
    seeks.extend(accents);
    g.set_seek_colors(ModelRc::from(Rc::new(VecModel::from(seeks))));
    g.set_seek_index(match st.seek.as_str() {
        "" => 0,
        "text" => 1,
        h => store::ACCENTS.iter().position(|a| a.eq_ignore_ascii_case(h)).map_or(-1, |i| i as i32 + 2),
    });
}

fn push_settings(ui: &AppWindow) {
    let g = ui.global::<AppState>();
    let st = with(|s| s.saved.settings.clone());
    g.set_normalize(st.normalize);
    g.set_level(st.level);
    g.set_level_strength(st.level_strength);
    g.set_quality(st.quality);
    g.set_eq_enabled(st.eq_enabled);
    g.set_eq(ModelRc::from(Rc::new(VecModel::from(st.eq.clone()))));
    g.set_mono(st.mono);
    g.set_volume(st.volume);
    g.set_end_action(st.end_action);
    let names: Vec<SharedString> = weblogin::browsers().into_iter().map(|(n, _)| n.into()).collect();
    g.set_web_browser(names.iter().position(|n| n.as_str() == st.login_browser).unwrap_or(0) as i32);
    g.set_web_browsers(ModelRc::from(Rc::new(VecModel::from(names))));
    g.set_repeat_one(st.repeat_one);
    g.set_sidebar_open(st.sidebar_open);
    g.set_discord(st.discord);
    g.set_close_to_tray(st.close_to_tray);
    g.set_prefer_synced(st.prefer_synced);
    g.set_play_as_is(st.play_as_is);
    g.set_check_updates(st.check_updates);
    g.set_language_mode(st.language.clamp(0, 4));
    g.set_app_version(update::CURRENT.into());
    g.set_app_platform(platform_name().into());
    apply_theme(ui);
    g.set_has_tray(cfg!(any(windows, target_os = "macos")));
}

// ------------------------------------------------------------------ playback

fn quality(s: &State) -> u8 {
    s.saved.settings.quality.clamp(0, 2) as u8
}

fn current_track(s: &State) -> Option<&Track> {
    s.q.current().map(|q| &q.track)
}

fn cached_stream(s: &State, video_id: &str) -> Option<Stream> {
    let (st, at) = s.streams.get(&(video_id.to_string(), quality(s)))?;
    (at.elapsed() < STREAM_TTL).then(|| st.clone())
}

fn ensure_resolving(s: &mut State, idx: usize, urgent: bool) {
    let Some(q) = s.q.items.get(idx) else { return };
    let song = song_ref(&q.track);
    if cached_stream(s, &song.video_id).is_some() {
        return;
    }
    let key = (song.video_id.clone(), quality(s));
    if s.pending.insert(key.clone()) || urgent {
        s.resolver.request(&song, key.1, urgent);
    }
}

fn song_ref(t: &Track) -> SongRef {
    SongRef {
        video_id: t.video_id.clone(),
        title: t.title.clone(),
        artist: t.artist.clone(),
        album: t.album.clone(),
        duration: parse_duration(&t.duration).unwrap_or(0.0),
        audio: t.audio,
    }
}

fn mpv_load(mpv: &Mpv, st: &Stream, mode: &str) -> Result<(), String> {
    match &st.user_agent {
        // %len% escapes the value, the user agent contains commas.
        Some(ua) => mpv.command(&["loadfile", &st.url, mode, "-1", &format!("user-agent=%{}%{ua}", ua.len())]),
        None => mpv.command(&["loadfile", &st.url, mode]),
    }
}

/// Index of the song after the current one, honouring "repeat the queue".
fn next_index(s: &State) -> Option<usize> {
    s.q.next_index(s.saved.settings.end_action == 1)
}

/// Keep mpv's prefetched next entry in line with the queue (gapless transitions).
fn sync_next(s: &mut State) {
    let Some(m) = s.mpv.clone() else { return };
    // The sleep timer stops at the end of this song: nothing may follow it gaplessly.
    let next = if s.sleep_track { None } else { next_index(s) };
    let want = next.and_then(|i| s.q.uid_at(i));
    if s.entries.len() >= 2 && Some(s.entries[1]) != want {
        while s.entries.len() > 1 {
            let _ = m.command(&["playlist-remove", "1"]);
            s.entries.pop();
        }
    }
    let Some(ni) = next else { return };
    ensure_resolving(s, ni, false);
    request_loudness(s, Some(ni));
    let now_uid = s.q.current_uid();
    if s.entries.len() == 1 && Some(s.entries[0]) == now_uid {
        let vid = s.q.items[ni].track.video_id.clone();
        if let Some(st) = cached_stream(s, &vid) {
            if mpv_load(&m, &st, "append").is_ok() {
                s.entries.push(s.q.items[ni].uid);
            }
        }
    }
}

/// Ask for similar songs when the last queued song starts (autoplay).
fn maybe_autoplay(s: &mut State) {
    if s.saved.settings.end_action != 2 {
        return;
    }
    if !s.q.at_end() {
        return;
    }
    let Some(q) = s.q.current() else { return };
    if s.radio_seed != Some(q.uid) {
        s.radio_seed = Some(q.uid);
        let _ = s.api.send(ApiCmd::Radio { seed: q.uid, video_id: q.track.video_id.clone() });
    }
}

/// Start playing queue index `idx`.
fn start(s: &mut State, idx: usize) -> Result<(), String> {
    let Some(q) = s.q.items.get(idx) else { return Ok(()) };
    let (uid, vid) = (q.uid, q.track.video_id.clone());
    let mpv = s.mpv.clone().ok_or(tr!("libmpv を読み込めていないため再生できません", "Cannot play because libmpv could not be loaded", "لا يمكن التشغيل لأن libmpv لم يُحمَّل", "Ne eblas ludi, ĉar libmpv ne ŝargiĝis"))?;
    s.q.now = Some(idx);
    s.radio_wait = false;
    // Nothing of the previous song may survive: a late stream for it must not start it
    // again, and "previous" must not see its position.
    s.waiting = None;
    s.position = 0.0;
    s.entries.clear();
    match cached_stream(s, &vid) {
        Some(st) => {
            mpv_load(&mpv, &st, "replace")?;
            s.entries = vec![uid];
            mpv.set_property_string("pause", "no")?;
        }
        None => {
            let _ = mpv.command(&["stop"]);
            s.waiting = Some(uid);
            ensure_resolving(s, idx, true);
        }
    }
    request_loudness(s, Some(idx));
    apply_gain(s);
    sync_next(s);
    maybe_autoplay(s);
    Ok(())
}

/// Row of the playing song in the shown playlist: the entry it was played from (entry id)
/// when known, otherwise the first entry of that song.
fn tracks_now_row(s: &State) -> Option<usize> {
    queue::entry_row(&s.page_tracks, current_track(s)?)
}

fn refresh_tracks_now(ui: &AppWindow) {
    let row = with(|s| tracks_now_row(s));
    ui.global::<AppState>().set_tracks_now(row.map(|r| r as i32).unwrap_or(-1));
}

/// Update everything that shows the current song.
fn refresh_now(ui: &AppWindow) {
    let g = ui.global::<AppState>();
    let info = with(|s| {
        let t = current_track(s).cloned()?;
        s.art_token += 1;
        let token = s.art_token;
        let art = thumb_or_request(s, &t.thumbs, ART_SIZE, ThumbTarget::Art { token });
        let uid = s.q.current_uid();
        let changed = std::mem::replace(&mut s.shown_uid, uid) != uid;
        Some((t, art, s.waiting.is_some(), s.q.now.unwrap_or(0), changed))
    });
    if info.is_none() {
        with(|s| s.shown_uid = None);
    }
    refresh_tracks_now(ui);
    match info {
        Some((t, art, loading, now, changed)) => {
            let changed = changed || !g.get_has_media();
            g.set_has_media(true);
            g.set_queue_now(now as i32);
            if changed {
                // The previous song's lyrics must not follow this song's position.
                let cached = with(|s| s.lyrics.get(&t.video_id).cloned().flatten());
                show_lyrics(ui, cached.as_ref());
                g.set_now_vid(t.video_id.as_str().into());
                g.set_now_title(t.title.into());
                g.set_now_artist(t.artist.into());
                g.set_now_album(t.album.into());
                g.set_position(0.0);
                g.set_position_text("0:00".into());
                // mpv's duration event may already have arrived for this file (gapless switch),
                // so never reset to 0: start from the listed length, mpv refines it.
                let dur = parse_duration(&t.duration).unwrap_or(0.0);
                g.set_duration(dur as f32);
                g.set_duration_text(fmt_time(dur));
            }
            g.set_now_art(art);
            if loading {
                g.set_media_loading(true);
            }
        }
        None => {
            g.set_has_media(false);
            g.set_queue_now(-1);
            g.set_now_vid("".into());
            g.set_np_open(false);
            g.set_full_player(false);
        }
    }
}

fn rebuild_queue_model(ui: &AppWindow) {
    let (model, now, divider) = with(|s| {
        let mut items: Vec<TrackItem> = s.q.items.iter().map(|q| track_item(&q.track)).collect();
        // Separator above the first autoplay song that follows the user's own queue.
        let divider = s.q.divider();
        if let Some(i) = divider {
            items[i].divider = true;
        }
        let thumbs = s.q.items.iter().map(|q| q.track.thumbs.clone()).collect();
        (set_list(s, LIST_QUEUE, items, thumbs, true), s.q.now, divider)
    });
    let g = ui.global::<AppState>();
    g.set_queue_divider(divider.map(|d| d as i32).unwrap_or(-1));
    g.set_queue(ModelRc::from(model));
    g.set_queue_now(now.map(|n| n as i32).unwrap_or(-1));
}

/// Call after any change of the queue contents or order.
fn queue_changed(ui: &AppWindow) {
    with(|s| {
        sync_next(s);
        maybe_autoplay(s);
    });
    rebuild_queue_model(ui);
}

fn jump(ui: &AppWindow, idx: usize) {
    let res = with(|s| {
        s.retried = None;
        start(s, idx)
    });
    if let Err(e) = res {
        show_toast(ui, e);
    }
    refresh_now(ui);
}

/// Reset the queue to `tracks` and play the first one.
fn play_tracks(ui: &AppWindow, tracks: Vec<Track>) {
    play_tracks_at(ui, tracks, 0);
}

/// Reset the queue to `tracks` and play the one at `start`.
fn play_tracks_at(ui: &AppWindow, tracks: Vec<Track>, start: usize) {
    if start >= tracks.len() {
        return;
    }
    with(|s| {
        s.q.replace(tracks);
        s.entries.clear();
        s.radio_seed = None;
        s.radio_wait = false;
    });
    rebuild_queue_model(ui);
    jump(ui, start);
    queue_changed(ui);
}

/// "Play next" (`next == true`) or "add to queue".
fn enqueue(ui: &AppWindow, tracks: Vec<Track>, next: bool) {
    if tracks.is_empty() {
        return;
    }
    let n = tracks.len();
    let first = tracks[0].title.clone();
    if with(|s| s.q.current().is_none()) {
        play_tracks(ui, tracks);
        return;
    }
    with(|s| s.q.insert(tracks, next));
    queue_changed(ui);
    let what = if n == 1 { format!("「{first}」") } else { tr!("{n} 曲", "{n} songs", "{n} أغنية", "{n} kantoj") };
    show_toast(ui, if next { tr!("{what}を次に再生します", "{what} will play next", "سيُشغَّل {what} تاليًا", "{what} ludiĝos poste") } else { tr!("{what}を再生キューに追加しました", "Added {what} to the queue", "أُضيف {what} إلى قائمة الانتظار", "{what} aldonita al la vico") });
}

fn stop_playback(ui: &AppWindow) {
    with(|s| {
        if let Some(m) = &s.mpv {
            let _ = m.command(&["stop"]);
        }
        s.q.clear();
        s.entries.clear();
        s.waiting = None;
        s.retried = None;
        // Similar songs still on their way must not refill the emptied queue.
        s.radio_seed = None;
        s.radio_wait = false;
    });
    // "Until the end of this song" has no song left to wait for.
    if with(|s| s.sleep_track) {
        set_sleep(ui, 0, false);
    }
    rebuild_queue_model(ui);
    refresh_now(ui);
}

fn queue_move(ui: &AppWindow, from: usize, to: usize) {
    if with(|s| s.q.move_item(from, to)) {
        queue_changed(ui);
    }
}

fn queue_remove(ui: &AppWindow, i: usize) {
    let Some(removed_current) = with(|s| s.q.remove(i)) else { return };
    match with(|s| s.q.now) {
        None if with(|s| s.q.is_empty()) => stop_playback(ui),
        Some(idx) if removed_current => {
            jump(ui, idx);
            queue_changed(ui);
        }
        _ => queue_changed(ui),
    }
}

fn queue_shuffle(ui: &AppWindow) {
    with(|s| {
        let mut q = std::mem::take(&mut s.q);
        q.shuffle(|v| shuffle(s, v));
        s.q = q;
    });
    queue_changed(ui);
}

fn queue_clear(ui: &AppWindow) {
    if with(|s| s.q.clear_keep_current()) {
        queue_changed(ui);
    } else {
        stop_playback(ui);
    }
}

/// Removes repeated songs, keeping the playing one and otherwise the first occurrence.
fn queue_dedupe(ui: &AppWindow) {
    let removed = with(|s| s.q.dedupe());
    if removed > 0 {
        queue_changed(ui);
        show_toast(ui, tr!("重複していた {removed} 曲を削除しました", "Removed {removed} duplicate songs", "أُزيلت الأغاني المكررة ({removed})", "Forigis {removed} duoblajn kantojn"));
    } else {
        show_toast(ui, tr!("重複している曲はありません", "No duplicate songs", "لا توجد أغانٍ مكررة", "Neniuj duoblaj kantoj"));
    }
}

fn play_next(ui: &AppWindow) {
    let (next, autoplay_pending) = with(|s| {
        let pending = s.saved.settings.end_action == 2 && s.radio_seed.is_some() && s.q.at_end();
        (next_index(s), pending)
    });
    match next {
        Some(i) => jump(ui, i),
        None if autoplay_pending => with(|s| s.radio_wait = true),
        None => {}
    }
}

/// The queue ended and "after the last song" is "stop" (not repeat / similar songs).
fn stop_rewinds(s: &State) -> bool {
    s.saved.settings.end_action == 0 && !s.q.is_empty()
}

/// Stops with queue entry `idx` shown at 0:00; the play button starts it.
fn stop_at(ui: &AppWindow, idx: usize) {
    with(|s| {
        let idx = idx.min(s.q.len().saturating_sub(1));
        if let Some(m) = &s.mpv {
            let _ = m.command(&["stop"]);
        }
        // Nothing loaded in mpv: the play button then starts `idx` (see toggle_pause).
        s.entries.clear();
        s.waiting = None;
        s.position = 0.0;
        s.q.now = Some(idx);
        // Have its stream ready, so it starts quickly.
        ensure_resolving(s, idx, false);
    });
    refresh_now(ui);
    let g = ui.global::<AppState>();
    g.set_position(0.0);
    g.set_position_text("0:00".into());
}

fn mpv_cmd(args: &[&str]) {
    if let Some(m) = with(|s| s.mpv.clone()) {
        let _ = m.command(args);
    }
}

fn card_song(item: &ytm::HomeItem) -> Option<Track> {
    match &item.target {
        HomeTarget::Song(t) => Some(t.clone()),
        HomeTarget::Browse(_) => None,
    }
}

/// The cards of a shelf; their pictures are requested for `target(card index)`.
fn card_model(s: &mut State, items: &[ytm::HomeItem], target: impl Fn(usize) -> ThumbTarget) -> Rc<VecModel<HomeCard>> {
    let cards: Vec<HomeCard> = items
        .iter()
        .enumerate()
        .map(|(i, it)| HomeCard {
            title: it.title.as_str().into(),
            subtitle: it.subtitle.as_str().into(),
            thumb: thumb_or_request(s, &it.thumbs, HOME_THUMB, target(i)),
            song: matches!(it.target, HomeTarget::Song(_)),
            round: matches!(&it.target, HomeTarget::Browse(id) if is_artist(id)),
        })
        .collect();
    Rc::new(VecModel::from(cards))
}

fn list_track(s: &State, list: i32, index: i32) -> Option<Track> {
    let i = usize::try_from(index).ok()?;
    match list {
        0 => s.page_tracks.get(i).cloned(),
        1 => s.results.get(i).cloned(),
        LIST_HOME => card_song(s.home.get(i / HOME_STRIDE)?.get(i % HOME_STRIDE)?),
        LIST_ARTIST => card_song(s.artist_page.shelves.get(i / HOME_STRIDE)?.items.get(i % HOME_STRIDE)?),
        _ => s.q.get(i).map(|q| q.track.clone()),
    }
}

// ------------------------------------------------------------------ pages

fn sidebar_items(s: &mut State) -> Vec<PlaylistItem> {
    s.recent_gen += 1;
    let gen = s.recent_gen;
    s.saved
        .sidebar()
        .into_iter()
        .enumerate()
        .map(|(i, (p, pinned))| {
            let thumbs = if p.thumb.is_empty() { vec![] } else { vec![Thumb { url: p.thumb.clone(), width: PLAYLIST_THUMB }] };
            let thumb = thumb_or_request(s, &thumbs, PLAYLIST_THUMB, ThumbTarget::Recent { gen, index: i });
            PlaylistItem { id: p.id.into(), title: p.title.into(), subtitle: p.subtitle.into(), thumb, pinned }
        })
        .collect()
}

fn refresh_sidebar(ui: &AppWindow) {
    let model = with(|s| {
        let items = sidebar_items(s);
        s.recent_model = Rc::new(VecModel::from(items));
        s.recent_model.clone()
    });
    ui.global::<AppState>().set_recent(ModelRc::from(model));
}

/// Records a page change for the back button. The main tabs (home / search / library) start
/// a new history; returning to a page already in the history rewinds to it, so the back
/// button can never bounce between two pages.
fn nav_push(s: &mut State, from: i32, to: i32) {
    if to <= 2 {
        s.history.clear();
    } else if let Some(i) = s.history.iter().position(|&p| p == to) {
        s.history.truncate(i);
    } else {
        s.history.push(from);
        if s.history.len() > 30 {
            s.history.remove(0);
        }
    }
}

fn nav_back(ui: &AppWindow) {
    let g = ui.global::<AppState>();
    let cur = g.get_page();
    if cur == 3 {
        if g.get_pl_artist_all() {
            g.set_np_open(false);
            return show_artist_songs(ui, false);
        }
        if let Some(b) = with(|s| s.page_back.pop()) {
            show_playlist(ui, &b.id, &b.title, b.page.is_none());
            if let Some(page) = b.page {
                handle(ui, UiMsg::Page { req: with(|s| s.page_req), browse_id: b.id, page });
            }
            return;
        }
    }
    let to = with(|s| {
        while let Some(p) = s.history.pop() {
            if p != cur {
                return p;
            }
        }
        0
    });
    g.set_np_open(false);
    g.set_page(to);
}

/// A page the back button returns to.
struct BackPage {
    id: String,
    title: String,
    /// Artist pages are kept, so going back to one is instant (playlists may have been edited).
    page: Option<ytm::PlaylistPage>,
}

fn is_artist(browse_id: &str) -> bool {
    browse_id.starts_with("UC")
}

fn open_artist(ui: &AppWindow, (name, id): &(String, String)) {
    ui.global::<AppState>().set_full_player(false);
    with(|s| s.artist_wait.clear());
    open_linked(ui, id, name);
}

/// Opens a page linked from the shown one: the back button returns from it.
fn open_linked(ui: &AppWindow, id: &str, title: &str) {
    let on_page = ui.global::<AppState>().get_page() == 3;
    let back = with(|s| {
        let mut back = std::mem::take(&mut s.page_back);
        if !on_page {
            back.clear();
        } else if s.page_info.id != id {
            let page = std::mem::take(&mut s.artist_page);
            let page = (!page.title.is_empty()).then_some(page);
            back.push(BackPage { id: s.page_info.id.clone(), title: s.page_info.title.clone(), page });
            if back.len() > 20 {
                back.remove(0);
            }
        }
        back
    });
    open_playlist(ui, id, title);
    with(|s| s.page_back = back);
}

/// Artist page: all songs as a list (`all`), or the overview with the top five.
fn show_artist_songs(ui: &AppWindow, all: bool) {
    ui.global::<AppState>().set_pl_artist_all(all);
    with(|s| s.page_overview = !all);
    show_page_tracks(ui, false);
}

/// Shows the shelves of `artist_page`.
fn show_shelves(ui: &AppWindow) {
    let rows = with(|s| {
        let shelves = std::mem::take(&mut s.artist_page.shelves);
        s.artist_models = shelves.iter().map(|_| Default::default()).collect();
        let rows: Vec<HomeShelf> = shelves.iter().enumerate().map(|(i, sh)| shelf_row(s, i, sh)).collect();
        s.artist_page.shelves = shelves;
        s.artist_rows = Rc::new(VecModel::from(rows));
        s.artist_rows.clone()
    });
    ui.global::<AppState>().set_pl_shelves(ModelRc::from(rows));
}

fn shelf_row(s: &mut State, shelf: usize, sh: &ytm::HomeShelf) -> HomeShelf {
    s.artist_gen += 1;
    let gen = s.artist_gen;
    let model = card_model(s, &sh.items, |index| ThumbTarget::Artist { gen, shelf, index });
    s.artist_models[shelf] = (gen, model.clone());
    HomeShelf { title: sh.title.as_str().into(), items: ModelRc::from(model), more: sh.more.is_some() && !sh.all, all: sh.all }
}

/// Opens the artist of a song; asks which one when there are several.
fn go_to_artist(ui: &AppWindow, t: &Track) {
    if t.artists.is_empty() {
        with(|s| {
            s.artist_wait = t.video_id.clone();
            let _ = s.api.send(ApiCmd::Artists { video_id: t.video_id.clone() });
        });
        return;
    }
    pick_artist(ui, t.artists.clone());
}

fn pick_artist(ui: &AppWindow, artists: Vec<(String, String)>) {
    match artists.as_slice() {
        [] => show_toast(ui, tr!("アーティストのページが見つかりません", "This artist has no page", "لا توجد صفحة لهذا الفنان", "Ĉi tiu artisto ne havas paĝon")),
        [one] => open_artist(ui, one),
        _ => {
            let g = ui.global::<AppState>();
            let names: Vec<SharedString> = artists.iter().map(|a| a.0.as_str().into()).collect();
            g.set_artist_names(ModelRc::from(Rc::new(VecModel::from(names))));
            with(|s| s.artist_choices = artists);
            g.set_menu_kind(5);
            g.set_menu_open(true);
        }
    }
}

fn open_playlist(ui: &AppWindow, id: &str, title: &str) {
    let from = ui.global::<AppState>().get_page();
    with(|s| {
        s.page_back.clear();
        if from != 3 {
            nav_push(s, from, 3);
        }
    });
    show_playlist(ui, id, title, true);
}

/// Shows the (still empty) page; `load` requests its contents.
fn show_playlist(ui: &AppWindow, id: &str, title: &str, load: bool) {
    let g = ui.global::<AppState>();
    g.set_pl_artist(is_artist(id));
    g.set_pl_artist_all(false);
    g.set_pl_songs_title("".into());
    g.set_pl_shelves(ModelRc::default());
    g.set_np_open(false);
    g.set_page(3);
    g.set_pl_id(id.into());
    g.set_pl_title(title.into());
    g.set_pl_subtitle("".into());
    g.set_pl_thumb(Image::default());
    g.set_tracks_loading(true);
    let pinned = with(|s| {
        s.page_req += 1;
        s.page_reloading = false;
        s.page_tracks.clear();
        s.page_orig.clear();
        s.page_editable = false;
        s.page_info = SavedPlaylist { id: id.into(), title: title.into(), ..Default::default() };
        s.page_overview = is_artist(id);
        s.artist_page = Default::default();
        s.artist_models.clear();
        let model = set_list(s, LIST_TRACKS, vec![], vec![], false);
        if load {
            let _ = s.api.send(ApiCmd::LoadPlaylist { req: s.page_req, browse_id: id.to_string() });
        }
        (s.saved.is_pinned(id), model)
    });
    g.set_pl_pinned(pinned.0);
    g.set_tracks(ModelRc::from(pinned.1));
    g.set_pl_editable(false);
    g.set_pl_reorder(false);
}

// ------------------------------------------------------------------ playlist editing

/// "3:25" / "1:02:03" -> seconds (unknown sorts last).
fn duration_secs(d: &str) -> u64 {
    if d.is_empty() {
        return u64::MAX;
    }
    d.split(':').fold(0, |acc, p| acc * 60 + p.trim().parse::<u64>().unwrap_or(0))
}

/// Display order: 0 = YouTube Music's, 1 = reversed, 2 = title, 3 = artist, 4 = album,
/// 5 = shortest first, 6 = longest first. Ties keep YouTube Music's order.
fn sort_tracks(tracks: &[Track], sort: i32) -> Vec<Track> {
    let mut v = tracks.to_vec();
    match sort {
        1 => v.reverse(),
        2 => v.sort_by_cached_key(|t| t.title.to_lowercase()),
        3 => v.sort_by_cached_key(|t| t.artist.to_lowercase()),
        4 => v.sort_by_cached_key(|t| (t.album.is_empty(), t.album.to_lowercase())),
        5 => v.sort_by_key(|t| duration_secs(&t.duration)),
        6 => v.sort_by_key(|t| std::cmp::Reverse(duration_secs(&t.duration).wrapping_add(1))),
        _ => {}
    }
    v
}

/// Shows `page_orig` in the current sort order.
fn show_page_tracks(ui: &AppWindow, keep_scroll: bool) {
    let model = with(|s| {
        s.page_tracks = sort_tracks(&s.page_orig, if s.page_overview { 0 } else { s.page_sort });
        let items = s.page_tracks.iter().map(track_item).collect();
        let thumbs = s.page_tracks.iter().map(|t| t.thumbs.clone()).collect();
        set_list(s, LIST_TRACKS, items, thumbs, keep_scroll)
    });
    let g = ui.global::<AppState>();
    g.set_tracks_keep_scroll(keep_scroll);
    g.set_tracks(ModelRc::from(model));
    g.set_tracks_keep_scroll(false);
    g.set_pl_sort(with(|s| s.page_sort));
    refresh_tracks_now(ui);
}

fn set_page_sort(ui: &AppWindow, sort: i32) {
    let changed = with(|s| {
        s.page_sort = sort.clamp(0, 6);
        let changed = s.saved.settings.pl_sort != s.page_sort;
        s.saved.settings.pl_sort = s.page_sort;
        changed
    });
    if changed {
        schedule_save();
    }
    show_page_tracks(ui, false);
}

/// Manual reorder (drag) of the shown own playlist, sent to YouTube Music.
fn playlist_move(ui: &AppWindow, from: usize, to: usize) {
    let edit = with(|s| {
        if !s.page_editable || s.page_sort != 0 || from >= s.page_orig.len() || to >= s.page_orig.len() || from == to {
            return None;
        }
        let t = s.page_orig.remove(from);
        s.page_orig.insert(to, t);
        let set_id = s.page_orig[to].set_id.clone();
        let before = s.page_orig.get(to + 1).map(|t| t.set_id.clone()).unwrap_or_default();
        Some((s.page_info.id.clone(), set_id, before))
    });
    let Some((browse_id, set_id, before)) = edit else { return };
    show_page_tracks(ui, true);
    if set_id.is_empty() {
        show_toast(ui, tr!("この曲は移動できません", "This song cannot be moved", "لا يمكن نقل هذه الأغنية", "Ĉi tiu kanto ne estas movebla"));
        return;
    }
    send_playlist_edit(browse_id, vec![ytm::PlaylistEdit::Move { set_id, before }], String::new());
}

/// Sends an edit of the shown playlist. A reload already on its way was read before this
/// edit (the API thread works in order) and would undo it on screen: ask again after it.
fn send_playlist_edit(browse_id: String, edits: Vec<ytm::PlaylistEdit>, done: String) {
    with(|s| {
        let _ = s.api.send(ApiCmd::PlaylistEdit { browse_id: browse_id.clone(), edits, done });
        if s.page_reloading && s.page_info.id == browse_id {
            s.page_req += 1;
            let _ = s.api.send(ApiCmd::LoadPlaylist { req: s.page_req, browse_id });
        }
    });
}

/// Removes one entry (by its entry id, so only that one of repeated songs) from the shown
/// own playlist.
fn playlist_remove(ui: &AppWindow, t: &Track) {
    let browse_id = with(|s| {
        if !s.page_editable || t.set_id.is_empty() || !s.page_orig.iter().any(|x| x.set_id == t.set_id) {
            return None;
        }
        s.page_orig.retain(|x| x.set_id != t.set_id);
        Some(s.page_info.id.clone())
    });
    let Some(browse_id) = browse_id else {
        show_toast(ui, tr!("この曲は削除できません", "This song cannot be removed", "لا يمكن إزالة هذه الأغنية", "Ĉi tiu kanto ne estas forigebla"));
        return;
    };
    show_page_tracks(ui, true);
    let done = tr!("「{}」をプレイリストから削除しました", "Removed \"{}\" from the playlist", "أُزيلت «{}» من قائمة التشغيل", "Forigis „{}“ el la ludlisto", t.title);
    let edits = vec![ytm::PlaylistEdit::Remove { video_id: t.video_id.clone(), set_id: t.set_id.clone() }];
    send_playlist_edit(browse_id, edits, done);
}

/// Opens the "add to playlist" picker for a song.
fn open_add_picker(ui: &AppWindow, t: &Track) {
    with(|s| {
        s.add_vid = t.video_id.clone();
        s.add_options.clear();
        let _ = s.api.send(ApiCmd::AddOptions { video_id: t.video_id.clone() });
    });
    let g = ui.global::<AppState>();
    g.set_picker_items(ModelRc::default());
    g.set_picker_error("".into());
    g.set_picker_loading(true);
    g.set_picker_open(true);
}

fn picker_pick(ui: &AppWindow, i: i32) {
    let g = ui.global::<AppState>();
    g.set_picker_open(false);
    if i < 0 {
        // New playlist with this song.
        g.set_name_dialog_open(true);
        return;
    }
    with(|s| {
        let Some((id, title)) = s.add_options.get(i as usize).cloned() else { return };
        let video_id = std::mem::take(&mut s.add_vid);
        let done = tr!("「{title}」に追加しました", "Added to \"{title}\"", "أُضيفت إلى «{title}»", "Aldonita al „{title}“");
        let _ = s.api.send(ApiCmd::PlaylistEdit { browse_id: format!("VL{id}"), edits: vec![ytm::PlaylistEdit::Add { video_id }], done });
    });
}

/// Reloads the shown playlist without leaving it (after songs were added elsewhere).
fn reload_page(browse_id: &str) {
    with(|s| {
        if s.page_info.id == browse_id {
            s.page_req += 1;
            s.page_reloading = true;
            let _ = s.api.send(ApiCmd::LoadPlaylist { req: s.page_req, browse_id: browse_id.to_string() });
        }
    });
}

// ------------------------------------------------------------------ Discord / mini player / tray

#[cfg(any(windows, target_os = "macos"))]
thread_local! {
    static TRAY: RefCell<Option<tray::Tray>> = const { RefCell::new(None) };
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Runs twice a second: pushes the playback state to Discord, the mini player and the tray.
fn sync_outputs(ui: &AppWindow) {
    let g = ui.global::<AppState>();
    let has = g.get_has_media();
    let paused = g.get_paused();
    let pos = g.get_position() as f64;
    let dur = g.get_duration() as f64;
    let title = g.get_now_title().to_string();

    with(|s| {
        let playing = if s.saved.settings.discord && has {
            current_track(s).map(|t| {
                let start = now_ms() - (pos * 1000.0) as i64;
                presence::Playing {
                    video_id: t.video_id.clone(),
                    title: t.title.clone(),
                    artist: t.artist.clone(),
                    album: t.album.clone(),
                    art_url: pick_thumb(&t.thumbs, ART_SIZE).unwrap_or_default(),
                    paused,
                    start_ms: start,
                    end_ms: if dur > 0.0 { start + (dur * 1000.0) as i64 } else { 0 },
                }
            })
        } else {
            None
        };
        s.presence.update(playing);

        if let Some(p) = &s.pip {
            p.set_song(if has { title.as_str().into() } else { "".into() });
            p.set_artist(g.get_now_artist());
            p.set_art(if has { g.get_now_art() } else { Image::default() });
            p.set_paused(paused);
            p.set_loading(g.get_media_loading());
            p.set_ratio(if dur > 0.0 { (pos / dur) as f32 } else { 0.0 });
            p.set_time_text(format!("{} / {}", g.get_position_text(), g.get_duration_text()).into());
        }
    });

    #[cfg(any(windows, target_os = "macos"))]
    TRAY.with(|t| {
        if let Some(t) = t.borrow().as_ref() {
            t.set_playing(has.then_some(title.as_str()), paused);
        }
    });
}

fn show_main(ui: &AppWindow) {
    let _ = ui.show();
    ui.window().set_minimized(false);
}

// ------------------------------------------------------------------ new version notice

thread_local! {
    static UPDATE_URL: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Looks for a newer release in the background and shows the notice when there is one.
fn check_for_update(ui: &AppWindow) {
    if !with(|s| s.saved.settings.check_updates) {
        return;
    }
    let w = ui.as_weak();
    std::thread::spawn(move || {
        let Ok(Some(rel)) = update::check() else { return };
        let _ = w.upgrade_in_event_loop(move |ui| {
            UPDATE_URL.with(|u| *u.borrow_mut() = rel.url.clone());
            let g = ui.global::<AppState>();
            g.set_update_version(rel.version.clone().into());
            g.set_update_shown(with(|s| s.saved.settings.dismissed_update != rel.version));
        });
    });
}

/// "Windows x86_64", "macOS aarch64", "Linux x86_64", …
fn platform_name() -> String {
    let os = match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    };
    format!("{os} {}", std::env::consts::ARCH)
}

fn open_url(url: &str) -> std::io::Result<std::process::Child> {
    #[cfg(windows)]
    {
        // `explorer <url>` opens the default browser without a console window.
        std::process::Command::new("explorer").arg(url).spawn()
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()
    }
}

// ------------------------------------------------------------------ sleep timer

thread_local! {
    static SLEEP_TIMER: slint::Timer = slint::Timer::default();
}

/// Minutes for the sleep timer menu rows; row 6 is "until the end of this song".
const SLEEP_MINUTES: [u64; 6] = [0, 15, 30, 45, 60, 120];
const SLEEP_TRACK: usize = 6;

/// Sets the sleep timer from a menu row (0 = off).
fn set_sleep(ui: &AppWindow, choice: usize, announce: bool) {
    let g = ui.global::<AppState>();
    let has_song = with(|s| s.q.current().is_some());
    let choice = if choice == SLEEP_TRACK && !has_song {
        show_toast(ui, tr!("再生中の曲がありません", "Nothing is playing", "لا يوجد ما يُشغَّل", "Nenio ludas"));
        0
    } else {
        choice.min(SLEEP_TRACK)
    };
    with(|s| {
        s.sleep_track = choice == SLEEP_TRACK;
        s.sleep_until = SLEEP_MINUTES
            .get(choice)
            .filter(|&&m| m > 0)
            .map(|&m| Instant::now() + Duration::from_secs(m * 60));
        sync_next(s);
    });
    g.set_sleep_choice(choice as i32);
    let timed = with(|s| s.sleep_until.is_some());
    SLEEP_TIMER.with(|t| {
        if timed {
            let w = ui.as_weak();
            t.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
                if let Some(ui) = w.upgrade() {
                    sleep_tick(&ui);
                }
            });
        } else {
            t.stop();
        }
    });
    sleep_tick(ui);
    if announce {
        match choice {
            0 => show_toast(ui, tr!("スリープタイマーをオフにしました", "Sleep timer off", "تم إيقاف مؤقت النوم", "Dormtempigilo malŝaltita")),
            SLEEP_TRACK => show_toast(ui, tr!("この曲が終わったら停止します", "Playback stops when this song ends", "سيتوقف التشغيل عند انتهاء هذه الأغنية", "Ludado haltos kiam ĉi tiu kanto finiĝos")),
            _ => {
                let m = SLEEP_MINUTES[choice];
                show_toast(ui, tr!("{m} 分後に一時停止します", "Pausing in {m} min", "سيتوقف مؤقتًا بعد {m} دقيقة", "Paŭzos post {m} min"));
            }
        }
    }
}

/// Updates the time left, and pauses when it has run out.
fn sleep_tick(ui: &AppWindow) {
    let g = ui.global::<AppState>();
    let (until, track) = with(|s| (s.sleep_until, s.sleep_track));
    let text = match until {
        Some(t) => {
            let left = t.saturating_duration_since(Instant::now());
            if left.is_zero() {
                with(|s| s.sleep_until = None);
                SLEEP_TIMER.with(|t| t.stop());
                g.set_sleep_choice(0);
                g.set_sleep_text("".into());
                mpv_cmd(&["set", "pause", "yes"]);
                show_toast(ui, tr!("スリープタイマーで一時停止しました", "Paused by the sleep timer", "أُوقِف مؤقتًا بواسطة مؤقت النوم", "Paŭzigita de la dormtempigilo"));
                return;
            }
            // Round up, so "0:00" is never shown while still playing.
            fmt_time(left.as_secs_f64().ceil()).to_string()
        }
        None if track => tr!("曲の終わり", "End of song", "نهاية الأغنية", "Fino de kanto"),
        None => String::new(),
    };
    g.set_sleep_text(text.into());
}

fn toggle_pip(ui: &AppWindow) {
    let g = ui.global::<AppState>();
    let open = with(|s| s.pip.is_some());
    if open {
        close_pip(ui);
        return;
    }
    let Ok(pip) = PipWindow::new() else { return };
    set_theme(pip.global::<Theme>(), &theme_colors());
    let w = ui.as_weak();
    pip.on_toggle(move || w.unwrap().global::<AppState>().invoke_toggle_pause());
    let w = ui.as_weak();
    pip.on_next(move || w.unwrap().global::<AppState>().invoke_next());
    let w = ui.as_weak();
    pip.on_prev(move || w.unwrap().global::<AppState>().invoke_prev());
    let w = ui.as_weak();
    pip.on_seek(move |r| {
        let ui = w.unwrap();
        let g = ui.global::<AppState>();
        g.invoke_seek(r * g.get_duration());
    });
    // Closing destroys the window, so never while it is still dispatching its own event.
    let close_later = {
        let w = ui.as_weak();
        move || {
            let w = w.clone();
            slint::Timer::single_shot(Duration::ZERO, move || {
                if let Some(ui) = w.upgrade() {
                    close_pip(&ui);
                }
            });
        }
    };
    let w = ui.as_weak();
    // Brings the full window back; the mini player stays open (close it with ×).
    pip.on_restore(move || show_main(&w.unwrap()));
    let cl = close_later.clone();
    pip.on_close_pip(move || cl());
    let pw = pip.as_weak();
    pip.on_drag(move |dx, dy| {
        let Some(p) = pw.upgrade() else { return };
        let win = p.window();
        let k = win.scale_factor();
        let pos = win.position();
        win.set_position(slint::PhysicalPosition::new(pos.x + (dx * k).round() as i32, pos.y + (dy * k).round() as i32));
    });
    let pw = pip.as_weak();
    pip.on_resize(move |dx, dy| {
        let Some(p) = pw.upgrade() else { return };
        let win = p.window();
        let size = win.size().to_logical(win.scale_factor());
        win.set_size(slint::LogicalSize::new((size.width + dx).max(240.0), (size.height + dy).max(40.0)));
    });
    pip.window().on_close_requested(move || {
        close_later();
        slint::CloseRequestResponse::HideWindow
    });
    let rect = with(|s| s.saved.settings.pip_rect);
    if let Some([x, y, w, h]) = rect {
        pip.window().set_size(slint::LogicalSize::new((w as f32).max(240.0), (h as f32).max(40.0)));
        if on_screen(x, y) {
            pip.window().set_position(slint::PhysicalPosition::new(x, y));
        }
    }
    let _ = pip.show();
    if let Some([x, y, _, _]) = rect.filter(|r| on_screen(r[0], r[1])) {
        // Some platforms place the window themselves when it is shown.
        pip.window().set_position(slint::PhysicalPosition::new(x, y));
    }
    with(|s| s.pip = Some(pip));
    g.set_pip_open(true);
    sync_outputs(ui);
}

/// Closing the main window hides it into the tray (Windows) / menu bar (macOS) when that is
/// on, and otherwise quits.
fn quit_unless_to_tray() {
    #[cfg(any(windows, target_os = "macos"))]
    let to_tray = with(|s| s.saved.settings.close_to_tray) && TRAY.with(|t| t.borrow().is_some());
    #[cfg(not(any(windows, target_os = "macos")))]
    let to_tray = false;
    if !to_tray {
        let _ = slint::quit_event_loop();
    }
}

fn close_pip(ui: &AppWindow) {
    remember_pip();
    if let Some(p) = with(|s| s.pip.take()) {
        let _ = p.hide();
    }
    ui.global::<AppState>().set_pip_open(false);
}

/// Stores where the open mini player is, so it opens there next time.
fn remember_pip() {
    let changed = with(|s| {
        let Some(p) = &s.pip else { return false };
        let win = p.window();
        let pos = win.position();
        let size = win.size().to_logical(win.scale_factor());
        let rect = Some([pos.x, pos.y, size.width.round() as i32, size.height.round() as i32]);
        let changed = s.saved.settings.pip_rect != rect;
        s.saved.settings.pip_rect = rect;
        changed
    });
    if changed {
        schedule_save();
    }
}

/// Whether a saved window position is still on one of the screens (monitors may be gone).
fn on_screen(x: i32, y: i32) -> bool {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn GetSystemMetrics(index: i32) -> i32;
        }
        // SAFETY: plain metrics queries.
        let (vx, vy, vw, vh) = unsafe { (GetSystemMetrics(76), GetSystemMetrics(77), GetSystemMetrics(78), GetSystemMetrics(79)) };
        x >= vx - 50 && y >= vy - 20 && x < vx + vw - 60 && y < vy + vh - 40
    }
    #[cfg(not(windows))]
    {
        let _ = (x, y);
        true
    }
}

// ------------------------------------------------------------------ message handling

fn set_accounts(ui: &AppWindow, accounts: &store::Accounts) {
    let (model, photo) = with(|s| {
        s.accounts_gen += 1;
        let gen = s.accounts_gen;
        let mut active_photo = Image::default();
        let items: Vec<AccountItem> = accounts
            .accounts
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let photo = account_photo(s, &a.photo, ThumbTarget::Account { gen, index: i });
                if a.id == accounts.active {
                    active_photo = photo.clone();
                }
                AccountItem { id: a.id.as_str().into(), name: a.name.as_str().into(), active: a.id == accounts.active, photo }
            })
            .collect();
        s.accounts_model = Rc::new(VecModel::from(items));
        (s.accounts_model.clone(), active_photo)
    });
    let g = ui.global::<AppState>();
    g.set_accounts(ModelRc::from(model));
    g.set_account_photo(photo);
}

fn account_photo(s: &mut State, url: &str, target: ThumbTarget) -> Image {
    if url.is_empty() {
        return Image::default();
    }
    if let Some(img) = s.images.get(&cache_key(url, AVATAR)) {
        return img.clone();
    }
    s.thumbs.request(url.to_string(), AVATAR, target);
    Image::default()
}

fn handle(ui: &AppWindow, msg: UiMsg) {
    let g = ui.global::<AppState>();
    match msg {
        // Offline: wait on the start screen (the API thread keeps trying) instead of asking
        // for a login that is still valid.
        msg @ (UiMsg::NeedLogin { .. } | UiMsg::Offline { .. }) => {
            let offline = matches!(msg, UiMsg::Offline { .. });
            let (UiMsg::NeedLogin { msg, accounts } | UiMsg::Offline { msg, accounts }) = msg else { return };
            set_accounts(ui, &accounts);
            if g.get_logged_in() {
                stop_playback(ui);
            }
            g.set_checking(offline);
            g.set_offline(offline);
            g.set_logged_in(false);
            g.set_adding_account(false);
            g.set_busy(false);
            g.set_status(msg.into());
            g.set_playlists(ModelRc::default());
            g.set_home(ModelRc::default());
            g.set_page(0);
            with(|s| s.history.clear());
        }
        UiMsg::LoginFailed(msg) => {
            g.set_web_login(false);
            g.set_busy(false);
            g.set_status(msg.into());
        }
        UiMsg::LoggedIn { name, accounts } => {
            set_accounts(ui, &accounts);
            let switched = g.get_account_name() != name.as_str();
            g.set_checking(false);
            g.set_busy(false);
            g.set_web_login(false);
            g.set_status("".into());
            g.set_account_name(name.into());
            g.set_logged_in(true);
            if g.get_adding_account() || switched {
                g.set_adding_account(false);
                g.set_home(ModelRc::default());
                g.set_home_loading(true);
                g.set_page(0);
                g.set_menu_open(false);
                g.set_picker_open(false);
                g.set_tracks_loading(false);
                g.set_results_loading(false);
                // Pages and searches still on their way belong to the previous account.
                with(|s| {
                    s.history.clear();
                    s.page_req += 1;
                    s.search_req += 1;
                    s.page_reloading = false;
                    s.menu_target = None;
                });
            }
        }
        UiMsg::Busy(b) => g.set_busy(b),
        UiMsg::Status(m) => g.set_status(m.into()),
        UiMsg::Toast(m) => show_toast(ui, m),
        UiMsg::Library(list) => {
            let model = with(|s| {
                s.lib_gen += 1;
                let gen = s.lib_gen;
                let items: Vec<PlaylistItem> = list
                    .iter()
                    .enumerate()
                    .map(|(i, p)| PlaylistItem {
                        id: p.browse_id.as_str().into(),
                        title: p.title.as_str().into(),
                        subtitle: p.subtitle.as_str().into(),
                        thumb: thumb_or_request(s, &p.thumbs, PLAYLIST_THUMB, ThumbTarget::Playlist { gen, index: i }),
                        pinned: false,
                    })
                    .collect();
                s.playlists_model = Rc::new(VecModel::from(items));
                s.playlists_model.clone()
            });
            g.set_playlists(ModelRc::from(model));
        }
        UiMsg::ShelfAll { req, shelf, result } => {
            if with(|s| s.page_req != req) {
                return;
            }
            let error = with(|s| {
                let mut sh = s.artist_page.shelves.get(shelf)?.clone();
                let error = match result {
                    Ok(items) => {
                        sh.add_all(items);
                        None
                    }
                    Err(e) => Some(tr!("読み込みに失敗しました: {e}", "Could not load: {e}", "تعذّر التحميل: {e}", "Ne eblis ŝargi: {e}")),
                };
                let row = shelf_row(s, shelf, &sh);
                s.artist_rows.set_row_data(shelf, row);
                s.artist_page.shelves[shelf] = sh;
                error
            });
            if let Some(e) = error {
                show_toast(ui, e);
            }
        }
        UiMsg::Artists { video_id, result } => {
            // Only the last song asked for.
            if with(|s| s.artist_wait != video_id) {
                return;
            }
            with(|s| s.artist_wait.clear());
            match result {
                Ok(artists) => pick_artist(ui, artists),
                Err(e) => show_toast(ui, e),
            }
        }
        UiMsg::Home(shelves) => {
            let models = with(|s| {
                s.home_gen += 1;
                let gen = s.home_gen;
                s.home_models = shelves
                    .iter()
                    .enumerate()
                    .map(|(shelf, sh)| card_model(s, &sh.items, |index| ThumbTarget::Home { gen, shelf, index }))
                    .collect();
                s.home = shelves.iter().map(|sh| sh.items.clone()).collect();
                s.home_models.clone()
            });
            let rows: Vec<HomeShelf> = shelves
                .iter()
                .zip(models)
                .map(|(sh, m)| HomeShelf { title: sh.title.as_str().into(), items: ModelRc::from(m), ..Default::default() })
                .collect();
            g.set_home(ModelRc::from(Rc::new(VecModel::from(rows))));
            g.set_home_loading(false);
        }
        UiMsg::Page { req, browse_id, page } => {
            if with(|s| s.page_req != req) {
                return;
            }
            let title = if page.title.is_empty() { g.get_pl_title().to_string() } else { page.title.clone() };
            let count = tr!("{} 曲", "{} songs", "{} أغنية", "{} kantoj", page.tracks.len());
            let subtitle = if page.subtitle.is_empty() {
                count
            } else if [" 曲", " トラック", " song", " track", "أغني", "أغان", "مقطع", "مقاطع"].iter().any(|w| page.subtitle.contains(w)) {
                page.subtitle.clone()
            } else {
                format!("{} · {count}", page.subtitle)
            };
            // A reload of the shown playlist (after an edit) keeps the scroll position.
            let reload = with(|s| std::mem::replace(&mut s.page_reloading, false));
            let (model, header) = with(|s| {
                s.page_orig = page.tracks.clone();
                s.page_editable = page.editable;
                s.page_tracks = sort_tracks(&s.page_orig, if s.page_overview { 0 } else { s.page_sort });
                let items = s.page_tracks.iter().map(track_item).collect();
                let thumbs = s.page_tracks.iter().map(|t| t.thumbs.clone()).collect();
                let model = set_list(s, LIST_TRACKS, items, thumbs, reload);
                let header = thumb_or_request(s, &page.thumbs, HEADER_THUMB, ThumbTarget::Header { gen: req });
                // Remember it in "recently played playlists".
                let thumb = pick_thumb(&page.thumbs, PLAYLIST_THUMB)
                    .or_else(|| page.tracks.first().and_then(|t| pick_thumb(&t.thumbs, PLAYLIST_THUMB)))
                    .unwrap_or_default();
                s.page_info = SavedPlaylist { id: browse_id.clone(), title: title.clone(), subtitle: subtitle.clone(), thumb };
                // "再生" usually follows: have the first song's stream ready (one yt-dlp run).
                if let Some(t) = s.page_tracks.first().cloned() {
                    let t = &t;
                    let key = (t.video_id.clone(), quality(s));
                    if cached_stream(s, &key.0).is_none() && s.pending.insert(key.clone()) {
                        s.resolver.request(&song_ref(t), key.1, false);
                    }
                }
                (model, header)
            });
            g.set_tracks_keep_scroll(reload);
            g.set_tracks(ModelRc::from(model));
            g.set_tracks_keep_scroll(false);
            refresh_tracks_now(ui);
            g.set_pl_editable(page.editable);
            g.set_pl_sort(with(|s| s.page_sort));
            if !page.editable {
                g.set_pl_reorder(false);
            }
            g.set_pl_title(title.into());
            g.set_pl_subtitle(subtitle.into());
            g.set_pl_thumb(header);
            g.set_tracks_loading(false);
            if is_artist(&browse_id) {
                g.set_pl_songs_title(page.songs_title.as_str().into());
                with(|s| s.artist_page = page);
                show_shelves(ui);
            }
            with(|s| {
                let info = s.page_info.clone();
                s.saved.add_recent(info);
            });
            schedule_save();
            refresh_sidebar(ui);
        }
        UiMsg::PageError { req, msg } => {
            let current = with(|s| {
                let current = s.page_req == req;
                if current {
                    s.page_reloading = false;
                }
                current
            });
            if current {
                g.set_tracks_loading(false);
                show_toast(ui, tr!("読み込みに失敗しました: {msg}", "Could not load: {msg}", "تعذّر التحميل: {msg}", "Ne eblis ŝargi: {msg}"));
            }
        }
        UiMsg::Results { req, tracks } => {
            if with(|s| s.search_req != req) {
                return;
            }
            let model = with(|s| {
                let items = tracks.iter().map(track_item).collect();
                let thumbs = tracks.iter().map(|t| t.thumbs.clone()).collect();
                s.results = tracks;
                set_list(s, LIST_RESULTS, items, thumbs, false)
            });
            g.set_results(ModelRc::from(model));
            g.set_results_loading(false);
        }
        UiMsg::Radio { seed, tracks } => {
            let (added, wait) = with(|s| {
                if s.radio_seed != Some(seed) {
                    return (0, false);
                }
                let n = s.q.add_auto(tracks, AUTOPLAY_ADD);
                (n, std::mem::replace(&mut s.radio_wait, false))
            });
            if added > 0 {
                queue_changed(ui);
                if wait {
                    play_next(ui);
                }
            }
        }
        UiMsg::Lyrics { video_id, lyrics } => {
            let is_now = g.get_now_vid() == video_id.as_str();
            with(|s| {
                s.lyrics_req.remove(&video_id);
                // Bounded: a long session plays many songs.
                if s.lyrics.len() > 200 {
                    s.lyrics.clear();
                }
                s.lyrics.insert(video_id, lyrics.clone());
            });
            if is_now {
                show_lyrics(ui, lyrics.as_ref());
            }
        }
        UiMsg::PlaylistCreated { browse_id, title, open } => {
            show_toast(ui, tr!("プレイリスト「{title}」を作成しました", "Created the playlist \"{title}\"", "أُنشئت قائمة التشغيل «{title}»", "Kreis la ludliston „{title}“"));
            if open {
                open_playlist(ui, &browse_id, &title);
            }
        }
        UiMsg::PlaylistDeleted { browse_id } => {
            with(|s| s.saved.forget(&browse_id));
            schedule_save();
            refresh_sidebar(ui);
            show_toast(ui, tr!("プレイリストを削除しました", "Deleted the playlist", "حُذفت قائمة التشغيل", "Forigis la ludliston"));
            if g.get_page() == 3 && g.get_pl_id() == browse_id.as_str() {
                g.invoke_go(2);
            }
        }
        UiMsg::PlaylistChanged { browse_id } => reload_page(&browse_id),
        UiMsg::PlaylistEditFailed { browse_id, msg } => {
            show_toast(ui, msg);
            // Show what YouTube Music really has.
            reload_page(&browse_id);
        }
        UiMsg::AddOptions { video_id, result } => {
            if with(|s| s.add_vid != video_id) || !g.get_picker_open() {
                return;
            }
            g.set_picker_loading(false);
            match result {
                Ok(list) => {
                    let titles: Vec<SharedString> = list.iter().map(|(_, t)| t.as_str().into()).collect();
                    with(|s| s.add_options = list);
                    g.set_picker_items(ModelRc::from(Rc::new(VecModel::from(titles))));
                }
                Err(e) => g.set_picker_error(e.into()),
            }
        }
        UiMsg::Views { video_id, views } => {
            with(|s| {
                s.views_req.remove(&video_id);
                if s.views.len() > 500 {
                    s.views.clear();
                }
                s.views.insert(video_id, views);
            });
        }
        UiMsg::Loudness { video_id, db } => {
            with(|s| {
                s.loudness_req.remove(&video_id);
                if s.loudness.len() > 1000 {
                    s.loudness.clear();
                }
                s.loudness.insert(video_id.clone(), db);
                if current_track(s).is_some_and(|t| t.video_id == video_id) {
                    apply_gain(s);
                }
            });
        }
        UiMsg::Comments { video_id, result } => {
            let is_now = g.get_now_vid() == video_id.as_str();
            with(|s| {
                s.comments_req.remove(&video_id);
                if s.comments.len() > 30 {
                    s.comments.clear();
                }
                s.comments.insert(video_id, result.clone());
            });
            if is_now {
                show_comments(ui, &result);
            }
        }
        UiMsg::Thumb { target, url, buf } => {
            let img = Image::from_rgba8(buf);
            let key = cache_key(&url, thumb_size(&target));
            let targets = with(|s| {
                remember_image(s, key.clone(), &img);
                s.thumb_wait.remove(&key).unwrap_or_else(|| vec![target])
            });
            for t in targets {
                apply_thumb(ui, t, img.clone());
            }
        }
        UiMsg::ThumbSkipped { target, url, size, failed } => {
            let key = cache_key(&url, size);
            let others = with(|s| {
                let waiting = s.thumb_wait.remove(&key).unwrap_or_default();
                // Rows ask again when they are scrolled to.
                for t in waiting.iter().chain([&target]) {
                    if let ThumbTarget::Row { list, gen, index } = *t {
                        if s.lists[list].gen == gen {
                            s.lists[list].requested.remove(&index);
                        }
                    }
                }
                waiting
            });
            // Skipped only because the first row asking for it scrolled away: the other
            // places still want it (a failed download is not retried right away).
            if !failed {
                with(|s| {
                    for t in others.into_iter().filter(|t| *t != target) {
                        if let ThumbTarget::Row { list, gen, index } = t {
                            if s.lists[list].gen != gen || !s.lists[list].requested.insert(index) {
                                continue;
                            }
                        }
                        request_image(s, url.clone(), size, t);
                    }
                });
            }
        }
        UiMsg::Resolved { video_id, quality: q, result } => {
            let outcome = with(|s| -> Result<(), String> {
                s.pending.remove(&(video_id.clone(), q));
                let waiting_idx = s
                    .waiting
                    .and_then(|u| s.q.index_of(u))
                    .filter(|&i| s.q.items[i].track.video_id == video_id);
                match result {
                    Ok(st) => {
                        if s.streams.len() > 500 {
                            s.streams.clear();
                        }
                        s.streams.insert((video_id, q), (st, Instant::now()));
                        match waiting_idx {
                            Some(i) if q == quality(s) => start(s, i),
                            _ => {
                                sync_next(s);
                                Ok(())
                            }
                        }
                    }
                    Err(e) if waiting_idx.is_some() => {
                        s.waiting = None;
                        Err(tr!("再生できませんでした: {e}", "Could not play: {e}", "تعذّر التشغيل: {e}", "Ne eblis ludi: {e}"))
                    }
                    Err(_) => Ok(()), // failed prefetch: retried when the song is reached
                }
            });
            if let Err(e) = outcome {
                g.set_media_loading(false);
                show_toast(ui, e);
            }
        }
        UiMsg::Mpv(m) => handle_mpv(ui, m),
    }
}

/// Shows a loaded picture in the place it was requested for (if that is still shown).
fn apply_thumb(ui: &AppWindow, target: ThumbTarget, img: Image) {
    let g = ui.global::<AppState>();
    match target {
        ThumbTarget::Playlist { gen, index } => with(|s| {
            if s.lib_gen == gen {
                if let Some(mut row) = s.playlists_model.row_data(index) {
                    row.thumb = img;
                    s.playlists_model.set_row_data(index, row);
                }
            }
        }),
        ThumbTarget::Recent { gen, index } => with(|s| {
            if s.recent_gen == gen {
                if let Some(mut row) = s.recent_model.row_data(index) {
                    row.thumb = img;
                    s.recent_model.set_row_data(index, row);
                }
            }
        }),
        ThumbTarget::Home { gen, shelf, index } => with(|s| {
            if s.home_gen == gen {
                if let Some(m) = s.home_models.get(shelf) {
                    if let Some(mut row) = m.row_data(index) {
                        row.thumb = img;
                        m.set_row_data(index, row);
                    }
                }
            }
        }),
        ThumbTarget::Artist { gen, shelf, index } => with(|s| {
            if let Some((_, m)) = s.artist_models.get(shelf).filter(|m| m.0 == gen) {
                if let Some(mut row) = m.row_data(index) {
                    row.thumb = img;
                    m.set_row_data(index, row);
                }
            }
        }),
        ThumbTarget::Row { list, gen, index } => with(|s| {
            if s.lists[list].gen == gen {
                set_row_thumb(s, list, index, img);
            }
        }),
        ThumbTarget::Art { token } => {
            if with(|s| s.art_token == token) {
                g.set_now_art(img);
            }
        }
        ThumbTarget::Header { gen } => {
            if with(|s| s.page_req == gen) {
                g.set_pl_thumb(img);
            }
        }
        ThumbTarget::Account { gen, index } => {
            let active = with(|s| {
                if s.accounts_gen != gen {
                    return false;
                }
                let Some(mut row) = s.accounts_model.row_data(index) else { return false };
                row.photo = img.clone();
                let active = row.active;
                s.accounts_model.set_row_data(index, row);
                active
            });
            if active {
                g.set_account_photo(img);
            }
        }
    }
}

fn show_comments(ui: &AppWindow, result: &Result<Vec<Comment>, String>) {
    let g = ui.global::<AppState>();
    g.set_comments_loading(false);
    match result {
        Ok(list) => {
            let items: Vec<CommentItem> = list
                .iter()
                .map(|c| CommentItem {
                    author: c.author.as_str().into(),
                    text: c.text.as_str().into(),
                    likes: c.likes.as_str().into(),
                    time: c.time.as_str().into(),
                })
                .collect();
            g.set_comments(ModelRc::from(Rc::new(VecModel::from(items))));
            g.set_comments_error("".into());
        }
        Err(e) => {
            g.set_comments(ModelRc::default());
            g.set_comments_error(tr!("コメントを取得できませんでした: {e}", "Could not load the comments: {e}", "تعذّر تحميل التعليقات: {e}", "Ne eblis ŝargi la komentojn: {e}").into());
        }
    }
}

fn handle_mpv(ui: &AppWindow, m: MpvMsg) {
    let g = ui.global::<AppState>();
    match m {
        MpvMsg::Pos(t) => {
            // Follow synced lyrics (slightly early, so the line is there when it is sung).
            let line = with(|s| {
                s.position = t;
                if s.lyric_times.is_empty() {
                    return None;
                }
                let i = s.lyric_times.partition_point(|&x| x <= t + 0.3) as i32 - 1;
                (i != s.lyric_now).then(|| {
                    s.lyric_now = i;
                    i
                })
            });
            if let Some(i) = line {
                g.set_lyrics_current(i);
            }
            g.set_position(t as f32);
            g.set_position_text(fmt_time(t));
        }
        MpvMsg::Duration(d) => {
            if d > 0.0 {
                g.set_duration(d as f32);
                g.set_duration_text(fmt_time(d));
            }
        }
        MpvMsg::Pause(p) => {
            let idle = with(|s| {
                s.mpv_paused = p;
                s.idle
            });
            g.set_paused(p || idle);
        }
        MpvMsg::Idle(idle) => {
            // mpv's "pause" property does not change when a new file starts after idling,
            // so derive the shown state from both.
            let (waiting, paused) = with(|s| {
                s.idle = idle;
                (s.waiting.is_some(), s.mpv_paused)
            });
            g.set_paused(idle || paused);
            if idle {
                g.set_media_loading(waiting);
            }
        }
        MpvMsg::Loading(l) => g.set_media_loading(l),
        MpvMsg::PlaylistPos(pos) => {
            // mpv moved on to the prefetched entry: drop the finished one and prefetch the next.
            let moved = with(|s| {
                let Some(p) = usize::try_from(pos).ok().filter(|&p| p > 0 && p < s.entries.len()) else { return false };
                let uid = s.entries[p];
                if let Some(m) = s.mpv.clone() {
                    for _ in 0..p {
                        let _ = m.command(&["playlist-remove", "0"]);
                    }
                }
                s.entries.drain(..p);
                let Some(idx) = s.q.index_of(uid) else { return false };
                s.q.now = Some(idx);
                s.retried = None;
                request_loudness(s, Some(idx));
                apply_gain(s);
                sync_next(s);
                maybe_autoplay(s);
                true
            });
            if moved {
                refresh_now(ui);
            }
        }
        MpvMsg::EndFile(reason) => {
            // eof (0) or error (4) of the last entry in mpv's playlist: advance manually,
            // because the next song was not resolved in time (or there is none).
            if reason != 0 && reason != 4 {
                return;
            }
            let (alone, now, retry) = with(|s| {
                let alone = s.entries.len() <= 1 && s.waiting.is_none();
                let mut retry = false;
                if let Some(q) = s.q.current() {
                    if reason == 4 && s.retried != Some(q.uid) {
                        // The stream URL may have expired: resolve again once.
                        let key = (q.track.video_id.clone(), quality(s));
                        s.streams.remove(&key);
                        s.retried = Some(q.uid);
                        retry = true;
                    }
                }
                (alone, s.q.now, retry)
            });
            let Some(now) = now.filter(|_| alone) else { return };
            if reason == 0 && with(|s| s.sleep_track) {
                // Sleep timer "until the end of this song": stop here, with the next song
                // ready to start from the play button.
                let at = with(|s| next_index(s).or_else(|| stop_rewinds(s).then_some(0))).unwrap_or(now);
                set_sleep(ui, 0, false);
                stop_at(ui, at);
                show_toast(ui, tr!("スリープタイマーで停止しました", "Stopped by the sleep timer", "أُوقِف بواسطة مؤقت النوم", "Haltigita de la dormtempigilo"));
                return;
            }
            if retry {
                jump(ui, now);
            } else {
                if reason == 4 {
                    show_toast(ui, tr!("再生できなかったため次の曲へ進みます", "Could not play this song; skipping to the next one", "تعذّر تشغيل هذه الأغنية؛ الانتقال إلى التالية", "Ne eblis ludi ĉi tiun kanton; saltas al la sekva"));
                }
                if with(|s| next_index(s).is_none() && stop_rewinds(s)) {
                    // End of the queue with "stop": back to the first song, ready to play.
                    stop_at(ui, 0);
                } else {
                    play_next(ui);
                }
            }
        }
    }
}

// ------------------------------------------------------------------ mpv setup

fn setup_mpv() -> Result<Arc<Mpv>, String> {
    let m = Mpv::new()?;
    // Audio only, small caches, no config files / UI scripts. Streams are resolved by us.
    let opts: &[(&str, &str)] = &[
        ("config", "no"),
        ("terminal", "no"),
        ("idle", "yes"),
        ("video", "no"),
        ("audio-display", "no"),
        ("ytdl", "no"),
        ("prefetch-playlist", "yes"),
        ("gapless-audio", "weak"),
        ("cache", "yes"),
        ("demuxer-max-bytes", "8MiB"),
        ("demuxer-max-back-bytes", "2MiB"),
        ("osc", "no"),
        ("load-stats-overlay", "no"),
        ("load-console", "no"),
        ("load-auto-profiles", "no"),
        ("load-select", "no"),
        ("load-commands", "no"),
        ("load-context-menu", "no"),
        ("load-positioning", "no"),
        ("input-default-bindings", "no"),
        ("volume", "80"),
    ];
    for (k, v) in opts {
        let _ = m.set_option(k, v); // options unknown to older mpv builds are fine
    }
    m.initialize()?;
    let _ = m.request_log_messages("error");
    m.observe(PROP_TIME, "time-pos", mpv::FORMAT_DOUBLE)?;
    m.observe(PROP_DURATION, "duration", mpv::FORMAT_DOUBLE)?;
    m.observe(PROP_PAUSE, "pause", mpv::FORMAT_FLAG)?;
    m.observe(PROP_PLAYLIST_POS, "playlist-pos", mpv::FORMAT_INT64)?;
    m.observe(PROP_IDLE, "idle-active", mpv::FORMAT_FLAG)?;
    Ok(Arc::new(m))
}

fn spawn_mpv_events(m: Arc<Mpv>, post: Poster) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("mpv-events".into())
        .spawn(move || {
            let mut last_pos = -10.0f64;
            loop {
                let Some(ev) = m.wait_event(1.0) else { continue };
                let msg = match ev {
                    Event::Shutdown => break,
                    Event::StartFile => MpvMsg::Loading(true),
                    Event::FileLoaded => MpvMsg::Loading(false),
                    Event::EndFile { reason } => MpvMsg::EndFile(reason),
                    // Report broken audio filter chains (settings) to the user.
                    Event::Log { prefix, text } if prefix == "cplayer" && text.contains("filter") => {
                        post(UiMsg::Toast(tr!("音声フィルターを初期化できませんでした（設定を確認してください）", "Could not set up the audio filters (check the settings)", "تعذّر إعداد مرشحات الصوت (تحقّق من الإعدادات)", "Ne eblis pretigi la sonfiltrilojn (kontrolu la agordojn)").into()));
                        continue;
                    }
                    // Other mpv errors go to the terminal (seen when started from one).
                    Event::Log { prefix, text } => {
                        eprintln!("mpv {prefix}: {text}");
                        continue;
                    }
                    Event::Property { id, value } => match (id, value) {
                        (PROP_TIME, PropValue::Double(t)) => {
                            // Throttle UI updates to ~4 per second.
                            if (t - last_pos).abs() < 0.25 {
                                continue;
                            }
                            last_pos = t;
                            MpvMsg::Pos(t)
                        }
                        (PROP_TIME, PropValue::None) => {
                            last_pos = -10.0;
                            continue;
                        }
                        (PROP_DURATION, PropValue::Double(d)) => MpvMsg::Duration(d),
                        (PROP_PAUSE, PropValue::Flag(p)) => MpvMsg::Pause(p),
                        (PROP_IDLE, PropValue::Flag(i)) => MpvMsg::Idle(i),
                        (PROP_PLAYLIST_POS, PropValue::Int(p)) => MpvMsg::PlaylistPos(p),
                        _ => continue,
                    },
                    _ => continue,
                };
                post(UiMsg::Mpv(msg));
            }
        })
        .expect("spawn mpv thread")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("4:56"), Some(296.0));
        assert_eq!(parse_duration("1:02:03"), Some(3723.0));
        assert_eq!(parse_duration(""), None);
    }

    #[test]
    fn filter_chain() {
        let mut st = store::Settings::default();
        st.normalize = false;
        assert_eq!(audio_filter(&st), "");
        st.level = true;
        st.level_strength = 100.0;
        st.eq_enabled = true;
        st.eq[0] = 3.0;
        let f = audio_filter(&st);
        assert!(f.starts_with("lavfi=[dynaudnorm=f=50:g=5:m=30.0:p=0.95:r=0.2,"), "{f}");
        assert!(f.contains("equalizer=f=31:t=o:w=1:g=3,alimiter"), "{f}");
    }

    /// End-to-end: yt-dlp resolves a public video, libmpv plays it.
    /// Needs network, yt-dlp and libmpv: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn resolve_and_play() {
        let (tx, rx) = std::sync::mpsc::channel::<UiMsg>();
        let tx = std::sync::Mutex::new(tx);
        let post: Poster = Arc::new(move |m| {
            let _ = tx.lock().unwrap().send(m);
        });
        let resolver = Resolver::new(1, post);
        let t0 = Instant::now();
        resolver.request(&SongRef { video_id: "jNQXAC9IVRw".into(), ..Default::default() }, 0, true);
        let stream = loop {
            if let UiMsg::Resolved { result, .. } = rx.recv_timeout(Duration::from_secs(60)).expect("timeout") {
                break result.expect("resolve failed");
            }
        };
        println!("resolved in {:?}", t0.elapsed());
        let m = setup_mpv().expect("mpv");
        m.set_property_f64("volume", 0.0).unwrap();
        m.request_log_messages("error").unwrap();
        let af = audio_filter(&store::Settings { level: true, eq_enabled: true, ..Default::default() });
        m.set_property_string("af", &af).expect("af accepted");
        m.set_property_f64("volume-gain", -3.0).expect("volume-gain");
        mpv_load(&m, &stream, "replace").expect("loadfile");
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut played = 0.0;
        while Instant::now() < deadline && played < 2.0 {
            if let Some(Event::Property { id: PROP_TIME, value: PropValue::Double(t) }) = m.wait_event(0.5) {
                played = t;
            }
        }
        // Re-applying the chain while audio is running must succeed (filters are initialised now).
        let errors = |m: &Mpv, af: &str| -> Vec<String> {
            m.set_property_string("af", af).expect("af");
            let mut errs = Vec::new();
            let until = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < until {
                if let Some(Event::Log { prefix, text }) = m.wait_event(0.1) {
                    errs.push(format!("{prefix}: {text}"));
                }
            }
            errs
        };
        let mut eq = store::Settings { level: true, eq_enabled: true, ..Default::default() };
        eq.eq = vec![6.0, 3.0, 0.0, 0.0, -2.0, 0.0, 0.0, 2.0, 4.0, 6.0];
        let good = errors(&m, &audio_filter(&eq));
        let bad = errors(&m, "lavfi=[bogus_filter]");
        println!("good chain errors: {good:?}
bogus chain errors: {bad:?}");
        assert!(good.is_empty(), "filter chain failed: {good:?}");
        assert!(!bad.is_empty(), "errors are not reported");
        println!("time-pos reached {played:.1}s; devices: {:?}", m.get_property_string("audio-device-list").map(|s| s.len()));
        assert!(played >= 2.0, "playback did not progress");
    }

    /// Prints how long mpv takes from loadfile to audible output, with and without leveling.
    /// `cargo test startup_latency -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn startup_latency() {
        let (tx, rx) = std::sync::mpsc::channel::<UiMsg>();
        let tx = std::sync::Mutex::new(tx);
        let post: Poster = Arc::new(move |m| {
            let _ = tx.lock().unwrap().send(m);
        });
        let resolver = Resolver::new(1, post);
        let t0 = Instant::now();
        resolver.request(&SongRef { video_id: "jNQXAC9IVRw".into(), ..Default::default() }, 0, true);
        let stream = loop {
            if let UiMsg::Resolved { result, .. } = rx.recv_timeout(Duration::from_secs(60)).expect("timeout") {
                break result.expect("resolve failed");
            }
        };
        println!("resolved in {:?}", t0.elapsed());
        let m = setup_mpv().expect("mpv");
        m.set_property_f64("volume", 0.0).unwrap();
        for (name, level) in [("plain", false), ("leveling", true), ("plain", false)] {
            let st = store::Settings { level, normalize: false, ..Default::default() };
            m.set_property_string("af", &audio_filter(&st)).unwrap();
            let t = Instant::now();
            mpv_load(&m, &stream, "replace").expect("loadfile");
            let mut first = None;
            while t.elapsed() < Duration::from_secs(20) && first.is_none() {
                if let Some(Event::Property { id: PROP_TIME, value: PropValue::Double(p) }) = m.wait_event(0.05) {
                    if p > 0.05 {
                        first = Some(t.elapsed());
                    }
                }
            }
            println!("{name}: first audio after {first:?}");
        }
    }
}

// ------------------------------------------------------------------ main

fn main() {
    // Apps started from the Finder get a minimal PATH: add Homebrew's, so yt-dlp finds Deno
    // (and a Homebrew yt-dlp is found) like in a terminal.
    #[cfg(target_os = "macos")]
    {
        let mut paths: Vec<std::path::PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
        let mut extra = vec![std::path::PathBuf::from("/opt/homebrew/bin"), std::path::PathBuf::from("/usr/local/bin")];
        if let Some(home) = dirs::home_dir() {
            extra.push(home.join(".deno").join("bin"));
        }
        // The Deno bundled in K-tune.app (Contents/Resources/deno), used when none is installed.
        if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("../Resources/deno"))) {
            extra.push(dir);
        }
        for p in extra {
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            // Before any other thread exists.
            std::env::set_var("PATH", joined);
        }
        // The bundled OpenSSL (used by ffmpeg in libmpv) looks for CA certificates where it
        // was built; point it at the bundle macOS ships, or no stream URL can be opened.
        if std::env::var_os("SSL_CERT_FILE").is_none() && std::path::Path::new("/etc/ssl/cert.pem").is_file() {
            std::env::set_var("SSL_CERT_FILE", "/etc/ssl/cert.pem");
        }
    }
    #[cfg(unix)]
    unsafe {
        // libmpv refuses to start with a non-C numeric locale.
        libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
    }

    // Slint's software renderer needs ~100MB less memory than the OpenGL one (no GPU
    // driver context) and is plenty fast for this UI. SLINT_BACKEND overrides it.
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }

    // Only one K-tune: a second start shows the running one instead.
    let listener = match single::acquire() {
        single::Instance::Secondary => return,
        single::Instance::Primary(l) => l,
    };

    let ui = AppWindow::new().expect("failed to create window");
    if let Some(l) = listener {
        let w = ui.as_weak();
        single::serve(l, move || {
            let _ = w.upgrade_in_event_loop(|ui| {
                show_main(&ui);
                #[cfg(windows)]
                single::raise_window("K-tune");
            });
        });
    }
    let weak = ui.as_weak();
    let post: Poster = Arc::new(move |msg: UiMsg| {
        let _ = weak.upgrade_in_event_loop(move |ui| handle(&ui, msg));
    });

    let (mpv, mpv_error) = match setup_mpv() {
        Ok(m) => (Some(m), None),
        Err(e) => (None, Some(e)),
    };
    let mpv_thread = mpv.clone().map(|m| spawn_mpv_events(m, post.clone()));

    let (api_tx, api_rx) = channel();
    worker::spawn(api_rx, post.clone());

    let saved = Saved::load();
    i18n::apply(saved.settings.language);
    if let Some(m) = &mpv {
        let _ = m.set_property_f64("volume", saved.settings.volume as f64);
        if saved.settings.device != "auto" && !saved.settings.device.is_empty() {
            let _ = m.set_property_string("audio-device", &saved.settings.device);
        }
    }
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);

    let pl_sort = saved.settings.pl_sort.clamp(0, 6);
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            api: api_tx,
            post: post.clone(),
            thumbs: Pool::new(3, post.clone()),
            resolver: Resolver::new(2, post.clone()),
            mpv: mpv.clone(),
            saved,
            save_scheduled: false,
            images: HashMap::new(),
            image_order: VecDeque::new(),
            thumb_wait: HashMap::new(),
            playlists_model: Rc::new(VecModel::default()),
            lib_gen: 0,
            recent_model: Rc::new(VecModel::default()),
            recent_gen: 0,
            home: Vec::new(),
            home_models: Vec::new(),
            home_gen: 0,
            lists: Default::default(),
            page_tracks: Vec::new(),
            page_orig: Vec::new(),
            page_editable: false,
            page_sort: pl_sort,
            page_info: SavedPlaylist::default(),
            page_overview: false,
            add_vid: String::new(),
            add_options: Vec::new(),
            page_req: 0,
            page_reloading: false,
            menu_target: None,
            results: Vec::new(),
            search_req: 0,
            q: PlayQueue::default(),
            shown_uid: None,
            entries: Vec::new(),
            waiting: None,
            retried: None,
            radio_seed: None,
            radio_wait: false,
            streams: HashMap::new(),
            history: Vec::new(),
            page_back: Vec::new(),
            artist_page: Default::default(),
            artist_rows: Default::default(),
            artist_models: Vec::new(),
            artist_gen: 0,
            artist_choices: Vec::new(),
            artist_wait: String::new(),
            pending: HashSet::new(),
            loudness: HashMap::new(),
            loudness_req: HashSet::new(),
            views: HashMap::new(),
            views_req: HashSet::new(),
            lyrics: HashMap::new(),
            lyric_times: Vec::new(),
            lyric_now: -1,
            lyrics_req: HashSet::new(),
            comments: HashMap::new(),
            comments_req: HashSet::new(),
            devices: Vec::new(),
            idle: true,
            mpv_paused: false,
            position: 0.0,
            art_token: 0,
            presence: presence::Presence::spawn(),
            pip: None,
            sleep_until: None,
            sleep_track: false,
            accounts_model: Rc::new(VecModel::default()),
            accounts_gen: 0,
            toast_token: 0,
            rng: seed | 1,
        })
    });
    let _ = with(|s| apply_audio(s));
    push_settings(&ui);
    push_sources(&ui);
    refresh_sidebar(&ui);

    let g = ui.global::<AppState>();
    let send = |cmd: ApiCmd| with(|s| { let _ = s.api.send(cmd); });

    g.on_login_cookie(move |text| send(ApiCmd::LoginCookie(text.to_string())));
    g.on_login_browser(move |b| send(ApiCmd::LoginBrowser(b.to_string())));
    let w = ui.as_weak();
    g.on_set_web_browser(|name| {
        with(|s| s.saved.settings.login_browser = name.to_string());
        schedule_save();
    });
    g.on_login_web(move || {
        if weblogin::running() {
            return;
        }
        let browser = with(|s| s.saved.settings.login_browser.clone());
        w.unwrap().global::<AppState>().set_web_login(true);
        let (api, post) = with(|s| (s.api.clone(), s.post.clone()));
        post(UiMsg::Busy(true));
        post(UiMsg::Status(tr!("ブラウザを起動しています…", "Starting the browser…", "جارٍ تشغيل المتصفح…", "Lanĉante la retumilon…")));
        std::thread::spawn(move || {
            let status = |m: &str| post(UiMsg::Status(m.to_string()));
            match weblogin::login(&browser, &status) {
                Ok(jar) => {
                    let _ = api.send(ApiCmd::LoginJar(jar));
                }
                Err(msg) => post(UiMsg::LoginFailed(msg)),
            }
        });
    });
    g.on_cancel_web_login(weblogin::cancel);
    let w = ui.as_weak();
    g.on_cancel_login(move || {
        weblogin::cancel();
        let ui = w.unwrap();
        let g = ui.global::<AppState>();
        g.set_adding_account(false);
        g.set_status("".into());
    });
    g.on_switch_account(move |id| send(ApiCmd::SwitchAccount(id.to_string())));
    let w = ui.as_weak();
    g.on_retry_login(move || {
        w.unwrap().global::<AppState>().set_offline(false);
        send(ApiCmd::RetryLogin);
    });
    g.on_show_login(move || send(ApiCmd::ShowLogin));
    g.on_remove_account(move |id| send(ApiCmd::RemoveAccount(id.to_string())));
    let w = ui.as_weak();
    g.on_refresh(move || {
        w.unwrap().global::<AppState>().set_home_loading(true);
        send(ApiCmd::LoadLibrary);
        send(ApiCmd::LoadHome);
    });

    let w = ui.as_weak();
    g.on_open_playlist(move |id, title| open_playlist(&w.unwrap(), &id, &title));

    let w = ui.as_weak();
    g.on_open_home_item(move |si, ci| {
        let ui = w.unwrap();
        let item = with(|s| s.home.get(si as usize).and_then(|sh| sh.get(ci as usize)).cloned());
        match item.map(|i| (i.title, i.target)) {
            Some((title, HomeTarget::Browse(id))) => open_playlist(&ui, &id, &title),
            Some((_, HomeTarget::Song(t))) => play_tracks(&ui, vec![t]),
            None => {}
        }
    });

    let w = ui.as_weak();
    g.on_open_shelf_item(move |si, ci| {
        let ui = w.unwrap();
        let item = with(|s| s.artist_page.shelves.get(si as usize).and_then(|sh| sh.items.get(ci as usize)).cloned());
        match item.map(|i| (i.title, i.target)) {
            Some((title, HomeTarget::Browse(id))) => open_linked(&ui, &id, &title),
            Some((_, HomeTarget::Song(t))) => play_tracks(&ui, vec![t]),
            None => {}
        }
    });
    let w = ui.as_weak();
    g.on_open_shelf_more(move |si| {
        let shelf = si.max(0) as usize;
        let Some((title, more)) = with(|s| s.artist_page.shelves.get(shelf).and_then(|sh| Some((sh.title.clone(), sh.more.clone()?)))) else { return };
        if more.0.starts_with("VL") {
            return open_linked(&w.unwrap(), &more.0, &title);
        }
        with(|s| {
            // Not twice: the button comes back if loading fails.
            if let Some(mut row) = s.artist_rows.row_data(shelf) {
                row.more = false;
                s.artist_rows.set_row_data(shelf, row);
            }
            let _ = s.api.send(ApiCmd::ShelfAll { req: s.page_req, shelf, more });
        });
    });
    let w = ui.as_weak();
    g.on_show_artist_songs(move || show_artist_songs(&w.unwrap(), true));

    let w = ui.as_weak();
    g.on_search(move |q| {
        let q = q.trim().to_string();
        if q.is_empty() {
            return;
        }
        let ui = w.unwrap();
        let g = ui.global::<AppState>();
        g.set_query(q.as_str().into());
        g.set_results_loading(true);
        let model = with(|s| {
            s.search_req += 1;
            s.results.clear();
            let _ = s.api.send(ApiCmd::Search { req: s.search_req, query: q });
            set_list(s, LIST_RESULTS, vec![], vec![], false)
        });
        g.set_results(ModelRc::from(model));
    });

    let w = ui.as_weak();
    g.on_play_track(move |list, i| {
        let ui = w.unwrap();
        let Ok(i) = usize::try_from(i) else { return };
        // A song picked from a playlist: the queue becomes the whole playlist (in the shown
        // order), so "previous" reaches the songs above it. From search results: that song
        // and the ones after it.
        let tracks = with(|s| match list as usize {
            LIST_TRACKS => (i < s.page_tracks.len()).then(|| (s.page_tracks.clone(), i)),
            LIST_RESULTS => s.results.get(i..).map(|t| (t.to_vec(), 0)),
            _ => None,
        });
        match tracks {
            Some((t, start)) => play_tracks_at(&ui, t, start),
            None => jump(&ui, i),
        }
    });

    let w = ui.as_weak();
    g.on_play_playlist(move |shuf| {
        let ui = w.unwrap();
        let tracks = with(|s| {
            let mut t = s.page_tracks.clone();
            if shuf {
                shuffle(s, &mut t);
            }
            t
        });
        if tracks.is_empty() && ui.global::<AppState>().get_tracks_loading() {
            show_toast(&ui, tr!("読み込み中です", "Still loading", "جارٍ التحميل", "Ankoraŭ ŝarĝiĝas"));
        }
        play_tracks(&ui, tracks);
    });

    let w = ui.as_weak();
    g.on_toggle_pin(move || {
        let ui = w.unwrap();
        let pinned = with(|s| {
            let info = s.page_info.clone();
            let pinned = s.saved.toggle_pin(info);
            s.saved.save();
            pinned
        });
        ui.global::<AppState>().set_pl_pinned(pinned);
        refresh_sidebar(&ui);
        show_toast(&ui, if pinned { tr!("ピン留めしました", "Pinned", "تم التثبيت", "Fiksita") } else { tr!("ピン留めを解除しました", "Unpinned", "أُلغي التثبيت", "Malfiksita") });
    });

    let w = ui.as_weak();
    g.on_open_now_artist(move || {
        if let Some(t) = with(|s| current_track(s).cloned()) {
            go_to_artist(&w.unwrap(), &t);
        }
    });

    g.on_menu_opened(move |kind, list, index| {
        with(|s| {
            s.menu_target = None;
            if kind != 0 {
                return;
            }
            let list = if list == LIST_NOW { LIST_QUEUE as i32 } else { list };
            let Some(track) = list_track(s, list, index) else { return };
            let uid = if list == LIST_QUEUE as i32 { s.q.uid_at(index as usize) } else { None };
            s.menu_target = Some(MenuTarget { list, track, uid });
        });
    });

    let w = ui.as_weak();
    g.on_menu_action(move |kind, _list, _index, action| {
        let ui = w.unwrap();
        let g = ui.global::<AppState>();
        match kind {
            0 => {
                // The song the menu was opened for, even if its list changed meanwhile.
                let Some(MenuTarget { list, track: t, uid }) = with(|s| s.menu_target.take()) else { return };
                match action {
                    0 => enqueue(&ui, vec![t], true),
                    1 => enqueue(&ui, vec![t], false),
                    2 => {
                        show_toast(&ui, tr!("ダウンロードを開始しました: {}", "Download started: {}", "بدأ التنزيل: {}", "Elŝuto komenciĝis: {}", t.title));
                        worker::spawn_download(t, with(|s| s.post.clone()));
                    }
                    3 => {
                        g.set_info_title(t.title.as_str().into());
                        g.set_info_artist(t.artist.as_str().into());
                        g.set_info_album(t.album.as_str().into());
                        g.set_info_duration(t.duration.as_str().into());
                        g.set_info_url(format!("https://music.youtube.com/watch?v={}", t.video_id).into());
                        g.set_info_open(true);
                    }
                    4 => open_add_picker(&ui, &t),
                    5 => go_to_artist(&ui, &t),
                    6 if list == LIST_QUEUE as i32 => {
                        if let Some(i) = uid.and_then(|u| with(|s| s.q.index_of(u))) {
                            queue_remove(&ui, i);
                        }
                    }
                    6 if list == LIST_TRACKS as i32 => playlist_remove(&ui, &t),
                    _ => {}
                }
            }
            1 => {
                let mut tracks = with(|s| s.page_tracks.clone());
                if tracks.is_empty() && action <= 2 {
                    if g.get_tracks_loading() {
                        show_toast(&ui, tr!("読み込み中です", "Still loading", "جارٍ التحميل", "Ankoraŭ ŝarĝiĝas"));
                    }
                    return;
                }
                match action {
                    0 => enqueue(&ui, tracks, true),
                    1 => enqueue(&ui, tracks, false),
                    2 => {
                        with(|s| shuffle(s, &mut tracks));
                        enqueue(&ui, tracks, false);
                    }
                    // Reorder by dragging: always in YouTube Music's order.
                    3 => {
                        set_page_sort(&ui, 0);
                        g.set_pl_reorder(true);
                    }
                    4 => g.set_confirm_delete_pl(true),
                    _ => {}
                }
            }
            2 => match action {
                0 => {
                    g.set_status("".into());
                    g.set_adding_account(true);
                }
                1 => g.invoke_go(5),
                _ => g.invoke_go(4),
            },
            3 => set_device(&ui, action as usize),
            4 => set_sleep(&ui, action.max(0) as usize, true),
            5 => {
                if let Some(a) = with(|s| s.artist_choices.get(action.max(0) as usize).cloned()) {
                    open_artist(&ui, &a);
                }
            }
            _ => {}
        }
    });

    let w = ui.as_weak();
    g.on_set_pl_sort(move |i| set_page_sort(&w.unwrap(), i));
    let w = ui.as_weak();
    g.on_pl_move(move |from, to| playlist_move(&w.unwrap(), from.max(0) as usize, to.max(0) as usize));
    let w = ui.as_weak();
    g.on_picker_pick(move |i| picker_pick(&w.unwrap(), i));
    let w = ui.as_weak();
    g.on_new_playlist(move || {
        with(|s| s.add_vid.clear());
        w.unwrap().global::<AppState>().set_name_dialog_open(true);
    });
    let w = ui.as_weak();
    g.on_create_playlist(move |title| {
        let title = title.trim().to_string();
        w.unwrap().global::<AppState>().set_name_dialog_open(false);
        if title.is_empty() {
            return;
        }
        with(|s| {
            let vid = std::mem::take(&mut s.add_vid);
            let video_ids: Vec<String> = if vid.is_empty() { Vec::new() } else { vec![vid] };
            let open = video_ids.is_empty();
            let _ = s.api.send(ApiCmd::PlaylistCreate { title, video_ids, open });
        });
    });
    g.on_delete_playlist(move || {
        with(|s| {
            let browse_id = s.page_info.id.clone();
            let _ = s.api.send(ApiCmd::PlaylistDelete { browse_id });
        });
    });

    let w = ui.as_weak();
    g.on_toggle_pause(move || {
        let (stopped, now) = with(|s| (s.idle && s.entries.is_empty() && s.waiting.is_none(), s.q.now));
        match now {
            Some(n) if stopped => jump(&w.unwrap(), n),
            _ => mpv_cmd(&["cycle", "pause"]),
        }
    });

    let w = ui.as_weak();
    g.on_next(move || play_next(&w.unwrap()));

    let w = ui.as_weak();
    g.on_prev(move || {
        let (now, t) = with(|s| (s.q.now, s.position));
        match now {
            Some(n) if t <= 3.0 && n > 0 => jump(&w.unwrap(), n - 1),
            _ => mpv_cmd(&["seek", "0", "absolute"]),
        }
    });

    g.on_seek(move |sec| mpv_cmd(&["seek", &format!("{sec:.2}"), "absolute"]));

    let w = ui.as_weak();
    g.on_set_volume(move |v| {
        let v = v.clamp(0.0, 100.0);
        w.unwrap().global::<AppState>().set_volume(v);
        with(|s| {
            s.saved.settings.volume = v;
            if let Some(m) = &s.mpv {
                let _ = m.set_property_f64("volume", v as f64);
            }
        });
        schedule_save();
    });

    g.on_visible_range(move |list, first, last| {
        let Ok(list) = usize::try_from(list) else { return };
        if list >= LISTS {
            return;
        }
        with(|s| {
            let first = first.max(0) as usize;
            let last = (last.max(0) as usize).max(first);
            s.lists[list].visible = (first, last);
            s.thumbs.set_visible(list, first, last);
            request_visible_thumbs(s, list);
        });
    });

    let w = ui.as_weak();
    g.on_queue_move(move |from, to| queue_move(&w.unwrap(), from.max(0) as usize, to.max(0) as usize));
    let w = ui.as_weak();
    g.on_queue_remove(move |i| queue_remove(&w.unwrap(), i.max(0) as usize));
    let w = ui.as_weak();
    g.on_queue_shuffle(move || queue_shuffle(&w.unwrap()));
    let w = ui.as_weak();
    g.on_queue_clear(move || queue_clear(&w.unwrap()));
    let w = ui.as_weak();
    g.on_queue_dedupe(move || queue_dedupe(&w.unwrap()));
    let w = ui.as_weak();
    g.on_want_details(move || refresh_details(&w.unwrap()));
    let w = ui.as_weak();
    g.on_set_sidebar_open(move |open| {
        w.unwrap().global::<AppState>().set_sidebar_open(open);
        with(|s| s.saved.settings.sidebar_open = open);
        schedule_save();
    });

    let w = ui.as_weak();
    g.on_set_repeat_one(move |on| {
        w.unwrap().global::<AppState>().set_repeat_one(on);
        with(|s| {
            s.saved.settings.repeat_one = on;
            let _ = apply_audio(s);
        });
        schedule_save();
    });

    let w = ui.as_weak();
    g.on_set_end_action(move |a| {
        let ui = w.unwrap();
        ui.global::<AppState>().set_end_action(a);
        with(|s| {
            s.saved.settings.end_action = a.clamp(0, 2);
            s.radio_seed = None;
            sync_next(s);
            maybe_autoplay(s);
        });
        schedule_save();
    });

    let w = ui.as_weak();
    g.on_want_lyrics(move || {
        let ui = w.unwrap();
        let g = ui.global::<AppState>();
        let vid = g.get_now_vid().to_string();
        if vid.is_empty() {
            return;
        }
        match with(|s| s.lyrics.get(&vid).cloned()) {
            Some(l) => show_lyrics(&ui, l.as_ref()),
            None => {
                show_lyrics(&ui, None);
                g.set_lyrics_loading(true);
                with(|s| {
                    let Some(t) = current_track(s).filter(|t| t.video_id == vid).cloned() else { return };
                    if s.lyrics_req.insert(vid.clone()) {
                        lyrics::spawn(song_ref(&t), enabled_ids(&s.saved.settings.lyric_sources), s.saved.settings.prefer_synced, s.post.clone());
                    }
                });
            }
        }
    });

    let w = ui.as_weak();
    g.on_want_comments(move || {
        let ui = w.unwrap();
        let g = ui.global::<AppState>();
        let vid = g.get_now_vid().to_string();
        if vid.is_empty() {
            return;
        }
        match with(|s| s.comments.get(&vid).cloned()) {
            Some(r) => show_comments(&ui, &r),
            None => {
                g.set_comments(ModelRc::default());
                g.set_comments_error("".into());
                g.set_comments_loading(true);
                with(|s| {
                    if s.comments_req.insert(vid.clone()) {
                        worker::spawn_comments(vid, s.post.clone());
                    }
                });
            }
        }
    });

    let w = ui.as_weak();
    g.on_settings_changed(move || {
        let ui = w.unwrap();
        let had = ui.global::<AppState>().get_prefer_synced() != with(|s| s.saved.settings.prefer_synced);
        read_settings(&ui);
        if had {
            ui.global::<AppState>().invoke_want_lyrics();
        }
    });

    let w = ui.as_weak();
    g.on_set_eq(move |i, v| {
        let ui = w.unwrap();
        let g = ui.global::<AppState>();
        let eq = g.get_eq();
        if let Ok(i) = usize::try_from(i) {
            if i < eq.row_count() {
                eq.set_row_data(i, v.round());
            }
        }
        read_settings(&ui);
    });

    let w = ui.as_weak();
    g.on_eq_reset(move || {
        let ui = w.unwrap();
        ui.global::<AppState>().set_eq(ModelRc::from(Rc::new(VecModel::from(vec![0.0f32; EQ_BANDS.len()]))));
        read_settings(&ui);
    });

    let w = ui.as_weak();
    g.on_refresh_devices(move || {
        // Called when the settings page opens: also pick up newly installed add-ons.
        let ui = w.unwrap();
        refresh_devices(&ui);
        push_sources(&ui);
    });
    let w = ui.as_weak();
    g.on_set_device(move |i| set_device(&w.unwrap(), i.max(0) as usize));
    g.on_navigated(|from, to| with(|s| nav_push(s, from, to)));
    let w = ui.as_weak();
    g.on_lyrics_seek(move |t| w.unwrap().global::<AppState>().invoke_seek(t));
    let w = ui.as_weak();
    g.on_source_move(move |kind, i, delta| {
        with(|s| {
            let st = &mut s.saved.settings;
            let list = if kind == 0 { &mut st.stream_sources } else { &mut st.lyric_sources };
            let j = i + delta;
            if i >= 0 && j >= 0 && (i as usize) < list.len() && (j as usize) < list.len() {
                list.swap(i as usize, j as usize);
            }
        });
        sources_changed(&w.unwrap(), kind);
    });
    let w = ui.as_weak();
    g.on_source_toggle(move |kind, i, on| {
        with(|s| {
            let st = &mut s.saved.settings;
            let list = if kind == 0 { &mut st.stream_sources } else { &mut st.lyric_sources };
            if let Some(p) = list.get_mut(i.max(0) as usize) {
                p.enabled = on;
            }
        });
        sources_changed(&w.unwrap(), kind);
    });
    let w = ui.as_weak();
    g.on_set_play_as_is(move |on| {
        let ui = w.unwrap();
        with(|s| {
            s.saved.settings.play_as_is = on;
            // The prefetched next song may be the other version: load it again.
            if let Some(m) = s.mpv.clone() {
                while s.entries.len() > 1 {
                    let _ = m.command(&["playlist-remove", "1"]);
                    s.entries.pop();
                }
            }
        });
        sources_changed(&ui, 0);
        with(sync_next);
    });
    let w = ui.as_weak();
    g.on_open_addons_folder(move || {
        let dir = addons::addons_dir();
        let _ = std::fs::create_dir_all(&dir);
        let r = open_url(&dir.to_string_lossy());
        if r.is_err() {
            show_toast(&w.unwrap(), tr!("フォルダ: {}", "Folder: {}", "المجلد: {}", "Dosierujo: {}", dir.display()));
        }
    });
    let w = ui.as_weak();
    g.on_go_back(move || nav_back(&w.unwrap()));
    let w = ui.as_weak();
    g.on_open_update(move || {
        let url = UPDATE_URL.with(|u| u.borrow().clone());
        if url.is_empty() {
            return;
        }
        if open_url(&url).is_err() {
            show_toast(&w.unwrap(), tr!("ブラウザで開いてください: {url}", "Please open it in a browser: {url}", "يُرجى فتحه في متصفح: {url}", "Bonvolu malfermi ĝin en retumilo: {url}"));
        }
    });
    let w = ui.as_weak();
    g.on_open_about_link(move |which| {
        let repo = env!("CARGO_PKG_REPOSITORY");
        let url = if which == 1 { format!("{repo}/blob/main/THIRD-PARTY-NOTICES.md") } else { repo.to_string() };
        if open_url(&url).is_err() {
            show_toast(&w.unwrap(), tr!("ブラウザで開いてください: {url}", "Please open it in a browser: {url}", "يُرجى فتحه في متصفح: {url}", "Bonvolu malfermi ĝin en retumilo: {url}"));
        }
    });
    let w = ui.as_weak();
    g.on_dismiss_update(move || {
        let ui = w.unwrap();
        let g = ui.global::<AppState>();
        g.set_update_shown(false);
        let v = g.get_update_version().to_string();
        with(|s| s.saved.settings.dismissed_update = v);
        schedule_save();
    });
    let w = ui.as_weak();
    g.on_set_accent(move |i| {
        let Some(h) = store::ACCENTS.get(i.max(0) as usize) else { return };
        with(|s| s.saved.settings.accent = h.to_string());
        apply_theme(&w.unwrap());
        schedule_save();
    });
    let w = ui.as_weak();
    g.on_set_seek(move |i| {
        let v = match i {
            0 => String::new(),
            1 => "text".to_string(),
            _ => match store::ACCENTS.get((i - 2).max(0) as usize) {
                Some(h) => h.to_string(),
                None => return,
            },
        };
        with(|s| s.saved.settings.seek = v);
        apply_theme(&w.unwrap());
        schedule_save();
    });

    if let Some(e) = mpv_error {
        let w = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(500), move || {
            if let Some(ui) = w.upgrade() {
                show_toast(&ui, tr!("{e}（再生は無効です）", "{e} (playback is disabled)", "{e} (التشغيل معطَّل)", "{e} (ludado malŝaltita)"));
            }
        });
    }

    let w = ui.as_weak();
    g.on_toggle_pip(move || toggle_pip(&w.unwrap()));

    #[cfg(any(windows, target_os = "macos"))]
    let make_tray = {
        let w = ui.as_weak();
        move || {
        let w = w.clone();
        let t = tray::Tray::new(move |cmd| {
            let _ = w.upgrade_in_event_loop(move |ui| {
                let g = ui.global::<AppState>();
                match cmd {
                    tray::TrayCmd::Show => show_main(&ui),
                    tray::TrayCmd::TogglePause => g.invoke_toggle_pause(),
                    tray::TrayCmd::Next => g.invoke_next(),
                    tray::TrayCmd::Prev => g.invoke_prev(),
                    tray::TrayCmd::Pip => toggle_pip(&ui),
                    tray::TrayCmd::Quit => {
                        let _ = slint::quit_event_loop();
                    }
                }
            });
        });
        TRAY.with(|x| *x.borrow_mut() = t);
        }
    };
    #[cfg(windows)]
    make_tray();
    // On macOS the menu bar item can only be created once the application is running.
    #[cfg(target_os = "macos")]
    slint::Timer::single_shot(Duration::ZERO, make_tray);

    // The close button hides the window into the tray (Windows) / menu bar (macOS) or quits.
    ui.window().on_close_requested(move || {
        quit_unless_to_tray();
        slint::CloseRequestResponse::HideWindow
    });
    // Command+W closes the window like the close button. The key goes to the winit window
    // directly, as no Slint element may have the focus.
    #[cfg(target_os = "macos")]
    {
        use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
        let mut command = false;
        ui.window().on_winit_window_event(move |win, ev| match ev {
            winit::event::WindowEvent::ModifiersChanged(m) => {
                command = m.state().super_key();
                EventResult::Propagate
            }
            winit::event::WindowEvent::KeyboardInput { event, .. }
                if command
                    && event.state == winit::event::ElementState::Pressed
                    && !event.repeat
                    && matches!(&event.logical_key, winit::keyboard::Key::Character(c) if c.eq_ignore_ascii_case("w")) =>
            {
                quit_unless_to_tray();
                let _ = win.hide();
                EventResult::PreventDefault
            }
            _ => EventResult::Propagate,
        });
    }

    let sync_timer = slint::Timer::default();
    let w = ui.as_weak();
    sync_timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        if let Some(ui) = w.upgrade() {
            sync_outputs(&ui);
        }
    });
    // Follow the OS switching between light and dark (a registry read, so cheap; on Linux
    // only when the settings change, as it means starting gsettings).
    #[cfg(any(windows, target_os = "macos"))]
    let theme_timer = {
        let t = slint::Timer::default();
        let w = ui.as_weak();
        t.start(slint::TimerMode::Repeated, Duration::from_secs(3), move || {
            let Some(ui) = w.upgrade() else { return };
            if with(|s| s.saved.settings.theme) == 0 {
                let before = cached_system_dark(false);
                if cached_system_dark(true) != before {
                    apply_theme(&ui);
                }
            }
        });
        t
    };

    send(ApiCmd::Init);
    ui.show().expect("failed to show window");
    // Signing out, shutting down or an installer: save and quit instead of hiding in the tray.
    // The native window appears shortly after the event loop starts.
    #[cfg(windows)]
    let end_timer = {
        let t = Rc::new(slint::Timer::default());
        let me = Rc::downgrade(&t);
        let w = ui.as_weak();
        let mut tries = 0;
        t.start(slint::TimerMode::Repeated, Duration::from_millis(200), move || {
            tries += 1;
            let Some(ui) = w.upgrade() else { return };
            let done = endsession::install(ui.window(), || {
                remember_pip();
                with(|s| s.saved.save());
                let _ = slint::quit_event_loop();
            });
            if done || tries >= 50 {
                if let Some(t) = me.upgrade() {
                    t.stop();
                }
            }
        });
        t
    };
    check_for_update(&ui);
    slint::run_event_loop_until_quit().expect("event loop failed");
    drop(sync_timer);
    #[cfg(any(windows, target_os = "macos"))]
    drop(theme_timer);
    #[cfg(windows)]
    drop(end_timer);
    // Save first: nothing below may be allowed to lose the settings.
    remember_pip();
    with(|s| s.saved.save());
    // Shutting down must never hang (Discord IPC, mpv, worker threads blocked on the network):
    // whatever is still running after a moment is cut off.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(0);
    });
    let _ = ui.hide();
    #[cfg(any(windows, target_os = "macos"))]
    TRAY.with(|t| *t.borrow_mut() = None);
    with(|s| {
        s.pip = None;
        s.presence.update(None);
    });
    // Shut mpv down cleanly.
    if let Some(m) = &mpv {
        let _ = m.command(&["quit"]);
    }
    if let Some(t) = mpv_thread {
        let _ = t.join();
    }
    // Background threads (resolver, downloads, yt-dlp children waits) must not keep the
    // process alive.
    std::process::exit(0);
}
