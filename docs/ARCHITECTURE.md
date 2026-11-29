# Velvet — Architecture & Interface Contract

**Velvet** is a split-brain, frontier-tech living-room streaming engine replacing Kodi + Python addons on low-RAM Android TV / Fire TV hardware.

```text
┌────────────────────────────────────────────────────────────────────────────┐
│  linux-host-linux-host-9320 — velvet-brain (Always-On Control Plane)              │
│  ┌──────────────┐ ┌─────────────────────────┐ ┌─────────────────────────┐  │
│  │  Turso DB    │ │ Wasmtime + WIT Sandbox  │ │ Goose C-Emitted Kernel  │  │
│  │ (velvet-db)  │ │ MoonBit .component.wasm │ │   (velvet-ranker)       │  │
│  │ Watch state, │ │ tmdb · trakt · torrentio│ │ Zero-alloc release title│  │
│  │ warm rails,  │ │ comet · torz ·          │ │ parser + device optical │  │
│  │ palettes,    │ │ premiumize · realdebrid │ │ SPDIF/HDR/codec scorer  │  │
│  │ device profs │ └───────────┬─────────────┘ └───────────┬─────────────┘  │
│  └──────┬───────┘             │                           │                │
│         └──────────────┬──────┴───────────────────────────┘                │
│                        ▼                                                   │
│  ┌──────────────────────────────────────────────────────────────────────┐  │
│  │ Transport & Control Plane                                            │  │
│  │ • HTTP/WS API on :7420 (LAN / Tailscale) + live remote WebSocket hub │  │
│  │ • Embedded Mobile Web Remote at /remote                              │  │
│  │ • Artwork Pre-Sizer + Dominant Focus Color Extractor (WebP)          │  │
│  │ • Instant Trailer Resolver (TMDb -> direct playable stream URL)      │  │
│  └──────────────────────────────────────────────────────────────────────┘  │
└───────────────────────────────┬───────────────────────────────┬────────────┘
                                │ Control / Warm Artwork / WS   │
                ┌───────────────┴──────────────┐                │ Direct 4K HDR / DV
                ▼                              ▼                │ Video Stream
┌───────────────────────────────┐ ┌──────────────────────────┐  │ (ZERO transcoding)
│ Insignia Fire TV (AFTDCT31)   │ │ Chromecast (sabrina)     │◄─┴─── Debrid CDN
│ 32-bit armeabi-v7a · Mali-G52 │ │ arm64-v8a / v7a · no GMS │
│ Zig + Clay + GLES 3.2 UI      │ │ Same multi-ABI Velvet APK│
│ Media3 / MediaCodec SurfaceVw │ │ Media3 / MediaCodec      │
└───────────────────────────────┘ └──────────────────────────┘
```

## Non-Negotiable Performance & Hardware Targets

| Metric | Tuned Kodi 21.3 Baseline | Velvet Target |
| --- | --- | --- |
| Cold boot to interactive Home Wall | 18.2 s | < 500 ms |
| Rail / list build | 781 – 1,419 ms | < 16 ms (1 frame) |
| Idle browsing RAM (PSS) | 213 MB | < 50 MB |
| Parallel scrape + optical rank | Multi-second on 32-bit ARM | ~250 – 400 ms on Linux Host |
| 4K Dolby Vision / HEVC / AV1 | Native MediaCodec | Native Media3 `SurfaceView` (zero-copy) |

## HTTP / WebSocket API Contract (`:7420`)

Shared media and event JSON structs are defined in [`crates/velvet-proto/src/lib.rs`](../crates/velvet-proto/src/lib.rs).

| Endpoint | Method | Purpose |
| --- | --- | --- |
| `/health` | `GET` | Health + brain uptime + loaded Wasm plugins + Goose kernel status |
| `/api/v1/pairing` | `GET` | `PairingInfo`: `lan_url`, `tailscale_url`, `pair_code`, `remote_url` |
| `/api/v1/pairing/exchange` | `POST` | Exchange a one-time code for a bearer with role `remote` or `tv`. TV enrollment also requires `device_id`. |
| `/api/v1/identity/challenge` | `POST` | Sign a client-provided 32-byte hex nonce and the current auth setting with the persisted Brain key. |
| `/api/v1/ws/ticket` | `POST` | Exchange a remote bearer for a single-use ticket that expires after 30 seconds. |
| `/api/v1/home` | `GET` | `HomeSnapshot`: warm Continue Watching (16:9) + Movies/TV/Anime rails with `AdaptivePalette` |
| `/api/v1/search?q=...&kind=...` | `GET` | `Vec<MediaItem>`: instant search across TMDb/warm cache |
| `/api/v1/media/{id}` | `GET` | Full `MediaItem` detail + episodes/seasons if series |
| `/api/v1/streams/resolve` | `POST` | Body: `StreamResolveRequest` -> `StreamResolveResponse` (parallel MoonBit scrape + Debrid cache check + Goose optical-aware rank + auto-play #1) |
| `/api/v1/streams/play` | `POST` | Resolve selected `info_hash` / `file_idx` through configured Debrid plugin -> direct CDN URL |
| `/api/v1/trailer/{kind}/{tmdb_id}` | `GET` | `TrailerResponse`: cached direct streamable MP4/WebM URL for instant hero preview |
| `/api/v1/progress` | `POST` | Upsert `WatchProgress` (position, percent, watched) -> broadcasts live delta over WS |
| `/api/v1/progress/batch` | `POST` | Transactionally upsert up to 5,000 `WatchProgress` entries idempotently (used by `scripts/import_history.py`) |
| `/api/v1/devices/register` | `POST` | Register/update `DeviceProfile` (`AFTDCT31` optical vs `sabrina` vs HDMI eARC) |
| `/api/v1/artwork/{variant}/{hash}.webp` | `GET` | Pre-sized WebP (`poster`, `landscape`, `backdrop`, `clearlogo`) with immutable cache headers |
| `/ws/remote` | `WS` | Bidirectional `RemoteEvent` stream. Enrolled TVs send a bearer header and paired browsers use `?ticket=…`. |
| `/remote` | `GET` | Lightweight zero-install dark-velvet mobile/desktop web remote SPA |

An enrolled TV may register and report state only for its own device ID. Existing pairing tokens carry the remote role after migration. Open LAN mode allows uncredentialed access and legacy TV registration for unenrolled IDs.

The Brain identity uses P-256 ECDSA with SHA-256. The challenge response carries the hex SEC1 public key, the hex DER signature, and `require_auth`. The signed bytes are the ASCII context `velvet-brain-identity-v1` followed by one NUL byte, the 32 decoded nonce bytes, and one byte for the auth flag (0 or 1). The fingerprint is SHA-256 of the SEC1 public key.

The Brain omits query strings from request spans. Configure reverse proxies to omit queries on WebSocket routes as well. Use HTTPS/WSS to protect credentials and traffic in transit. On plain HTTP, a live intermediary can relay the challenge and read subsequent traffic.

## Headless-First & Swappable UI Contract (Open-Source Architecture)
- **Zero UI coupling in `velvet-brain`:** The brain is a pure headless control plane exposing versioned contracts (`velvet-proto` over HTTP/WS `/api/v1/*`, reachable over LAN or Tailscale). Any client (our Zig/Clay TV app, a future Swift/Apple TV app, Web/Tauri desktop client, CLI, or third-party skin) can hot-swap in without changing a line of brain, database, ranker, or plugin code.
- **Modular client layers (`client-tv/engine`):**
  - `src/core/` — Renderer-agnostic TV state store, spatial D-pad navigator, spring physics, and Brain client interface (zero GL/Clay dependencies).
  - `src/ui/` — Swappable Clay UI layout & Velvet visual theme consuming `core/`.
  - `src/render/` — Swappable renderer backend (OpenGL ES 3.2 / Desktop GL 3.3 consuming Clay render commands).
  - `src/platform/` — Thin platform hosts (Android JNI + Media3 `SurfaceView`, Linux EGL desktop/headless capture).
- **Open plugin ecosystem:** Every catalog, scraper, and Debrid provider compiles to a standard WebAssembly Component targeting [`wit/velvet-provider.wit`](../wit/velvet-provider.wit), so anyone can add providers in MoonBit, Rust, Go, or JS without recompiling the brain.
- **Zero hardcoded personal config:** All endpoints, paths, and credentials live in `velvet.toml` / `secrets.toml` / `VELVET_*` env vars (see [`velvet.example.toml`](../velvet.example.toml)).

## Security & Secret Boundary
- User credentials (`secrets.toml` on Linux Host, chmod `600`, gitignored) NEVER touch git and NEVER enter untrusted scraper Wasm sandboxes.
- Wasmtime injects auth headers/query params ONLY when a plugin requests a named `auth-slot` targeting an allowlisted domain for that slot.

## Visual Direction (`velvet`, Crumb Design Engine)
- **Canvas:** `#06050C` (Obsidian Velvet), **Surface:** `#100E17`, **Elevated Surface:** `#292732`
- **Primary Text:** `#EBE9F5` (16.9:1), **Muted Text:** `#9E9DA7` (7.57:1), **Divider:** `#43414C`
- **Default Focus Accent:** `#8B7CFF` (Velvet Iris), dynamically overridden per focused poster via `AdaptivePalette.focus_rgb` (poster-matched warm/cool focus glow + metadata label tint)
- **Layout:** Left minimal icon-pill rail (`Movies`, `TV Shows`, `Anime`, `Search`, `Pairing/Settings`) + Hero ambient GPU-blurred fanart stage with Clearlogo, `Ends at: HH:MM` calculation, synopsis, and optical/HDR badge + dimmed unfocused poster grid (`2:3`) or Continue Watching landscape wall (`16:9` with Clearlogo + radial progress).
- **Motion:** Interruptible critically-damped spring focus scaling (`1.0 → 1.07`, ~180 ms settle), smooth 280 ms ambient fanart & adaptive-glow crossfade, subtle optical halo breathing, transparent 60 fps OSD over zero-copy `SurfaceView`.
