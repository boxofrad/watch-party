//! WebSocket upgrade, validation and the per-socket loop.

use std::sync::atomic::Ordering;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::header::ORIGIN;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{broadcast, mpsc};

use crate::app::AppState;
use crate::auth::{session_from_headers, Status};
use crate::protocol::{ClientMsg, ServerMsg, MAX_MESSAGE_BYTES};
use crate::ratelimit::{ClientIp, TokenBucket};
use crate::room_actor::{ActorMsg, Outbound};

/// Messages per second a socket may send on average, and the burst allowance.
const MSG_RATE: f64 = 20.0;
const MSG_BURST: f64 = 40.0;
/// Close the socket after this many dropped (rate-limited or malformed) messages in a row.
const MAX_STRIKES: u32 = 50;

/// `GET /ws`
pub async fn ws_handler(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let origin_ok = headers
        .get(ORIGIN)
        .and_then(|o| o.to_str().ok())
        .is_some_and(|o| o == state.cfg.allowed_origin);
    if !origin_ok {
        tracing::warn!(%ip, "websocket rejected: bad origin");
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }
    let session = match session_from_headers(&state, &headers) {
        Some(s) if matches!(s.status, Status::Pending | Status::Approved) => s,
        Some(_) => return (StatusCode::FORBIDDEN, "Forbidden").into_response(),
        None => return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response(),
    };
    let ws = match ws {
        Ok(ws) => ws,
        Err(e) => return e.into_response(),
    };
    let token = session.token;
    ws.max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| run_socket(state, socket, token))
}

async fn run_socket(state: AppState, socket: WebSocket, token: String) {
    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (dtx, mut drx) = mpsc::channel::<Outbound>(64);
    // Subscribe before registering so no broadcast is missed.
    let mut brx = state.broadcast.subscribe();
    if state
        .actor
        .send(ActorMsg::Connect {
            conn_id,
            token: token.clone(),
            tx: dtx,
        })
        .await
        .is_err()
    {
        return;
    }

    let (mut sink, mut stream) = socket.split();
    let mut bucket = TokenBucket::new(MSG_BURST, MSG_RATE);
    let mut strikes: u32 = 0;

    loop {
        tokio::select! {
            frame = stream.next() => {
                let text = match frame {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Binary(_))) => { strikes += 1; continue; }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                };
                if !bucket.take() || text.len() > MAX_MESSAGE_BYTES {
                    strikes += 1;
                    if strikes > MAX_STRIKES { break; }
                    continue;
                }
                match serde_json::from_str::<ClientMsg>(text.as_str()) {
                    Ok(msg) if msg.is_well_formed() => {
                        strikes = 0;
                        if let ClientMsg::Ping { t0 } = msg {
                            // Answer pings here, without an actor hop, for the tightest timestamps.
                            let pong = ServerMsg::Pong { t0, ts: state.clock.now_ms() }.to_json();
                            if sink.send(Message::Text(pong.into())).await.is_err() { break; }
                        } else if state.actor.send(ActorMsg::Client { conn_id, msg }).await.is_err() {
                            break;
                        }
                    }
                    _ => {
                        strikes += 1;
                        if strikes > MAX_STRIKES { break; }
                        let err = ServerMsg::error("Malformed message.").to_json();
                        if sink.send(Message::Text(err.into())).await.is_err() { break; }
                    }
                }
            }
            out = drx.recv() => match out {
                Some(Outbound::Text(s)) => {
                    if sink.send(Message::Text(s.into())).await.is_err() { break; }
                }
                Some(Outbound::Close { code, reason }) => {
                    let _ = sink.send(Message::Close(Some(CloseFrame { code, reason: reason.into() }))).await;
                    break;
                }
                None => break,
            },
            b = brx.recv() => match b {
                Ok(s) => {
                    if state.sessions.can_view(&token)
                        && sink.send(Message::Text(s.into())).await.is_err()
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let _ = state.actor.send(ActorMsg::Resync { conn_id }).await;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
        }
    }
    let _ = state.actor.send(ActorMsg::Disconnect { conn_id }).await;
}
