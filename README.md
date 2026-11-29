```text
__     __   _            _
\ \   / /__| |_   _____ | |_
 \ \ / / _ \ \ \ / / _ \| __|
  \ V /  __/ |\ V /  __/| |_
   \_/ \___|_| \_/ \___| \__|
```

# Velvet

[![License: MIT](https://img.shields.io/badge/license-MIT-5C1420.svg)](LICENSE)
[![Brain: Rust + Turso + Wasmtime](https://img.shields.io/badge/brain-Rust%20%7C%20Turso%20%7C%20Wasmtime-12100E.svg)](docs/ARCHITECTURE.md)
[![Ranker: Goose](https://img.shields.io/badge/ranker-Goose-1C1815.svg)](crates/velvet-ranker)
[![Plugins: MoonBit WIT](https://img.shields.io/badge/plugins-MoonBit%20WIT-1C1815.svg)](wit/velvet-provider.wit)
[![TV Client: Zig + Clay + GLES 3.2](https://img.shields.io/badge/tv%20client-Zig%20%7C%20Clay%20%7C%20GLES%203.2-E9DABB.svg)](client-tv/engine)

Velvet is a split-brain, headless-first living-room streaming engine built to replace heavy Kodi + Python addon stacks on low-RAM Android TV and Fire TV hardware.

It does **not** transcode video. 4K HDR and Dolby Vision streams flow straight from Debrid CDNs into your TV's native `MediaCodec` hardware decoder, while an always-on headless brain keeps catalogs warm, pre-sizes artwork, extracts poster-matched focus colors, runs sandboxed scraper/debrid plugins in parallel, ranks streams for each TV's exact codec and optical/eARC audio path, and syncs watch state across every screen in the house.

## Architecture at a glance

- **Headless Brain (`crates/velvet-brain`)** — Rust control plane speaking versioned `velvet-proto` over HTTP/WebSocket (`:7420`, LAN or Tailscale). Completely decoupled from any specific UI so you can hot-swap frontends (TV, desktop, Swift, web, CLI) without touching the engine.
- **Database (`crates/velvet-db`)** — Embedded async **Turso DB** (`tursodatabase/turso`) for watch history, Continue Watching, warm catalogs, artwork palettes, and device profiles. Watch history from other apps can be imported via `POST /api/v1/progress/batch` and [`scripts/import_history.py`](scripts/import_history.py).
- **Stream Parser & Optical Ranker (`crates/velvet-ranker`)** — Written in **Goose** (`aardappel/goose`), compiled to zero-allocation C, and linked into Rust via `cc`. Scores release titles against each TV's real hardware capabilities (Dolby Vision, HDR10, AV1, HEVC, and Fire TV optical SPDIF AC-3/DTS/PCM vs HDMI eARC).
- **Sandboxed Provider Plugins (`crates/velvet-plugins` + `plugins/`)** — **MoonBit** WebAssembly Components targeting [`wit/velvet-provider.wit`](wit/velvet-provider.wit) inside **Wasmtime**. Plugins get capability-gated HTTP where the host injects Debrid/catalog API tokens only for allowlisted domains — untrusted scrapers never see your keys. Ships with TMDb, Trakt, Torrentio, Comet, Torz, Premiumize, and Real-Debrid plugins.
- **Bespoke TV Client (`client-tv/engine` + `client-tv/android`)** — Modular **Zig + Clay + OpenGL ES 3.2** cinema UI (split cleanly into `core/`, `ui/`, `render/`, and `platform/`) wrapped in a zero-GMS Kotlin/JNI Android TV / Fire TV shell (`armeabi-v7a` + `arm64-v8a`) running **Media3 (`ExoPlayer`)** on a zero-copy `SurfaceView` underneath a transparent 60 fps HUD.
- **Lightweight Companion Remote (`web-remote/`)** — Zero-install dark-velvet mobile PWA served directly from the brain at `/remote` over LAN or Tailscale (device switcher, live Now Playing + scrub, D-pad, phone-keyboard search, and instant send-to-TV).

## Getting started

### 1. Copy example config

```bash
cp velvet.example.toml velvet.toml
# Put your API keys in secrets.toml (chmod 600, gitignored) or VELVET_* env vars
```

### 2. Build the whole stack

```bash
./scripts/build-all.sh
```

Or run pieces individually:

```bash
# Build MoonBit WIT provider components
./plugins/build.sh

# Run Rust workspace tests (Goose ranker, Wasmtime plugins, Turso DB, artwork, brain)
cargo test --workspace

# Run the headless Linux EGL + GLES 3.2 TV UI simulator & unit tests
cd client-tv/engine && zig build test && zig build && ./zig-out/bin/velvet-sim
```

### 3. Deploy the brain & sideload onto TVs

- Always-on Linux host guide: [docs/DEPLOY-LINUX.md](docs/DEPLOY-LINUX.md)
- System design & headless protocol: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- Brand identity & surface marks: [assets/brand/BRAND.md](assets/brand/BRAND.md)
- Brand language (palette, type, motion, surface playbooks, voice): [docs/BRAND-LANGUAGE.md](docs/BRAND-LANGUAGE.md)
- Sideload multi-ABI APK via ADB:

```bash
BRAIN_URL="http://<brain-lan-ip>:7420" ./scripts/sideload-tv.sh
```

## License

MIT — see [LICENSE](LICENSE).
