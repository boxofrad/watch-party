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

import {
  isIOS,
  syncOptionsFor,
  leadFor,
  nextCooldown,
  HARD_SYNC_COOLDOWN_MS,
  MAX_HARD_SYNC_COOLDOWN_MS,
  DEFAULT_LEAD_S,
  MIN_LEAD_S,
  MAX_LEAD_S,
} from '../public/js/sync.js';

test('drift decisions respect device options', () => {
  assert.equal(driftDecision(10.35, 10, { hardSeekS: 0.4 }).action, 'rate');
  assert.equal(driftDecision(10.45, 10, { hardSeekS: 0.4 }).action, 'seek');
  assert.deepEqual(driftDecision(10.1, 10, { rateCorrection: false }), { action: 'none', rate: 1 });
});

test('iOS detection and per-device options', () => {
  const iphone = { userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15', maxTouchPoints: 5 };
  const ipad = { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15', maxTouchPoints: 5 };
  const mac = { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15', maxTouchPoints: 0 };
  const chrome = { userAgent: 'Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0', maxTouchPoints: 0 };
  assert.equal(isIOS(iphone), true);
  assert.equal(isIOS(ipad), true);
  assert.equal(isIOS(mac), false);
  assert.equal(isIOS(chrome), false);
  assert.equal(isIOS(undefined), false);
  assert.deepEqual(syncOptionsFor(iphone), { rateCorrection: false, hardSeekS: 0.4 });
  assert.equal(syncOptionsFor(chrome).rateCorrection, true);
});

test('resync lead covers the slowest recent seek, within bounds', () => {
  assert.equal(leadFor([]), DEFAULT_LEAD_S);
  assert.equal(leadFor([0.01]), MIN_LEAD_S);
  assert.ok(leadFor([0.2, 1.2, 0.4]) > 1.2);
  assert.equal(leadFor([30]), MAX_LEAD_S);
});

test('hard resyncs that do not stick back off', () => {
  assert.equal(nextCooldown(HARD_SYNC_COOLDOWN_MS, 4000), 2 * HARD_SYNC_COOLDOWN_MS);
  assert.equal(nextCooldown(12000, 13000), 24000 > MAX_HARD_SYNC_COOLDOWN_MS ? MAX_HARD_SYNC_COOLDOWN_MS : 24000);
  assert.equal(nextCooldown(12000, 60000), HARD_SYNC_COOLDOWN_MS, 'resets after a quiet spell');
});
