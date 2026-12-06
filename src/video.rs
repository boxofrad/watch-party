//! Auth-gated video delivery. Range handling is delegated to tower_http's ServeFile.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::HeaderValue;
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::app::AppState;
use crate::auth::Viewer;

/// `GET /video` (and HEAD): only for the host and approved guests.
pub async fn video(
    State(state): State<AppState>,
    Viewer(viewer): Viewer,
    req: Request,
) -> Response {
    let res = match ServeFile::new(&state.cfg.video_path).oneshot(req).await {
        Ok(r) => r.map(Body::new),
        Err(e) => match e {}, // ServeFile is infallible
    };
    let mut res = res.into_response();
    if res.status().is_success() {
        let h = res.headers_mut();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
        h.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=3600"),
        );
        // Re-check the session on every chunk so a kick also cuts off a response
        // that is already streaming.
        let sessions = state.sessions.clone();
        let token = viewer.token;
        res = res.map(|body| {
            Body::from_stream(body.into_data_stream().map(move |chunk| {
                if sessions.can_view(&token) {
                    chunk
                } else {
                    Err(axum::Error::new(std::io::Error::other("access revoked")))
                }
            }))
        });
    }
    res
}
