# Velvet — Architecture & Interface Contract

Velvet is a split-brain, headless-first living-room streaming engine built to replace Kodi + Python addons on low-RAM Android TV and Fire TV hardware.

The TV stays thin: it renders a 60 fps OpenGL ES 3.0+ UI and hands direct CDN URLs straight to Android's native `MediaCodec` decoder with zero video transcoding. Everything heavy — catalog warming, artwork pre-sizing, parallel scraping, Debrid cache checks, optical-aware ranking, and watch-state persistence — runs on an always-on headless brain over LAN or Tailscale.

```text
┌────────────────────────────────────────────────────────────────────────────┐
│  Always-On Brain Host (Linux / macOS / Windows) — velvet-brain (:7420)     │
│  ┌──────────────┐ ┌─────────────────────────┐ ┌─────────────────────────┐  │
│  │  SQLite 3    │ │ Wasmtime 51 WIT Sandbox │ │ Goose v2 Rust Kernel    │  │
│  │ (velvet-db)  │ │ 3 Core MoonBit Plugins  │ │   (velvet-ranker)       │  │
│  │ Watch state, │ │ tmdb · trakt · anilist  │ │ Zero-alloc release title│  │
│  │ warm rails,  │ │ + optional MIT          │ │ parser + device optical │  │
│  │ palettes,    │ │   provider-pack repo    │ │ S/PDIF/HDR/codec scorer │  │
│  │ tokens/devs  │ └───────────┬─────────────┘ └───────────┬─────────────┘  │
│  └──────┬───────┘             │                           │                │
│         └──────────────┬──────┴───────────────────────────┘                │
│                        ▼                                                   │
│  ┌──────────────────────────────────────────────────────────────────────┐  │
│  │ Control Plane & Companion Surfaces (crates/velvet-brain)             │  │
│  │ • Versioned /api/v1/* REST + /ws/remote bidirectional hub            │  │
│  │ • Self-hosted zero-install Web Remote PWA at /remote                 │  │
│  │ • Pre-sized JPEG/WebP artwork cache + focus color extractor          │  │
│  │ • Instant trailer resolver + optional Bearer auth pairing exchange   │  │
│  └──────────────────────────────────────────────────────────────────────┘  │
└───────────────────────────────┬───────────────────────────────┬────────────┘
                                │ Control / Warm Artwork / WS   │
                ┌───────────────┴──────────────┐                │ Direct 4K HDR / DV
                ▼                              ▼                │ Video Stream
┌───────────────────────────────┐ ┌──────────────────────────┐  │ (zero transcoding)
│ Insignia Fire TV (AFTDCT31)   │ │ Chromecast (sabrina)     │◄─┴─── Debrid CDN
│ 32-bit armeabi-v7a · Mali-G52 │ │ arm64-v8a / v7a · no GMS │
│ Zig + Clay + GLES 3.0+ UI     │ │ Same multi-ABI Velvet APK│
│ Media3 SurfaceView + Subtitles│ │ Media3 + Projection Glass│
└───────────────────────────────┘ └──────────────────────────┘
```

## Performance & Hardware Targets

These are the design targets Velvet is engineered around (reference presets target the Fire TV `AFTDCT31` and Chromecast `sabrina`, while any other Android TV / Fire TV device runs on the built-in generic hardware profile; hardware measurements are tracked separately in [`client-tv/android/README.md`](../client-tv/android/README.md#what-still-needs-hardware)):

| Metric | Tuned Kodi 21.3 Baseline | Velvet Target |
| :--- | :--- | :--- |
| Cold boot to interactive Home wall | 18.2 s | < 500 ms |
| Rail / list build | 781 – 1,419 ms | < 16 ms (1 frame) |
| Idle browsing RAM (PSS) | 213 MB | < 50 MB |
| Parallel scrape + optical rank | Multi-second on 32-bit ARM | ~250 – 400 ms on brain host |
| 4K Dolby Vision / HEVC / AV1 | Native `MediaCodec` | Native Media3 `SurfaceView` (zero-copy) |

## Workspace Layout

| Path | Responsibility |
| :--- | :--- |
| `crates/velvet-proto` | Canonical wire structs (`HomeSnapshot`, `MediaItem`, `StreamResolveRequest`, `WatchProgress`, `DeviceProfile`, `RemoteEvent`, `PairingInfo`, discovery & series payloads) |
| `crates/velvet-db` | Embedded statically linked **SQLite 3** (`rusqlite` 0.43, WAL mode) storing watch progress, warm catalog items, artwork palettes, device profiles, and pairing tokens |
| `crates/velvet-artwork` | Pre-sized artwork cache (JPEG q84 for `poster`, `landscape`, `backdrop`; lossless WebP for `clearlogo`) and adaptive focus RGB extraction |
| `crates/velvet-ranker` | Zero-allocation Rust release parser + optical/HDR/codec ranker (**Goose v2**) |
| `crates/velvet-plugins` | **Wasmtime 51** Component Model host with capability-gated HTTP, `auth-slot` injection, SSRF guards, and epoch preemption, plus the host-side client for user-configured Stremio addons |
| `crates/velvet-brain` | Axum HTTP/WebSocket control plane, background catalog warming, trailer resolver, remote hub, static `/remote` server, and setup CLI |
| `crates/velvet-mcp` | Local stdio and opt-in Streamable HTTP MCP server exposing typed diagnostics, device auth, catalog search, stream resolve, and playback tools (`velvet-brain mcp`) |
| `plugins/` | Three bundled MoonBit WebAssembly Components (`tmdb`, `trakt`, `anilist`) plus test fixtures; optional scraper and debrid plugins live in the separate MIT-licensed [`getvelvet/provider-pack`](https://github.com/getvelvet/provider-pack) repository |
| `client-tv/engine` | Modular Zig + Clay + OpenGL ES 3.0+ TV UI engine, build-time font atlas baker, shader binary cache, headless Linux EGL simulator, and `wasm32` target |
| `client-tv/android` | Zero-GMS Kotlin + Media3 (`ExoPlayer`) Android TV / Fire TV host (`armeabi-v7a` + `arm64-v8a`) and native Projection Glass subtitle view |
| `client-tv/web-shell` | Shared `wasm32` + retained-DOM smart TV shell overlaid by `client-tv/webos` (LG webOS 6+ preview) and `client-tv/tizen` (Samsung Tizen 5.5+ beta) |
| `web-remote/` | Self-hosted zero-install mobile companion PWA (no build step, no external dependencies) |
| `assets/brand/` | Master Nap × Oxblood (v3) SVG marks, wordmarks, title card, and identity rules (`BRAND.md`) |
| `skills/` | Agent setup playbook (`skills/velvet-setup/SKILL.md`) for guided Brain + TV installation |
| `scripts/` | Full-stack build, Linux SSH deploy, ADB TV sideloading, tiered verification, and contract/hygiene checks |

## HTTP / WebSocket API Contract (`:7420`)

Shared media and event JSON structs live in [`crates/velvet-proto/src/lib.rs`](../crates/velvet-proto/src/lib.rs). Routes are registered in [`crates/velvet-brain/src/http.rs`](../crates/velvet-brain/src/http.rs).

The table below covers the core routes. The [HTTP & WebSocket API reference](API.md) documents every route, credential, error code and `/ws/remote` frame, and [`openapi.yaml`](openapi.yaml) is its machine-readable OpenAPI 3.1 form.

| Endpoint | Method | Purpose |
| :--- | :--- | :--- |
| `/health` | `GET` | Health, brain uptime, loaded Wasm plugins, custom addon count, and Goose kernel status (auth-exempt) |
| `/api/v1/pairing` | `GET` | `PairingInfo`: `lan_url`, `tailscale_url`, `pair_code`, `remote_url` (redacts `pair_code` for all unauthenticated callers, including loopback, and for enrolled TVs when `require_auth = true`) |
| `/api/v1/pairing/link` | `POST` | Mint a short-lived (5-minute), single-use, 256-bit browser pairing link (`PairingLinkResponse`, admin/Remote-gated; returns `409 AUTH_NOT_REQUIRED` on open-LAN brains) |
| `/api/v1/pairing/exchange` | `POST` | Exchange a one-time 6-digit code or single-use pairing link token for a durable bearer with role `remote` or `tv` (TV enrollment also requires `device_id`; refuses `remote` when `require_auth = false` with `409`); rate-limited per IPv4 / IPv6 `/64` bucket plus a global per-minute cap for short codes |
| `/api/v1/identity/challenge` | `POST` | Sign a client-provided 32-byte hex nonce and the current `require_auth` setting with the persisted Brain P-256 identity key |
| `/api/v1/ws/ticket` | `POST` | Exchange a `remote` bearer for a single-use WebSocket ticket that expires after 30 seconds |
| `/api/v1/home` | `GET` | `HomeSnapshot` with the viewer’s Continue Watching, confirmed Newly Ready titles for this TV and Movies/TV/Anime rails |
| `/api/v1/discovery` | `GET` | `DiscoveryCatalog`: browse categories, genres, and curated feeds |
| `/api/v1/feed/{feed}?page=1` | `GET` | `FeedPageResponse`: paginated catalog rail items for a discovery feed |
| `/api/v1/series/{tmdb_id}` | `GET` | `SeriesDetailResponse`: series metadata, season list, and active season episodes with per-episode progress |
| `/api/v1/series/{tmdb_id}/season/{season}` | `GET` | `SeasonEpisodesResponse`: episode list + watch progress for a specific season (`0` for specials) |
| `/api/v1/search?q=...&kind=...` | `GET` | `Vec<MediaItem>`: instant search across TMDb and the warm cache |
| `/api/v1/media/{id}` | `GET` | Full `MediaItem` detail |
| `/api/v1/media/{id}/reception` | `GET` | `MediaReceptionResponse`: BYOK MDBList multi-source score ledger + opt-in Trakt/TMDb/AniList reviews (see [Title Reception](RECEPTION.md)) |
| `/api/v1/reception/settings` | `GET`/`POST` | Read or toggle the household opt-in flag (`reviews_enabled`, off by default) and broadcast `reception_prefs` over `/ws/remote` |
| `/api/v1/streams/resolve` | `POST` | `StreamResolveRequest` → `StreamResolveResponse` (parallel MoonBit + custom Stremio addon scrape + Debrid cache check + Goose optical-aware rank + auto-play pick) |
| `/api/v1/streams/play` | `POST` | Resolve a chosen hash through a debrid plugin or an addon ticket through the host. Eligible LAN peers can get a `lan_stream_url` for direct media with optional read-ahead. An addon serving its own seekable video returns a Brain media URL and a playback lease. |
| `/api/v1/addons/media/{relay_id}` | `GET`, `HEAD` | Serve a relayed video or one byte range with a per-play grant. The player releases its lease through `/api/v1/streams/release`. Stopping one viewer leaves other viewers' grants intact. |
| `/api/v1/streams/lan/{token}/{filename}` | `GET`/`HEAD` | Direct-LAN-only cut-through start and [optional read-ahead](READAHEAD-BENCHMARK.md). `buffer` reads ahead on one response. `auto` and `on` allow parallel ranges. |
| `/api/v1/streams/lan/telemetry` | `GET` | Aggregate LAN read-ahead telemetry including target and queued bytes, reserved and peak RAM, discarded bytes, workers, probe bypasses and 429 backoffs. Omits URLs and tokens. |
| `/api/v1/trailer/{kind}/{tmdb_id}` | `GET` | `TrailerResponse`: cached direct streamable MP4/WebM URL for inline hero/detail preview |
| `/api/v1/progress` | `POST` | Upsert a single `WatchProgress` entry and broadcast the live delta over `/ws/remote` |
| `/api/v1/progress/batch` | `POST` | Transactionally upsert up to 5,000 `WatchProgress` items idempotently (see [Watch History Import](HISTORY-IMPORT.md)) |
| `/api/v1/saved` | `GET`/`POST` | Read (`?section=all\|movies\|tv\|anime\|wrestling&page=1`) or toggle (`SetSavedRequest` → `SetSavedResponse`) the current viewer’s Saved list and broadcast `saved_changed` over `/ws/remote` (also served live via `/api/v1/feed/saved_*`) |
| `/api/v1/profiles` | `GET`/`POST` | Read the roster, active viewer and room default, or save a profile. Use `POST` on `/select`, `/default` or `/delete` under this path for room selection, a default or confirmed removal. |
| `/api/v1/radar` | `GET`/`POST` | Read [Release Radar](PROFILES-AND-RADAR.md) for this room or submit `copy`, `season`, `dismiss` or `stop`. A `radar_changed` event asks clients to refresh their own results. |
| `/api/v1/radar/measurements` | `GET` | Compare all three matching settings on the same current evidence for this viewer and screen. Returns counts only. |
| `/api/v1/devices/register` | `POST` | Register or update a `DeviceProfile` (`AFTDCT31` optical vs `sabrina` vs HDMI eARC) |
| `/api/v1/artwork/{variant}/{filename}` | `GET` | Pre-sized artwork (JPEG q84 for `poster`, `landscape`, `backdrop`; lossless WebP for `clearlogo`) with immutable cache headers (auth-exempt, mounted outside CORS so caches keep one copy) |
| `/ws/remote` | `WS` | Bidirectional `RemoteEvent` stream connecting TV clients and phone web remotes (up to 32 concurrent connections; enrolled TVs send an `Authorization: Bearer` header and paired browsers use `?ticket=…`) |
| `/remote` & `/remote/{*path}` | `GET` | Self-hosted dark-velvet mobile/desktop companion PWA and static assets (auth-exempt) |

An enrolled TV may register and report state only for its own bound `device_id`. Existing pairing tokens carry the `remote` role after migration. Open LAN mode (`require_auth = false`) allows uncredentialed access and legacy TV registration for unenrolled IDs.

The Brain identity uses P-256 ECDSA with SHA-256. The `/api/v1/identity/challenge` response carries the hex SEC1 public key, the hex DER signature, and `require_auth`. The signed bytes are the ASCII context `velvet-brain-identity-v1` followed by one NUL byte, the 32 decoded nonce bytes, and one byte for the auth flag (`0` or `1`). The pinned fingerprint is SHA-256 of the SEC1 public key.

The Brain omits query strings from request spans. Configure reverse proxies to omit queries on WebSocket routes as well. Use HTTPS/WSS to protect credentials and traffic in transit; on plain HTTP, a live intermediary can relay the challenge and read subsequent traffic.

### Viewer context and automatic playback

Read `GET /api/v1/profiles?device_id=…` for the room’s `active_id` and
`room_rev`. The two values describe the same room snapshot. On a live
connection, ignore older room revisions. A playback tick at the same
revision can update position without changing the viewer. Start from a
fresh room list after reconnecting because revisions reset on restart.
On personal requests send `X-Velvet-Device` with the room ID and
`X-Velvet-Profile` with the expected viewer ID. Brain uses the room to
choose the viewer. If the viewer changes, handle `409 profile_changed` by
refreshing the room before showing or submitting more personal data.
A browser with no TV online has its own viewer. It sends only
`X-Velvet-Profile`, plus `X-Velvet-Viewer-Token` for a profile with its own
PIN. With no headers it uses `household` (Everyone).
On `profiles_changed`, refresh the roster and discard prepared automatic
choices if the effective viewer or playback preferences changed. Include
the original `viewer_id` on `play_media` so a delayed Resume cannot play
under a different viewer.

Each Radar entry has an opaque `revision`. Echo it with the title when
sending `dismiss`. On a conflict, reload the entry. A delayed dismissal
cannot hide a newer season. The `radar_changed` event also fires when a
match loses its evidence, even if playback is deferring the next check.

For an episodic card on a `newly_ready_*` Home rail, use the card’s own
`id`, `work_id` and `up_next` for Play, Select and source selection. The
episode is fixed for a single copy. A whole season points to its first
unwatched episode or its premiere on replay. A native part uses season 1
and its own episode numbers on the wire. The card’s `progress` applies
only to that episode. A null bookmark here leaves other episodes intact,
including the title’s entry in Continue Watching.

Use the opaque ID as returned. For a legacy `viewer:` ID containing
non-ASCII characters, send `utf8:` followed by the percent-encoded UTF-8
ID in the HTTP header only. For example, `viewer:zoë` becomes
`utf8:viewer%3Azo%C3%AB`. Keep the original ID on the playback session
for progress and outcome reports, including after a switch or handoff.
See [playback ownership](HANDOFF.md) and the
[profile contract](../crates/velvet-proto/src/profiles.rs).

Start automatic playback from `auto_play`. It can point past the first
candidate. If `auto_fallback_indices` is present, only those zero-based
positions in `candidates` are eligible for automatic retries. An empty
array disables retries. Omission preserves the existing fallback behavior.
The manual source picker keeps the full list.

`episode_parts` is present when the household stores this episode as several
files (`Show S01E08 pt1.mkv`, `pt2`, …). Each entry is one copy with its parts
in playback order. `auto_play` and the automatic retries never start at a
later part. To play the whole episode, find the copy whose `parts` contain
the playing candidate and continue with the next `candidate_id` when a part
ends. `parts` can be shorter than `total` when a file is missing. A client
that ignores the field starts at part 1.

## Headless-First & Swappable UI Contract

- **Zero UI coupling in `velvet-brain`:** The brain only exposes versioned `velvet-proto` HTTP and WebSocket contracts over LAN or Tailscale. A Zig/Clay TV client, a future Swift/Apple TV app, a desktop client, or a CLI can connect or swap in without changing brain, database, ranker, or plugin code.
- **Modular TV engine (`client-tv/engine/src/`):**
  - `core/` — Renderer-agnostic TV state store, spatial D-pad navigator, spring physics, JSON parsers, and pure-Zig QR encoder (zero GL or Clay dependencies).
  - `ui/` — Swappable Clay UI layout and Velvet v3 visual theme consuming `core/`.
  - `render/` — OpenGL ES 3.0 / Desktop GL 3.3 renderer consuming Clay render commands, pre-baked font atlas, and GLES 3.0 shader binary cache.
  - `platform/` — Thin hosts (Android JNI bridge and Linux headless EGL capture simulator).
- **Open plugin ecosystem:** Every catalog, evidence, scraper, and Debrid provider compiles to a standard WebAssembly Component. The host loads both WIT v2 ([`wit/velvet-provider-v2.wit`](../wit/velvet-provider-v2.wit), `velvet:provider@0.2.0` — recommended for new plugins) and the frozen WIT v1 ([`wit/velvet-provider.wit`](../wit/velvet-provider.wit), `velvet:provider@0.1.0`) side by side, so new providers can be written in MoonBit, Rust, Go, or JS without recompiling the brain. See [Provider Plugins](PLUGINS.md), [WIT v2 & Declarative Lenses](WIT-V2-AND-LENSES.md), and [`plugins/README.md`](../plugins/README.md). The one exception is user-configured Stremio addons (AIOStreams, Comet, MediaFusion, private Torrentio): their URLs are secrets, so a host-side client scrapes them next to the plugins. See [Custom Stremio addons](PLUGINS.md#custom-stremio-addons).
- **Zero hardcoded personal config:** All endpoints, paths, and credentials live in `velvet.toml`, `secrets.toml`, or `VELVET_*` environment variables (see [`docs/velvet.example.toml`](velvet.example.toml)).

## Security & Secret Boundary

- **Credentials stay off git and out of plugins:** `secrets.toml` is gitignored, checked/repaired to mode `0600` on startup (`ensure_private_file`), and parsed with sanitized TOML errors so malformed lines never echo keys into logs.
- **Host-side `auth-slot` injection:** Wasmtime plugins never read API keys. They tag requests with a named `auth-slot` (such as `tmdb` or `realdebrid`), and the host injects credentials only when the plugin's WIT world grants that role and the URL's host, method, and path match the slot's allowlist. Echoed secrets in HTTP responses are redacted before the guest sees them.
- **Custom addon URLs stay on the host.** The Stremio client uses public HTTPS and DNS answers pinned to that scope by default. A host-only opt-in covers a specific private addon. The host classifies each link when played. It can return a checked public CDN redirect or relay video from the addon's own origin. The relay shares the bounded media transport with adapters, skips LAN ignition and keeps the upstream URL inside the plugin host. See [AIOStreams playback](AIOSTREAMS.md).
- **Media URLs are capabilities.** Treat the entire URL as private. Configure access logs and reverse proxies to omit paths and query strings on playback and addon routes, including on the upstream server.
- **Browser origin allowlist:** CORS and browser WebSocket upgrades only allow loopback, RFC1918 LAN, Tailscale CGNAT (`100.64.0.0/10`), and explicitly configured `lan_url` / `tailscale_url` origins — blocking public web pages running in a LAN browser from hitting the brain.
- **Optional Bearer auth (`require_auth = true`):** Off by default for trusted home LANs; when enabled (via `velvet.toml` or `VELVET_REQUIRE_AUTH=1`), every API/WS route except the public/bootstrap routes (`/health`, `/api/v1`, `/api/v1/setup/status`, `/api/v1/pairing`, `/api/v1/pairing/exchange`, `/api/v1/identity/challenge`, `/remote*`, and `/api/v1/artwork/*`) and the self-authenticating WebSocket routes (`/api/v1/ws/ticket`, `/ws/remote`) requires a role-scoped Bearer token minted through the pairing exchange (or a 30-second single-use `/api/v1/ws/ticket` for browser WebSocket upgrades). TVs pin the Brain's P-256 identity fingerprint during enrollment and bind their bearer token to a single `device_id`.

## Visual Direction — v3 "Nap × Oxblood"

Velvet's TV and companion remote chrome pairs a 2AM OLED dark-room ground with the 5-dye OKLCH Swatch Book (anchored in **Velvet Oxblood** `#5C1420` for tactile felt surfaces) and Quiet Champagne (`#E9DABB`) strictly for subtle lamplight highlights — zero neon, so films and artwork bring all the color.

| Token | Hex | Role |
| :--- | :--- | :--- |
| Mineral Obsidian | `#0A0908` | Primary OLED ground & canvas |
| Smoked Espresso | `#131110` | Elevated cards, sheets, drawer, subtitle glass |
| Warm Basalt | `#1C1917` | Resting controls, buttons, and inputs |
| Velvet Oxblood | `#5C1420` | Lead upholstery dye for brand & tactile felt surfaces |
| Warm Ivory | `#F2EFEA` | Primary ink & display wordmark |
| Stone / Pewter | `#B8B1A7` / `#888178` | Secondary and tertiary metadata |
| Quiet Champagne | `#E9DABB` | Subtle lamplight highlights (focus rims, bevel sheen, scrub filaments) |

- **Typography:** `Fraunces` Soft SemiBold (`SOFT=100`, `opsz=72`) for the lowercase `velvet` wordmark, display headlines, and editorial titles; `Plus Jakarta Sans` for UI controls and body copy; `JetBrains Mono` for telemetry, timestamps, and pair codes; `Noto Sans` for caption and CJK/script fallback.
- **Brand surfaces:** See [`assets/brand/BRAND.md`](../assets/brand/BRAND.md) for the **Notched Swatch** asset rules and [Brand Language](BRAND-LANGUAGE.md) for the unified visual, motion, and voice specification.
