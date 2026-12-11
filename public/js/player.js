// Player UI: custom controls, toasts, spinner, keyboard and fullscreen.
// Only explicit user actions on these controls send commands to the server.

import { SyncEngine, expectedPosition, syncOptionsFor } from './sync.js';

export function formatTime(s) {
  if (!Number.isFinite(s) || s < 0) s = 0;
  s = Math.floor(s);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = String(s % 60).padStart(2, '0');
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${sec}` : `${m}:${sec}`;
}

const TEMPLATE = `
  <div class="stage">
    <video playsinline preload="auto" disablepictureinpicture></video>
    <div class="spinner hidden" aria-hidden="true"></div>
    <div class="toast hidden" role="status" aria-live="polite"></div>
    <div class="gate">
      <button type="button" class="btn big join">Join the party</button>
      <p class="hint">Click to start. This lets your browser play sound.</p>
    </div>
    <div class="blocked hidden">
      <button type="button" class="btn big unblock">Click to enable playback</button>
    </div>
    <div class="notice hidden"></div>
    <div class="debug hidden" aria-hidden="true"></div>
  </div>
  <div class="controls">
    <input type="range" class="seek ctl" min="0" max="0" step="0.1" value="0" aria-label="Seek">
    <div class="row">
      <button type="button" class="btn icon ctl back" title="Back 10 s (←)" aria-label="Back 10 seconds">−10</button>
      <button type="button" class="btn icon ctl playpause" title="Play/pause (space)" aria-label="Play">▶</button>
      <button type="button" class="btn icon ctl fwd" title="Forward 10 s (→)" aria-label="Forward 10 seconds">+10</button>
      <span class="time">0:00 / 0:00</span>
      <span class="who"></span>
      <span class="spacer"></span>
      <button type="button" class="btn icon mute" title="Mute (m)" aria-label="Mute">🔊</button>
      <input type="range" class="volume" min="0" max="1" step="0.05" value="1" aria-label="Volume">
      <button type="button" class="btn resync" title="Resync (r)">Resync</button>
      <button type="button" class="btn icon fullscreen" title="Fullscreen (f)" aria-label="Fullscreen">⛶</button>
    </div>
  </div>`;

function describe(state, me) {
  const who = state.by ? (state.by === me.name ? 'You' : state.by) : null;
  const at = formatTime(state.position);
  switch (state.action) {
    case 'play':
      return who && `${who} pressed play`;
    case 'pause':
      return who && `${who} paused`;
    case 'seek':
      return who && `${who} jumped to ${at}`;
    case 'skip':
      return who && `${who} skipped to ${at}`;
    case 'ended':
      return 'The end. Thanks for watching!';
    case 'hostOnly':
      return state.hostOnly ? 'The host has taken control' : 'Everyone can control playback';
    default:
      return null;
  }
}

export class Player {
  /**
   * @param {HTMLElement} root  empty container
   * @param {object} o
   * @param {(msg: object) => void} o.send
   * @param {import('./clock.js').ClockSync} o.clock
   * @param {{name: string, isHost: boolean}} o.me
   */
  constructor(root, { send, clock, me }) {
    this.root = root;
    this.send = send;
    this.clock = clock;
    this.me = me;
    this.joined = false;
    this.scrubbing = false;
    root.classList.add('player');
    root.innerHTML = TEMPLATE;
    const q = (s) => root.querySelector(s);
    this.video = q('video');
    this.ui = {
      seek: q('.seek'),
      playpause: q('.playpause'),
      back: q('.back'),
      fwd: q('.fwd'),
      time: q('.time'),
      who: q('.who'),
      mute: q('.mute'),
      volume: q('.volume'),
      resync: q('.resync'),
      fullscreen: q('.fullscreen'),
      spinner: q('.spinner'),
      toast: q('.toast'),
      gate: q('.gate'),
      join: q('.join'),
      blocked: q('.blocked'),
      unblock: q('.unblock'),
      notice: q('.notice'),
      debug: q('.debug'),
    };
    this.sync = new SyncEngine(this.video, clock, {
      ...syncOptionsFor(navigator),
      onStatus: (s) => this.ui.blocked.classList.toggle('hidden', s !== 'blocked'),
      // The browser's own controls (the iPhone fullscreen player) act like ours.
      onUserAction: (a) => {
        if (!this.canControl()) {
          this.toast('Only the host can control playback right now.');
          this.sync.revertUserAction();
          return;
        }
        if (a.type === 'seek') this.command('seek', { position: a.position });
        else this.command(a.type);
      },
    });
    this.stats = { commandsSent: 0 };
    window.__wp = { player: this, sync: this.sync, stats: this.stats };
    this._bind();
    this._restoreVolume();
    this._render();
  }

  // ----- commands ------------------------------------------------------------

  command(type, extra = {}) {
    if (!this.canControl()) return;
    this.stats.commandsSent++;
    this.send({ type, ...extra });
  }

  canControl() {
    const s = this.sync.state;
    return this.joined && !!s && (!s.hostOnly || this.me.isHost);
  }

  togglePlay() {
    const s = this.sync.state;
    if (!s) return;
    this.command(s.playing ? 'pause' : 'play');
  }

  skip(delta) {
    this.command('skip', { delta });
  }

  // ----- server input --------------------------------------------------------

  /** Feed every `state` message here. */
  onState(state) {
    const first = !this.sync.state;
    const prev = this.sync.state;
    if (!this.sync.setState(state)) return;
    if (!first && prev && state.version > prev.version && state.action) {
      const text = describe(state, this.me);
      if (text) this.toast(text);
    }
    this._render();
  }

  /** Called when the user is kicked or the session ends. */
  revoke(message) {
    this.sync.disable();
    this.video.pause();
    this.video.removeAttribute('src');
    this.video.load();
    this.joined = false;
    this.root.classList.add('revoked');
    document.body.classList.add('revoked');
    this.ui.gate.classList.add('hidden');
    this.ui.notice.textContent = message;
    this.ui.notice.classList.remove('hidden');
    this._render();
  }

  /** Resync button: fresh clock burst, fresh state, hard apply. */
  async resync() {
    this.ui.resync.disabled = true;
    try {
      await this.clock.resync();
      this.send({ type: 'getState' });
      this.sync.apply(true);
    } finally {
      this.ui.resync.disabled = false;
    }
  }

  // ----- UI ------------------------------------------------------------------

  join() {
    if (this.joined) return;
    this.joined = true;
    this.root.classList.add('joined');
    this.ui.gate.classList.add('hidden');
    const v = this.video;
    v.src = '/video';
    // Start and stop playback inside the click so later programmatic play() is allowed
    // (Safari in particular wants a gesture-initiated play on the element).
    const wasMuted = v.muted;
    v.muted = true;
    this.sync.expectEvent('play');
    const p = v.play();
    let finished = false;
    const finish = () => {
      if (finished) return;
      finished = true;
      if (!v.paused) {
        this.sync.expectEvent('pause');
        v.pause();
      }
      v.muted = wasMuted;
      this.sync.enable();
      this._render();
    };
    if (p && p.then) p.then(finish, finish);
    else finish();
    // Never wait forever for a slow first load.
    setTimeout(finish, 3000);
    this._render();
  }

  toast(text) {
    const t = this.ui.toast;
    t.textContent = text;
    t.classList.remove('hidden');
    clearTimeout(this._toastTimer);
    this._toastTimer = setTimeout(() => t.classList.add('hidden'), 2500);
  }

  _restoreVolume() {
    const v = Number(localStorage.getItem('wp.volume'));
    if (Number.isFinite(v) && localStorage.getItem('wp.volume') !== null) this.video.volume = Math.min(1, Math.max(0, v));
    this.video.muted = localStorage.getItem('wp.muted') === '1';
    this.ui.volume.value = String(this.video.volume);
  }

  toggleFullscreen() {
    const doc = document;
    const el = this.root;
    if (doc.fullscreenElement || doc.webkitFullscreenElement) {
      (doc.exitFullscreen || doc.webkitExitFullscreen).call(doc);
    } else if (el.requestFullscreen) {
      el.requestFullscreen().catch(() => {});
    } else if (el.webkitRequestFullscreen) {
      el.webkitRequestFullscreen();
    } else if (this.video.webkitEnterFullscreen) {
      // iPhone: only the native player can go fullscreen.
      this.video.webkitEnterFullscreen();
    }
  }

  _bind() {
    const { ui, video: v } = this;
    ui.join.addEventListener('click', () => this.join());
    ui.unblock.addEventListener('click', () => {
      ui.blocked.classList.add('hidden');
      this.sync.apply(true);
    });
    ui.playpause.addEventListener('click', () => this.togglePlay());
    ui.back.addEventListener('click', () => this.skip(-10));
    ui.fwd.addEventListener('click', () => this.skip(10));
    ui.resync.addEventListener('click', () => this.resync());
    ui.fullscreen.addEventListener('click', () => this.toggleFullscreen());

    ui.seek.addEventListener('input', () => {
      this.scrubbing = true;
      this._renderTime(Number(ui.seek.value));
    });
    ui.seek.addEventListener('change', () => {
      this.scrubbing = false;
      this.command('seek', { position: Number(ui.seek.value) });
    });

    ui.volume.addEventListener('input', () => {
      v.volume = Number(ui.volume.value);
      v.muted = v.volume === 0;
      localStorage.setItem('wp.volume', String(v.volume));
      localStorage.setItem('wp.muted', v.muted ? '1' : '0');
    });
    ui.mute.addEventListener('click', () => {
      v.muted = !v.muted;
      localStorage.setItem('wp.muted', v.muted ? '1' : '0');
    });
    v.addEventListener('volumechange', () => {
      ui.mute.textContent = v.muted || v.volume === 0 ? '🔇' : '🔊';
    });

    // Buffering spinner.
    const showSpin = () => ui.spinner.classList.remove('hidden');
    const hideSpin = () => ui.spinner.classList.add('hidden');
    v.addEventListener('waiting', showSpin);
    v.addEventListener('stalled', () => {
      if (v.readyState < 3 && !v.paused) showSpin();
    });
    for (const ev of ['playing', 'canplay', 'seeked', 'pause']) v.addEventListener(ev, hideSpin);

    // Echo suppression: only a natural end (not one we caused) is reported.
    v.addEventListener('ended', () => {
      const s = this.sync.state;
      if (!this.sync.applyingRemote && s && s.playing) this.send({ type: 'ended' });
    });
    // Tell the server the film length if it does not know it yet.
    v.addEventListener('loadedmetadata', () => {
      const s = this.sync.state;
      if (s && s.duration == null && Number.isFinite(v.duration)) {
        this.send({ type: 'duration', duration: v.duration });
      }
      this._render();
    });
    v.addEventListener('timeupdate', () => this._renderTime());

    // Tabs in the background get throttled; check drift as soon as we are visible.
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') this.sync.apply(true);
    });

    document.addEventListener('keydown', (e) => this._onKey(e));

    // Hide controls after a while in fullscreen.
    const wake = () => {
      this.root.classList.remove('idle');
      clearTimeout(this._idleTimer);
      this._idleTimer = setTimeout(() => this.root.classList.add('idle'), 3000);
    };
    this.root.addEventListener('pointermove', wake);
    this.root.addEventListener('pointerdown', wake);
    document.addEventListener('keydown', wake);
    wake();

    // Media keys and the OS media overlay go through the same commands.
    if ('mediaSession' in navigator) {
      const ms = navigator.mediaSession;
      const set = (a, fn) => {
        try {
          ms.setActionHandler(a, fn);
        } catch {
          /* unsupported action */
        }
      };
      set('play', () => this.command('play'));
      set('pause', () => this.command('pause'));
      set('seekbackward', () => this.skip(-10));
      set('seekforward', () => this.skip(10));
    }

    // `?debug` in the address shows the readout without a keyboard (e.g. on a phone).
    if (new URLSearchParams(location.search).has('debug')) this.ui.debug.classList.remove('hidden');
    setInterval(() => this._renderDebug(), 500);
  }

  _onKey(e) {
    const t = e.target;
    if (t && (t.tagName === 'TEXTAREA' || (t.tagName === 'INPUT' && t.type === 'text'))) return;
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    let handled = true;
    switch (e.key) {
      case ' ':
      case 'k':
        if (t && t.tagName === 'BUTTON' && e.key === ' ') {
          handled = false; // let space activate the focused button
          break;
        }
        this.togglePlay();
        break;
      case 'ArrowLeft':
      case 'j':
        this.skip(-10);
        break;
      case 'ArrowRight':
      case 'l':
        this.skip(10);
        break;
      case 'f':
        this.toggleFullscreen();
        break;
      case 'm':
        this.video.muted = !this.video.muted;
        break;
      case 'r':
        this.resync();
        break;
      case 'd':
        this.ui.debug.classList.toggle('hidden');
        break;
      default:
        handled = false;
    }
    if (handled) e.preventDefault();
  }

  _duration() {
    const s = this.sync.state;
    if (s && typeof s.duration === 'number') return s.duration;
    return Number.isFinite(this.video.duration) ? this.video.duration : 0;
  }

  _render() {
    const s = this.sync.state;
    const { ui } = this;
    const can = this.canControl();
    for (const el of this.root.querySelectorAll('.ctl')) el.disabled = !can;
    const playing = !!(s && s.playing);
    this.root.classList.toggle('playing', playing);
    ui.playpause.textContent = playing ? '❚❚' : '▶';
    ui.playpause.setAttribute('aria-label', playing ? 'Pause' : 'Play');
    ui.seek.max = String(this._duration() || 0);
    ui.who.textContent = s && s.hostOnly && !this.me.isHost ? 'Host is controlling playback' : '';
    this._renderTime();
  }

  _renderTime(override) {
    const d = this._duration();
    let pos;
    if (override !== undefined) pos = override;
    else if (this.joined && this.video.readyState >= 1) pos = this.video.currentTime;
    else if (this.sync.state) pos = expectedPosition(this.sync.state, this.clock.serverNow());
    else pos = 0;
    if (!this.scrubbing || override !== undefined) {
      if (override === undefined) this.ui.seek.value = String(pos);
      const pct = d > 0 ? (100 * pos) / d : 0;
      this.ui.seek.style.setProperty('--pct', `${pct}%`);
    }
    this.ui.time.textContent = `${formatTime(pos)} / ${formatTime(d)}`;
  }

  _renderDebug() {
    if (this.ui.debug.classList.contains('hidden')) return;
    const sync = this.sync;
    const err = Math.round(sync.error() * 1000);
    const rtt = this.clock.lastRtt == null ? '?' : Math.round(this.clock.lastRtt);
    const lastSeek = sync.recentSeekS.length ? `${sync.recentSeekS.at(-1).toFixed(2)}s` : '–';
    this.ui.debug.textContent = [
      `drift ${err} ms`,
      `rtt ${rtt} ms`,
      `rate ${this.video.playbackRate}`,
      `resyncs ${sync.stats.hardSyncs}`,
      `last seek ${lastSeek}`,
      sync.rateCorrection ? 'nudges on' : 'nudges off',
    ].join(' · ');
  }

}
