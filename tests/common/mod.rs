//! Shared helpers: spawn the real server on port 0 and talk to it.
#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use watchparty::app::{router, AppState};
use watchparty::clock::SystemClock;
use watchparty::config::Config;
use watchparty::ratelimit::RateLimits;

pub const TOKEN: &str = "test-host-token-0123456789abcdefghijklmnop";
pub const VIDEO_LEN: usize = 10_000;

pub struct TestServer {
    pub addr: SocketAddr,
    pub base: String,
    pub origin: String,
    pub http: reqwest::Client,
}

/// Deterministic fixture bytes: byte i is (i % 251).
pub fn video_bytes() -> Vec<u8> {
    (0..VIDEO_LEN).map(|i| (i % 251) as u8).collect()
}

fn fixture() -> PathBuf {
    let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fixture.mp4");
    if std::fs::metadata(&p).map(|m| m.len() as usize).ok() != Some(VIDEO_LEN) {
        std::fs::write(&p, video_bytes()).unwrap();
    }
    p
}

pub async fn spawn() -> TestServer {
    spawn_with(&[], RateLimits::new(1000, 1000)).await
}

pub async fn spawn_with(extra: &[(&str, &str)], limits: RateLimits) -> TestServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let mut vars: HashMap<String, String> = HashMap::new();
    vars.insert("HOST_TOKEN".into(), TOKEN.into());
    vars.insert("ALLOWED_ORIGIN".into(), origin.clone());
    vars.insert("COOKIE_SECURE".into(), "false".into());
    vars.insert(
        "VIDEO_PATH".into(),
        fixture().to_string_lossy().into_owned(),
    );
    for (k, v) in extra {
        vars.insert(k.to_string(), v.to_string());
    }
    let cfg = Config::from_vars(&vars).unwrap();
    let state = AppState::new(cfg, Arc::new(SystemClock), limits);
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    TestServer {
        addr,
        base: origin.clone(),
        origin,
        http,
    }
}

/// Extracts `name=value` from a Set-Cookie header.
pub fn cookie_from(res: &reqwest::Response) -> String {
    let sc = res
        .headers()
        .get("set-cookie")
        .expect("set-cookie")
        .to_str()
        .unwrap();
    sc.split(';').next().unwrap().to_string()
}

impl TestServer {
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    pub async fn host_cookie(&self) -> String {
        let res = self
            .http
            .get(self.url(&format!("/host/{TOKEN}")))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 303);
        cookie_from(&res)
    }

    pub async fn join(&self, name: &str) -> (String, serde_json::Value) {
        let res = self
            .http
            .post(self.url("/api/join"))
            .json(&serde_json::json!({ "name": name }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "join should succeed");
        let cookie = cookie_from(&res);
        (cookie, res.json().await.unwrap())
    }

    pub async fn video_status(&self, cookie: Option<&str>) -> u16 {
        let mut req = self
            .http
            .get(self.url("/video"))
            .header("range", "bytes=0-9");
        if let Some(c) = cookie {
            req = req.header("cookie", c);
        }
        req.send().await.unwrap().status().as_u16()
    }

    pub async fn ws(&self, cookie: Option<&str>, origin: Option<&str>) -> Result<Ws, u16> {
        let mut req = format!("ws://{}/ws", self.addr)
            .into_client_request()
            .unwrap();
        if let Some(c) = cookie {
            req.headers_mut()
                .insert("cookie", HeaderValue::from_str(c).unwrap());
        }
        if let Some(o) = origin {
            req.headers_mut()
                .insert("origin", HeaderValue::from_str(o).unwrap());
        }
        match tokio_tungstenite::connect_async(req).await {
            Ok((s, _)) => Ok(Ws { inner: s }),
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) => Err(r.status().as_u16()),
            Err(e) => panic!("ws error: {e}"),
        }
    }

    pub async fn ws_ok(&self, cookie: &str) -> Ws {
        self.ws(Some(cookie), Some(&self.origin.clone()))
            .await
            .expect("ws connect")
    }
}

pub struct Ws {
    pub inner: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl Ws {
    pub async fn send(&mut self, v: serde_json::Value) {
        self.inner
            .send(Message::Text(v.to_string().into()))
            .await
            .unwrap();
    }

    pub async fn send_raw(&mut self, s: String) {
        let _ = self.inner.send(Message::Text(s.into())).await;
    }

    /// Next JSON message, or None on close/timeout.
    pub async fn next(&mut self) -> Option<serde_json::Value> {
        loop {
            match tokio::time::timeout(Duration::from_secs(3), self.inner.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => {
                    return Some(serde_json::from_str(t.as_str()).unwrap())
                }
                Ok(Some(Ok(Message::Close(_)))) | Ok(None) | Ok(Some(Err(_))) | Err(_) => {
                    return None
                }
                Ok(Some(Ok(_))) => continue,
            }
        }
    }

    /// Waits for a message of the given type, skipping others.
    pub async fn expect(&mut self, ty: &str) -> serde_json::Value {
        loop {
            match self.next().await {
                Some(v) if v["type"] == ty => return v,
                Some(_) => continue,
                None => panic!("socket closed while waiting for {ty}"),
            }
        }
    }

    /// Waits for a message matching a predicate.
    pub async fn expect_where(
        &mut self,
        ty: &str,
        f: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        loop {
            let v = self.expect(ty).await;
            if f(&v) {
                return v;
            }
        }
    }

    /// True if the socket gets closed (draining any messages first).
    pub async fn closed(&mut self) -> bool {
        self.next_close_code().await.is_some()
    }

    pub async fn next_close_code(&mut self) -> Option<u16> {
        loop {
            match tokio::time::timeout(Duration::from_secs(3), self.inner.next()).await {
                Ok(Some(Ok(Message::Close(f)))) => {
                    return Some(f.map(|f| u16::from(f.code)).unwrap_or(1005))
                }
                Ok(None) | Ok(Some(Err(_))) => return Some(1006),
                Ok(Some(Ok(_))) => continue,
                Err(_) => return None,
            }
        }
    }
}
