<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/velvet-lockup-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/velvet-lockup-light.svg">
    <img alt="Velvet" src="assets/brand/velvet-lockup-light.svg" width="260">
  </picture>
</h1>

[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-5C1420.svg)](LICENSE)
[![Protocol & WIT: MIT](https://img.shields.io/badge/protocol%20%26%20WIT-MIT-5C1420.svg)](docs/legal/LICENSE-MIT)
[![Status: V1 Preview](https://img.shields.io/badge/status-V1%20Preview-1C1917.svg)](https://getvelvet.tv)

[**getvelvet.tv**](https://getvelvet.tv) · [Install](#getting-started) · [Screens](#real-screens) · [Phone Remote](#phone-remote--watch-here) · [Coming from another app](docs/FOR-YOUR-SETUP.md) · [Architecture](#architecture-at-a-glance) · [Docs](#documentation)

## Pick a movie. Press OK.

Velvet is a free, open-source home cinema you run on a computer you already own. It puts everything you watch on one fast wall, picks the copy that actually plays cleanly on your TV and soundbar, and follows you to your phone or laptop when you head to bed — with no Velvet account, no subscription, and no video transcoding.

![Velvet TV Movies wall with Dune: Part Two selected](docs/images/browse.webp)

- **Instant on every TV — even low-RAM sticks** — One always-on home brain keeps catalogs and artwork warm so your living-room TV stays smooth at 60 fps without doing heavy lifting.
- **Right copy on the first press** — Checks every source against each TV's real video decoders and sound path (optical soundbar, HDMI eARC, or TV speakers) so 4K HDR and Dolby Vision play straight through your TV's hardware decoder.
- **Take the movie to bed, zero app to install** — Open `/remote` in Safari or Chrome for the pressed-wool **Velvet Pad** and D-pad, phone-keyboard search, **Watch Here** bedside playback with **Night mix** audio and a **Sleep** timer, and 5 adaptive **Swatch Book** dyes.
- **Keep the setup you already use** — Bring your own Stremio addons (including AIOStreams for Usenet), optional [scraper and debrid plugins](https://github.com/getvelvet/provider-pack), local folders, or an existing Jellyfin, Plex, or WebDAV library. Built-in **household profiles** (with optional PIN locks and kid-safe limits), **Release Radar**, living-room subtitles, and first-class anime.
- **Private by default, free forever** — One-line installers for Linux, macOS, Windows, Docker, or a guided AI-agent setup skill that never sees your keys. `AGPL-3.0-only` core with an `MIT` wire protocol and plugin ABI.

| Surface | Supported |
| :--- | :--- |
| **TVs** | Android TV 7.1+ · Google TV · Fire TV (Fire OS 6+) · LG webOS 6+ *(Preview)* |
| **Phones & Laptops** | Zero-install browser remote & bedside player (Safari / Chrome at `/remote`) |
| **Home Brain** | Linux (`x86_64` / `arm64`) · macOS (Apple silicon / Intel) · Windows 10/11 · Docker |

*Coming from Stremio, debrid, Jellyfin, Plex, Kodi, or your own files? See [What Velvet means for your setup](docs/FOR-YOUR-SETUP.md). On an untested TV, NAS, or OS? [Profile your setup](#profile-an-unsupported-setup-or-tv) with the read-only `velvet-profile` skill.*

## Getting started

Install Velvet once on a computer that stays on (Linux, Raspberry Pi 4/5, NAS, macOS, or Windows 10/11), then open it on your TV or phone. Screens on your Wi-Fi find the brain automatically.

### Mac, Windows & Linux

Install with SHA-256 checksum verification via the hosted scripts (or download directly from [Releases](https://github.com/getvelvet/velvet/releases/latest)):

```bash
# Linux & macOS
curl -fsSL https://getvelvet.tv/install.sh | bash
```

```powershell
# Windows 10/11 (PowerShell)
irm https://getvelvet.tv/install.ps1 | iex
```

Then run the interactive setup command the installer prints (scaffolds config, installs the background service, and prints your setup link and QR code):

```bash
velvet-brain setup
```

<details>
<summary>Step-by-step manual setup (and optional scraper/debrid plugins)</summary>

```bash
cfg=~/.config/velvet/velvet.toml                                          # default on Windows: %APPDATA%\Velvet\velvet.toml
velvet-brain init --config "$cfg"                                         # scaffolds velvet.toml + private secrets.toml
velvet-brain config set brain.plugins_dir "$HOME/.local/share/velvet/plugins" --config "$cfg"
velvet-brain config set brain.data_dir "$HOME/.local/share/velvet/data" --config "$cfg"
velvet-brain service install --config "$cfg"                              # systemd on Linux, launchd on macOS, Task Scheduler on Windows
```

Each release bundles `velvet-brain` (plus windowless `velvet-brainw.exe` on Windows), the three core metadata plugins (`tmdb`, `trakt`, `anilist`), `velvet.example.toml`, and `SHA256SUMS.txt`. To add the optional Wasm scraper and debrid plugins after setup:

```bash
velvet-brain plugin install https://github.com/getvelvet/provider-pack/releases/latest/download/velvet-provider-pack.tar.gz
```

See [`getvelvet/provider-pack`](https://github.com/getvelvet/provider-pack) for details.

</details>

### With an AI agent

Paste this into Claude Code, Codex, Gemini CLI, OpenCode, or Cursor on the brain host:

```text
Set up Velvet on this machine by following https://getvelvet.tv/SKILL.md
```

Or install the skill directly: `npx skills add getvelvet/velvet --skill velvet-setup -y`.

The [setup skill](skills/velvet-setup/SKILL.md) inspects your host first, asks a short set of setup questions, installs the background service, sideloads the TV app, and verifies playback. Your API keys never pass through the agent — Real-Debrid and Trakt use device-code sign-in, and everything else goes into a short-lived setup page served by your own brain. See [docs/AGENT-SETUP.md](docs/AGENT-SETUP.md) for the full CLI and MCP reference.

### Docker (Linux & NAS)

[Run the published image directly or install on Unraid or TrueNAS SCALE](docs/DEPLOY-NAS.md). For Docker Compose with a local checkout, run the following commands.

```bash
git clone --depth 1 https://github.com/getvelvet/velvet.git && cd velvet
mkdir -p config data                                                 # create these yourself so you own them
VELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d         # pulls multi-arch ghcr.io image
docker compose exec velvet velvet doctor                             # what's configured, what's missing, what's next
docker compose exec velvet velvet setup-url                          # open the link to add provider keys
```

Config lives in `./config`; the database, artwork cache, and plugins live in `./data`. On macOS and Windows, prefer the native installer above (see [Docker networking](#docker-networking-synology-macos-windows)).

### Connect your TVs, phones & sources

For Docker, replace `velvet-brain` with `docker exec -it velvet-brain velvet-brain` or, from the Compose directory, `docker compose exec velvet velvet`.

```bash
velvet-brain doctor --probe          # health, provider status, next steps (never prints secrets)
velvet-brain auth realdebrid         # device-code sign-in (same for trakt)
velvet-brain setup-url               # short-lived /remote#setup link for public HTTPS keys & addons
```

- **TVs:** On Fire TV, enter Downloader code `354 5682` (or fetch [`velvet-tv.apk`](https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk)). On Android TV / Google TV, install `velvet-tv.apk` or sideload over ADB with `velvet-brain tv discover` and `velvet-brain tv sideload <tv-ip> --apk ./velvet-tv.apk`. On LG webOS 6+ *(preview)*, grab [`velvet-webos.ipk`](https://github.com/getvelvet/velvet/releases/latest/download/velvet-webos.ipk) and install over Developer Mode or rooted SSH ([webOS guide](client-tv/webos/README.md)). Samsung TVs from 2020 on *(beta)* need a package you sign with your own Samsung certificate ([Tizen guide](client-tv/tizen/README.md)).
- **Phone remote:** Open `http://<brain-lan-ip>:7420/remote`, or scan the QR code under **Settings → Remote & Brain → Phone Remote & pairing** on the TV.
- **Away from home:** With Tailscale on your brain host and phone or laptop, open `http://<tailscale-address>:7420/remote` ([getvelvet.tv/away](https://getvelvet.tv/away)). Never port-forward `7420`.
- **Existing libraries & addons:** Public HTTPS servers and Stremio addons can be added on your `/remote#setup` page. Servers or self-hosted addons on your **private LAN or Tailscale** require running the host CLI with `--allow-private-network` (`velvet-brain adapter add … --allow-private-network` for Jellyfin/Plex/WebDAV, or `velvet-brain addon add … --allow-private-network` for LAN Stremio addons; see [docs/AGENT-SETUP.md](docs/AGENT-SETUP.md) and [docs/FOR-YOUR-SETUP.md](docs/FOR-YOUR-SETUP.md)).
- **Kodi history:** `velvet-brain import redlight /path/to/watched.db --dry-run`, then drop `--dry-run`.

*Building from source or contributing? See [CONTRIBUTING.md](.github/CONTRIBUTING.md) for prerequisites, per-stack build/test commands, `velvet-sim`, and `./scripts/verify.sh`.*

## Real screens

Real captures of Velvet running on the current build — nothing mocked up.

| Hardware-matched source picker | Details & inline trailer |
| :---: | :---: |
| ![Optical-aware source picker modal](docs/images/source-picker.webp) | ![Title detail view with inline trailer](docs/images/detail-trailer.webp) |
| **60 fps transparent playback OSD** | **Projection Glass subtitles (4 styles + live preview)** |
| ![Transparent playback OSD over video](docs/images/playback-osd.webp) | ![Subtitles settings with Minimal, Glass, Cinema, and High Contrast styles](docs/images/settings-subtitles.webp) |

## Phone Remote & Watch Here

Typing a title on a TV D-pad is miserable, and sometimes you want to take the rest of a movie to bed. Velvet serves a zero-install mobile and laptop web app from `/remote` — open it in Safari or Chrome (or Add to Home Screen as a PWA) and scan the QR code on your TV.

- **Pressed-wool Velvet Pad, D-pad & live transport:** Switch between the tactile **Velvet Pad** touchpad and a circular **D-pad**, with live Now Playing, `Ends at` time, scrub slider, `−15s`/`+15s` skips, and one-tap **Audio** and **Subs** cycling.
- **Browse, phone-keyboard search & The Throw:** Browse your rails, Tonight's time lenses (`Ends Before 11 PM`, `Under 95 Minutes`), and director/studio connections without interrupting the TV — or paste/share any IMDb, TMDb, AniList, MyAnimeList, or Letterboxd link straight to the living room.
- **Watch Here (bedside & laptop player):** Tap **Watch Here** to pick up right where the TV left off; the TV pauses only once the first frame lands on your phone or laptop. Video is never re-encoded (`-c:v copy` remux when `ffmpeg` is installed on the brain host, or direct play), embedded MKV and online subtitles work out of the box, **Night mix** softens explosions and lifts voices, and the **Sleep** timer (`15m · 30m · 45m · End`) pauses without marking a title watched (**Doze Rewind** jumps back to where you set it). Hand back anytime with **Send to the TV** or open externally in **Infuse / VLC / IINA**.
- **Household profiles & Release Radar:** Give viewers separate watch history, optional PIN locks, maturity ceilings, and library scoping. Turn on **Release Radar** for an upcoming movie or season; confirmed matches for your TV graduate straight into **Saved** ([details](docs/PROFILES-AND-RADAR.md)).

**The couch, not the curtain — the 5-dye adaptive Swatch Book:** Whatever you're watching subtly dyes the phone remote from five OKLCH-balanced velvets, settling back to **Velvet Oxblood** when idle.

| Velvet Oxblood *(idle / lead)* | Warm Ochre | Deep Teal | Bottle Green | Terracotta Rust |
| :---: | :---: | :---: | :---: | :---: |
| <img src="docs/images/remote-oxblood.webp" width="150" alt="Velvet Phone Remote in Velvet Oxblood showing In the Mood for Love above the pressed-wool Velvet Pad"> | <img src="docs/images/remote-ochre.webp" width="150" alt="Velvet Phone Remote in Warm Ochre showing Dune: Part Two above the pressed-wool Velvet Pad"> | <img src="docs/images/remote-teal.webp" width="150" alt="Velvet Phone Remote in Deep Teal showing Arrival above the pressed-wool Velvet Pad"> | <img src="docs/images/remote-bottle.webp" width="150" alt="Velvet Phone Remote in Bottle Green showing The Matrix above the pressed-wool Velvet Pad"> | <img src="docs/images/remote-rust.webp" width="150" alt="Velvet Phone Remote in Terracotta Rust showing Fantastic Mr. Fox above the pressed-wool Velvet Pad"> |

| TV Settings QR & 6-digit pair code | Phone Pairing sheet on `/remote` |
| :---: | :---: |
| <img src="docs/images/pairing-modal.webp" width="540" alt="Phone pairing modal on TV with pure-Zig QR code, 6-digit pair code, and LAN/Tailscale URLs"> | <img src="docs/images/web-remote-pairing.webp" width="160" alt="Velvet Web Remote Phone Pairing sheet showing LAN status, QR code, and Away from home options"> |

See [docs/REMOTE-AND-PAIRING.md](docs/REMOTE-AND-PAIRING.md) and [docs/HANDOFF.md](docs/HANDOFF.md) for the full remote, pairing, and Watch Here architecture.

## Architecture at a glance

- **Headless Brain (`crates/velvet-brain`)** — Rust control plane speaking versioned [`velvet-proto`](crates/velvet-proto/src/lib.rs) over HTTP and WebSocket on `:7420` (LAN or Tailscale), decoupled from every UI.
- **Database (`crates/velvet-db`)** — Embedded async **Turso DB** (`turso` 0.8) for watch history, household profiles, Release Radar, warm catalogs, artwork palettes, pairing tokens, and device profiles.
- **Stream Parser & Optical Ranker (`crates/velvet-ranker`)** — Written in **Goose** (`aardappel/goose`), compiled to zero-allocation C, and linked into Rust via `cc`. Scores candidates against each TV's hardware (Dolby Vision profiles, HDR10, AV1, HEVC, optical S/PDIF vs HDMI eARC) alongside 64 KiB container preflight probes ([docs/BYTE-TRUTH.md](docs/BYTE-TRUTH.md)).
- **Sandboxed Provider Plugins (`crates/velvet-plugins` + `plugins/`)** — **MoonBit** WebAssembly components running in **Wasmtime 51**. Core ships `tmdb`, `trakt`, and `anilist`; the [companion provider pack](https://github.com/getvelvet/provider-pack) adds 8 Wasm scraper and debrid plugins. Plugins use capability-gated HTTP where the host injects API keys only on allowlisted domains and redacts echoes; Stremio addons run host-side so secret URLs never enter Wasm guest memory ([docs/PLUGINS.md](docs/PLUGINS.md)).
- **TV Clients (`client-tv/engine` + `client-tv/android` + `client-tv/web-shell`)** — Modular **Zig + Clay + GLES 3.0** cinema UI wrapped in a zero-GMS Kotlin + **Media3 (`ExoPlayer`)** shell (`armeabi-v7a` + `arm64-v8a`) with zero-copy `SurfaceView` playback, pre-sized `VET2`/`ETC2` artwork, and native **Projection Glass** subtitles. The same Zig core also compiles to `wasm32` for the **LG webOS** preview and **Samsung Tizen** beta clients ([docs/MULTI-OS-CLIENTS.md](docs/MULTI-OS-CLIENTS.md)).
- **Phone Remote, Watch Here & MCP (`web-remote/` + `crates/velvet-mcp`)** — Zero-bundler PWA with WebGL2 Pressed-Merino felt, sub-GOP streaming fMP4 (`MediaSource` / iOS `ManagedMediaSource`) with HLS fallback, and a safe MCP server (`velvet-brain mcp`, stdio and opt-in Streamable HTTP).
- **Brand Identity (`assets/brand/` + `docs/BRAND-LANGUAGE.md`)** — **Nap × Oxblood** (v3) visual system (**Notched Swatch** mark + lowercase `Fraunces` Soft SemiBold `velvet` wordmark, 5-dye Swatch Book led by Velvet Oxblood `#5C1420`, Quiet Champagne `#E9DABB` lamplight highlights, `Plus Jakarta Sans` UI copy, and `JetBrains Mono` telemetry).

## Compatibility, scope & roadmap

Velvet is deliberately narrow. Here is what it runs on, what it does and doesn't do today, and what's next.

### TV hardware

- **Android TV 7.1+, Google TV, or Fire OS 6+** (`minSdk 25`) with OpenGL ES 3.0+. Hardware tests cover Android 9+ and Fire OS 7+. The community confirmed Velvet works on the Fire OS 6 Stick (`AFTMM`), with full hardware testing still pending. Amazon's Vega OS doesn't run Android apps.
- **Tuned presets + automatic probe:** Insignia Fire TV (`AFTDCT31`) and Chromecast with Google TV 4K (`sabrina`) ship tuned presets. Other devices probe decoders, HDR10, physical display resolution, and lossless HDMI eARC passthrough automatically (override any TV in Settings or via the [device profile API](docs/AGENT-SETUP.md#discovery-and-diagnostics); see [how the probe works](client-tv/android/README.md#device-profiles)).
- **"Chromecast" means Chromecast with Google TV** (the model with a remote). Classic Cast-only dongles don't run Android apps.
- **LG webOS (Preview):** webOS 6+ TVs can sideload [`velvet-webos.ipk`](https://github.com/getvelvet/velvet/releases/latest/download/velvet-webos.ipk), running the same Zig core as `wasm32` inside a retained-DOM cinema shell with native `<video>` hardware decode and Magic Remote + D-pad parity.
- **Samsung Tizen (Beta):** Tizen 5.5+ TVs (2020 and newer) run the same shell on Samsung's AVPlay. It hasn't been confirmed on a physical TV yet, and you have to [sign it with your own Samsung certificate](client-tv/tizen/README.md).

### What Velvet is (and isn't)

- **Bring your own sources.** Streams come from optional [scraper/debrid plugins](https://github.com/getvelvet/provider-pack), [your own Stremio addons](docs/PLUGINS.md#custom-stremio-addons) (AIOStreams, MediaFusion, Comet, Torrentio), local video folders (`[[local_libraries]]` in `velvet.toml`), and existing Jellyfin, Plex, or WebDAV servers. Torrent results resolve through Real-Debrid, Premiumize, or TorBox (cached torrents only; configurable per-provider IP policy under `[debrid.<provider-id>]`).
- **[Usenet through AIOStreams](docs/for-users/AIOSTREAMS.md).** Keep your indexer and news server in AIOStreams and choose its **AIOStreams** service to stream through the brain. Velvet doesn't open NZB files itself.
- **Zero video transcoding.** TVs play the original video straight from provider links, the brain, or local folders. **Watch Here** remuxes or relays with `-c:v copy` (requires `ffmpeg` on the brain host for MKV remuxing and stereo/Night mix audio downmix). Velvet doesn't manage downloads with Radarr or Sonarr.
- **Native anime & opt-in wrestling.** AniList-backed anime browsing with sub/dub preference, cour-aware episode remapping, and Japanese / Signs & Songs subtitle matching; optional wrestling shelf in Settings.
- **Third-party requests on your behalf:** TMDb, AniList, and Trakt for metadata, the scrapers/addons you enable, your debrid service, and OpenSubtitles for online subtitles (title IDs, episode numbers, and release filenames — never your keys).

### Playback & audio

- **Video:** Direct from CDN to `MediaCodec` and `SurfaceView` without touching GL. 4K HEVC, AV1, HDR10, and single-layer Dolby Vision (Profiles 5 & 8) play natively when supported; DV Profile 7 / FEL releases are ranked below P8/HDR10 unless the client advertises `supports_dv_fel`, with automatic fallback across ranked candidates.
- **Subtitles:** Text and bitmap tracks (`PGS`, `VobSub`, `DVB`) rendered by Velvet's [Projection Glass](docs/SUBTITLES.md) renderer, with automatic OpenSubtitles fallback and on-demand search from the playback **Subtitles** rail.
- **Series & anime:** In-playback episode tray, Up Next card over credits, optional 8-second auto-play countdown (**Settings → Playback → Auto-play next episode**), and TMDb ↔ Cinemeta/AniList episode remapping.
- **Audio passthrough:** Per-TV `optical_spdif`, `hdmi_earc`, or `stereo_pcm` profile (auto-detecting lossless HDMI eARC passthrough on supported Android TV / Google TV devices when set to `auto`, and overridable in TV Settings or via ADB).

Unit tests cover the wire format and boot path, not real hardware playback — see [hardware verification](docs/HARDWARE-VERIFICATION.md) and [what still needs hardware](client-tv/android/README.md#what-still-needs-hardware).

### Docker networking (Synology, macOS, Windows)

TVs discover the brain over mDNS, which requires LAN multicast (guest Wi-Fi, AP isolation, and VLAN splits block it).

- **Linux Docker (including NAS):** `docker-compose.yml` uses `network_mode: host`, so mDNS discovery works out of the box (keep host networking enabled in Synology Container Manager).
- **Docker Desktop (macOS/Windows) or bridge networking:** Multicast won't leave the VM, so prefer the native prebuilt binary. If you run Docker Desktop anyway, switch to the commented `ports:` mapping in `docker-compose.yml`, set `VELVET_LAN_URL`, and point each TV at the brain once over ADB (`velvet-brain tv sideload <tv-ip> --apk ./velvet-tv.apk --brain-url http://<brain-lan-ip>:7420`).

### Profile an unsupported setup or TV

Don't see your OS, NAS (Synology, TrueNAS, Unraid, Proxmox), TV box, or audio chain listed above — or hitting a codec/audio quirk on an untested device? Run the read-only [**`velvet-profile`**](skills/velvet-profile/SKILL.md) skill with your coding agent to generate a redacted hardware dossier (`velvet-profile-v1`):

```text
Profile my Velvet setup by following https://getvelvet.tv/PROFILE.md
```

Or install it directly: `npx skills add getvelvet/velvet --skill velvet-profile -y`. It never touches `secrets.toml`, `admin.token`, API keys, or addon URLs, scrubs personal paths/IPs/serials, and shows you the exact dossier before you paste it into the [**Unsupported setup**](https://github.com/getvelvet/velvet/issues/new?template=unsupported_setup.yml) or [**Hardware compatibility**](https://github.com/getvelvet/velvet/issues/new?template=hardware_playback.yml) issue form.

### Roadmap

What's next, with no dates attached (see [Product Vision, Scope & Direction](docs/VISION.md)):

- **Real-TV hardware verification:** Decode, HDR switching, optical/eARC passthrough, subtitles, episode tray, and Up Next across Fire TV, Chromecast with Google TV, and LG webOS hardware.
- **More thin TV clients:** Expanding the shared Zig core ([docs/MULTI-OS-CLIENTS.md](docs/MULTI-OS-CLIENTS.md)) toward a TV-confirmed Samsung Tizen client, Apple tvOS (`XCFramework`), and a CoreELEC/mpv client (for DV Profile 7 FEL via `supports_dv_fel`).

## Documentation

| Start here | What it covers |
| :--- | :--- |
| [What Velvet means for your setup](docs/FOR-YOUR-SETUP.md) | Switching from Stremio, debrid, AIOStreams, Jellyfin, Plex, Kodi, or local folders |
| [Agent Setup, CLI & MCP](docs/AGENT-SETUP.md) | `velvet-brain` subcommands, LAN `--allow-private-network` rules, `/remote#setup`, and MCP tools |
| [Phone Remote & Watch Here](docs/REMOTE-AND-PAIRING.md) | Pairing, `/remote` PWA, The Throw, plus [Watch Here handoff](docs/HANDOFF.md) and [Profiles & Radar](docs/PROFILES-AND-RADAR.md) |
| [Architecture & Plugins](docs/ARCHITECTURE.md) | `:7420` HTTP/WS contract, [Provider Plugins](docs/PLUGINS.md), [TV Client](docs/TV-CLIENT.md), and [Brand Language](docs/BRAND-LANGUAGE.md) |
| [HTTP & WebSocket API](docs/API.md) | Build your own client: every route and `/ws/remote` frame, plus an [OpenAPI 3.1 document](docs/openapi.yaml) |
| [Contributing Guide](.github/CONTRIBUTING.md) | Building from source, per-stack toolchains, `velvet-sim`, verification tiers, and PR rules |
| [Full Documentation Index](docs/README.md) | Complete directory of all user guides, engineering specs, operations guides, and legal policies |

## License & brand

- **Apps and core engine: [`AGPL-3.0-only`](LICENSE).** Covers `velvet-brain` and the other workspace crates, the core catalog plugins (`plugins/`), the TV engine, the Android and webOS shells, and the Web Remote. If you modify Velvet and let other people use it over a network, the AGPL requires you to offer them your source.
- **Protocol and plugin ABI: [MIT](docs/legal/LICENSE-MIT).** [`crates/velvet-proto`](crates/velvet-proto/LICENSE) and [`wit/`](wit/LICENSE) are MIT-licensed so independent clients and plugins can implement them under any license. The separate [companion provider pack](https://github.com/getvelvet/provider-pack) is also MIT-licensed.
- **Brand: not open source.** The Velvet name, the Notched Swatch marks, and everything in [`assets/brand/`](assets/brand/BRAND.md) are excluded from both licenses. Forks are welcome; public ones need their own name and icons and must say they're unofficial. See [TRADEMARK.md](docs/legal/TRADEMARK.md).
- **Contributing:** Read [CONTRIBUTING.md](.github/CONTRIBUTING.md) first. External PRs need a one-time 1-click sign of the [CLA](docs/legal/CLA.md). You keep your copyright.

Third-party components and their licenses are listed in [THIRD_PARTY_NOTICES.md](docs/legal/THIRD_PARTY_NOTICES.md).
