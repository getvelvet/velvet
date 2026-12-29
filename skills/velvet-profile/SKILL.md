---
name: velvet-profile
description: Collect a read-only, strictly redacted hardware and environment dossier (velvet-profile-v1) for unsupported OSes, NAS boxes, network topologies, TVs, audio chains, or codec/media quirks so Velvet maintainers can build and test native support against real setups.
license: AGPL-3.0-only
compatibility: Read-only shell inspection on Linux, macOS, Windows, or NAS hosts. Optional read-only TV capability inspection over ADB (Android TV / Fire TV) or SSH (LG webOS).
metadata:
  author: getvelvet
  repository: https://github.com/getvelvet/velvet
---

# Velvet environment & hardware profiler

You are profiling a user's machine, network, TV, or media setup so the **Velvet** maintainers can build and test real support for hardware or platforms they don't physically own.

**This skill is strictly read-only.** Do not install packages, edit configs, patch Velvet source code, or hack around unsupported platforms. Your output is one clean, sanitized **`velvet-profile-v1` dossier** (a short Markdown summary + a structured JSON block) that the user reviews before posting to a GitHub issue.

Repo: https://github.com/getvelvet/velvet
Setup skill (for supported setups): [`velvet-setup`](https://getvelvet.tv/SKILL.md)

---

## Presentation & voice

Keep the session calm, transparent, and respectful of the user's machine and privacy.

- **Opening card:** Print this compact fenced `text` card (keep every line ≤ 58 chars) at the start so the user knows this is a read-only, secret-free profiling run:

```text
╭────────────────────────────────────────────────────╮
│  velvet  ·  environment profiler (v1)              │
│  read-only · zero secrets · review before sharing  │
╰────────────────────────────────────────────────────╯
```

- **Ask what to profile (if the user hasn't already said):**

```text
What part of your setup should I profile?
  1. Host / Brain machine (unsupported OS, NAS, Docker/LXC, arch)
  2. Network & discovery (mDNS, VLANs, VPN/WSL adapters, firewall)
  3. TV / streaming box & audio (codecs, HDR/DV, eARC/optical)
  4. Media source or failing file (Jellyfin/Plex/WebDAV/NAS/ffprobe)
  5. Everything above (full setup profile)
```

- Run only the modules the user needs (plus existing `velvet-brain doctor --json` if `velvet-brain` is installed).
- Always explain in one sentence before probing a TV over ADB/SSH or inspecting a sample media file.

---

## Step 0 — The Golden Secret & Privacy Rule (non-negotiable)

People paste these dossiers into **public GitHub issues**. A single leaked token or personal path is worse than an incomplete report.

### Never read or run
- **Never** read, print, hash, or inspect `secrets.toml`, `admin.token`, `first-run-setup.url`, `.env`, SSH private keys, browser cookies, or Stremio addon URLs.
- **Never** ask the user for API keys, passwords, tokens, or addon URLs.
- **Never** open `velvet.db` read-write while `velvet-brain` runs (use the CLI/MCP/HTTP API, or read-only `sqlite3 "file:velvet.db?mode=ro"` if ever needed).
- **Never** run `env` / `printenv` / `docker inspect` dumps into output (they routinely contain tokens).

### Mandatory redaction before showing the dossier
Scrub every field of the output before presenting it:

| Sensitive value | Replace with |
| --- | --- |
| OS username / home directory (`/home/alice`, `/Users/alice`, `C:\Users\alice`) | `<user>`, `<home>` |
| Machine hostnames & `.local` names | `<host>` |
| Public IPs, Tailscale IPs (`100.x.y.z`), `.ts.net` tailnet names | `<redacted-public-ip>`, `<tailscale-ip>`, `<tailnet>` |
| LAN IPs | Keep subnet class only (`192.168.x.x`, `10.x.x.x`) and boolean `same_subnet` |
| MAC addresses, Wi-Fi SSIDs/BSSIDs, device serial numbers, Android IDs | Omit or `<redacted>` |
| Personal folder names, movie/show titles, filenames | Synthetic structure only (`<media-root>/<Title (Year)>/<sample.mkv>`) |
| `ffprobe` metadata (`filename`, `tags.title`, `tags.comment`, etc.) | Strip `filename` and all free-text `tags` |

### User review gate
Before the user copies or shares anything:
1. Double-check the entire rendered dossier against the redaction table above.
2. Present the exact Markdown + JSON dossier to the user and explicitly ask them to glance over it before posting.
3. **Never** file a GitHub issue, upload a gist, or send the dossier anywhere without the user's explicit go-ahead.

---

## Module A — Host / Brain runtime

Inspect OS, kernel, CPU architecture, libc, init system, container/NAS environment, `ffmpeg`, and media filesystem type.

### Linux / NAS / BSD / macOS

```bash
uname -srm
cat /etc/os-release 2>/dev/null | grep -E '^(ID|ID_LIKE|VERSION_ID|PRETTY_NAME)=' || sw_vers 2>/dev/null
ldd --version 2>&1 | head -n 1
ps -p 1 -o comm= 2>/dev/null
# Appliance / container markers (boolean checks only)
for marker in /etc/synoinfo.conf /etc/unraid-version /etc/truenas-version /proc/1/cgroup /.dockerenv /run/systemd/system; do
  [ -e "$marker" ] && echo "present:$marker"
done
command -v docker >/dev/null && docker info --format 'docker={{.ServerVersion}} os={{.OSType}} arch={{.Architecture}}' 2>/dev/null
command -v podman >/dev/null && podman --version 2>/dev/null
command -v ffmpeg >/dev/null && ffmpeg -version 2>/dev/null | head -n 1
command -v ffmpeg >/dev/null && ffmpeg -hide_banner -hwaccels 2>/dev/null
```

Memory & CPU count (no serials):
- Linux: `nproc && awk '/MemTotal/ {print $2 " kB"}' /proc/meminfo`
- macOS: `sysctl -n hw.ncpu hw.memsize machdep.cpu.brand_string`

If the user has a media mount path that fails or behaves oddly, check **filesystem type only** (never list files):
- Linux: `df -PT "<path>" | awk 'NR==2 {print $2}'`
- macOS: `df -T "<path>" | awk 'NR==2 {print $1}'` (or `stat -f '%T' "<path>"`)

### Windows (PowerShell)

```powershell
[System.Environment]::OSVersion.VersionString
$env:PROCESSOR_ARCHITECTURE
(Get-CimInstance Win32_OperatingSystem | Select-Object Caption, Version, OSArchitecture) | ConvertTo-Json -Compress
[Math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB, 1)
Get-Command docker, ffmpeg, adb, tailscale, velvet-brain -ErrorAction SilentlyContinue | Select-Object Name
if (Get-Command ffmpeg -ErrorAction SilentlyContinue) { ffmpeg -version | Select-Object -First 1 }
```

For a local/network media root on Windows, report drive type only (`Fixed`, `Removable`, `Network` via `Get-PSDrive` / `Get-Volume`, no UNC server names or share paths).

---

## Module B — Network & discovery shape

Capture why discovery, `lan_url` selection, or firewall traversal might fail — without recording real IPs, MACs, or hostnames.

- **Interface shape:** Count active non-loopback interfaces and classify their kinds (`ethernet`, `wifi`, `bridge`, `docker`, `vpn`, `tailscale`, `wsl`, `hyperv`, `virtual`). Note whether multiple active interfaces exist.
- **mDNS availability:**
  - Linux: `systemctl is-active avahi-daemon systemd-resolved 2>/dev/null`
  - macOS: `pgrep -x mDNSResponder >/dev/null && echo "mDNSResponder:running"`
  - Windows: check `velvet-brain doctor --json` `firewall` field if installed, or `(Get-NetConnectionProfile).NetworkCategory` (`Private` vs `Public`).
- **Firewall tool present (do not dump full rulesets):**
  - Linux: check presence/active status of `ufw`, `firewall-cmd`, `nft`, `iptables`.
  - macOS: `/usr/libexec/ApplicationFirewall/socketfilterfw --getglobalstate 2>/dev/null`
- **Topology questions (ask the user in 1 line if unclear):** Are the Brain host and TV on the same Wi-Fi/LAN subnet, or separated by VLANs / mesh guest Wi-Fi / reverse proxy / Docker bridge?

---

## Module C — TV & playback hardware

This is the highest-leverage data for Velvet's native TV clients and Goose stream ranker.

### C1. Android TV / Google TV / Fire TV (read-only over ADB)

Ask before running `adb connect <tv-ip>:5555`. Once connected, collect **only** hardware/OS/display/codec/audio capabilities — strip serials, MACs, accounts, and package lists:

```bash
# Device & OS identity (no ro.serialno, no build fingerprint user data)
adb -s "$TV" shell getprop ro.product.manufacturer
adb -s "$TV" shell getprop ro.product.model
adb -s "$TV" shell getprop ro.product.device
adb -s "$TV" shell getprop ro.product.board
adb -s "$TV" shell getprop ro.hardware
adb -s "$TV" shell getprop ro.build.version.release
adb -s "$TV" shell getprop ro.build.version.sdk
adb -s "$TV" shell getprop ro.product.cpu.abilist
adb -s "$TV" shell getprop ro.config.low_ram
adb -s "$TV" shell awk '/MemTotal/ {print $2 " kB"}' /proc/meminfo

# Display: resolution, refresh rates, HDR capabilities
adb -s "$TV" shell dumpsys display | grep -E 'mActiveDisplayMode|supportedModes|hdrCapabilities|supportedHdrTypes|DisplayModeRecord' | head -n 40

# MediaCodec hardware/software video & audio decoders
adb -s "$TV" shell dumpsys media.player | grep -E 'MediaCodec|video/(hevc|av01|dolby-vision|avc|vp9)|audio/(ac3|eac3|eac3-joc|true-hd|vnd\.dts|opus|mp4a|flac)' | head -n 80

# Audio output routing & HDMI/optical EDID encodings
adb -s "$TV" shell dumpsys audio | grep -E 'AUDIO_DEVICE_OUT|encod|formats=|HDMI|SPDIF|ARC|EARC|surround' | head -n 60
```

If `dumpsys media.player` doesn't list codecs on newer Android TV builds, check `adb -s "$TV" shell cmd media_player list` or `/vendor/etc/media_codecs*.xml` (codec `<MediaCodec name=... type=...>` lines only — never dump unrelated vendor files).

### C2. LG webOS TV (read-only over SSH)

Ask before connecting via SSH (`~/.config/velvet/webos_tv_key` or user-provided key path). Run read-only system info queries only (never copy or print keys):

```bash
ssh -i "$KEY" -p 9922 prisoner@"$TV_IP" \
  "luna-send -n 1 luna://com.webos.service.tv.systemproperty/getSystemInfo '{\"keys\":[\"modelName\",\"firmwareVersion\",\"sdkVersion\",\"boardType\",\"UHD\"]}'"
```

Also ask the user for the exact LG model year/series, webOS version, and audio wiring.

### C3. Other TVs & streaming boxes (Apple TV, Samsung Tizen, Roku, Hisense/VIDAA, PlayStation, etc.)

Ask the user for:
- Exact TV / box model and OS version
- Audio chain: `tv_speakers` | `optical_spdif` | `hdmi_arc` | `hdmi_earc` | `avr_direct` (plus soundbar/AVR brand & model if relevant)
- HDR support (`SDR`, `HDR10`, `HDR10+`, `Dolby Vision`)
- Optional read-only LAN service-type check (service types only, e.g. `_airplay._tcp`, `_googlecast._tcp`, `_webos._tcp` — never record device names or IPs).

---

## Module D — Media source & codec shape

Only run when the user is profiling an unsupported media server, folder layout, or a file that fails playback / audio / subtitles.

- **Server software & version:** e.g. Jellyfin 10.10.x, Plex Media Server 1.41.x, Emby 4.8.x, Synology WebDAV, rclone WebDAV, SMBv3 / NFSv4 mount.
- **Directory layout shape (synthetic only):** e.g. `<root>/<Movie (Year)>/<Movie (Year) - 2160p Remux.mkv>` with sidecar `.srt` / `.ass` or `Featurettes/`.
- **Single-file codec probe (when a specific file fails):** Ask before running `ffprobe`, and strip `filename` and `tags` immediately:

```bash
ffprobe -v error \
  -show_entries format=format_name,duration,bit_rate:stream=index,codec_type,codec_name,codec_tag_string,profile,level,width,height,pix_fmt,color_space,color_transfer,color_primaries,r_frame_rate,channels,channel_layout,sample_rate \
  -of json "<sample-file>"
```

Confirm the output contains **zero** `filename`, `title`, or free-text `tags` fields before copying it into the dossier.

---

## Module E — Existing Velvet state (when `velvet-brain` is installed)

If `velvet-brain` is already installed, run `velvet-brain doctor --json` (or `docker compose exec velvet velvet doctor --json`). `doctor` never prints secrets, but **still scrub** `lan_url`, `tailscale_url`, `tailscale_name_url`, local library paths, and user home paths before copying into the dossier. Keep:
- `version`, install kind (`binary` / `docker` / `source`), service manager
- `plugins[]` (id + roles)
- `slots[]` (`slot` + `status` only)
- `devices[]` (`device_kind`, `profile`, `telemetry`, `last_error` — strip device friendly names if personal)
- Any `next_steps` or error codes

---

## Output format — `velvet-profile-v1`

Present **both** a brief human-readable summary and one fenced `json` block conforming to `velvet-profile-v1` (omit any module object that wasn't profiled by setting it to `null`):

````markdown
### Velvet environment profile (`velvet-profile-v1`)

- **Goal / blocker:** <one sentence: what isn't working or isn't supported yet>
- **Host:** <OS / distro / arch / runtime>
- **Screens & audio:** <TV model(s) + OS + audio wiring>
- **Sources:** <local / adapter / provider summary>
- **Redaction check:** Verified — no keys, tokens, addon URLs, hostnames, serials, public/Tailscale IPs, or personal paths included.

```json
{
  "schema": "velvet-profile-v1",
  "captured_at": "YYYY-MM-DD",
  "scope": ["host", "network", "tv", "media"],
  "goal": "<short description of unsupported setup or playback issue>",
  "host": {
    "os": "linux | macos | windows | freebsd | other",
    "distro": "<e.g. synology-dsm-7.2, truenas-scale-24.10, ubuntu-24.04>",
    "kernel": "<uname -r>",
    "arch": "<x86_64 | aarch64 | armv7l | ...>",
    "libc": "<glibc 2.39 | musl 1.2 | n/a>",
    "init_system": "<systemd | launchd | schtasks | openrc | syno-pkg | container | unknown>",
    "appliance": "<none | synology | truenas | unraid | proxmox-lxc | wsl2 | other>",
    "container_runtime": "<none | docker 27.x | podman 5.x>",
    "ram_gb": 16,
    "cpu_cores": 4,
    "ffmpeg": {
      "available": true,
      "version": "<e.g. 7.1>",
      "hwaccels": ["vaapi"]
    },
    "media_fs_types": ["zfs", "nfs4"]
  },
  "network": {
    "interface_kinds": ["ethernet", "docker", "tailscale"],
    "multiple_active_interfaces": true,
    "mdns_daemon": "<avahi-daemon:active | mDNSResponder:running | windows-native | unknown>",
    "firewall": "<ufw:active | firewalld:inactive | windows-private | unknown>",
    "same_subnet_as_tv": true,
    "topology_notes": "<e.g. host networking in Docker, or VLAN split between NAS and TV>"
  },
  "tv": {
    "platform": "android_tv | fire_tv | webos | tvos | tizen | roku | vidaa | other",
    "manufacturer": "<e.g. Amazon, Sony, LG, Nvidia>",
    "model": "<e.g. AFTMM, BRAVIA 4K VH2, OLED65C3>",
    "os_version": "<e.g. Fire OS 7 / Android 9, webOS 23>",
    "api_level": 28,
    "abis": ["armeabi-v7a"],
    "low_ram": true,
    "ram_mb": 1536,
    "display": {
      "active_mode": "3840x2160@60",
      "hdr_types": ["HDR10", "HLG", "DolbyVision"]
    },
    "video_decoders": [
      { "mime": "video/hevc", "hardware": true, "codec": "<decoder name>" }
    ],
    "audio_decoders": [
      { "mime": "audio/eac3", "hardware": false, "codec": "<decoder name>" }
    ],
    "audio_chain": {
      "wiring": "tv_speakers | optical_spdif | hdmi_arc | hdmi_earc | avr_direct | unknown",
      "sink_model": "<optional soundbar/AVR model>",
      "reported_encodings": ["AC3", "DTS", "PCM_16BIT"]
    }
  },
  "media": {
    "source_kind": "local | jellyfin | plex | webdav | emby | stremio_addon | debrid | other",
    "server_version": "<optional server software + version>",
    "layout_pattern": "<synthetic layout pattern, no real titles>",
    "sample_probe": null
  },
  "velvet": {
    "installed": false,
    "version": null,
    "install_kind": null,
    "loaded_plugin_roles": [],
    "slot_statuses": {},
    "last_error": null
  }
}
```
````

---

## Closing handoff

After printing the dossier, finish with this compact card (≤ 58 chars wide) and ask the user to review the redacted block before copying it into GitHub:

```text
╭────────────────────────────────────────────────────╮
│  velvet  ·  profile ready for review               │
├────────────────────────────────────────────────────┤
│  1. Glance over the JSON above to confirm nothing  │
│     personal slipped through.                      │
│  2. Paste it into a Velvet GitHub issue:           │
│     github.com/getvelvet/velvet/issues/new/choose  │
│     · Unsupported OS / NAS / platform →            │
│       "Unsupported setup or platform profile"      │
│     · TV / codec / HDR / audio issue →             │
│       "Hardware, codec, or audio compatibility"    │
╰────────────────────────────────────────────────────╯
```
