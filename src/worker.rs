//! Background API thread: login, library, playlists and search.

use crate::auth::{config_dir, CookieJar};
use crate::store::{account_cookie_path, new_id, Account, Accounts};
use crate::resolver::Stream;
use crate::thumbs::ThumbTarget;
use crate::ytm::{ApiError, Client, HomeShelf, Playlist, PlaylistPage, Track};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub enum ApiCmd {
    Init,
    /// Try the saved login again now (YouTube Music could not be reached before).
    RetryLogin,
    /// Stop retrying and show the login screen.
    ShowLogin,
    LoginCookie(String),
    LoginBrowser(String),
    /// Cookies from the "log in with the browser" flow.
    LoginJar(crate::auth::CookieJar),
    SwitchAccount(String),
    RemoveAccount(String),
    LoadLibrary,
    LoadHome,
    LoadPlaylist { req: u64, browse_id: String },
    Search { req: u64, query: String },
    Radio { seed: u64, video_id: String },
    Loudness(String),
    /// View count (and loudness) of a song for the details panel.
    Views(String),
    /// New private playlist (optionally with songs); `open` shows it afterwards.
    PlaylistCreate { title: String, video_ids: Vec<String>, open: bool },
    PlaylistDelete { browse_id: String },
    /// Edits a playlist on YouTube Music; `done` is shown as a toast when it worked.
    PlaylistEdit { browse_id: String, edits: Vec<crate::ytm::PlaylistEdit>, done: String },
    /// The user's playlists a song can be added to.
    AddOptions { video_id: String },
    /// The artists of a song whose list entry did not link to them.
    Artists { video_id: String },
    /// Everything of a shelf of the artist page.
    ShelfAll { req: u64, shelf: usize, more: (String, String) },
}

pub enum MpvMsg {
    Pos(f64),
    Duration(f64),
    Pause(bool),
    Idle(bool),
    PlaylistPos(i64),
    Loading(bool),
    /// reason: 0=eof 2=stop 3=quit 4=error 5=redirect
    EndFile(i32),
}

#[derive(Clone, Debug)]
pub struct Comment {
    pub author: String,
    pub text: String,
    pub likes: String,
    pub time: String,
}

pub enum UiMsg {
    NeedLogin { msg: String, accounts: Accounts },
    /// YouTube Music cannot be reached: the saved login is kept and tried again soon.
    Offline { msg: String, accounts: Accounts },
    /// Adding an account failed (the current session, if any, stays active).
    LoginFailed(String),
    LoggedIn { name: String, accounts: Accounts },
    Busy(bool),
    Status(String),
    Toast(String),
    Library(Vec<Playlist>),
    Home(Vec<HomeShelf>),
    Page { req: u64, browse_id: String, page: PlaylistPage },
    PageError { req: u64, msg: String },
    Results { req: u64, tracks: Vec<Track> },
    Radio { seed: u64, tracks: Vec<Track> },
    Lyrics { video_id: String, lyrics: Option<crate::lyrics::Lyrics> },
    Loudness { video_id: String, db: Option<f64> },
    Views { video_id: String, views: Option<u64> },
    PlaylistCreated { browse_id: String, title: String, open: bool },
    PlaylistDeleted { browse_id: String },
    PlaylistChanged { browse_id: String },
    /// An edit was refused: the shown playlist may differ from YouTube Music now.
    PlaylistEditFailed { browse_id: String, msg: String },
    AddOptions { video_id: String, result: Result<Vec<(String, String)>, String> },
    Artists { video_id: String, result: Result<Vec<(String, String)>, String> },
    ShelfAll { req: u64, shelf: usize, result: Result<Vec<crate::ytm::HomeItem>, String> },
    Comments { video_id: String, result: Result<Vec<Comment>, String> },
    Thumb { target: ThumbTarget, url: String, buf: SharedPixelBuffer<Rgba8Pixel> },
    /// Not loaded: `failed` = download / decode error, otherwise skipped (row far away).
    ThumbSkipped { target: ThumbTarget, url: String, size: u32, failed: bool },
    Resolved { video_id: String, quality: u8, result: Result<Stream, String> },
    Mpv(MpvMsg),
}

pub type Poster = Arc<dyn Fn(UiMsg) + Send + Sync>;

/// Locate yt-dlp. A bundled "onedir" build (lib/yt-dlp/) is preferred because it starts
/// ~10x faster than the single-file executable; otherwise fall back to PATH.
pub fn ytdlp_path() -> PathBuf {
    static CACHE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let name = if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" };
            let mut dirs = Vec::new();
            if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
                dirs.push(dir.join("lib").join("yt-dlp"));
                dirs.push(dir.join("yt-dlp"));
                dirs.push(dir.join("lib"));
                // K-tune.app/Contents/MacOS/k-tune → K-tune.app/Contents/Resources/yt-dlp
                if cfg!(target_os = "macos") {
                    dirs.push(dir.join("..").join("Resources").join("yt-dlp"));
                }
                dirs.push(dir);
            }
            if cfg!(debug_assertions) {
                dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lib").join("yt-dlp"));
            }
            dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file()).unwrap_or_else(|| PathBuf::from(name))
        })
        .clone()
}

pub fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

fn import_from_browser(browser: &str) -> Result<CookieJar, String> {
    std::fs::create_dir_all(config_dir()).map_err(|e| e.to_string())?;
    let tmp = config_dir().join("browser-import.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut cmd = Command::new(ytdlp_path());
    cmd.args(["--ignore-config", "--no-warnings", "--cookies-from-browser", browser, "--cookies"]).arg(&tmp);
    hide_console(&mut cmd);
    // yt-dlp exits with "no URL" but still writes the cookie jar it loaded from the browser.
    let out = cmd.output().map_err(|e| tr!("yt-dlp を起動できません（インストールされていますか？）: {e}", "Cannot start yt-dlp (is it installed?): {e}", "تعذّر تشغيل yt-dlp (هل هو مثبّت؟): {e}", "Ne eblas lanĉi yt-dlp (ĉu ĝi estas instalita?): {e}"))?;
    let text = std::fs::read_to_string(&tmp);
    let _ = std::fs::remove_file(&tmp); // contains every cookie of the browser – never keep it
    let mut jar = match text {
        Ok(t) => CookieJar::parse_netscape(&t),
        Err(_) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let line = err.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("").trim().to_string();
            return Err(tr!("{browser} から Cookie を読み込めませんでした。{line}", "Could not read the cookies from {browser}. {line}", "تعذّرت قراءة ملفات تعريف الارتباط من {browser}. {line}", "Ne eblis legi la kuketojn el {browser}. {line}"));
        }
    };
    jar.retain_youtube();
    if jar.sapisid().is_none() {
        return Err(tr!("{browser} に YouTube のログイン情報が見つかりませんでした。ブラウザで music.youtube.com にログインしてから再試行してください。", "No YouTube login found in {browser}. Log in to music.youtube.com in the browser and try again.", "لم يُعثر على تسجيل دخول YouTube في {browser}. سجّل الدخول إلى music.youtube.com في المتصفح ثم حاول مجددًا.", "Neniu YouTube-ensaluto trovita en {browser}. Ensalutu al music.youtube.com en la retumilo kaj reprovu."));
    }
    Ok(jar)
}

fn short_count(n: u64) -> String {
    if !crate::i18n::ja() {
        let f = |v: f64, unit: &str| format!("{v:.1}{unit}").replace(&format!(".0{unit}"), unit);
        return match n {
            0 => String::new(),
            1..=999 => n.to_string(),
            1_000..=999_999 => f(n as f64 / 1e3, "K"),
            1_000_000..=999_999_999 => f(n as f64 / 1e6, "M"),
            _ => f(n as f64 / 1e9, "B"),
        };
    }
    match n {
        0 => String::new(),
        1..=9_999 => n.to_string(),
        10_000..=99_999_999 => format!("{:.1}万", n as f64 / 10_000.0).replace(".0万", "万"),
        _ => format!("{:.1}億", n as f64 / 100_000_000.0).replace(".0億", "億"),
    }
}

/// Top comments of a video: InnerTube directly (~1 s); yt-dlp (~4 s, it resolves the whole
/// video first) only when that fails, since the comment API changes from time to time.
pub fn spawn_comments(video_id: String, post: Poster) {
    std::thread::spawn(move || {
        if let Ok(list) = crate::ytm::video_comments(&video_id, 2) {
            let comments = list.into_iter().map(|(author, text, likes, time)| Comment { author, text, likes, time }).collect();
            post(UiMsg::Comments { video_id, result: Ok(comments) });
            return;
        }
        let mut cmd = Command::new(ytdlp_path());
        cmd.args(["--ignore-config", "--no-warnings", "--no-playlist", "--skip-download", "-j", "--get-comments"]);
        cmd.args(["--extractor-args", "youtube:max_comments=40,40,0,0;comment_sort=top"]);
        cmd.arg(format!("https://www.youtube.com/watch?v={video_id}"));
        hide_console(&mut cmd);
        let result = match cmd.output() {
            Ok(out) if out.status.success() => serde_json::from_slice::<serde_json::Value>(&out.stdout)
                .map_err(|e| e.to_string())
                .map(|v| {
                    v["comments"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter(|c| c["parent"].as_str().unwrap_or("root") == "root")
                                .map(|c| Comment {
                                    author: c["author"].as_str().unwrap_or_default().to_string(),
                                    text: c["text"].as_str().unwrap_or_default().to_string(),
                                    likes: short_count(c["like_count"].as_u64().unwrap_or(0)),
                                    time: c["_time_text"].as_str().unwrap_or_default().to_string(),
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                }),
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                Err(err.lines().rev().find(|l| l.contains("ERROR")).map(|l| l.trim().to_string()).unwrap_or_else(|| tr!("取得に失敗しました", "Could not load", "تعذّر التحميل", "Ne eblis ŝargi")))
            }
            Err(e) => Err(tr!("yt-dlp を起動できません: {e}", "Cannot start yt-dlp: {e}", "تعذّر تشغيل yt-dlp: {e}", "Ne eblas lanĉi yt-dlp: {e}")),
        };
        post(UiMsg::Comments { video_id, result });
    });
}

/// Folder for downloaded songs (Music/K-tune).
pub fn download_dir() -> PathBuf {
    dirs::audio_dir().or_else(dirs::download_dir).unwrap_or_else(|| PathBuf::from(".")).join("K-tune")
}

/// Download the audio stream of a song (original format; no ffmpeg needed).
pub fn spawn_download(track: Track, post: Poster) {
    std::thread::spawn(move || {
        let dir = download_dir();
        let _ = std::fs::create_dir_all(&dir);
        let mut cmd = Command::new(ytdlp_path());
        cmd.args(["--ignore-config", "--no-warnings", "--no-playlist", "--no-progress"]);
        cmd.args(["-f", "bestaudio[ext=m4a]/bestaudio/best", "--print", "after_move:filepath", "-o"]);
        cmd.arg(dir.join("%(artist,uploader)s - %(title)s.%(ext)s"));
        cmd.arg(format!("https://music.youtube.com/watch?v={}", track.video_id));
        hide_console(&mut cmd);
        let msg = match cmd.output() {
            Ok(out) if out.status.success() => tr!("ダウンロードしました: {}（{}）", "Downloaded: {} ({})", "تم التنزيل: {} ({})", "Elŝutita: {} ({})", track.title, dir.display()),
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                let line = err.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("").trim().to_string();
                tr!("ダウンロードに失敗しました: {} {line}", "Download failed: {} {line}", "فشل التنزيل: {} {line}", "Elŝuto malsukcesis: {} {line}", track.title)
            }
            Err(e) => tr!("yt-dlp を起動できません: {e}", "Cannot start yt-dlp: {e}", "تعذّر تشغيل yt-dlp: {e}", "Ne eblas lanĉi yt-dlp: {e}"),
        };
        post(UiMsg::Toast(msg));
    });
}

/// When to try the saved login again after YouTube Music could not be reached.
#[derive(Default)]
struct Retry {
    at: Option<Instant>,
    tries: u32,
}

impl Retry {
    /// 2, 4, 8, 16, then every 30 seconds.
    fn delay(tries: u32) -> Duration {
        Duration::from_secs((2u64 << tries.min(4)).min(30))
    }

    fn schedule(&mut self) {
        self.at = Some(Instant::now() + Self::delay(self.tries));
        self.tries += 1;
    }
}

/// The next command; a due login retry counts as one. None once the app is closing.
fn next_cmd(rx: &Receiver<ApiCmd>, retry: &Retry) -> Option<ApiCmd> {
    let Some(at) = retry.at else { return rx.recv().ok() };
    match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
        Ok(c) => Some(c),
        Err(RecvTimeoutError::Timeout) => Some(ApiCmd::RetryLogin),
        Err(RecvTimeoutError::Disconnected) => None,
    }
}

pub fn spawn(rx: Receiver<ApiCmd>, post: Poster) {
    std::thread::Builder::new()
        .name("api".into())
        .spawn(move || {
            let mut client: Option<Client> = None;
            let mut accounts = Accounts::default();
            let mut retry = Retry::default();
            let demo = cfg!(debug_assertions) && std::env::var_os("KTUNE_DEMO").is_some();

            // Log in with the active account's saved cookies.
            let login_active = |accounts: &mut Accounts, client: &mut Option<Client>, retry: &mut Retry| -> bool {
                *client = None;
                retry.at = None;
                if accounts.active.is_empty() {
                    post(UiMsg::NeedLogin { msg: String::new(), accounts: accounts.clone() });
                    return false;
                }
                let r = CookieJar::load_from(&account_cookie_path(&accounts.active))
                    .ok_or_else(|| tr!("保存されたログイン情報を読み込めません。", "Could not read the saved login.", "تعذّرت قراءة بيانات تسجيل الدخول المحفوظة.", "Ne eblas legi la konservitan ensaluton.").to_string())
                    .and_then(|jar| Client::new(&jar))
                    .map_err(ApiError::LoggedOut)
                    .and_then(|c| c.account_info().map(|n| (c, n)));
                match r {
                    Ok((c, (name, photo))) => {
                        let active = accounts.active.clone();
                        if let Some(a) = accounts.accounts.iter_mut().find(|a| a.id == active) {
                            if a.name != name || a.photo != photo {
                                a.name = name.clone();
                                a.photo = photo;
                                accounts.save();
                            }
                        }
                        *client = Some(c);
                        retry.tries = 0;
                        post(UiMsg::LoggedIn { name, accounts: accounts.clone() });
                        true
                    }
                    // No network (yet), e.g. right after the PC started: that does not make
                    // the login invalid, so do not ask for a new one.
                    Err(ApiError::Other(msg)) => {
                        retry.schedule();
                        post(UiMsg::Offline { msg, accounts: accounts.clone() });
                        false
                    }
                    Err(ApiError::LoggedOut(e)) => {
                        retry.tries = 0;
                        post(UiMsg::NeedLogin { msg: e, accounts: accounts.clone() });
                        false
                    }
                }
            };

            // Add (or refresh) an account from new cookies and make it active.
            let add_account = |jar: CookieJar, accounts: &mut Accounts, client: &mut Option<Client>| -> Result<(), String> {
                let c = Client::new(&jar)?;
                let (name, photo) = c.account_info()?;
                let id = accounts
                    .accounts
                    .iter()
                    .find(|a| a.name == name)
                    .map(|a| a.id.clone())
                    .unwrap_or_else(|| {
                        let mut id = new_id();
                        while accounts.accounts.iter().any(|a| a.id == id) {
                            id.push('x');
                        }
                        accounts.accounts.push(Account { id: id.clone(), name: name.clone(), photo: String::new() });
                        id
                    });
                if let Some(a) = accounts.accounts.iter_mut().find(|a| a.id == id) {
                    a.photo = photo;
                }
                jar.save_to(&account_cookie_path(&id))?;
                accounts.set_active(&id);
                *client = Some(c);
                post(UiMsg::LoggedIn { name, accounts: accounts.clone() });
                if jar.device_bound() {
                    post(UiMsg::Toast(tr!("このログインはブラウザに結びつけられているため、数時間で切れることがあります。切れたときは、別のブラウザ（Firefox など）から取り込んでください。", "This login is tied to the browser, so it may expire within hours. If it does, import the login from another browser such as Firefox.", "تسجيل الدخول هذا مرتبط بالمتصفح، وقد تنتهي صلاحيته خلال ساعات. إذا حدث ذلك، فاستورد تسجيل الدخول من متصفح آخر مثل Firefox.", "Ĉi tiu ensaluto estas ligita al la retumilo, do ĝi eble eksvalidiĝos post kelkaj horoj. Se tio okazos, importu la ensaluton el alia retumilo, ekzemple Firefox.").into()));
                }
                Ok(())
            };

            let load_lists = |client: &Option<Client>| {
                let Some(c) = client else { return };
                match c.library_playlists() {
                    Ok(p) => post(UiMsg::Library(p)),
                    Err(e) => post(UiMsg::Toast(tr!("ライブラリの取得に失敗: {e}", "Could not load the library: {e}", "تعذّر تحميل المكتبة: {e}", "Ne eblis ŝargi la bibliotekon: {e}"))),
                }
                match c.home() {
                    Ok(h) => post(UiMsg::Home(h)),
                    Err(e) => post(UiMsg::Toast(tr!("ホームの取得に失敗: {e}", "Could not load the home page: {e}", "تعذّر تحميل الصفحة الرئيسية: {e}", "Ne eblis ŝargi la hejmpaĝon: {e}"))),
                }
            };

            while let Some(cmd) = next_cmd(&rx, &retry) {
                match cmd {
                    // Debug builds only: KTUNE_DEMO=1 skips login and shows public playlists.
                    ApiCmd::Init if demo => {
                        let c = Client::anonymous();
                        post(UiMsg::LoggedIn { name: tr!("デモモード（未ログイン）", "Demo mode (not logged in)", "الوضع التجريبي (دون تسجيل دخول)", "Demonstra reĝimo (ne ensalutinta)").into(), accounts: accounts.clone() });
                        let pl = |id: &str, title: &str| Playlist {
                            browse_id: id.into(),
                            title: title.into(),
                            subtitle: tr!("公開プレイリスト", "Public playlist", "قائمة تشغيل عامة", "Publika ludlisto").into(),
                            thumbs: vec![],
                        };
                        post(UiMsg::Library(vec![
                            pl("VLPLIyWtPwrYr7Yqqj0-n0Sc4tPlaYSfoeGS", "J-POP 名曲"),
                            pl("VLPLH8SlvExlZpHM8GWkHxZzC9ioEvwih4h_", "J-POP ヒット"),
                        ]));
                        match c.home() {
                            Ok(h) => post(UiMsg::Home(h)),
                            Err(e) => post(UiMsg::Toast(tr!("ホームの取得に失敗: {e}", "Could not load the home page: {e}", "تعذّر تحميل الصفحة الرئيسية: {e}", "Ne eblis ŝargi la hejmpaĝon: {e}"))),
                        }
                        client = Some(c);
                    }
                    ApiCmd::Init => {
                        accounts = Accounts::load();
                        if login_active(&mut accounts, &mut client, &mut retry) {
                            load_lists(&client);
                        }
                    }
                    // (A click may arrive after an automatic retry already worked.)
                    ApiCmd::RetryLogin => {
                        if retry.at.is_some() && login_active(&mut accounts, &mut client, &mut retry) {
                            load_lists(&client);
                        }
                    }
                    ApiCmd::ShowLogin => {
                        if retry.at.is_some() {
                            retry = Retry::default();
                            post(UiMsg::NeedLogin { msg: String::new(), accounts: accounts.clone() });
                        }
                    }
                    ApiCmd::LoginCookie(text) => {
                        post(UiMsg::Busy(true));
                        post(UiMsg::Status(tr!("確認中…", "Checking…", "جارٍ التحقق…", "Kontrolante…").into()));
                        let mut jar = CookieJar::parse_any(&text);
                        jar.retain_youtube();
                        match add_account(jar, &mut accounts, &mut client) {
                            Ok(()) => load_lists(&client),
                            Err(msg) => post(UiMsg::LoginFailed(msg)),
                        }
                    }
                    ApiCmd::LoginJar(jar) => {
                        post(UiMsg::Busy(true));
                        post(UiMsg::Status(tr!("確認中…", "Checking…", "جارٍ التحقق…", "Kontrolante…").into()));
                        match add_account(jar, &mut accounts, &mut client) {
                            Ok(()) => load_lists(&client),
                            Err(msg) => post(UiMsg::LoginFailed(msg)),
                        }
                    }
                    ApiCmd::LoginBrowser(browser) => {
                        post(UiMsg::Busy(true));
                        post(UiMsg::Status(tr!("{browser} から取り込み中…", "Importing from {browser}…", "جارٍ الاستيراد من {browser}…", "Importante el {browser}…")));
                        match import_from_browser(&browser).and_then(|jar| add_account(jar, &mut accounts, &mut client)) {
                            Ok(()) => load_lists(&client),
                            Err(msg) => post(UiMsg::LoginFailed(msg)),
                        }
                    }
                    ApiCmd::SwitchAccount(id) => {
                        if accounts.accounts.iter().any(|a| a.id == id) {
                            accounts.set_active(&id);
                            if login_active(&mut accounts, &mut client, &mut retry) {
                                load_lists(&client);
                            }
                        }
                    }
                    ApiCmd::RemoveAccount(id) => {
                        let was_active = accounts.active == id;
                        accounts.remove(&id);
                        if was_active {
                            if login_active(&mut accounts, &mut client, &mut retry) {
                                load_lists(&client);
                            }
                        } else if let Some(c) = &client {
                            let name = c.account_info().map(|i| i.0).unwrap_or_default();
                            post(UiMsg::LoggedIn { name, accounts: accounts.clone() });
                        }
                    }
                    ApiCmd::PlaylistCreate { title, video_ids, open } => {
                        let Some(c) = &client else { continue };
                        match c.create_playlist(&title, &video_ids) {
                            Ok(id) => {
                                post(UiMsg::PlaylistCreated { browse_id: format!("VL{id}"), title, open });
                                if let Ok(p) = c.library_playlists() {
                                    post(UiMsg::Library(p));
                                }
                            }
                            Err(e) => post(UiMsg::Toast(e)),
                        }
                    }
                    ApiCmd::PlaylistDelete { browse_id } => {
                        let Some(c) = &client else { continue };
                        match c.delete_playlist(&browse_id) {
                            Ok(()) => {
                                post(UiMsg::PlaylistDeleted { browse_id });
                                if let Ok(p) = c.library_playlists() {
                                    post(UiMsg::Library(p));
                                }
                            }
                            Err(e) => post(UiMsg::Toast(tr!("プレイリストを削除できませんでした: {e}", "Could not delete the playlist: {e}", "تعذّر حذف قائمة التشغيل: {e}", "Ne eblis forigi la ludliston: {e}"))),
                        }
                    }
                    ApiCmd::PlaylistEdit { browse_id, edits, done } => {
                        let Some(c) = &client else { continue };
                        match c.edit_playlist(&browse_id, &edits) {
                            Ok(()) => {
                                if !done.is_empty() {
                                    post(UiMsg::Toast(done));
                                }
                                // Added songs get their entry ids from YouTube: reload if shown.
                                if edits.iter().any(|e| matches!(e, crate::ytm::PlaylistEdit::Add { .. })) {
                                    post(UiMsg::PlaylistChanged { browse_id });
                                }
                            }
                            Err(msg) => post(UiMsg::PlaylistEditFailed { browse_id, msg }),
                        }
                    }
                    ApiCmd::AddOptions { video_id } => {
                        let result = match &client {
                            Some(c) => c.add_to_playlist_options(&video_id),
                            None => Err(tr!("ログインが必要です", "You need to log in", "يلزم تسجيل الدخول", "Vi devas ensaluti")),
                        };
                        post(UiMsg::AddOptions { video_id, result });
                    }
                    ApiCmd::Artists { video_id } => {
                        let result = client.get_or_insert_with(Client::anonymous).artists_of(&video_id);
                        post(UiMsg::Artists { video_id, result });
                    }
                    ApiCmd::ShelfAll { req, shelf, more } => {
                        let result = client.get_or_insert_with(Client::anonymous).shelf_items(&more);
                        post(UiMsg::ShelfAll { req, shelf, result });
                    }
                    ApiCmd::LoadLibrary => {
                        if let Some(c) = &client {
                            match c.library_playlists() {
                                Ok(p) => post(UiMsg::Library(p)),
                                Err(e) => post(UiMsg::Toast(tr!("ライブラリの取得に失敗: {e}", "Could not load the library: {e}", "تعذّر تحميل المكتبة: {e}", "Ne eblis ŝargi la bibliotekon: {e}"))),
                            }
                        }
                    }
                    ApiCmd::LoadHome => {
                        if let Some(c) = &client {
                            match c.home() {
                                Ok(h) => post(UiMsg::Home(h)),
                                Err(e) => post(UiMsg::Toast(tr!("ホームの取得に失敗: {e}", "Could not load the home page: {e}", "تعذّر تحميل الصفحة الرئيسية: {e}", "Ne eblis ŝargi la hejmpaĝon: {e}"))),
                            }
                        }
                    }
                    ApiCmd::LoadPlaylist { req, browse_id } => {
                        let Some(c) = &client else { continue };
                        match c.playlist(&browse_id) {
                            Ok(page) => post(UiMsg::Page { req, browse_id, page }),
                            Err(msg) => post(UiMsg::PageError { req, msg }),
                        }
                    }
                    ApiCmd::Search { req, query } => {
                        let c = client.get_or_insert_with(Client::anonymous);
                        match c.search_songs(&query) {
                            Ok(tracks) => post(UiMsg::Results { req, tracks }),
                            Err(e) => {
                                post(UiMsg::Results { req, tracks: vec![] });
                                post(UiMsg::Toast(tr!("検索に失敗しました: {e}", "Search failed: {e}", "فشل البحث: {e}", "Serĉo malsukcesis: {e}")));
                            }
                        }
                    }
                    ApiCmd::Radio { seed, video_id } => {
                        let c = client.get_or_insert_with(Client::anonymous);
                        let tracks = c.radio(&video_id).unwrap_or_default();
                        post(UiMsg::Radio { seed, tracks });
                    }
                    ApiCmd::Loudness(video_id) | ApiCmd::Views(video_id) => {
                        let (db, views) = client.as_ref().map(|c| c.player_info(&video_id)).unwrap_or((None, None));
                        post(UiMsg::Views { video_id: video_id.clone(), views });
                        post(UiMsg::Loudness { video_id, db });
                    }
                }
            }
        })
        .expect("spawn api thread");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_retries() {
        let secs: Vec<u64> = (0..7).map(|n| Retry::delay(n).as_secs()).collect();
        assert_eq!(secs, [2, 4, 8, 16, 30, 30, 30]);

        let (tx, rx) = std::sync::mpsc::channel();
        let due = Retry { at: Some(Instant::now()), tries: 1 };
        assert!(matches!(next_cmd(&rx, &due), Some(ApiCmd::RetryLogin)));
        // Other commands are still handled while a retry is pending.
        tx.send(ApiCmd::LoadHome).unwrap();
        let later = Retry { at: Some(Instant::now() + Duration::from_secs(60)), tries: 1 };
        assert!(matches!(next_cmd(&rx, &later), Some(ApiCmd::LoadHome)));
        drop(tx);
        assert!(next_cmd(&rx, &later).is_none());
    }
}
