// Player page for approved guests: just the video.

import { fetchMe, startRoom } from './room.js';

const me = await fetchMe();
if (me.role !== 'host' && me.status !== 'approved') {
  location.replace('/');
} else {
  startRoom({
    playerRoot: document.querySelector('#player'),
    me: { name: me.name, isHost: me.role === 'host' },
    statusEl: document.querySelector('#conn-status'),
  });
}
