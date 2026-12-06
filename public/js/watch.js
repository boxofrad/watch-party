// Player page for approved guests.

import { fetchMe, startRoom } from './room.js';

const me = await fetchMe();
if (me.role !== 'host' && me.status !== 'approved') {
  location.replace('/');
} else {
  const list = document.querySelector('#participants');
  startRoom({
    playerRoot: document.querySelector('#player'),
    me: { name: me.name, isHost: me.role === 'host' },
    statusEl: document.querySelector('#conn-status'),
    onMessage(msg) {
      if (msg.type !== 'participants') return;
      list.replaceChildren(
        ...msg.participants.map((p) => {
          const li = document.createElement('li');
          li.textContent = p.name + (p.isHost ? ' (host)' : '');
          li.classList.toggle('offline', !p.online);
          return li;
        }),
      );
    },
  });
}
