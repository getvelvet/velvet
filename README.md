<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/velvet-lockup-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/velvet-lockup-light.svg">
    <img alt="Velvet" src="assets/brand/velvet-lockup-light.svg" width="240">
  </picture>
</h1>

[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-5C1420.svg?style=flat-square)](LICENSE)
[![Protocol & WIT: MIT](https://img.shields.io/badge/protocol%20%26%20WIT-MIT-5C1420.svg?style=flat-square)](docs/legal/LICENSE-MIT)
[![Status: V1 Preview](https://img.shields.io/badge/status-V1%20Preview-1C1917.svg?style=flat-square)](https://getvelvet.tv)

[**getvelvet.tv**](https://getvelvet.tv) · [How it works](#how-it-works) · [Install](#install) · [Compatibility](docs/COMPATIBILITY.md) · [Vision](docs/VISION.md) · [Docs](#documentation)

## Pick a movie. Press OK.

Velvet is a free, open-source home cinema you run on a computer you already own. It gathers your local files, Jellyfin or Plex libraries, and stream addons onto one wall, picks a copy your TV and speakers can actually play, and lets you finish the film in your phone or laptop browser. There's no Velvet account, no subscription, and no video transcoding.

![Velvet TV browse wall and Warm Ochre phone remote showing Dune: Part Two on Oxblood felt](docs/images/readme-hero.webp)

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/velvet-architecture-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/brand/velvet-architecture-light.svg">
  <img alt="Your sources connect to Velvet Brain on a computer you own, which keeps catalogs warm and matches files to each TV and phone. Original video plays straight from the source when it can, or through the brain when needed." src="assets/brand/velvet-architecture-light.svg">
</picture>

- **Light on the TV.** Velvet Brain stays on a home computer and keeps your catalogs and artwork warm, so modest living-room sticks have very little work to do.
- **Matched to your room.** Velvet checks available copies against each TV's real video decoders and sound path (optical soundbar, HDMI eARC, or TV speakers) so you get a clean direct play on the first press.
- **Take the movie to bed.** Open `/remote` in Safari or Chrome for a touchpad, phone-keyboard search, and **Watch Here** bedside playback (with late-night audio and a sleep timer). When you switch, the TV waits until the first frame lands on your phone before pausing.
- **Bring your own sources.** Velvet ships no scrapers. Connect local folders, Jellyfin, Plex, WebDAV, Stremio addons (including AIOStreams for Usenet), or optional [provider plugins](https://github.com/getvelvet/provider-pack), with household profiles, Release Radar, and native anime built in.

![Velvet source picker showing hardware-matched 4K Dolby Vision and optical audio copies](docs/images/source-picker.webp)

| Surface | Supported |
| :--- | :--- |
| **TVs** | Android TV 7.1+ · Google TV · Fire TV (Fire OS 6+) · LG webOS 6+ *(Preview)* · Samsung Tizen 5.5+ *(Beta, self-signed)* |
| **Phones & Laptops** | Zero-install browser remote and bedside player at `/remote` (Safari / Chrome) |
| **Home Brain** | Linux (`x86_64` / `arm64`) · macOS (Apple silicon / Intel) · Windows 10/11 · Docker / Unraid / TrueNAS |

*Details on tested TVs, HDR/Dolby Vision, audio passthrough, and reporting an untested setup live in [Hardware Compatibility](docs/COMPATIBILITY.md). Coming from Stremio, debrid, Jellyfin, Plex, Kodi, or local folders? See [What Velvet means for your setup](docs/FOR-YOUR-SETUP.md).*

## Install

Install Velvet Brain once on a computer that stays on, then open Velvet on your TV or phone. Screens on your Wi-Fi find the brain automatically.

### With an AI agent

Paste this into Claude Code, Codex, Gemini CLI, OpenCode, or Cursor on the brain host:

```text
Set up Velvet on this machine by following https://getvelvet.tv/SKILL.md
```

Your API keys never pass through the agent; sign-ins use device codes or a short-lived setup page served by your own brain. Or install the skill directly with `npx skills add getvelvet/velvet --skill velvet-setup -y`.

### Mac, Linux & Windows

Install with SHA-256 verification (or grab a binary from [Releases](https://github.com/getvelvet/velvet/releases/latest)):

```bash
# Linux & macOS
curl -fsSL https://getvelvet.tv/install.sh | bash
```

```powershell
# Windows 10/11 (PowerShell)
irm https://getvelvet.tv/install.ps1 | iex
```

Then run the `setup` command printed by the installer (or `velvet-brain setup` once `~/.local/bin` is on your `PATH`) to write your config, install the background service, and print your setup link.

### TVs, phones & NAS

- **TVs:** On Fire TV, enter Downloader code `354 5682` (or download [`velvet-tv.apk`](https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk)). On Android TV / Google TV, install `velvet-tv.apk` or sideload with `velvet-brain tv sideload <tv-ip> --apk ./velvet-tv.apk`. See the [LG webOS](client-tv/webos/README.md) and [Samsung Tizen](client-tv/tizen/README.md) guides for smart TVs.
- **Phone remote:** Open `http://<brain-lan-ip>:7420/remote` or scan the QR code in TV Settings. Away from home, use Tailscale ([getvelvet.tv/away](https://getvelvet.tv/away)) and never port-forward `7420`.
- **Docker, Unraid & TrueNAS:** See [Docker and NAS setup](docs/DEPLOY-NAS.md) (including Docker Compose and Synology / Docker Desktop networking). For manual setup, optional provider plugins, LAN libraries, or Kodi history import, see [Agent Setup & CLI](docs/AGENT-SETUP.md) and [Watch History Import](docs/HISTORY-IMPORT.md).

## Documentation

- **Using Velvet:** [Hardware Compatibility](docs/COMPATIBILITY.md) · [For Your Setup](docs/FOR-YOUR-SETUP.md) · [Phone Remote & Pairing](docs/REMOTE-AND-PAIRING.md) · [Watch Here Handoff](docs/HANDOFF.md) · [Profiles & Release Radar](docs/PROFILES-AND-RADAR.md) · [Subtitles](docs/SUBTITLES.md)
- **Operations & CLI:** [Agent Setup, CLI & MCP](docs/AGENT-SETUP.md) · [Docker & NAS](docs/DEPLOY-NAS.md) · [Linux Deploy](docs/DEPLOY-LINUX.md)
- **Engineering & Direction:** [Vision & Roadmap](docs/VISION.md) · [Architecture](docs/ARCHITECTURE.md) · [HTTP & WS API](docs/API.md) ([OpenAPI](docs/openapi.yaml)) · [Provider Plugins](docs/PLUGINS.md) · [Brand Language](docs/BRAND-LANGUAGE.md)
- **Contributing:** [Contributing Guide](.github/CONTRIBUTING.md) · [Full Documentation Index](docs/README.md)

## License & brand

- **Apps and core engine:** [`AGPL-3.0-only`](LICENSE) (covers `velvet-brain`, workspace crates, core catalog plugins, TV engine, Android/webOS/Tizen shells, and Web Remote).
- **Protocol and plugin ABI:** [MIT](docs/legal/LICENSE-MIT) ([`crates/velvet-proto`](crates/velvet-proto/LICENSE), [`wit/`](wit/LICENSE), and the companion [`provider-pack`](https://github.com/getvelvet/provider-pack)).
- **Brand:** Not open source. The Velvet name, Notched Swatch marks, and [`assets/brand/`](assets/brand/BRAND.md) are excluded; public forks need their own name and icons ([Trademark Policy](docs/legal/TRADEMARK.md)).
- **Contributing & notices:** Read [CONTRIBUTING.md](.github/CONTRIBUTING.md) first (external PRs use a 1-click [CLA](docs/legal/CLA.md); you keep copyright). Third-party attributions live in [THIRD_PARTY_NOTICES.md](docs/legal/THIRD_PARTY_NOTICES.md).
