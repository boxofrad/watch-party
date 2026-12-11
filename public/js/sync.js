// Applies authoritative room state to a <video> element, with drift correction
// and echo suppression for programmatic changes.

export const HARD_SEEK_S = 0.3;
export const DEAD_BAND_S = 0.04;
export const PAUSED_TOLERANCE_S = 0.05;
export const SLOW_RATE = 0.97;
export const FAST_RATE = 1.03;
/** Hard resyncs that don't stick back off: 3 s, 6 s, 12 s ... up to 20 s apart. */
export const HARD_SYNC_COOLDOWN_MS = 3000;
export const MAX_HARD_SYNC_COOLDOWN_MS = 20000;
/** How far ahead to aim a hard resync, in seconds, before we have measured any seeks. */
export const DEFAULT_LEAD_S = 0.5;
export const MIN_LEAD_S = 0.25;
export const MAX_LEAD_S = 6;
/** After a viewer's own play/pause/seek, leave the video alone this long for the server to answer. */
export const USER_ACTION_GRACE_MS = 2000;
/** Native scrubbing fires many seeks; send the position once it has settled this long. */
export const SEEK_SETTLE_MS = 250;
/** A pause is held back this long, so pauses caused by locking the phone can be told apart. */
export const PAUSE_SETTLE_MS = 300;
/** Seeks smaller than this (from where the video should be) are not treated as a viewer's skip. */
export const MIN_USER_SEEK_S = 0.5;
/** A hard resync that starts later than this gets one immediate retry. */
export const RETRY_LATE_S = 0.1;

/** iPhone, iPod, or iPad (which reports itself as a Mac with a touch screen). */
export function isIOS(nav = globalThis.navigator) {
  if (!nav) return false;
  const ua = nav.userAgent || '';
  return /iP(hone|ad|od)/.test(ua) || (/Macintosh/.test(ua) && (nav.maxTouchPoints || 0) > 1);
}

/**
 * Sync tuning for this device. Safari on iOS stutters when the playback rate changes
 * and seeks slowly, so there we correct only clearly noticeable drift, by seeking.
 */
export function syncOptionsFor(nav = globalThis.navigator) {
  return isIOS(nav) ? { rateCorrection: false, hardSeekS: 0.4 } : { rateCorrection: true, hardSeekS: HARD_SEEK_S };
}

/**
 * How far ahead to aim a hard resync: comfortably more than the slowest recent seek,
 * so the video is ready and waiting before the shared timeline gets there.
 * @param {number[]} recentSeekS  recent seek-until-ready durations in seconds
 */
export function leadFor(recentSeekS) {
  if (!recentSeekS.length) return DEFAULT_LEAD_S;
  const slowest = Math.max(...recentSeekS);
  return Math.min(MAX_LEAD_S, Math.max(MIN_LEAD_S, 1.5 * slowest + 0.15));
}

/**
 * Cooldown before the next unforced hard resync. If the previous one was recent, it
 * did not stick, so wait twice as long; otherwise start again from the base.
 */
export function nextCooldown(prevCooldownMs, msSinceLastHardSync) {
  if (msSinceLastHardSync < prevCooldownMs + 10000) {
    return Math.min(MAX_HARD_SYNC_COOLDOWN_MS, prevCooldownMs * 2);
  }
  return HARD_SYNC_COOLDOWN_MS;
}

/** Where the video should be, in seconds, at server time `serverNowMs`. */
export function expectedPosition(state, serverNowMs) {
  let p = state.position;
  if (state.playing) p += Math.max(0, serverNowMs - state.serverTime) / 1000;
  if (typeof state.duration === 'number') p = Math.min(p, state.duration);
  return Math.max(0, p);
}

/**
 * What to do about the error between the local position and the expected one while playing.
 * @param {{hardSeekS?: number, rateCorrection?: boolean}} [o]
 * @returns {{action: 'none'|'rate'|'seek', rate: number}}
 */
export function driftDecision(currentTime, expected, { hardSeekS = HARD_SEEK_S, rateCorrection = true } = {}) {
  const e = currentTime - expected;
  const a = Math.abs(e);
  if (a > hardSeekS) return { action: 'seek', rate: 1 };
  if (a >= DEAD_BAND_S && rateCorrection) return { action: 'rate', rate: e > 0 ? SLOW_RATE : FAST_RATE };
  return { action: 'none', rate: 1 };
}

/** True if `incoming` should replace `current` (version ordering). */
export function isNewer(current, incoming) {
  return !current || incoming.version >= current.version;
}

export class SyncEngine {
  /**
   * @param {HTMLVideoElement} video
   * @param {{serverNow: () => number}} clock
   * @param {object} [o]
   * @param {(status: string) => void} [o.onStatus] 'blocked' when autoplay is refused, 'ok' after
   * @param {(action: {type: 'play'|'pause'|'seek', position?: number}) => void} [o.onUserAction]
   *   the viewer played, paused or seeked with the browser's own controls (e.g. iPhone fullscreen)
   * @param {boolean} [o.rateCorrection]  nudge playbackRate for small drift (default true)
   * @param {number} [o.hardSeekS]        drift that triggers a hard resync (default 0.3 s)
   * @param {() => number} [o.now]        monotonic local time in ms (default performance.now)
   */
  constructor(video, clock, o = {}) {
    this.video = video;
    this.clock = clock;
    this.onStatus = o.onStatus || (() => {});
    this.onUserAction = o.onUserAction || (() => {});
    this.rateCorrection = o.rateCorrection ?? true;
    this.hardSeekS = o.hardSeekS ?? HARD_SEEK_S;
    this.now = o.now || (() => performance.now());
    this.state = null;
    this.enabled = false;
    this.recentSeekS = []; // last few seek-until-ready durations
    this.cooldownMs = HARD_SYNC_COOLDOWN_MS;
    this._lastHardSync = -Infinity;
    this._retryNow = false; // the last hard resync started clearly late; retry without cooldown
    this._measureStart = false;
    this.startLatencyS = 0; // learned delay between play() and frames moving
    this._busy = false; // a seek (or a parked hard resync) is in progress
    this._plan = 0; // bumped to cancel an in-flight seek or hard resync
    // Echo suppression: changes we make ourselves must never be mistaken for the viewer's.
    // play/pause events follow their calls almost at once, so a short-lived count is enough.
    // Seeks can take seconds on a phone, so our own seeks are counted until `seeked` arrives.
    this._remote = { play: 0, pause: 0 };
    this._ownSeeks = 0;
    this._ownSeekTarget = 0;
    this._userUntil = 0; // until then, leave the video alone: a viewer action awaits the server
    this._ignorePauseUntil = 0; // pauses before this are the browser's, not the viewer's
    this._pendingPause = null;
    this._pendingSeek = null;
    this._userSeekFrom = null; // where the room was when the viewer started a seek
    this._timer = null;
    this.stats = {
      applies: 0,
      seeks: 0,
      hardSyncs: 0,
      rateChanges: 0,
      suppressed: 0,
      unsuppressed: 0,
      userActions: 0,
    };
    video.addEventListener('play', () => this._onMediaEvent('play'));
    video.addEventListener('pause', () => this._onMediaEvent('pause'));
    video.addEventListener('seeked', () => this._onMediaEvent('seeked'));
    // A seek we did not start: note where the room was when the viewer began scrubbing.
    video.addEventListener('seeking', () => {
      if (this._ownSeeks > 0 || !this.enabled || !this.state) return;
      if (this._userSeekFrom === null) this._userSeekFrom = this.expected();
      this._userUntil = this.now() + USER_ACTION_GRACE_MS;
    });
    // iOS pauses the video when leaving its fullscreen player, and when the phone locks or
    // Safari goes to the background. Neither is the viewer pausing the party.
    const browserPause = () => {
      this._ignorePauseUntil = this.now() + 1000;
    };
    video.addEventListener('webkitendfullscreen', browserPause);
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', () => {
        if (document.visibilityState === 'hidden') browserPause();
      });
      if (typeof window !== 'undefined') window.addEventListener('pagehide', browserPause);
    }
    video.addEventListener('loadedmetadata', () => this.apply(true));
  }

  _hidden() {
    return typeof document !== 'undefined' && document.visibilityState === 'hidden';
  }

  /**
   * A play, pause or seeked event. Ours are swallowed; anything else came from the browser's
   * own controls (e.g. the iPhone fullscreen player) and is passed on as the viewer's action.
   */
  _onMediaEvent(ev) {
    if (ev === 'seeked' && this._ownSeeks > 0) {
      this._ownSeeks--;
      // If the viewer seeked while ours was loading, the browser fires one `seeked` for
      // both, and the video ends up where the viewer put it rather than at our target.
      const viewerWon = this._ownSeeks === 0 && Math.abs(this.video.currentTime - this._ownSeekTarget) > 0.25;
      if (!viewerWon) {
        this.stats.suppressed++;
        return;
      }
    } else if (ev !== 'seeked' && this._remote[ev] > 0) {
      this._remote[ev]--;
      this.stats.suppressed++;
      return;
    }
    this.stats.unsuppressed++;
    const v = this.video;
    const s = this.state;
    if (!this.enabled || !s) return;
    if (ev === 'play') {
      clearTimeout(this._pendingPause);
      this._pendingPause = null;
      if (!s.playing) this._userAction({ type: 'play' });
    } else if (ev === 'pause') {
      if (v.ended || !s.playing) return;
      // Hold the video still while we wait to see whether this was the browser's doing.
      this._userUntil = this.now() + USER_ACTION_GRACE_MS;
      clearTimeout(this._pendingPause);
      this._pendingPause = setTimeout(() => {
        this._pendingPause = null;
        if (!v.paused || this._hidden() || this.now() < this._ignorePauseUntil) {
          this._userUntil = 0;
          this.apply(true);
          return;
        }
        this._userAction({ type: 'pause' });
      }, PAUSE_SETTLE_MS);
    } else {
      // Scrubbing fires a seek for every step; send only where it settles.
      this._userUntil = this.now() + USER_ACTION_GRACE_MS;
      clearTimeout(this._pendingSeek);
      this._pendingSeek = setTimeout(() => {
        this._pendingSeek = null;
        const from = this._userSeekFrom ?? this.expected();
        this._userSeekFrom = null;
        if (v.seeking) return; // still scrubbing; the next `seeked` settles it
        if (Math.abs(v.currentTime - from) < MIN_USER_SEEK_S) {
          this._userUntil = 0;
          return;
        }
        this._userAction({ type: 'seek', position: v.currentTime });
      }, SEEK_SETTLE_MS);
    }
  }

  _userAction(action) {
    this._userUntil = this.now() + USER_ACTION_GRACE_MS;
    this.stats.userActions++;
    this.onUserAction(action);
  }

  /** The viewer's action was refused (e.g. host-only mode): go back to the room's state. */
  revertUserAction() {
    clearTimeout(this._pendingPause);
    clearTimeout(this._pendingSeek);
    this._pendingPause = this._pendingSeek = null;
    this._userSeekFrom = null;
    this._userUntil = 0;
    this.apply(true);
  }

  /** True while a programmatic change is still waiting for its event. */
  get applyingRemote() {
    return this._remote.play + this._remote.pause + this._ownSeeks > 0;
  }

  /** Marks the next `play` or `pause` event as caused by us, so it never turns into a command. */
  expectEvent(event) {
    this._remote[event]++;
    setTimeout(() => {
      if (this._remote[event] > 0) this._remote[event]--;
    }, 1500);
  }

  /** Called after the user clicks "Join the party". */
  enable() {
    this.enabled = true;
    clearInterval(this._timer);
    this._timer = setInterval(() => this.apply(false), 1000);
    this.apply(true);
  }

  disable() {
    this.enabled = false;
    this._cancel();
    clearInterval(this._timer);
  }

  /** Accepts a state message from the server. Returns false if it was stale. */
  setState(state) {
    if (!isNewer(this.state, state)) return false;
    this.state = state;
    this._cancel();
    // The server has spoken; a viewer action we already sent is now reflected (or overruled).
    // One still settling (a pause or scrub in the last few hundred ms) keeps the video still.
    if (!this._pendingPause && !this._pendingSeek) this._userUntil = 0;
    this.apply(true);
    return true;
  }

  expected() {
    return this.state ? expectedPosition(this.state, this.clock.serverNow()) : 0;
  }

  /** Abandons any seek or parked resync in progress (a newer state wins). */
  _cancel() {
    this._plan++;
    this._busy = false;
  }

  /** Seeks, then calls `onReady` once the browser can play from there (or gives up waiting). */
  _seek(to, plan, onReady) {
    const v = this.video;
    // A seek that interrupts one still in flight gets a single `seeked` between them.
    if (!v.seeking) this._ownSeeks++;
    this._ownSeekTarget = to;
    this.stats.seeks++;
    let finished = false;
    const finish = () => {
      if (finished) return;
      finished = true;
      v.removeEventListener('seeked', onSeeked);
      v.removeEventListener('canplay', onCanPlay);
      if (plan === this._plan) onReady();
    };
    const onCanPlay = () => finish();
    const onSeeked = () => {
      if (v.readyState >= 3) finish();
      else v.addEventListener('canplay', onCanPlay);
    };
    v.addEventListener('seeked', onSeeked);
    // Safety net in case `seeked`/`canplay` never fire (slow mobile networks can take a while).
    setTimeout(() => {
      if (!finished && !v.seeking && this._ownSeeks > 0) this._ownSeeks--;
      finish();
    }, 10000);
    v.currentTime = to;
  }

  _play() {
    const v = this.video;
    if (!v.paused) return;
    this.expectEvent('play');
    const p = v.play();
    if (p && p.catch) {
      p.then(() => this.onStatus('ok')).catch((err) => {
        if (err && err.name === 'NotAllowedError') {
          // Some browsers fire play then pause when autoplay is refused; that pause is not the viewer's.
          this._ignorePauseUntil = this.now() + 1000;
          this.onStatus('blocked');
        }
      });
    }
  }

  _pause() {
    const v = this.video;
    if (v.paused) return;
    this.expectEvent('pause');
    v.pause();
  }

  _rate(r) {
    if (this.video.playbackRate !== r) {
      this.video.playbackRate = r;
      if (r !== 1) this.stats.rateChanges++;
    }
  }

  /**
   * Hard resync while the room is playing: pause, seek ahead by a safe margin, wait until
   * the video can play, then start exactly when the shared timeline reaches that point.
   * How long the seek takes no longer matters, as long as it is shorter than the margin.
   */
  _hardSync() {
    const plan = ++this._plan;
    this._busy = true;
    this._retryNow = false;
    this.stats.hardSyncs++;
    this._rate(1);
    this._pause();
    const s = this.state;
    const lead = leadFor(this.recentSeekS);
    let target = this.expected() + lead;
    if (typeof s.duration === 'number') target = Math.min(target, s.duration);
    const started = this.now();
    this._seek(target, plan, () => {
      const took = (this.now() - started) / 1000;
      this.recentSeekS.push(took);
      if (this.recentSeekS.length > 5) this.recentSeekS.shift();
      // Call play() slightly early: frames start moving a moment after it.
      const waitMs = (target - this.expected() - this.startLatencyS) * 1000;
      const start = (onTime) => {
        if (plan !== this._plan) return;
        this._busy = false;
        this._lastHardSync = this.now();
        // A start that was on time tells us how much play() lags; measure it at the next check.
        this._measureStart = onTime;
        this._play();
      };
      if (waitMs > 0) {
        setTimeout(() => start(true), waitMs);
      } else {
        // The seek took longer than the margin, so we start late. Unless it is only a
        // little late, allow one immediate retry: it aims further ahead, because this slow
        // seek is now remembered.
        this._retryNow = -waitMs / 1000 > RETRY_LATE_S && lead < MAX_LEAD_S;
        start(false);
      }
    });
  }

  /** Brings the video in line with the room state. `hard` = a new state, resync or rejoin. */
  apply(hard = false) {
    const v = this.video;
    if (!this.enabled || !this.state || this._busy) return;
    if (v.readyState < 1) return; // no metadata yet; loadedmetadata calls us again
    // The viewer just used the browser's own controls; don't undo that before the server answers.
    if (this.now() < this._userUntil) return;
    // A seek we did not start (the viewer scrubbing) is still loading; let it finish.
    if (v.seeking) return;
    this.stats.applies++;
    const s = this.state;
    const exp = this.expected();
    if (!s.playing) {
      this._pause();
      this._rate(1);
      if (Math.abs(v.currentTime - exp) > PAUSED_TOLERANCE_S) {
        const plan = ++this._plan;
        this._busy = true;
        this._seek(exp, plan, () => {
          this._busy = false;
          this.apply(false);
        });
      }
      return;
    }
    const atEnd = typeof s.duration === 'number' && exp >= s.duration - 0.05;
    if (atEnd) {
      this._pause();
      return;
    }
    const opts = { hardSeekS: this.hardSeekS, rateCorrection: this.rateCorrection };
    const err = v.currentTime - exp;
    this._learnStartLatency(err);
    const d = driftDecision(v.currentTime, exp, opts);
    const startingUp = hard && v.paused && Math.abs(err) > DEAD_BAND_S;
    const retry = this._retryNow && Math.abs(err) > RETRY_LATE_S;
    if (startingUp || retry) {
      this._hardSync();
      return;
    }
    if (d.action === 'seek') {
      const since = this.now() - this._lastHardSync;
      if (hard || this._retryNow || since >= this.cooldownMs) {
        if (!hard && !this._retryNow) this.cooldownMs = nextCooldown(this.cooldownMs, since);
        this._hardSync();
        return;
      }
      // Cooling down after a resync that did not stick: keep playing rather than
      // jumping again. Nudge the rate if this device allows it.
      if (this.rateCorrection) {
        const e = v.currentTime - exp;
        this._rate(e > 0 ? SLOW_RATE : FAST_RATE);
      }
      this._play();
      return;
    }
    this._rate(d.rate);
    this._play();
  }

  /**
   * After an on-time start, any remaining error is the delay between play() and frames
   * moving. Fold it into the estimate (bounded), so the next start compensates for it.
   */
  _learnStartLatency(err) {
    if (!this._measureStart || this.video.paused) return;
    this._measureStart = false;
    const behind = -err; // seconds behind the timeline
    if (Math.abs(behind) > 0.5) return; // something else happened (a stall); ignore
    this.startLatencyS = Math.min(0.5, Math.max(0, this.startLatencyS + 0.7 * behind));
  }

  /** Current error in seconds (positive = ahead), for debugging and the UI. */
  error() {
    return this.state ? this.video.currentTime - this.expected() : 0;
  }
}
