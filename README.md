# Watch Party

> [!NOTE]
> **This is an AI-maintained project.** The code, tests and documentation are written and maintained by Claude, Anthropic's AI model, through Claude Code, at the direction of a human maintainer. Read and test it before you rely on it, especially the security-related parts.

A small self-hosted web app for watching one MP4 in sync with a few friends. One Rust binary, no database, no front-end framework, no build step.

- Everyone who has been let in can play, pause, skip and scrub. Everyone else follows within about 100–200 ms.
- No passwords. The host opens a secret link. Guests type their name and wait in a lobby until the host approves them.
- Nobody can fetch the video before the host approves them. A kicked guest loses access straight away, including any download already in progress.
- People who join late or reconnect start at the right position automatically.

## How it works

- **Server** (`src/`): `axum` serves HTTP and WebSockets. A single tokio task (`room_actor.rs`) owns the playback state (`room.rs`, pure logic with no I/O) and pushes every change to all sockets. The video goes through `tower_http::ServeFile`, which handles HTTP Range requests, but only after a cookie check (`video.rs`). The files in `public/` are compiled into the binary with `rust-embed`.
- **Shared state**: `{version, playing, position, serverTime}`. While playing, the expected position is `position + (serverNow - serverTime) / 1000`. Every command bumps `version`, and the last write wins.
- **Client** (`public/js/`):
  - `clock.js` estimates the server clock offset from bursts of 8 pings: it takes the median offset of the 3 samples with the lowest RTT, then smooths it.
  - `sync.js` applies state to the `<video>`. Small drift (40–300 ms) is corrected by playing at 0.97× or 1.03×.
  - Larger drift gets a parked resync: pause, jump ahead by more than the slowest recent seek, wait until the video is ready, then start exactly when the shared timeline arrives. Slow or unpredictable seeks (phones, mobile data) don't cause a jump-and-miss loop. Resyncs that don't stick back off exponentially.
  - iPhones and iPads get no speed nudges, because Safari stutters when the playback rate changes. They also resync only past 400 ms of drift.
  - `player.js` holds the custom controls. Clicks on these controls, media keys, and the browser's own video controls (for example the iPhone fullscreen player) all send commands. Programmatic play, pause and seek are echo-suppressed, so changes made by the sync engine never turn into commands.
  - Native controls are picked up from the video's own `play`, `pause` and `seeked` events. A pause waits 300 ms before it is sent, and pauses caused by locking the phone, hiding the page or leaving iPhone fullscreen are ignored, so the party keeps playing. Scrubbing is debounced and sends one seek to where the viewer let go. Seeks under half a second are ignored. If the viewer isn't allowed to control playback (host-only mode), the video snaps back to the shared timeline.

## Running locally (development)

You need Rust (stable) and, for the tests, Node 20+ and ffmpeg.

```sh
cp .env.example .env
# Edit .env and set:
#   HOST_TOKEN=$(openssl rand -base64 32 | tr '+/' '-_' | tr -d '=')
#   ALLOWED_ORIGIN=http://localhost:3000
#   COOKIE_SECURE=false
#   VIDEO_PATH=/path/to/film.mp4
cargo run
```

Open `http://localhost:3000/host/<HOST_TOKEN>` as the host and `http://localhost:3000/` in another browser (or a private window) as a guest.

## Preparing the film

Re-encode once so playback starts quickly and seeking is snappy:

```sh
# Move the index to the front (fast start), no re-encode:
ffmpeg -i in.mp4 -c copy -movflags +faststart film.mp4

# If seeking feels slow, also force a keyframe at least every 2 s (re-encodes):
ffmpeg -i in.mp4 -c:v libx264 -crf 20 -preset slow -g 48 -keyint_min 48 \
       -c:a aac -b:a 160k -movflags +faststart film.mp4
```

H.264 video with AAC audio plays in every browser. Put the result at `/srv/film/film.mp4` on the server, or change the volume in `compose.yaml`.

## Deploying with Docker and Tailscale

On the Docker host (which must be on your tailnet, with HTTPS certificates enabled under DNS settings in the Tailscale admin console):

```sh
cp .env.example .env
# Set HOST_TOKEN and ALLOWED_ORIGIN=https://<machine>.<tailnet>.ts.net
docker compose up -d --build
docker compose ps                 # wait for "healthy"
tailscale serve --bg 3000         # https://<machine>.<tailnet>.ts.net -> http://127.0.0.1:3000
tailscale serve status
```

Run `tailscale serve --help` first, because the flags have changed between versions. If you change `.env`, apply it with `docker compose up -d`.

Security setup in the container and compose file:

- The container runs as a non-root user with a read-only root filesystem, all capabilities dropped and `no-new-privileges` set.
- The image contains no secrets: `HOST_TOKEN` is read from `.env` at runtime.
- The film is bind-mounted read-only and is never copied into the image.
- The port is published on `127.0.0.1` only, so only `tailscale serve` on the same machine can reach the app. That is what makes `TRUST_PROXY_HEADERS=true` safe. Don't remove the `127.0.0.1:` prefix.
- The image is distroless and has no curl, so the binary has its own `watchparty healthcheck` subcommand for the Docker healthcheck.

**If the Docker host is not on Tailscale:** run the official `tailscale/tailscale` image as a second compose service. Set its `TS_SERVE_CONFIG` to proxy to `http://127.0.0.1:3000`, give the app `network_mode: service:tailscale`, set `BIND_ADDR=127.0.0.1:3000`, and remove `ports:` from the app.

### Deployment checks

- `docker compose ps` shows `healthy`.
- `curl -i http://<host-lan-ip>:3000/healthz` from another machine fails, because the port is not exposed.
- `curl -i https://<machine>.<tailnet>.ts.net/video` returns `403`.
- Seeking and sync work through the `ts.net` URL, including from a phone on mobile data using the Tailscale app.
- `docker compose logs` shows real client addresses (`100.x.y.z`), not `172.x` or `127.0.0.1`.

## On the night

1. **Host:** open `https://<machine>.<tailnet>.ts.net/host/<HOST_TOKEN>`. The server sets a cookie and redirects to `/host.html`, which removes the token from the address bar and history. Keep the link private. Opening it again signs you back in, and any other open host session is closed.
2. **Guests** must be able to reach the machine on your tailnet. Either invite them to the tailnet, or share just this machine with them (Tailscale node sharing). Each guest installs the Tailscale app. Then send them the plain `https://<machine>.<tailnet>.ts.net/` address, never the host link.
3. Guests enter a name and click **Ask to join**. In the host console you get a chime, the tab title changes, and you click **Approve** or **Deny**.
4. Everyone clicks **Join the party**. Browsers only allow sound after a click.
5. Anyone can press play. **Resync** fixes things if someone gets out of step. Press `d` in the player, or open `/watch.html?debug` on a phone, to see live drift, RTT and resync counts.

Keyboard shortcuts: `space`/`k` play/pause, `←`/`j` and `→`/`l` skip 10 s, `f` fullscreen, `m` mute, `r` resync.

The host console also has:

- **Kick**: removes a guest immediately.
- **Only I can control playback**: host-only mode, enforced by the server.

**Funnel instead of Tailscale for guests:** `tailscale funnel` makes the same URL public, so guests don't need to install Tailscale. The approval flow works unchanged. However, the host-link URL is then reachable from the internet (the 32-byte token and rate limiting protect it), and Funnel may throttle bandwidth, so rehearse it first.

## Configuration

See `.env.example`. The server refuses to start if:

- `HOST_TOKEN` is missing, shorter than 32 characters or not base64url;
- `VIDEO_PATH` does not exist;
- `ALLOWED_ORIGIN` is not an `https://` origin (an `http://` origin is accepted only with `COOKIE_SECURE=false`).

| Variable | Default | Meaning |
|---|---|---|
| `HOST_TOKEN` | (required) | Secret in the host link |
| `ALLOWED_ORIGIN` | (required) | Exact browser origin; checked on WebSocket upgrade |
| `BIND_ADDR` | `127.0.0.1:3000` | Listen address (`0.0.0.0:3000` in the container) |
| `TRUST_PROXY_HEADERS` | `false` | Use the rightmost `X-Forwarded-For` entry as the client IP |
| `COOKIE_SECURE` | `true` | `Secure` cookie flag; turn off only for local http |
| `VIDEO_PATH` | (required) | The film (`/media/film.mp4` in the container) |
| `MAX_GUESTS` | `6` | Maximum approved guests at once |
| `SESSION_HOURS` | `12` | Approved sessions expire this long after approval |
| `MAX_PENDING` | `20` | Waiting-room cap |
| `PENDING_MINUTES` | `30` | Unanswered requests expire after this long |
| `VIDEO_DURATION` | (from browser) | Film length in seconds |

Restarting the server signs everyone out, including the host. Guests simply ask to join again.

## Security notes

- Cookies are `HttpOnly; Secure; SameSite=Strict; Path=/`. They hold random session IDs, never the host token.
- The host token is compared in constant time. Wrong tokens get a plain 404 and are rate limited per IP. `POST /api/join` is rate limited to 5 per minute per IP. The waiting room holds at most 20 people (`MAX_PENDING`).
- WebSocket upgrades require an exact `Origin` match and a valid cookie.
  - Messages are limited to 4 KB and a per-socket rate.
  - They are parsed into strict serde enums with `deny_unknown_fields`.
  - Only approved sessions can control playback. Only the host can approve, deny or kick guests, or switch host-only mode.
- Every response sends `Referrer-Policy: no-referrer`, a strict CSP (no inline scripts or styles), `X-Frame-Options: DENY` and `nosniff`.
- Logs record joins, approvals, denials and kicks, but never tokens or cookies. Request paths under `/host/` are redacted.
- The app does not use Tailscale identity headers. Host approval is the only gate, so nothing changes if you move to Funnel or away from Tailscale.

## Tests

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings
cargo test                  # unit tests + integration tests (real server on port 0)
npm test                    # client clock and sync maths (node:test)
cargo build && npm run e2e  # Playwright: two browser contexts, full party flow
```

For the end-to-end test, ffmpeg must be installed (it generates a 60-second test film in `test-results/`) and Playwright must be importable. Run `npm install --no-save playwright && npx playwright install chromium` if it isn't. Set `E2E_SCREENSHOTS=1` to save screenshots.

### Manual rehearsal checklist

- Use two real networks, one of them a phone on mobile data. Play for 3 or more minutes, then compare drift on each device (press `d`, or open `/watch.html?debug` on a phone). The resync count should stay low.
- Throttle one browser to "Fast 3G" in Chrome DevTools. Stalls should show a spinner and then catch up.
- Put a tab in the background for 30 seconds and return. It should snap back into sync.
- Check that seeking works through the `ts.net` URL.

## Troubleshooting

- **The WebSocket fails, or guests are stuck on "Reconnecting…":** `ALLOWED_ORIGIN` must match the address bar exactly, including `https://` and with no trailing path.
- **Nothing happens after login:** cookies are `Secure` by default, so they need HTTPS. For local plain-http testing, set `COOKIE_SECURE=false`.
- **"Click to enable playback" appears:** the browser blocked autoplay. Click it once.
- **Seeking is slow:** re-encode with `-g 48` and `+faststart` (see above).
- **Someone is out of sync:** they press **Resync** (or `r`).
- **The host link returns 404:** the token is wrong, or you were rate limited (10 attempts per minute). If you rotated `HOST_TOKEN`, restart the container.

## Licence

[MIT](LICENSE).
