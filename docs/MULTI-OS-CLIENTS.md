# Velvet Multi-OS TV & Client Architecture

Velvet's split-brain architecture keeps search, metadata, ranker hardware truth, debrid resolution, and MKV subtitle extraction in one always-on Rust Brain (`velvet-brain`), so every screen stays thin.

The question for open-source scale is how to reach every living-room TV OS without maintaining five diverging UI state machines.

## Executive Summary

**One canonical state core in Zig (`client-tv/engine/src/core/`), three presentation targets:**

1. **Native GLES Engine (`ui.zig` + `render/`)** — Android TV, Google TV, Fire OS, and future Desktop (Linux/macOS/Windows via SDL3/GLFW + libmpv). Already ships as multi-ABI ARMv7/ARM64 `.so` libraries.
2. **Path A2: Wasm Core + Retained Composited DOM (`client-tv/web-shell/` + `webos/` or `tizen/`)** — LG webOS (6+ / Chromium 68+) and Samsung Tizen (5.5+ / Chromium 69+). Compiles `core/*.zig` to `wasm32-freestanding` (~388 KiB `ReleaseSmall` MVP build, zero libc, zero Clay/GLES) and drives a thin, retained 1920×1080 GPU-composited DOM shell (`translate3d`/`opacity` only, zero `backdrop-filter`).
3. **Native C-ABI Core + Platform Views (Future)** — Apple tvOS compiles the exact same `core/*.zig` via `capi_main.zig` into `VelvetCore.xcframework` (`aarch64-tvos`), driving UIKit/CALayer views and `AVPlayer` over Watch Here's existing HLS remux lane.

Every TV feature — navigation, focus restoration, Tonight lenses, Anime Franchise Spine, Wrestling opt-in, Projectionist Rail, Skip Intro, Up Next, House Lights, Resume Cue, and nav-sound cues — ships **once** in `core/state.zig`.

---

## Why Path A2 Beats WebGL/Canvas on Smart TVs

Measured on an **LG 50UR8000AUA** (webOS 25 / Chromium 120, 1.2 GB shared RAM, PowerVR BXE-4-32 GPU):

| Metric | WebGL2 / Canvas | Path A2 (Wasm Core + Retained DOM) |
|---|---|---|
| Browse scroll frame rate | 22.1 fps (unusable) | **59.2 fps** (16.8 ms p95) |
| Renderer memory (RSS) | >140 MB + GPU surface pressure | **45–77 MB** |
| Core binary size (`ReleaseSmall`) | N/A | **~388 KiB** (`velvet_core.wasm`, Zig `0.17.1` + Kiln `v1.0.0-rc.1`) |
| Core `tick()` cost (desktop x86 reference) | — | **3 µs** p50, 1.5 MiB linear memory |
| State machine drift vs Android TV | High (JS rewrite) | **Zero** (`state.zig` is single source of truth) |
| Hardware video playback | WebGL plane conflicts | Native Starfish `<video>` / AVPlay zero-transcode plane |

### Hardware & Compatibility Guardrails (webOS 5–25 & Tizen 5.5–8)

- **Chromium 68/69 Wasm MVP floor:** Ship two artifacts from `zig build wasm`:
  - `velvet_core_simd.wasm` (`generic+simd128`) for webOS 22+ (Chromium 87+) and Tizen 7+.
  - `velvet_core.wasm` (`mvp` CPU model, validated with `wasm-tools validate --features=mvp`) for webOS 5/6 and Tizen 5.5/6, which lack bulk-memory, SIMD, and Wasm BigInt interop.
- **No `i64` across the JS/Wasm boundary:** Timestamps cross as `f64` (`velvet_host_now_unix() f64`, `velvet_host_utc_offset_secs() i32`), avoiding V8 BigInt interop requirements (Chrome 85+).
- **Zero `backdrop-filter` or `filter` animations:** Pre-bake scrims and focus glow; animate only `transform: translate3d()/scale()` and `opacity`. Recycled card pools (24 posters / 12 landscape) keep DOM node count flat on 1.2 GB TVs.
- **Classic script packaging:** Packaged `file://` apps on webOS block ES `<script type="module">` CORS loads; ship classic scripts with explicit byte loading for `.wasm`.
- **Two-tier ABI (zero per-frame JSON):**
  1. `FrameBlock` (`extern struct` in linear memory): read via cached `Float32Array`/`Uint32Array` views for scroll positions, focus scales, recession opacity, tween alphas, palette colors, playback clock, and `region_rev[16]`.
  2. Region snapshots (`velvet_snapshot(dirty_mask)`): FNV-1a hashed per UI region, serialized only when an input or feed actually changes structure.

---

## Platform Matrix & Roadmap

| Platform | Core | Presentation | Video Playback | Subtitles | Packaging / Install | Status |
|---|---|---|---|---|---|---|
| **Android TV / Google TV / Fire OS** | Native Zig `.so` (ARMv7 + ARM64) | GLES (`ui.zig` + `render/`) | ExoPlayer direct play | ExoPlayer native + Brain externals | Signed `.apk` via GitHub Releases, Downloader code, ADB | **Shipped (V1)** |
| **LG webOS 6+** | `velvet_core{_simd}.wasm` | `web-shell` retained DOM (1:1 `ui.zig` geometry) | Starfish `<video>` direct play (4K 10-bit HEVC/AV1/VP9 HDR10 + AC-3/E-AC-3) | Brain `/api/v1/streams/{pid}/tracks` & `/subs/{id}.vtt?from=` windowed extractor + DOM Projection Glass overlay | Pure-Python `.ipk` (`scripts/sideload-webos.sh`) for Developer Mode or Homebrew Channel | **Preview (Path A2)** |
| **Samsung Tizen 5.5+** | Same `velvet_core{_simd}.wasm` | Same `web-shell` retained DOM | `webapis.avplay` behind a media-element facade (`client-tv/tizen/js/avplay-video.js`); no DTS or TrueHD on these TVs | Same Brain windowed extractor + overlay | Unsigned `.wgt`; `scripts/sideload-tizen.sh` signs it with the owner's Samsung certificate | **Beta, not yet confirmed on a TV** |
| **Apple tvOS** | Zig static lib (`aarch64-tvos` C-ABI → `VelvetCore.xcframework`) | UIKit / CALayer retained views; single focusable host view bypassing UIFocusEngine so `state.zig` owns focus | `AVPlayer` via Brain's existing Watch Here HLS remux lane (zero video transcode; AVPlayer cannot demux MKV) | Native `AVPlayer` HLS WebVTT rendition (`&seg=N` with `X-TIMESTAMP-MAP`) | Xcode / TestFlight / AltStore | **Planned** |
| **Desktop (Linux / macOS / Windows)** | Native Zig | Reuse GLES `ui.zig` + `render/` (`velvet-sim` already runs EGL/GLES) via SDL3/GLFW + ANGLE | `libmpv` render API (native MKV, HDR, libass) | `libmpv` native | Native binary / AppImage / DMG | **Planned** |
| **Web / Phone / Tablet (Watch Here)** | Vanilla JS (`web-remote/`) | Cinema instrument UI + Bedside Player | Direct play or Brain `-c:v copy` HLS/fMP4 remux + Night Mix | Single script-owned `TextTrack` + Phase 2 windowed MKV/external VTT | Zero-install at `http://<brain>:7420/remote` | **Shipped (V1)** |
| **Roku** | Research only (no Wasm, no third-party native SDK) | Thin SceneGraph client driven by Brain-hosted `velvet_core.wasm` (via Brain's existing `wasmtime`) | Roku native MKV | Whole-file budgeted WebVTT sidecar | Developer sideload / private channel | **Research note** |

**Have a TV or platform from this matrix (or one not listed)?** Run the read-only [`velvet-profile`](../skills/velvet-profile/SKILL.md) skill (`npx skills add getvelvet/velvet --skill velvet-profile -y` or point your agent at `https://getvelvet.tv/PROFILE.md`) to collect a redacted `velvet-profile-v1` capability dossier and submit it via the [Unsupported setup or platform profile](https://github.com/getvelvet/velvet/issues/new?template=unsupported_setup.yml) issue template.

---

## Direct-Play TV Embedded MKV Subtitles (Zero `ffmpeg`)

Smart TV `<video>` elements (LG Starfish, Tizen) direct-play 4K MKV video and multi-channel audio natively, but routinely expose `video.textTracks.length === 0` for MKV-embedded `S_TEXT/ASS` and `S_TEXT/UTF8` tracks (especially anime like *Jujutsu Kaisen* or *Chainsaw Man*).

Rather than forcing a Watch Here remux or spawning `ffmpeg`, Velvet Brain exposes two bearer-authenticated, device-bound endpoints backed by the exact Phase 2 `Cues`-guided MKV subtitle extractor:

- `GET /api/v1/streams/{playback_id}/tracks[?externals=1&start=<secs>&audio_index=<idx>]`
  - Authorizes that `playback_id` belongs to the calling TV's enrolled device ID before touching any upstream URL.
  - Phase 1 (immediate): probes cached Matroska `Cues` + `Tracks`, seeds all addressable embedded text tracks (`0..k`, excluding PGS/VobSub bitmaps), computes `auto_subtitle` using the same language/dub/signs rules as Watch Here, and prewarms the first 60 s window around `?start=`.
  - Phase 2 (`?externals=1`): appends OpenSubtitles / addon / local sidecar tracks with stable IDs (bounded 6 s timeout; transient failures are never cached as empty) so Cues-absent MKVs and MP4s fall back cleanly.
- `GET /api/v1/streams/{playback_id}/subs/{id}.vtt?from=<title_secs>`
  - Serves title-time WebVTT with `NOTE velvet from= until= complete=` byte-identical to Watch Here.
  - Enforces streaming hard byte caps, strict `Content-Range` verification, per-source ETag/Last-Modified validator pinning, and never marks failed or budget-exceeded windows as covered.

---

## `client-tv/` Repository Layout

`scripts/stage-web-tv.py` overlays one platform directory on `web-shell/` to get the app that is packaged. `js/platform.js` is the whole difference the shell sees: each platform provides the same `VelvetPlatform` members, and `scripts/check-contracts.py` fails when one lacks a member the shell uses.

```text
client-tv/
  engine/                    Zig shared engine
    src/core/                Single source of truth (state, types, motion, clock, pointer, json, qr)
    src/ui/ + src/render/    GLES renderer (Android TV, Fire OS, future Desktop)
    src/platform/{jni,sim}/  Native platform shims
    src/web/ + wasm_main.zig Wasm32-freestanding ABI (FrameBlock, region snapshots, gen_layout)
  web-shell/                 Shared by webOS + Tizen: page, styles, fonts, sounds, Wasm cores
    js/core-host.js          Wasm loader (SIMD/MVP probe), input arena, FrameBlock reads
    js/brain.js              Brain REST/WS client
    js/app.js                Retained 1920x1080 views, command executor, source rollback, outage recovery
    js/player.js             Player over a media element (or anything shaped like one)
    js/captions.js           Windowed VTT client + Projection Glass renderer
  webos/                     appinfo.json, icons, js/platform.js (Luna, Magic Remote), tests
  tizen/                     config.xml, js/platform.js (webapis, remote keys), js/avplay-video.js, tests
  android/                   Android TV / Fire OS Kotlin shell + ExoPlayer
```

## Security & Trust Boundaries Across Platforms

- **Packaged TV origins:** Exact packaged origins (e.g. `file://tv.getvelvet-webos`) are allowlisted ONLY for TV API CORS and `/ws/remote` — never for setup/admin origin checks or phone/remote pairing-code disclosure when `require_auth` is enabled.
- **Samsung's shared origin:** Every packaged Tizen app sends the bare origin `file://`. The Brain accepts it for the same two uses, and only when the `User-Agent` is a Samsung TV's, which page scripts cannot set on a preflight or a WebSocket upgrade; desktop `file://` pages and `null` stay refused. Two apps on one TV cannot be told apart this way: isolating them takes `brain.require_auth = true` and its per-TV bearer token.
- **Revocable WS tickets:** WebSocket upgrade tickets are single-use (30 s TTL), rate-limited per issuer, bound to exact origin presence & value and enrollment token hash, and revalidated against the active enrollment store on upgrade.
- **Client credential hygiene:** TV clients never interpolate Brain or metadata strings into `innerHTML`, validate image/media URL schemes, scope stored bearers and caches to the verified `brain_id`, and probe `/health` unauthenticated before attaching a bearer token.
- **Dolby Vision container honesty:** LG TVs only trigger Dolby Vision signaling from MP4/TS, and Samsung TVs have no Dolby Vision at all; DV-in-MKV falls back to HDR10 on compatible Profile 8.1/7 base layers, while Profile 5 requires a validated non-MKV path or alternate print.
- **Starfish direct-play settings boundaries (LG webOS V1):**
  - **Match frame rate (hidden on webOS):** webOS does not expose a panel refresh-rate switching API to apps; LG's native firmware Real Cinema handles 24p pulldown automatically on 60/120 Hz panels.
  - **Volume leveling (hidden on webOS V1):** Web Audio tapping (`createMediaElementSource`) on Starfish `<video>` breaks or mutes multichannel AC-3/E-AC-3 and HDR direct-play pipelines on webOS 5+ / Chromium 68+. The row is gated out via `WasmCore` platform flags (`VelvetPlatform.info.coreFlag`: 2 for webOS, 4 for Tizen, which hides both rows too), while household `playback_prefs.volume_leveling` is preserved untouched for Android TV / Fire TV clients.
