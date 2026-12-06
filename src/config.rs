//! Environment parsing and validation. The server refuses to start on bad config.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Clone)]
pub struct Config {
    pub host_token: String,
    pub allowed_origin: String,
    pub bind_addr: SocketAddr,
    pub trust_proxy_headers: bool,
    pub cookie_secure: bool,
    pub video_path: PathBuf,
    /// Maximum number of approved guests at once (the host is not counted).
    pub max_guests: usize,
    /// Approved guest sessions expire this many hours after approval.
    pub session_hours: u64,
    /// Maximum number of guests waiting in the lobby.
    pub max_pending: usize,
    /// Pending requests expire after this many minutes.
    pub pending_minutes: u64,
    /// Optional fixed film duration in seconds. Otherwise the first client report is used.
    pub video_duration: Option<f64>,
}

// Never print the host token.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("host_token", &"<redacted>")
            .field("allowed_origin", &self.allowed_origin)
            .field("bind_addr", &self.bind_addr)
            .field("trust_proxy_headers", &self.trust_proxy_headers)
            .field("cookie_secure", &self.cookie_secure)
            .field("video_path", &self.video_path)
            .field("max_guests", &self.max_guests)
            .field("session_hours", &self.session_hours)
            .field("max_pending", &self.max_pending)
            .field("pending_minutes", &self.pending_minutes)
            .field("video_duration", &self.video_duration)
            .finish()
    }
}

#[derive(Debug, PartialEq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "configuration error: {}", self.0)
    }
}

impl std::error::Error for ConfigError {}

fn err<T>(msg: impl Into<String>) -> Result<T, ConfigError> {
    Err(ConfigError(msg.into()))
}

fn parse_bool(name: &str, v: Option<&String>, default: bool) -> Result<bool, ConfigError> {
    match v.map(|s| s.trim().to_ascii_lowercase()) {
        None => Ok(default),
        Some(s) if s.is_empty() => Ok(default),
        Some(s) => match s.as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => err(format!("{name} must be true or false")),
        },
    }
}

fn parse_num<T: std::str::FromStr>(
    name: &str,
    v: Option<&String>,
    default: T,
) -> Result<T, ConfigError> {
    match v.map(|s| s.trim()) {
        None | Some("") => Ok(default),
        Some(s) => s
            .parse()
            .or_else(|_| err(format!("{name} must be a number"))),
    }
}

/// Validates an origin of the form `scheme://host[:port]` with no path.
fn valid_origin(origin: &str, require_https: bool) -> bool {
    let rest = if let Some(r) = origin.strip_prefix("https://") {
        r
    } else if let Some(r) = origin.strip_prefix("http://") {
        if require_https {
            return false;
        }
        r
    } else {
        return false;
    };
    !rest.is_empty()
        && !rest.contains('/')
        && !rest.contains('?')
        && !rest.contains('#')
        && !rest.contains('@')
        && rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
}

impl Config {
    /// Reads configuration from the process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        let vars: HashMap<String, String> = std::env::vars().collect();
        Self::from_vars(&vars)
    }

    /// Builds configuration from a map of variables (used by tests).
    pub fn from_vars(vars: &HashMap<String, String>) -> Result<Self, ConfigError> {
        let get = |k: &str| vars.get(k);

        let host_token = get("HOST_TOKEN")
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if host_token.is_empty() {
            return err("HOST_TOKEN is required");
        }
        if host_token.len() < 32 {
            return err("HOST_TOKEN must be at least 32 characters");
        }
        if !host_token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return err("HOST_TOKEN must be base64url (A-Z, a-z, 0-9, '-', '_')");
        }

        let cookie_secure = parse_bool("COOKIE_SECURE", get("COOKIE_SECURE"), true)?;
        let trust_proxy_headers =
            parse_bool("TRUST_PROXY_HEADERS", get("TRUST_PROXY_HEADERS"), false)?;

        let allowed_origin = get("ALLOWED_ORIGIN")
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .unwrap_or_default();
        if allowed_origin.is_empty() {
            return err("ALLOWED_ORIGIN is required");
        }
        if !valid_origin(&allowed_origin, cookie_secure) {
            return err(if cookie_secure {
                "ALLOWED_ORIGIN must be an https:// origin such as https://machine.tailnet.ts.net"
            } else {
                "ALLOWED_ORIGIN must be an origin such as http://localhost:3000"
            });
        }

        let bind_addr = match get("BIND_ADDR").map(|s| s.trim()) {
            None | Some("") => "127.0.0.1:3000".parse().unwrap(),
            Some(s) => s
                .parse()
                .or_else(|_| err("BIND_ADDR must look like 127.0.0.1:3000"))?,
        };

        let video_path = match get("VIDEO_PATH").map(|s| s.trim()) {
            None | Some("") => return err("VIDEO_PATH is required"),
            Some(p) => PathBuf::from(p),
        };
        if !video_path.is_file() {
            return err(format!(
                "VIDEO_PATH {} does not exist or is not a file",
                video_path.display()
            ));
        }

        let max_guests: usize = parse_num("MAX_GUESTS", get("MAX_GUESTS"), 6)?;
        if max_guests == 0 || max_guests > 100 {
            return err("MAX_GUESTS must be between 1 and 100");
        }
        let session_hours: u64 = parse_num("SESSION_HOURS", get("SESSION_HOURS"), 12)?;
        if session_hours == 0 || session_hours > 24 * 7 {
            return err("SESSION_HOURS must be between 1 and 168");
        }
        let max_pending: usize = parse_num("MAX_PENDING", get("MAX_PENDING"), 20)?;
        if max_pending == 0 || max_pending > 1000 {
            return err("MAX_PENDING must be between 1 and 1000");
        }
        let pending_minutes: u64 = parse_num("PENDING_MINUTES", get("PENDING_MINUTES"), 30)?;
        if pending_minutes == 0 {
            return err("PENDING_MINUTES must be at least 1");
        }
        let video_duration = match get("VIDEO_DURATION").map(|s| s.trim()) {
            None | Some("") => None,
            Some(s) => match s.parse::<f64>() {
                Ok(d) if d.is_finite() && d > 0.0 && d <= crate::room::MAX_DURATION => Some(d),
                _ => return err("VIDEO_DURATION must be a positive number of seconds"),
            },
        };

        Ok(Config {
            host_token,
            allowed_origin,
            bind_addr,
            trust_proxy_headers,
            cookie_secure,
            video_path,
            max_guests,
            session_hours,
            max_pending,
            pending_minutes,
            video_duration,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> HashMap<String, String> {
        let mut m = HashMap::new();
        m.insert("HOST_TOKEN".into(), "a".repeat(43));
        m.insert(
            "ALLOWED_ORIGIN".into(),
            "https://box.tail1234.ts.net".into(),
        );
        m.insert("VIDEO_PATH".into(), "Cargo.toml".into());
        m
    }

    #[test]
    fn valid_config_parses_with_defaults() {
        let c = Config::from_vars(&base()).unwrap();
        assert_eq!(c.bind_addr.to_string(), "127.0.0.1:3000");
        assert!(c.cookie_secure);
        assert!(!c.trust_proxy_headers);
        assert_eq!(c.max_guests, 6);
        assert_eq!(c.session_hours, 12);
        assert!(!format!("{c:?}").contains("aaaa"));
    }

    #[test]
    fn rejects_missing_or_short_token() {
        let mut m = base();
        m.remove("HOST_TOKEN");
        assert!(Config::from_vars(&m).is_err());
        m.insert("HOST_TOKEN".into(), "short".into());
        assert!(Config::from_vars(&m).is_err());
        m.insert("HOST_TOKEN".into(), format!("{}+/", "a".repeat(40)));
        assert!(Config::from_vars(&m).is_err());
    }

    #[test]
    fn rejects_missing_video() {
        let mut m = base();
        m.insert("VIDEO_PATH".into(), "/definitely/not/here.mp4".into());
        assert!(Config::from_vars(&m).is_err());
    }

    #[test]
    fn origin_rules() {
        let mut m = base();
        m.insert("ALLOWED_ORIGIN".into(), "http://localhost:3000".into());
        assert!(
            Config::from_vars(&m).is_err(),
            "http needs COOKIE_SECURE=false"
        );
        m.insert("COOKIE_SECURE".into(), "false".into());
        assert!(Config::from_vars(&m).is_ok());
        m.insert("ALLOWED_ORIGIN".into(), "https://x.ts.net/path".into());
        assert!(Config::from_vars(&m).is_err());
        m.insert("ALLOWED_ORIGIN".into(), "x.ts.net".into());
        assert!(Config::from_vars(&m).is_err());
        m.insert("ALLOWED_ORIGIN".into(), "https://x.ts.net/".into());
        assert_eq!(
            Config::from_vars(&m).unwrap().allowed_origin,
            "https://x.ts.net"
        );
    }

    #[test]
    fn rejects_bad_numbers() {
        let mut m = base();
        m.insert("MAX_GUESTS".into(), "lots".into());
        assert!(Config::from_vars(&m).is_err());
        m.insert("MAX_GUESTS".into(), "0".into());
        assert!(Config::from_vars(&m).is_err());
        let mut m = base();
        m.insert("BIND_ADDR".into(), "nope".into());
        assert!(Config::from_vars(&m).is_err());
        let mut m = base();
        m.insert("TRUST_PROXY_HEADERS".into(), "maybe".into());
        assert!(Config::from_vars(&m).is_err());
    }
}
