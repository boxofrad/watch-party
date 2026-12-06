// Client clock-offset maths, with simulated asymmetric latency and jitter.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { sample, estimateOffset, OffsetSmoother, ClockSync } from '../public/js/clock.js';

test('sample computes rtt and offset for symmetric latency', () => {
  // Client clock is 1000 ms behind the server. 50 ms each way.
  const t0 = 10_000;
  const ts = t0 + 1000 + 50;
  const t1 = t0 + 100;
  const s = sample(t0, ts, t1);
  assert.equal(s.rtt, 100);
  assert.equal(s.offset, 1000);
});

test('estimateOffset uses the median of the lowest-RTT samples', () => {
  const samples = [
    { rtt: 20, offset: 100 },
    { rtt: 22, offset: 104 },
    { rtt: 25, offset: 98 },
    { rtt: 400, offset: 300 }, // congested outlier
    { rtt: 300, offset: -200 },
  ];
  assert.equal(estimateOffset(samples), 100);
  assert.equal(estimateOffset([]), null);
  assert.equal(estimateOffset([{ rtt: NaN, offset: 1 }]), null);
});

/** Deterministic PRNG so the test is repeatable. */
function rng(seed) {
  return () => {
    seed = (seed * 1664525 + 1013904223) % 4294967296;
    return seed / 4294967296;
  };
}

test('estimate stays close under asymmetric latency and jitter', () => {
  const rand = rng(42);
  const trueOffset = -73_456; // client is ahead of the server
  const samples = [];
  let local = 1_000_000;
  for (let i = 0; i < 8; i++) {
    const up = 30 + rand() * 60; // 30-90 ms up
    const down = 15 + rand() * 20; // 15-35 ms down (asymmetric)
    const t0 = local;
    const ts = t0 + up + trueOffset;
    const t1 = t0 + up + down;
    samples.push(sample(t0, ts, t1));
    local += 200;
  }
  const est = estimateOffset(samples);
  // Error is bounded by half the asymmetry of the best samples (< ~40 ms here).
  assert.ok(Math.abs(est - trueOffset) < 40, `error ${est - trueOffset}`);
});

test('a single huge jitter spike does not move the estimate', () => {
  const base = [
    { rtt: 40, offset: 500 },
    { rtt: 42, offset: 505 },
    { rtt: 41, offset: 495 },
  ];
  const withSpike = [...base, { rtt: 2000, offset: 1500 }];
  assert.equal(estimateOffset(withSpike), estimateOffset(base));
});

test('OffsetSmoother averages small changes and resets on jumps', () => {
  const s = new OffsetSmoother(4, 1000);
  assert.equal(s.value, null);
  s.push(100);
  s.push(110);
  assert.equal(s.value, 105);
  s.push(5000); // clock changed
  assert.equal(s.value, 5000);
  for (const v of [10, 20, 30, 40, 50]) s.push(5000 + v);
  assert.equal(s.value, 5035, 'keeps only the last 4 values');
});

test('ClockSync runs a burst against a simulated server', async () => {
  let local = 50_000;
  const now = () => local;
  const trueOffset = 12_345;
  let clock;
  const send = (msg) => {
    // Respond asynchronously with 20 ms up / 10 ms down.
    setTimeout(() => {
      const ts = msg.t0 + 20 + trueOffset;
      local = msg.t0 + 30;
      clock.handlePong({ type: 'pong', t0: msg.t0, ts });
    }, 0);
  };
  clock = new ClockSync({ send, now, burstSize: 4, spacingMs: 1 });
  const offset = await clock.burst();
  assert.ok(Math.abs(offset - (trueOffset + 5)) < 1e-9, `offset ${offset}`);
  assert.equal(clock.synced, true);
  assert.equal(clock.lastRtt, 30);
  assert.equal(clock.serverNow(), local + offset);
});

test('ClockSync ignores unknown pongs', () => {
  const clock = new ClockSync({ send: () => {}, now: () => 0 });
  clock.handlePong({ type: 'pong', t0: 123, ts: 999 });
  assert.equal(clock.synced, false);
  assert.equal(clock.offset, 0);
});
