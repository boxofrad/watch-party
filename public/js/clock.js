// Server clock offset estimation (NTP-style ping/pong bursts).

/** One ping/pong exchange. t0 = local send time, ts = server time, t1 = local receive time. */
export function sample(t0, ts, t1) {
  const rtt = t1 - t0;
  return { rtt, offset: ts + rtt / 2 - t1 };
}

function median(xs) {
  const s = [...xs].sort((a, b) => a - b);
  const m = s.length >> 1;
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
}

/** Median offset of the `best` lowest-RTT samples. Returns null for no samples. */
export function estimateOffset(samples, best = 3) {
  const valid = samples.filter((s) => Number.isFinite(s.rtt) && s.rtt >= 0 && Number.isFinite(s.offset));
  if (!valid.length) return null;
  const lowest = [...valid].sort((a, b) => a.rtt - b.rtt).slice(0, best);
  return median(lowest.map((s) => s.offset));
}

/** Small moving average that resets on a big jump (e.g. the local clock changed). */
export class OffsetSmoother {
  constructor(size = 4, jumpMs = 1000) {
    this.size = size;
    this.jumpMs = jumpMs;
    this.values = [];
  }
  push(v) {
    const cur = this.value;
    if (cur !== null && Math.abs(v - cur) > this.jumpMs) this.values = [];
    this.values.push(v);
    if (this.values.length > this.size) this.values.shift();
    return this.value;
  }
  get value() {
    if (!this.values.length) return null;
    return this.values.reduce((a, b) => a + b, 0) / this.values.length;
  }
  reset() {
    this.values = [];
  }
}

export class ClockSync {
  /**
   * @param {object} o
   * @param {(msg: object) => void} o.send  sends a message to the server
   * @param {() => number} [o.now]           local clock in ms
   */
  constructor({ send, now = () => Date.now(), burstSize = 8, intervalMs = 30000, spacingMs = 50 }) {
    this.send = send;
    this.now = now;
    this.burstSize = burstSize;
    this.intervalMs = intervalMs;
    this.spacingMs = spacingMs;
    this.smoother = new OffsetSmoother();
    this.offset = 0;
    this.synced = false;
    this.lastRtt = null;
    this._pending = new Set();
    this._samples = [];
    this._timer = null;
    this._burstDone = null;
  }

  serverNow() {
    return this.now() + this.offset;
  }

  start() {
    this.stop();
    this.burst();
    this._timer = setInterval(() => this.burst(), this.intervalMs);
  }

  stop() {
    if (this._timer) clearInterval(this._timer);
    this._timer = null;
  }

  /** Forget history and measure again (Resync button). */
  async resync() {
    this.smoother.reset();
    return this.burst();
  }

  /** Runs one burst of pings. Resolves with the new offset (or the old one on timeout). */
  burst() {
    if (this._burstDone) return this._burstDone.promise;
    this._samples = [];
    this._pending.clear();
    let resolve;
    const promise = new Promise((r) => (resolve = r));
    this._burstDone = { promise, resolve };
    for (let i = 0; i < this.burstSize; i++) {
      setTimeout(() => {
        const t0 = this.now();
        this._pending.add(t0);
        try {
          this.send({ type: 'ping', t0 });
        } catch {
          /* socket closed; the timeout below finishes the burst */
        }
      }, i * this.spacingMs);
    }
    this._burstTimeout = setTimeout(() => this._finish(), this.burstSize * this.spacingMs + 2000);
    return promise;
  }

  handlePong(msg) {
    const t1 = this.now();
    if (!this._pending.delete(msg.t0)) return;
    this._samples.push(sample(msg.t0, msg.ts, t1));
    if (this._samples.length >= this.burstSize) this._finish();
  }

  _finish() {
    if (!this._burstDone) return;
    clearTimeout(this._burstTimeout);
    const est = estimateOffset(this._samples);
    if (est !== null) {
      this.offset = this.smoother.push(est);
      this.synced = true;
      this.lastRtt = Math.min(...this._samples.map((s) => s.rtt));
    }
    const { resolve } = this._burstDone;
    this._burstDone = null;
    this._pending.clear();
    resolve(this.offset);
  }
}
