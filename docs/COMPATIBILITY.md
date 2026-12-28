# Hardware Compatibility & Playback Support

What Velvet runs on today, how each screen plays video and audio, and how to report an untested setup. For product scope and future direction, see [Product Vision, Scope & Direction](VISION.md).

## Brain host

Run `velvet-brain` once on a computer that stays on:

| Platform | Support | Install guide |
| :--- | :--- | :--- |
| **Linux** (`x86_64` / `arm64`, glibc ≥ 2.28, including Raspberry Pi 4/5) | Native binary (`systemd` service) or Docker | [README](../README.md#install) · [Linux deploy](DEPLOY-LINUX.md) |
| **macOS** (Apple silicon & Intel) | Native binary (`launchd` agent) | [README](../README.md#install) |
| **Windows 10 / 11** (`x64`) | Native binary (`velvet-brain.exe` + windowless `velvet-brainw.exe`, Task Scheduler) | [README](../README.md#install) |
| **Docker / NAS** (Linux, Synology, Unraid, TrueNAS SCALE) | Multi-arch `ghcr.io/getvelvet/velvet-brain:latest` | [Docker & NAS setup](DEPLOY-NAS.md) |

On macOS and Windows, prefer the native installer over Docker Desktop so LAN multicast discovery works out of the box (see [Docker networking & discovery](DEPLOY-NAS.md#networking-and-discovery)).

## TV hardware

- **Android TV 7.1+, Google TV, or Fire OS 6+** (`minSdk 25`) with OpenGL ES 3.0+. Hardware tests cover Android 9+ and Fire OS 7+. The community confirmed Velvet works on the Fire OS 6 Stick (`AFTMM`), with full hardware testing still pending. Amazon's Vega OS doesn't run Android apps.
- **Installing on Android TV / Fire TV:** On Fire TV, enter Downloader code `354 5682` (or fetch [`velvet-tv.apk`](https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk)). On Android TV / Google TV, install `velvet-tv.apk` or sideload over ADB with `velvet-brain tv discover` and `velvet-brain tv sideload <tv-ip> --apk ./velvet-tv.apk`.
- **Tuned presets + automatic probe:** Insignia Fire TV (`AFTDCT31`), Chromecast with Google TV 4K (`sabrina`), and NVIDIA Shield TV (`foster`, `darcy`, `sif`, `mdarcy`) ship tuned presets. Other devices probe decoders, HDR10, physical display resolution, and lossless HDMI eARC or optical S/PDIF passthrough automatically (override any TV in Settings or via the [device profile API](AGENT-SETUP.md#discovery-and-diagnostics); see [how the probe works](../client-tv/android/README.md#device-profiles)).
- **"Chromecast" means Chromecast with Google TV** (the model with a remote). Classic Cast-only dongles don't run Android apps.
- **LG webOS (Preview):** webOS 6+ TVs can sideload [`velvet-webos.ipk`](https://github.com/getvelvet/velvet/releases/latest/download/velvet-webos.ipk) over Developer Mode or rooted SSH ([webOS guide](../client-tv/webos/README.md)), running the shared Zig core as `wasm32` inside a retained-DOM shell with native `<video>` hardware decode and Magic Remote + D-pad parity.
- **Samsung Tizen (Beta, self-signed):** Tizen 5.5+ TVs (2020 and newer) run the same shared shell on Samsung's AVPlay. Releases include a prebuilt [`velvet-tizen-unsigned.wgt`](https://github.com/getvelvet/velvet/releases/latest/download/velvet-tizen-unsigned.wgt) that requires signing with your own Samsung certificate (building from source is optional); physical TV hardware verification is still pending ([Tizen guide](../client-tv/tizen/README.md)).

## Phones & laptops

- **Zero-install browser app:** Open `http://<brain-lan-ip>:7420/remote` in Safari or Chrome (or scan the QR code under **Settings → Remote & Brain → Phone Remote & pairing** on your TV). Add to Home Screen as a PWA on iOS or Android.
- **Away from home:** With Tailscale on your brain host and phone or laptop, open `http://<tailscale-address>:7420/remote` ([getvelvet.tv/away](https://getvelvet.tv/away)). Never port-forward `7420`.
- **Watch Here browser playback:** Remuxes or relays video untouched (`-c:v copy`; requires `ffmpeg` on the brain host for MKV remuxing and stereo/Night mix audio downmix), with external player handoff to Infuse, VLC, or IINA. See [Watch Here & Handoff](HANDOFF.md).

## Playback & audio

Velvet never transcodes video. TVs direct-play the original video stream from your source, local folder, or brain relay.

- **Video:** Direct from source to the TV's native hardware decoder (on Android TV / Fire TV, `MediaCodec` and `SurfaceView` without touching GL; on LG webOS and Samsung Tizen, native `<video>` / AVPlay). 4K HEVC, AV1, HDR10, and single-layer Dolby Vision (Profiles 5 & 8) play natively when supported; DV Profile 7 / FEL releases are ranked below P8/HDR10 unless the client advertises `supports_dv_fel`, with automatic fallback across ranked candidates ([Byte Truth](BYTE-TRUTH.md)).
- **Subtitles:** On Android TV / Fire TV, text and bitmap tracks (`PGS`, `VobSub`, `DVB`) are rendered by Velvet's [Projection Glass](SUBTITLES.md) renderer; LG webOS and Samsung Tizen use WebVTT subtitle rendering. All TV clients support automatic OpenSubtitles fallback and on-demand search from the playback **Subtitles** rail.
- **Series & anime:** In-playback episode tray, Up Next card over credits, optional 8-second auto-play countdown (**Settings → Playback → Auto-play next episode**), and TMDb ↔ Cinemeta/AniList episode remapping ([Whole-Season Playback](SEASON-PLAYBACK.md), [First-Class Anime](ANIME-NATIVE.md)).
- **Audio passthrough:** Per-TV `optical_spdif`, `hdmi_earc`, or `stereo_pcm` profile (when set to `auto` on Android TV / Google TV, Velvet auto-detects lossless HDMI eARC or confirmed AC-3/DTS `optical_spdif` passthrough, and you can override any TV in Settings or via ADB).

Unit tests cover the wire format and boot path, not real hardware playback. See [Physical TV Hardware Verification](HARDWARE-VERIFICATION.md) and [what still needs hardware](../client-tv/android/README.md#what-still-needs-hardware).

## Profile an unsupported setup or TV

Don't see your OS, NAS (Synology, TrueNAS, Unraid, Proxmox), TV box, or audio chain listed above, or hitting a codec/audio quirk on an untested device? Run the read-only [**`velvet-profile`**](../skills/velvet-profile/SKILL.md) skill with your coding agent to generate a redacted hardware dossier (`velvet-profile-v1`):

```text
Profile my Velvet setup by following https://getvelvet.tv/PROFILE.md
```

Or install it directly: `npx skills add getvelvet/velvet --skill velvet-profile -y`. It never touches `secrets.toml`, `admin.token`, API keys, or addon URLs, scrubs personal paths/IPs/serials, and shows you the exact dossier before you paste it into the [**Unsupported setup**](https://github.com/getvelvet/velvet/issues/new?template=unsupported_setup.yml) or [**Hardware compatibility**](https://github.com/getvelvet/velvet/issues/new?template=hardware_playback.yml) issue form.
