// The browser's own controls (e.g. the iPhone fullscreen player) act on the <video>
// directly. The sync engine must pass those on as the viewer's actions, and never
// mistake its own changes for them.
import { test, mock, beforeEach, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import { FakeVideo } from './fake-video.js';
import { SyncEngine, USER_ACTION_GRACE_MS } from '../public/js/sync.js';

let video, sync, actions;

beforeEach(() => {
  mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: 1_000_000 });
  actions = [];
  video = new FakeVideo({ seekDelayMs: () => 1800 }); // slow, phone-like seeks
  sync = new SyncEngine(video, { serverNow: () => Date.now() }, { now: () => Date.now(), onUserAction: (a) => actions.push(a) });
  sync.enable();
});

afterEach(() => mock.timers.reset());

async function run(ms) {
  for (let t = 0; t < ms; t += 10) {
    mock.timers.tick(10);
    await Promise.resolve();
  }
}

let version = 1;
function serverState(playing, position) {
  sync.setState({ version: ++version, playing, position, serverTime: Date.now(), duration: 600 });
}

async function playingInSync() {
  serverState(true, 10);
  await run(5000);
  assert.ok(!video.paused, 'playing');
  assert.ok(Math.abs(sync.error()) < 0.1, 'in sync');
  assert.deepEqual(actions, [], 'joining and resyncing sent nothing');
}

test('pausing with native controls pauses the party', async () => {
  await playingInSync();
  video.pause(); // the viewer taps pause in the fullscreen player
  await run(500);
  assert.deepEqual(actions, [{ type: 'pause' }]);
  await run(USER_ACTION_GRACE_MS - 600);
  assert.ok(video.paused, 'the video is not resumed while the server answers');
  // The server's answer is applied without echoing back.
  serverState(false, video.currentTime);
  await run(3000);
  assert.ok(video.paused);
  assert.equal(actions.length, 1);
});

test('playing with native controls plays the party', async () => {
  serverState(false, 20);
  await run(3000);
  assert.ok(video.paused);
  video.play();
  await run(100);
  assert.deepEqual(actions, [{ type: 'play' }]);
  serverState(true, 20);
  await run(3000);
  assert.ok(!video.paused);
  assert.equal(actions.length, 1);
});

test('scrubbing sends one seek, to where the scrub settled', async () => {
  await playingInSync();
  video.currentTime = 40;
  await run(100);
  video.currentTime = 70;
  await run(100);
  video.currentTime = 95; // final position
  await run(2500); // includes the slow seek completing
  assert.deepEqual(actions.map((a) => a.type), ['seek']);
  assert.ok(Math.abs(actions[0].position - 95) < 0.6, `seek to ${actions[0].position}`);
  // Echo: the server's seek state does not produce another seek command.
  serverState(true, actions[0].position);
  await run(5000);
  assert.equal(actions.length, 1);
  assert.ok(Math.abs(sync.error()) < 0.1);
});

test('tiny seeks are not treated as a skip', async () => {
  await playingInSync();
  video.currentTime = video.currentTime + 0.2;
  await run(3000);
  assert.deepEqual(actions, []);
});

test('leaving the iPhone fullscreen player does not pause everyone', async () => {
  await playingInSync();
  video._emit('webkitendfullscreen');
  video.pause(); // iOS pauses as fullscreen closes
  await run(500);
  assert.deepEqual(actions, []);
  await run(5000); // a parked resync with slow seeks
  assert.ok(!video.paused, 'playback resumes');
  assert.ok(Math.abs(sync.error()) < 0.1, 'and is back in sync');
});

test('the pause at the end of the film is not a viewer pause', async () => {
  await playingInSync();
  video.ended = true;
  video.pause();
  await run(1000);
  assert.deepEqual(actions, []);
});

test('a refused action (host-only mode) goes back to the room state', async () => {
  await playingInSync();
  sync.onUserAction = (a) => {
    actions.push(a);
    sync.revertUserAction();
  };
  video.pause();
  await run(500);
  assert.equal(actions.length, 1);
  await run(5000);
  assert.ok(!video.paused, 'resumed');
  assert.ok(Math.abs(sync.error()) < 0.1, 'and back in sync');
});

test('nothing is reported before the viewer joins the party', async () => {
  const v = new FakeVideo({ seekDelayMs: () => 100 });
  const seen = [];
  new SyncEngine(v, { serverNow: () => Date.now() }, { now: () => Date.now(), onUserAction: (a) => seen.push(a) });
  v.play();
  v.pause();
  await run(1000);
  assert.deepEqual(seen, []);
});

test("a viewer's seek during one of ours is not swallowed", async () => {
  serverState(false, 20);
  await run(4000);
  assert.ok(video.paused);
  serverState(false, 22); // the room moves, so we start a (slow) seek of our own
  await run(100);
  assert.ok(video.seeking, 'our seek is in flight');
  video.currentTime = 50; // the viewer scrubs before it finishes
  await run(2500);
  assert.deepEqual(actions.map((a) => a.type), ['seek']);
  assert.equal(actions[0].position, 50);
});
