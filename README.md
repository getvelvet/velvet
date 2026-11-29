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
[![Ranker: Goose](https://img.shields.io/badge/ranker-Goose-E89B4F.svg)](crates/velvet-ranker)
[![Plugins: MoonBit WIT](https://img.shields.io/badge/plugins-MoonBit%20WIT-6C5CE7.svg)](wit/velvet-provider.wit)
[![TV Client: Zig + Clay + GLES 3.2](https://img.shields.io/badge/tv%20client-Zig%20%7C%20Clay%20%7C%20GLES%203.2-F7A41D.svg)](client-tv/engine)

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

You need one always-on machine for the brain: a Linux box, a Raspberry Pi 4/5, a NAS that runs Docker, or a Mac. You also need the TVs you want to watch on. The brain does the heavy lifting, and the TV app finds it on your network by itself.

### Install with an AI agent

Paste this into Claude Code, Codex, Nanocode, Gemini CLI, OpenCode, or Cursor on the machine that'll run the brain:

```text
Set up Velvet on this machine by following https://github.com/0xBreadguy/velvet/blob/master/skills/velvet-setup/SKILL.md
```

The [setup skill](skills/velvet-setup/SKILL.md) picks Docker or a prebuilt binary for your OS, starts the brain as a background service, walks you through provider sign-in, puts the app on your TVs, and runs an end-to-end test. Your API keys never go through the agent. Real-Debrid and Trakt use a device code you approve on their site. Everything else goes into a one-time setup page served by your own brain.

Want the agent to keep the skill around? Copy `skills/velvet-setup/` into `~/.claude/skills/` (Claude Code) or `~/.codex/skills/` (Codex). Agent and MCP reference: [docs/AGENT-SETUP.md](docs/AGENT-SETUP.md).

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
velvet-brain init --config $cfg                                      # scaffolds velvet.toml + secrets.toml (0600)
velvet-brain config set brain.plugins_dir "$HOME/.local/share/velvet/plugins" --config $cfg
velvet-brain service install --config $cfg                           # systemd on Linux, launchd on macOS
```

### Then, by hand

Add `--config ~/.config/velvet/velvet.toml` for a binary install, or prefix with `docker compose exec velvet velvet` instead of `velvet-brain` for Docker.

```bash
velvet-brain doctor --probe          # health, provider status, next steps (never prints secrets)
velvet-brain auth realdebrid         # device-code sign-in (same for trakt)
velvet-brain setup-url               # one-time /remote#setup link for TMDb, Premiumize, TorBox, AllDebrid, MDBList
```

- **TVs:** install [`velvet-tv.apk`](https://github.com/0xBreadguy/velvet/releases/latest/download/velvet-tv.apk). On Fire TV, the Downloader app can fetch that URL directly. Or let the brain sideload it over ADB with `velvet-brain tv discover` and `velvet-brain tv sideload <tv-ip>`. Open the app and it finds the brain on its own.
- **Phone remote:** `http://<brain-lan-ip>:7420/remote` (works over Tailscale too).
- **Kodi history:** `velvet-brain import redlight /path/to/watched.db --dry-run`, then drop `--dry-run`.

### Build from source (contributors)

#### 1. Copy example config

```bash
cp velvet.example.toml velvet.toml
# Put your API keys in secrets.toml (chmod 600, gitignored) or VELVET_* env vars
```

#### 2. Build the whole stack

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

Building the image yourself: `docker build -t velvet-brain .` (see the build arguments at the top of the [Dockerfile](Dockerfile)). Tagging `v*` runs [`.github/workflows/release.yml`](.github/workflows/release.yml), which publishes the binaries, the APK, and the `ghcr.io` image.

#### 3. Deploy the brain & sideload onto TVs

- Agent setup, CLI, MCP & API reference: [docs/AGENT-SETUP.md](docs/AGENT-SETUP.md)
- Always-on Linux host guide: [docs/DEPLOY-LINUX.md](docs/DEPLOY-LINUX.md)
- System design & headless protocol: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- Brand identity & surface marks: [assets/brand/BRAND.md](assets/brand/BRAND.md)
- Sideload multi-ABI APK via ADB:

```bash
BRAIN_URL="http://<brain-lan-ip>:7420" ./scripts/sideload-tv.sh
```

## License

MIT — see [LICENSE](LICENSE).
