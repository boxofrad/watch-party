// Guest landing page: ask to join, wait in the lobby, then go to the player.

import { Connection } from './conn.js';

const $ = (s) => document.querySelector(s);
const views = ['form', 'waiting', 'denied', 'kicked', 'host', 'expired'];

function show(view) {
  for (const v of views) $(`#view-${v}`).classList.toggle('hidden', v !== view);
}

let conn = null;

function waitForHost(name) {
  show('waiting');
  $('#waiting-name').textContent = name;
  if (conn) return;
  conn = new Connection({
    onMessage(msg) {
      switch (msg.type) {
        case 'auth:approved':
          location.href = '/watch.html';
          break;
        case 'auth:denied':
          show('denied');
          conn.close();
          break;
        case 'auth:kicked':
          show('kicked');
          conn.close();
          break;
        case 'hello':
          if (msg.status === 'approved' || msg.role === 'host') location.href = msg.role === 'host' ? '/host.html' : '/watch.html';
          break;
      }
    },
    onStatus(status, code) {
      $('#conn-status').textContent = status === 'open' ? '' : 'Reconnecting…';
      if (status === 'closed') {
        if (code === 4003) show('denied');
        else if (code === 4001) show('kicked');
        else if (code === 4401) {
          show('expired');
          conn = null;
        }
      }
    },
  });
  conn.connect();
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible' && conn) conn.nudge();
  });
}

async function me() {
  const res = await fetch('/api/me', { credentials: 'same-origin' });
  return res.json();
}

async function init() {
  let info;
  try {
    info = await me();
  } catch {
    info = {};
  }
  if (info.role === 'host') return show('host');
  switch (info.status) {
    case 'approved':
      location.replace('/watch.html');
      return;
    case 'pending':
      return waitForHost(info.name);
    case 'denied':
      return show('denied');
    case 'kicked':
      return show('kicked');
    default:
      show('form');
      $('#name').focus();
  }
}

$('#join-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const err = $('#join-error');
  err.textContent = '';
  const name = $('#name').value.trim();
  if (!name) {
    err.textContent = 'Please enter your name.';
    return;
  }
  const btn = $('#join-btn');
  btn.disabled = true;
  try {
    const res = await fetch('/api/join', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      credentials: 'same-origin',
      body: JSON.stringify({ name }),
    });
    const body = await res.json().catch(() => ({}));
    if (!res.ok) {
      err.textContent = body.error || 'Something went wrong. Please try again.';
      return;
    }
    if (body.role === 'host') return show('host');
    if (body.status === 'approved') {
      location.href = '/watch.html';
      return;
    }
    waitForHost(body.name || name);
  } catch {
    err.textContent = 'Could not reach the server. Please try again.';
  } finally {
    btn.disabled = false;
  }
});

for (const b of document.querySelectorAll('.retry')) {
  b.addEventListener('click', () => {
    show('form');
    $('#name').focus();
  });
}

init();
