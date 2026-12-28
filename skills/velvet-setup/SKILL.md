---
name: velvet-setup
description: Guided onboarding, installation, configuration, upgrade, and troubleshooting for Velvet on Linux, macOS, Windows, or Docker. Runs a probe-first setup questionnaire, connects Android TV, Fire TV, or LG webOS, tunes audio profiles, and verifies playback from providers, local folders, or Jellyfin/Plex/WebDAV.
license: AGPL-3.0-only
compatibility: Run commands on the brain host with the Velvet CLI or Docker Compose. TV sideloading uses ADB for Android/Fire TV or SSH for LG webOS.
metadata:
  author: getvelvet
  repository: https://github.com/getvelvet/velvet
---

# Velvet guided setup

You are setting up **Velvet** for a user: a headless home-cinema brain (`velvet-brain`) that runs on an always-on computer on their network, plus native TV apps and a zero-install phone/laptop remote (`/remote`) that find the brain automatically.

You're done when:

1. `velvet-brain` runs as a background service (`systemd`, `launchd`, Task Scheduler, or Docker) and survives reboots.
2. At least one catalog/metadata path and playback source work together: TMDb with a debrid provider or playable addon, an indexed local movie folder, or a synced Jellyfin, Plex, or WebDAV library.
3. Every screen the user wants connected is verified (TV in the device list, or `/remote` ready for phone/laptop-only setups), with the living-room audio profile set.
4. A test resolve returns ranked, playable candidates.

Reference for every command, JSON shape, MCP tool, and error format: [`docs/AGENT-SETUP.md`](https://github.com/getvelvet/velvet/blob/master/docs/AGENT-SETUP.md) (also at `docs/AGENT-SETUP.md` in a checkout).
Companion hardware/environment profiling skill for unsupported setups: [`velvet-profile`](https://getvelvet.tv/PROFILE.md) (`npx skills add getvelvet/velvet --skill velvet-profile -y`).
Repo: https://github.com/getvelvet/velvet

---

## Presentation & voice

Make onboarding feel calm, intentional, and unmistakably Velvet — quiet home-cinema craft, not generic agent chatter or noisy walls of text.

- **Opening card:** After silent preflight (Step 1), print one compact fenced `text` card (keep every line ≤ 58 chars so it renders cleanly in terminals and chat UIs), replacing the right-hand values with what preflight actually found:

```text
╭────────────────────────────────────────────────────╮
│  velvet  ·  home cinema setup                      │
│  fast native TV playback · zero-account brain      │
├────────────────────────────────────────────────────┤
│  Host     <OS / arch> · <Docker or native>         │
│  Tools    <ffmpeg · adb · tailscale summary>       │
│  Status   <fresh install | existing brain>         │
╰────────────────────────────────────────────────────╯
```

- **Stage headers:** Mark progress cleanly as you move through the four stages — `[1/4] Brain`, `[2/4] Sources`, `[3/4] Screens`, `[4/4] First Play` — so the user always knows where they are.
- **No unnecessary chatter:** Ask only what the machine couldn't tell you. One concise explanation before any permission-gated action (`sudo`, packages, firewall rules, TV sideloading).
- **Closing receipt:** End every completed onboarding with the compact **Velvet is ready** card in Step 6.

---

## Step 0 — The Golden Secret Rule

> **Never ask for provider keys, custom Stremio addon URLs, or Jellyfin/Plex/WebDAV tokens or passwords in chat.** The user enters credentials directly on their host or in the brain's setup page.

| Source | User handoff |
| --- | --- |
| OAuth device code (`realdebrid`, `trakt`) | Start with `velvet-brain auth <provider> --no-wait --json`. Share the verification URL and user code, then run `velvet-brain auth poll <provider> <session_id> --json` at the returned interval. |
| API key (`tmdb`, `premiumize`, `torbox`, `alldebrid`, `mdblist`) | Run `velvet-brain setup-url --json` and give the user the returned link. |
| Web Remote pairing (`brain.require_auth = true`) | Run `velvet-brain pair-url --json` (or MCP `velvet_get_pair_url`) and give the user one of the returned 5-minute single-use `#pair=…` links (never read or print `admin.token`). |
| Custom Stremio addon | Use **Stream Sources** on the setup page, or have the user run `velvet-brain addon add <id>` in their own terminal. |
| Jellyfin, Plex, WebDAV | Use the setup page for public HTTPS servers. For a LAN server, the user runs `velvet-brain adapter add` with `--allow-private-network` on the brain host and enters the credential at the hidden prompt (Step 3). |

Addon URLs are credentials too: they embed debrid keys in the path. Never ask for one, never run `addon add` with a URL you were given, and never echo one back. `doctor` reports each addon by id, label, origin, and status, which is all you need.

Also:

- Never `cat`, `grep`, print, copy, or upload `secrets.toml`. `doctor` tells you everything you need (`configured` / `ok` / `invalid`) without values.
- Never print or copy `<data_dir>/admin.token`. The CLI and `velvet-brain mcp` read it themselves (see Ground rules).
- Never put keys in command-line arguments, environment variables, compose files, or shell history on the user's behalf. No `velvet-brain` flag takes a secret (`--token`, `--setup-token`, and `--client-secret` no longer exist). Credentials for a remote brain come from environment variables the **user** sets (bound to `VELVET_BRAIN_URL`): `VELVET_ADMIN_TOKEN`, `VELVET_BEARER_TOKEN` (or `VELVET_TOKEN`), and `VELVET_SETUP_TOKEN`. (`VELVET_TRAKT_CLIENT_SECRET` is loopback/brain-host only.)
- Setup links carry their token after `#` (`/remote#setup?token=…`), so it never reaches a server log. The web remote ignores old `?setup_token=…` links; mint a fresh one instead.
- If the user pastes a key anyway: don't repeat it, don't use it. Tell them it's now in the chat transcript, suggest rotating it at the provider, and hand them a setup URL for the new one.

## Ground rules

- **Use `--json` everywhere** and parse the output. Don't scrape human text.
- `init`, `setup`, `doctor`, `service install`, and `docker compose up` are safe to re-run. Never delete `config/`, `data/`, `velvet.toml`, or `secrets.toml` to "start fresh".
- **Ask before** installing system packages, using `sudo`, creating services, opening firewall ports, or installing an app on a TV. Explain what and why in one sentence.
- **Prebuilt beats source.** Install a release binary or the Docker image. Build from source only if the user explicitly wants a development setup.
- **Run `velvet …` on the brain host** (or through `docker compose exec`), as the same user as the brain. Every time the brain starts it writes a new random admin token to `<data_dir>/admin.token` (mode `0600`, or on Windows readable only by your account). The CLI and `velvet-brain mcp` read it automatically for the configured loopback URL; `setup-url`, `pair-url`, `doctor`, diagnostics, and `/api/v1/admin/reload` need it. Coming from loopback alone doesn't grant admin access, and proxied requests never do. From another machine the user sets `VELVET_BRAIN_URL` to the target origin and exports `VELVET_ADMIN_TOKEN` (or, on a `require_auth` brain, a paired `VELVET_BEARER_TOKEN`) and you add `--brain http://<host>:7420`.
- If the user's agent host supports MCP, registering `velvet-brain mcp` gives you typed tools for steps 3–6 (`velvet_doctor`, `velvet_start_device_auth`, `velvet_test_resolve`, …). See [docs/AGENT-SETUP.md § MCP server](https://github.com/getvelvet/velvet/blob/master/docs/AGENT-SETUP.md#mcp-server). The CLI path below works everywhere.

---

## Step 1 — Silent preflight & guided intake

### 1.0 Inspect the host first (read-only, before asking anything)

On Linux / macOS:

```bash
uname -sm
command -v docker >/dev/null && docker info --format '{{.ServerVersion}}' 2>/dev/null
command -v ffmpeg >/dev/null && echo "ffmpeg:ok" || echo "ffmpeg:missing"
command -v adb >/dev/null && echo "adb:ok" || echo "adb:missing"
command -v tailscale >/dev/null && tailscale status --json 2>/dev/null | head -c 400
if command -v velvet-brain >/dev/null; then velvet-brain doctor --json; fi
```

On Windows, in PowerShell:

```powershell
$env:PROCESSOR_ARCHITECTURE                     # AMD64 = x64
Get-Command docker, ffmpeg, adb, tailscale, velvet-brain -ErrorAction SilentlyContinue | Select-Object Name
velvet-brain doctor --json 2>$null
```

`doctor --json` exits `1` when setup is incomplete. Read the full report and its `next_steps` even on that exit code.

### 1.1 Branch by what preflight found

- **Fast-path (existing healthy install):** If `velvet-brain` is already installed and `needs_setup` is `false` (or the user explicitly asked for an upgrade, repair, away-from-home, or a single task like adding a TV), **skip the questionnaire**. Print the opening card with `Status   existing brain`, summarize what `doctor` reported in 2–3 lines, and jump directly to the relevant step.
- **Unsupported setup escape hatch:** If the host OS/arch, NAS/appliance distro (e.g., Synology DSM, TrueNAS, Unraid, Proxmox LXC quirks, Linux glibc < 2.28 without Docker, 32-bit ARM, Windows on ARM without Docker), or the user's TV platform (e.g., Apple TV, Samsung Tizen, Roku, Hisense/VIDAA) isn't natively supported yet — or hits a hardware/codec blocker — don't try to hack around it with fragile custom code. Tell the user plainly what isn't supported yet and offer to run the companion **`velvet-profile`** skill (`https://getvelvet.tv/PROFILE.md` or `npx skills add getvelvet/velvet --skill velvet-profile -y`) so they can generate a sanitized environment/hardware dossier for the Velvet maintainers to build against.
- **Fresh install (guided questionnaire):** Print the opening card, state your recommended brain install path in one line (from the table below), and ask **one short, numbered intake** covering only what the user hasn't already told you:

```text
Before I install anything, tell me a little about your setup:

1. Sources — Where do your movies & shows live?
   a) Streaming (TMDb + Real-Debrid / TorBox / Premiumize / AllDebrid or Stremio addons)
   b) Local movie/show folders on this computer
   c) Existing Jellyfin, Plex, or WebDAV server
   (Pick any combination.)

2. Screens — What will you watch on?
   a) Fire TV / Android TV / Google TV
   b) LG webOS TV (preview)
   c) Phone or laptop browser only for now (/remote)

3. Living-room sound (if watching on a TV) — How is audio wired?
   a) TV speakers
   b) Soundbar on optical / TOSLINK
   c) Soundbar or AVR on HDMI eARC / ARC

4. Away from home (optional) — Want to reach Velvet while traveling
   via Tailscale, or home Wi-Fi only for now?
```

Keep it crisp: omit question 3 if they're phone/laptop-only; omit question 4 if Tailscale is already running (just mention it in the opening card); omit any question the user already answered in their first message. Once they answer, tailor Steps 2–6 to their answers — don't walk them through options they didn't pick.

---

## `[1/4] Brain` — Install & start the background service

Pick **one** install path:

| Host | Recommended path | Why |
| --- | --- | --- |
| Linux x86_64 / arm64 with Docker running | **Docker Compose** (host networking) | Isolated, one-command upgrades, mDNS works |
| Linux x86_64 / arm64 without Docker | **Prebuilt binary** + systemd user service | Small, no daemon |
| macOS (Apple silicon or Intel, macOS 11+) | **Prebuilt binary** + launchd | Docker Desktop can't pass mDNS to the LAN, so TVs wouldn't auto-discover |
| Windows 10 / 11 x64 | **Prebuilt binary** + Task Scheduler | Native `velvet-brain.exe`, zero admin rights, mDNS & local libraries work |
| Windows on ARM | Docker Desktop with `ports: ["7420:7420"]` | No prebuilt ARM64 Windows binary yet |
| 32-bit ARM / unsupported NAS or OS | Offer `velvet-profile` (or build from source only if asked) | No prebuilt binary |

### 1a. Prebuilt binary (Linux / macOS)

Recommended one-liner (verifies SHA-256 against `SHA256SUMS.txt`, handles Rosetta shells on Apple silicon, strips `com.apple.quarantine` if present, never uses `sudo`):

```bash
curl -fsSL https://getvelvet.tv/install.sh | bash
```

For a manual install, download the matching `velvet-brain-<target>.tar.gz` and `SHA256SUMS.txt` from the same GitHub release and verify the archive checksum before extracting. Linux targets are `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`. macOS uses `x86_64-apple-darwin` on Intel or `aarch64-apple-darwin` on Apple silicon (including Rosetta shells). Install the binary and `velvet` symlink in `~/.local/bin` and copy the bundled `plugins/*.component.wasm` into `~/.local/share/velvet/plugins`.

Make sure `~/.local/bin` is on `PATH`:
- macOS default (`zsh`): `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc && source ~/.zshrc`
- macOS `bash`: `~/.bash_profile`; Linux `bash`: `~/.bashrc`

For browser/phone **Watch Here** remuxing, install `ffmpeg` (`brew install ffmpeg` on macOS, `apt install ffmpeg` on Debian/Ubuntu — ask before installing). Linux binaries need glibc ≥ 2.28 (Debian 10+, Ubuntu 20.04+, Raspberry Pi OS Bullseye/Bookworm, RHEL/Alma/Rocky 8+); on older systems use Docker.

### 1b. Docker Compose (Linux)

```bash
git clone --depth 1 https://github.com/getvelvet/velvet.git ~/velvet   # or just download docker-compose.yml
cd ~/velvet
mkdir -p config data                      # create them yourself so they're owned by you, not root
VELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d
docker compose ps                         # wait for "healthy"
```

The container scaffolds `config/velvet.toml` + `config/secrets.toml` (mode `0600`) on first start. Keep the same numeric UID/GID on every upgrade (or save both numeric values in the Compose directory's `.env`).

### 1c. Prebuilt binary (Windows 10 / 11 x64)

```powershell
irm https://getvelvet.tv/install.ps1 | iex
```

The script verifies the download's SHA-256 and checks archive entries before unpacking, installs `velvet-brain.exe` (and windowless `velvet-brainw.exe`) into `%LOCALAPPDATA%\Velvet\bin`, installs bundled provider plugins into `%LOCALAPPDATA%\Velvet\plugins`, and adds the bin folder to the user `PATH`. It never asks for administrator rights. If it reports `ffmpeg` is missing, ask first and run `winget install Gyan.FFmpeg` (phone and browser playback needs it).

### Command prefix and data directory for the rest of this playbook

Use the following prefix for CLI examples (`velvet …` or `velvet-brain …`) and the corresponding data directory:

| Install | `velvet …` | `<data_dir>` (holds `admin.token`, `first-run-setup.url`) |
| --- | --- | --- |
| Binary (Linux / macOS) | `velvet-brain … --config ~/.config/velvet/velvet.toml` | `~/.local/share/velvet/data` |
| Binary (Windows) | `velvet-brain …` (defaults to `%APPDATA%\Velvet\velvet.toml`) | `%LOCALAPPDATA%\Velvet\data` |
| Docker | `docker compose exec velvet velvet …` (run from the compose directory) | `/data` in the container, `./data` on the host |

### Step 2 — Initialize and start the background service

#### Binary (Linux, macOS, and Windows)

Ask before creating the background service, then run the single idempotent onboarding command. It scaffolds `velvet.toml` + `secrets.toml` (`0600`), sets absolute `data_dir` and `plugins_dir`, installs and starts the OS background service (`systemd` / `launchd` / Task Scheduler), checks optional `ffmpeg`, and mints a fresh `/remote#setup?token=…` link:

```bash
velvet-brain setup --non-interactive --json
```

(Pass `--no-service` to skip service installation, or run `velvet-brain setup` interactively on a terminal.)

For manual setup on Linux or macOS:

```bash
velvet-brain init --config ~/.config/velvet/velvet.toml --json
velvet-brain config set brain.plugins_dir "$HOME/.local/share/velvet/plugins" --config ~/.config/velvet/velvet.toml --json
velvet-brain config set brain.data_dir    "$HOME/.local/share/velvet/data"    --config ~/.config/velvet/velvet.toml --json
velvet-brain service install --print-only --config ~/.config/velvet/velvet.toml   # show the user what will be installed
velvet-brain service install --config ~/.config/velvet/velvet.toml                # systemd (Linux) or launchd (macOS), auto-detected
```

`init` reports the detected LAN and Tailscale URLs. Manage the service anytime with `velvet-brain service status`, `velvet-brain service restart`, or `velvet-brain service uninstall`.

- **Linux:** keep the user service alive after logout with `loginctl enable-linger "$USER"` (ask first; some distros need `sudo`).
- **macOS:** the LaunchAgent starts automatically at login (`~/Library/LaunchAgents/tv.getvelvet.brain.plist`), logs to `~/Library/Logs/velvet/brain.log`, and includes `/opt/homebrew/bin` and `/usr/local/bin` on `PATH` so Homebrew `ffmpeg` and `adb` work out of the box. Approve macOS's **Local Network** prompt when shown, disable automatic system sleep on an always-on Mac (System Settings → Energy / Battery), and enable automatic login on headless Macs (note: FileVault disables automatic login).

On a brand-new install the brain writes a one-time setup link (valid 30 minutes) to `<data_dir>/first-run-setup.url` (mode `0600`) instead of printing it in the logs. The brain revokes it and deletes the file automatically once setup completes. You don't need it: `velvet setup-url --json` (Step 3) always mints a fresh link.

#### Manual setup on Windows

The same `velvet-brain setup --non-interactive --json` works in PowerShell. For individual steps:

```powershell
velvet-brain init --json
velvet-brain service install --print-only     # show the user the Task Scheduler XML before registering
velvet-brain service install --json           # Task Scheduler task \Velvet\VelvetBrain, zero admin rights
velvet-brain service status --json
```

The task starts `velvet-brainw.exe` (no console window) each time the user signs in and keeps it running while the screen is locked. Logs live at `%LOCALAPPDATA%\Velvet\logs\velvet-brain.log`.

#### Docker

Already running from Step 1b. `init` ran automatically; re-run it any time with `docker compose exec velvet velvet init --json`.

#### Check

```bash
curl -fsS http://127.0.0.1:7420/health
```

Windows PowerShell: `curl.exe -fsS http://127.0.0.1:7420/health` (in PowerShell, `curl` is an alias for `Invoke-WebRequest`).

If it fails: Linux `journalctl --user -u velvet-brain -n 50`; macOS `tail -n 50 ~/Library/Logs/velvet/brain.log` (or `velvet-brain service status`); Windows `velvet-brain service status --json` and `%LOCALAPPDATA%\Velvet\logs\velvet-brain.log`; Docker `docker compose logs --tail 50 velvet`.

---

## `[2/4] Sources` — Step 3: Wire up the user's media sources

```bash
velvet doctor --json
```

Read these fields (full schema in the reference):

- `needs_setup` — `true` until the essentials are configured.
- `slots[]` — `{ slot, configured, status }`, where `status` is `missing | unchecked | ok | invalid | unreachable`.
- `plugins[]` — loaded provider plugins. For plugin-backed streaming, check `brain.plugins_dir` if expected components are missing.
- `addons[].playback_links` — the addon supplied video links during setup or the operator marked it as playable. A missing flag can mean the sample search found nothing. Link resolution results appear in `addons[].recent_plays` on a running Brain.
- `next_steps[]` — what the brain itself suggests doing next. Prefer it over guessing.

**Ready** means a title from the chosen catalog resolves to playable media. Follow only the path(s) the user chose in the questionnaire.

### Local movie folders

Use an absolute path readable by the brain service. With Docker, bind-mount the movie folder and pass its path **inside** the container. For example:

```bash
velvet-brain library test /media/movies --json
velvet-brain library add /media/movies --name Movies --kind movies --id movies --json
velvet-brain library rescan movies --json
velvet-brain library list --json
```

Use `library update <id>` to change a path or label and `library remove <id>` to detach it. MCP equivalents for inspection, preflight and scanning are `velvet_list_local_libraries`, `velvet_test_local_library` and `velvet_rescan_local_library`. Choose an indexed movie for Step 6.

### Jellyfin, Plex & WebDAV adapters

For public HTTPS servers, give the user a fresh `velvet-brain setup-url --json` link. For LAN servers, have the **user** run this in their own terminal on the brain host, substituting their server's base URL and kind. The token or password goes into the hidden prompt. For WebDAV Basic auth, include `--username USER`.

```text
velvet-brain adapter add home --kind jellyfin --url <server-base-url> --allow-private-network
```

Run `velvet-brain adapter list --json`, `velvet-brain adapter test home --json`, then `velvet-brain adapter sync home --json`. Inspect the sync receipt and resolve a title from that server. MCP supports `velvet_list_adapters` and `velvet_sync_adapter` with the configured ID.

### TMDb with a debrid provider or playable addon

Core release builds include TMDb, Trakt, and AniList. An addon that provides video links can handle playback on its own. For a public HTTPS addon, use **Stream Sources** on the setup page. Keep the manifest link private. For a private server, have the user run `velvet-brain addon add <id> --allow-private-network` on the Brain computer and paste the link at the hidden prompt.

For [Usenet through AIOStreams](https://github.com/getvelvet/velvet/blob/master/docs/for-users/AIOSTREAMS.md), keep the indexer and provider in AIOStreams and choose its **AIOStreams** service. The **NNTP** service sends an NZB that Velvet can't play. Adding the addon or checking it with `--probe` can spend a search. A real play can spend a grab and provider bandwidth. Have the user choose one known-good result to test when they're ready.

For plugin-backed streaming or torrent results, check `scraper_plugin_installed` and `debrid_plugin_installed` in doctor. If needed, install the companion provider pack from `https://github.com/getvelvet/provider-pack` (or a local archive the user already trusts) on the Brain host using the service's config:

```sh
velvet-brain plugin install https://github.com/getvelvet/provider-pack/releases/latest/download/velvet-provider-pack.tar.gz --json
```

Use the command prefix and config path for the chosen install. `plugin list --json` shows files and loaded roles. If the Brain is stopped, it loads the new components on the next start.

### OAuth device code: Real-Debrid, Trakt

For non-blocking agent shells, start the session with `--no-wait` and poll after the user approves (or use MCP `velvet_start_device_auth` / `velvet_poll_device_auth`):

```bash
velvet auth realdebrid --no-wait --json
# Relay verification_url and user_code to the user, then poll after interval_secs:
velvet auth poll realdebrid <session_id> --json
```

Respect `retry_after_secs` on pending polls. On success the brain writes `secrets.toml` (`0600`) and hot-reloads. The token never passes through you. (Real-Debrid also offers a permanent token at `https://real-debrid.com/apitoken` via `/remote#setup` if the user prefers avoiding OAuth token expiry.)

Trakt also needs an application client ID and secret. The brain reads them from `secrets.toml` or from `VELVET_TRAKT_CLIENT_ID` / `VELVET_TRAKT_CLIENT_SECRET`. There's no `--client-secret` flag; if the user has their own Trakt app, they set the variable themselves.

### API keys: TMDb, Premiumize, TorBox, AllDebrid, MDBList

```bash
velvet setup-url --json
```

Give the user the returned `setup_url` (it looks like `http://<lan-ip>:7420/remote#setup?token=…` and expires in 15 minutes). The token sits in the `#` fragment, which browsers never send to the server, so keep the link exactly as returned. Don't rewrite it as `?setup_token=…`; the web remote rejects that form. The user opens it on a phone or laptop on the same network, pastes keys into the brain's own page, and the brain validates and stores them. Each slot's `docs_url` in `GET /api/v1/setup/status` says where the user gets that key.

### Wait for ready

For provider setup, poll `velvet doctor --json` every 10 seconds (up to ~15 minutes). Leave `--probe` out of the loop. It can run a sample search on every stream addon. Use it once for a fresh provider check if needed. If the setup token expired, mint a new URL. If a slot comes back `invalid`, tell the user which one and send a fresh setup URL. If it's `unreachable`, it's a network or provider outage, not a bad key.

---

## `[3/4] Screens` — Step 4 & Step 5: Connect TVs, audio & optional history

### Step 4 — Connect TVs

#### Android TV / Fire TV

The APK requires Android 7.1+ or Fire OS 6+ (`minSdk 25`) and OpenGL ES 3.0+. Hardware tests cover Android 9+ and Fire OS 7+. The community validated the Fire OS 6 Stick (`AFTMM`), with full hardware testing still pending.

The Android app discovers the brain over mDNS (`_velvet._tcp.local.`) on the same LAN.

**Option A — sideload over ADB (you do it).** Needs `adb` on the host (Linux: `android-tools` / `android-platform-tools`; macOS: `brew install --cask android-platform-tools`) and ADB debugging on the TV:

- Fire TV: Settings → My Fire TV → About → select the device name 7× → Developer options → **ADB debugging** on.
- Google TV / Android TV: Settings → System → About → select *Android TV OS build* 7× → Developer options → **USB debugging** (and *Network debugging* if shown) on.

```bash
curl -fsSLO https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk
velvet-brain tv discover --json                                   # finds TVs on the LAN
velvet-brain tv sideload 192.168.1.40 --apk ./velvet-tv.apk \
  --brain-url http://<brain-lan-ip>:7420 --json                   # user taps "Allow" on the TV the first time
```

`--brain-url` is optional but recommended: after installing, `sideload` hands the TV the brain's address over ADB (the provisioning broadcast below), so the TV connects even where mDNS is blocked. If the TV refuses it, `sideload` fails with `provision_failed` and the APK stays installed.

Run `tv discover` and `tv sideload` from a host with `adb`. The Docker image doesn't ship it, so Docker users can grab the binary from Step 1a just for this, or use `adb connect <tv-ip>:5555 && adb install -r velvet-tv.apk`.

**Option B — no ADB (the user does it).** Fire TV: install **Downloader** from the Appstore, enable *Install unknown apps* for it, and enter code `354 5682` (or the direct URL):

```text
https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk
```

Google TV works the same way with Downloader or *Send Files to TV*.

Then the user opens Velvet on the TV. It should find the brain within a few seconds. Confirm:

```bash
velvet doctor --json | jq '.devices[] | {device_id, name, screen}'   # or MCP velvet_list_devices
```

If the TV doesn't appear (mDNS blocked), point it at the brain once over ADB. This works on release builds on all supported devices, including Fire TV:

```bash
adb shell am broadcast -n tv.getvelvet/.ProvisioningReceiver -a tv.getvelvet.ACTION_PROVISION \
  -f 0x20 --es brain_url http://<brain-lan-ip>:7420
```

Success prints `Broadcast completed: result=-1` with `"ok":true` in the data. `result=0` means the TV rejected the value (the data says why). `-f 0x20` lets the broadcast reach an app that hasn't been opened yet. `--es brain_url auto` goes back to automatic discovery. Only the ADB shell can send this broadcast; other apps on the TV can't. `velvet-brain tv sideload --brain-url` runs the same broadcast for you.

#### LG webOS TV (Preview)

Enable Developer Mode on the TV and set up SSH access from the host (`~/.config/velvet/webos_tv_key` by default, or pass `--key PATH`). From a Velvet checkout, install the prebuilt release package:

```bash
curl -fsSLO https://github.com/getvelvet/velvet/releases/latest/download/velvet-webos.ipk
bash scripts/sideload-webos.sh --ipk velvet-webos.ipk --tv <tv-ip> [--key PATH]
```

This installs and launches the app without rebuilding Zig/Wasm. Connect it to the brain on the same LAN and confirm the TV appears in `velvet_list_devices` or `velvet doctor --json`.

#### Phone or laptop only

Nothing to install — the user opens `http://<brain-lan-ip>:7420/remote` in Safari or Chrome (and can Add to Home Screen as a PWA). Make sure `ffmpeg` is available if they want **Watch Here** remuxing.

### Step 5 — Audio profile & optional history import

**Audio profile.** Apply the user's answer from the questionnaire (or check what the TV reports if you haven't asked yet):

```bash
velvet doctor --json | jq '.devices[] | {device_id, name, profile: .profile.audio_output, telemetry}'
```

| User's setup | Profile (`audio_output`) | Ranking effect |
| --- | --- | --- |
| Soundbar on **optical / TOSLINK** (common on Fire TV sticks into older bars) | `optical_spdif` (`OpticalSpdif`) | Prefers AC-3 / DTS / PCM; penalizes TrueHD and DD+-only releases that go silent or downmix |
| AVR / soundbar on **HDMI eARC/ARC** | `hdmi_earc` (`HdmiEarc`) | TrueHD Atmos, DTS-HD MA, DD+ all native |
| TV speakers / stereo | `stereo_pcm` (`StereoPcm`) | Clean stereo / AAC / AC-3 |

Telemetry hints: `last_error` mentioning an audio decoder, or `audio_codec` containing `eac3`/`truehd` (Media3 reports MIME types such as `audio/eac3`, `audio/eac3-joc`, `audio/true-hd`, `video/hevc`) with no sound on an optical setup → set the device profile to `optical_spdif` so future stream resolves pick AC-3/DTS/PCM releases. Apply with MCP `velvet_set_device_audio_profile`, or run the CLI on the brain host:

```text
velvet-brain tv profile <device_id> --audio-output optical_spdif --json
```

**Watch history (optional)** from Kodi (Red Light `watched.db`) or a Velvet JSON export. Always dry-run first:

```bash
velvet import redlight /path/to/watched.db --dry-run --json
velvet import redlight /path/to/watched.db --json
```

With Docker, the file has to be visible inside the container. Copy it into `./data/` first and pass `/data/watched.db`.

---

## `[4/4] First Play` — Step 6: End-to-end verification

Use `velvet_search` to find a title the chosen source carries. Pass its media ID and title to `velvet_test_resolve`. For a local folder or adapter, use an item from its indexed inventory. For a provider example, this HTTP request ranks candidates without starting playback:

```bash
curl -fsS -X POST http://127.0.0.1:7420/api/v1/streams/resolve -H 'content-type: application/json' -d '{
  "media_id": "movie:603", "ids": {"tmdb": 603, "imdb": "tt0133093", "trakt": null},
  "kind": "movie", "title": "The Matrix", "year": 1999, "season": null, "episode": null, "device_id": null
}' | jq '{elapsed_ms, candidates: (.candidates | length), auto_play: .auto_play.raw_title}'
velvet doctor --json | jq '{needs_setup, slots, recent_resolves: .recent_resolves[:1]}'
```

**Pass:** the selected title has a playable candidate and the newest `recent_resolves` entry has no `error`. Report `needs_setup` separately. TMDb and a configured addon with video links satisfy setup. If an older addon lacks the playback flag, re-adding it repeats the sample search. Pass a real `device_id` to rank for that TV's codecs and audio path.

Finish with the compact **Velvet is ready** receipt card (keep every line ≤ 58 chars, omitting any secret values):

```text
╭────────────────────────────────────────────────────╮
│  velvet  ·  ready                                  │
├────────────────────────────────────────────────────┤
│  Brain    <install path · service manager>         │
│  Remote   http://<brain-lan-ip>:7420/remote        │
│  Away     <tailscale_url/remote or home Wi-Fi>     │
│  Sources  <configured names & ok status only>      │
│  Screens  <connected TV(s) + audio profile>        │
│  Verify   <sample title · candidate count · ms>    │
╰────────────────────────────────────────────────────╯
```

Follow the card with one short next-step tip (for example: open `/remote` on your phone to use the Velvet Pad or paste any IMDb/TMDb/Letterboxd link to throw it straight to the TV).

---

## Away from home

When the user asks how to reach their home Velvet Brain while traveling (hotel, office, friend's place):

1. Read `tailscale_url` and `tailscale_name_url` from CLI or MCP `velvet_doctor`. For `tailscale.state`, run CLI `velvet-brain doctor --json` on the brain host.
2. If a Tailscale URL is available, answer in one message:
   *"Turn Tailscale on, on your phone or laptop, then open `<tailscale_url>/remote`."*
   Mention `https://getvelvet.tv/away` if they want a spare launcher or step-by-step refresher later.
3. If `tailscale.state` is `"stopped"` or `"not_found"`, offer to start or install Tailscale on the Brain host (ask first). No `velvet.toml` edit is required afterwards — Velvet auto-detects its Tailscale IP and exact MagicDNS `.ts.net` name automatically.
4. For optional HTTPS without `:7420`, use `tailscale serve --bg 7420` and `velvet-brain config set brain.tailscale_url https://<host>.<tailnet>.ts.net --json`.
5. If `brain.require_auth = true`, phones pair once on the away origin (run `velvet-brain pair-url --json` and open `tailscale_pair_url` within 5 minutes, or use **Phone Pairing → Away from home** from an already-paired phone); TVs enroll with the 8-digit code in `<data_dir>/tv-pairing-code`.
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
| `doctor` shows `plugins: []` | `brain.plugins_dir` points at the wrong place | Binary: `~/.local/share/velvet/plugins` (Linux/macOS) or `%LOCALAPPDATA%\Velvet\plugins` (Windows). Docker: `/data/plugins` persists in `./data`; core plugins auto-refresh from `/usr/share/velvet/plugins` |
| Slot `invalid` after paste | Wrong or revoked key | Fresh `setup-url`; ask the user to re-copy from the provider's account page |
| `setup-url`, `doctor`, or MCP fails with `401` / `SETUP_TOKEN_REQUIRED` | No admin token: CLI run as a different user or on another machine, `admin.token` not private, or the brain restarted since `VELVET_ADMIN_TOKEN` was exported | Run `velvet …` on the brain host as the brain's user (Docker: `docker compose exec`). Remotely, the user sets `VELVET_BRAIN_URL` to the target origin and renews `VELVET_ADMIN_TOKEN` from the new `<data_dir>/admin.token`, or uses a paired `VELVET_BEARER_TOKEN` |
| Web Remote shows **Pairing needed** (`brain.require_auth = true`) | Browser has no paired bearer token yet (setup links unlock Brain settings separately) | Run `velvet-brain pair-url --json` (Docker: `docker compose exec velvet velvet pair-url --json`) or MCP `velvet_get_pair_url` and give the user one 5-minute single-use `#pair=…` link |
| Setup page asks for a token after opening an old link | Link used `?setup_token=…`, which is no longer accepted | Run `velvet setup-url --json` and send the fresh `#setup?token=…` link |
| `tv sideload … --brain-url` returns `provision_failed` | TV rejected the URL, or the app is too old to have the provisioning receiver | Check the URL is `http(s)://<brain-lan-ip>:7420`, install the latest APK, and retry the `am broadcast` from Step 4 |
| Slot `unreachable` | Provider outage or DNS/egress blocked | Retry later; check `curl -I https://api.themoviedb.org` from the host |
| Device code expired | User took longer than `expires_in_secs` | Start again with `velvet auth <provider> --no-wait --json`, then `velvet auth poll <provider> <session_id> --json` |
| Container exits with code 73 | `./config` or `./data` not writable by the container user | `sudo chown -R $(id -u):$(id -g) config data`, then `VELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d` |
| `address already in use` on 7420 | Another brain or app holds the port | `ss -ltnp \| grep 7420` (Linux) / `lsof -i :7420` (macOS) / `Get-NetTCPConnection -LocalPort 7420` (Windows); stop the duplicate |
| APK install fails "signatures do not match" | Earlier build signed with a different key | Uninstall Velvet on the TV first, then install again (watch history lives on the brain, so nothing is lost) |
| Unsupported OS, NAS, TV box, or stubborn codec/audio quirk | Hardware/environment not yet modeled in Velvet | Run the companion [`velvet-profile`](https://getvelvet.tv/PROFILE.md) skill (`npx skills add getvelvet/velvet --skill velvet-profile -y`) to produce a sanitized hardware/environment dossier for a GitHub issue |

**Upgrades:** In the Compose directory, run `docker compose pull`, then `VELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d` (or use the numeric IDs saved in `.env`). Binary (Linux, macOS, Windows): run `velvet-brain update --check --json` to inspect, then `velvet-brain update --json` to download, verify SHA-256, atomically swap the binary + core plugins, and restart the running background service. Config, data, and companion plugins are untouched by upgrades. Finish with `velvet doctor --json`.

**Uninstall:** `velvet-brain uninstall --dry-run --json` previews teardown; `velvet-brain uninstall --json` stops/removes the OS service and binary while **preserving** config, secrets, and watch history (`velvet.db`). Only pass `--purge-data --yes` if the user explicitly asks to wipe their local database and config.
