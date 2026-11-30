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
[![Plugins: 7 MoonBit WIT](https://img.shields.io/badge/plugins-7%20MoonBit%20WIT-1C1815.svg)](docs/PLUGINS.md)
[![TV Client: Zig · Clay · GLES 3.2](https://img.shields.io/badge/tv%20client-Zig%20%C2%B7%20Clay%20%C2%B7%20GLES%203.2-E9DABB.svg)](docs/TV-CLIENT.md)

Velvet is a split-brain, headless-first living-room streaming engine built to replace heavy Kodi + Python addon stacks on low-RAM Android TV and Fire TV hardware.

It doesn't transcode video. 4K HDR and Dolby Vision streams flow straight from Debrid CDNs into your TV's native `MediaCodec` hardware decoder, while an always-on headless brain keeps catalogs warm, pre-sizes artwork, runs sandboxed scraper and Debrid plugins in parallel, ranks streams for each TV's real codec and optical/eARC audio path, and syncs watch state across every screen in the house.

![Velvet TV home wall showing the Projection Room x Monolith browse view](docs/images/browse.webp)

| Details & inline trailer | Optical-aware source picker |
| :---: | :---: |
| ![Title detail view with inline trailer](docs/images/detail-trailer.webp) | ![Optical-aware source picker modal](docs/images/source-picker.webp) |
| **60 fps transparent playback OSD** | **Settings phone pairing QR & code** |
| ![Transparent playback OSD over video](docs/images/playback-osd.webp) | ![Phone pairing modal with pure-Zig QR code and 6-digit pair code](docs/images/pairing-modal.webp) |

## Architecture at a glance

- **Headless Brain (`crates/velvet-brain`)** — Rust control plane speaking versioned [`velvet-proto`](crates/velvet-proto/src/lib.rs) over HTTP and WebSocket on `:7420` (LAN or Tailscale). Completely decoupled from any UI so frontends can be swapped without touching the engine.
- **Database (`crates/velvet-db`)** — Embedded async **Turso DB** (`turso` 0.8) for watch history, Continue Watching, warm catalogs, artwork palettes, pairing tokens, and device profiles. External watch history imports through `POST /api/v1/progress/batch`, `velvet-brain import`, and MCP `velvet_import_history`.
- **Stream Parser & Optical Ranker (`crates/velvet-ranker`)** — Written in **Goose** (`aardappel/goose`), compiled to zero-allocation C, and linked into Rust via `cc`. Scores release titles against each TV's hardware (Dolby Vision, HDR10, AV1, HEVC, and Fire TV optical S/PDIF vs HDMI eARC).
- **Sandboxed Provider Plugins (`crates/velvet-plugins` + `plugins/`)** — Seven **MoonBit** WebAssembly Components targeting [`wit/velvet-provider.wit`](wit/velvet-provider.wit) inside **Wasmtime 51**: `tmdb`, `trakt`, `torrentio`, `comet`, `torz`, `premiumize`, and `realdebrid`. Plugins use capability-gated HTTP where the host injects API keys only on allowlisted domains and redacts echoes. Bring your own Stremio addons too (AIOStreams, self-hosted Comet, MediaFusion, your own Torrentio): a host-side client scrapes them next to the plugins, so their secret URLs never enter a plugin. See [Custom Stremio addons](docs/PLUGINS.md#custom-stremio-addons).
- **TV Client (`client-tv/engine` + `client-tv/android`)** — Modular **Zig + Clay + OpenGL ES 3.2** cinema UI (`core/`, `ui/`, `render/`, `platform/`) with a build-time pre-baked font atlas and GLES 3.0 compiled shader binary cache. Wrapped in a zero-GMS Kotlin + **Media3 (`ExoPlayer`)** shell (`armeabi-v7a` + `arm64-v8a`) with zero-copy `SurfaceView` playback and native **Projection Glass** subtitles.
- **Phone Pairing & Web Remote (`web-remote/`)** — Pure-Zig QR modal and 6-digit code in TV Settings, paired with a self-hosted, zero-install mobile PWA served directly from the brain at `/remote` (device switching, live Now Playing + scrub, D-pad, phone-keyboard search, send-to-TV, and a built-in `/remote#setup` wizard & live Diagnostics sheet).
- **Brand Identity (`assets/brand/` + `docs/BRAND-LANGUAGE.md`)** — **Parted Curtain** identity system (`velvet` lowercase Newsreader wordmark on wide/UI surfaces; standalone Parted Curtain `V` on icons, favicons, and title cards).

## Getting started

You need one always-on machine for the brain: a Linux box, a Raspberry Pi 4/5, a NAS that runs Docker, or a Mac. You also need the TVs you want to watch on. The brain does the heavy lifting, and the TV app finds it on your network by itself.

### Install with an AI agent

Paste this into Claude Code, Codex, Nanocode, Gemini CLI, OpenCode, or Cursor on the machine that'll run the brain:

```text
Set up Velvet on this machine by following https://github.com/0xBreadguy/velvet/blob/master/skills/velvet-setup/SKILL.md
```

The [setup skill](skills/velvet-setup/SKILL.md) picks Docker or a prebuilt binary for your OS, starts the brain as a background service, walks you through provider sign-in, puts the app on your TVs, and runs an end-to-end test. Your API keys never go through the agent. Real-Debrid and Trakt use a device code you approve on their site. Everything else goes into a one-time setup page served by your own brain.

Want the agent to keep the skill around? Copy `skills/velvet-setup/` into `~/.claude/skills/` (Claude Code) or `~/.codex/skills/` (Codex). Agent CLI and MCP reference: [docs/AGENT-SETUP.md](docs/AGENT-SETUP.md).

### Docker

```bash
git clone https://github.com/0xBreadguy/velvet.git && cd velvet
mkdir -p config data                                   # create these yourself so you own them
docker compose up -d                                   # multi-arch image from ghcr.io (or builds locally)
docker compose exec velvet velvet doctor               # what's configured, what's missing, what to do next
docker compose exec velvet velvet setup-url            # open the link to add your provider keys
```

The compose file uses host networking so TVs can auto-discover the brain over mDNS. On Docker Desktop (macOS/Windows), swap that for the commented `ports:` mapping. Config lives in `./config`, the database and artwork cache in `./data`.

### Prebuilt binary

Grab the tarball for your platform from [Releases](https://github.com/0xBreadguy/velvet/releases/latest): Linux x86_64, Linux arm64 (glibc 2.36+), or macOS Apple silicon. Each one ships `velvet-brain`, the provider plugins, and `SHA256SUMS.txt`. Put `velvet-brain` on your `PATH` and the plugins somewhere stable. The [skill's install step](skills/velvet-setup/SKILL.md#1a-prebuilt-binary-linux--macos) has the exact copy-paste, checksum check included.

```bash
cfg=~/.config/velvet/velvet.toml
velvet-brain init --config "$cfg"                                         # scaffolds velvet.toml + secrets.toml (0600)
velvet-brain config set brain.plugins_dir "$HOME/.local/share/velvet/plugins" --config "$cfg"
velvet-brain config set brain.data_dir "$HOME/.local/share/velvet/data" --config "$cfg"
velvet-brain service install --config "$cfg"                              # systemd on Linux, launchd on macOS
```

### Then, by hand

Add `--config ~/.config/velvet/velvet.toml` for a binary install, or prefix with `docker compose exec velvet velvet` instead of `velvet-brain` for Docker.

```bash
velvet-brain doctor --probe          # health, provider status, next steps (never prints secrets)
velvet-brain auth realdebrid         # device-code sign-in (same for trakt)
velvet-brain setup-url               # short-lived /remote#setup link for TMDb, Premiumize, TorBox, AllDebrid, MDBList
```

- **TVs:** install [`velvet-tv.apk`](https://github.com/0xBreadguy/velvet/releases/latest/download/velvet-tv.apk). On Fire TV, the Downloader app can fetch that URL directly. Or download `velvet-tv.apk` and sideload it over ADB with `velvet-brain tv discover` and `velvet-brain tv sideload <tv-ip> --apk ./velvet-tv.apk`. Open the app and it finds the brain on its own.
- **Phone remote:** `http://<brain-lan-ip>:7420/remote` (works over Tailscale too), or open **Settings → Remote & Brain → Phone Remote & Pairing** on the TV to scan the QR code.
- **Kodi history:** `velvet-brain import redlight /path/to/watched.db --dry-run`, then drop `--dry-run`.
- **Your own Stremio addons:** `velvet-brain addon add aiostreams`, then paste the addon URL at the hidden prompt, or use the `setup-url` page. P2P/torrent mode resolves through Velvet's debrid; debrid mode plays through the brain without exposing the addon's key. [Details](docs/PLUGINS.md#custom-stremio-addons).

### Build from source (contributors)

#### 1. Configure the brain

```bash
cp velvet.example.toml velvet.toml
# Put your API keys in secrets.toml (chmod 600, gitignored) or VELVET_* env vars
```

#### 2. Build the full stack

```bash
./scripts/build-all.sh
```

Or build and test individual pieces:

```bash
# Tiered local verification (fast PR gate vs full suite with compiled plugins)
./scripts/verify.sh --tier1
./scripts/verify.sh --tier2

# Or build and test individual pieces:
# MoonBit WIT provider components (outputs plugins/dist/*.component.wasm)
./plugins/build.sh

# Rust workspace tests (fails if plugins/dist missing; set VELVET_SKIP_PLUGINS=1 to opt out)
cargo test --workspace

# Zig TV engine unit tests + headless Linux EGL / GLES 3.2 simulator
(cd client-tv/engine && zig build test && zig build && ./zig-out/bin/velvet-sim)

# Android TV / Fire TV shell unit tests (protocol, artwork, captions, boot flow)
(cd client-tv/android && ./gradlew testDebugUnitTest)
```

Building the container image yourself: `docker build -t velvet-brain .` (see the build arguments at the top of the [Dockerfile](Dockerfile)). Tagging `v*` runs [`.github/workflows/release.yml`](.github/workflows/release.yml), which publishes the binaries, the APK, and the `ghcr.io` image.

#### 3. Run the brain & sideload onto TVs

```bash
# Start the brain locally
cargo run --release -p velvet-brain -- --config velvet.toml

# Sideload the multi-ABI APK onto connected ADB TVs
BRAIN_URL="http://<brain-lan-ip>:7420" ./scripts/sideload-tv.sh
```

## Documentation

| Guide | What it covers |
| :--- | :--- |
| [Docs Index](docs/README.md) | Full map of Velvet documentation |
| [Agent Setup, CLI & MCP](docs/AGENT-SETUP.md) | `velvet-brain` setup subcommands, `velvet-brain mcp` stdio tools, `/remote#setup` & diagnostics API |
| [Architecture & API](docs/ARCHITECTURE.md) | System diagram, `:7420` HTTP/WS contract, WS tickets, P-256 Brain identity, security boundary, v2 visual tokens |
| [TV Client & Engine](docs/TV-CLIENT.md) | Zig + Clay + GLES 3.2 engine, pre-baked font atlas, shader binary cache, simulator, Android builds |
| [Android Shell & JNI Contract](client-tv/android/README.md) | Zero-GMS Kotlin/Media3 shell, JNI symbols, texture budgets, remote keys, network guards |
| [Projection Glass Subtitles](docs/SUBTITLES.md) | Native Canvas subtitle renderer, Settings appearance controls, cue normalization, OSD safe rect |
| [Phone Pairing & Web Remote](docs/REMOTE-AND-PAIRING.md) | Settings QR modal, `/remote` zero-install PWA, `#setup` & Diagnostics, optional `require_auth` pairing & WS tickets |
| [Provider Plugins](docs/PLUGINS.md) | Wasmtime 51 WIT host, 7 MoonBit plugins, capability/secret boundary, custom Stremio addons, writing new providers |
| [Goose Ranker Kernel](crates/velvet-ranker/goose/BUILD.md) | Release parser & optical scorer kernel, C emission and regeneration |
| [Watch History Import](docs/HISTORY-IMPORT.md) | `POST /api/v1/progress/batch` API, `velvet-brain import` CLI, and MCP `velvet_import_history` |
| [Deploying on Linux](docs/DEPLOY-LINUX.md) | Always-on `velvet-brain` host setup, secrets, systemd user service, TV sideloading |
| [Brand Language](docs/BRAND-LANGUAGE.md) | Unified palette, typography, materials, motion, surface playbooks, and voice |
| [Brand Identity](assets/brand/BRAND.md) | Approved Parted Curtain rules, palette split, typography, and SVG asset inventory |
| [Contributing](CONTRIBUTING.md) | Repository map, per-stack prerequisites, local tests, `velvet-sim`, and WIT plugin authoring |
| [Security Policy](SECURITY.md) | Private vulnerability reporting, trust boundaries, and deployment caveats |
| [Third-Party Notices](THIRD_PARTY_NOTICES.md) | Vendored library, Goose runtime, and bundled font attributions |

## License

MIT — see [LICENSE](LICENSE).
