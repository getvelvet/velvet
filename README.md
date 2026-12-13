<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/velvet-lockup-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/velvet-lockup-light.svg">
    <img alt="Velvet" src="assets/brand/velvet-lockup-light.svg" width="260">
  </picture>
</h1>

[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-5C1420.svg)](LICENSE)
[![Protocol & WIT: MIT](https://img.shields.io/badge/protocol%20%26%20WIT-MIT-5C1420.svg)](docs/legal/LICENSE-MIT)
[![Brain: Rust · Turso · Wasmtime 51](https://img.shields.io/badge/brain-Rust%20%C2%B7%20Turso%20%C2%B7%20Wasmtime%2051-12100E.svg)](docs/ARCHITECTURE.md)
[![Ranker: Goose C kernel](https://img.shields.io/badge/ranker-Goose%20C%20kernel-1C1815.svg)](crates/velvet-ranker/goose/BUILD.md)
[![Plugins: MoonBit WIT](https://img.shields.io/badge/plugins-MoonBit%20WIT-1C1815.svg)](docs/PLUGINS.md)
[![TV Client: Zig · Clay · GLES 3.0](https://img.shields.io/badge/tv%20client-Zig%20%C2%B7%20Clay%20%C2%B7%20GLES%203.0-E9DABB.svg)](docs/TV-CLIENT.md)

[**getvelvet.tv**](https://getvelvet.tv) · [Quick install](#getting-started) · [Real screens](#real-screens) · [Mobile & Watch Here](#phone-remote--watch-here) · [Architecture](#architecture-at-a-glance) · [Compatibility](#compatibility-scope--roadmap) · [Docs](#documentation)

## Fast home cinema on every screen.

Velvet is a free, open-source home cinema you run on a computer you already own — built to beat sluggish, hard-to-configure single-TV boxes. A native compiled TV app streams 4K HDR straight to your TV's hardware decoder with zero video transcoding, while an always-on Rust brain keeps catalogs warm, ranks every source for your TV and soundbar, and syncs every screen in the house (or at a hotel).

- **Instant native TV engine — even on low-RAM sticks** — Compiled **Zig + Clay + GLES 3.0** cinema UI (plus a `wasm32` **LG webOS** preview) backed by a headless **Rust + Turso** brain with pre-warmed rails and pre-sized `VET2`/`ETC2` artwork.
- **Hardware-matched 4K HDR sourcing, zero guesswork** — Ranks every release in milliseconds against each TV's actual decoders and audio path (`Optical native`, `Heavy for optical`, `Audio unverified`, DV P5/P8 vs P7/FEL, AV1, HEVC) and plays straight to `MediaCodec` with zero video transcoding.
- **Every screen, including a zero-install Phone Remote & bedside player** — Android TV, Google TV, Fire TV, LG webOS *(preview)*, plus a self-hosted `/remote` PWA in Safari/Chrome with the felt **Velvet Pad** & D-pad, **Watch Here** (`-c:v copy` remux), **Night mix** audio, and 5 adaptive **Swatch Book** dyes.
- **All your sources, at home or away** — Sandboxed **Wasmtime 51** MoonBit plugins (`tmdb`, `trakt`, `anilist` + optional [`provider-pack`](https://github.com/getvelvet/provider-pack)), your own Stremio addons (AIOStreams, Comet, MediaFusion, Torrentio), local folders, and Jellyfin / Plex / WebDAV libraries — reachable away from home over Tailscale ([away guide](https://getvelvet.tv/away)).
- **Built for living-room subtitles, series & anime** — Native **Projection Glass** text + bitmap (`PGS`/`VobSub`) captions with 4 styles, forced-dialogue handling, OpenSubtitles fallback, in-playback episode tray & Up Next, and native AniList anime (plus opt-in wrestling).
- **Fast setup, private by default, staying free** — One-line installers for Linux, macOS, Windows, Docker, or a single AI-agent setup skill (`npx skills`) that never sees your keys. No Velvet account, no subscription — `AGPL-3.0-only` core with an `MIT` wire protocol & plugin ABI.

| Surface | Supported |
| :--- | :--- |
| **TVs** | Android TV 9+ · Google TV · Fire TV (Fire OS 7+) · LG webOS 6+ *(Preview)* |
| **Phones & Laptops** | Zero-install browser remote & bedside player (Safari / Chrome at `/remote`) |
| **Home Brain** | Linux (`x86_64` / `arm64`) · macOS (Apple silicon / Intel) · Windows 10/11 · Docker |

*On an untested TV, NAS, or OS? [Profile your setup](#profile-an-unsupported-setup-or-tv) with the read-only `velvet-profile` skill so we can code against real hardware.*

## Real screens

Real captures of Velvet running — nothing mocked up.

![Velvet TV Movies wall with the Trending row selected](docs/images/browse.webp)

| Hardware-matched source picker | Details & inline trailer |
| :---: | :---: |
| ![Optical-aware source picker modal](docs/images/source-picker.webp) | ![Title detail view with inline trailer](docs/images/detail-trailer.webp) |
| **60 fps transparent playback OSD** | **Projection Glass subtitles (4 styles + live preview)** |
| ![Transparent playback OSD over video](docs/images/playback-osd.webp) | ![Subtitles settings with Minimal, Glass, Cinema, and High Contrast styles](docs/images/settings-subtitles.webp) |

## Phone Remote & Watch Here

Typing a title on a TV D-pad is miserable, and sometimes you want to take the rest of a movie to bed. Velvet Brain serves a zero-install mobile & laptop web app right from `/remote` — open it in Safari or Chrome (or Add to Home Screen as a PWA) and scan the QR code on your TV.

- **Velvet Pad, D-pad & live transport:** Switch between a swipeable brushed-felt **Velvet Pad** touchpad and a classic circular **D-pad**, with live Now Playing, `Ends at` time, scrub slider, `−15s`/`+15s` skips, and one-tap **Audio** and **Subs** cycling.
- **Browse, phone-keyboard search & The Throw:** Browse your rails, Tonight's time lenses (`Ends Before 11 PM`, `Under 95 Minutes`), and director/studio connections without interrupting the TV — or paste/share any IMDb, TMDb, AniList, MyAnimeList, or Letterboxd link to send it straight to the living room.
- **Watch Here (bedside & laptop player):** Tap **This phone** (or the center **Watch Here** tab) to pick up right where the TV left off. The TV only pauses once the first frame lands on your phone or laptop. Video is never re-encoded (`-c:v copy` remux or direct play), embedded MKV & online subtitles work out of the box, and you can hand back anytime with **Send to the TV** or open externally in **Infuse / VLC / IINA**.
- **[Household profiles and Release Radar](docs/PROFILES-AND-RADAR.md)** — Two people watching the same show can keep their own place, audio preferences and Saved titles. Waiting for a movie or a whole season? Turn on Radar from the title page. A confirmed match for your TV shows up in **Newly Ready**. Saving a title alone leaves Radar off.
- **Late-night audio and Sleep timer** — Turn on **Night mix** to soften explosions and lift voices. Set a **Sleep** timer (`15m · 30m · 45m · End`) to pause without marking a title watched. **Doze Rewind** takes you back to where you set it.
- **Away from home & built-in Setup:** With Tailscale on your Brain host and phone or laptop, `/remote` works from a hotel or a friend's place with zero port-forwarding ([getvelvet.tv/away](https://getvelvet.tv/away)). `/remote#setup` and the live **Diagnostics** sheet let you configure providers, inspect probes, and tune per-TV audio profiles from your phone.

**The couch, not the curtain — the 5-dye adaptive Swatch Book:** Whatever you're watching subtly dyes the phone remote from five OKLCH-balanced velvets, settling back to **Velvet Oxblood** when idle.

| Velvet Oxblood *(idle / lead)* | Warm Ochre | Deep Teal | Bottle Green | Terracotta Rust |
| :---: | :---: | :---: | :---: | :---: |
| <img src="docs/images/remote-oxblood.webp" width="150" alt="Velvet Phone Remote in Velvet Oxblood showing In the Mood for Love above the felt Velvet Pad"> | <img src="docs/images/remote-ochre.webp" width="150" alt="Velvet Phone Remote in Warm Ochre showing Dune: Part Two above the felt Velvet Pad"> | <img src="docs/images/remote-teal.webp" width="150" alt="Velvet Phone Remote in Deep Teal showing TRON: Legacy above the felt Velvet Pad"> | <img src="docs/images/remote-bottle.webp" width="150" alt="Velvet Phone Remote in Bottle Green showing The Matrix above the felt Velvet Pad"> | <img src="docs/images/remote-rust.webp" width="150" alt="Velvet Phone Remote in Terracotta Rust showing Fantastic Mr. Fox above the felt Velvet Pad"> |

| TV Settings QR & 6-digit pair code | Phone Pairing sheet on `/remote` |
| :---: | :---: |
| <img src="docs/images/pairing-modal.webp" width="540" alt="Phone pairing modal on TV with pure-Zig QR code and 6-digit pair code"> | <img src="docs/images/web-remote-pairing.webp" width="160" alt="Velvet Web Remote Phone Pairing sheet showing LAN status and QR code to add another phone"> |

See [docs/REMOTE-AND-PAIRING.md](docs/REMOTE-AND-PAIRING.md) and [docs/HANDOFF.md](docs/HANDOFF.md) for the full Phone Remote, Throw, Watch Here, and optional pairing auth details.

## Getting started

You need one always-on machine for the brain (Linux, Raspberry Pi 4/5, Docker-capable NAS, macOS, or Windows 10/11) and the TVs or phones you watch on. The brain does the heavy lifting; screens on your Wi-Fi find it automatically.

### Prebuilt binary (Linux, macOS, Windows)

Install with SHA-256 checksum verification via the hosted installer scripts or download directly from [Releases](https://github.com/getvelvet/velvet/releases/latest) (Linux `x86_64` / `arm64` glibc 2.28+, macOS Apple silicon & Intel, Windows 10/11 `x64`):

```bash
# Linux & macOS
curl -fsSL https://getvelvet.tv/install.sh | bash
```

```powershell
# Windows 10/11 (PowerShell)
irm https://getvelvet.tv/install.ps1 | iex
```

Each archive bundles `velvet-brain` (plus windowless `velvet-brainw.exe` on Windows), the three core plugins, `velvet.example.toml`, and `SHA256SUMS.txt`. To add the Wasm scraper and debrid plugins, run `velvet-brain plugin install https://github.com/getvelvet/provider-pack/releases/latest/download/velvet-provider-pack.tar.gz` ([provider pack docs](https://github.com/getvelvet/provider-pack)).

```bash
# One-command interactive setup (scaffolds config, installs background service, prints setup link/QR)
velvet-brain setup

# Or wire it step-by-step:
cfg=~/.config/velvet/velvet.toml                                          # default on Windows: %APPDATA%\Velvet\velvet.toml
velvet-brain init --config "$cfg"                                         # scaffolds velvet.toml + private secrets.toml
velvet-brain config set brain.plugins_dir "$HOME/.local/share/velvet/plugins" --config "$cfg"
velvet-brain config set brain.data_dir "$HOME/.local/share/velvet/data" --config "$cfg"
velvet-brain service install --config "$cfg"                              # systemd on Linux, launchd on macOS, Task Scheduler on Windows
```

### Install with an AI agent

Paste this into Claude Code, Codex, Nanocode, Gemini CLI, OpenCode, or Cursor on the brain host:

```text
Set up Velvet on this machine by following https://getvelvet.tv/SKILL.md
```

Or install the skill directly: `npx skills add getvelvet/velvet --skill velvet-setup -y`.

The [setup skill](skills/velvet-setup/SKILL.md) inspects your host first, walks you through a short guided questionnaire (sources, screens, living-room sound, and optional away-from-home Tailscale), installs the background service, sideloads the TV app, and verifies playback. Your API keys never pass through the agent — Real-Debrid and Trakt use device-code sign-in, and everything else goes into a short-lived setup page served by your own brain. Running an unsupported OS, NAS, or TV setup? Run the read-only [profiling skill](skills/velvet-profile/SKILL.md) (`npx skills add getvelvet/velvet --skill velvet-profile -y` or `https://getvelvet.tv/PROFILE.md`) to generate a redacted hardware dossier for a GitHub issue. See [docs/AGENT-SETUP.md](docs/AGENT-SETUP.md) for the CLI and MCP reference.

### Docker

```bash
git clone --depth 1 https://github.com/getvelvet/velvet.git && cd velvet
mkdir -p config data                                                 # create these yourself so you own them
VELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d         # pulls multi-arch ghcr.io image (or builds locally)
docker compose exec velvet velvet doctor                             # what's configured, what's missing, what's next
docker compose exec velvet velvet setup-url                          # open the link to add provider keys
```

Config lives in `./config`, and the database, artwork cache, and installed plugins live in `./data`. On Docker Desktop (macOS/Windows), swap `network_mode: host` for the commented `ports:` block in `docker-compose.yml` (see [Docker networking](#docker-networking-synology-macos-windows)).

### Add your TVs, phones & sources

Add `--config ~/.config/velvet/velvet.toml` for a binary install, or prefix with `docker compose exec velvet velvet` instead of `velvet-brain` for Docker.

```bash
velvet-brain doctor --probe          # health, provider status, next steps (never prints secrets)
velvet-brain auth realdebrid         # device-code sign-in (same for trakt)
velvet-brain setup-url               # short-lived /remote#setup link for TMDb, Premiumize, TorBox, AllDebrid, MDBList
```

- **TVs:** On Fire TV, enter Downloader code `354 5682` (or fetch [`velvet-tv.apk`](https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk) directly). On Android TV / Google TV, install `velvet-tv.apk` or sideload over ADB with `velvet-brain tv discover` and `velvet-brain tv sideload <tv-ip> --apk ./velvet-tv.apk`. For LG webOS 6+ *(preview)*, grab [`velvet-webos.ipk`](https://github.com/getvelvet/velvet/releases/latest/download/velvet-webos.ipk) and install over Developer Mode or rooted SSH.
- **Phone remote:** Open `http://<brain-lan-ip>:7420/remote`, or scan the QR code under **Settings → Remote & Brain → Phone Remote & Pairing** on the TV.
- **Away from home:** With Tailscale on the Brain host and your phone or laptop, open `http://<tailscale-address>:7420/remote` (`velvet-brain doctor --json` prints it as `tailscale_url`, and `/remote` auto-detects it under **Phone Pairing → Away from home**). Guide and zero-knowledge launcher: <https://getvelvet.tv/away>. Never port-forward `7420`.
- **Kodi history:** `velvet-brain import redlight /path/to/watched.db --dry-run`, then drop `--dry-run`.
- **Custom Stremio addons:** `velvet-brain addon add aiostreams` (hidden prompt) or add them via `/remote#setup` ([details](docs/PLUGINS.md#custom-stremio-addons)).

### Build from source (contributors)

#### 1. Configure the brain

```bash
cp docs/velvet.example.toml velvet.toml
# Put your API keys in secrets.toml (chmod 600, gitignored) or VELVET_* env vars
```

#### 2. Build and test

```bash
# Full stack build
./scripts/build-all.sh

# Tiered local verification (fast PR gate vs full suite with compiled plugins)
./scripts/verify.sh --tier1
./scripts/verify.sh --tier2

# Individual stacks
./plugins/build.sh                                                              # MoonBit WIT components -> plugins/dist/
cargo test --workspace                                                          # Rust workspace (VELVET_SKIP_PLUGINS=1 to opt out)
(cd client-tv/engine && zig build test && zig build && ./zig-out/bin/velvet-sim) # Zig TV engine + headless EGL simulator
(cd client-tv/android && ./gradlew testDebugUnitTest)                           # Android TV / Fire TV Kotlin shell
```

Build the container image locally with `docker build -t velvet-brain .` (see the build arguments at the top of [`Dockerfile`](Dockerfile)). Tagging `v*` triggers [`.github/workflows/release.yml`](.github/workflows/release.yml), publishing native binaries, `velvet-tv.apk`, `velvet-webos.ipk`, multi-arch `ghcr.io` images, and package-manager manifests (including automated `getvelvet/homebrew-tap` and `getvelvet/scoop-bucket` bumps on stable releases).

#### 3. Run locally & sideload onto TVs

```bash
cargo run --release -p velvet-brain -- --config velvet.toml
BRAIN_URL="http://<brain-lan-ip>:7420" ./scripts/sideload-tv.sh
```

## Architecture at a glance

- **Headless Brain (`crates/velvet-brain`)** — Rust control plane speaking versioned [`velvet-proto`](crates/velvet-proto/src/lib.rs) over HTTP and WebSocket on `:7420` (LAN or Tailscale). Completely decoupled from any UI so frontends can be swapped without touching the engine.
- **Database (`crates/velvet-db`)** — Embedded async **Turso DB** (`turso` 0.8) for watch history, Continue Watching, warm catalogs, artwork palettes, pairing tokens, and device profiles. External watch history imports via `POST /api/v1/progress/batch`, `velvet-brain import`, and MCP `velvet_import_history`.
- **Stream Parser & Optical Ranker (`crates/velvet-ranker`)** — Written in **Goose** (`aardappel/goose`), compiled to zero-allocation C, and linked into Rust via `cc`. Scores release titles against each TV's hardware (Dolby Vision, HDR10, AV1, HEVC, and Fire TV optical S/PDIF vs HDMI eARC).
- **Sandboxed Provider Plugins (`crates/velvet-plugins` + `plugins/`)** — **MoonBit** WebAssembly components running in **Wasmtime 51**. Core ships `tmdb`, `trakt`, and `anilist`; the [companion provider pack](https://github.com/getvelvet/provider-pack) adds 8 Wasm scraper and debrid plugins. Plugins use capability-gated HTTP where the host injects API keys only on allowlisted domains and redacts echoes. Bring your own Stremio addons too (AIOStreams, self-hosted Comet, MediaFusion, Torrentio) — a host-side client scrapes them alongside plugins so their secret URLs never enter Wasm guest memory ([details](docs/PLUGINS.md#custom-stremio-addons)).
- **TV Clients (`client-tv/engine` + `client-tv/android` + `client-tv/webos`)** — Modular **Zig + Clay + OpenGL ES 3.0+** cinema UI wrapped in a zero-GMS Kotlin + **Media3 (`ExoPlayer`)** shell (`armeabi-v7a` + `arm64-v8a`) with zero-copy `SurfaceView` playback and native **Projection Glass** subtitles. The same Zig core also compiles to `wasm32` for the **LG webOS** preview client (`client-tv/webos/`; see [Multi-OS TV Clients](docs/MULTI-OS-CLIENTS.md)).
- **Phone Pairing, Web Remote & Watch Here (`web-remote/`)** — Pure-Zig QR modal and 6-digit code in TV Settings, paired with a self-hosted, zero-install mobile PWA served from the brain at `/remote` (device switching, live Now Playing + scrub, Velvet Pad & D-pad, phone-keyboard search & The Throw, `/remote#setup` wizard, live Diagnostics sheet, household profiles, Release Radar, and **Watch Here** on your phone or laptop with `-c:v copy` video remux, Late-night audio / Night mix, Sleep timer + Doze Rewind, and windowed embedded MKV subtitles).
- **Brand Identity (`assets/brand/` + `docs/BRAND-LANGUAGE.md`)** — **Nap × Oxblood** (v3) identity system (**Notched Swatch** mark + lowercase `Fraunces` Soft SemiBold `velvet` wordmark, 5-dye Swatch Book led by Velvet Oxblood `#5C1420`, `Plus Jakarta Sans` UI copy, and `JetBrains Mono` telemetry).

## Compatibility, scope & roadmap

Velvet is deliberately narrow. Here's what it runs on, what it does and doesn't do today, and what's next.

### TV hardware

- **Android TV, Google TV, or Fire TV on Android 9+** (`minSdk 28`) with an OpenGL ES 3.0+ GPU (Fire OS 7+ on Fire TV; Amazon's Linux-based Vega OS doesn't run Android apps). Android 8 and GPUs below GLES 3.0 (such as the Mali-450 in the 2018 Mi TV 4A) aren't supported.
- **Tuned presets + automatic probe:** Insignia Fire TV (`AFTDCT31`) and Chromecast with Google TV 4K (`sabrina`) ship tuned presets. Other devices probe decoders, HDR10, and physical display resolution automatically (65 Mbps at 4K, 40 at 1080p, 25 below; stereo PCM default; 1080p/40 Mbps fallback if Android reports no usable mode). Override any device via the brain's [device profile API](docs/AGENT-SETUP.md#discovery-and-diagnostics) ([how the probe works](client-tv/android/README.md#device-profiles)).
- **"Chromecast" means Chromecast with Google TV** (the model with a remote). Classic Cast-only dongles don't run Android apps.
- **LG webOS (Preview):** webOS 6+ TVs can sideload [`velvet-webos.ipk`](https://github.com/getvelvet/velvet/releases/latest/download/velvet-webos.ipk) (or pack and push from source with `scripts/sideload-webos.sh --tv <tv-ip>`), running the same Zig core as `wasm32` inside a retained-DOM cinema shell with native `<video>` hardware decode, Magic Remote + D-pad parity, and windowed MKV/external subtitles.

### What Velvet is (and isn't)

- **Debrid streaming + optional local library folders.** Streams come from installed [scraper plugins](https://github.com/getvelvet/provider-pack), [your own Stremio addons](docs/PLUGINS.md#custom-stremio-addons) (AIOStreams, MediaFusion, self-hosted Comet or Torrentio, including LAN hosts), and optional local video folders mounted on Linux, macOS, or Windows (`[[local_libraries]]` in `velvet.toml`). Torrent results resolve through Real-Debrid (device-code sign-in or API key), Premiumize, or TorBox (cached torrents only; tried first away from home, with fallback if a source fails — override IP policy per provider under `[debrid.<provider-id>]` with `ip_policy = "single_ip" | "multi_ip" | "conservative"`). Debrid-mode addons play through the account configured in the addon, including AllDebrid.
- **[Usenet through AIOStreams](docs/for-users/AIOSTREAMS.md).** Keep your indexer and news server in AIOStreams. Choose its **AIOStreams** service to play the resulting video through the Brain. Velvet doesn't open NZB files itself.
- **Zero video transcoding.** TVs play the original video from provider links, the Brain or local folders. **Watch Here** on a phone or laptop remuxes or relays with `-c:v copy` (never re-encoding video) and can downmix surround audio to stereo AAC or Night mix for browsers. Jellyfin, Plex, and WebDAV libraries you already run can be connected as library adapters from the setup page. Velvet doesn't manage downloads with Radarr or Sonarr.
- **Native anime & opt-in wrestling.** AniList-backed anime browsing with sub/dub preference, absolute-episode remapping, and Japanese / Signs & Songs subtitle matching; optional wrestling shelf in settings.
- **Third-party requests on your behalf:** TMDb, AniList, and Trakt for metadata, the scrapers/addons you enable, your debrid service, and OpenSubtitles for online subtitles (title IDs, episode numbers, and release filenames — never your keys).

### Playback & audio

- **Video:** Direct from CDN to `MediaCodec` and `SurfaceView` without touching GL. 4K HEVC, AV1, HDR10, and single-layer Dolby Vision (Profiles 5 & 8) play natively when supported; incompatible releases are ranked down.
- **Dolby Vision Profile 7 / FEL:** The ranker parses DV profile tags (`P5`, `P7`, `P8`, `FEL`, `MEL`, `Hybrid`) and treats untagged DV remuxes as likely P7. Since Android TV decoders don't reconstruct P7's enhancement layer, P7/FEL releases lose to P8/HDR10 (or fall back across up to 4 ranked sources on autoplay failure). Clients that can decode FEL can advertise `supports_dv_fel`.
- **Subtitles:** Text and bitmap tracks (`PGS`, `VobSub`, `DVB`) rendered by Velvet's [Projection Glass](docs/SUBTITLES.md) renderer, with automatic OpenSubtitles fallback and on-demand search from the playback **Subtitles** rail.
- **Series & anime:** In-playback episode tray, Up Next card over credits, optional 8-second auto-play countdown (**Settings → Playback & Audio → Auto-play next episode**), and TMDb ↔ Cinemeta/AniList episode remapping before scraping and subtitle lookup.
- **Audio passthrough:** Per-TV `optical_spdif`, `hdmi_earc`, or `stereo_pcm` profile (set in TV Settings or via ADB). Optical prioritizes AC-3, DTS, and PCM; eARC prefers TrueHD and DTS-HD MA where the device's Android audio HAL reports support. Note: changing the audio switch in the Phone Remote overrides the TV's own setting for ranking until changed back.

Unit tests cover the wire format and boot path, not real hardware playback. Decode, HDR switching, and optical/eARC passthrough still need verification on physical TVs — see [what still needs hardware](client-tv/android/README.md#what-still-needs-hardware).

### Docker networking (Synology, macOS, Windows)

TVs discover the brain over mDNS, which requires LAN multicast (guest Wi-Fi, AP isolation, and VLAN splits block it).

- **Linux Docker (including NAS):** `docker-compose.yml` uses `network_mode: host`, so mDNS discovery works out of the box (keep host networking enabled in Synology Container Manager).
- **Docker Desktop (macOS/Windows) or bridge networking:** Multicast won't leave the VM, so prefer the native prebuilt binary on macOS and Windows. If you run Docker Desktop anyway, switch to the commented `ports:` mapping in `docker-compose.yml`, set `VELVET_LAN_URL` (for example `http://<brain-lan-ip>:7420`), and point each TV at the brain once over ADB:

  ```bash
  velvet-brain tv sideload <tv-ip> --apk ./velvet-tv.apk --brain-url http://<brain-lan-ip>:7420
  ```

  Run that from a machine with both `adb` and `velvet-brain` (Linux, macOS, or Windows; the Docker image doesn't bundle `adb`).

### Profile an unsupported setup or TV

Don't see your OS, NAS (Synology, TrueNAS, Unraid, Proxmox), TV box, or audio chain listed above — or hitting a hardware/codec quirk on an untested device? You don't need to hack together a PR: run the read-only [**`velvet-profile`**](skills/velvet-profile/SKILL.md) skill with your coding agent to generate a redacted hardware & environment dossier (`velvet-profile-v1`) we can build and test against.

Paste this into Claude Code, Codex, Nanocode, Gemini CLI, OpenCode, or Cursor on your host machine:

```text
Profile my Velvet setup by following https://getvelvet.tv/PROFILE.md
```

Or install the skill directly: `npx skills add getvelvet/velvet --skill velvet-profile -y`.

The profiler is strictly read-only, never touches `secrets.toml`, `admin.token`, API keys, or addon URLs, scrubs personal paths/IPs/serials, and shows you the exact dossier to review before you paste it into the [**Unsupported setup or platform profile**](https://github.com/getvelvet/velvet/issues/new?template=unsupported_setup.yml) (or [**Hardware, codec, or audio compatibility**](https://github.com/getvelvet/velvet/issues/new?template=hardware_playback.yml)) issue form.

### Roadmap

What's next, with no dates attached (see [Product Vision, Scope & Direction](docs/VISION.md) for the full scope and non-goals):

- **Real-TV hardware verification:** Decode, HDR switching, optical/eARC passthrough, subtitles, episode tray, and Up Next on Insignia Fire TV, Chromecast with Google TV, and LG webOS hardware.
- **More thin TV clients:** The Zig core compiles to both native GLES and `wasm32` ([docs/MULTI-OS-CLIENTS.md](docs/MULTI-OS-CLIENTS.md)). Samsung Tizen 5.5+ can share the webOS Wasm shell; Apple tvOS (C-ABI XCFramework) and a CoreELEC/mpv client (for DV Profile 7 FEL via `supports_dv_fel`) remain on the roadmap.

## Documentation

| Guide | What it covers |
| :--- | :--- |
| [Docs Index](docs/README.md) | Full map of Velvet documentation |
| [Vision, Scope & Direction](docs/VISION.md) | Product vision, explicit scope (what Velvet is and isn't), and future direction |
| [Agent Setup, CLI & MCP](docs/AGENT-SETUP.md) | `velvet-brain` setup subcommands, `velvet-brain mcp` stdio tools, `/remote#setup` & diagnostics API |
| [Architecture & API](docs/ARCHITECTURE.md) | System diagram, `:7420` HTTP/WS contract, WS tickets, P-256 Brain identity, security boundary, v3 visual tokens |
| [TV Client & Engine](docs/TV-CLIENT.md) | Zig + Clay + GLES 3.0 engine, pre-baked font atlas, shader binary cache, simulator, Android builds |
| [Multi-OS TV Clients](docs/MULTI-OS-CLIENTS.md) | `wasm32` LG webOS preview client and scaling Velvet's Zig core across TV platforms |
| [Android Shell & JNI Contract](client-tv/android/README.md) | Zero-GMS Kotlin/Media3 shell, JNI symbols, texture budgets, remote keys, network guards |
| [Projection Glass Subtitles](docs/SUBTITLES.md) | Native Canvas subtitle renderer, Settings appearance controls, cue normalization, OSD safe rect |
| [Phone Pairing & Web Remote](docs/REMOTE-AND-PAIRING.md) | Settings QR modal, `/remote` zero-install PWA, `#setup` & Diagnostics, optional `require_auth` pairing & WS tickets |
| [Household profiles and Release Radar](docs/PROFILES-AND-RADAR.md) | Set up viewers, choose a default for each TV, follow releases and adjust source matching |
| [Watch Here & Handoff](docs/HANDOFF.md) | Phone/laptop Watch Here remux (`-c:v copy`), Night mix audio, Sleep timer / Doze Rewind, Send to TV |
| [Provider Plugins](docs/PLUGINS.md) | Wasmtime 51 WIT host, MoonBit WIT plugins (core + companion provider pack), capability/secret boundary, custom Stremio addons |
| [Goose Ranker Kernel](crates/velvet-ranker/goose/BUILD.md) | Release parser & optical scorer kernel, C emission and regeneration |
| [Watch History Import](docs/HISTORY-IMPORT.md) | `POST /api/v1/progress/batch` API, `velvet-brain import` CLI, and MCP `velvet_import_history` |
| [Deploying on Linux](docs/DEPLOY-LINUX.md) | Always-on `velvet-brain` host setup, secrets, systemd user service, TV sideloading |
| [Brand Language](docs/BRAND-LANGUAGE.md) | Unified palette, typography, materials, motion, surface playbooks, and voice |
| [Brand Identity](assets/brand/BRAND.md) | Approved Nap × Oxblood (v3) rules, Notched Swatch mark, 5-dye Swatch Book, typography, and SVG asset inventory |
| [Contributing](.github/CONTRIBUTING.md) | What to send (and what needs a Discussion first), PR evidence rules, repository map, prerequisites, local tests, `velvet-sim`, WIT plugins |
| [Security Policy](.github/SECURITY.md) | Private vulnerability reporting, trust boundaries, and deployment caveats |
| [Contributor License Agreement](docs/legal/CLA.md) | One-time plain-English CLA for external PRs, including the AI/agent-assisted code clause |
| [Trademark and Brand Policy](docs/legal/TRADEMARK.md) | What the code licenses don't cover, what's reserved, and what public forks must change |
| [Third-Party Notices](docs/legal/THIRD_PARTY_NOTICES.md) | Vendored library, Goose runtime, and bundled font attributions |

## License & brand

- **Apps and core engine: [`AGPL-3.0-only`](LICENSE).** Covers `velvet-brain` and the other workspace crates, the core catalog plugins (`plugins/`), the TV engine, the Android and webOS shells, and the Web Remote. If you modify Velvet and let other people use it over a network, the AGPL requires you to offer them your source.
- **Protocol and plugin ABI: [MIT](docs/legal/LICENSE-MIT).** [`crates/velvet-proto`](crates/velvet-proto/LICENSE) and [`wit/`](wit/LICENSE) are MIT-licensed so independent clients and plugins can implement them under any license. The separate [companion provider pack](https://github.com/getvelvet/provider-pack) is also MIT-licensed.
- **Brand: not open source.** The Velvet name, the Notched Swatch marks, and everything in [`assets/brand/`](assets/brand/BRAND.md) are excluded from both licenses. Forks are welcome; public ones need their own name and icons and must say they're unofficial. See [TRADEMARK.md](docs/legal/TRADEMARK.md).
- **Contributing:** Read [CONTRIBUTING.md](.github/CONTRIBUTING.md) first. External PRs need a one-time 1-click sign of the [CLA](docs/legal/CLA.md). You keep your copyright.

Third-party components and their licenses are listed in [THIRD_PARTY_NOTICES.md](docs/legal/THIRD_PARTY_NOTICES.md).
