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
   * @param {boolean} [o.rateCorrection]  nudge playbackRate for small drift (default true)
   * @param {number} [o.hardSeekS]        drift that triggers a hard resync (default 0.3 s)
   * @param {() => number} [o.now]        monotonic local time in ms (default performance.now)
   */
  constructor(video, clock, o = {}) {
    this.video = video;
    this.clock = clock;
    this.onStatus = o.onStatus || (() => {});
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
    this._remote = { play: 0, pause: 0, seeked: 0 };
    this._timer = null;
    this.stats = { applies: 0, seeks: 0, hardSyncs: 0, rateChanges: 0, suppressed: 0, unsuppressed: 0 };
    for (const ev of ['play', 'pause', 'seeked']) {
      video.addEventListener(ev, () => {
        if (this._remote[ev] > 0) {
          this._remote[ev]--;
          this.stats.suppressed++;
        } else {
          this.stats.unsuppressed++;
        }
      });
    }
    video.addEventListener('loadedmetadata', () => this.apply(true));
  }

  /** True while a programmatic change is still waiting for its event. */
  get applyingRemote() {
    return this._remote.play + this._remote.pause + this._remote.seeked > 0;
  }

  /** Marks the next `event` as caused by us, so it never turns into a command. */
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
    this.expectEvent('seeked');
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
    setTimeout(finish, 10000);
    v.currentTime = to;
  }

  _play() {
    const v = this.video;
    if (!v.paused) return;
    this.expectEvent('play');
    const p = v.play();
    if (p && p.catch) {
      p.then(() => this.onStatus('ok')).catch((err) => {
        if (err && err.name === 'NotAllowedError') this.onStatus('blocked');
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
