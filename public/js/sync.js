// Applies authoritative room state to a <video> element, with drift correction
// and echo suppression for programmatic changes.

export const HARD_SEEK_S = 0.3;
export const DEAD_BAND_S = 0.04;
export const PAUSED_TOLERANCE_S = 0.05;
export const SLOW_RATE = 0.97;
export const FAST_RATE = 1.03;

/** Where the video should be, in seconds, at server time `serverNowMs`. */
export function expectedPosition(state, serverNowMs) {
  let p = state.position;
  if (state.playing) p += Math.max(0, serverNowMs - state.serverTime) / 1000;
  if (typeof state.duration === 'number') p = Math.min(p, state.duration);
  return Math.max(0, p);
}

/**
 * What to do about the error between the local position and the expected one while playing.
 * @returns {{action: 'none'|'rate'|'seek', rate: number}}
 */
export function driftDecision(currentTime, expected) {
  const e = currentTime - expected;
  const a = Math.abs(e);
  if (a > HARD_SEEK_S) return { action: 'seek', rate: 1 };
  if (a >= DEAD_BAND_S) return { action: 'rate', rate: e > 0 ? SLOW_RATE : FAST_RATE };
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
   * @param {object} [hooks]
   * @param {(status: string) => void} [hooks.onStatus] 'blocked' when autoplay is refused, 'ok' after
   */
  constructor(video, clock, hooks = {}) {
    this.video = video;
    this.clock = clock;
    this.onStatus = hooks.onStatus || (() => {});
    this.state = null;
    this.enabled = false;
    this.seekLead = 0; // learned seek latency, in seconds
    this._seeking = false;
    this._remote = { play: 0, pause: 0, seeked: 0 };
    this._timer = null;
    this.stats = { applies: 0, seeks: 0, rateChanges: 0, suppressed: 0, unsuppressed: 0 };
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
    clearInterval(this._timer);
  }

  /** Accepts a state message from the server. Returns false if it was stale. */
  setState(state) {
    if (!isNewer(this.state, state)) return false;
    this.state = state;
    this.apply(true);
    return true;
  }

  expected() {
    return this.state ? expectedPosition(this.state, this.clock.serverNow()) : 0;
  }

  _seek(to) {
    const v = this.video;
    this.expectEvent('seeked');
    this._seeking = true;
    this.stats.seeks++;
    const started = performance.now();
    const done = () => {
      v.removeEventListener('seeked', done);
      this._seeking = false;
      const took = (performance.now() - started) / 1000;
      // Learn how long seeks take so the next one lands closer (bounded).
      this.seekLead = Math.min(1, Math.max(0, 0.7 * this.seekLead + 0.3 * took));
      this.apply(false);
    };
    v.addEventListener('seeked', done);
    // Safety net in case `seeked` never fires.
    setTimeout(() => {
      if (this._seeking) done();
    }, 4000);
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

  /** Brings the video in line with the room state. `hard` re-checks even small errors. */
  apply(hard = false) {
    const v = this.video;
    if (!this.enabled || !this.state || this._seeking) return;
    if (v.readyState < 1) return; // no metadata yet; loadedmetadata calls us again
    this.stats.applies++;
    const s = this.state;
    const exp = this.expected();
    if (!s.playing) {
      this._pause();
      this._rate(1);
      if (Math.abs(v.currentTime - exp) > PAUSED_TOLERANCE_S) this._seek(exp);
      return;
    }
    const atEnd = typeof s.duration === 'number' && exp >= s.duration - 0.05;
    if (atEnd) {
      this._pause();
      return;
    }
    const d = driftDecision(v.currentTime, exp);
    if (d.action === 'seek' || (hard && v.paused && Math.abs(v.currentTime - exp) > DEAD_BAND_S)) {
      this._rate(1);
      // Aim slightly ahead to make up for the time the seek itself takes.
      // The `seeked` handler calls apply() again, which then starts playback.
      this._seek(exp + this.seekLead);
      return;
    }
    this._rate(d.rate);
    this._play();
  }

  /** Current error in seconds (positive = ahead), for debugging and the UI. */
  error() {
    return this.state ? this.video.currentTime - this.expected() : 0;
  }
}
