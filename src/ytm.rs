//! Minimal YouTube Music InnerTube client (WEB_REMIX) using cookie authentication.

use crate::auth::{now_secs, CookieJar};
use serde_json::{json, Value};
use std::time::Duration;

const BASE: &str = "https://music.youtube.com/youtubei/v1/";
const ORIGIN: &str = "https://music.youtube.com";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0";
/// "Songs" filter for search (same value ytmusicapi uses).
const SEARCH_SONGS: &str = "EgWKAQIIAWoMEA4QChADEAQQCRAF";
/// "Videos" filter for search.
const SEARCH_VIDEOS: &str = "EgWKAQIQAWoMEA4QChADEAQQCRAF";

/// Lowercase, without spaces, punctuation and bracketed suffixes like "(Official Video)".
pub fn normalize(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in s.chars() {
        match c {
            '(' | '（' | '[' | '［' | '【' => depth += 1,
            ')' | '）' | ']' | '］' | '】' => depth = (depth - 1).max(0),
            _ if depth > 0 => {}
            c if c.is_alphanumeric() => out.extend(c.to_lowercase()),
            _ => {}
        }
    }
    out
}

/// Words that mark a different recording of a song (instrumental, live, remix, …).
const VERSION_MARKS: &[&str] = &[
    "instrumental", "inst", "off vocal", "offvocal", "karaoke", "acoustic", "unplugged", "remix", "live", "cover",
    "sped up", "speed up", "slowed", "nightcore", "ver", "version", "tv size", "acapella", "a cappella", "8bit", "first take",
    "インスト", "オフボーカル", "カラオケ", "アコースティック", "弾き語り", "リミックス", "ライブ", "カバー",
];

/// The version marks found in `s`. ASCII marks only count as whole words ("live" is not
/// found in "olive").
fn version_marks(s: &str) -> Vec<&'static str> {
    let s = s.to_lowercase();
    VERSION_MARKS
        .iter()
        .copied()
        .filter(|m| {
            if !m.is_ascii() {
                return s.contains(m);
            }
            s.match_indices(m).any(|(i, _)| {
                let before = s[..i].chars().next_back();
                let after = s[i + m.len()..].chars().next();
                let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
                !word(before) && !word(after)
            })
        })
        .collect()
}

/// Words in a video title that describe the upload rather than the song.
const UPLOAD_WORDS: &[&str] = &[
    "official", "music video", "musicvideo", "mv", "pv", "lyric", "lyrics", "video", "audio", "visualizer", "4k", "hd",
    "歌詞", "公式", "ミュージックビデオ", "ミュージック・ビデオ", "リリックビデオ",
];

/// Separators between an artist name and a song title ("Artist - Song", "Song / Artist").
const TITLE_SEPARATORS: &[char] = &['-', '–', '—', '/', '／', '|', '｜', ':', '：', '~', '～'];

/// `word` in `lower` (already lowercase); ASCII words only as whole words.
fn has_word(lower: &str, word: &str) -> bool {
    if !word.is_ascii() {
        return lower.contains(word);
    }
    lower.match_indices(word).any(|(i, _)| {
        let before = lower[..i].chars().next_back();
        let after = lower[i + word.len()..].chars().next();
        let w = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
        !w(before) && !w(after)
    })
}

/// `s` without the case-insensitive prefix `p`.
fn strip_prefix_ci<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    let mut chars = s.char_indices();
    for pc in p.chars() {
        let (_, sc) = chars.next()?;
        if !sc.to_lowercase().eq(pc.to_lowercase()) {
            return None;
        }
    }
    Some(chars.next().map_or("", |(i, _)| &s[i..]))
}

/// The song title in a video title: "YOASOBI「アイドル」Official Music Video" → "アイドル",
/// "Artist - Song (Official Video)" → "Song". Plain song titles come back unchanged.
pub fn song_title(title: &str, artist: &str) -> String {
    let main_artist = artist.split(['、', ',', '&']).next().unwrap_or(artist).trim();
    // 1. Bracketed notes about the upload: (Official Video), 【MV】, [Lyric Video] …
    let mut s = String::new();
    let mut rest = title;
    while let Some(i) = rest.find(['(', '（', '[', '［', '【']) {
        let open = rest[i..].chars().next().unwrap();
        let close = match open {
            '(' => ')',
            '（' => '）',
            '[' => ']',
            '［' => '］',
            _ => '】',
        };
        let after = &rest[i + open.len_utf8()..];
        let Some(j) = after.find(close) else { break };
        let inner = after[..j].to_lowercase();
        s.push_str(&rest[..i]);
        if !UPLOAD_WORDS.iter().any(|w| has_word(&inner, w)) {
            s.push_str(&rest[i..i + open.len_utf8() + j + close.len_utf8()]);
        }
        rest = &after[j + close.len_utf8()..];
    }
    s.push_str(rest);
    // 2. Trailing notes without brackets: "… Official Music Video", "… -MV-".
    const ENDINGS: &[&str] = &["official music video", "official video", "official audio", "music video", "lyric video", "official mv", "mv", "pv"];
    loop {
        // Separators are only dropped when they wrap a note: "Song -MV-" but not "Re:Re:".
        let bare = s.trim_end_matches(|c: char| c.is_whitespace() || TITLE_SEPARATORS.contains(&c));
        let trimmed = if ENDINGS.iter().any(|e| bare.to_lowercase().ends_with(e)) { bare.to_string() } else { s.trim_end().to_string() };
        let lower = trimmed.to_lowercase();
        let cut = ENDINGS.iter().find_map(|e| {
            let start = lower.strip_suffix(e).map(str::len)?;
            let ok = lower[..start].chars().next_back().is_none_or(|c| !c.is_ascii_alphanumeric());
            // Same byte offsets: the endings are ASCII and lowercasing kept the rest's length.
            (ok && lower.len() == trimmed.len()).then_some(start)
        });
        match cut {
            Some(start) if start > 0 => {
                s = trimmed[..start].trim_end_matches(|c: char| c.is_whitespace() || TITLE_SEPARATORS.contains(&c)).to_string()
            }
            _ => {
                s = trimmed;
                break;
            }
        }
    }
    // 3. "Artist「Song」": the quoted part when the rest names the artist.
    for (open, close) in [('「', '」'), ('『', '』')] {
        if let (Some(i), Some(j)) = (s.find(open), s.rfind(close)) {
            if i < j && !main_artist.is_empty() {
                let inner = s[i + open.len_utf8()..j].trim();
                let outside = format!("{}{}", &s[..i], &s[j + close.len_utf8()..]);
                if !inner.is_empty() && normalize(&outside).contains(&normalize(main_artist)) {
                    s = inner.to_string();
                    break;
                }
            }
        }
    }
    // 4. "Artist - Song" / "Song / Artist".
    if !main_artist.is_empty() {
        if let Some(r) = strip_prefix_ci(&s, main_artist) {
            let t = r.trim_start();
            if t.starts_with(TITLE_SEPARATORS) {
                let t = t.trim_start_matches(|c: char| c.is_whitespace() || TITLE_SEPARATORS.contains(&c));
                if !t.is_empty() {
                    s = t.to_string();
                }
            }
        }
        if let Some(i) = s.rfind(TITLE_SEPARATORS) {
            let (head, tail) = (s[..i].trim(), s[i..].trim_start_matches(TITLE_SEPARATORS).trim());
            if !head.is_empty() && normalize(tail) == normalize(main_artist) {
                s = head.to_string();
            }
        }
    }
    let s = s.trim();
    if s.is_empty() {
        title.trim().to_string()
    } else {
        s.to_string()
    }
}

/// "3:05" / "1:02:03" → seconds (0 when unknown).
fn parse_duration(s: &str) -> f64 {
    let mut total = 0.0;
    for part in s.trim().split(':') {
        match part.parse::<f64>() {
            Ok(n) => total = total * 60.0 + n,
            Err(_) => return 0.0,
        }
    }
    total
}

/// Picks the search result that is the same recording as `title` / `artist`: other
/// versions (instrumental, live, …) and results of a clearly different length are left
/// out, and exact matches win over partial ones.
fn best_version(list: &[Track], title: &str, artist: &str, duration: f64, want_audio: bool) -> Option<String> {
    let (nt, na) = (normalize(title), normalize(artist.split(['、', ',', '&']).next().unwrap_or(artist)));
    if nt.is_empty() {
        return None;
    }
    let own_marks = version_marks(title);
    let mut best: Option<(i32, &Track)> = None;
    for t in list.iter().take(8) {
        let (tt, ta) = (normalize(&t.title), normalize(&t.artist));
        let title_ok = tt.contains(&nt) || (!tt.is_empty() && nt.contains(&tt));
        let artist_ok = na.is_empty() || ta.contains(&na) || (!ta.is_empty() && na.contains(&ta)) || tt.contains(&na);
        if !title_ok || !artist_ok {
            continue;
        }
        if version_marks(&t.title).iter().any(|m| !own_marks.contains(m)) {
            continue; // e.g. "ハルカ (Acoustic Instrumental)" for "ハルカ"
        }
        let mut score = 0;
        if tt == nt {
            score += 3;
        }
        if !ta.is_empty() && ta == na {
            score += 2;
        }
        let d = parse_duration(&t.duration);
        if duration > 0.0 && d > 0.0 {
            // A music video is often longer than the song (intro, outro), rarely shorter.
            let (video, audio) = if want_audio { (duration, d) } else { (d, duration) };
            let extra = video - audio;
            if extra < -20.0 || extra > (audio * 0.4).max(90.0) {
                continue;
            }
            score += if extra.abs() <= 5.0 { 3 } else if extra.abs() <= 20.0 { 1 } else { 0 };
        }
        if best.is_none_or(|(s, _)| score > s) {
            best = Some((score, t));
        }
    }
    best.map(|(_, t)| t.video_id.clone())
}

#[derive(Clone, Debug, Default)]
pub struct Thumb {
    pub url: String,
    pub width: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Playlist {
    pub browse_id: String,
    pub title: String,
    pub subtitle: String,
    pub thumbs: Vec<Thumb>,
}

#[derive(Clone, Debug, Default)]
pub struct Track {
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: String,
    pub thumbs: Vec<Thumb>,
    /// Some(true) = song (official audio track), Some(false) = video (MV / upload), None = unknown.
    pub audio: Option<bool>,
    /// Entry id inside a playlist (`playlistSetVideoId`), needed to move / remove it.
    pub set_id: String,
    /// The artists that have a page: (name, channel id "UC…").
    pub artists: Vec<(String, String)>,
}

/// A playlist, album or artist page.
#[derive(Clone, Debug, Default)]
pub struct PlaylistPage {
    pub title: String,
    pub subtitle: String,
    pub thumbs: Vec<Thumb>,
    pub tracks: Vec<Track>,
    /// The user's own playlist: songs can be added, removed and moved, the playlist deleted.
    pub editable: bool,
    /// Artist pages: heading of the songs ("人気曲"), empty when the artist has none.
    pub songs_title: String,
    /// Artist pages: albums, singles, videos, playlists, similar artists, …
    pub shelves: Vec<HomeShelf>,
}

/// One action of [`Client::edit_playlist`].
#[derive(Clone, Debug)]
pub enum PlaylistEdit {
    Add { video_id: String },
    Remove { video_id: String, set_id: String },
    /// Moves the entry before `before` (another entry's set id), or to the end when empty.
    Move { set_id: String, before: String },
}

#[derive(Clone, Debug)]
pub enum HomeTarget {
    /// Playlist / album / artist page (browseId).
    Browse(String),
    Song(Track),
}

#[derive(Clone, Debug)]
pub struct HomeItem {
    pub title: String,
    pub subtitle: String,
    pub thumbs: Vec<Thumb>,
    pub target: HomeTarget,
}

#[derive(Clone, Debug, Default)]
pub struct HomeShelf {
    pub title: String,
    pub items: Vec<HomeItem>,
    /// (browse id, params) of the page with everything, when the shelf shows only a part.
    pub more: Option<(String, String)>,
    /// `items` is everything (loaded from `more`).
    pub all: bool,
}

impl HomeShelf {
    /// Adds the items of the `more` page. That page can lack some of the shown items (EPs) or
    /// even be empty, so nothing shown is dropped.
    pub fn add_all(&mut self, items: Vec<HomeItem>) {
        for item in items {
            if !self.items.iter().any(|i| i.target.id() == item.target.id()) {
                self.items.push(item);
            }
        }
        self.all = true;
    }
}

impl HomeTarget {
    fn id(&self) -> &str {
        match self {
            HomeTarget::Browse(id) => id,
            HomeTarget::Song(t) => &t.video_id,
        }
    }
}

pub struct Client {
    agent: ureq::Agent,
    cookie: String,
    sapisid: String,
}

/// Why a request failed.
#[derive(Debug)]
pub enum ApiError {
    /// YouTube answered that the cookies are not logged in (any more).
    LoggedOut(String),
    /// Everything else (no network, server trouble, …): says nothing about the login.
    Other(String),
}

impl From<ApiError> for String {
    fn from(e: ApiError) -> String {
        match e {
            ApiError::LoggedOut(m) | ApiError::Other(m) => m,
        }
    }
}

enum Cont {
    /// Legacy `nextContinuationData` – sent as query parameters.
    Next(String),
    /// `continuationCommand` – sent in the request body.
    Command(String),
}

impl Client {
    pub fn new(jar: &CookieJar) -> Result<Self, String> {
        let sapisid = jar.sapisid().ok_or(
            tr!("Cookie に SAPISID（__Secure-3PAPISID）がありません。music.youtube.com にログインした状態のブラウザから取得してください。", "The cookie has no SAPISID (__Secure-3PAPISID). Copy it from a browser that is logged in to music.youtube.com.", "لا يحتوي ملف تعريف الارتباط على SAPISID (__Secure-3PAPISID). انسخه من متصفح مسجَّل الدخول إلى music.youtube.com.", "La kuketo ne havas SAPISID (__Secure-3PAPISID). Kopiu ĝin el retumilo ensalutinta al music.youtube.com."),
        )?;
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(UA)
            .build();
        Ok(Client { agent, cookie: jar.header(), sapisid })
    }

    /// Client without login (public search / playlists only). Used by tests and demo mode.
    pub fn anonymous() -> Self {
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).user_agent(UA).build();
        Client { agent, cookie: String::new(), sapisid: String::new() }
    }

    fn post(&self, endpoint: &str, body: Value, extra_query: &str) -> Result<Value, String> {
        Ok(self.request(endpoint, body, extra_query)?)
    }

    fn request(&self, endpoint: &str, mut body: Value, extra_query: &str) -> Result<Value, ApiError> {
        body["context"] = context();
        let url = format!("{BASE}{endpoint}?alt=json&prettyPrint=false{extra_query}");
        let mut req = self
            .agent
            .post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "*/*")
            .set("Accept-Language", crate::i18n::accept_language())
            .set("Origin", ORIGIN)
            .set("X-Origin", ORIGIN)
            .set("Referer", "https://music.youtube.com/");
        if !self.sapisid.is_empty() {
            req = req
                .set("X-Goog-AuthUser", "0")
                .set("Cookie", &self.cookie)
                .set("Authorization", &auth_header(&self.sapisid));
        }
        let res = req.send_json(body);
        match res {
            Ok(r) => r.into_json::<Value>().map_err(|e| ApiError::Other(tr!("応答を解析できません: {e}", "Could not parse the response: {e}", "تعذّر تحليل الاستجابة: {e}", "Ne eblas analizi la respondon: {e}"))),
            Err(ureq::Error::Status(401 | 403, _)) => {
                Err(ApiError::LoggedOut(tr!("認証に失敗しました。Cookie が無効か期限切れです。再ログインしてください。", "Authentication failed. The cookie is invalid or expired; please log in again.", "فشلت المصادقة. ملف تعريف الارتباط غير صالح أو منتهي الصلاحية؛ يُرجى تسجيل الدخول مجددًا.", "Aŭtentigo malsukcesis. La kuketo estas nevalida aŭ eksvalidiĝis; bonvolu ensaluti denove.").into()))
            }
            Err(ureq::Error::Status(code, r)) => {
                let body: String = r.into_string().unwrap_or_default().chars().take(160).collect();
                Err(ApiError::Other(format!("HTTP {code}: {body}")))
            }
            Err(e) => Err(ApiError::Other(tr!("通信エラー: {e}", "Network error: {e}", "خطأ في الشبكة: {e}", "Reta eraro: {e}"))),
        }
    }

    /// Returns the account display name and photo URL; fails when the cookies are not logged in.
    pub fn account_info(&self) -> Result<(String, String), ApiError> {
        let v = self.request("account/account_menu", json!({}), "")?;
        let hdr = find_key(&v, "activeAccountHeaderRenderer")
            .ok_or_else(|| ApiError::LoggedOut(tr!("ログインできませんでした（Cookie が無効か期限切れです）。", "Could not log in (the cookie is invalid or expired).", "تعذّر تسجيل الدخول (ملف تعريف الارتباط غير صالح أو منتهي الصلاحية).", "Ne eblis ensaluti (la kuketo estas nevalida aŭ eksvalidiĝis).").into()))?;
        let name = runs_text(&hdr["accountName"]);
        let photo = hdr["accountPhoto"]["thumbnails"]
            .as_array()
            .and_then(|a| a.last())
            .and_then(|t| t["url"].as_str())
            .unwrap_or_default()
            .to_string();
        Ok((if name.is_empty() { "YouTube Music".into() } else { name }, photo))
    }

    pub fn library_playlists(&self) -> Result<Vec<Playlist>, String> {
        let mut v = self.post("browse", json!({ "browseId": "FEmusic_liked_playlists" }), "")?;
        let mut out: Vec<Playlist> = Vec::new();
        for _ in 0..20 {
            let before = out.len();
            let mut nodes = Vec::new();
            collect_key(&v, "musicTwoRowItemRenderer", &mut nodes);
            for n in nodes {
                if let Some(p) = parse_playlist(n) {
                    if !out.iter().any(|o| o.browse_id == p.browse_id) {
                        out.push(p);
                    }
                }
            }
            if out.len() == before && before > 0 {
                break;
            }
            v = match self.next_page(&v)? {
                Some(next) => next,
                None => break,
            };
        }
        if !out.iter().any(|p| p.browse_id == "VLLM") {
            out.insert(
                0,
                Playlist {
                    browse_id: "VLLM".into(),
                    title: tr!("高く評価した曲", "Liked songs", "الأغاني التي أعجبتني", "Ŝatataj kantoj").into(),
                    subtitle: tr!("自動プレイリスト", "Auto playlist", "قائمة تشغيل تلقائية", "Aŭtomata ludlisto").into(),
                    thumbs: vec![],
                },
            );
        }
        Ok(out)
    }

    /// Artist or channel page (`UC…`): all songs of the artist, or the videos shown on the
    /// page of a channel without songs.
    fn artist(&self, channel_id: &str) -> Result<PlaylistPage, String> {
        let v = self.post("browse", json!({ "browseId": channel_id }), "")?;
        let (mut page, all_songs) = parse_artist(&v);
        // The page itself lists only the top five songs.
        if let Some(full) = all_songs.and_then(|id| self.playlist(&id).ok()) {
            if full.tracks.len() >= page.tracks.len() {
                page.tracks = full.tracks;
            }
        }
        Ok(page)
    }

    /// All items of a shelf whose page shows only some of them (an artist's albums / singles).
    pub fn shelf_items(&self, (id, params): &(String, String)) -> Result<Vec<HomeItem>, String> {
        let mut body = json!({ "browseId": id });
        if !params.is_empty() {
            body["params"] = json!(params);
        }
        let mut v = self.post("browse", body, "")?;
        let mut out: Vec<HomeItem> = Vec::new();
        for _ in 0..20 {
            let mut nodes = Vec::new();
            collect_key(&v, "musicTwoRowItemRenderer", &mut nodes);
            let before = out.len();
            out.extend(nodes.into_iter().filter_map(parse_card));
            if out.len() == before {
                break;
            }
            v = match self.next_page(&v)? {
                Some(next) => next,
                None => break,
            };
        }
        Ok(out)
    }

    /// The artists of a song whose list entry did not link to them.
    pub fn artists_of(&self, video_id: &str) -> Result<Vec<(String, String)>, String> {
        let v = self.post("next", json!({ "videoId": video_id, "isAudioOnly": true }), "")?;
        let mut nodes = Vec::new();
        collect_key(&v, "playlistPanelVideoRenderer", &mut nodes);
        let entry = nodes.iter().find(|n| n["videoId"] == video_id);
        Ok(entry.map(|n| artist_links(&n["longBylineText"])).unwrap_or_default())
    }

    /// Playlist (`VL…`), album (`MPREb_…`) or artist (`UC…`) page with all tracks.
    pub fn playlist(&self, browse_id: &str) -> Result<PlaylistPage, String> {
        if browse_id.starts_with("UC") {
            return self.artist(browse_id);
        }
        let first = self.post("browse", json!({ "browseId": browse_id }), "")?;
        let mut page = PlaylistPage::default();
        page.editable = find_key(&first, "musicEditablePlaylistDetailHeaderRenderer").is_some();
        let hdr = find_key(&first, "musicResponsiveHeaderRenderer")
            .or_else(|| find_key(&first, "musicDetailHeaderRenderer"))
            .or_else(|| find_key(&first, "musicImmersiveHeaderRenderer"));
        if let Some(h) = hdr {
            page.title = runs_text(&h["title"]);
            let sub = [runs_text(&h["subtitle"]), runs_text(&h["secondSubtitle"])];
            page.subtitle = sub.iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" · ");
            page.thumbs = thumbs_of(&h["thumbnail"]);
        }
        let shelf = find_key(&first, "musicPlaylistShelfRenderer")
            .or_else(|| find_key(&first, "musicShelfRenderer"))
            .unwrap_or(&first);
        collect_tracks(shelf, &mut page.tracks);
        let mut next = self.next_page(shelf)?;
        // Up to ~5000 tracks; each page has ~100 items.
        for _ in 0..50 {
            let Some(v) = next else { break };
            let before = page.tracks.len();
            collect_tracks(&v, &mut page.tracks);
            if page.tracks.len() == before {
                break;
            }
            next = self.next_page(&v)?;
        }
        // Album tracks carry no artwork of their own.
        for t in page.tracks.iter_mut() {
            if t.thumbs.is_empty() {
                t.thumbs = page.thumbs.clone();
            }
            if t.album.is_empty() && browse_id.starts_with("MPRE") {
                t.album = page.title.clone();
            }
        }
        Ok(page)
    }

    /// Creates a private playlist (optionally with songs) and returns its id (without "VL").
    pub fn create_playlist(&self, title: &str, video_ids: &[String]) -> Result<String, String> {
        let mut body = json!({ "title": title, "description": "", "privacyStatus": "PRIVATE" });
        if !video_ids.is_empty() {
            body["videoIds"] = json!(video_ids);
        }
        let v = self.post("playlist/create", body, "")?;
        v["playlistId"].as_str().map(str::to_string).ok_or_else(|| tr!("プレイリストを作成できませんでした", "Could not create the playlist", "تعذّر إنشاء قائمة التشغيل", "Ne eblis krei la ludliston"))
    }

    pub fn delete_playlist(&self, playlist_id: &str) -> Result<(), String> {
        self.post("playlist/delete", json!({ "playlistId": plain_playlist_id(playlist_id) }), "")?;
        Ok(())
    }

    pub fn edit_playlist(&self, playlist_id: &str, edits: &[PlaylistEdit]) -> Result<(), String> {
        let actions: Vec<Value> = edits
            .iter()
            .map(|e| match e {
                PlaylistEdit::Add { video_id } => {
                    json!({ "action": "ACTION_ADD_VIDEO", "addedVideoId": video_id, "dedupeOption": "DEDUPE_OPTION_SKIP" })
                }
                PlaylistEdit::Remove { video_id, set_id } => {
                    json!({ "action": "ACTION_REMOVE_VIDEO", "setVideoId": set_id, "removedVideoId": video_id })
                }
                PlaylistEdit::Move { set_id, before } => {
                    let mut a = json!({ "action": "ACTION_MOVE_VIDEO_BEFORE", "setVideoId": set_id });
                    if !before.is_empty() {
                        a["movedSetVideoIdSuccessor"] = json!(before);
                    }
                    a
                }
            })
            .collect();
        let v = self.post("browse/edit_playlist", json!({ "playlistId": plain_playlist_id(playlist_id), "actions": actions }), "")?;
        match v["status"].as_str() {
            Some(s) if s.contains("SUCCEEDED") => Ok(()),
            _ => Err(tr!("YouTube Music に反映できませんでした", "YouTube Music did not accept the change", "لم يقبل YouTube Music التغيير", "YouTube Music ne akceptis la ŝanĝon")),
        }
    }

    /// The user's playlists a song can be added to: (id without "VL", title).
    pub fn add_to_playlist_options(&self, video_id: &str) -> Result<Vec<(String, String)>, String> {
        let v = self.post("playlist/get_add_to_playlist", json!({ "videoIds": [video_id] }), "")?;
        let mut nodes = Vec::new();
        collect_key(&v, "playlistAddToOptionRenderer", &mut nodes);
        Ok(nodes
            .into_iter()
            .filter_map(|n| {
                let id = n["playlistId"].as_str()?.to_string();
                Some((id, runs_text(&n["title"])))
            })
            .collect())
    }

    pub fn search_songs(&self, query: &str) -> Result<Vec<Track>, String> {
        let v = self.post("search", json!({ "query": query, "params": SEARCH_SONGS }), "")?;
        let mut tracks = Vec::new();
        collect_tracks(&v, &mut tracks);
        Ok(tracks)
    }

    /// Search restricted to videos (music videos / uploads).
    pub fn search_videos(&self, query: &str) -> Result<Vec<Track>, String> {
        let v = self.post("search", json!({ "query": query, "params": SEARCH_VIDEOS }), "")?;
        let mut tracks = Vec::new();
        collect_tracks(&v, &mut tracks);
        Ok(tracks)
    }

    /// The other version of a song: its official audio (`want_audio`) or its music video,
    /// found by searching "title artist" and matching title and artist loosely.
    /// The same song as the other kind (official audio ↔ music video), or None when no
    /// search result is clearly the same recording. `duration` (seconds, 0 = unknown) is
    /// the length of the version being played.
    pub fn find_version(&self, title: &str, artist: &str, duration: f64, want_audio: bool) -> Option<String> {
        let q = format!("{title} {artist}");
        let list = if want_audio { self.search_songs(&q) } else { self.search_videos(&q) }.ok()?;
        best_version(&list, title, artist, duration, want_audio)
    }

    /// Home feed shelves (first page plus a couple of continuations).
    pub fn home(&self) -> Result<Vec<HomeShelf>, String> {
        let mut v = self.post("browse", json!({ "browseId": "FEmusic_home" }), "")?;
        let mut shelves = Vec::new();
        for page in 0..3 {
            let mut nodes = Vec::new();
            collect_key(&v, "musicCarouselShelfRenderer", &mut nodes);
            for s in nodes {
                let mut shelf = parse_shelf(s);
                shelf.items.retain(|i| !matches!(&i.target, HomeTarget::Browse(id) if id.starts_with("UC")));
                if !shelf.items.is_empty() {
                    shelves.push(shelf);
                }
            }
            if page == 2 {
                break;
            }
            v = match self.next_page(&v)? {
                Some(next) => next,
                None => break,
            };
        }
        Ok(shelves)
    }

    /// "Radio" of similar songs for `video_id` (used for autoplay after the queue ends).
    pub fn radio(&self, video_id: &str) -> Result<Vec<Track>, String> {
        let v = self.post(
            "next",
            json!({ "videoId": video_id, "playlistId": format!("RDAMVM{video_id}"), "isAudioOnly": true }),
            "",
        )?;
        let mut nodes = Vec::new();
        collect_key(&v, "playlistPanelVideoRenderer", &mut nodes);
        Ok(nodes.into_iter().filter_map(parse_panel_item).filter(|t| t.video_id != video_id).collect())
    }

    /// Lyrics text and source ("提供元: …"), or None when the song has none.
    pub fn lyrics(&self, video_id: &str) -> Result<Option<(String, String)>, String> {
        let v = self.post("next", json!({ "videoId": video_id, "isAudioOnly": true }), "")?;
        let mut eps = Vec::new();
        collect_key(&v, "browseEndpoint", &mut eps);
        let Some(id) = eps.iter().filter_map(|e| e["browseId"].as_str()).find(|id| id.starts_with("MPLY")) else {
            return Ok(None);
        };
        let b = self.post("browse", json!({ "browseId": id }), "")?;
        Ok(find_key(&b, "musicDescriptionShelfRenderer").map(|d| (runs_text(&d["description"]), runs_text(&d["footer"]))))
    }

    /// From one `player` request: the loudness relative to YouTube's reference level (dB, only
    /// with a login) and the view count.
    pub fn player_info(&self, video_id: &str) -> (Option<f64>, Option<u64>) {
        let Ok(v) = self.post("player", json!({ "videoId": video_id }), "") else { return (None, None) };
        let db = if self.sapisid.is_empty() { None } else { v["playerConfig"]["audioConfig"]["loudnessDb"].as_f64() };
        let views = v["videoDetails"]["viewCount"].as_str().and_then(|s| s.parse().ok());
        (db, views)
    }

    fn next_page(&self, v: &Value) -> Result<Option<Value>, String> {
        match find_continuation(v) {
            Some(Cont::Next(t)) => {
                let q = format!("&ctoken={t}&continuation={t}&type=next");
                self.post("browse", json!({}), &q).map(Some)
            }
            Some(Cont::Command(t)) => self.post("browse", json!({ "continuation": t }), "").map(Some),
            None => Ok(None),
        }
    }
}

/// Top-level comments of a video straight from www.youtube.com's InnerTube `next` endpoint
/// (anonymous, "top comments" order): (author, text, likes, time). Much faster than yt-dlp,
/// which resolves the whole video first.
pub fn video_comments(video_id: &str, pages: usize) -> Result<Vec<(String, String, String, String)>, String> {
    const WWW: &str = "https://www.youtube.com";
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .user_agent(UA)
        .build();
    let (y, m, d) = civil_from_days(now_secs().div_euclid(86400));
    let ctx = json!({ "client": { "clientName": "WEB", "clientVersion": format!("2.{y:04}{m:02}{d:02}.00.00"), "hl": crate::i18n::hl(), "gl": "JP" } });
    let call = |mut body: Value| -> Result<Value, String> {
        body["context"] = ctx.clone();
        agent
            .post(&format!("{WWW}/youtubei/v1/next?prettyPrint=false"))
            .set("Content-Type", "application/json")
            .set("Accept-Language", crate::i18n::accept_language())
            .set("Origin", WWW)
            .set("Referer", &format!("{WWW}/watch?v={video_id}"))
            .send_json(body)
            .map_err(|e| tr!("通信エラー: {e}", "Network error: {e}", "خطأ في الشبكة: {e}", "Reta eraro: {e}"))?
            .into_json::<Value>()
            .map_err(|e| tr!("応答を解析できません: {e}", "Could not parse the response: {e}", "تعذّر تحليل الاستجابة: {e}", "Ne eblas analizi la respondon: {e}"))
    };
    let token_in = |items: &Value| -> Option<String> {
        items.as_array()?.iter().rev().find_map(|i| {
            i["continuationItemRenderer"]["continuationEndpoint"]["continuationCommand"]["token"]
                .as_str()
                .or_else(|| find_key(&i["continuationItemRenderer"], "token").and_then(Value::as_str))
                .map(str::to_string)
        })
    };

    let first = call(json!({ "videoId": video_id }))?;
    let section = first["contents"]["twoColumnWatchNextResults"]["results"]["results"]["contents"]
        .as_array()
        .and_then(|a| a.iter().find(|c| c["itemSectionRenderer"]["sectionIdentifier"] == "comment-item-section"));
    let Some(mut token) = section.and_then(|s| token_in(&s["itemSectionRenderer"]["contents"])) else {
        return Err(tr!("この動画のコメントはオフになっているか、取得できません", "Comments are turned off for this video or cannot be loaded", "التعليقات معطّلة لهذا الفيديو أو لا يمكن تحميلها", "Komentoj estas malŝaltitaj por ĉi tiu video aŭ ne ŝargeblaj").into());
    };

    let mut out = Vec::new();
    for _ in 0..pages.max(1) {
        let v = call(json!({ "continuation": token }))?;
        let mut payloads = Vec::new();
        collect_key(&v["frameworkUpdates"], "commentEntityPayload", &mut payloads);
        for p in payloads {
            if p["properties"]["replyLevel"].as_u64().unwrap_or(0) != 0 {
                continue;
            }
            out.push((
                p["author"]["displayName"].as_str().unwrap_or_default().to_string(),
                p["properties"]["content"]["content"].as_str().unwrap_or_default().to_string(),
                p["toolbar"]["likeCountNotliked"].as_str().unwrap_or_default().trim().to_string(),
                p["properties"]["publishedTime"].as_str().unwrap_or_default().to_string(),
            ));
        }
        // The next page's token is the last continuation item of this page.
        let mut items = Vec::new();
        for e in v["onResponseReceivedEndpoints"].as_array().into_iter().flatten() {
            for k in ["reloadContinuationItemsCommand", "appendContinuationItemsAction"] {
                items.push(&e[k]["continuationItems"]);
            }
        }
        match items.into_iter().rev().find_map(token_in) {
            Some(t) if t != token => token = t,
            _ => break,
        }
    }
    if out.is_empty() {
        return Err(tr!("コメントが見つかりませんでした", "No comments found", "لم يُعثر على تعليقات", "Neniuj komentoj trovitaj").into());
    }
    Ok(out)
}

fn context() -> Value {
    let (y, m, d) = civil_from_days(now_secs().div_euclid(86400));
    json!({
        "client": {
            "clientName": "WEB_REMIX",
            "clientVersion": format!("1.{y:04}{m:02}{d:02}.01.00"),
            "hl": crate::i18n::hl(),
            "gl": "JP"
        },
        "user": {}
    })
}

fn auth_header(sapisid: &str) -> String {
    let ts = now_secs();
    let mut h = sha1_smol::Sha1::new();
    h.update(format!("{ts} {sapisid} {ORIGIN}").as_bytes());
    format!("SAPISIDHASH {ts}_{}", h.digest())
}

/// Days since 1970-01-01 -> (year, month, day). (H. Hinnant's algorithm)
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe as i64 + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

// ---------------------------------------------------------------- JSON helpers

fn find_key<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).or_else(|| m.values().find_map(|c| find_key(c, key))),
        Value::Array(a) => a.iter().find_map(|c| find_key(c, key)),
        _ => None,
    }
}

fn collect_key<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            for (k, c) in m {
                if k == key {
                    out.push(c);
                } else {
                    collect_key(c, key, out);
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|c| collect_key(c, key, out)),
        _ => {}
    }
}

fn find_continuation(v: &Value) -> Option<Cont> {
    if let Some(t) = find_key(v, "nextContinuationData").and_then(|n| n["continuation"].as_str()) {
        return Some(Cont::Next(t.to_string()));
    }
    let mut cmds = Vec::new();
    collect_key(v, "continuationItemRenderer", &mut cmds);
    cmds.iter()
        .find_map(|c| find_key(c, "continuationCommand").and_then(|n| n["token"].as_str()))
        .map(|t| Cont::Command(t.to_string()))
}

fn runs_text(v: &Value) -> String {
    if let Some(runs) = v["runs"].as_array() {
        runs.iter().filter_map(|r| r["text"].as_str()).collect()
    } else {
        v["simpleText"].as_str().unwrap_or_default().to_string()
    }
}

fn thumbs_of(v: &Value) -> Vec<Thumb> {
    let list = find_key(v, "musicThumbnailRenderer")
        .map(|t| &t["thumbnail"]["thumbnails"])
        .or_else(|| Some(&v["thumbnails"]))
        .and_then(Value::as_array);
    list.map(|a| {
        a.iter()
            .filter_map(|t| {
                let url = t["url"].as_str()?;
                let url = if url.starts_with("//") { format!("https:{url}") } else { url.to_string() };
                Some(Thumb { url, width: t["width"].as_u64().unwrap_or(0) as u32 })
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Choose a thumbnail URL suitable for `size` px. Google image URLs are resized server side.
/// "VLPL…" (browse id) -> "PL…" (playlist id).
pub fn plain_playlist_id(id: &str) -> &str {
    id.strip_prefix("VL").unwrap_or(id)
}

pub fn pick_thumb(thumbs: &[Thumb], size: u32) -> Option<String> {
    let best = thumbs
        .iter()
        .filter(|t| t.width >= size)
        .min_by_key(|t| t.width)
        .or_else(|| thumbs.iter().max_by_key(|t| t.width))?;
    let url = &best.url;
    if url.contains("googleusercontent.com") || url.contains("ggpht.com") {
        if let Some(pos) = url.rfind('=') {
            let tail = &url[pos + 1..];
            if tail.starts_with('w') || tail.starts_with('s') {
                return Some(format!("{}=w{size}-h{size}-l90-rj", &url[..pos]));
            }
        }
    }
    Some(url.clone())
}

fn parse_playlist(n: &Value) -> Option<Playlist> {
    let browse_id = n["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str()?;
    if !browse_id.starts_with("VL") {
        return None;
    }
    Some(Playlist {
        browse_id: browse_id.to_string(),
        title: runs_text(&n["title"]),
        subtitle: runs_text(&n["subtitle"]),
        thumbs: thumbs_of(&n["thumbnailRenderer"]),
    })
}

/// A row of cards (`musicCarouselShelfRenderer`).
fn parse_shelf(s: &Value) -> HomeShelf {
    let hdr = &s["header"]["musicCarouselShelfBasicHeaderRenderer"];
    let more = &hdr["moreContentButton"]["buttonRenderer"]["navigationEndpoint"]["browseEndpoint"];
    HomeShelf {
        title: runs_text(&hdr["title"]),
        items: s["contents"].as_array().map(|a| a.iter().filter_map(parse_home_item).collect()).unwrap_or_default(),
        // Playlists and discographies; the other "more" pages are empty for us.
        more: more["browseId"]
            .as_str()
            .filter(|id| id.starts_with("VL") || id.starts_with("MPAD"))
            .map(|id| (id.to_string(), more["params"].as_str().unwrap_or_default().to_string())),
        all: false,
    }
}

fn parse_home_item(v: &Value) -> Option<HomeItem> {
    if let Some(n) = v.get("musicTwoRowItemRenderer") {
        return parse_card(n);
    }
    let t = parse_track(v.get("musicResponsiveListItemRenderer")?)?;
    Some(HomeItem {
        title: t.title.clone(),
        subtitle: t.artist.clone(),
        thumbs: t.thumbs.clone(),
        target: HomeTarget::Song(t),
    })
}

fn parse_card(n: &Value) -> Option<HomeItem> {
    let title = runs_text(&n["title"]);
    let subtitle = runs_text(&n["subtitle"]);
    let thumbs = thumbs_of(&n["thumbnailRenderer"]);
    let nav = &n["navigationEndpoint"];
    if let Some(id) = nav["browseEndpoint"]["browseId"].as_str() {
        // Only pages we can show: playlists, albums and artists.
        if id.starts_with("VL") || id.starts_with("MPRE") || id.starts_with("UC") {
            return Some(HomeItem { title, subtitle, thumbs, target: HomeTarget::Browse(id.to_string()) });
        }
        return None;
    }
    let vid = nav["watchEndpoint"]["videoId"].as_str()?;
    // "Song • Artist" or "Artist • 1.4億回視聴": the part that links to the artist.
    let artists = artist_links(&n["subtitle"]);
    let mut parts = subtitle.split(" • ");
    let artist = match artists.first() {
        Some((name, _)) => parts.find(|p| p.contains(name.as_str())),
        None => parts.filter(|p| !is_count(p)).last(),
    };
    let artist = artist.unwrap_or_default().to_string();
    let track = Track {
        artists,
        video_id: vid.to_string(),
        title: title.clone(),
        artist,
        thumbs: thumbs.clone(),
        audio: video_kind(nav),
        ..Default::default()
    };
    Some(HomeItem { title, subtitle, thumbs, target: HomeTarget::Song(track) })
}

/// Song or video, from the musicVideoType of the item's watch endpoint.
fn video_kind(v: &Value) -> Option<bool> {
    find_key(v, "musicVideoType").and_then(Value::as_str).map(|t| t == "MUSIC_VIDEO_TYPE_ATV")
}

fn collect_tracks(v: &Value, out: &mut Vec<Track>) {
    let mut nodes = Vec::new();
    collect_key(v, "musicResponsiveListItemRenderer", &mut nodes);
    out.extend(nodes.into_iter().filter_map(parse_track));
}

fn is_duration(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && s.contains(':') && s.chars().all(|c| c.is_ascii_digit() || c == ':')
}

/// "1.4億回視聴", "再生回数 2944万 回", "12M views" …: a count, not an album.
fn is_count(s: &str) -> bool {
    ["視聴", "再生回数", "高評価", "views", "plays", "likes", "مشاهدة", "مشاهدات", "تشغيل", "إعجاب"].iter().any(|w| s.contains(w))
}

/// (text, browse id) of the linked parts of a text.
fn links(v: &Value) -> impl Iterator<Item = (&str, &str)> {
    v["runs"].as_array().into_iter().flatten().filter_map(|r| {
        Some((r["text"].as_str()?, r["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str()?))
    })
}

fn artist_links(v: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (name, id) in links(v) {
        if id.starts_with("UC") && !out.iter().any(|a| a.1 == id) {
            out.push((name.to_string(), id.to_string()));
        }
    }
    out
}

/// An artist / channel page and the id of the playlist with all songs, if there is one.
fn parse_artist(v: &Value) -> (PlaylistPage, Option<String>) {
    let mut page = PlaylistPage::default();
    let hdr = &v["header"];
    if let Some(h) = hdr.get("musicImmersiveHeaderRenderer").or_else(|| hdr.get("musicVisualHeaderRenderer")) {
        page.title = runs_text(&h["title"]);
        page.subtitle = runs_text(&h["monthlyListenerCount"]);
        // Channels: the round picture instead of the banner.
        page.thumbs = thumbs_of(&h["foregroundThumbnail"]);
        if page.thumbs.is_empty() {
            page.thumbs = thumbs_of(&h["thumbnail"]);
        }
    }
    let mut all_songs = None;
    if let Some(shelf) = find_key(v, "musicShelfRenderer") {
        collect_tracks(shelf, &mut page.tracks);
        page.songs_title = runs_text(&shelf["title"]);
        all_songs = shelf["bottomEndpoint"]["browseEndpoint"]["browseId"]
            .as_str()
            .or_else(|| links(&shelf["title"]).next().map(|l| l.1))
            .filter(|id| id.starts_with("VL"))
            .map(str::to_string);
    }
    let mut shelves = Vec::new();
    collect_key(v, "musicCarouselShelfRenderer", &mut shelves);
    page.shelves = shelves.into_iter().map(parse_shelf).filter(|s| !s.items.is_empty()).collect();
    // A channel without songs: "play" plays its videos.
    if page.tracks.is_empty() {
        page.songs_title.clear();
        for item in page.shelves.iter().flat_map(|s| &s.items) {
            if let HomeTarget::Song(t) = &item.target {
                if !page.tracks.iter().any(|o| o.video_id == t.video_id) {
                    page.tracks.push(t.clone());
                }
            }
        }
    }
    (page, all_songs)
}

fn parse_track(r: &Value) -> Option<Track> {
    let flex = |i: usize| &r["flexColumns"][i]["musicResponsiveListItemFlexColumnRenderer"]["text"];
    let video_id = r["playlistItemData"]["videoId"]
        .as_str()
        .or_else(|| find_key(&r["overlay"], "watchEndpoint").and_then(|w| w["videoId"].as_str()))
        .or_else(|| find_key(flex(0), "watchEndpoint").and_then(|w| w["videoId"].as_str()))?;
    let title = runs_text(flex(0));
    if title.is_empty() {
        return None;
    }
    // Second column: "Artist" (playlists) or "Artist • Album • 3:25" (search).
    let meta = runs_text(flex(1));
    let mut parts: Vec<&str> = meta.split(" • ").map(str::trim).filter(|s| !s.is_empty()).collect();
    let mut duration = runs_text(&r["fixedColumns"][0]["musicResponsiveListItemFixedColumnRenderer"]["text"]);
    if let Some(pos) = parts.iter().rposition(|p| is_duration(p)) {
        let d = parts.remove(pos);
        if duration.is_empty() {
            duration = d.to_string();
        }
    }
    let artist = parts.first().map(|s| s.to_string()).unwrap_or_default();
    // The album links to its page. An artist's songs have the play count in the third column
    // and the album in the fourth; videos have a view count instead of an album.
    let linked = (1..5).find_map(|i| links(flex(i)).find(|l| l.1.starts_with("MPRE"))).map(|l| l.0.to_string());
    let album = linked.unwrap_or_else(|| {
        let third = runs_text(flex(2));
        let text = if third.is_empty() { parts.get(1).map(|s| s.to_string()).unwrap_or_default() } else { third };
        if is_count(&text) { String::new() } else { text }
    });
    let set_id = r["playlistItemData"]["playlistSetVideoId"].as_str().unwrap_or_default().to_string();
    Some(Track { video_id: video_id.to_string(), title, artist, album, duration, thumbs: thumbs_of(&r["thumbnail"]), audio: video_kind(r), set_id, artists: artist_links(flex(1)) })
}

/// Item of a "next"/radio panel.
fn parse_panel_item(n: &Value) -> Option<Track> {
    let video_id = n["videoId"].as_str()?;
    let title = runs_text(&n["title"]);
    let byline = runs_text(&n["longBylineText"]);
    let parts: Vec<&str> = byline.split(" • ").map(str::trim).collect();
    let artist = parts.first().map(|s| s.to_string()).unwrap_or_default();
    // Songs: "Artist • Album • 2020"; videos: "Artist • 1.4億回視聴 • …".
    let album = parts
        .get(1)
        .filter(|p| !is_count(p))
        .map(|s| s.to_string())
        .unwrap_or_default();
    Some(Track {
        video_id: video_id.to_string(),
        title,
        artist,
        album,
        duration: runs_text(&n["lengthText"]),
        thumbs: thumbs_of(&n["thumbnail"]),
        audio: video_kind(n),
        artists: artist_links(&n["longBylineText"]),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_428), (2025, 12, 6));
    }

    #[test]
    fn thumb_resize() {
        let t = vec![Thumb { url: "https://lh3.googleusercontent.com/abc=w60-h60-l90-rj".into(), width: 60 }];
        assert_eq!(pick_thumb(&t, 120).unwrap(), "https://lh3.googleusercontent.com/abc=w120-h120-l90-rj");
    }

    /// Live API check without login: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn live_search_and_playlist() {
        let c = Client::anonymous();
        let songs = c.search_songs("YOASOBI").expect("search");
        println!("search: {} songs, first = {:?}", songs.len(), songs.first().map(|t| (&t.title, &t.artist, &t.album)));
        assert!(songs.len() >= 5 && songs.iter().all(|t| !t.video_id.is_empty()));
        assert!(songs.iter().filter(|t| !t.duration.is_empty() && !t.artist.is_empty()).count() >= 5);
        let id = std::env::var("KTUNE_TEST_PLAYLIST").unwrap_or_else(|_| "VLPLIyWtPwrYr7Yqqj0-n0Sc4tPlaYSfoeGS".into());
        let page = c.playlist(&id).expect("playlist");
        println!("playlist {id}: '{}' / '{}' / {} thumbs, {} tracks", page.title, page.subtitle, page.thumbs.len(), page.tracks.len());
        assert!(!page.tracks.is_empty() && !page.title.is_empty());
    }

    #[test]
    #[ignore]
    fn live_home_radio_lyrics() {
        let c = Client::anonymous();
        let home = c.home().expect("home");
        for s in &home {
            println!("shelf '{}': {} items, first = {:?}", s.title, s.items.len(), s.items.first().map(|i| (&i.title, &i.subtitle)));
        }
        assert!(!home.is_empty());
        let radio = c.radio("x8VYWazR5mE").expect("radio");
        println!("radio: {} tracks, first = {:?}", radio.len(), radio.first().map(|t| (&t.title, &t.artist, &t.album, &t.duration)));
        assert!(radio.len() >= 10);
        let lyrics = c.lyrics("x8VYWazR5mE").expect("lyrics");
        println!("lyrics: {:?}", lyrics.as_ref().map(|(t, s)| (t.chars().count(), s)));
        assert!(lyrics.is_some());
    }

    #[test]
    #[ignore]
    fn live_find_version() {
        let c = Client::anonymous();
        let mv = c.find_version("ライラック", "Mrs. GREEN APPLE", 0.0, false);
        let audio = c.find_version("ライラック", "Mrs. GREEN APPLE", 0.0, true);
        let songs = c.search_songs("ライラック Mrs. GREEN APPLE").unwrap();
        println!("mv={mv:?} audio={audio:?} first song kind={:?}", songs.first().map(|t| (&t.video_id, t.audio)));
        assert!(mv.is_some() && audio.is_some() && mv != audio);
        let haruka = c.find_version("ハルカ", "YOASOBI", 0.0, true).expect("ハルカ");
        let titles: Vec<_> = c.search_songs("ハルカ YOASOBI").unwrap().into_iter().map(|t| (t.video_id, t.title)).collect();
        println!("ハルカ → {haruka}; candidates {titles:?}");
        let picked = &titles.iter().find(|t| t.0 == haruka).unwrap().1;
        assert!(version_marks(picked).is_empty(), "picked {picked}");
    }

    fn track(id: &str, title: &str, artist: &str, duration: &str) -> Track {
        Track { video_id: id.into(), title: title.into(), artist: artist.into(), duration: duration.into(), ..Default::default() }
    }

    #[test]
    fn version_marks_are_words() {
        assert_eq!(version_marks("ハルカ (Acoustic Instrumental)"), vec!["instrumental", "acoustic"]);
        assert_eq!(version_marks("Olive Delivery"), Vec::<&str>::new());
        assert_eq!(version_marks("夜に駆ける (Inst.)"), vec!["inst"]);
        assert_eq!(version_marks("群青 -THE FIRST TAKE-"), vec!["first take"]);
        assert_eq!(version_marks("アイドル（カラオケ）"), vec!["カラオケ"]);
        assert_eq!(parse_duration("4:04"), 244.0);
        assert_eq!(parse_duration("1:02:03"), 3723.0);
        assert_eq!(parse_duration(""), 0.0);
    }

    #[test]
    fn song_title_from_video_titles() {
        let t = |title: &str, artist: &str| song_title(title, artist);
        assert_eq!(t("YOASOBI「アイドル」Official Music Video", "YOASOBI"), "アイドル");
        assert_eq!(t("Mrs. GREEN APPLE「ライラック」Official Music Video", "Mrs. GREEN APPLE"), "ライラック");
        assert_eq!(t("米津玄師 MV「Lemon」", "米津玄師"), "Lemon");
        assert_eq!(t("Vaundy - 怪獣の花唄 (Official Video)", "Vaundy"), "怪獣の花唄");
        assert_eq!(t("【MV】ハルカ", "YOASOBI"), "ハルカ");
        assert_eq!(t("KICK BACK / 米津玄師", "米津玄師"), "KICK BACK");
        assert_eq!(t("Bling-Bang-Bang-Born -MV-", "Creepy Nuts"), "Bling-Bang-Bang-Born");
        assert_eq!(t("夜に駆ける [Lyric Video]", "YOASOBI"), "夜に駆ける");
        assert_eq!(t("Shape of You (Official Music Video)", "Ed Sheeran"), "Shape of You");
        // Song titles stay as they are.
        assert_eq!(t("アイドル", "YOASOBI"), "アイドル");
        assert_eq!(t("ハルカ (Acoustic Instrumental)", "YOASOBI"), "ハルカ (Acoustic Instrumental)");
        assert_eq!(t("Stay (feat. Justin Bieber)", "The Kid LAROI"), "Stay (feat. Justin Bieber)");
        assert_eq!(t("Re:Re:", "ASIAN KUNG-FU GENERATION"), "Re:Re:");
        assert_eq!(t("映画『すずめの戸締まり』主題歌", "RADWIMPS"), "映画『すずめの戸締まり』主題歌");
        assert_eq!(t("Lemonade", "Lemon"), "Lemonade");
        assert_eq!(t("MV", "Someone"), "MV");
    }

    #[test]
    fn best_version_skips_other_recordings() {
        let list = vec![
            track("inst", "ハルカ (Acoustic Instrumental)", "YOASOBI", "4:02"),
            track("live", "ハルカ (Live)", "YOASOBI", "4:30"),
            track("song", "ハルカ", "YOASOBI", "4:04"),
        ];
        // Looking for the official audio of a 4:40 music video.
        assert_eq!(best_version(&list, "ハルカ", "YOASOBI", 280.0, true).as_deref(), Some("song"));
        // Only other versions: keep playing what we have.
        assert_eq!(best_version(&list[..2], "ハルカ", "YOASOBI", 280.0, true), None);
        // A song that really is an instrumental may match an instrumental.
        assert_eq!(best_version(&list, "ハルカ (Acoustic Instrumental)", "YOASOBI", 0.0, true).as_deref(), Some("inst"));
        // Clearly different lengths are not the same recording.
        let short = vec![track("tv", "ハルカ", "YOASOBI", "1:30")];
        assert_eq!(best_version(&short, "ハルカ", "YOASOBI", 244.0, false), None);
        // Exact title wins over a partial match listed first.
        let partial = vec![track("a", "ハルカ 2", "YOASOBI", "4:04"), track("b", "ハルカ", "YOASOBI", "4:04")];
        assert_eq!(best_version(&partial, "ハルカ", "YOASOBI", 0.0, true).as_deref(), Some("b"));
    }

    #[test]
    #[ignore]
    fn live_comments() {
        let t = std::time::Instant::now();
        let c = video_comments("ony539T074w", 2).expect("comments");
        println!("{} comments in {:?}; first = {:?}", c.len(), t.elapsed(), c.first());
        assert!(c.len() >= 20 && c.iter().all(|x| !x.0.is_empty() && !x.1.is_empty()));
    }

    #[test]
    fn track_parse() {
        let v = json!({
            "flexColumns": [
                {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Song", "navigationEndpoint": {"watchEndpoint": {"videoId": "abc"}}}]}}},
                {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Artist"}, {"text": " • "}, {"text": "Album"}, {"text": " • "}, {"text": "3:25"}]}}}
            ]
        });
        let t = parse_track(&v).unwrap();
        assert_eq!((t.video_id.as_str(), t.artist.as_str(), t.album.as_str(), t.duration.as_str()), ("abc", "Artist", "Album", "3:25"));
    }

    fn link(text: &str, id: &str) -> Value {
        json!({"text": text, "navigationEndpoint": {"browseEndpoint": {"browseId": id}}})
    }

    fn column(runs: Value) -> Value {
        json!({"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": runs}}})
    }

    #[test]
    fn artists_and_album() {
        // An artist's song list: title, artists, play count, album.
        let v = json!({
            "playlistItemData": {"videoId": "abc"},
            "flexColumns": [
                column(json!([{"text": "Song"}])),
                column(json!([link("Ado", "UC1"), {"text": "、"}, link("初音ミク", "UC2")])),
                column(json!([{"text": "再生回数 2944万 回"}])),
                column(json!([link("Album", "MPREb_1")]))
            ]
        });
        let t = parse_track(&v).unwrap();
        assert_eq!((t.artist.as_str(), t.album.as_str()), ("Ado、初音ミク", "Album"));
        assert_eq!(t.artists, [("Ado".to_string(), "UC1".to_string()), ("初音ミク".to_string(), "UC2".to_string())]);
        // A video: the view count is no album.
        let v = json!({
            "playlistItemData": {"videoId": "abc"},
            "flexColumns": [
                column(json!([{"text": "Song"}])),
                column(json!([link("=LOVE", "UC1"), {"text": " • "}, {"text": "5503万回視聴"}, {"text": " • "}, {"text": "4:04"}]))
            ]
        });
        let t = parse_track(&v).unwrap();
        assert_eq!((t.artist.as_str(), t.album.as_str(), t.duration.as_str()), ("=LOVE", "", "4:04"));
        // An album called "Views" is one.
        let v = json!({
            "playlistItemData": {"videoId": "abc"},
            "flexColumns": [column(json!([{"text": "Song"}])), column(json!([link("Drake", "UC1")])), column(json!([link("Views", "MPREb_2")]))]
        });
        assert_eq!(parse_track(&v).unwrap().album, "Views");
    }

    #[test]
    fn artist_page() {
        let v = json!({
            "header": {"musicImmersiveHeaderRenderer": {"title": {"runs": [{"text": "=LOVE"}]}}},
            "contents": [{"musicShelfRenderer": {
                "title": {"runs": [link("人気曲", "VLOLAK1")]},
                "contents": [{"musicResponsiveListItemRenderer": {"playlistItemData": {"videoId": "a"}, "flexColumns": [column(json!([{"text": "Song"}]))]}}]
            }}]
        });
        let (page, all) = parse_artist(&v);
        assert_eq!((page.title.as_str(), page.tracks.len(), all.as_deref()), ("=LOVE", 1, Some("VLOLAK1")));
        // A channel without songs: its videos (but not its playlists).
        let v = json!({
            "header": {"musicVisualHeaderRenderer": {"title": {"runs": [{"text": "Channel"}]}}},
            "contents": [{"musicCarouselShelfRenderer": {"contents": [
                {"musicTwoRowItemRenderer": {
                    "title": {"runs": [{"text": "Video"}]},
                    "subtitle": {"runs": [link("Channel", "UC1"), {"text": " • "}, {"text": "1.5万回視聴"}]},
                    "navigationEndpoint": {"watchEndpoint": {"videoId": "v"}}
                }},
                {"musicTwoRowItemRenderer": {
                    "title": {"runs": [{"text": "List"}]},
                    "navigationEndpoint": {"browseEndpoint": {"browseId": "VLPL1"}}
                }}
            ]}}]
        });
        let (page, all) = parse_artist(&v);
        assert!(all.is_none());
        assert_eq!(page.tracks.iter().map(|t| (t.video_id.as_str(), t.artist.as_str())).collect::<Vec<_>>(), [("v", "Channel")]);
        assert_eq!((page.songs_title.as_str(), page.shelves.len(), page.shelves[0].items.len()), ("", 1, 2));
    }

    #[test]
    fn artist_shelves() {
        let card = |id: &str| json!({"musicTwoRowItemRenderer": {"title": {"runs": [{"text": id}]}, "navigationEndpoint": {"browseEndpoint": {"browseId": id}}}});
        let shelf = |title: &str, more: &str, ids: &[&str]| {
            json!({"musicCarouselShelfRenderer": {
                "header": {"musicCarouselShelfBasicHeaderRenderer": {
                    "title": {"runs": [{"text": title}]},
                    "moreContentButton": {"buttonRenderer": {"navigationEndpoint": {"browseEndpoint": {"browseId": more, "params": "p"}}}}
                }},
                "contents": ids.iter().map(|i| card(i)).collect::<Vec<_>>()
            }})
        };
        // Podcasts cannot be shown: no empty shelf for them.
        let v = json!({"contents": [
            shelf("アルバム", "MPADUC1", &["MPREb_1", "MPREb_2"]),
            shelf("ポッドキャスト", "MPSP1", &["MPSP2"]),
            shelf("おすすめのアーティスト", "UC1", &["UC2"])
        ]});
        let (page, _) = parse_artist(&v);
        let s: Vec<_> = page.shelves.iter().map(|s| (s.title.as_str(), s.items.len(), s.more.as_ref().map(|m| m.0.as_str()))).collect();
        assert_eq!(s, [("アルバム", 2, Some("MPADUC1")), ("おすすめのアーティスト", 1, None)]);
        // "Show all" keeps what its page lacks.
        let mut albums = page.shelves[0].clone();
        albums.add_all(["MPREb_2", "MPREb_3"].iter().filter_map(|i| parse_home_item(&card(i))).collect());
        assert_eq!(albums.items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["MPREb_1", "MPREb_2", "MPREb_3"]);
        assert!(albums.all);
    }

    /// `cargo test live_artist -- --ignored --nocapture` (anonymous).
    #[test]
    #[ignore]
    fn live_artist() {
        let c = Client::anonymous();
        let p = c.playlist("UCMUMFn5vbqKrl76gy93ABNQ").unwrap();
        println!("{} / {} / {} songs, first = {:?}", p.title, p.subtitle, p.tracks.len(), p.tracks.first());
        assert!(p.tracks.len() > 5 && p.tracks.iter().all(|t| !is_count(&t.album) && !t.artists.is_empty()));
        for s in &p.shelves {
            println!("  {}: {} items, more = {:?}", s.title, s.items.len(), s.more.as_ref().map(|m| &m.0));
        }
        let singles = p.shelves.iter().filter_map(|s| s.more.as_ref()).filter(|m| m.0.starts_with("MPAD")).last().unwrap();
        let all = c.shelf_items(singles).unwrap();
        println!("  all singles: {}", all.len());
        assert!(all.len() > 10);
        let p = c.playlist("UCtnO2N4kPTXmyvedjGWdx3Q").unwrap();
        println!("{} / {} videos, first = {:?}", p.title, p.tracks.len(), p.tracks.first());
        assert!(!p.tracks.is_empty());
        let a = c.artists_of("QjrkrVmC-8M").unwrap();
        println!("{a:?}");
        assert!(!a.is_empty());
    }

    #[test]
    fn panel_parse() {
        let v = json!({
            "videoId": "v1",
            "title": {"runs": [{"text": "曲"}]},
            "longBylineText": {"runs": [{"text": "歌手"}, {"text": " • "}, {"text": "1.4億回視聴"}]},
            "lengthText": {"runs": [{"text": "3:23"}]}
        });
        let t = parse_panel_item(&v).unwrap();
        assert_eq!((t.artist.as_str(), t.album.as_str(), t.duration.as_str()), ("歌手", "", "3:23"));
    }

    /// Creates a private test playlist on the logged-in account, adds, moves and removes songs,
    /// then deletes it: `cargo test live_playlist_edit -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_playlist_edit() {
        let accounts = crate::store::Accounts::load();
        let jar = crate::auth::CookieJar::load_from(&crate::store::account_cookie_path(&accounts.active)).expect("logged in");
        let c = Client::new(&jar).unwrap();
        let ids = ["x8VYWazR5mE".to_string(), "ony539T074w".to_string()];
        let pid = c.create_playlist("K-tune test (delete me)", &ids[..1]).expect("create");
        println!("created {pid}");
        // No panics before the playlist is deleted again.
        let check = |ok: bool, what: &str| if ok { Ok(()) } else { Err(format!("{what} failed")) };
        let result = (|| -> Result<(), String> {
            c.edit_playlist(&pid, &[PlaylistEdit::Add { video_id: ids[1].clone() }])?;
            let page = c.playlist(&format!("VL{pid}"))?;
            println!("editable={} tracks={:?}", page.editable, page.tracks.iter().map(|t| (&t.video_id, &t.set_id)).collect::<Vec<_>>());
            check(page.editable && page.tracks.len() == 2 && page.tracks.iter().all(|t| !t.set_id.is_empty()), "add")?;
            // Move the second song before the first.
            c.edit_playlist(&pid, &[PlaylistEdit::Move { set_id: page.tracks[1].set_id.clone(), before: page.tracks[0].set_id.clone() }])?;
            let moved = c.playlist(&format!("VL{pid}"))?;
            check(moved.tracks.first().is_some_and(|t| t.video_id == ids[1]), "move")?;
            let opts = c.add_to_playlist_options(&ids[0])?;
            println!("options: {}", opts.len());
            check(opts.iter().any(|o| o.0 == pid), "options")?;
            let t = &moved.tracks[1];
            c.edit_playlist(&pid, &[PlaylistEdit::Remove { video_id: t.video_id.clone(), set_id: t.set_id.clone() }])?;
            check(c.playlist(&format!("VL{pid}"))?.tracks.len() == 1, "remove")?;
            Ok(())
        })();
        c.delete_playlist(&pid).expect("delete");
        println!("deleted {pid}");
        result.unwrap();
        let other = c.playlist("VLPLIyWtPwrYr7Yqqj0-n0Sc4tPlaYSfoeGS").unwrap();
        assert!(!other.editable);
    }

}