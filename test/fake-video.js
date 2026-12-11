// A simulated <video> element for testing the sync engine without a browser.
// Time comes from Date.now(), so tests drive it with node:test's mock timers.
// Seeks take a configurable (e.g. random) time, like Safari on a phone.

export class FakeVideo {
  /**
   * @param {object} o
   * @param {() => number} o.seekDelayMs  how long each seek takes
   * @param {number} [o.playLatencyMs]    delay between play() and frames moving
   * @param {number} [o.duration]
   */
  constructor({ seekDelayMs, playLatencyMs = 50, duration = 600 }) {
    this.seekDelayMs = seekDelayMs;
    this.playLatencyMs = playLatencyMs;
    this.duration = duration;
    this.paused = true;
    this.seeking = false;
    this.readyState = 4;
    this.ended = false;
    this._pos = 0;
    this._t = Date.now();
    this._rate = 1;
    this._seekId = 0;
    this._stallUntil = 0;
    this._listeners = {};
    this.counts = { seeks: 0, plays: 0, pauses: 0, rateChanges: 0 };
  }

  addEventListener(ev, fn) {
    (this._listeners[ev] ||= new Set()).add(fn);
  }
  removeEventListener(ev, fn) {
    this._listeners[ev]?.delete(fn);
  }
  _emit(ev) {
    for (const fn of [...(this._listeners[ev] || [])]) fn({ type: ev });
  }

  /** Is the playhead moving right now? */
  _moving(now) {
    return !this.paused && !this.seeking && now >= this._t && now >= this._stallUntil;
  }

  get currentTime() {
    const now = Date.now();
    if (!this._moving(now)) return this._pos;
    const from = Math.max(this._t, this._stallUntil);
    return Math.min(this.duration, this._pos + ((now - from) / 1000) * this._rate);
  }

  /** Freezes the current position as the new base. */
  _rebase() {
    const now = Date.now();
    this._pos = this.currentTime;
    this._t = Math.max(now, this._t);
    if (this._stallUntil > now) this._t = this._stallUntil;
  }

  set currentTime(x) {
    this._rebase();
    this.counts.seeks++;
    this.seeking = true;
    this.readyState = 1;
    this._pos = x;
    this._emit('seeking');
    const id = ++this._seekId;
    setTimeout(() => {
      if (id !== this._seekId) return; // superseded by a newer seek
      this.seeking = false;
      this.readyState = 4;
      this._t = Date.now();
      this._emit('seeked');
      this._emit('canplay');
    }, this.seekDelayMs());
  }

  get playbackRate() {
    return this._rate;
  }
  set playbackRate(r) {
    if (r === this._rate) return;
    this._rebase();
    this._rate = r;
    this.counts.rateChanges++;
  }

  play() {
    if (!this.paused) return Promise.resolve();
    this._rebase();
    this.paused = false;
    this.counts.plays++;
    this._t = Date.now() + this.playLatencyMs;
    this._emit('play');
    return Promise.resolve();
  }

  pause() {
    if (this.paused) return;
    this._rebase();
    this.paused = true;
    this.counts.pauses++;
    this._emit('pause');
  }

  /** Simulates a buffering stall: the playhead stops for `ms`. */
  stall(ms) {
    this._rebase();
    this._stallUntil = Date.now() + ms;
    this._t = this._stallUntil;
  }
}

/** Deterministic PRNG. */
export function rng(seed) {
  return () => {
    seed = (seed * 1664525 + 1013904223) % 4294967296;
    return seed / 4294967296;
  };
}
