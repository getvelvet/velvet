<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/velvet-wordmark-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/velvet-wordmark-light.svg">
    <img alt="Velvet" src="assets/brand/velvet-wordmark-light.svg" width="240">
  </picture>
</h1>

[![License: MIT](https://img.shields.io/badge/license-MIT-5C1420.svg)](LICENSE)
[![Brain: Rust · Turso · Wasmtime 51](https://img.shields.io/badge/brain-Rust%20%C2%B7%20Turso%20%C2%B7%20Wasmtime%2051-12100E.svg)](docs/ARCHITECTURE.md)
[![Ranker: Goose C kernel](https://img.shields.io/badge/ranker-Goose%20C%20kernel-1C1815.svg)](crates/velvet-ranker/goose/BUILD.md)
[![Plugins: 7 MoonBit WIT](https://img.shields.io/badge/plugins-7%20MoonBit%20WIT-5C1420.svg)](docs/PLUGINS.md)
[![TV Client: Zig · Clay · GLES 3.2](https://img.shields.io/badge/tv%20client-Zig%20%C2%B7%20Clay%20%C2%B7%20GLES%203.2-12100E.svg)](docs/TV-CLIENT.md)

Velvet is a split-brain, headless-first living-room streaming engine built to replace heavy Kodi + Python addon stacks on low-RAM Android TV and Fire TV hardware.

It doesn't transcode video. 4K HDR and Dolby Vision streams flow straight from Debrid CDNs into your TV's native `MediaCodec` hardware decoder, while an always-on headless brain keeps catalogs warm, pre-sizes artwork, runs sandboxed scraper and Debrid plugins in parallel, ranks streams for each TV's real codec and optical/eARC audio path, and syncs watch state across every screen in the house.

![Velvet TV home wall showing the Projection Room x Monolith browse view](.local-design/design/velvet/media/v2-real-01-browse.png)

| Details & inline trailer | Optical-aware source picker |
| :---: | :---: |
| ![Title detail view with inline trailer](.local-design/design/velvet/media/v2-real-06-detail-trailer.png) | ![Optical-aware source picker modal](.local-design/design/velvet/media/v2-real-08-sources.png) |
| **60 fps transparent playback OSD** | **Settings phone pairing QR & code** |
| ![Transparent playback OSD over video](.local-design/design/velvet/media/v2-real-09-osd.png) | ![Phone pairing modal with pure-Zig QR code and 6-digit pair code](.local-design/design/velvet/media/v2-pairing.png) |

## Architecture at a glance

- **Headless Brain (`crates/velvet-brain`)** — Rust control plane speaking versioned [`velvet-proto`](crates/velvet-proto/src/lib.rs) over HTTP and WebSocket on `:7420` (LAN or Tailscale). Completely decoupled from any UI so frontends can be swapped without touching the engine.
- **Database (`crates/velvet-db`)** — Embedded async **Turso DB** (`turso` 0.8) for watch history, Continue Watching, warm catalogs, artwork palettes, pairing tokens, and device profiles. External watch history imports through `POST /api/v1/progress/batch` and the zero-dependency [`scripts/import_history.py`](scripts/import_history.py) CLI.
- **Stream Parser & Optical Ranker (`crates/velvet-ranker`)** — Written in **Goose** (`aardappel/goose`), compiled to zero-allocation C, and linked into Rust via `cc`. Scores release titles against each TV's hardware (Dolby Vision, HDR10, AV1, HEVC, and Fire TV optical S/PDIF vs HDMI eARC).
- **Sandboxed Provider Plugins (`crates/velvet-plugins` + `plugins/`)** — Seven **MoonBit** WebAssembly Components targeting [`wit/velvet-provider.wit`](wit/velvet-provider.wit) inside **Wasmtime 51**: `tmdb`, `trakt`, `torrentio`, `comet`, `torz`, `premiumize`, and `realdebrid`. Plugins use capability-gated HTTP where the host injects API keys only on allowlisted domains and redacts echoes.
- **TV Client (`client-tv/engine` + `client-tv/android`)** — Modular **Zig + Clay + OpenGL ES 3.2** cinema UI (`core/`, `ui/`, `render/`, `platform/`) with a build-time pre-baked font atlas and GLES 3.0 compiled shader binary cache. Wrapped in a zero-GMS Kotlin + **Media3 (`ExoPlayer`)** shell (`armeabi-v7a` + `arm64-v8a`) with zero-copy `SurfaceView` playback and native **Projection Glass** subtitles.
- **Phone Pairing & Web Remote (`web-remote/`)** — Pure-Zig QR modal and 6-digit code in TV Settings, paired with a self-hosted, zero-install mobile PWA served directly from the brain at `/remote` (device switching, live Now Playing + scrub, D-pad, phone-keyboard search, and send-to-TV).
- **Brand Identity (`assets/brand/`)** — **Parted Curtain** identity system (`velvet` lowercase Newsreader wordmark on wide/UI surfaces; standalone Parted Curtain `V` on icons, favicons, and title cards).

## Quick start

### 1. Configure the brain

```bash
cp velvet.example.toml velvet.toml
# Put your API keys in secrets.toml (chmod 600, gitignored) or VELVET_* env vars
```

### 2. Build the full stack

```bash
./scripts/build-all.sh
```

Or build and test individual pieces:

```bash
# MoonBit WIT provider components (outputs plugins/dist/*.component.wasm)
./plugins/build.sh

# Rust workspace tests (Goose ranker, Wasmtime plugins, Turso DB, artwork, brain)
cargo test --workspace

# Zig TV engine unit tests + headless Linux EGL / GLES 3.2 simulator
cd client-tv/engine && zig build test && zig build && ./zig-out/bin/velvet-sim

# Android TV / Fire TV shell unit tests (protocol, artwork, captions, boot flow)
cd client-tv/android && ./gradlew testDebugUnitTest
```

### 3. Run the brain & sideload onto TVs

```bash
# Start the brain locally
cargo run --release -p velvet-brain -- --config velvet.toml

# Sideload the multi-ABI APK onto connected ADB TVs
BRAIN_URL="http://<brain-lan-ip>:7420" ./scripts/sideload-tv.sh
```

Then open `http://<brain-lan-ip>:7420/remote` on your phone, or open **Settings → Phone Remote & Pairing** on the TV to scan the QR code.

## Documentation

| Guide | What it covers |
| :--- | :--- |
| [Docs Index](docs/README.md) | Full map of Velvet documentation |
| [Architecture & API](docs/ARCHITECTURE.md) | System diagram, `:7420` HTTP/WS contract, headless layers, security boundary, v2 visual tokens |
| [TV Client & Engine](docs/TV-CLIENT.md) | Zig + Clay + GLES 3.2 engine, pre-baked font atlas, shader binary cache, simulator, Android builds |
| [Android Shell & JNI Contract](client-tv/android/README.md) | Zero-GMS Kotlin/Media3 shell, JNI symbols, texture budgets, remote keys, network guards |
| [Projection Glass Subtitles](docs/SUBTITLES.md) | Native Canvas subtitle renderer, Settings appearance controls, cue normalization, OSD safe rect |
| [Phone Pairing & Web Remote](docs/REMOTE-AND-PAIRING.md) | Settings QR modal, `/remote` zero-install PWA, optional `require_auth` Bearer token pairing |
| [Provider Plugins](docs/PLUGINS.md) | Wasmtime 51 WIT host, 7 MoonBit plugins, capability/secret boundary, writing new providers |
| [Goose Ranker Kernel](crates/velvet-ranker/goose/BUILD.md) | Release parser & optical scorer kernel, C emission and regeneration |
| [Watch History Import](docs/HISTORY-IMPORT.md) | `POST /api/v1/progress/batch` API and zero-dependency `scripts/import_history.py` CLI |
| [Deploying on Linux](docs/DEPLOY-LINUX.md) | Always-on `velvet-brain` host setup, secrets, systemd user service, TV sideloading |
| [Brand Identity](assets/brand/BRAND.md) | Approved Parted Curtain rules, palette split, typography, and SVG asset inventory |

## License

MIT — see [LICENSE](LICENSE).
