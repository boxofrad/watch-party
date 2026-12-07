//! Integration tests: host login, guest lobby, approval, kick, WS checks, playback sync.

mod common;
use common::*;
use serde_json::json;
use watchparty::ratelimit::RateLimits;

#[tokio::test]
async fn healthz_is_open() {
    let s = spawn().await;
    let res = s.http.get(s.url("/healthz")).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["referrer-policy"], "no-referrer");
    assert_eq!(res.text().await.unwrap(), "ok");
}

#[tokio::test]
async fn host_login_sets_cookie_and_redirects() {
    let s = spawn().await;
    let res = s
        .http
        .get(s.url(&format!("/host/{TOKEN}")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 303);
    assert_eq!(res.headers()["location"], "/host.html");
    assert_eq!(res.headers()["referrer-policy"], "no-referrer");
    let sc = res.headers()["set-cookie"].to_str().unwrap();
    assert!(sc.starts_with("wp_host="));
    assert!(sc.contains("HttpOnly") && sc.contains("SameSite=Strict") && sc.contains("Path=/"));
    assert!(
        !sc.contains(TOKEN),
        "cookie is a fresh session id, not the token"
    );
    let c = cookie_from(&res);
    let me: serde_json::Value = s
        .http
        .get(s.url("/api/me"))
        .header("cookie", &c)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["role"], "host");
    assert_eq!(s.video_status(Some(&c)).await, 206);
}

#[tokio::test]
async fn bad_host_token_is_404_and_rate_limited() {
    let s = spawn_with(&[], RateLimits::new(5, 3)).await;
    for _ in 0..3 {
        let res = s
            .http
            .get(s.url("/host/wrong-token-wrong-token-wrong-token"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 404);
        assert!(res.headers().get("set-cookie").is_none());
    }
    let res = s
        .http
        .get(s.url("/host/wrong-token-wrong-token-wrong-token"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 429);
}

#[tokio::test]
async fn new_host_login_replaces_old_session() {
    let s = spawn().await;
    let old = s.host_cookie().await;
    let mut ws = s.ws_ok(&old).await;
    ws.expect("hello").await;
    let new = s.host_cookie().await;
    assert_eq!(ws.next_close_code().await, Some(4002));
    assert_eq!(s.video_status(Some(&old)).await, 403);
    assert_eq!(s.video_status(Some(&new)).await, 206);
}

#[tokio::test]
async fn full_guest_lifecycle() {
    let s = spawn().await;
    let host = s.host_cookie().await;
    let mut hws = s.ws_ok(&host).await;
    let hello = hws.expect("hello").await;
    assert_eq!(hello["role"], "host");

    // Guest asks to join.
    let (guest, me) = s.join("  Sam  ").await;
    assert_eq!(me["status"], "pending");
    assert_eq!(me["name"], "Sam");
    assert_eq!(
        s.video_status(Some(&guest)).await,
        403,
        "pending guest cannot fetch video"
    );

    let mut gws = s.ws_ok(&guest).await;
    assert_eq!(gws.expect("hello").await["status"], "pending");
    gws.expect("lobby:status").await;

    // Host sees the pending request.
    let lobby = hws
        .expect_where("lobby:update", |v| {
            v["pending"].as_array().unwrap().len() == 1
        })
        .await;
    let id = lobby["pending"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(lobby["pending"][0]["name"], "Sam");

    // Pending guests cannot control playback.
    gws.send(json!({"type": "play"})).await;
    assert_eq!(gws.expect("error").await["type"], "error");

    // Approve.
    hws.send(json!({"type": "approve", "id": id})).await;
    gws.expect("auth:approved").await;
    let st = gws.expect("state").await;
    assert_eq!(st["playing"], false);
    assert_eq!(s.video_status(Some(&guest)).await, 206);

    // Reconnecting approved guest goes straight in.
    let mut gws2 = s.ws_ok(&guest).await;
    assert_eq!(gws2.expect("hello").await["status"], "approved");
    gws2.expect("state").await;
    drop(gws2);

    // Kick.
    hws.send(json!({"type": "kick", "id": id})).await;
    gws.expect("auth:kicked").await;
    assert_eq!(gws.next_close_code().await, Some(4001));
    assert_eq!(
        s.video_status(Some(&guest)).await,
        403,
        "kicked guest loses video at once"
    );
    assert!(
        s.ws(Some(&guest), Some(&s.origin)).await.is_err(),
        "kicked guest cannot reconnect"
    );

    // A kicked cookie cannot simply re-request.
    let res = s
        .http
        .post(s.url("/api/join"))
        .header("cookie", &guest)
        .json(&json!({"name":"Sam"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
}

#[tokio::test]
async fn deny_flow() {
    let s = spawn().await;
    let host = s.host_cookie().await;
    let mut hws = s.ws_ok(&host).await;
    let (guest, _) = s.join("Eve").await;
    let mut gws = s.ws_ok(&guest).await;
    let lobby = hws
        .expect_where("lobby:update", |v| {
            v["pending"].as_array().unwrap().len() == 1
        })
        .await;
    let id = lobby["pending"][0]["id"].as_str().unwrap().to_string();
    hws.send(json!({"type": "deny", "id": id})).await;
    gws.expect("auth:denied").await;
    assert_eq!(gws.next_close_code().await, Some(4003));
    let me: serde_json::Value = s
        .http
        .get(s.url("/api/me"))
        .header("cookie", &guest)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["status"], "denied");
    assert_eq!(s.video_status(Some(&guest)).await, 403);
}

#[tokio::test]
async fn guests_cannot_use_host_commands() {
    let s = spawn().await;
    let host = s.host_cookie().await;
    let mut hws = s.ws_ok(&host).await;
    let (a, _) = s.join("A").await;
    let (_b, _) = s.join("B").await;
    let lobby = hws
        .expect_where("lobby:update", |v| {
            v["pending"].as_array().unwrap().len() == 2
        })
        .await;
    let a_id = lobby["pending"][0]["id"].as_str().unwrap().to_string();
    let b_id = lobby["pending"][1]["id"].as_str().unwrap().to_string();
    hws.send(json!({"type": "approve", "id": a_id})).await;
    let mut aws = s.ws_ok(&a).await;
    aws.expect("state").await;
    aws.send(json!({"type": "approve", "id": b_id})).await;
    assert!(aws.expect("error").await["message"]
        .as_str()
        .unwrap()
        .contains("host"));
    aws.send(json!({"type": "hostOnlyControls", "enabled": true}))
        .await;
    aws.expect("error").await;
    // B is still pending, so the host can approve them now.
    hws.send(json!({"type": "approve", "id": b_id})).await;
    hws.expect_where("lobby:update", |v| {
        v["pending"].as_array().unwrap().is_empty()
    })
    .await;
}

#[tokio::test]
async fn join_validation_queue_cap_and_rate_limit() {
    let s = spawn_with(&[("MAX_PENDING", "2")], RateLimits::new(1000, 1000)).await;
    let res = s
        .http
        .post(s.url("/api/join"))
        .json(&json!({"name": "   "}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let res = s
        .http
        .post(s.url("/api/join"))
        .json(&json!({"name": "x".repeat(31)}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let res = s
        .http
        .post(s.url("/api/join"))
        .body("garbage")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    s.join("one").await;
    s.join("two").await;
    let res = s
        .http
        .post(s.url("/api/join"))
        .json(&json!({"name": "three"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 503, "queue cap");

    let s = spawn_with(&[], RateLimits::new(2, 10)).await;
    s.join("a").await;
    s.join("b").await;
    let res = s
        .http
        .post(s.url("/api/join"))
        .json(&json!({"name": "c"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 429);
}

#[tokio::test]
async fn one_session_per_cookie() {
    let s = spawn().await;
    let (c, me1) = s.join("Sam").await;
    let res = s
        .http
        .post(s.url("/api/join"))
        .header("cookie", &c)
        .json(&json!({"name": "Other"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.headers().get("set-cookie").is_none());
    let me2: serde_json::Value = res.json().await.unwrap();
    assert_eq!(me1["id"], me2["id"]);
    assert_eq!(me2["name"], "Sam");
}

#[tokio::test]
async fn max_guests_is_enforced_on_approve() {
    let s = spawn_with(&[("MAX_GUESTS", "1")], RateLimits::new(1000, 1000)).await;
    let host = s.host_cookie().await;
    let mut hws = s.ws_ok(&host).await;
    s.join("A").await;
    s.join("B").await;
    let lobby = hws
        .expect_where("lobby:update", |v| {
            v["pending"].as_array().unwrap().len() == 2
        })
        .await;
    hws.send(json!({"type": "approve", "id": lobby["pending"][0]["id"]}))
        .await;
    hws.send(json!({"type": "approve", "id": lobby["pending"][1]["id"]}))
        .await;
    let err = hws.expect("error").await;
    assert!(err["message"].as_str().unwrap().contains("full"));
}

#[tokio::test]
async fn ws_rejects_bad_origin_and_missing_cookie() {
    let s = spawn().await;
    let host = s.host_cookie().await;
    assert_eq!(
        s.ws(Some(&host), Some("https://evil.example")).await.err(),
        Some(403)
    );
    assert_eq!(s.ws(Some(&host), None).await.err(), Some(403));
    assert_eq!(s.ws(None, Some(&s.origin)).await.err(), Some(401));
    assert_eq!(
        s.ws(Some("wp_guest=forged"), Some(&s.origin)).await.err(),
        Some(401)
    );
}

#[tokio::test]
async fn malformed_and_oversized_messages_do_not_crash() {
    let s = spawn().await;
    let host = s.host_cookie().await;
    let mut ws = s.ws_ok(&host).await;
    ws.expect("state").await;
    ws.send_raw("not json".into()).await;
    ws.expect("error").await;
    ws.send(json!({"type": "seek", "position": "ten"})).await;
    ws.expect("error").await;
    ws.send(json!({"type": "seek", "position": 1, "evil": true}))
        .await;
    ws.expect("error").await;
    // Oversized: the server drops the connection; it must keep serving others.
    ws.send_raw(format!(
        "{{\"type\":\"ping\",\"t0\":1,\"pad\":\"{}\"}}",
        "x".repeat(10_000)
    ))
    .await;
    assert!(ws.closed().await);
    let mut ws2 = s.ws_ok(&host).await;
    ws2.send(json!({"type": "ping", "t0": 42.0})).await;
    let pong = ws2.expect("pong").await;
    assert_eq!(pong["t0"], 42.0);
    assert!(pong["ts"].as_i64().unwrap() > 0);
}

#[tokio::test]
async fn playback_commands_broadcast_to_everyone() {
    let s = spawn().await;
    let host = s.host_cookie().await;
    let mut hws = s.ws_ok(&host).await;
    let (g, _) = s.join("Sam").await;
    let lobby = hws
        .expect_where("lobby:update", |v| {
            v["pending"].as_array().unwrap().len() == 1
        })
        .await;
    hws.send(json!({"type": "approve", "id": lobby["pending"][0]["id"]}))
        .await;
    let mut gws = s.ws_ok(&g).await;
    gws.expect("state").await;

    gws.send(json!({"type": "duration", "duration": 100.0}))
        .await;
    hws.expect_where("state", |v| v["duration"] == 100.0).await;

    gws.send(json!({"type": "seek", "position": 42.0})).await;
    let st = hws.expect_where("state", |v| v["action"] == "seek").await;
    assert_eq!(st["position"], 42.0);
    assert_eq!(st["by"], "Sam");
    let mine = gws.expect_where("state", |v| v["action"] == "seek").await;
    assert_eq!(
        mine["version"], st["version"],
        "sender receives the same state"
    );

    hws.send(json!({"type": "play"})).await;
    let st = gws.expect_where("state", |v| v["action"] == "play").await;
    assert_eq!(st["playing"], true);
    assert_eq!(st["by"], "Host");

    gws.send(json!({"type": "seek", "position": 1e9})).await;
    gws.expect("error").await;

    // Host-only mode.
    hws.send(json!({"type": "hostOnlyControls", "enabled": true}))
        .await;
    gws.expect_where("state", |v| v["hostOnly"] == true).await;
    gws.send(json!({"type": "pause"})).await;
    assert!(gws.expect("error").await["message"]
        .as_str()
        .unwrap()
        .contains("host"));
    hws.send(json!({"type": "pause"})).await;
    let st = gws.expect_where("state", |v| v["action"] == "pause").await;
    assert_eq!(st["playing"], false);
}

#[tokio::test]
async fn pending_guests_do_not_receive_state_broadcasts() {
    let s = spawn().await;
    let host = s.host_cookie().await;
    let mut hws = s.ws_ok(&host).await;
    let (g, _) = s.join("Lurker").await;
    let mut gws = s.ws_ok(&g).await;
    gws.expect("lobby:status").await;
    hws.send(json!({"type": "seek", "position": 5.0})).await;
    hws.expect_where("state", |v| v["action"] == "seek").await;
    // The guest should see nothing but possibly nothing at all within the timeout.
    while let Some(v) = gws.next().await {
        assert_ne!(
            v["type"], "state",
            "pending guest must not see playback state"
        );
        assert_ne!(v["type"], "participants");
    }
}
