//! Sessions, host token exchange, guest join requests and cookie extractors.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::{FromRequestParts, Path, State};
use axum::http::header::{CACHE_CONTROL, COOKIE, LOCATION, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::app::AppState;
use crate::clock::Clock;
use crate::config::Config;
use crate::ratelimit::ClientIp;
use crate::room_actor::ActorMsg;

pub const HOST_COOKIE: &str = "wp_host";
pub const GUEST_COOKIE: &str = "wp_guest";
const HOST_SESSION_HOURS: i64 = 24;
pub const MAX_NAME_CHARS: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    Guest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pending,
    Approved,
    Denied,
    Kicked,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Approved => "approved",
            Status::Denied => "denied",
            Status::Kicked => "kicked",
        }
    }
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Host => "host",
            Role::Guest => "guest",
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct Session {
    /// Secret cookie value. Never logged, never sent to other clients.
    pub token: String,
    /// Public identifier shown to the host and used in approve/deny/kick.
    pub public_id: String,
    pub role: Role,
    pub name: String,
    pub status: Status,
    pub created_at: i64,
    /// Monotonic creation order, so sessions created in the same millisecond sort stably.
    pub seq: u64,
    pub expires_at: i64,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("public_id", &self.public_id)
            .field("role", &self.role)
            .field("name", &self.name)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// May this session watch and control the film?
    pub fn can_view(&self) -> bool {
        self.role == Role::Host || self.status == Status::Approved
    }
    pub fn is_host(&self) -> bool {
        self.role == Role::Host
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum JoinError {
    InvalidName,
    QueueFull,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LobbyError {
    NotFound,
    WrongState,
    RoomFull,
}

/// Random 16-byte base64url token from the OS RNG.
pub fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    OsRng.fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

/// Trims and validates a display name.
pub fn clean_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    let n = name.chars().count();
    if n == 0 || n > MAX_NAME_CHARS || name.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(name.to_string())
}

pub struct SessionStore {
    inner: Mutex<HashMap<String, Session>>,
    seq: std::sync::atomic::AtomicU64,
    clock: Arc<dyn Clock>,
    max_pending: usize,
    max_guests: usize,
    pending_ms: i64,
    session_ms: i64,
}

impl SessionStore {
    pub fn new(cfg: &Config, clock: Arc<dyn Clock>) -> Self {
        SessionStore {
            inner: Mutex::new(HashMap::new()),
            seq: std::sync::atomic::AtomicU64::new(0),
            clock,
            max_pending: cfg.max_pending,
            max_guests: cfg.max_guests,
            pending_ms: cfg.pending_minutes as i64 * 60_000,
            session_ms: cfg.session_hours as i64 * 3_600_000,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Session>> {
        // A poisoned lock only means another thread panicked mid-update; the map is still usable.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn session_ms(&self) -> i64 {
        self.session_ms
    }

    /// Looks up a live (unexpired) session by its secret token.
    pub fn get(&self, token: &str) -> Option<Session> {
        if token.is_empty() || token.len() > 64 {
            return None;
        }
        let now = self.clock.now_ms();
        self.lock()
            .get(token)
            .filter(|s| s.expires_at > now)
            .cloned()
    }

    pub fn can_view(&self, token: &str) -> bool {
        self.get(token).is_some_and(|s| s.can_view())
    }

    /// Creates the single host session, dropping any previous host sessions.
    /// Returns the new session and the tokens of replaced host sessions.
    pub fn login_host(&self) -> (Session, Vec<String>) {
        let now = self.clock.now_ms();
        let mut map = self.lock();
        let old: Vec<String> = map
            .values()
            .filter(|s| s.role == Role::Host)
            .map(|s| s.token.clone())
            .collect();
        for t in &old {
            map.remove(t);
        }
        let s = Session {
            token: random_token(16),
            public_id: random_token(9),
            role: Role::Host,
            name: "Host".into(),
            status: Status::Approved,
            created_at: now,
            seq: self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            expires_at: now + HOST_SESSION_HOURS * 3_600_000,
        };
        map.insert(s.token.clone(), s.clone());
        (s, old)
    }

    /// Creates a pending guest request.
    pub fn create_guest(&self, raw_name: &str) -> Result<Session, JoinError> {
        let name = clean_name(raw_name).ok_or(JoinError::InvalidName)?;
        let now = self.clock.now_ms();
        let mut map = self.lock();
        let pending = map
            .values()
            .filter(|s| s.status == Status::Pending && s.expires_at > now)
            .count();
        if pending >= self.max_pending {
            return Err(JoinError::QueueFull);
        }
        let s = Session {
            token: random_token(16),
            public_id: random_token(9),
            role: Role::Guest,
            name,
            status: Status::Pending,
            created_at: now,
            seq: self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            expires_at: now + self.pending_ms,
        };
        map.insert(s.token.clone(), s.clone());
        Ok(s)
    }

    fn find_guest_mut<'a>(
        map: &'a mut HashMap<String, Session>,
        public_id: &str,
        now: i64,
    ) -> Option<&'a mut Session> {
        map.values_mut()
            .find(|s| s.role == Role::Guest && s.public_id == public_id && s.expires_at > now)
    }

    pub fn approve(&self, public_id: &str) -> Result<Session, LobbyError> {
        let now = self.clock.now_ms();
        let mut map = self.lock();
        let approved = map
            .values()
            .filter(|s| s.role == Role::Guest && s.status == Status::Approved && s.expires_at > now)
            .count();
        let s = Self::find_guest_mut(&mut map, public_id, now).ok_or(LobbyError::NotFound)?;
        if s.status != Status::Pending {
            return Err(LobbyError::WrongState);
        }
        if approved >= self.max_guests {
            return Err(LobbyError::RoomFull);
        }
        s.status = Status::Approved;
        s.expires_at = now + self.session_ms;
        Ok(s.clone())
    }

    pub fn deny(&self, public_id: &str) -> Result<Session, LobbyError> {
        let now = self.clock.now_ms();
        let mut map = self.lock();
        let s = Self::find_guest_mut(&mut map, public_id, now).ok_or(LobbyError::NotFound)?;
        if s.status != Status::Pending {
            return Err(LobbyError::WrongState);
        }
        s.status = Status::Denied;
        // Remember the refusal for a while so a reload shows the polite message.
        s.expires_at = now + self.session_ms;
        Ok(s.clone())
    }

    /// Kicks an approved (or pending) guest. Video access ends immediately.
    pub fn kick(&self, public_id: &str) -> Result<Session, LobbyError> {
        let now = self.clock.now_ms();
        let mut map = self.lock();
        let s = Self::find_guest_mut(&mut map, public_id, now).ok_or(LobbyError::NotFound)?;
        if !matches!(s.status, Status::Approved | Status::Pending) {
            return Err(LobbyError::WrongState);
        }
        s.status = Status::Kicked;
        s.expires_at = now + self.session_ms;
        Ok(s.clone())
    }

    /// Live guest sessions in a given state, oldest first.
    pub fn guests_with(&self, status: Status) -> Vec<Session> {
        let now = self.clock.now_ms();
        let mut v: Vec<Session> = self
            .lock()
            .values()
            .filter(|s| s.role == Role::Guest && s.status == status && s.expires_at > now)
            .cloned()
            .collect();
        v.sort_by_key(|s| (s.created_at, s.seq));
        v
    }

    pub fn host(&self) -> Option<Session> {
        let now = self.clock.now_ms();
        self.lock()
            .values()
            .find(|s| s.role == Role::Host && s.expires_at > now)
            .cloned()
    }

    /// Removes expired sessions and returns them.
    pub fn cleanup(&self) -> Vec<Session> {
        let now = self.clock.now_ms();
        let mut map = self.lock();
        let expired: Vec<String> = map
            .values()
            .filter(|s| s.expires_at <= now)
            .map(|s| s.token.clone())
            .collect();
        expired.iter().filter_map(|t| map.remove(t)).collect()
    }
}

// ---------------------------------------------------------------------------
// Cookies

/// Finds a cookie value across all Cookie headers.
pub fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim())
}

pub fn build_cookie(name: &str, value: &str, max_age_secs: i64, secure: bool) -> HeaderValue {
    let mut c =
        format!("{name}={value}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age_secs}");
    if secure {
        c.push_str("; Secure");
    }
    HeaderValue::from_str(&c).expect("cookie is ASCII")
}

/// Resolves the session from request cookies, preferring a valid host cookie.
pub fn session_from_headers(state: &AppState, headers: &HeaderMap) -> Option<Session> {
    if let Some(s) = cookie_value(headers, HOST_COOKIE)
        .and_then(|t| state.sessions.get(t))
        .filter(|s| s.role == Role::Host)
    {
        return Some(s);
    }
    cookie_value(headers, GUEST_COOKIE)
        .and_then(|t| state.sessions.get(t))
        .filter(|s| s.role == Role::Guest)
}

/// Extractor: the caller's session, if any.
pub struct CurrentSession(pub Option<Session>);

impl FromRequestParts<AppState> for CurrentSession {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(CurrentSession(session_from_headers(state, &parts.headers)))
    }
}

/// Extractor: an approved guest or the host. Anything else gets 403.
pub struct Viewer(pub Session);

impl FromRequestParts<AppState> for Viewer {
    type Rejection = (StatusCode, &'static str);
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        match session_from_headers(state, &parts.headers) {
            Some(s) if s.can_view() => Ok(Viewer(s)),
            _ => Err((StatusCode::FORBIDDEN, "Forbidden")),
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP handlers

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not found").into_response()
}

/// `GET /host/{token}`: exchanges the secret link for a host cookie.
pub async fn host_login(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(token): Path<String>,
) -> Response {
    if !state.limits.check_host(ip) {
        tracing::warn!(%ip, "host login rate limited");
        return (StatusCode::TOO_MANY_REQUESTS, "Too many requests").into_response();
    }
    let ok: bool = token
        .as_bytes()
        .ct_eq(state.cfg.host_token.as_bytes())
        .into();
    if !ok {
        tracing::warn!(%ip, "bad host token");
        return not_found();
    }
    let (session, replaced) = state.sessions.login_host();
    if !replaced.is_empty() {
        let _ = state
            .actor
            .send(ActorMsg::CloseSessions { tokens: replaced })
            .await;
    }
    tracing::info!(%ip, "host logged in");
    let mut res = (StatusCode::SEE_OTHER, "").into_response();
    let h = res.headers_mut();
    h.insert(LOCATION, HeaderValue::from_static("/host.html"));
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        SET_COOKIE,
        build_cookie(
            HOST_COOKIE,
            &session.token,
            HOST_SESSION_HOURS * 3600,
            state.cfg.cookie_secure,
        ),
    );
    res
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinRequest {
    pub name: String,
}

#[derive(Serialize)]
pub struct MeResponse {
    pub role: Option<&'static str>,
    pub status: Option<&'static str>,
    pub name: Option<String>,
    pub id: Option<String>,
}

impl From<Option<&Session>> for MeResponse {
    fn from(s: Option<&Session>) -> Self {
        MeResponse {
            role: s.map(|s| s.role.as_str()),
            status: s.map(|s| s.status.as_str()),
            name: s.map(|s| s.name.clone()),
            id: s.map(|s| s.public_id.clone()),
        }
    }
}

fn json_error(code: StatusCode, msg: &str) -> Response {
    (code, Json(serde_json::json!({ "error": msg }))).into_response()
}

/// `POST /api/join`: a guest asks to be let in.
pub async fn join(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    CurrentSession(current): CurrentSession,
    body: Result<Json<JoinRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    // One session per cookie: an existing request or approval is simply returned.
    if let Some(s) = current.as_ref() {
        match (s.role, s.status) {
            (Role::Host, _) => return Json(MeResponse::from(Some(s))).into_response(),
            (_, Status::Pending | Status::Approved) => {
                return Json(MeResponse::from(Some(s))).into_response()
            }
            (_, Status::Denied | Status::Kicked) => {
                return json_error(StatusCode::FORBIDDEN, "The host has not let you in.")
            }
        }
    }
    if !state.limits.check_join(ip) {
        tracing::warn!(%ip, "join rate limited");
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many requests. Try again in a minute.",
        );
    }
    let Ok(Json(req)) = body else {
        return json_error(StatusCode::BAD_REQUEST, "Send a JSON body with a name.");
    };
    match state.sessions.create_guest(&req.name) {
        Ok(s) => {
            tracing::info!(%ip, guest = %s.public_id, name = %s.name, "guest asked to join");
            let _ = state.actor.send(ActorMsg::LobbyChanged).await;
            let max_age = state.sessions.session_ms() / 1000 + 3600;
            let mut res = Json(MeResponse::from(Some(&s))).into_response();
            res.headers_mut().insert(
                SET_COOKIE,
                build_cookie(GUEST_COOKIE, &s.token, max_age, state.cfg.cookie_secure),
            );
            res
        }
        Err(JoinError::InvalidName) => json_error(
            StatusCode::BAD_REQUEST,
            "Please enter a name between 1 and 30 characters.",
        ),
        Err(JoinError::QueueFull) => json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The waiting room is full. Try again shortly.",
        ),
    }
}

/// `GET /api/me`: who am I and what state am I in?
pub async fn me(CurrentSession(current): CurrentSession) -> Response {
    let mut res = Json(MeResponse::from(current.as_ref())).into_response();
    res.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;

    fn store(max_pending: usize, max_guests: usize) -> (SessionStore, Arc<FakeClock>) {
        let clock = Arc::new(FakeClock::new(1_000_000));
        let mut vars = std::collections::HashMap::new();
        vars.insert("HOST_TOKEN".to_string(), "t".repeat(40));
        vars.insert("ALLOWED_ORIGIN".to_string(), "https://x.ts.net".to_string());
        vars.insert("VIDEO_PATH".to_string(), "Cargo.toml".to_string());
        vars.insert("MAX_PENDING".to_string(), max_pending.to_string());
        vars.insert("MAX_GUESTS".to_string(), max_guests.to_string());
        let cfg = Config::from_vars(&vars).unwrap();
        (SessionStore::new(&cfg, clock.clone()), clock)
    }

    #[test]
    fn tokens_are_random_and_url_safe() {
        let a = random_token(16);
        let b = random_token(16);
        assert_ne!(a, b);
        assert_eq!(a.len(), 22);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn names_are_validated() {
        assert_eq!(clean_name("  Sam  ").as_deref(), Some("Sam"));
        assert!(clean_name("   ").is_none());
        assert!(clean_name(&"x".repeat(31)).is_none());
        assert!(clean_name(&"é".repeat(30)).is_some());
        assert!(clean_name("a\u{0}b").is_none());
    }

    #[test]
    fn guest_lifecycle() {
        let (st, _) = store(20, 6);
        let g = st.create_guest("Sam").unwrap();
        assert_eq!(g.status, Status::Pending);
        assert!(!st.can_view(&g.token));
        let g2 = st.approve(&g.public_id).unwrap();
        assert_eq!(g2.status, Status::Approved);
        assert!(st.can_view(&g.token));
        assert_eq!(st.approve(&g.public_id), Err(LobbyError::WrongState));
        st.kick(&g.public_id).unwrap();
        assert!(!st.can_view(&g.token));
        assert_eq!(st.get(&g.token).unwrap().status, Status::Kicked);
    }

    #[test]
    fn deny_only_pending() {
        let (st, _) = store(20, 6);
        let g = st.create_guest("Sam").unwrap();
        st.deny(&g.public_id).unwrap();
        assert_eq!(st.get(&g.token).unwrap().status, Status::Denied);
        assert_eq!(st.deny(&g.public_id), Err(LobbyError::WrongState));
        assert_eq!(st.approve(&g.public_id), Err(LobbyError::WrongState));
        assert_eq!(st.approve("nope"), Err(LobbyError::NotFound));
    }

    #[test]
    fn lobby_order_is_stable_within_a_millisecond() {
        let (st, _) = store(20, 6);
        let names: Vec<String> = (0..10).map(|i| format!("g{i}")).collect();
        for n in &names {
            st.create_guest(n).unwrap();
        }
        let got: Vec<String> = st
            .guests_with(Status::Pending)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(got, names);
    }

    #[test]
    fn pending_queue_is_capped() {
        let (st, _) = store(2, 6);
        st.create_guest("a").unwrap();
        st.create_guest("b").unwrap();
        assert_eq!(st.create_guest("c"), Err(JoinError::QueueFull));
    }

    #[test]
    fn approved_guests_are_capped() {
        let (st, _) = store(20, 1);
        let a = st.create_guest("a").unwrap();
        let b = st.create_guest("b").unwrap();
        st.approve(&a.public_id).unwrap();
        assert_eq!(st.approve(&b.public_id), Err(LobbyError::RoomFull));
    }

    #[test]
    fn sessions_expire() {
        let (st, clock) = store(20, 6);
        let p = st.create_guest("pending").unwrap();
        let a = st.create_guest("approved").unwrap();
        st.approve(&a.public_id).unwrap();
        clock.advance_ms(31 * 60_000);
        assert!(
            st.get(&p.token).is_none(),
            "pending expires after 30 minutes"
        );
        assert!(st.can_view(&a.token));
        clock.advance_ms(12 * 3_600_000);
        assert!(!st.can_view(&a.token), "approval expires after 12 hours");
        assert_eq!(st.cleanup().len(), 2);
    }

    #[test]
    fn only_one_host_session() {
        let (st, _) = store(20, 6);
        let (h1, old) = st.login_host();
        assert!(old.is_empty());
        let (h2, old) = st.login_host();
        assert_eq!(old, vec![h1.token.clone()]);
        assert!(st.get(&h1.token).is_none());
        assert!(st.get(&h2.token).unwrap().can_view());
    }

    #[test]
    fn cookie_parsing() {
        let mut h = HeaderMap::new();
        h.append(COOKIE, HeaderValue::from_static("a=1; wp_guest=abc"));
        h.append(COOKIE, HeaderValue::from_static("wp_host=xyz"));
        assert_eq!(cookie_value(&h, GUEST_COOKIE), Some("abc"));
        assert_eq!(cookie_value(&h, HOST_COOKIE), Some("xyz"));
        assert_eq!(cookie_value(&h, "missing"), None);
        let c = build_cookie("wp_guest", "v", 60, true);
        assert_eq!(
            c.to_str().unwrap(),
            "wp_guest=v; HttpOnly; SameSite=Strict; Path=/; Max-Age=60; Secure"
        );
    }
}
