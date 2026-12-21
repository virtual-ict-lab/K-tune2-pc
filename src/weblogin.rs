//! "Log in with the browser": opens Chrome / Edge / Brave (the user's pick) with a throwaway profile on the YouTube
//! Music sign-in page. While the user signs in the browser is a plain one – Google refuses to sign
//! in browsers that are remote controlled ("This browser or app may not be secure"). Once the
//! window shows YouTube Music (or the user closed it) the browser is closed, the same profile is
//! reopened headless with the DevTools protocol and the youtube.com cookies are read from it.
//! The profile (and with it every cookie of that browser session) is deleted afterwards; only the
//! youtube.com cookies end up in K-tune's account file.

use crate::auth::{config_dir, Cookie, CookieJar};
use serde_json::{json, Value};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};


/// The sign-in link of music.youtube.com's own "Sign in" button.
const SIGN_IN: &str = "https://accounts.google.com/ServiceLogin?ltmpl=music&service=youtube&passive=true&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26next%3Dhttps%253A%252F%252Fmusic.youtube.com%252F";
/// Chrome on Windows ties a new Google login to this PC's TPM (Device Bound Session Credentials).
/// Only that browser profile can then renew the login, so the cookies we take from it would stop
/// working after an hour or two. Switched off for the throwaway profile to get a normal login.
const UNBOUND: &str = "--disable-features=EnableBoundSessionCredentials,DeviceBoundSessions";
const GIVE_UP: Duration = Duration::from_secs(15 * 60);

static RUNNING: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);

pub fn running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// Asks a running login to stop (the browser window is closed).
pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

fn profile_dir() -> PathBuf {
    config_dir().join("login-browser")
}

/// Installed Chromium based browsers, preferred first: (name shown to the user, executable).
pub fn browsers() -> Vec<(&'static str, PathBuf)> {
    #[cfg(windows)]
    let candidates: Vec<(&'static str, PathBuf)> = {
        let bases: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .iter()
            .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
            .collect();
        [
            ("Chrome", r"Google\Chrome\Application\chrome.exe"),
            ("Edge", r"Microsoft\Edge\Application\msedge.exe"),
            ("Brave", r"BraveSoftware\Brave-Browser\Application\brave.exe"),
        ]
        .iter()
        .flat_map(|(name, rel)| bases.iter().map(move |b| (*name, b.join(rel))))
        .collect()
    };
    #[cfg(target_os = "macos")]
    let candidates: Vec<(&'static str, PathBuf)> = {
        let mut roots = vec![PathBuf::from("/Applications")];
        if let Some(home) = dirs::home_dir() {
            roots.push(home.join("Applications"));
        }
        [
            ("Chrome", "Google Chrome.app/Contents/MacOS/Google Chrome"),
            ("Edge", "Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
            ("Brave", "Brave Browser.app/Contents/MacOS/Brave Browser"),
            ("Chromium", "Chromium.app/Contents/MacOS/Chromium"),
        ]
        .iter()
        .flat_map(|(name, app)| roots.iter().map(move |r| (*name, r.join(app))))
        .collect()
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let candidates: Vec<(&'static str, PathBuf)> = {
        let dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
        [
            ("Chrome", "google-chrome"),
            ("Chrome", "google-chrome-stable"),
            ("Chromium", "chromium"),
            ("Chromium", "chromium-browser"),
            ("Edge", "microsoft-edge"),
            ("Brave", "brave-browser"),
        ]
        .iter()
        .flat_map(|(name, exe)| dirs.iter().map(move |d| (*name, d.join(exe))))
        .collect()
    };
    let mut found: Vec<(&'static str, PathBuf)> = Vec::new();
    for (name, path) in candidates {
        if path.is_file() && !found.iter().any(|(n, _)| *n == name) {
            found.push((name, path));
        }
    }
    found
}

/// The browser the user picked (by name), else the first installed one.
fn find_browser(choice: &str) -> Option<PathBuf> {
    let mut all = browsers();
    let i = all.iter().position(|(n, _)| *n == choice).unwrap_or(0);
    (i < all.len()).then(|| all.swap_remove(i).1)
}

/// True while a browser has the profile open (it keeps "lockfile" open exclusively). Edge may
/// relaunch itself right after starting, so the process we started is no sign of it.
fn profile_in_use(dir: &Path) -> bool {
    #[cfg(windows)]
    {
        let lock = dir.join("lockfile");
        lock.exists() && std::fs::remove_file(&lock).is_err()
    }
    #[cfg(unix)]
    {
        let Ok(target) = std::fs::read_link(dir.join("SingletonLock")) else { return false };
        let pid = target.to_string_lossy().rsplit('-').next().and_then(|p| p.parse::<i32>().ok());
        // SAFETY: signal 0 only checks that the process exists.
        pid.is_some_and(|pid| unsafe { libc::kill(pid, 0) } == 0)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = dir;
        false
    }
}

/// Removes the throwaway profile; the browser may hold its files for a moment after exiting.
fn remove_profile(dir: &Path) {
    for _ in 0..20 {
        if !dir.exists() || std::fs::remove_dir_all(dir).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Deletes the throwaway profile when the login ends, however it ends.
struct Profile(PathBuf);

impl Drop for Profile {
    fn drop(&mut self) {
        remove_profile(&self.0);
    }
}

struct Browser {
    child: Child,
    ws: Option<WebSocket<TcpStream>>,
    next_id: u64,
}

impl Browser {
    fn launch(exe: &Path, profile: &Path, args: &[&str]) -> Result<Self, String> {
        let mut cmd = Command::new(exe);
        cmd.arg(format!("--user-data-dir={}", profile.display()))
            // Without the last one Edge restarts itself as another process when started by an app.
            .args(["--no-first-run", "--no-default-browser-check", "--disable-sync", "--edge-skip-compat-layer-relaunch", UNBOUND])
            .args(if cfg!(target_os = "macos") { &["--use-mock-keychain"][..] } else { &[] })
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = cmd.spawn().map_err(|e| tr!("ブラウザを起動できません: {e}", "Cannot start the browser: {e}", "تعذّر تشغيل المتصفح: {e}", "Ne eblas lanĉi la retumilon: {e}"))?;
        Ok(Browser { child, ws: None, next_id: 0 })
    }

    fn exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    fn wait_exit(&mut self, limit: Duration) -> bool {
        let t = Instant::now();
        while !self.exited() {
            if t.elapsed() > limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        true
    }

    fn call(&mut self, method: &str) -> Result<Value, String> {
        let ws = self.ws.as_mut().ok_or("not connected")?;
        self.next_id += 1;
        let id = self.next_id;
        ws.send(Message::text(json!({ "id": id, "method": method }).to_string())).map_err(|e| e.to_string())?;
        loop {
            match ws.read().map_err(|e| e.to_string())? {
                Message::Text(t) => {
                    let v: Value = serde_json::from_str(&t).map_err(|e| e.to_string())?;
                    if v["id"].as_u64() == Some(id) {
                        if let Some(e) = v.get("error") {
                            return Err(e.to_string());
                        }
                        return Ok(v["result"].clone());
                    }
                }
                Message::Close(_) => return Err("closed".into()),
                _ => {}
            }
        }
    }

    /// Connects to the DevTools endpoint the browser writes into its profile once it listens.
    fn connect(&mut self, profile: &Path) -> Result<(), String> {
        let file = profile.join("DevToolsActivePort");
        let t = Instant::now();
        let (port, path) = loop {
            if let Ok(text) = std::fs::read_to_string(&file) {
                let mut l = text.lines();
                if let (Some(port), Some(path)) = (l.next(), l.next()) {
                    if !port.trim().is_empty() && path.starts_with('/') {
                        break (port.trim().to_string(), path.trim().to_string());
                    }
                }
            }
            if self.exited() || t.elapsed() > Duration::from_secs(30) {
                return Err(tr!("ブラウザと接続できませんでした。", "Could not connect to the browser.", "تعذّر الاتصال بالمتصفح.", "Ne eblis konektiĝi al la retumilo.").into());
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        let tcp = TcpStream::connect(format!("127.0.0.1:{port}")).map_err(|e| tr!("ブラウザと接続できませんでした: {e}", "Could not connect to the browser: {e}", "تعذّر الاتصال بالمتصفح: {e}", "Ne eblis konektiĝi al la retumilo: {e}"))?;
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(10)));
        let url = format!("ws://127.0.0.1:{port}{path}");
        let (ws, _) = tungstenite::client(url.as_str(), tcp).map_err(|e| tr!("ブラウザと接続できませんでした: {e}", "Could not connect to the browser: {e}", "تعذّر الاتصال بالمتصفح: {e}", "Ne eblis konektiĝi al la retumilo: {e}"))?;
        self.ws = Some(ws);
        Ok(())
    }

    /// Closes the browser the way the user would (so it writes its cookies to disk).
    fn close(&mut self) {
        if self.exited() {
            return;
        }
        if self.ws.is_some() {
            let _ = self.call("Browser.close");
        } else {
            #[cfg(windows)]
            for w in windows_of(self.child.id()) {
                w.close();
            }
            #[cfg(unix)]
            // SAFETY: our own child process, still running (checked above).
            unsafe {
                libc::kill(self.child.id() as i32, libc::SIGTERM);
            }
        }
        if !self.wait_exit(Duration::from_secs(15)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        self.ws = None;
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if !self.exited() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(windows)]
use std::ffi::c_void;

#[cfg(windows)]
struct Window {
    hwnd: *mut c_void,
    title: String,
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn EnumWindows(cb: extern "system" fn(*mut c_void, isize) -> i32, param: isize) -> i32;
    fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
    fn GetWindowTextW(hwnd: *mut c_void, buf: *mut u16, len: i32) -> i32;
    fn IsWindowVisible(hwnd: *mut c_void) -> i32;
    fn PostMessageW(hwnd: *mut c_void, msg: u32, w: usize, l: isize) -> i32;
}

#[cfg(windows)]
impl Window {
    fn close(&self) {
        const WM_CLOSE: u32 = 0x0010;
        // SAFETY: posting a message to a window handle is harmless even if it is gone by now.
        unsafe { PostMessageW(self.hwnd, WM_CLOSE, 0, 0) };
    }
}

/// Visible top level windows of a process.
#[cfg(windows)]
fn windows_of(pid: u32) -> Vec<Window> {
    struct Find {
        pid: u32,
        out: Vec<Window>,
    }
    extern "system" fn cb(hwnd: *mut c_void, param: isize) -> i32 {
        // SAFETY: `param` is the `Find` passed below, alive for the whole EnumWindows call.
        let f = unsafe { &mut *(param as *mut Find) };
        let mut pid = 0u32;
        let mut buf = [0u16; 512];
        // SAFETY: valid window handle from EnumWindows and a buffer of the given size.
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == f.pid && IsWindowVisible(hwnd) != 0 {
                let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
                if n > 0 {
                    f.out.push(Window { hwnd, title: String::from_utf16_lossy(&buf[..n]) });
                }
            }
        }
        1
    }
    let mut f = Find { pid, out: Vec::new() };
    // SAFETY: the callback only touches `f` through the pointer we pass.
    unsafe { EnumWindows(cb, &mut f as *mut Find as isize) };
    f.out
}

/// Number of normal windows of a process. On macOS a browser keeps running after its last
/// window is closed, so this is how the end of the sign-in is noticed.
#[cfg(target_os = "macos")]
fn window_count(pid: u32) -> usize {
    use std::ffi::c_void;
    type CFTypeRef = *const c_void;
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFTypeRef;
        static kCGWindowOwnerPID: CFTypeRef;
        static kCGWindowLayer: CFTypeRef;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFArrayGetCount(array: CFTypeRef) -> isize;
        fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
        fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
        fn CFNumberGetValue(number: CFTypeRef, kind: isize, out: *mut c_void) -> u8;
        fn CFRelease(cf: CFTypeRef);
    }
    const LIST_ALL: u32 = 0;
    const EXCLUDE_DESKTOP: u32 = 1 << 4;
    const SINT64: isize = 4; // kCFNumberSInt64Type
    // SAFETY: CoreFoundation calls on the array we own until CFRelease; the dictionary
    // values are borrowed from it and only read while it is alive.
    unsafe {
        let list = CGWindowListCopyWindowInfo(LIST_ALL | EXCLUDE_DESKTOP, 0);
        if list.is_null() {
            return 0;
        }
        let number = |dict: CFTypeRef, key: CFTypeRef| {
            let v = CFDictionaryGetValue(dict, key);
            let mut n: i64 = -1;
            if !v.is_null() {
                CFNumberGetValue(v, SINT64, &mut n as *mut i64 as *mut c_void);
            }
            n
        };
        let mut count = 0;
        for i in 0..CFArrayGetCount(list) {
            let w = CFArrayGetValueAtIndex(list, i);
            if number(w, kCGWindowOwnerPID) == pid as i64 && number(w, kCGWindowLayer) == 0 {
                count += 1;
            }
        }
        CFRelease(list);
        count
    }
}

fn to_jar(cookies: &Value) -> CookieJar {
    let mut jar = CookieJar::default();
    for c in cookies.as_array().into_iter().flatten() {
        let domain = c["domain"].as_str().unwrap_or_default().to_string();
        let expires = c["expires"].as_f64().unwrap_or(-1.0);
        jar.cookies.push(Cookie {
            include_sub: domain.starts_with('.'),
            domain,
            path: c["path"].as_str().unwrap_or("/").to_string(),
            secure: c["secure"].as_bool().unwrap_or(false),
            expires: if expires > 0.0 { expires as i64 } else { crate::auth::now_secs() + 365 * 86400 },
            name: c["name"].as_str().unwrap_or_default().to_string(),
            value: c["value"].as_str().unwrap_or_default().to_string(),
            http_only: c["httpOnly"].as_bool().unwrap_or(false),
        });
    }
    jar.retain_youtube();
    jar
}

/// Runs the whole login; blocks until the user signed in, closed the browser or cancelled.
/// `status` receives progress messages for the login screen.
/// `browser` is a name from [`browsers`]; an unknown one (or "") uses the first browser found.
pub fn login(browser: &str, status: &dyn Fn(&str)) -> Result<CookieJar, String> {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Err(tr!("ブラウザでのログインはすでに進行中です。", "A browser login is already in progress.", "تسجيل الدخول عبر المتصفح جارٍ بالفعل.", "Retumila ensaluto jam okazas.").into());
    }
    CANCEL.store(false, Ordering::SeqCst);
    let r = run(browser, status, SIGN_IN);
    RUNNING.store(false, Ordering::SeqCst);
    r
}

fn run(browser: &str, status: &dyn Fn(&str), start_url: &str) -> Result<CookieJar, String> {
    let exe = find_browser(browser).ok_or(
        tr!("Chrome / Edge / Brave が見つかりませんでした。下の「ほかの方法」でログインしてください。", "Chrome / Edge / Brave was not found. Please use one of the \"Other ways\" below.", "لم يُعثر على Chrome / Edge / Brave. يُرجى استخدام إحدى «طرق أخرى» أدناه.", "Chrome / Edge / Brave ne troviĝis. Bonvolu uzi unu el la „Aliaj manieroj“ sube."),
    )?;
    let profile = Profile(profile_dir());
    remove_profile(&profile.0);
    std::fs::create_dir_all(&profile.0).map_err(|e| e.to_string())?;

    // 1. A plain browser window for the user to sign in.
    let mut b = Browser::launch(&exe, &profile.0, &["--new-window", start_url])?;
    // Without window titles (macOS) the end of the sign-in is the user closing the window.
    #[cfg(not(windows))]
    status(&tr!("開いたブラウザで Google アカウントにログインし、YouTube Music の画面が出たらブラウザを閉じてください。閉じると取り込みます。", "Log in with your Google account in the browser that opened, and close the browser once YouTube Music appears. The login is picked up when it closes.", "سجّل الدخول بحساب Google في المتصفح الذي فُتح، ثم أغلق المتصفح عند ظهور YouTube Music. يُلتقط تسجيل الدخول عند إغلاقه.", "Ensalutu per via Google-konto en la malfermita retumilo kaj fermu la retumilon, kiam YouTube Music aperas. La ensaluto estas prenata, kiam ĝi fermiĝas."));
    #[cfg(windows)]
    status(&tr!("開いたブラウザで Google アカウントにログインしてください。YouTube Music の画面になると自動で取り込みます（ならないときは、ログイン後にブラウザを閉じてください）。", "Log in with your Google account in the browser that opened. The login is picked up automatically once YouTube Music appears (if it is not, close the browser after logging in).", "سجّل الدخول بحساب Google في المتصفح الذي فُتح. يُلتقط تسجيل الدخول تلقائيًا عند ظهور YouTube Music (وإن لم يحدث ذلك، أغلق المتصفح بعد تسجيل الدخول).", "Ensalutu per via Google-konto en la malfermita retumilo. La ensaluto estas prenata aŭtomate, kiam YouTube Music aperas (se ne, fermu la retumilon post la ensaluto)."));
    let t = Instant::now();
    #[cfg(any(windows, target_os = "macos"))]
    let mut no_window_since: Option<Instant> = None;
    let mut relaunched = false;
    loop {
        std::thread::sleep(Duration::from_millis(700));
        if CANCEL.load(Ordering::SeqCst) {
            return Err(String::new());
        }
        if b.exited() {
            if !profile_in_use(&profile.0) {
                break;
            }
            // The browser restarted as a process we do not know: wait for the user to close it.
            if !relaunched {
                relaunched = true;
                status(&tr!("開いたブラウザで Google アカウントにログインし、YouTube Music の画面が出たらブラウザを閉じてください。閉じると取り込みます。", "Log in with your Google account in the browser that opened, and close the browser once YouTube Music appears. The login is picked up when it closes.", "سجّل الدخول بحساب Google في المتصفح الذي فُتح، ثم أغلق المتصفح عند ظهور YouTube Music. يُلتقط تسجيل الدخول عند إغلاقه.", "Ensalutu per via Google-konto en la malfermita retumilo kaj fermu la retumilon, kiam YouTube Music aperas. La ensaluto estas prenata, kiam ĝi fermiĝas."));
            }
            if t.elapsed() > GIVE_UP {
                return Err(tr!("時間切れのため、ログインを中止しました。", "The login timed out.", "انتهت مهلة تسجيل الدخول.", "La tempo por la ensaluto elĉerpiĝis.").into());
            }
            continue;
        }
        if t.elapsed() > GIVE_UP {
            return Err(tr!("時間切れのため、ログインを中止しました。", "The login timed out.", "انتهت مهلة تسجيل الدخول.", "La tempo por la ensaluto elĉerpiĝis.").into());
        }
        #[cfg(windows)]
        {
            let wins = windows_of(b.child.id());
            // After the sign-in Google sends the window on to music.youtube.com.
            if t.elapsed() > Duration::from_secs(3)
                && wins.iter().any(|w| w.title.contains("YouTube Music") && !w.title.contains("Google"))
            {
                // Let the page finish YouTube's own sign-in redirect.
                std::thread::sleep(Duration::from_secs(3));
                break;
            }
            // The window was closed but the browser keeps running in the background.
            if wins.is_empty() {
                let since = *no_window_since.get_or_insert_with(Instant::now);
                if since.elapsed() > Duration::from_secs(5) && t.elapsed() > Duration::from_secs(10) {
                    break;
                }
            } else {
                no_window_since = None;
            }
        }
        // The window was closed; the browser keeps running without windows on macOS.
        #[cfg(target_os = "macos")]
        {
            if window_count(b.child.id()) == 0 {
                let since = *no_window_since.get_or_insert_with(Instant::now);
                if since.elapsed() > Duration::from_secs(3) && t.elapsed() > Duration::from_secs(10) {
                    break;
                }
            } else {
                no_window_since = None;
            }
        }
    }
    status(&tr!("ログイン情報を取り込み中…", "Importing the login…", "جارٍ استيراد بيانات تسجيل الدخول…", "Importante la ensaluton…"));
    b.close();
    drop(b);
    let t = Instant::now();
    while profile_in_use(&profile.0) {
        if t.elapsed() > Duration::from_secs(20) {
            return Err(tr!("ログイン用のブラウザが閉じられませんでした。ブラウザを閉じてから、もう一度試してください。", "The login browser could not be closed. Close it and try again.", "تعذّر إغلاق متصفح تسجيل الدخول. أغلقه ثم حاول مجددًا.", "Ne eblis fermi la ensalutan retumilon. Fermu ĝin kaj reprovu.").into());
        }
        std::thread::sleep(Duration::from_millis(300));
    }

    // 2. The same profile headless, to read its cookies (the browser decrypts them for us).
    let mut b = Browser::launch(
        &exe,
        &profile.0,
        &["--headless=new", "--remote-debugging-port=0", "--remote-debugging-address=127.0.0.1", "about:blank"],
    )?;
    b.connect(&profile.0)?;
    let cookies = b.call("Storage.getCookies").map_err(|e| tr!("ログイン情報を読み取れませんでした: {e}", "Could not read the login: {e}", "تعذّرت قراءة بيانات تسجيل الدخول: {e}", "Ne eblis legi la ensaluton: {e}"))?;
    b.close();
    let jar = to_jar(&cookies["cookies"]);
    #[cfg(test)]
    println!("youtube cookies read: {:?}", jar.cookies.iter().map(|c| c.name.as_str()).collect::<Vec<_>>());
    if jar.sapisid().is_none() {
        return Err(tr!("ログイン情報が見つかりませんでした。ブラウザで YouTube Music の画面が表示されるまでログインを進めてください。", "No login found. Continue the login in the browser until YouTube Music appears.", "لم يُعثر على بيانات تسجيل الدخول. تابع تسجيل الدخول في المتصفح حتى يظهر YouTube Music.", "Neniu ensaluto trovita. Daŭrigu la ensaluton en la retumilo, ĝis YouTube Music aperas.").into());
    }
    Ok(jar)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens the browser, talks to it and cancels: `cargo test weblogin -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn launch_and_cancel() {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(8));
            cancel();
        });
        println!("browsers: {:?}", browsers());
        let r = login("", &|m| println!("status: {m}"));
        assert_eq!(r.err().as_deref(), Some(""));
        assert!(!profile_dir().exists());
    }

    /// The lock file tells whether a browser has the profile open.
    #[test]
    #[ignore]
    fn lockfile_tracks_browser() {
        let exe = find_browser("").unwrap();
        let dir = config_dir().join("login-browser-locktest");
        remove_profile(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!profile_in_use(&dir));
        let mut b = Browser::launch(&exe, &dir, &["--new-window", "about:blank"]).unwrap();
        std::thread::sleep(Duration::from_secs(4));
        assert!(profile_in_use(&dir), "running browser not detected");
        b.close();
        std::thread::sleep(Duration::from_secs(1));
        assert!(!profile_in_use(&dir), "closed browser still detected");
        drop(b);
        remove_profile(&dir);
        assert!(!dir.exists());
    }

    /// The whole flow without a Google sign-in: the window shows YouTube Music, the browser is
    /// closed, the cookies are read headless and – not being signed in – rejected.
    #[test]
    #[ignore]
    fn whole_flow_signed_out() {
        CANCEL.store(false, Ordering::SeqCst);
        // KTUNE_TEST_BROWSER=Edge picks a browser.
        let name = std::env::var("KTUNE_TEST_BROWSER").unwrap_or_default();
        let r = run(&name, &|m| println!("status: {m}"), "https://music.youtube.com/");
        println!("result: {:?}", r.as_ref().map(|j| j.cookies.len()));
        assert!(r.err().unwrap().starts_with("ログイン情報が見つかりません"));
        assert!(!profile_dir().exists());
    }
}
