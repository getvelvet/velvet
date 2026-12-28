# Physical TV Hardware Verification Guide

Repeatable, non-intrusive hardware QA workflow for verifying Velvet across physical living-room TVs:

- **Amazon Fire TV** (e.g. `AFTDCT31`, Fire OS 7 / API 28, `armeabi-v7a`, optical S/PDIF)
- **Chromecast with Google TV 4K** (`sabrina`, Android 14 / API 34, HDMI eARC)
- **NVIDIA Shield TV** (manual checks below, including Android 11 / API 30)
- **LG webOS TV** (webOS 6–25, Path A2 Wasm32 + retained-DOM shell)

## Quick Start

Configure targets via CLI flags or environment variables (never hardcode LAN IPs, serials, or SSH keys in committed files):

```bash
python3 scripts/tv-qa-matrix.py \
  --brain-url "http://<brain-ip>:7420" \
  --firetv "<firetv-ip>:5555" \
  --chromecast "<chromecast-ip>:<adb-port>" \
  --webos-host "<webos-ip>" \
  --webos-key "$HOME/.config/velvet/webos_root_ed25519" \
  --markdown-out /tmp/velvet-hw-report.md
```

Environment variables accepted as defaults:
- `VELVET_BRAIN_URL`
- `VELVET_FIRETV_ADB`
- `VELVET_CHROMECAST_ADB`
- `VELVET_WEBOS_HOST`, `VELVET_WEBOS_PORT` (default `22`), `VELVET_WEBOS_USER` (default `root`), `VELVET_WEBOS_KEY`

## Living-Room Safety Guards

By default, `scripts/tv-qa-matrix.py` runs in **read-only** mode and enforces three safety guards even when `--allow-input` is passed:

1. **Active Playback Guard (Android / Fire TV):** Inspects `dumpsys power`, `dumpsys window`, and `dumpsys audio`. If another app (such as Netflix, YouTube, or Plex) is awake in the foreground with active `USAGE_MEDIA` playback, that device is locked to read-only inspection so QA never interrupts someone watching TV.
2. **HDMI-CEC Topology Guard (Android dongles):** Inspects `dumpsys hdmi_control` physical addresses. Asleep HDMI dongles (`physical_address != 0x0000`, e.g., a Chromecast plugged into a TV HDMI port) are never woken unless `--allow-wake` is explicitly passed, preventing HDMI-CEC One-Touch-Play from hijacking the active TV input.
3. **Silent webOS CDP Sweeps:** Automated LG webOS D-pad and pointer sweeps temporarily mute `VelvetNavSounds` and restore it cleanly on exit, without starting video audio.

## What Is Verified Automatically

| Layer | Checks |
| --- | --- |
| **Velvet Brain** | `/health` latency, plugin count & Goose C ranker status; `/api/v1/home`; live `VET2`/`ETC2` artwork header & mip-chain byte validation (`application/vnd.velvet.etc2`) + VRAM reduction ratio vs RGBA8; `/api/v1/streams/resolve` latency & candidate ranking; `/api/v1/subtitles/search` reachability |
| **Android / Fire TV (ADB)** | OS/ABI props, installed APK SHA-256 + `libvelvet_engine.so` + `assets/licenses/`, display modes & HDR flags, `media.audio_policy` / `media.audio_flinger` formats (`AC3`, `E_AC3`, `DTS`, `DTS_HD`, `TrueHD`), hardware `media_codecs*.xml` decoders (HEVC/AV1/DV), `dumpsys meminfo` (`TOTAL PSS`, `GL mtrack`), `VelvetPerf` / `VelvetState` / `VelvetEngineView` (`etc2=true`) logcat telemetry, crash/ANR audit, optional D-pad browse sweep (`--allow-input`) |
| **LG webOS (SSH + Luna + CDP)** | Luna `getSystemInfo` / `soundOutput` / HDR & optical hardware config, byte-for-byte SHA-256 bundle parity against the bundle this checkout would install, stale-renderer detection (`handlesRelaunch` check), Velvet v3 Nap × Oxblood CSS tokens & loaded WOFF2 fonts, Wasm32 SIMD and the reported ABI version, cold-launch Brain URL persistence (`velvet_brain_url_v2`, `velvet_brain_id_v2`), Starfish `<video>.canPlayType` codec matrix, renderer `VmRSS`, zero JS exceptions, optional silent D-pad + pointer modality-latch + `rAF` / `longtask` sweep (`--allow-input`) |

## Sanitized Reporting

Markdown reports (`--markdown-out`) and default JSON stdout automatically redact RFC1918/CGNAT/Tailscale IPv4 addresses (`<lan-host>`), home directory paths (`/home/user/`), and secret/stream-URL keys (`<redacted>`) so reports can be attached directly to GitHub issues or PRs.

## Living-Room Eyes/Ears Checks (Human Sign-Off)

Hardware telemetry verifies codecs, HAL passthrough formats, `VET2` compression, frame pacing, memory, and UI state transitions, while the following physical checks require human confirmation in the living room:

- **TV picture-mode badge:** Confirm TV displays `HDR10` or `Dolby Vision` banner on 4K HDR/DV P8 direct play and switches refresh rate (`24p`) cleanly when Match Frame Rate is enabled.
- **AVR / soundbar display:** Confirm optical S/PDIF shows Dolby Digital (`AC-3`) / `DTS 5.1` and HDMI eARC receiver shows `Dolby TrueHD` / `DTS-HD MA` / `DD+ Atmos` with zero lip-sync drift.
- **LG Magic Remote ergonomics:** Confirm physical pointer wake/sleep, wheel scroll, and Back button feel natural from the couch.

### NVIDIA Shield TV and digital audio

1. Record the Android version, Shield codename and HDMI chain. Check the [device profile](../client-tv/android/README.md#device-profiles) against the highest supported display mode. Try a 1080p display and a 4K display with a 1080p interface.
2. On an SDR display, verify that the Shield profile reports neither HDR10 nor Dolby Vision. On an HDR10-only display, expect HDR10 alone. On a 2019 Tube (`sif`) or Pro (`mdarcy`), direct-play known Dolby Vision Profile 5 and Profile 8.1 clips on a Dolby Vision display. Confirm the TV’s Dolby Vision badge and correct colors for each. On 2015 (`foster`) and 2017 (`darcy`) units, verify that Dolby Vision stays off even on a Dolby Vision display.
3. Set both Velvet audio output and Android surround sound to Auto. With a compatible HDMI receiver or eARC chain, check the `VelvetState` event `audio_route_resolved` for `source=probed` and `resolved=hdmi_earc`. Play separate TrueHD and DTS-HD MA tracks and verify both formats on the receiver. On the full-size models, also seek through a high-bitrate UHD remux and check for stalls or audio drift.
4. With an optical S/PDIF output and confirmed AC-3 or DTS passthrough, expect `optical_spdif`. Play each supported format and verify the receiver’s 5.1 indicator. Expect `stereo_pcm` on ARC, on HDMI or eARC without lossless passthrough (including DD+ Atmos with AC-3), and with competing HDMI and optical outputs before API 33.
5. Connect Bluetooth headphones, check for stereo, then disconnect and confirm the digital profile returns. Repeat with an explicit Velvet override and verify it survives the route change. Restore the original settings.

### Household profiles and Release Radar

Use two test profiles, two TVs with different capabilities and a short local
season with known tracks. Repeat the remote checks on Android TV, Fire TV and
LG webOS. On LG, check the pointer as well as the D-pad and confirm the shell
and both Wasm builds report ABI v3.

1. Give each TV a different default. Change viewers on one, put it to sleep
   and wake it. Check that the defaults, Saved titles and resume positions
   stay independent.
2. Open **Watching** during playback. Cancel once and check that the picture
   and sound continue. Then choose **Stop and switch**. The first viewer
   should keep the final position. Repeat a handoff to the phone and back.
3. Start **Guest night**, play for at least two minutes and stop. Check that
   neither profile gained a title, a resume point or a remembered print.
4. Follow a whole season. Check **Newly Ready** against each TV’s actual
   decoder and audio output. Verify the episode, audio and captions at
   playback and at the next episode. Take the only eligible file for one
   episode out of the test library and rescan. The confirmation should clear.
5. Leave a bookmark in the followed season, then watch another season of
   the same show. On **Newly Ready**, try both Play and Select. Verify that
   the episode, source picker and resume time belong to the followed season.
   Repeat with a later anime part. **Continue Watching** should still offer
   the other bookmark until you start playback. Remove the show from the
   test profile’s history and choose **Undo**. Try Resume immediately, then
   again after Home refreshes. Check both episodes keep their own positions.
6. Use **Exact** with a missing episode and verify the automatic choice
   stops. Try **Balanced** with a matching substitute, then **Flexible** with
   a lower resolution. Check the manual source picker in each case.

Record the client builds, TV model, sound output, file formats and observed
results. Keep real names, local addresses and provider links out of reports.
