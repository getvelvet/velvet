<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/velvet-wordmark-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/velvet-wordmark-light.svg">
    <img alt="Velvet" src="assets/brand/velvet-wordmark-light.svg" width="240">
  </picture>
</h1>

[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-5C1420.svg)](LICENSE)
[![Protocol & WIT: MIT](https://img.shields.io/badge/protocol%20%26%20WIT-MIT-5C1420.svg)](LICENSE-MIT)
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
- **Sandboxed Provider Plugins (`crates/velvet-plugins` + `plugins/`)** — **MoonBit** WebAssembly components run in **Wasmtime 51**. Core ships `tmdb`, `trakt`, and `anilist`. The [companion provider pack](provider-pack/README.md) adds the Wasm scrapers and debrid providers. Plugins use capability-gated HTTP where the host injects API keys only on allowlisted domains and redacts echoes. Bring your own Stremio addons too (AIOStreams, self-hosted Comet, MediaFusion, your own Torrentio): a host-side client scrapes them next to the plugins, so their secret URLs never enter a plugin. See [Custom Stremio addons](docs/PLUGINS.md#custom-stremio-addons).
- **TV Clients (`client-tv/engine` + `client-tv/android` + `client-tv/webos`)** — Modular **Zig + Clay + OpenGL ES 3.2** cinema UI (`core/`, `ui/`, `render/`, `platform/`) wrapped in a zero-GMS Kotlin + **Media3 (`ExoPlayer`)** shell (`armeabi-v7a` + `arm64-v8a`) with zero-copy `SurfaceView` playback and native **Projection Glass** subtitles. The same Zig core also compiles to `wasm32` for the **LG webOS** preview client (`client-tv/webos/`), with full Multi-OS TV scaling documented in [docs/MULTI-OS-CLIENTS.md](docs/MULTI-OS-CLIENTS.md).
- **Phone Pairing, Web Remote & Watch Here (`web-remote/`)** — Pure-Zig QR modal and 6-digit code in TV Settings, paired with a self-hosted, zero-install mobile PWA served directly from the brain at `/remote` (device switching, live Now Playing + scrub, D-pad, phone-keyboard search, send-to-TV, `/remote#setup` wizard, live Diagnostics sheet, and **Watch Here** on your phone or laptop with video stream-copy, Night Mix audio, and windowed embedded MKV subtitles).
- **Brand Identity (`assets/brand/` + `docs/BRAND-LANGUAGE.md`)** — **Parted Curtain** identity system (`velvet` lowercase Newsreader wordmark on wide/UI surfaces; standalone Parted Curtain `V` on icons, favicons, and title cards).

## Compatibility, scope & roadmap

Velvet is deliberately narrow. Here's what it runs on, what it does and doesn't do today, and what's next.

### TV hardware

- **Android TV, Google TV or Fire TV on Android 9 or newer** (`minSdk 28`), with a GPU that does OpenGL ES 3.0 or newer (3.0 is the floor; 3.2 isn't required). On Fire TV that means Fire OS 7 or later. Fire TVs on Amazon's Linux-based Vega OS don't run Android apps at all.
- **Tuned presets** cover the Insignia Fire TV (`AFTDCT31`) and Chromecast with Google TV 4K (`sabrina`). Any other box that meets the floor gets a generic profile: codecs probed from its decoders, HDR10 from the display, stereo PCM audio, and the highest resolution Android reports for the attached display, with a bitrate cap to match (65 Mbps at 4K, 40 at 1080p, 25 below). If Android reports no usable mode it falls back to 1080p at 40 Mbps. You can change any of it per TV with the brain's [device profile API](docs/AGENT-SETUP.md#discovery-and-diagnostics) ([how the probe works](client-tv/android/README.md#device-profiles)).
- **"Chromecast" means Chromecast with Google TV**, the one that comes with a remote. Classic Cast-only dongles don't run Android apps, so there's nothing to install.
- **LG webOS (Preview):** webOS 6+ TVs can sideload `client-tv/webos` (`scripts/sideload-webos.sh --tv <tv-ip>`), which runs the same Zig engine core compiled to WebAssembly (`wasm32`) inside a retained-DOM cinema shell with native `<video>` hardware decode, Magic Remote + D-pad parity, and windowed MKV/external subtitles.
- **Too old:** Android 8 and earlier won't install the APK. A GPU without GLES 3.0 can't run the UI even if the APK installs, and that includes the Mali-450 in the 2018 Mi TV 4A.

### What Velvet is (and isn't)

- **Debrid streaming + optional local library folders.** Streams come from installed [scraper plugins](provider-pack/README.md), [your own Stremio addons](docs/PLUGINS.md#custom-stremio-addons) (AIOStreams, MediaFusion, a self-hosted Comet or Torrentio, including one on your LAN), and optional local video folders mounted on a Linux brain host (`[library]` in `velvet.toml`). Torrent results resolve through Velvet's Real-Debrid, Premiumize, or TorBox plugin. The Phone Remote takes API keys on the setup page, and Real-Debrid also supports device-code sign-in. Debrid-mode addons play through the account configured in the addon, including AllDebrid.
- **Zero video transcoding.** TVs direct-play from Debrid CDNs (or your brain's local library) with video untouched. When you use **Watch Here** on a phone or laptop, the brain remuxes or relays with `-c:v copy` (never re-encoding video) and can mix audio to stereo AAC or Night Mix when a browser can't decode surround tracks. Still no Plex, Jellyfin, Radarr, Sonarr, or Usenet integration.
- **Native anime & opt-in wrestling.** AniList-backed anime browsing with sub/dub preference, absolute-episode remapping, and Japanese/Signs & Songs subtitle matching; optional wrestling shelf when enabled in settings.
- **Talks to third parties on your behalf:** TMDb, AniList, and Trakt for metadata, the scrapers and addons you enable, your debrid service, and OpenSubtitles for online subtitles (title IDs, episode numbers, and release file names, never your keys).

### Playback & audio

- **Video** goes from the debrid CDN straight into the box's `MediaCodec` decoder and onto a `SurfaceView`, with no transcoding and no trip through the UI's GL layer. 4K HEVC, AV1, HDR10 and single-layer Dolby Vision (Profiles 5 and 8) take that path when the box's decoder supports them, and the ranker pushes down releases a TV can't decode.
- **Dolby Vision Profile 7 / FEL:** the ranker reads DV profile tags from release names (P5, P7, P8, FEL, MEL, Hybrid), and treats an untagged DV remux as likely P7. Android TV decoders generally don't rebuild P7's full enhancement layer, so on Android a P7 or FEL release only gets partial credit when it also carries HDR10, and the incompatible-video penalty when it doesn't. P8 and HDR10 releases normally win. If a P7 file is still picked and fails, autoplay tries the next ranked source, up to four; a source you picked by hand just shows the error. A client that can decode FEL can say so with `supports_dv_fel` (also settable per TV through the device profile API); none of today's clients can (see the [roadmap](#roadmap)).
- **Subtitles:** text formats and bitmap tracks (`PGS`, `VobSub`, `DVB`), drawn by Velvet's own [Projection Glass](docs/SUBTITLES.md) renderer. When a stream has no subtitle track in your language, the TV fetches one from OpenSubtitles through the brain, and you can search online any time from the playback **Subtitles** rail. Source ranking also pushes down releases tagged only for another language.
- **Series & anime:** an episode tray during playback, an Up Next card over the end credits, and an optional 8-second auto-play countdown when an episode ends (**Settings → Playback & Audio → Auto-play next episode**). Anime that TMDb numbers differently from Cinemeta (one long season vs split cours) is remapped before scraping and subtitle search.
- **Audio passthrough:** each TV uses an optical S/PDIF, HDMI eARC or stereo PCM profile, set in the TV's Settings or over ADB. Optical puts AC-3, DTS and PCM first, since S/PDIF carries those untouched. HDMI eARC prefers TrueHD and DTS-HD MA, but Media3 only picks formats the box says it can output, so lossless bitstreaming comes down to the box's audio driver (its Android audio HAL). One gotcha: the phone remote's audio switch only changes how the brain ranks sources, and once set, it wins over the TV's own setting for ranking.

Unit tests cover the wire format and boot path, not real playback. Decode, HDR switching, and optical and eARC passthrough still need checking on real TVs; see [what still needs hardware](client-tv/android/README.md#what-still-needs-hardware).

### Docker networking (Synology, macOS, Windows)

TVs find the brain over mDNS, which only works when the brain's multicast reaches your LAN. (Guest Wi-Fi, AP isolation and VLAN splits block it too.) And running the brain on a NAS doesn't turn it into a media server: it still streams from Debrid only.

- **Linux Docker:** the compose file uses `network_mode: host`, so discovery just works. That includes a NAS like Synology, as long as the container keeps host networking in Container Manager.
- **Docker Desktop (macOS/Windows), or a NAS container on a bridge network with published ports:** multicast doesn't get out, so TVs won't find the brain on their own. On an Apple silicon Mac, the prebuilt binary avoids this. Otherwise, switch to the commented `ports:` mapping, set `VELVET_LAN_URL` (say, `http://<brain-lan-ip>:7420`), and point each TV at the brain once over ADB:

  ```bash
  velvet-brain tv sideload <tv-ip> --apk ./velvet-tv.apk --brain-url http://<brain-lan-ip>:7420
  ```

  Run that where you have both `adb` and the `velvet-brain` binary (Linux, or an Apple silicon Mac); the Docker image has no `adb`. On Windows, send the [provisioning broadcast](client-tv/android/README.md#provisioning) with plain `adb` instead.

### Roadmap

What's next, with no dates attached:

- **Real-TV testing** of decode, HDR switching and optical/eARC passthrough on the Insignia Fire TV, Chromecast with Google TV, and LG webOS hardware, plus the newer playback surfaces (online & embedded subtitles, episode tray, Up Next) on real remotes.
- **Thin clients beyond Android & LG webOS.** The brain doesn't care what draws the UI, and the Zig core now compiles cleanly to both native GLES and `wasm32` ([docs/MULTI-OS-CLIENTS.md](docs/MULTI-OS-CLIENTS.md)). Samsung Tizen 5.5+ can share the webOS Wasm shell; Apple tvOS (C-ABI XCFramework) and a CoreELEC/mpv client (the likely route to DV Profile 7 FEL, advertising `supports_dv_fel`) remain on the roadmap.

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

Grab the tarball for your platform from [Releases](https://github.com/0xBreadguy/velvet/releases/latest): Linux x86_64, Linux arm64 (glibc 2.36+), or macOS Apple silicon. Each one ships `velvet-brain`, the three core plugins, and `SHA256SUMS.txt`. For Wasm scraper and debrid plugins, run `velvet-brain plugin install velvet-provider-pack.tar.gz`. [Provider pack build instructions](provider-pack/README.md). Put `velvet-brain` on your `PATH` and the plugins somewhere stable. The [skill's install step](skills/velvet-setup/SKILL.md#1a-prebuilt-binary-linux--macos) has the exact copy-paste, checksum check included.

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

Set up TorBox for cached torrent streaming in the Phone Remote at `/remote#setup`.
Velvet tries TorBox first away from home and can try another provider when a source
fails. It only adds torrents to TorBox when they’re already cached. To override a provider's IP policy, set
`ip_policy = "single_ip"`, `"multi_ip"`, or `"conservative"` under
`[debrid.<provider-id>]` in `velvet.toml`.


#### 2. Build the full stack

```bash
./scripts/build-all.sh
```

Or build and test individual pieces:

```bash
# Tiered local verification (fast PR gate vs full suite with compiled plugins)
./scripts/verify.sh --tier1
./scripts/verify.sh --tier2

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
| [Contributing](CONTRIBUTING.md) | What to send (and what needs a Discussion first), PR evidence rules, repository map, per-stack prerequisites, local tests, `velvet-sim`, and WIT plugin authoring |
| [Contributor License Agreement](CLA.md) | One-time plain-English CLA for external PRs, including the AI/agent-assisted code clause |
| [Trademark and Brand Policy](TRADEMARK.md) | What the code licenses don't cover, what's reserved, and what public forks must change |
| [Security Policy](SECURITY.md) | Private vulnerability reporting, trust boundaries, and deployment caveats |
| [Third-Party Notices](THIRD_PARTY_NOTICES.md) | Vendored library, Goose runtime, and bundled font attributions |

## License & brand

- **Apps and core engine: [`AGPL-3.0-only`](LICENSE).** That covers the brain and the other workspace crates, the provider plugins, the TV engine, the Android shell, and the Web Remote. If you modify Velvet and let other people use it over a network, the AGPL requires you to offer them your source.
- **Protocol and plugin ABI: [MIT](LICENSE-MIT).** [`crates/velvet-proto`](crates/velvet-proto/LICENSE) and [`wit/`](wit/LICENSE) are MIT-licensed, so independent clients and plugins can implement them under any license.
- **Brand: not open source.** The Velvet name, the Parted Curtain marks, and everything in [`assets/brand/`](assets/brand/BRAND.md) are excluded from both licenses. Forks are welcome; public ones need their own name and icons and must say they're unofficial. See [TRADEMARK.md](TRADEMARK.md).
- **Contributing:** read [CONTRIBUTING.md](CONTRIBUTING.md) first. External PRs need a one-time 1-click sign of the [CLA](CLA.md). You keep your copyright.

Third-party components and their licenses are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
