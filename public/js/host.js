// Host console: lobby (approve/deny), participants (kick), host-only toggle, player.

import { fetchMe, startRoom } from './room.js';

const $ = (s) => document.querySelector(s);

const me = await fetchMe();
if (me.role !== 'host') {
  $('#not-host').classList.remove('hidden');
  $('#console').classList.add('hidden');
} else {
  let lastPending = 0;
  let pending = [];

  const room = startRoom({
    playerRoot: $('#player'),
    me: { name: me.name, isHost: true },
    statusEl: $('#conn-status'),
    onMessage(msg) {
      if (msg.type === 'lobby:update') renderLobby(msg);
      if (msg.type === 'state') $('#host-only').checked = !!msg.hostOnly;
    },
  });

  $('#host-only').addEventListener('change', (e) => {
    room.send({ type: 'hostOnlyControls', enabled: e.target.checked });
  });

  $('#guest-link').textContent = `${location.origin}/`;
  $('#copy-link').addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText(`${location.origin}/`);
      $('#copy-link').textContent = 'Copied';
      setTimeout(() => ($('#copy-link').textContent = 'Copy guest link'), 1500);
    } catch {
      /* clipboard unavailable; the link is visible anyway */
    }
  });

  function waited(ms) {
    const s = Math.max(0, Math.floor((room.clock.serverNow() - ms) / 1000));
    if (s < 60) return `${s}s`;
    return `${Math.floor(s / 60)}m`;
  }

  function button(label, cls, onClick) {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = `btn small ${cls}`;
    b.textContent = label;
    b.addEventListener('click', onClick);
    return b;
  }

  function renderPending() {
    const ul = $('#pending');
    ul.replaceChildren(
      ...pending.map((p) => {
        const li = document.createElement('li');
        const name = document.createElement('span');
        name.className = 'name';
        name.textContent = p.name;
        const wait = document.createElement('span');
        wait.className = 'wait';
        wait.textContent = `waiting ${waited(p.requestedAt)}`;
        li.append(
          name,
          wait,
          button('Approve', 'approve', () => room.send({ type: 'approve', id: p.id })),
          button('Deny', 'deny', () => room.send({ type: 'deny', id: p.id })),
        );
        return li;
      }),
    );
    $('#pending-empty').classList.toggle('hidden', pending.length > 0);
    document.title = pending.length ? `(${pending.length}) waiting · Watch Party host` : 'Watch Party host';
  }

  function renderLobby(msg) {
    pending = msg.pending;
    renderPending();
    if (pending.length > lastPending) chime();
    lastPending = pending.length;

    const guests = msg.participants.filter((p) => !p.isHost);
    $('#guest-count').textContent = `${guests.length}/${msg.maxGuests}`;
    $('#participants').replaceChildren(
      ...msg.participants.map((p) => {
        const li = document.createElement('li');
        const name = document.createElement('span');
        name.className = 'name';
        name.textContent = p.name + (p.isHost ? ' (you)' : '');
        const st = document.createElement('span');
        st.className = `dot ${p.online ? 'on' : 'off'}`;
        st.title = p.online ? 'online' : 'offline';
        li.append(st, name);
        if (!p.isHost) {
          li.append(
            button('Kick', 'deny', () => {
              if (confirm(`Remove ${p.name} from the party?`)) room.send({ type: 'kick', id: p.id });
            }),
          );
        }
        return li;
      }),
    );
  }

  setInterval(renderPending, 5000);

  let audio;
  function chime() {
    try {
      audio = audio || new AudioContext();
      const o = audio.createOscillator();
      const g = audio.createGain();
      o.frequency.value = 880;
      g.gain.setValueAtTime(0.0001, audio.currentTime);
      g.gain.exponentialRampToValueAtTime(0.15, audio.currentTime + 0.02);
      g.gain.exponentialRampToValueAtTime(0.0001, audio.currentTime + 0.6);
      o.connect(g).connect(audio.destination);
      o.start();
      o.stop(audio.currentTime + 0.6);
    } catch {
      /* audio not allowed yet */
    }
  }
}
