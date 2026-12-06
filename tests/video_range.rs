//! Range request behaviour of `/video` (delegated to tower_http ServeFile).

mod common;
use common::*;

async fn get(s: &TestServer, cookie: &str, range: Option<&str>) -> reqwest::Response {
    let mut req = s.http.get(s.url("/video")).header("cookie", cookie);
    if let Some(r) = range {
        req = req.header("range", r);
    }
    req.send().await.unwrap()
}

#[tokio::test]
async fn no_range_returns_whole_file() {
    let s = spawn().await;
    let c = s.host_cookie().await;
    let res = get(&s, &c, None).await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "video/mp4");
    assert_eq!(res.headers()["accept-ranges"], "bytes");
    assert_eq!(res.headers()["cache-control"], "private, max-age=3600");
    assert_eq!(
        res.headers()["content-length"],
        VIDEO_LEN.to_string().as_str()
    );
    assert_eq!(res.bytes().await.unwrap().to_vec(), video_bytes());
}

#[tokio::test]
async fn open_ended_range() {
    let s = spawn().await;
    let c = s.host_cookie().await;
    let res = get(&s, &c, Some("bytes=0-")).await;
    assert_eq!(res.status(), 206);
    assert_eq!(
        res.headers()["content-range"],
        format!("bytes 0-{}/{}", VIDEO_LEN - 1, VIDEO_LEN).as_str()
    );
    assert_eq!(res.bytes().await.unwrap().len(), VIDEO_LEN);

    let res = get(&s, &c, Some("bytes=9990-")).await;
    assert_eq!(res.status(), 206);
    assert_eq!(
        res.bytes().await.unwrap().to_vec(),
        video_bytes()[9990..].to_vec()
    );
}

#[tokio::test]
async fn bounded_range() {
    let s = spawn().await;
    let c = s.host_cookie().await;
    let res = get(&s, &c, Some("bytes=100-200")).await;
    assert_eq!(res.status(), 206);
    assert_eq!(res.headers()["content-type"], "video/mp4");
    assert_eq!(
        res.headers()["content-range"],
        format!("bytes 100-200/{VIDEO_LEN}").as_str()
    );
    assert_eq!(res.headers()["content-length"], "101");
    assert_eq!(
        res.bytes().await.unwrap().to_vec(),
        video_bytes()[100..=200].to_vec()
    );
}

#[tokio::test]
async fn suffix_range() {
    let s = spawn().await;
    let c = s.host_cookie().await;
    let res = get(&s, &c, Some("bytes=-500")).await;
    assert_eq!(res.status(), 206);
    assert_eq!(
        res.headers()["content-range"],
        format!("bytes {}-{}/{}", VIDEO_LEN - 500, VIDEO_LEN - 1, VIDEO_LEN).as_str()
    );
    assert_eq!(
        res.bytes().await.unwrap().to_vec(),
        video_bytes()[VIDEO_LEN - 500..].to_vec()
    );
}

#[tokio::test]
async fn invalid_range_is_416() {
    let s = spawn().await;
    let c = s.host_cookie().await;
    let res = get(&s, &c, Some(&format!("bytes={}-", VIDEO_LEN + 10))).await;
    assert_eq!(res.status(), 416);
    let res = get(&s, &c, Some("bytes=500-100")).await;
    assert_eq!(res.status(), 416);
}

#[tokio::test]
async fn video_requires_approval() {
    let s = spawn().await;
    assert_eq!(s.video_status(None).await, 403);
    let res = s
        .http
        .get(s.url("/video"))
        .header("range", "bytes=-500")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    assert_ne!(
        res.headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap()),
        Some("video/mp4")
    );
}
