//! Router, shared state and middleware.

use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
    X_FRAME_OPTIONS,
};
use axum::http::{HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use rust_embed::RustEmbed;
use tokio::sync::{broadcast, mpsc};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;

use crate::auth::{self, SessionStore};
use crate::clock::Clock;
use crate::config::Config;
use crate::ratelimit::RateLimits;
use crate::room_actor::{self, ActorMsg};
use crate::{video, ws};

#[derive(RustEmbed)]
#[folder = "public/"]
struct Assets;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub clock: Arc<dyn Clock>,
    pub sessions: Arc<SessionStore>,
    pub limits: Arc<RateLimits>,
    pub actor: mpsc::Sender<ActorMsg>,
    pub broadcast: broadcast::Sender<String>,
    pub next_conn_id: Arc<AtomicU64>,
}

impl AppState {
    /// Builds shared state and starts the room actor. Must run inside a tokio runtime.
    pub fn new(cfg: Config, clock: Arc<dyn Clock>, limits: RateLimits) -> Self {
        let sessions = Arc::new(SessionStore::new(&cfg, clock.clone()));
        let (btx, _) = broadcast::channel(64);
        let actor = room_actor::spawn(
            sessions.clone(),
            clock.clone(),
            btx.clone(),
            cfg.video_duration,
            cfg.max_guests,
        );
        let limits = Arc::new(limits);
        // Keep the rate limiter maps small.
        let l = limits.clone();
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(60));
            loop {
                t.tick().await;
                l.retain_recent();
            }
        });
        AppState {
            cfg: Arc::new(cfg),
            clock,
            sessions,
            limits,
            actor,
            broadcast: btx,
            next_conn_id: Arc::new(AtomicU64::new(1)),
        }
    }
}

/// Builds the content security policy. `connect-src` names the ws(s) origin explicitly
/// because older Safari versions do not treat `'self'` as covering WebSockets.
fn csp(allowed_origin: &str) -> HeaderValue {
    let ws_origin = allowed_origin
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    let v = format!(
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
         media-src 'self'; connect-src 'self' {ws_origin}; base-uri 'none'; form-action 'self'; \
         frame-ancestors 'none'"
    );
    HeaderValue::from_str(&v).unwrap_or_else(|_| HeaderValue::from_static("default-src 'self'"))
}

pub fn router(state: AppState) -> Router {
    let csp = csp(&state.cfg.allowed_origin);
    Router::new()
        .route("/healthz", get(healthz))
        .route("/host/{token}", get(auth::host_login))
        .route("/api/join", post(auth::join))
        .route("/api/me", get(auth::me))
        .route("/video", get(video::video))
        .route("/ws", get(ws::ws_handler))
        .fallback(static_asset)
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(SetResponseHeaderLayer::overriding(
            REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            CONTENT_SECURITY_POLICY,
            csp,
        ))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("cross-origin-opener-policy"),
            HeaderValue::from_static("same-origin"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
        ))
        // The default TraceLayer logs method and path only. The path of /host/<token>
        // would include the token, so request spans are only logged at debug level.
        .layer(
            TraceLayer::new_for_http().make_span_with(|req: &axum::http::Request<_>| {
                let path = req.uri().path();
                let path = if path.starts_with("/host/") {
                    "/host/<redacted>"
                } else {
                    path
                };
                tracing::debug_span!("request", method = %req.method(), path = %path)
            }),
        )
        .with_state(state)
}

async fn healthz() -> &'static str {
    "ok"
}

async fn static_asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    match Assets::get(path) {
        Some(file) => {
            let mime = file.metadata.mimetype().to_string();
            (
                [
                    (CONTENT_TYPE, mime),
                    (CACHE_CONTROL, "no-cache".to_string()),
                ],
                file.data,
            )
                .into_response()
        }
        None => not_found_page(),
    }
}

fn not_found_page() -> Response {
    match Assets::get("404.html") {
        Some(f) => (
            StatusCode::NOT_FOUND,
            [(CONTENT_TYPE, "text/html; charset=utf-8")],
            f.data,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "Not found").into_response(),
    }
}
