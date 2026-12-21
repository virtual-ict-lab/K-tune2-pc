//! Cookie handling for YouTube Music authentication.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct Cookie {
    pub domain: String,
    pub include_sub: bool,
    pub path: String,
    pub secure: bool,
    pub expires: i64,
    pub name: String,
    pub value: String,
    pub http_only: bool,
}

#[derive(Clone, Debug, Default)]
pub struct CookieJar {
    pub cookies: Vec<Cookie>,
}

pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("K-tune")
}

static ACTIVE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

pub fn set_active_account(id: &str) {
    *ACTIVE.lock().unwrap() = id.to_string();
}

/// Cookie file of the active account (empty path component when none is active).
pub fn cookie_path() -> PathBuf {
    let id = ACTIVE.lock().unwrap().clone();
    if id.is_empty() {
        config_dir().join("accounts").join("none.txt")
    } else {
        crate::store::account_cookie_path(&id)
    }
}

impl CookieJar {
    /// Netscape cookies.txt format (as written by yt-dlp / browser extensions).
    pub fn parse_netscape(text: &str) -> Self {
        let mut cookies = Vec::new();
        for line in text.lines() {
            let mut l = line.trim_end_matches('\r');
            let mut http_only = false;
            if let Some(rest) = l.strip_prefix("#HttpOnly_") {
                l = rest;
                http_only = true;
            } else if l.starts_with('#') || l.trim().is_empty() {
                continue;
            }
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() < 7 {
                continue;
            }
            cookies.push(Cookie {
                domain: f[0].to_string(),
                include_sub: f[1].eq_ignore_ascii_case("TRUE"),
                path: f[2].to_string(),
                secure: f[3].eq_ignore_ascii_case("TRUE"),
                expires: f[4].parse().unwrap_or(0),
                name: f[5].to_string(),
                value: f[6..].join("\t"),
                http_only,
            });
        }
        CookieJar { cookies }
    }

    /// A raw `Cookie:` request header value ("a=b; c=d").
    pub fn parse_header(text: &str) -> Self {
        let mut t = text.trim();
        if t.len() >= 7 && t[..7].eq_ignore_ascii_case("cookie:") {
            t = t[7..].trim();
        }
        let expires = now_secs() + 365 * 24 * 3600;
        let cookies = t
            .split(';')
            .filter_map(|kv| {
                let (k, v) = kv.trim().split_once('=')?;
                let k = k.trim();
                if k.is_empty() {
                    return None;
                }
                Some(Cookie {
                    domain: ".youtube.com".into(),
                    include_sub: true,
                    path: "/".into(),
                    secure: true,
                    expires,
                    name: k.to_string(),
                    value: v.trim().to_string(),
                    http_only: false,
                })
            })
            .collect();
        CookieJar { cookies }
    }

    pub fn parse_any(text: &str) -> Self {
        if text.contains('\t') {
            Self::parse_netscape(text)
        } else {
            Self::parse_header(text)
        }
    }

    /// Drop everything that is not a youtube.com cookie.
    pub fn retain_youtube(&mut self) {
        self.cookies.retain(|c| {
            let d = c.domain.trim_start_matches('.');
            d == "youtube.com" || d.ends_with(".youtube.com")
        });
    }

    fn applies_to_music(c: &Cookie) -> bool {
        let d = c.domain.trim_start_matches('.');
        d == "music.youtube.com" || (d == "youtube.com" && (c.include_sub || c.domain.starts_with('.')))
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.cookies
            .iter()
            .filter(|c| Self::applies_to_music(c))
            .find(|c| c.name == name)
            .map(|c| c.value.as_str())
    }

    /// `Cookie:` header for requests to music.youtube.com.
    pub fn header(&self) -> String {
        let mut seen = std::collections::HashSet::new();
        let mut parts = Vec::new();
        for c in self.cookies.iter().filter(|c| Self::applies_to_music(c)) {
            if seen.insert(c.name.as_str()) {
                parts.push(format!("{}={}", c.name, c.value));
            }
        }
        parts.join("; ")
    }

    /// The login is tied to the browser it was made in (Device Bound Session Credentials): that
    /// browser renews these 10-minute cookies with a key that never leaves the PC's TPM. Copied
    /// cookies of such a login stop working after an hour or two.
    pub fn device_bound(&self) -> bool {
        self.cookies.iter().any(|c| matches!(c.name.as_str(), "__Secure-1PSIDRTS" | "__Secure-3PSIDRTS"))
    }

    pub fn sapisid(&self) -> Option<String> {
        self.get("__Secure-3PAPISID").or_else(|| self.get("SAPISID")).map(str::to_string)
    }

    pub fn to_netscape(&self) -> String {
        let mut s = String::from("# Netscape HTTP Cookie File\n# Generated by K-tune. Do not share this file.\n\n");
        for c in &self.cookies {
            let b = |v: bool| if v { "TRUE" } else { "FALSE" };
            s.push_str(&format!(
                "{}{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                if c.http_only { "#HttpOnly_" } else { "" },
                c.domain,
                b(c.include_sub),
                c.path,
                b(c.secure),
                c.expires,
                c.name,
                c.value
            ));
        }
        s
    }

    pub fn save_to(&self, path: &std::path::Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| tr!("設定フォルダを作成できません: {e}", "Cannot create the settings folder: {e}", "تعذّر إنشاء مجلد الإعدادات: {e}", "Ne eblas krei la agordan dosierujon: {e}"))?;
        }
        std::fs::write(path, self.to_netscape()).map_err(|e| tr!("Cookie を保存できません: {e}", "Cannot save the cookie: {e}", "تعذّر حفظ ملفات تعريف الارتباط: {e}", "Ne eblas konservi la kuketojn: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn load_from(path: &std::path::Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let jar = Self::parse_netscape(&text);
        (!jar.cookies.is_empty()).then_some(jar)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let jar = CookieJar::parse_header("cookie: SAPISID=abc; __Secure-3PAPISID=xyz; HSID=1=2");
        assert_eq!(jar.sapisid().as_deref(), Some("xyz"));
        assert_eq!(jar.get("HSID"), Some("1=2"));
        let back = CookieJar::parse_netscape(&jar.to_netscape());
        assert_eq!(back.header(), jar.header());
    }

    #[test]
    fn detects_device_bound_login() {
        assert!(!CookieJar::parse_header("SAPISID=a; __Secure-1PSIDTS=b; __Secure-3PSIDTS=c").device_bound());
        assert!(CookieJar::parse_header("SAPISID=a; __Secure-3PSIDRTS=b").device_bound());
    }

    #[test]
    fn netscape_filters_domains() {
        let txt = "# x\n.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\ta\n#HttpOnly_.google.com\tTRUE\t/\tTRUE\t0\tSID\tb\nwww.youtube.com\tFALSE\t/\tFALSE\t0\tW\tc\n";
        let mut jar = CookieJar::parse_netscape(txt);
        assert_eq!(jar.cookies.len(), 3);
        jar.retain_youtube();
        assert_eq!(jar.cookies.len(), 2);
        assert_eq!(jar.header(), "SAPISID=a");
    }
}
