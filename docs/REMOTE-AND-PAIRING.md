# Phone Pairing & Web Remote PWA

Typing a movie title with a TV D-pad is miserable. Velvet ships with a **self-hosted, zero-install companion web remote** served straight from `velvet-brain` at `/remote`, paired with an on-TV **Phone Pairing** modal right inside Settings.

## On-TV Settings & Pure-Zig QR Pairing

Open **Settings → Remote & Brain → Phone Remote & pairing** on the TV and scan
the QR code with your phone. With Brain’s default settings, the remote opens
right away.

If you see **Pairing needed**, Brain requires authentication. The TV hides
the six-digit phone code in this mode. On the computer running Brain, run
`velvet-brain pair-url` (Docker Compose users can run
`docker compose exec velvet velvet pair-url`). Open the link on your phone
within five minutes. It works once. If you already paired another phone,
open **Phone Pairing → Pair another device** on that phone to get a six-digit
code instead.

| Settings → Remote & Brain | Phone Pairing modal (QR + 6-digit code) |
| :---: | :---: |
| ![Velvet TV Settings Remote and Brain tab](images/settings-remote.webp) | ![Phone pairing modal with pure-Zig QR code and 6-digit code](images/pairing-modal.webp) |

- **Zero-dependency QR rendering:** [`client-tv/engine/src/core/qr.zig`](../client-tv/engine/src/core/qr.zig) implements an ISO/IEC 18004 QR encoder directly in Zig (Versions 1–8, Error Correction Level M, up to 152-byte payloads) with GF(256) Reed–Solomon error correction — no external C library or server-generated QR image required.
- **Direct link and Tailscale fallback.** The TV shows the LAN `/remote` URL and the Tailscale URL when configured. The screenshot shows the default setup with authentication off.
- **Reload anytime:** Pressing **Reload** emits `fetch_pairing` to refresh pairing details from the brain without leaving Settings.

## Self-Hosted Web Remote PWA (`web-remote/`)

Point your phone browser at `http://<brain-lan-or-tailscale>:7420/remote` (or scan the TV QR code). You can also add it to your iOS or Android home screen as a standalone PWA.

| Compact remote & D-pad | Phone pairing sheet |
| :---: | :---: |
| <img src="images/web-remote-compact.webp" width="300" alt="Velvet Web Remote compact view"> | <img src="images/web-remote-pairing.webp" width="300" alt="Velvet Web Remote phone pairing sheet"> |

### Film-Adaptive Swatch Book (5 curated dyes)

Whatever is playing subtly dyes the pressed-wool **Velvet Pad** and active controls from five OKLCH-balanced velvets, settling back to **Velvet Oxblood** when idle (see [Brand Language §3.2](BRAND-LANGUAGE.md#32-film-adaptive-swatch-book-5-curated-dyes)):

| Velvet Oxblood *(idle / lead)* | Warm Ochre | Deep Teal | Bottle Green | Terracotta Rust |
| :---: | :---: | :---: | :---: | :---: |
| <img src="images/remote-oxblood.webp" width="150" alt="Velvet Phone Remote in Velvet Oxblood showing In the Mood for Love above the pressed-wool Velvet Pad"> | <img src="images/remote-ochre.webp" width="150" alt="Velvet Phone Remote in Warm Ochre showing Dune: Part Two above the pressed-wool Velvet Pad"> | <img src="images/remote-teal.webp" width="150" alt="Velvet Phone Remote in Deep Teal showing Arrival above the pressed-wool Velvet Pad"> | <img src="images/remote-bottle.webp" width="150" alt="Velvet Phone Remote in Bottle Green showing The Matrix above the pressed-wool Velvet Pad"> | <img src="images/remote-rust.webp" width="150" alt="Velvet Phone Remote in Terracotta Rust showing Fantastic Mr. Fox above the pressed-wool Velvet Pad"> |

### Design & Capabilities

- **No bundler, no CDN dependencies:** Plain `index.html`, `styles.css`, and `app.js` with self-hosted `Fraunces`, `Plus Jakarta Sans`, `JetBrains Mono`, and `Noto Sans` fallback WOFF2 fonts (`web-remote/fonts/`) and **Notched Swatch** SVG/PNG icons (`web-remote/icons/` + `manifest.webmanifest`).
- **Single-TV & multi-TV ergonomics:** When one TV is connected, its online status sits cleanly in the top-right header pill; when multiple TVs are online, a device switcher lets you pick which TV receives commands.
- **Live Now Playing + transport:** Shows current artwork, title, stream format badges, remaining time (`Ends at`), interactive scrub slider, `−15s` / `+15s` skips, play/pause/stop, and one-tap **Audio** and **Subs** track cycling.
- **Dynamic Remote / Watch Here / Browse mode bar:** At rest, a two-tab bar (`Remote · Browse`) sits at the bottom edge so Now Playing, the Velvet Pad or D-pad, and Back/Home/Trailer stay clear on phones as short as an iPhone SE. When a stream is playing or catchable, a center **Watch Here** tab expands in place with a staged confirmation pane so brushing the bar never pauses the living room. **Browse** never replaces the remote; it lazy-loads only when first opened.
- **Full D-pad + phone-keyboard search:** Touch D-pad with key-repeat on hold, a 500 ms long-press on **OK** for details/sources, and dedicated **Back**, **Home** and **Trailer** keys. Searching or pasting a link opens a sheet that queries `/api/v1/search` and sends playback straight to the selected TV over `/ws/remote`.
- **Setup readiness strip:** The Setup sheet shows `1. Catalog · 2. Playback · 3. TV`. Catalog is a TMDb key. Playback is Real-Debrid/Premiumize or a usable add-on. TV means at least one TV is online. The next unfinished step is highlighted. Add-on links pasted as `stremio://…` are rewritten to `https://…` before they are checked and saved. Every add-on URL still goes through the same http(s)-only checks.
- **Built-in Setup & Diagnostics sheet (`/remote#setup` / `/remote#diagnostics`):** Opens via a short-lived fragment-only setup link (`#setup?token=…`; query-string `?setup_token=` is rejected and stripped) to configure provider keys without sending secrets through an AI agent, poll Real-Debrid/Trakt OAuth device codes, run live `?probe=1` diagnostics, inspect TV telemetry, and tune 3-way TV audio profiles. See [Agent Setup Reference](AGENT-SETUP.md).
- **Subtle haptics:** Uses `navigator.vibrate` on Android and falls back to the native iOS `<input type="checkbox" switch>` haptic proxy, automatically disabled when `prefers-reduced-motion: reduce` is active.

## The Throw (links and the share sheet)

Paste a link into **Search or paste a link**, or share one to the installed PWA, and Velvet turns it into a title card with **Play on <TV>**.

- **Supported input:**
  - IMDb title links and bare `tt…` ids
  - TMDb movie and TV links, including `/season/N/episode/M`
  - AniList anime links (played natively as `al:<id>`)
  - MyAnimeList anime links (mapped through AniList `idMal`)
  - Letterboxd film links: the slug is read locally and matched against TMDb, with other likely matches listed
  - `boxd.it` short links can't be expanded without fetching them, so Velvet answers with a calm note instead
- **Endpoint:** `POST /api/v1/throw/resolve` with `{ "input": "…" }`. It returns `ThrowResolveResponse` (`velvet-proto`): `recognized`, `source`, `primary`, `season`/`episode`, `candidates`, and a one-sentence `note`. Playback reuses the existing `RemoteEvent::PlayMedia`; nothing changes on the wire.
- **SSRF-safe by design:**
  - The brain never fetches the pasted URL and never follows redirects.
  - It parses the host and path locally. Explicit ports, userinfo and IP-literal hosts are refused.
  - Only a validated numeric id or a slug of `[a-z0-9-]` reaches the existing TMDb/AniList lookups.
- **Bounds:**
  - Input is capped at 2048 characters (413 above that); the request body at 16 KiB.
  - At most 4 resolves run at once (429 beyond that), with a 15 s budget per resolve.
  - Every response, errors included, is `Cache-Control: no-store`. Responses never echo the raw input, and malformed bodies get fixed messages.
  - Artwork for Throw results is fetched on demand when the phone shows it, never prewarmed in the background.
  - The route sits behind `require_auth` and the CORS allowlist like every other API route. It requires `application/json`, so a cross-site `text/plain` form post gets a 415.
- **Share target:** `manifest.webmanifest` registers `share_target` as `GET /remote?title=&text=&url=`.
  - `?throw=` works too, so links like `/remote?throw=tt0111161` are shareable.
  - The phone reads these params once, strips control characters, and removes them from the address bar with `history.replaceState`. Then it opens the Throw sheet.
  - The `#setup?token=` fragment flow is untouched: setup links take priority, and `?setup_token=` is still rejected.
  - Shared text with no link is never searched automatically. It waits for an explicit **Search**, so it is not forwarded again as `?q=`.
  - The share sheet's first request does carry the shared values in its URL (the Web Share Target GET shape), so anything logging requests in front of the brain can see them once.
  - Android lists the app in the share sheet only once it is installed as a PWA. Chrome's install criteria generally require HTTPS, so a plain-HTTP LAN address may not offer it.
- **Episodes and prints:** **Pick episode or print** opens Title Detail on the linked season and episode.

## Browse and Title Detail

- **Browse:**
  - A Continue Watching rail from the home `continue-*` rails.
  - A Movies / Series / Anime switcher.
  - Shelf chips taken from `/api/v1/discovery` and `/api/v1/anime/discovery`: Trending, Studios or Networks, Genres, Lists, and **This Season** for anime (defaulting to the current season lens).
  - **Tonight** leads Movies whenever the brain serves `tonight:ends_before:movies`. Its chips are lights-out picks (`10:30 · 11:00 · 11:30 · Midnight`, default 11:00, remembered per phone). A pick becomes `tonight:fits:movies:{minutes}`: the minutes left before lights out, less a 10-minute margin, in 5-minute buckets (the same arithmetic as `velvet_proto::ends_before_budget`). That budget is frozen into the feed key, so **More titles** pages the same list while the clock ticks. Too late for any film, or a tight budget (30–55 minutes) that fits nothing, it says `Nothing ends before 11 tonight · Try Under 95 Minutes.` and offers that list. `Under 95 Minutes` and `One-Weekend Miniseries` stay in Lists.
  - Each poster on a Tonight shelf has one muted reason line instead of the year: `Ends at 10:43 PM`, `Runs 1h 28m`, `6 episodes · 5h 12m`. Tonight feeds carry `&device=` for the TV you're browsing for.
  - Grids page through `/api/v1/feed/{feed}`. Posters load lazily, with a `Fraunces` title as the fallback when art is missing.
- **Search:** `/api/v1/recall` paints first, from the brain's own graph (works plus Entity Hops such as **Director · Denis Villeneuve**). `/api/v1/search` then appends whatever it adds, deduped by id and TMDb id; nothing already on screen moves. A brain without `/recall` simply answers with search alone. An Entity Hop opens the Connection Sheet. Clearing the query clears its Entity Hops too.
- **Title Detail sheet:**
  - Backdrop, poster, meta and overview, with **Play on <TV>** (or **Resume**, from `next_up`).
  - Series get season pills and episodes from `/api/v1/series/{tmdb}`.
  - Anime use Velvet's unified franchise spine from `/api/v1/works/by-media/{id}` and `/api/v1/works/{id}/units`. A native unit plays as season 1 with the work-relative episode, exactly like the TV's own detail; a film plays with no season or episode.
  - Crew / Studio / Collection chips under Play come from `/api/v1/media/{id}/connections` (at most four, each with two or more titles). Each shows its role in Pewter micro-caps (`DIRECTED BY`) over the name in `Fraunces`.
- **Connection Sheet:** a chip or Entity Hop opens every title for that director, composer, studio or collection. Local works paint first (`?local=1`); when the brain's full answer lands, the grid settles into the brain's own order (newest first for people and studios, release order for collections), reusing the tiles already painted and keeping your scroll position and keyboard focus. The other chips sit above the grid; tapping one swaps the sheet in place, and keyboard focus stays on that chip's slot (which now holds the wall you left). The film you came from keeps a small champagne dot. Tapping a poster opens its Title Detail, exactly like Browse and Tonight, so nothing interrupts what's playing in the living room; that title's own chips hop on to the next wall (Wall → Title → Connection), bringing the sheet beneath forward instead of stacking another one.
- **Choose print:** The drawer calls `POST /api/v1/streams/resolve` for the selected title or episode, marks the TV's own auto-pick as *Best match*, and sends the chosen `stream_id` in `PlayMedia`.

## Reaching the brain by its `.local` name

The brain advertises `velvet-<brain_id>.local` over mDNS. The remote works at `http://velvet-<brain_id>.local:7420/remote`:

- **Host guard:** the exact `.local` name passes, as before.
- **CORS and WebSocket `Origin` checks:** only the brain's own origin tuple `http://velvet-<brain_id>.local:<bound port>` is trusted, alongside the configured `lan_url` and `tailscale_url` origins. A different service on the same name (another port or `https`) is not.
- **Still refused:** any other `.local` host (for example `attacker.local`), so DNS-rebinding and cross-site protection stay intact.

## Optional Authentication (`require_auth = true`)

By default, `velvet-brain` keeps `require_auth = false` so open home LAN / Tailscale setups work out of the box (still protected against drive-by browser requests by the LAN/Tailscale CORS and WebSocket `Origin` allowlist).

If you want explicit enrollment, enable `require_auth = true` in `velvet.toml` or set `VELVET_REQUIRE_AUTH=1`:

1. `/api/v1/pairing` continues to serve the URLs, but redacts `pair_code` for **all** unauthenticated callers (including loopback) and for enrolled TVs (so a TV bearer cannot escalate to an admin-capable Remote bearer). Run `velvet-brain pair-url` (or `velvet-brain pair-url --json`, or MCP `velvet_get_pair_url`) on the brain host to mint a **short-lived (5-minute), single-use, 256-bit** browser pairing link (`POST /api/v1/pairing/link`), or open **Phone Pairing → Pair another device** on an already-paired phone for a 6-digit code.
2. Opening a `#pair=<token>` link from `velvet-brain pair-url` (or entering a 6-digit code in the Web Remote's **Phone Pairing** sheet) calls `POST /api/v1/pairing/exchange` (rate-limited per IPv4 / IPv6 `/64` bucket and globally per minute, and refused when `require_auth = false` so open-LAN callers cannot pre-enroll dormant tokens), consumes the single-use link or rotates the 6-digit code, and returns a durable `Bearer` token stored in `localStorage`. On an unpaired browser, the Web Remote detects `require_auth = true`, stops the WebSocket reconnect loop, shows **Pairing needed**, and prompts to pair without interrupting an open `#setup?token=…` session.
3. Subsequent REST calls send `Authorization: Bearer <token>`. Before opening `/ws/remote`, the Web Remote exchanges its bearer via `POST /api/v1/ws/ticket` for a single-use 30-second ticket and connects to `/ws/remote?ticket=<ticket>` (keeping the durable bearer out of URLs and proxy logs).
4. TV clients enroll with `role: "tv"` and their `device_id` (using the 8-digit code in `<data_dir>/tv-pairing-code` and binding the TV bearer strictly to that device ID), verify and pin the Brain's P-256 ECDSA identity via `POST /api/v1/identity/challenge`, and send their bearer in the `Authorization` header on `/ws/remote` upgrades.
5. Public/bootstrap routes (`/health`, `/api/v1`, `/api/v1/setup/status`, `/api/v1/pairing`, `/api/v1/pairing/exchange`, `/api/v1/identity/challenge`, `/remote*`, and content-addressed `/api/v1/artwork/*`) remain auth-exempt so the PWA shell, enrollment, identity verification, and TV image loaders keep working cleanly.
