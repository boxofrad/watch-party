// WebSocket wrapper with JSON messages and reconnect with backoff.

/** Close codes after which reconnecting is pointless. */
export const FINAL_CODES = new Set([4001, 4002, 4003, 4401]);

export class Connection {
  /**
   * @param {object} o
   * @param {(msg: object) => void} o.onMessage
   * @param {(status: 'connecting'|'open'|'closed', code?: number) => void} [o.onStatus]
   */
  constructor({ onMessage, onStatus = () => {} }) {
    this.onMessage = onMessage;
    this.onStatus = onStatus;
    this.ws = null;
    this.attempt = 0;
    this.stopped = false;
    this._timer = null;
  }

  url() {
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    return `${proto}//${location.host}/ws`;
  }

  connect() {
    this.stopped = false;
    clearTimeout(this._timer);
    this.onStatus('connecting');
    const ws = new WebSocket(this.url());
    this.ws = ws;
    ws.onopen = () => {
      this.attempt = 0;
      this.onStatus('open');
    };
    ws.onmessage = (ev) => {
      let msg;
      try {
        msg = JSON.parse(ev.data);
      } catch {
        return;
      }
      this.onMessage(msg);
    };
    ws.onclose = (ev) => {
      if (this.ws !== ws) return;
      this.ws = null;
      if (FINAL_CODES.has(ev.code)) {
        this.stopped = true;
        this.onStatus('closed', ev.code);
        return;
      }
      this.onStatus('connecting', ev.code);
      if (!this.stopped) this._schedule();
    };
  }

  _schedule() {
    // 0.5 s, 1 s, 2 s ... up to 10 s, with jitter.
    const base = Math.min(10000, 500 * 2 ** this.attempt);
    this.attempt++;
    const delay = base / 2 + Math.random() * (base / 2);
    this._timer = setTimeout(() => this.connect(), delay);
  }

  /** Reconnect immediately if we are waiting to retry (e.g. the tab became visible). */
  nudge() {
    if (!this.ws && !this.stopped) {
      clearTimeout(this._timer);
      this.connect();
    }
  }

  get open() {
    return !!this.ws && this.ws.readyState === WebSocket.OPEN;
  }

  send(msg) {
    if (this.open) this.ws.send(JSON.stringify(msg));
  }

  close() {
    this.stopped = true;
    clearTimeout(this._timer);
    if (this.ws) this.ws.close();
  }
}
