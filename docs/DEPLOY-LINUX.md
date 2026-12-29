# Deploying `velvet-brain` on Linux

`velvet-brain` runs as an always-on, headless user systemd service on any always-on Linux host (mini PC, home server, Raspberry Pi, or spare laptop). It does **zero** video transcoding — 4K HDR and Dolby Vision streams go straight from debrid CDNs to each TV's hardware decoder.

For containers, see [Docker and NAS setup](DEPLOY-NAS.md) or the repository's [Compose file](../docker-compose.yml). For agent-driven setup, see [Agent & CLI Setup](AGENT-SETUP.md).

## 1. Install, Build, or Sync

### Option A: Prebuilt release archive

Download the latest `velvet-brain-<target>.tar.gz` and `SHA256SUMS.txt` from [GitHub Releases](https://github.com/getvelvet/velvet/releases), verify the checksum, and install the binary + plugins into `~/.local/bin` and `~/.local/share/velvet/plugins`.

### Option B: Build locally and sync over SSH

From a Linux build host (same architecture as your target), [`scripts/deploy-linux.sh`](../scripts/deploy-linux.sh) builds the release `velvet-brain` binary and all MoonBit WIT plugins locally, then atomically stages and swaps the binary, plugins, and `web-remote/` assets onto the target host over SSH:

```bash
./scripts/deploy-linux.sh user@your-linux-host
# Or via environment variable:
VELVET_DEPLOY_HOST=user@your-linux-host ./scripts/deploy-linux.sh
```

### Option C: Build directly on the server host

```bash
cargo build --release -p velvet-brain
./plugins/build.sh
```

> **Optional trailer helper:** Installing `yt-dlp` on `PATH` enables direct trailer extraction for hero/detail previews; without it, `velvet-brain` falls back to Piped/Invidious instances.

## 2. Configure `velvet.toml` & `secrets.toml`

The fastest way to scaffold config, install the user service, and print a setup link/QR is the interactive command:

```bash
velvet-brain setup
```

Or wire each step explicitly:

```bash
cfg=~/.config/velvet/velvet.toml
velvet-brain init --config "$cfg"                                         # creates velvet.toml + secrets.toml (0600)
velvet-brain config set brain.plugins_dir "$HOME/.local/share/velvet/plugins" --config "$cfg"
velvet-brain config set brain.data_dir "$HOME/.local/share/velvet/data" --config "$cfg"
velvet-brain service install --config "$cfg"                              # writes & enables ~/.config/systemd/user/velvet-brain.service
velvet-brain setup-url --config "$cfg"                                    # prints a /remote#setup link to add API keys from your browser
```

To configure manually instead, copy [`docs/velvet.example.toml`](velvet.example.toml) to `~/.config/velvet/velvet.toml` and point paths at your host layout (`data_dir`, `plugins_dir`, `web_remote_dir`, `secrets.path`). You can also set explicit `lan_url` / `tailscale_url` values so QR codes and pairing payloads advertise the exact addresses you want, and optionally enable `require_auth = true` if you want Bearer token auth on REST and WebSocket control routes.

Keep API keys outside git in `~/.config/velvet/secrets.toml` (`chmod 600`; `velvet-brain` also checks and repairs group/world-readable permissions back to `0600` on startup):

```toml
tmdb_api_key = "..."
trakt_client_id = "..."
mdblist_api_key = "..."
premiumize_api_key = "..."
realdebrid_api_key = "..."
```

Alternatively, pass keys through environment variables (`VELVET_TMDB_API_KEY`, `VELVET_TRAKT_CLIENT_ID`, `VELVET_TRAKT_CLIENT_SECRET`, `VELVET_MDBLIST_API_KEY`, `VELVET_PREMIUMIZE_API_KEY`, `VELVET_REALDEBRID_API_KEY`, `VELVET_TORBOX_API_KEY`, `VELVET_ALLDEBRID_API_KEY`) in a systemd drop-in, or authenticate Debrid/Trakt accounts with `velvet-brain auth <provider> --config ~/.config/velvet/velvet.toml`. See [`crates/velvet-brain/src/config.rs`](../crates/velvet-brain/src/config.rs) for the complete list of `VELVET_*` overrides and CLI flags (`--config`, `--bind`, `--data-dir`, `--plugins-dir`, `--no-web-remote`).

## 3. Systemd User Service (Manual)

If you didn't run `velvet-brain service install`, create `~/.config/systemd/user/velvet-brain.service`:

```ini
[Unit]
Description=Velvet Headless Media Brain (SQLite 3 + Wasmtime 51 + Goose)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=%h/.local/bin/velvet-brain --config %h/.config/velvet/velvet.toml
Restart=on-failure
RestartSec=3
Environment=RUST_LOG=info

[Install]
WantedBy=default.target
```

Enable lingering so the brain stays up across logouts and reboots:

```bash
systemctl --user daemon-reload
systemctl --user enable --now velvet-brain.service
loginctl enable-linger "$USER"
```

Verify it came up cleanly with its plugins and Goose ranker loaded:

```bash
velvet-brain doctor --json --config ~/.config/velvet/velvet.toml
# Or directly over HTTP:
curl -s http://127.0.0.1:7420/health | jq
```

## 4. Import Existing Watch History

If you're migrating from Kodi Red Light or another app, use the built-in CLI importer (or MCP `velvet_import_history` for canonical JSON exports) over `POST /api/v1/progress/batch`:

```bash
velvet-brain import redlight /path/to/watched.db
velvet-brain import json /path/to/history.json
```

See [Watch History Import](HISTORY-IMPORT.md) for `--dry-run`, `--dump-json`, Bearer token usage, and the canonical JSON schema.

## 5. Sideload TVs & Pair Your Phone

On the same LAN, Android TV and Fire TV clients discover `velvet-brain` automatically over mDNS (`_velvet._tcp.local.`). Download [`velvet-tv.apk`](https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk) (or build locally with `./scripts/build-all.sh`) and sideload + provision the Brain URL over ADB on both debug and release builds:

```bash
velvet-brain tv sideload <tv-ip>:5555 --apk ./velvet-tv.apk --brain-url "http://<brain-lan-ip>:7420"
```

Or use the local build helper script:

```bash
VELVET_TV_HOST=<tv-ip>:5555 BRAIN_URL="http://<brain-lan-ip>:7420" ./scripts/sideload-tv.sh
```

See [`client-tv/android/README.md`](../client-tv/android/README.md#point-it-at-a-brain) for mDNS discovery, ADB provisioning (`ProvisioningReceiver`), and `-PvelvetBrainUrl=...` build-time defaults.

Once the TV is running:

- When `require_auth = true`, mint a 5-minute single-use browser pairing link from the host: `velvet-brain pair-url` (or `velvet-brain pair-url --json`; automatically reads `admin.token`). You can also inspect raw pairing metadata with `curl -s http://127.0.0.1:7420/api/v1/pairing | jq`.
- On open-LAN brains (`require_auth = false`), open **Settings → Remote & Brain → Phone Remote & Pairing** on the TV to display the QR code and 6-digit pair code, or visit `http://<brain-lan-or-tailscale>:7420/remote` directly on your phone.
