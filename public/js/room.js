// Wires a Connection, ClockSync and Player together for the watch and host pages.

import { ClockSync } from './clock.js';
import { Connection } from './conn.js';
import { Player } from './player.js';

const CLOSE_MESSAGES = {
  4001: 'The host has removed you from the party.',
  4002: 'This host session was opened somewhere else.',
  4003: 'The host did not let you in.',
  4401: 'Your session has ended. Go back to the start page to ask to join again.',
};

/**
 * @param {object} o
 * @param {HTMLElement} o.playerRoot
 * @param {{name: string, isHost: boolean}} o.me
 * @param {(msg: object) => void} [o.onMessage]  other messages (participants, lobby, ...)
 * @param {HTMLElement} [o.statusEl]            connection status text
 */
export function startRoom({ playerRoot, me, onMessage = () => {}, statusEl }) {
  const conn = new Connection({
    onMessage(msg) {
      switch (msg.type) {
        case 'pong':
          clock.handlePong(msg);
          break;
        case 'state':
          player.onState(msg);
          onMessage(msg);
          break;
        case 'auth:kicked':
          player.revoke(CLOSE_MESSAGES[4001]);
          break;
        case 'error':
          player.toast(msg.message);
          break;
        case 'lobby:status':
          // Not (or no longer) approved: back to the lobby page.
          if (!me.isHost) location.href = '/';
          break;
        default:
          onMessage(msg);
      }
    },
    onStatus(status, code) {
      if (statusEl) {
        statusEl.textContent = status === 'open' ? '' : status === 'connecting' ? 'Reconnecting…' : 'Disconnected';
        statusEl.classList.toggle('hidden', status === 'open');
      }
      if (status === 'open') clock.start();
      else clock.stop();
      if (status === 'closed') player.revoke(CLOSE_MESSAGES[code] || 'Disconnected.');
    },
  });
  const send = (m) => conn.send(m);
  const clock = new ClockSync({ send });
  const player = new Player(playerRoot, { send, clock, me });
  conn.connect();
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') conn.nudge();
  });
  return { conn, clock, player, send };
}

export async function fetchMe() {
  try {
    const res = await fetch('/api/me', { credentials: 'same-origin' });
    return await res.json();
  } catch {
    return {};
  }
}
