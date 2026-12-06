//! Per-IP rate limiting and client IP extraction.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::time::Instant;

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::HeaderMap;
use governor::{DefaultKeyedRateLimiter, Quota, RateLimiter};

use crate::app::AppState;

pub struct RateLimits {
    join: DefaultKeyedRateLimiter<IpAddr>,
    host: DefaultKeyedRateLimiter<IpAddr>,
}

impl Default for RateLimits {
    fn default() -> Self {
        Self::new(5, 10)
    }
}

impl RateLimits {
    /// `join_per_min` guest requests and `host_per_min` host-link attempts per IP per minute.
    pub fn new(join_per_min: u32, host_per_min: u32) -> Self {
        let q = |n: u32| Quota::per_minute(NonZeroU32::new(n.max(1)).unwrap());
        RateLimits {
            join: RateLimiter::keyed(q(join_per_min)),
            host: RateLimiter::keyed(q(host_per_min)),
        }
    }

    pub fn check_join(&self, ip: IpAddr) -> bool {
        self.join.check_key(&ip).is_ok()
    }

    pub fn check_host(&self, ip: IpAddr) -> bool {
        self.host.check_key(&ip).is_ok()
    }

    /// Forgets idle keys so memory stays bounded.
    pub fn retain_recent(&self) {
        self.join.retain_recent();
        self.host.retain_recent();
    }
}

/// Simple token bucket for per-socket message limits.
pub struct TokenBucket {
    capacity: f64,
    tokens: f64,
    refill_per_sec: f64,
    last: Instant,
}

impl TokenBucket {
    pub fn new(capacity: f64, refill_per_sec: f64) -> Self {
        TokenBucket {
            capacity,
            tokens: capacity,
            refill_per_sec,
            last: Instant::now(),
        }
    }

    pub fn take(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Picks the client IP: the rightmost `X-Forwarded-For` entry when proxy headers
/// are trusted, otherwise the socket peer address.
pub fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>, trust_proxy: bool) -> IpAddr {
    let peer_ip = peer
        .map(|p| p.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    if !trust_proxy {
        return peer_ip;
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .rfind(|s| !s.is_empty())
        .and_then(|s| s.parse::<IpAddr>().ok())
        .unwrap_or(peer_ip)
}

/// Extractor for the client's IP address.
#[derive(Debug, Clone, Copy)]
pub struct ClientIp(pub IpAddr);

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0);
        Ok(ClientIp(client_ip(
            &parts.headers,
            peer,
            state.cfg.trust_proxy_headers,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn uses_peer_when_not_trusting_proxy() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4"));
        let peer: SocketAddr = "10.0.0.1:5000".parse().unwrap();
        assert_eq!(
            client_ip(&h, Some(peer), false),
            "10.0.0.1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn uses_rightmost_forwarded_entry() {
        let mut h = HeaderMap::new();
        h.append(
            "x-forwarded-for",
            HeaderValue::from_static("6.6.6.6, 1.1.1.1"),
        );
        h.append("x-forwarded-for", HeaderValue::from_static("100.64.0.7"));
        let peer: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        assert_eq!(
            client_ip(&h, Some(peer), true),
            "100.64.0.7".parse::<IpAddr>().unwrap()
        );
        let mut h = HeaderMap::new();
        h.insert(
            "x-forwarded-for",
            HeaderValue::from_static("6.6.6.6, garbage"),
        );
        assert_eq!(
            client_ip(&h, Some(peer), true),
            "127.0.0.1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn keyed_limits() {
        let l = RateLimits::new(2, 1);
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        let other: IpAddr = "5.6.7.8".parse().unwrap();
        assert!(l.check_join(ip));
        assert!(l.check_join(ip));
        assert!(!l.check_join(ip));
        assert!(l.check_join(other));
        assert!(l.check_host(ip));
        assert!(!l.check_host(ip));
    }

    #[test]
    fn token_bucket_limits_bursts() {
        let mut b = TokenBucket::new(3.0, 0.0);
        assert!(b.take() && b.take() && b.take());
        assert!(!b.take());
    }
}
