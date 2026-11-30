# Phone Pairing & Web Remote PWA

Typing a movie title with a TV D-pad is miserable. Velvet ships with a **self-hosted, zero-install companion web remote** served straight from `velvet-brain` at `/remote`, paired with an on-TV **Phone Pairing** modal right inside Settings.

## On-TV Settings & Pure-Zig QR Pairing

Open **Settings → Remote & Brain → Phone Remote & Pairing** on any TV to bring up the pairing modal:

| Settings → Remote & Brain | Phone Pairing modal (QR + 6-digit code) |
| :---: | :---: |
| ![Velvet TV Settings Remote and Brain tab](images/settings-remote.webp) | ![Phone pairing modal with pure-Zig QR code and 6-digit code](images/pairing-modal.webp) |

- **Zero-dependency QR rendering:** [`client-tv/engine/src/core/qr.zig`](../client-tv/engine/src/core/qr.zig) implements an ISO/IEC 18004 QR encoder directly in Zig (Versions 1–8, Error Correction Level M, up to 152-byte payloads) with GF(256) Reed–Solomon error correction — no external C library or server-generated QR image required.
- **Direct link + Tailscale fallback:** The modal displays the scannable QR code, the spaced 6-digit pair code (`GET /api/v1/pairing`), the LAN `/remote` URL, and the Tailscale URL when configured.
- **Reload anytime:** Pressing **Reload** emits `fetch_pairing` to refresh pairing details from the brain without leaving Settings.

## Self-Hosted Web Remote PWA (`web-remote/`)

Point your phone browser at `http://<brain-lan-or-tailscale>:7420/remote` (or scan the TV QR code). You can also add it to your iOS or Android home screen as a standalone PWA.

| Compact remote & D-pad | Phone pairing sheet |
| :---: | :---: |
| <img src="images/web-remote-compact.webp" width="300" alt="Velvet Web Remote compact view"> | <img src="images/web-remote-pairing.webp" width="300" alt="Velvet Web Remote phone pairing sheet"> |

### Design & Capabilities

- **No bundler, no CDN dependencies:** Plain `index.html`, `styles.css`, and `app.js` with self-hosted `Newsreader`, variable `Inter`, and `Noto Sans` fallback WOFF2 fonts (`web-remote/fonts/`) and **Parted Curtain** SVG/PNG icons (`web-remote/icons/` + `manifest.webmanifest`).
- **Single-TV & multi-TV ergonomics:** When one TV is connected, its online status sits cleanly in the top-right header pill; when multiple TVs are online, a device switcher lets you pick which TV receives commands.
- **Live Now Playing + transport:** Shows current artwork, title, stream format badges, remaining time (`Ends at`), interactive scrub slider, `−15s` / `+15s` skips, play/pause/stop, and one-tap **Audio** and **Subs** track cycling.
- **Full D-pad + phone-keyboard search:** Touch D-pad with key-repeat on hold, 500 ms long-press on **OK** for details/sources, dedicated **Back**, **Home**, and **Trailer** keys, plus an instant **Search and send to TV** sheet that queries `/api/v1/search` and dispatches playback straight to the selected TV over `/ws/remote`.
- **Built-in Setup & Diagnostics sheet (`/remote#setup` / `/remote#diagnostics`):** Opens via a short-lived fragment-only setup link (`#setup?token=…`; query-string `?setup_token=` is rejected and stripped) to configure provider keys without sending secrets through an AI agent, poll Real-Debrid/Trakt OAuth device codes, run live `?probe=1` diagnostics, inspect TV telemetry, and tune 3-way TV audio profiles. See [Agent Setup Reference](AGENT-SETUP.md).
- **Subtle haptics:** Uses `navigator.vibrate` on Android and falls back to the native iOS `<input type="checkbox" switch>` haptic proxy, automatically disabled when `prefers-reduced-motion: reduce` is active.

## Optional Authentication (`require_auth = true`)

By default, `velvet-brain` keeps `require_auth = false` so open home LAN / Tailscale setups work out of the box (still protected against drive-by browser requests by the LAN/Tailscale CORS and WebSocket `Origin` allowlist).

If you want explicit enrollment, enable `require_auth = true` in `velvet.toml` or set `VELVET_REQUIRE_AUTH=1`:

1. `/api/v1/pairing` continues to serve the URLs, but redacts `pair_code` for **all** unauthenticated callers (including loopback). Read the 6-digit code from the brain host using its local `admin.token` (`curl -s http://127.0.0.1:7420/api/v1/pairing -H @<(printf 'X-Velvet-Admin-Token: %s\n' "$(cat <data_dir>/admin.token)")`) or from an already-enrolled TV.
2. In the Web Remote's **Phone Pairing** sheet, enter the 6-digit code. The client calls `POST /api/v1/pairing/exchange` (`{ "code": "482913", "role": "remote", "device_name": "Web Remote" }`), which is rate-limited per IP and returns a durable `Bearer` token stored in `localStorage`.
3. Subsequent REST calls send `Authorization: Bearer <token>`. Before opening `/ws/remote`, the Web Remote exchanges its bearer via `POST /api/v1/ws/ticket` for a single-use 30-second ticket and connects to `/ws/remote?ticket=<ticket>` (keeping the durable bearer out of URLs and proxy logs).
4. TV clients enroll with `role: "tv"` and their `device_id` (using the 8-digit code in `<data_dir>/tv-pairing-code` and binding the TV bearer strictly to that device ID), verify and pin the Brain's P-256 ECDSA identity via `POST /api/v1/identity/challenge`, and send their bearer in the `Authorization` header on `/ws/remote` upgrades.
5. Public/bootstrap routes (`/health`, `/api/v1`, `/api/v1/setup/status`, `/api/v1/pairing`, `/api/v1/pairing/exchange`, `/api/v1/identity/challenge`, `/remote*`, and content-addressed `/api/v1/artwork/*`) remain auth-exempt so the PWA shell, enrollment, identity verification, and TV image loaders keep working cleanly.
