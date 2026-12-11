// End-to-end: real server binary, two browser contexts (host and guest).
// Run with: cargo build && npm run e2e
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';

const require = createRequire(import.meta.url);
const { chromium } = require('playwright');

const ROOT = path.resolve(import.meta.dirname, '..');
const BIN = process.env.WATCHPARTY_BIN || path.join(ROOT, 'target/debug/watchparty');
const FILM = path.join(ROOT, 'test-results/film.mp4');
const TOKEN = 'e2e-host-token-abcdefghijklmnopqrstuvwxyz012345';

let server, browser, base, host, guest, hostCtx, guestCtx;

function freePort() {
  return new Promise((resolve) => {
    const s = net.createServer();
    s.listen(0, '127.0.0.1', () => {
      const { port } = s.address();
      s.close(() => resolve(port));
    });
  });
}

function makeFilm() {
  if (fs.existsSync(FILM)) return;
  fs.mkdirSync(path.dirname(FILM), { recursive: true });
  execFileSync('ffmpeg', [
    '-hide_banner', '-loglevel', 'error', '-y',
    '-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=24:duration=60',
    '-f', 'lavfi', '-i', 'sine=frequency=440:duration=60',
    '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-g', '48', '-preset', 'veryfast',
    '-c:a', 'aac', '-shortest', '-movflags', '+faststart', FILM,
  ]);
}

async function waitForHealthy(url) {
  for (let i = 0; i < 100; i++) {
    try {
      const r = await fetch(url);
      if (r.ok) return;
    } catch {}
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error('server did not start');
}

/** currentTime of both pages, corrected for the moment each was sampled. */
async function positions() {
  const read = (p) => p.evaluate(() => ({ t: document.querySelector('video').currentTime, now: Date.now(), paused: document.querySelector('video').paused }));
  const [h, g] = await Promise.all([read(host), read(guest)]);
  const diff = g.t - h.t - (g.now - h.now) / 1000;
  return { host: h, guest: g, diff };
}

async function waitFor(fn, what, timeout = 10000) {
  const end = Date.now() + timeout;
  let last;
  while (Date.now() < end) {
    last = await fn();
    if (last) return last;
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`timed out waiting for ${what}`);
}

const videoState = (p) => p.evaluate(() => {
  const v = document.querySelector('video');
  return { t: v.currentTime, paused: v.paused, ready: v.readyState };
});

/** Wait until both players are within `tol` seconds of each other (and settled). */
async function inSync(tol = 0.3) {
  return waitFor(async () => {
    const p = await positions();
    return Math.abs(p.diff) < tol ? p : null;
  }, `players within ${tol}s`, 15000);
}

before(async () => {
  makeFilm();
  assert.ok(fs.existsSync(BIN), `build the server first: cargo build (${BIN})`);
  const port = await freePort();
  base = `http://127.0.0.1:${port}`;
  server = spawn(BIN, [], {
    env: {
      ...process.env,
      HOST_TOKEN: TOKEN,
      ALLOWED_ORIGIN: base,
      COOKIE_SECURE: 'false',
      BIND_ADDR: `127.0.0.1:${port}`,
      VIDEO_PATH: FILM,
      RUST_LOG: 'warn',
    },
    stdio: ['ignore', 'inherit', 'inherit'],
  });
  await waitForHealthy(`${base}/healthz`);
  browser = await chromium.launch({ args: ['--autoplay-policy=no-user-gesture-required'] });
  hostCtx = await browser.newContext();
  guestCtx = await browser.newContext();
  host = await hostCtx.newPage();
  guest = await guestCtx.newPage();
  for (const [name, p] of [['host', host], ['guest', guest]]) {
    p.on('pageerror', (e) => console.error(`[${name}] page error:`, e));
  }
});

after(async () => {
  await browser?.close();
  server?.kill();
});

const SHOTS = process.env.E2E_SCREENSHOTS;
async function shot(page, name) {
  if (SHOTS) await page.screenshot({ path: path.join(ROOT, 'test-results', `${name}.png`) });
}

test('two browsers stay in sync through the whole party flow', async (t) => {
  // Host signs in with the secret link; the token disappears from the URL.
  await host.goto(`${base}/host/${TOKEN}`);
  assert.equal(new URL(host.url()).pathname, '/host.html');
  await host.click('.join');

  // Guest asks to join.
  await guest.goto(`${base}/`);
  await guest.fill('#name', 'Sam');
  await guest.click('#join-btn');
  await guest.waitForSelector('#view-waiting:not(.hidden)');
  await shot(guest, 'guest-waiting');
  const before = await guestCtx.request.get(`${base}/video`, { headers: { range: 'bytes=0-1' } });
  assert.equal(before.status(), 403, 'pending guest cannot fetch the video');

  // Host approves; guest is taken to the player.
  await host.waitForSelector('#pending li');
  assert.match(await host.title(), /\(1\) waiting/);
  await shot(host, 'host-console-pending');
  await host.click('#pending .approve');
  await guest.waitForURL('**/watch.html');
  await guest.click('.join');
  await waitFor(async () => (await videoState(guest)).ready >= 1, 'guest metadata');
  await waitFor(async () => (await videoState(host)).ready >= 1, 'host metadata');

  // Host presses play: both play and line up.
  await host.click('.playpause');
  await waitFor(async () => !(await videoState(guest)).paused && !(await videoState(host)).paused, 'both playing');
  await new Promise((r) => setTimeout(r, 2500));
  let p = await inSync(0.3);
  t.diagnostic(`drift after play: ${Math.round(p.diff * 1000)} ms`);
  assert.ok(p.host.t > 1, 'host has been playing');
  await shot(host, 'host-playing');
  await shot(guest, 'guest-playing');
  assert.equal(await guest.textContent('.toast'), 'Host pressed play', 'guest saw who acted');

  // Guest pauses: both pause.
  // Controls fade out during playback; moving the mouse brings them back.
  await guest.mouse.move(400, 300);
  await guest.mouse.move(420, 320);
  await guest.click('.playpause');
  await waitFor(async () => (await videoState(guest)).paused && (await videoState(host)).paused, 'both paused');
  p = await inSync(0.1);

  // Host seeks to 30 s: both move there.
  await host.evaluate(() => {
    const s = document.querySelector('.seek');
    s.value = '30';
    s.dispatchEvent(new Event('input'));
    s.dispatchEvent(new Event('change'));
  });
  await waitFor(async () => {
    const [h, g] = await Promise.all([videoState(host), videoState(guest)]);
    return Math.abs(h.t - 30) < 0.1 && Math.abs(g.t - 30) < 0.1;
  }, 'both at 30 s');

  // Skip back with the keyboard on the guest, then play again.
  await guest.keyboard.press('ArrowLeft');
  await waitFor(async () => Math.abs((await videoState(host)).t - 20) < 0.1, 'host followed skip');
  await host.click('.playpause');
  await waitFor(async () => !(await videoState(guest)).paused, 'guest playing');
  await inSync(0.3);

  // Guest reloads and lands at the right position automatically.
  await guest.reload();
  await guest.click('.join');
  await waitFor(async () => !(await videoState(guest)).paused, 'guest playing after reload');
  await new Promise((r) => setTimeout(r, 1500));
  p = await inSync(0.3);
  t.diagnostic(`drift after reload: ${Math.round(p.diff * 1000)} ms`);
  assert.ok(p.guest.t > 20, `guest resumed at ${p.guest.t}`);

  // No feedback loops: the guest's echo-suppressed events never became commands.
  const stats = await guest.evaluate(() => ({ ...window.__wp.stats, ...window.__wp.sync.stats }));
  assert.equal(stats.commandsSent, 0, 'guest sent no commands after reload');

  // Native controls (e.g. the iPhone fullscreen player) act on the <video> directly.
  // Each must reach the host, and send exactly one command (no echo from the replies).
  const native = (fn) => guest.evaluate(fn);
  await native(() => document.querySelector('video').pause());
  await waitFor(async () => (await videoState(host)).paused, 'host paused by native pause');
  await native(() => {
    document.querySelector('video').currentTime = 45;
  });
  await waitFor(async () => Math.abs((await videoState(host)).t - 45) < 0.1, 'host followed native seek');
  await native(() => document.querySelector('video').play());
  await waitFor(async () => !(await videoState(host)).paused, 'host playing after native play');
  await new Promise((r) => setTimeout(r, 1500));
  p = await inSync(0.3);
  t.diagnostic(`drift after native controls: ${Math.round(p.diff * 1000)} ms`);
  const afterNative = await guest.evaluate(() => window.__wp.stats.commandsSent);
  assert.equal(afterNative, 3, 'one command each for native pause, seek and play');

  // Host kicks the guest: player is revoked and /video is forbidden at once.
  host.once('dialog', (d) => d.accept());
  await host.click('#participants .deny');
  await guest.waitForSelector('.notice:not(.hidden)');
  const after = await guestCtx.request.get(`${base}/video`, { headers: { range: 'bytes=0-1' } });
  assert.equal(after.status(), 403, 'kicked guest cannot fetch the video');
  const hostVideo = await hostCtx.request.get(`${base}/video`, { headers: { range: 'bytes=0-1' } });
  assert.equal(hostVideo.status(), 206);
});
