// Runs the real SyncEngine against a simulated <video> whose seeks are slow and
// unpredictable, like Safari on a phone over Tailscale. Before the parked-resync
// change this setup jumped 7-23 times a minute on average (89 at worst).
import { test, mock } from 'node:test';
import assert from 'node:assert/strict';
import { FakeVideo, rng } from './fake-video.js';
import { SyncEngine, syncOptionsFor } from '../public/js/sync.js';

const LAPTOP = syncOptionsFor({ userAgent: 'Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0' });
const IPHONE = syncOptionsFor({ userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X)' });

/** One simulated minute of playback with a buffering stall half way through. */
async function simulate({ seed, minSeekMs, maxSeekMs, options }) {
  mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: 1_000_000 });
  try {
    const r = rng(seed);
    const video = new FakeVideo({ seekDelayMs: () => minSeekMs + r() * (maxSeekMs - minSeekMs) });
    const sync = new SyncEngine(video, { serverNow: () => Date.now() }, { now: () => Date.now(), ...options });
    sync.enable();
    sync.setState({ version: 2, playing: true, position: 10, serverTime: Date.now(), duration: 600 });
    let directionChanges = 0;
    let lastSign = 0;
    for (let t = 0; t < 60_000; t += 10) {
      mock.timers.tick(10);
      await Promise.resolve();
      if (t === 30_000) video.stall(800);
      // Count the playhead lurching between ahead and behind by a visible amount while
      // it is actually playing (not while parked waiting for the timeline to catch up).
      if (video.paused || video.seeking) continue;
      const e = video.currentTime - sync.expected();
      const sign = e > 0.2 ? 1 : e < -0.2 ? -1 : 0;
      if (sign && lastSign && sign !== lastSign) directionChanges++;
      if (sign) lastSign = sign;
    }
    return { seeks: video.counts.seeks, directionChanges, finalErr: Math.abs(video.currentTime - sync.expected()), userActions: sync.stats.userActions };
  } finally {
    mock.timers.reset();
  }
}

for (const [name, options] of [['laptop', LAPTOP], ['iPhone', IPHONE]]) {
  for (const [minSeekMs, maxSeekMs] of [[30, 80], [200, 1500], [300, 2500]]) {
    test(`${name} settings, seeks ${minSeekMs}-${maxSeekMs} ms: settles without a seek loop`, async () => {
      for (let seed = 1; seed <= 20; seed++) {
        const r = await simulate({ seed, minSeekMs, maxSeekMs, options });
        const where = `seed ${seed}: ${JSON.stringify(r)}`;
        assert.ok(r.seeks <= 6, `too many seeks in a minute (${where})`);
        assert.ok(r.directionChanges <= 1, `playhead lurched back and forth (${where})`);
        assert.ok(r.finalErr < 0.1, `did not settle within 100 ms (${where})`);
        assert.equal(r.userActions, 0, `our own resyncs were mistaken for the viewer's (${where})`);
      }
    });
  }
}
