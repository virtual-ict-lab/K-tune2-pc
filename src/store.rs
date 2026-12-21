//! Persistent app data: accounts (one cookie file each), settings, recent and pinned playlists.

use crate::auth::{config_dir, now_secs, set_active_account};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Account {
    pub id: String,
    pub name: String,
    /// Profile picture URL.
    pub photo: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Accounts {
    pub active: String,
    pub accounts: Vec<Account>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    /// Match the loudness of every song (uses YouTube's per-song loudness, needs login).
    pub normalize: bool,
    /// Even out the volume inside a song (dynamic range compression).
    pub level: bool,
    /// 0..=100
    pub level_strength: f32,
    /// 0 = high, 1 = standard, 2 = low
    pub quality: i32,
    pub eq_enabled: bool,
    /// dB per band, see `EQ_BANDS`.
    pub eq: Vec<f32>,
    pub mono: bool,
    /// mpv audio-device name ("auto" = system default).
    pub device: String,
    pub volume: f32,
    /// Last mini player geometry: x, y (physical px), width, height (logical px).
    pub pip_rect: Option<[i32; 4]>,
    /// After the last queued song: 0 = stop, 1 = repeat the queue, 2 = play similar songs.
    pub end_action: i32,
    pub repeat_one: bool,
    /// Left menu expanded (desktop layout).
    pub sidebar_open: bool,
    /// Discord Rich Presence.
    pub discord: bool,
    /// Windows: the close button hides the window into the tray.
    pub close_to_tray: bool,
    /// Where streams come from, in priority order: "ytm", "mv", "addon:<name>".
    pub stream_sources: Vec<SourcePref>,
    /// Play exactly the registered video / song: no other version, `stream_sources` unused.
    pub play_as_is: bool,
    /// Where lyrics come from, in priority order: "lrclib", "ytm", "lrcred", "kugou".
    pub lyric_sources: Vec<SourcePref>,
    /// Use synced lyrics from a lower-priority provider rather than plain ones.
    pub prefer_synced: bool,
    /// 0 = follow the system, 1 = dark, 2 = light.
    pub theme: i32,
    /// 0 = follow the system, 1 = Japanese, 2 = English, 3 = Arabic, 4 = Esperanto.
    pub language: i32,
    /// Accent colour, "#rrggbb".
    pub accent: String,
    /// Seek bar colour: "" = the accent colour, "text" = white (dark) / black (light), or "#rrggbb".
    pub seek: String,
    /// Look for a new K-tune release at startup.
    pub check_updates: bool,
    /// Version whose "new version" notice was closed; it is not shown again.
    pub dismissed_update: String,
    /// Playlist track order: 0 = YouTube Music's, 1 = reversed, 2 = title, 3 = artist,
    /// 4 = album, 5 = shortest first, 6 = longest first.
    pub pl_sort: i32,
    /// Browser for "Log in with the browser" (a name from `weblogin::browsers`, "" = the first found).
    pub login_browser: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SourcePref {
    pub id: String,
    pub enabled: bool,
}

fn prefs(list: &[(&str, bool)]) -> Vec<SourcePref> {
    list.iter().map(|(id, enabled)| SourcePref { id: id.to_string(), enabled: *enabled }).collect()
}

pub fn default_stream_sources() -> Vec<SourcePref> {
    prefs(&[("ytm", true), ("mv", true)])
}

pub fn default_lyric_sources() -> Vec<SourcePref> {
    prefs(&[("lrclib", true), ("ytm", true), ("lrcred", true), ("kugou", true)])
}

/// Keeps the saved order and switches, drops unknown ids and appends new ones with their
/// default switch (add-ons default to off).
pub fn merge_sources(saved: &[SourcePref], known: &[SourcePref]) -> Vec<SourcePref> {
    let mut out: Vec<SourcePref> = Vec::new();
    for s in saved {
        if known.iter().any(|k| k.id == s.id) && !out.iter().any(|o| o.id == s.id) {
            out.push(s.clone());
        }
    }
    for k in known {
        if !out.iter().any(|s| s.id == k.id) {
            out.push(SourcePref { id: k.id.clone(), enabled: k.enabled });
        }
    }
    out
}

/// Colours offered for the accent and the seek bar.
pub const ACCENTS: [&str; 8] = ["#ff5470", "#e5484d", "#f76b15", "#f5b800", "#30a46c", "#00a2c7", "#3e7bfa", "#8e4ec6"];

pub const EQ_BANDS: [u32; 10] = [31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];

impl Default for Settings {
    fn default() -> Self {
        Settings {
            normalize: true,
            level: false,
            level_strength: 50.0,
            quality: 0,
            eq_enabled: false,
            eq: vec![0.0; EQ_BANDS.len()],
            mono: false,
            device: "auto".into(),
            volume: 80.0,
            end_action: 2,
            repeat_one: false,
            sidebar_open: true,
            discord: true,
            close_to_tray: true,
            stream_sources: default_stream_sources(),
            play_as_is: false,
            lyric_sources: default_lyric_sources(),
            prefer_synced: true,
            theme: 0,
            pip_rect: None,
            language: 0,
            accent: ACCENTS[0].into(),
            seek: String::new(),
            check_updates: true,
            dismissed_update: String::new(),
            pl_sort: 0,
            login_browser: String::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SavedPlaylist {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub thumb: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Saved {
    pub settings: Settings,
    pub recent: Vec<SavedPlaylist>,
    pub pinned: Vec<SavedPlaylist>,
}

const MAX_RECENT: usize = 20;

fn accounts_path() -> PathBuf {
    config_dir().join("accounts.json")
}

fn state_path() -> PathBuf {
    config_dir().join("state.json")
}

pub fn account_cookie_path(id: &str) -> PathBuf {
    config_dir().join("accounts").join(format!("{id}.txt"))
}

/// Reads a JSON file. A file that exists but cannot be read as JSON is kept as
/// `<name>.json.broken` (instead of being overwritten by the defaults on the next save).
fn read_json<T: serde::de::DeserializeOwned + Default>(path: &PathBuf) -> T {
    let Ok(text) = std::fs::read_to_string(path) else { return T::default() };
    match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            let _ = std::fs::copy(path, path.with_extension("json.broken"));
            T::default()
        }
    }
}

fn write_json<T: Serialize>(path: &PathBuf, v: &T) {
    let _ = std::fs::create_dir_all(config_dir());
    if let Ok(text) = serde_json::to_string_pretty(v) {
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

impl Accounts {
    /// Loads accounts.json, migrating the single cookies.txt of v0.1 into an account.
    pub fn load() -> Self {
        let mut a: Accounts = read_json(&accounts_path());
        let legacy = config_dir().join("cookies.txt");
        if legacy.is_file() {
            let id = new_id();
            let dst = account_cookie_path(&id);
            let _ = std::fs::create_dir_all(dst.parent().unwrap());
            if std::fs::rename(&legacy, &dst).is_ok() {
                a.accounts.push(Account { id: id.clone(), ..Default::default() });
                a.active = id;
                a.save();
            }
        }
        a.accounts.retain(|x| account_cookie_path(&x.id).is_file());
        if !a.accounts.iter().any(|x| x.id == a.active) {
            a.active = a.accounts.first().map(|x| x.id.clone()).unwrap_or_default();
        }
        set_active_account(&a.active);
        a
    }

    pub fn save(&self) {
        write_json(&accounts_path(), self);
    }

    pub fn set_active(&mut self, id: &str) {
        self.active = id.to_string();
        set_active_account(id);
        self.save();
    }

    /// Removes an account and deletes its cookies.
    pub fn remove(&mut self, id: &str) {
        let _ = std::fs::remove_file(account_cookie_path(id));
        self.accounts.retain(|a| a.id != id);
        if self.active == id {
            let next = self.accounts.first().map(|a| a.id.clone()).unwrap_or_default();
            self.set_active(&next);
        } else {
            self.save();
        }
    }
}

pub fn new_id() -> String {
    format!("a{}", now_secs())
}

impl Saved {
    pub fn load() -> Self {
        let mut s: Saved = read_json(&state_path());
        s.settings.eq.resize(EQ_BANDS.len(), 0.0);
        s
    }

    pub fn save(&self) {
        write_json(&state_path(), self);
    }

    /// Forgets a deleted playlist (recent and pinned).
    pub fn forget(&mut self, id: &str) {
        self.recent.retain(|p| p.id != id);
        self.pinned.retain(|p| p.id != id);
    }

    pub fn add_recent(&mut self, p: SavedPlaylist) {
        self.recent.retain(|r| r.id != p.id);
        if let Some(pin) = self.pinned.iter_mut().find(|r| r.id == p.id) {
            *pin = p.clone();
        }
        self.recent.insert(0, p);
        self.recent.truncate(MAX_RECENT);
    }

    pub fn is_pinned(&self, id: &str) -> bool {
        self.pinned.iter().any(|p| p.id == id)
    }

    pub fn toggle_pin(&mut self, p: SavedPlaylist) -> bool {
        if self.is_pinned(&p.id) {
            self.pinned.retain(|r| r.id != p.id);
            false
        } else {
            self.pinned.push(p);
            true
        }
    }

    /// Sidebar list: pinned first, then recently played.
    pub fn sidebar(&self) -> Vec<(SavedPlaylist, bool)> {
        let mut v: Vec<(SavedPlaylist, bool)> = self.pinned.iter().map(|p| (p.clone(), true)).collect();
        v.extend(self.recent.iter().filter(|r| !self.is_pinned(&r.id)).map(|r| (r.clone(), false)));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_json_is_kept() {
        let dir = std::env::temp_dir().join(format!("ktune-store-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        std::fs::write(&path, "{ not json").unwrap();
        let s: Saved = read_json(&path);
        assert!(s.recent.is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("state.json.broken")).unwrap(), "{ not json");
        // A missing file is simply the defaults.
        let _: Saved = read_json(&dir.join("missing.json"));
        assert!(!dir.join("missing.json.broken").exists());
        std::fs::write(&path, "\u{feff}{\"recent\":[{\"id\":\"VL1\"}]}").unwrap();
        let s: Saved = read_json(&path);
        assert_eq!(s.recent[0].id, "VL1");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
