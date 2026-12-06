// Sync maths: expected position, drift decisions, version ordering.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { expectedPosition, driftDecision, isNewer, SLOW_RATE, FAST_RATE } from '../public/js/sync.js';

test('expected position while playing and paused', () => {
  const st = { version: 1, playing: true, position: 10, serverTime: 1000, duration: 100 };
  assert.equal(expectedPosition(st, 3500), 12.5);
  assert.equal(expectedPosition({ ...st, playing: false }, 3500), 10);
  assert.equal(expectedPosition(st, 500), 10, 'never goes backwards before serverTime');
  assert.equal(expectedPosition(st, 1_000_000), 100, 'clamped to duration');
  assert.equal(expectedPosition({ ...st, duration: null }, 1_000_000), 10 + 999);
});

test('drift decisions', () => {
  assert.deepEqual(driftDecision(10.02, 10), { action: 'none', rate: 1 });
  assert.deepEqual(driftDecision(10.1, 10), { action: 'rate', rate: SLOW_RATE });
  assert.deepEqual(driftDecision(9.9, 10), { action: 'rate', rate: FAST_RATE });
  assert.equal(driftDecision(10.5, 10).action, 'seek');
  assert.equal(driftDecision(9.0, 10).action, 'seek');
});

test('version ordering ignores stale state', () => {
  assert.equal(isNewer(null, { version: 1 }), true);
  assert.equal(isNewer({ version: 5 }, { version: 4 }), false);
  assert.equal(isNewer({ version: 5 }, { version: 5 }), true);
  assert.equal(isNewer({ version: 5 }, { version: 6 }), true);
});
