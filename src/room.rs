//! Pure playback state machine. No async, no I/O: time is passed in.

/// Upper bound for any film duration or position (24 hours).
pub const MAX_DURATION: f64 = 24.0 * 3600.0;
/// An `ended` report is only believed if the server expects to be this close to the end.
const ENDED_TOLERANCE_S: f64 = 5.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Participant {
    pub name: String,
    pub is_host: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Play,
    Pause,
    Seek {
        position: f64,
    },
    Skip {
        delta: f64,
    },
    /// A client's video reached its end.
    Ended,
}

impl Command {
    fn action(&self) -> &'static str {
        match self {
            Command::Play => "play",
            Command::Pause => "pause",
            Command::Seek { .. } => "seek",
            Command::Skip { .. } => "skip",
            Command::Ended => "ended",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// Host-only mode is on and the sender is not the host.
    HostOnly,
    /// A number was NaN, infinite or absurd.
    InvalidValue,
    /// The command would change nothing (for example a stale `ended`).
    Ignored,
}

/// A snapshot of shared state, sent to every client after each change.
#[derive(Debug, Clone, PartialEq)]
pub struct StateUpdate {
    pub version: u64,
    pub playing: bool,
    pub position: f64,
    pub server_time: i64,
    pub duration: Option<f64>,
    pub host_only: bool,
    /// Who caused this change, if anyone.
    pub by: Option<String>,
    /// What they did: play, pause, seek, skip, ended, hostOnly.
    pub action: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Room {
    version: u64,
    playing: bool,
    position: f64,
    server_time: i64,
    duration: Option<f64>,
    host_only: bool,
    last_by: Option<String>,
    last_action: Option<String>,
}

impl Room {
    pub fn new(now_ms: i64, duration: Option<f64>) -> Self {
        Room {
            version: 1,
            playing: false,
            position: 0.0,
            server_time: now_ms,
            duration,
            host_only: false,
            last_by: None,
            last_action: None,
        }
    }

    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn playing(&self) -> bool {
        self.playing
    }
    pub fn duration(&self) -> Option<f64> {
        self.duration
    }
    pub fn host_only(&self) -> bool {
        self.host_only
    }

    fn max_position(&self) -> f64 {
        self.duration.unwrap_or(MAX_DURATION)
    }

    fn clamp(&self, p: f64) -> f64 {
        p.clamp(0.0, self.max_position())
    }

    /// Where the video should be at `now_ms`.
    pub fn expected_position(&self, now_ms: i64) -> f64 {
        if self.playing {
            let elapsed = (now_ms - self.server_time) as f64 / 1000.0;
            self.clamp(self.position + elapsed.max(0.0))
        } else {
            self.position
        }
    }

    /// The current state, without changing anything.
    pub fn snapshot(&self) -> StateUpdate {
        StateUpdate {
            version: self.version,
            playing: self.playing,
            position: self.position,
            server_time: self.server_time,
            duration: self.duration,
            host_only: self.host_only,
            by: self.last_by.clone(),
            action: self.last_action.clone(),
        }
    }

    fn commit(
        &mut self,
        playing: bool,
        position: f64,
        now_ms: i64,
        by: Option<&str>,
        action: &str,
    ) -> StateUpdate {
        self.playing = playing;
        self.position = position;
        self.server_time = now_ms;
        self.version += 1;
        self.last_by = by.map(str::to_string);
        self.last_action = Some(action.to_string());
        self.snapshot()
    }

    /// Applies a playback command. Last write wins; every success bumps `version`.
    pub fn apply(
        &mut self,
        who: &Participant,
        cmd: Command,
        now_ms: i64,
    ) -> Result<StateUpdate, Denied> {
        if self.host_only && !who.is_host {
            return Err(Denied::HostOnly);
        }
        let current = self.expected_position(now_ms);
        let at_end = |p: f64| self.duration.is_some_and(|d| p >= d - 0.05);
        let action = cmd.action();
        let (playing, position) = match cmd {
            Command::Play => {
                // Pressing play at the very end starts again, like a normal player.
                let p = if at_end(current) { 0.0 } else { current };
                (true, p)
            }
            Command::Pause => (false, current),
            Command::Seek { position } => {
                if !position.is_finite() || position.abs() > MAX_DURATION * 2.0 {
                    return Err(Denied::InvalidValue);
                }
                let p = self.clamp(position);
                (self.playing && !at_end(p), p)
            }
            Command::Skip { delta } => {
                if !delta.is_finite() || delta.abs() > MAX_DURATION {
                    return Err(Denied::InvalidValue);
                }
                let p = self.clamp(current + delta);
                (self.playing && !at_end(p), p)
            }
            Command::Ended => {
                if !self.playing {
                    return Err(Denied::Ignored);
                }
                let d = match self.duration {
                    Some(d) => d,
                    None => return Err(Denied::Ignored),
                };
                if current < d - ENDED_TOLERANCE_S {
                    // A client that fell behind and reached an old end; ignore it.
                    return Err(Denied::Ignored);
                }
                (false, d)
            }
        };
        Ok(self.commit(playing, position, now_ms, Some(&who.name), action))
    }

    /// Records the film duration from a client report. Only the first sane report counts.
    /// Returns true if the duration changed.
    pub fn report_duration(&mut self, duration: f64) -> bool {
        if self.duration.is_some()
            || !duration.is_finite()
            || duration <= 0.0
            || duration > MAX_DURATION
        {
            return false;
        }
        self.duration = Some(duration);
        self.position = self.position.min(duration);
        self.version += 1;
        true
    }

    /// Switches host-only control mode. Only the host may call this (checked by the caller too).
    pub fn set_host_only(
        &mut self,
        who: &Participant,
        enabled: bool,
        now_ms: i64,
    ) -> Result<StateUpdate, Denied> {
        if !who.is_host {
            return Err(Denied::HostOnly);
        }
        // Re-anchor the position so the time base stays correct.
        let pos = self.expected_position(now_ms);
        self.host_only = enabled;
        let playing = self.playing;
        Ok(self.commit(playing, pos, now_ms, Some(&who.name), "hostOnly"))
    }

    /// If playback has run past the end, stop at the end. Called periodically.
    pub fn check_end(&mut self, now_ms: i64) -> Option<StateUpdate> {
        let d = self.duration?;
        if self.playing && self.expected_position(now_ms) >= d {
            Some(self.commit(false, d, now_ms, None, "ended"))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guest() -> Participant {
        Participant {
            name: "Sam".into(),
            is_host: false,
        }
    }
    fn host() -> Participant {
        Participant {
            name: "Host".into(),
            is_host: true,
        }
    }

    #[test]
    fn starts_paused_at_zero() {
        let r = Room::new(1000, None);
        let s = r.snapshot();
        assert!(!s.playing);
        assert_eq!(s.position, 0.0);
        assert_eq!(s.version, 1);
        assert_eq!(r.expected_position(99_999), 0.0);
    }

    #[test]
    fn play_advances_position_with_fake_clock() {
        let mut r = Room::new(0, Some(100.0));
        let s = r.apply(&guest(), Command::Play, 1000).unwrap();
        assert!(s.playing);
        assert_eq!(s.server_time, 1000);
        assert_eq!(s.by.as_deref(), Some("Sam"));
        assert_eq!(s.action.as_deref(), Some("play"));
        assert!((r.expected_position(3500) - 2.5).abs() < 1e-9);
    }

    #[test]
    fn pause_freezes_expected_position() {
        let mut r = Room::new(0, Some(100.0));
        r.apply(&guest(), Command::Play, 0).unwrap();
        let s = r.apply(&guest(), Command::Pause, 4000).unwrap();
        assert!(!s.playing);
        assert!((s.position - 4.0).abs() < 1e-9);
        assert!((r.expected_position(60_000) - 4.0).abs() < 1e-9);
    }

    #[test]
    fn seek_keeps_play_state_and_clamps() {
        let mut r = Room::new(0, Some(100.0));
        r.apply(&guest(), Command::Play, 0).unwrap();
        let s = r
            .apply(&guest(), Command::Seek { position: 50.0 }, 1000)
            .unwrap();
        assert!(s.playing);
        assert_eq!(s.position, 50.0);
        let s = r
            .apply(&guest(), Command::Seek { position: -5.0 }, 1000)
            .unwrap();
        assert_eq!(s.position, 0.0);
        let s = r
            .apply(&guest(), Command::Seek { position: 500.0 }, 1000)
            .unwrap();
        assert_eq!(s.position, 100.0);
        assert!(!s.playing, "seeking to the end stops playback");
    }

    #[test]
    fn seek_without_duration_clamps_to_max() {
        let mut r = Room::new(0, None);
        let s = r.apply(&guest(), Command::Seek { position: 1e9 }, 0);
        assert_eq!(s, Err(Denied::InvalidValue));
        let s = r
            .apply(
                &guest(),
                Command::Seek {
                    position: MAX_DURATION + 10.0,
                },
                0,
            )
            .unwrap();
        assert_eq!(s.position, MAX_DURATION);
    }

    #[test]
    fn skip_resolves_against_expected_position() {
        let mut r = Room::new(0, Some(100.0));
        r.apply(&guest(), Command::Play, 0).unwrap();
        let s = r
            .apply(&guest(), Command::Skip { delta: 10.0 }, 5000)
            .unwrap();
        assert!((s.position - 15.0).abs() < 1e-9);
        let s = r
            .apply(&guest(), Command::Skip { delta: -30.0 }, 5000)
            .unwrap();
        assert_eq!(s.position, 0.0);
    }

    #[test]
    fn rejects_non_finite_values() {
        let mut r = Room::new(0, Some(100.0));
        let v = r.version();
        assert_eq!(
            r.apply(&guest(), Command::Seek { position: f64::NAN }, 0),
            Err(Denied::InvalidValue)
        );
        assert_eq!(
            r.apply(
                &guest(),
                Command::Skip {
                    delta: f64::INFINITY
                },
                0
            ),
            Err(Denied::InvalidValue)
        );
        assert_eq!(r.version(), v, "denied commands do not bump the version");
    }

    #[test]
    fn versions_increase_monotonically_last_write_wins() {
        let mut r = Room::new(0, Some(100.0));
        let a = r
            .apply(&guest(), Command::Seek { position: 10.0 }, 0)
            .unwrap();
        let b = r
            .apply(&host(), Command::Seek { position: 20.0 }, 0)
            .unwrap();
        assert!(b.version > a.version);
        assert_eq!(r.snapshot().position, 20.0);
        assert_eq!(r.snapshot().by.as_deref(), Some("Host"));
    }

    #[test]
    fn host_only_mode_blocks_guests() {
        let mut r = Room::new(0, Some(100.0));
        assert_eq!(r.set_host_only(&guest(), true, 0), Err(Denied::HostOnly));
        let s = r.set_host_only(&host(), true, 0).unwrap();
        assert!(s.host_only);
        assert_eq!(r.apply(&guest(), Command::Play, 0), Err(Denied::HostOnly));
        assert!(r.apply(&host(), Command::Play, 0).is_ok());
        r.set_host_only(&host(), false, 0).unwrap();
        assert!(r.apply(&guest(), Command::Pause, 0).is_ok());
    }

    #[test]
    fn host_only_toggle_keeps_time_base() {
        let mut r = Room::new(0, Some(100.0));
        r.apply(&host(), Command::Play, 0).unwrap();
        r.set_host_only(&host(), true, 3000).unwrap();
        assert!((r.expected_position(5000) - 5.0).abs() < 1e-9);
    }

    #[test]
    fn end_of_video_stops_at_duration() {
        let mut r = Room::new(0, Some(10.0));
        r.apply(&guest(), Command::Play, 0).unwrap();
        assert!(r.check_end(5000).is_none());
        assert!(
            (r.expected_position(20_000) - 10.0).abs() < 1e-9,
            "expected is clamped"
        );
        let s = r.check_end(11_000).unwrap();
        assert!(!s.playing);
        assert_eq!(s.position, 10.0);
        assert!(r.check_end(12_000).is_none());
    }

    #[test]
    fn ended_report_is_validated() {
        let mut r = Room::new(0, Some(100.0));
        r.apply(&guest(), Command::Play, 0).unwrap();
        assert_eq!(
            r.apply(&guest(), Command::Ended, 10_000),
            Err(Denied::Ignored)
        );
        let s = r.apply(&guest(), Command::Ended, 98_000).unwrap();
        assert!(!s.playing);
        assert_eq!(s.position, 100.0);
        assert_eq!(
            r.apply(&guest(), Command::Ended, 99_000),
            Err(Denied::Ignored),
            "duplicate ended"
        );
    }

    #[test]
    fn play_at_end_restarts() {
        let mut r = Room::new(0, Some(10.0));
        r.apply(&guest(), Command::Seek { position: 10.0 }, 0)
            .unwrap();
        let s = r.apply(&guest(), Command::Play, 0).unwrap();
        assert!(s.playing);
        assert_eq!(s.position, 0.0);
    }

    #[test]
    fn duration_report_first_sane_wins() {
        let mut r = Room::new(0, None);
        assert!(!r.report_duration(f64::NAN));
        assert!(!r.report_duration(-1.0));
        assert!(!r.report_duration(MAX_DURATION * 2.0));
        assert!(r.report_duration(5400.0));
        assert!(!r.report_duration(5401.0));
        assert_eq!(r.duration(), Some(5400.0));
    }
}
