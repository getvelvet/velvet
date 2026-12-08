---
name: velvet-setup
description: Install, configure, verify, and repair Velvet (self-hosted velvet-brain streaming server + Android TV / Fire TV client) for a user end to end, without ever handling their API keys. Use when the user asks to install, set up, upgrade, troubleshoot, or connect a TV to Velvet or velvet-brain.
---

# Velvet setup playbook

You are setting up **Velvet** for a user: a headless brain (`velvet-brain`) that runs on an always-on
machine on their network, plus a TV app that finds the brain automatically. You're done when:

1. `velvet-brain` runs as a background service (systemd, launchd, Task Scheduler, or Docker) and survives reboots.
2. `doctor` reports at least **one catalog** and **one debrid** provider with status `ok`.
3. At least one TV shows up in the device list.
4. A test resolve returns ranked, playable candidates.

Reference for every command, JSON shape, MCP tool, and error format: [`docs/AGENT-SETUP.md`](https://github.com/getvelvet/velvet/blob/master/docs/AGENT-SETUP.md)
(also at `docs/AGENT-SETUP.md` in a checkout).
Repo: https://github.com/getvelvet/velvet

---

## Step 0 — The Golden Secret Rule

> **Never ask the user to paste a Real-Debrid, Premiumize, TorBox, AllDebrid, TMDb, Trakt, MDBList,
> or any other credential into the chat.** Not "just this once", not "redacted", not in a file you
> then read.

Credentials reach the brain through exactly two channels, both of which keep them out of your context:

| Provider kind | Channel | Command |
| --- | --- | --- |
| OAuth device code (`realdebrid`, `trakt`) | User approves on the provider's site with a short code | `velvet-brain auth <provider> --json` |
| API key (`tmdb`, `premiumize`, `torbox`, `alldebrid`, `mdblist`) | User pastes into the brain's own web page | `velvet-brain setup-url --json` → `/remote#setup?token=…` (token in the `#` fragment only) |
| Custom Stremio addon URL (AIOStreams, Comet, MediaFusion, Torrentio) | Same web page ("Stream sources"), or the user runs `velvet-brain addon add <id>` and pastes into its hidden prompt | `velvet-brain setup-url --json` |

Addon URLs are credentials too: they embed debrid keys in the path. Never ask for one, never run
`addon add` with a URL you were given, and never echo one back. `doctor` reports each addon by id,
label, origin, and status, which is all you need.

Also:

- Never `cat`, `grep`, print, copy, or upload `secrets.toml`. `doctor` tells you everything you need
  (configured / ok / invalid) without values.
- Never print or copy `<data_dir>/admin.token`. The CLI and `velvet-brain mcp` read it themselves
  (see Ground rules).
- Never put keys in command-line arguments, environment variables, compose files, or shell history on
  the user's behalf. No `velvet-brain` flag takes a secret (`--token`, `--setup-token`, and
  `--client-secret` no longer exist). Credentials for a remote brain come from environment variables
  the **user** sets: `VELVET_ADMIN_TOKEN`, `VELVET_BEARER_TOKEN` (or `VELVET_TOKEN`),
  `VELVET_SETUP_TOKEN`, and `VELVET_TRAKT_CLIENT_SECRET`.
- Setup links carry their token after `#` (`/remote#setup?token=…`), so it never reaches a server log.
  The web remote ignores old `?setup_token=…` links; mint a fresh one instead.
- If the user pastes a key anyway: don't repeat it, don't use it. Tell them it's now in the chat
  transcript, suggest rotating it at the provider, and hand them a setup URL for the new one.

## Ground rules

- **Use `--json` everywhere** and parse the output. Don't scrape human text.
- **Everything is idempotent.** `init`, `doctor`, `service install`, and `docker compose up` are safe
  to re-run. Never delete `config/`, `data/`, `velvet.toml`, or `secrets.toml` to "start fresh".
- **Ask before** installing system packages, using `sudo`, creating services, opening firewall ports,
  or installing an app on a TV. Explain what and why in one sentence.
- **Prebuilt beats source.** Install a release binary or the Docker image. Build from source only if
  the user explicitly wants a development setup.
- **Run `velvet …` on the brain host** (or through `docker compose exec`), as the same user as the
  brain. Every time the brain starts it writes a new random admin token to `<data_dir>/admin.token`
  (mode `0600`, or on Windows readable only by your account). The CLI and `velvet-brain mcp` read it automatically when they target the local
  brain; `setup-url`, `doctor`, diagnostics, and `/api/v1/admin/reload` need it. Coming from loopback
  alone doesn't grant admin access, and proxied requests never do. From another machine the user
  exports `VELVET_ADMIN_TOKEN` (or, on a `require_auth` brain, a paired `VELVET_BEARER_TOKEN`) and
  you add `--brain http://<host>:7420`.
- If the user's agent host supports MCP, registering `velvet-brain mcp` gives you typed tools for
  steps 3–6 (`velvet_doctor`, `velvet_start_device_auth`, `velvet_test_resolve`, …). See
  [docs/AGENT-SETUP.md § MCP server](https://github.com/getvelvet/velvet/blob/master/docs/AGENT-SETUP.md#mcp-server). The CLI path below works everywhere.

---

## Step 1 — Inspect the host and install

```bash
uname -sm                              # OS + arch
command -v docker && docker info --format '{{.ServerVersion}}' 2>/dev/null
command -v velvet-brain && velvet-brain doctor --json 2>/dev/null | head -c 400
```

On Windows, in PowerShell:

```powershell
$env:PROCESSOR_ARCHITECTURE                     # AMD64 = x64
Get-Command velvet-brain -ErrorAction SilentlyContinue
velvet-brain doctor --json 2>$null
```

If `velvet-brain` is already installed and healthy, skip to Step 3 (it's an upgrade or repair).

Pick **one** install path:

| Host | Recommended path | Why |
| --- | --- | --- |
| Linux x86_64 / arm64 with Docker running | **Docker Compose** (host networking) | Isolated, one-command upgrades, mDNS works |
| Linux x86_64 / arm64 without Docker | **Prebuilt binary** + systemd user service | Small, no daemon |
| macOS (Apple silicon or Intel, macOS 11+) | **Prebuilt binary** + launchd | Docker Desktop can't pass mDNS to the LAN, so TVs wouldn't auto-discover |
| Windows 10 / 11 x64 | **Prebuilt binary** + Task Scheduler | Native `velvet-brain.exe`, zero admin rights, mDNS & local libraries work |
| Windows on ARM | Docker Desktop with `ports: ["7420:7420"]` | No prebuilt ARM64 Windows binary yet |
| 32-bit ARM | Build from source (ask first) | No prebuilt binary |

### 1a. Prebuilt binary (Linux / macOS)

Recommended one-liner (verifies SHA-256 against `SHA256SUMS.txt`, handles Rosetta shells on Apple silicon, strips `com.apple.quarantine` if present, never uses `sudo`):

```bash
curl -fsSL https://getvelvet.tv/install.sh | bash
```

Or run the equivalent steps directly:

```bash
(
  set -euo pipefail
  os="$(uname -s)"; arch="$(uname -m)"
  if [ "$os" = Darwin ] && [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
    arch=arm64
  fi
  case "$os $arch" in
    "Linux x86_64")            target=x86_64-unknown-linux-gnu ;;
    "Linux aarch64"|"Linux arm64") target=aarch64-unknown-linux-gnu ;;
    "Darwin arm64")            target=aarch64-apple-darwin ;;
    "Darwin x86_64")           target=x86_64-apple-darwin ;;
    *) echo "no prebuilt binary for $os $arch"; exit 1 ;;
  esac
  base=https://github.com/getvelvet/velvet/releases/latest/download
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  cd "$tmp"
  curl -fsSL --globoff -o "velvet-brain-$target.tar.gz" -- "$base/velvet-brain-$target.tar.gz"
  curl -fsSL --globoff -o SHA256SUMS.txt -- "$base/SHA256SUMS.txt"
  grep -E "^[0-9a-fA-F]{64}[[:space:]]+[*]?velvet-brain-$target.tar.gz\$" SHA256SUMS.txt | (sha256sum -c - 2>/dev/null || shasum -a 256 -c -)
  tar xzf "velvet-brain-$target.tar.gz"
  mkdir -p ~/.local/bin ~/.local/share/velvet/plugins ~/.config/velvet
  install -m 0755 "velvet-brain-$target/velvet-brain" ~/.local/bin/velvet-brain
  ln -sf velvet-brain ~/.local/bin/velvet
  cp "velvet-brain-$target"/plugins/*.component.wasm ~/.local/share/velvet/plugins/
  cp "velvet-brain-$target/velvet.example.toml" ~/.local/share/velvet/
)
```

Make sure `~/.local/bin` is on `PATH`:
- macOS default (`zsh`): `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc && source ~/.zshrc`
- macOS `bash`: `~/.bash_profile`; Linux `bash`: `~/.bashrc`

For browser/phone **Watch Here** remuxing, install `ffmpeg` (`brew install ffmpeg` on macOS, `apt install ffmpeg` on Debian/Ubuntu). Linux binaries need glibc ≥ 2.28 (Debian 10+, Ubuntu 20.04+, Raspberry Pi OS Bullseye/Bookworm, RHEL/Alma/Rocky 8+); on older systems use Docker.

### 1b. Docker Compose (Linux)

```bash
git clone --depth 1 https://github.com/getvelvet/velvet.git ~/velvet   # or just download docker-compose.yml
cd ~/velvet
mkdir -p config data                      # create them yourself so they're owned by you, not root
VELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d
docker compose ps                         # wait for "healthy"
```

The container scaffolds `config/velvet.toml` + `config/secrets.toml` (mode `0600`) on first start.

### 1c. Prebuilt binary (Windows 10 / 11 x64)

```powershell
irm https://getvelvet.tv/install.ps1 | iex
```

The script verifies the download's SHA-256 and checks archive entries before unpacking, installs
`velvet-brain.exe` (and windowless `velvet-brainw.exe`) into `%LOCALAPPDATA%\Velvet\bin`, installs
bundled provider plugins into `%LOCALAPPDATA%\Velvet\plugins`, and adds the bin folder to the user
`PATH`. It never asks for administrator rights. If it reports `ffmpeg` is missing, ask first and
run `winget install Gyan.FFmpeg` (phone and browser playback needs it).

### Command prefix and data directory for the rest of this playbook

Below, `velvet …` and `<data_dir>` mean:

| Install | `velvet …` | `<data_dir>` (holds `admin.token`, `first-run-setup.url`) |
| --- | --- | --- |
| Binary (Linux / macOS) | `velvet-brain … --config ~/.config/velvet/velvet.toml` | `~/.local/share/velvet/data` |
| Binary (Windows) | `velvet-brain …` (defaults to `%APPDATA%\Velvet\velvet.toml`) | `%LOCALAPPDATA%\Velvet\data` |
| Docker | `docker compose exec velvet velvet …` (run from the compose directory) | `/data` in the container, `./data` on the host |

---

## Step 2 — Initialize and start the background service

### Binary (guided single command)

For interactive or agent onboarding after installing the binary, one idempotent command scaffolds
`velvet.toml` + `secrets.toml` (`0600`), configures absolute `data_dir` and `plugins_dir`, installs
and starts the OS background service (`systemd` / `launchd` / Task Scheduler), checks optional `ffmpeg`,
and mints a fresh `/remote#setup?token=…` link (plus a terminal QR code in interactive mode):

```bash
velvet-brain setup --non-interactive --json
```

(Pass `--no-service` to skip service installation, or run `velvet-brain setup` interactively on a terminal.)

Or run the individual steps explicitly:

```bash
velvet-brain init --config ~/.config/velvet/velvet.toml --json
velvet-brain config set brain.plugins_dir "$HOME/.local/share/velvet/plugins" --config ~/.config/velvet/velvet.toml --json
velvet-brain config set brain.data_dir    "$HOME/.local/share/velvet/data"    --config ~/.config/velvet/velvet.toml --json
velvet-brain service install --print-only --config ~/.config/velvet/velvet.toml   # show the user what will be installed
velvet-brain service install --config ~/.config/velvet/velvet.toml                # systemd (Linux) or launchd (macOS), auto-detected
```

`init` reports the detected LAN and Tailscale URLs. Manage the service anytime with
`velvet-brain service status`, `velvet-brain service restart`, or `velvet-brain service uninstall`.

- **Linux:** keep the user service alive after logout with `loginctl enable-linger "$USER"` (ask first; some distros need `sudo`).
- **macOS:** the LaunchAgent starts automatically at login (`~/Library/LaunchAgents/dev.bread.velvet.brain.plist`), logs to `~/Library/Logs/velvet/brain.log`, and includes `/opt/homebrew/bin` and `/usr/local/bin` on `PATH` so Homebrew `ffmpeg` and `adb` work out of the box. Approve macOS's **Local Network** prompt when shown, disable automatic system sleep on an always-on Mac (System Settings → Energy / Battery), and enable automatic login on headless Macs (note: FileVault disables automatic login).

On a brand-new install the brain writes a one-time setup link (valid 30 minutes) to
`<data_dir>/first-run-setup.url` (mode `0600`) instead of printing it in the logs. The brain revokes
it and deletes the file automatically once setup completes. You don't need it: `velvet setup-url
--json` (Step 3) always mints a fresh link.

### Binary (Windows)

```powershell
velvet-brain init --json
velvet-brain service install --print-only     # show the user the Task Scheduler XML before registering
velvet-brain service install --json           # Task Scheduler task \Velvet\VelvetBrain, zero admin rights
velvet-brain service status --json
```

The task starts `velvet-brainw.exe` (no console window) each time the user signs in and keeps it
running while the screen is locked. Logs live at `%LOCALAPPDATA%\Velvet\logs\velvet-brain.log`.

### Docker

Already running from Step 1b. `init` ran automatically; re-run it any time with
`docker compose exec velvet velvet init --json`.

### Check

```bash
curl -fsS http://127.0.0.1:7420/health
```

Windows PowerShell: `curl.exe -fsS http://127.0.0.1:7420/health` (in PowerShell, `curl` is an alias for `Invoke-WebRequest`).

If it fails: Linux `journalctl --user -u velvet-brain -n 50`; macOS `tail -n 50 ~/Library/Logs/velvet/brain.log` (or `velvet-brain service status`); Windows `velvet-brain service status --json` and `%LOCALAPPDATA%\Velvet\logs\velvet-brain.log`; Docker `docker compose logs --tail 50 velvet`.

---

## Step 3 — Doctor, then providers (secret-safe)

```bash
velvet doctor --json --probe
```

Read these fields (full schema in the reference):

- `needs_setup` — `true` until the essentials are configured.
- `slots[]` — `{ slot, configured, status }`, where `status` is `missing | unchecked | ok | invalid | unreachable`.
- `plugins[]` — loaded provider plugins. An empty list means `brain.plugins_dir` is wrong; fix that first.
- `next_steps[]` — what the brain itself suggests doing next. Prefer it over guessing.

**Ready** = **TMDb** (`tmdb`, required for artwork, search, details, and trailers) **and** at least one
plugin-backed debrid slot (`realdebrid` or `premiumize`, or another debrid plugin installed in
`brain.plugins_dir`) with `status: "ok"`. Ask the user which debrid service they pay for; don't assume.

### Install playback plugins or add a stream source

Core release builds include TMDb, Trakt, and AniList. Check `scraper_plugin_installed` and
`debrid_plugin_installed` in doctor before setting up playback. Install the companion provider pack
from `https://github.com/getvelvet/provider-pack` (or a local archive the user already trusts) on the
Brain host using the service's config:

```sh
velvet-brain plugin install https://github.com/getvelvet/provider-pack/releases/latest/download/velvet-provider-pack.tar.gz --json
```

Use the command prefix and config path for the chosen install. `plugin list --json` shows files and
loaded roles. If the Brain is stopped, it loads the new components on the next start. For custom
Stremio streams, open the setup sheet and use **Stream Sources**. Debrid-mode addons can play through
the account configured in that addon.

### OAuth device code: Real-Debrid, Trakt

For non-blocking agent shells, start the session with `--no-wait` and poll after the user approves (or use
MCP `velvet_start_device_auth` / `velvet_poll_device_auth`):

```bash
velvet auth realdebrid --no-wait --json
# Relay verification_url and user_code to the user, then poll after interval_secs:
velvet auth poll realdebrid <session_id> --json
```

If you're running interactively in a terminal, `velvet auth realdebrid --json` waits and polls until
approval. On success the brain writes `secrets.toml` (`0600`) and hot-reloads. The token never passes
through you. (Real-Debrid also offers a permanent token at `https://real-debrid.com/apitoken` via
`/remote#setup` if the user prefers avoiding OAuth token expiry.)

Trakt also needs an application client ID and secret. The brain reads them from `secrets.toml` or
from `VELVET_TRAKT_CLIENT_ID` / `VELVET_TRAKT_CLIENT_SECRET`. There's no `--client-secret` flag; if
the user has their own Trakt app, they set the variable themselves.

### API keys: TMDb, Premiumize, TorBox, AllDebrid, MDBList

```bash
velvet setup-url --json
```

Give the user the returned `setup_url` (it looks like `http://<lan-ip>:7420/remote#setup?token=…` and
expires in 15 minutes). The token sits in the `#` fragment, which browsers never send to the server,
so keep the link exactly as returned. Don't rewrite it as `?setup_token=…`; the web remote rejects
that form. The user opens it on a phone or laptop on the same network, pastes keys into the brain's
own page, and the brain validates and stores them. Each slot's `docs_url` in
`GET /api/v1/setup/status` says where the user gets that key.

### Wait for ready

Poll `velvet doctor --json` every 10 seconds (up to ~15 minutes). If the setup token expired, mint a new
URL. If a slot comes back `invalid`, tell the user which one and send a fresh setup URL. If it's
`unreachable`, it's a network or provider outage, not a bad key.

---

## Step 4 — Connect TVs

The TV app discovers the brain over mDNS (`_velvet._tcp.local.`) on the same LAN, with no Google
services needed. Your job is just getting the APK onto the TV.

**Option A — sideload over ADB (you do it).** Needs `adb` on the host (Linux: `android-tools` /
`android-platform-tools`; macOS: `brew install --cask android-platform-tools`) and ADB debugging on the TV:

- Fire TV: Settings → My Fire TV → About → select the device name 7× → Developer options → **ADB debugging** on.
- Google TV / Android TV: Settings → System → About → select *Android TV OS build* 7× → Developer options → **USB debugging** (and *Network debugging* if shown) on.

```bash
curl -fsSLO https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk
velvet-brain tv discover --json                                   # finds TVs on the LAN
velvet-brain tv sideload 192.168.1.40 --apk ./velvet-tv.apk \
  --brain-url http://<brain-lan-ip>:7420 --json                   # user taps "Allow" on the TV the first time
```

`--brain-url` is optional but recommended: after installing, `sideload` hands the TV the brain's
address over ADB (the provisioning broadcast below), so the TV connects even where mDNS is blocked.
If the TV refuses it, `sideload` fails with `provision_failed` and the APK stays installed.

Run `tv` commands from a host with `adb`. The Docker image doesn't ship it, so Docker users can grab the
binary from Step 1a just for this, or use `adb connect <tv-ip>:5555 && adb install -r velvet-tv.apk`.

**Option B — no ADB (the user does it).** Fire TV: install **Downloader** from the Appstore, enable
*Install unknown apps* for it, and enter code `354 5682` (or the direct URL):

```
https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk
```

Google TV works the same way with Downloader or *Send Files to TV*.

Then the user opens Velvet on the TV. It should find the brain within a few seconds. Confirm:

```bash
velvet doctor --json | jq '.devices[] | {device_id, name, screen}'   # or MCP velvet_list_devices
```

If the TV doesn't appear (mDNS blocked), point it at the brain once over ADB. This works on release
builds at every supported Android level (API 28 through 34+), Fire TV included:

```bash
adb shell am broadcast -n dev.bread.velvet/.ProvisioningReceiver -a dev.bread.velvet.ACTION_PROVISION \
  -f 0x20 --es brain_url http://<brain-lan-ip>:7420
```

Success prints `Broadcast completed: result=-1` with `"ok":true` in the data. `result=0` means the TV
rejected the value (the data says why). `-f 0x20` lets the broadcast reach an app that hasn't been
opened yet. `--es brain_url auto` goes back to automatic discovery. Only the ADB shell can send this
broadcast; other apps on the TV can't. `velvet-brain tv sideload --brain-url` runs the same broadcast for you.

---

## Step 5 — Optional: history import and audio tuning

**Watch history** from Kodi (Red Light `watched.db`) or a Velvet JSON export. Always dry-run first:

```bash
velvet import redlight /path/to/watched.db --dry-run --json
velvet import redlight /path/to/watched.db --json
```

With Docker, the file has to be visible inside the container. Copy it into `./data/` first and pass
`/data/watched.db`.

**Audio profile.** Ask how the TV's sound is wired, then check what the TV reports:

```bash
velvet doctor --json | jq '.devices[] | {device_id, name, profile: .profile.audio_output, telemetry}'
```

| User's setup | Profile (`audio_output`) | Ranking effect |
| --- | --- | --- |
| Soundbar on **optical / TOSLINK** (common on Fire TV sticks into older bars) | `optical_spdif` (`OpticalSpdif`) | Prefers AC-3 / DTS / PCM; penalizes TrueHD and DD+-only releases that go silent or downmix |
| AVR / soundbar on **HDMI eARC/ARC** | `hdmi_earc` (`HdmiEarc`) | TrueHD Atmos, DTS-HD MA, DD+ all native |
| TV speakers / stereo | `stereo_pcm` (`StereoPcm`) | Clean stereo / AAC / AC-3 |

Telemetry hints: `last_error` mentioning an audio decoder, or `audio_codec` containing `eac3`/`truehd`
(Media3 reports MIME types such as `audio/eac3`, `audio/eac3-joc`, `audio/true-hd`, `video/hevc`) with no
sound on an optical setup → set the device profile to `optical_spdif` so future stream resolves pick
AC-3/DTS/PCM releases. Apply with MCP `velvet_set_device_audio_profile`, or on the brain host
(the profile route needs the admin token; process substitution keeps it out of `ps` and shell history):

```bash
curl -fsS -X POST http://127.0.0.1:7420/api/v1/devices/<device_id>/profile \
  -H @<(printf 'X-Velvet-Admin-Token: %s\n' "$(cat <data_dir>/admin.token)") \
  -H 'content-type: application/json' -d '{"audio_output":"optical_spdif"}'
```

On Windows PowerShell:

```powershell
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:7420/api/v1/devices/<device_id>/profile `
  -Headers @{ 'X-Velvet-Admin-Token' = (Get-Content -Raw "$env:LOCALAPPDATA\Velvet\data\admin.token").Trim() } `
  -ContentType 'application/json' -Body '{"audio_output":"optical_spdif"}'
```

---

## Step 6 — End-to-end verification

Prefer MCP `velvet_test_resolve`. Otherwise run a resolve directly. It scrapes and ranks without starting
playback:

```bash
curl -fsS -X POST http://127.0.0.1:7420/api/v1/streams/resolve -H 'content-type: application/json' -d '{
  "media_id": "movie:603", "ids": {"tmdb": 603, "imdb": "tt0133093", "trakt": null},
  "kind": "movie", "title": "The Matrix", "year": 1999, "season": null, "episode": null, "device_id": null
}' | jq '{elapsed_ms, candidates: (.candidates | length), auto_play: .auto_play.raw_title}'
velvet doctor --json | jq '{needs_setup, slots, recent_resolves: .recent_resolves[:1]}'
```

**Pass:** `candidates > 0`, `auto_play` is set, `needs_setup` is `false`, and the newest
`recent_resolves` entry has no `error`. Pass a real `device_id` to rank for that TV's codecs and audio path.

Finish with a short report: install path, service manager, brain URL(s) (LAN + Tailscale), providers
configured (names and status only), TVs connected, audio profiles, and how to open the phone remote
(`http://<brain-lan-ip>:7420/remote`).

---

## Away from home

When the user asks how to reach their home Velvet Brain while traveling (hotel, office, friend's place):

1. Run `velvet-brain doctor --json` (or `velvet_doctor` via MCP). Read `tailscale_url`, `tailscale_name_url`, and `tailscale.state`.
2. If `tailscale.state` is `"running"` and `tailscale_url` is set, answer in one message:
   *"Turn Tailscale on, on your phone or laptop, then open `<tailscale_url>/remote`."*
   Mention `https://getvelvet.tv/away` if they want a spare launcher or step-by-step refresher later.
3. If `tailscale.state` is `"stopped"` or `"not_found"`, offer to start or install Tailscale on the Brain host (ask first). No `velvet.toml` edit is required afterwards — Velvet auto-detects its Tailscale IP and exact MagicDNS `.ts.net` name automatically.
4. For optional HTTPS without `:7420`, use `tailscale serve --bg 7420` and `velvet-brain config set brain.tailscale_url https://<host>.<tailnet>.ts.net --json`.
5. If `brain.require_auth = true`, phones pair once on the away origin (ideally tested once at home from **Phone Pairing → Away from home**); TVs enroll with the 8-digit code in `<data_dir>/tv-pairing-code`.
6. Never suggest port-forwarding `7420` to the internet, and never send the user's Tailscale address to any third-party service.

---

## Troubleshooting

| Symptom | Likely cause | Fix |
| --- | --- | --- |
| TV/phone can't reach the brain | Host firewall | `sudo ufw allow 7420/tcp && sudo ufw allow 5353/udp` (or `firewall-cmd --add-port=7420/tcp --add-service=mdns --permanent && firewall-cmd --reload`). macOS: allow `velvet-brain` in System Settings → Network → Firewall. Windows: `velvet-brain doctor --json` reports `firewall` and prints the Private-profile `New-NetFirewallRule` commands for TCP 7420 and UDP 5353 (requires administrator PowerShell; ask first) |
| Windows: `doctor` shows a VPN/WSL/Hyper-V `lan_url` | Multiple network adapters | `velvet-brain config set brain.lan_url http://<pc-lan-ip>:7420 --json`, then `velvet-brain service restart` |
| TV never auto-discovers, but the URL works | mDNS blocked: guest Wi-Fi, AP/client isolation, mesh or VLAN split, Docker Desktop, or macOS Local Network privacy | Put TV and brain on the same main SSID/VLAN, use host networking (Linux Docker), allow `velvet-brain` under macOS System Settings → Privacy & Security → Local Network, or set the brain URL once on the TV (Step 4) |
| macOS: Watch Here unavailable when running as a service | `ffmpeg` missing or installed after the service started | `brew install ffmpeg && velvet-brain service restart` (verify with `velvet-brain doctor --json`) |
| macOS: Local library offline with `permission_denied` / `Operation not permitted` | macOS TCC blocked access to `~/Desktop`, `~/Documents`, `~/Downloads`, or `/Volumes/*` | Grant `velvet-brain` access in System Settings → Privacy & Security → Files & Folders (or Full Disk Access for external drives), then run `velvet-brain service restart` |
| macOS: Brain unreachable after Mac sits idle | macOS put the host to sleep | Disable automatic sleep in System Settings → Energy / Battery (Velvet re-announces mDNS and rescans local libraries automatically on wake) |
| macOS: `service install` fails over SSH with `no_gui_session` | No logged-in GUI session (`gui/<uid>`) | The plist is installed and loads at next GUI login; for headless Macs, enable automatic login (or run `velvet-brain serve` in a session) |
| Video plays, **no audio** on an optical soundbar | DD+/TrueHD over S/PDIF | Set the device to `optical_spdif` (Step 5) |
| Remote access away from home | Not exposed beyond the LAN (good) | See **Away from home** above: install/start Tailscale on the brain host and device, then open `<tailscale_url>/remote` (auto-detected by `velvet-brain doctor --json` and **Phone Pairing → Away from home**, or use `https://getvelvet.tv/away`). Only set `brain.tailscale_url` manually if you want custom HTTPS via `tailscale serve`. Never port-forward 7420 to the internet |
| `doctor` shows `plugins: []` | `brain.plugins_dir` points at the wrong place | Binary: `~/.local/share/velvet/plugins` (Linux/macOS) or `%LOCALAPPDATA%\Velvet\plugins` (Windows). Docker: built in at `/usr/share/velvet/plugins` |
| Slot `invalid` after paste | Wrong or revoked key | Fresh `setup-url`; ask the user to re-copy from the provider's account page |
| `setup-url`, `doctor`, or MCP fails with `401` / `SETUP_TOKEN_REQUIRED` | No admin token: CLI run as a different user or on another machine, `admin.token` not private, or the brain restarted since `VELVET_ADMIN_TOKEN` was exported | Run `velvet …` on the brain host as the brain's user (Docker: `docker compose exec`). Remotely, the user re-exports `VELVET_ADMIN_TOKEN` from the new `<data_dir>/admin.token`, or uses a paired `VELVET_BEARER_TOKEN` |
| Setup page asks for a token after opening an old link | Link used `?setup_token=…`, which is no longer accepted | Run `velvet setup-url --json` and send the fresh `#setup?token=…` link |
| `tv sideload … --brain-url` returns `provision_failed` | TV rejected the URL, or the app is too old to have the provisioning receiver | Check the URL is `http(s)://<brain-lan-ip>:7420`, install the latest APK, and retry the `am broadcast` from Step 4 |
| Slot `unreachable` | Provider outage or DNS/egress blocked | Retry later; check `curl -I https://api.themoviedb.org` from the host |
| Device code expired | User took longer than `expires_in_secs` | Re-run `velvet auth <provider> --json` |
| Container exits with code 73 | `./config` or `./data` not writable by the container user | `sudo chown -R $(id -u):$(id -g) config data`, then `VELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d` |
| `address already in use` on 7420 | Another brain or app holds the port | `ss -ltnp \| grep 7420` (Linux) / `lsof -i :7420` (macOS) / `Get-NetTCPConnection -LocalPort 7420` (Windows); stop the duplicate |
| APK install fails "signatures do not match" | Earlier build signed with a different key | Uninstall Velvet on the TV first, then install again (watch history lives on the brain, so nothing is lost) |

**Upgrades:** Docker `docker compose pull && docker compose up -d`. Binary (Linux, macOS, Windows):
run `velvet-brain update --check --json` to inspect, then `velvet-brain update --json` to download,
verify SHA-256, atomically swap the binary + core plugins, and restart the running background service.
Config, data, and companion plugins are untouched by upgrades. Finish with `velvet doctor --json`.

**Uninstall:** `velvet-brain uninstall --dry-run --json` previews teardown; `velvet-brain uninstall --json`
stops/removes the OS service and binary while **preserving** config, secrets, and watch history (`velvet.db`).
Only pass `--purge-data --yes` if the user explicitly asks to wipe their local database and config.
