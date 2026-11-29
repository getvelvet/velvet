# Velvet for agents: CLI, MCP, and API reference

This is the reference behind the [`velvet-setup` skill](../skills/velvet-setup/SKILL.md). The skill is the
playbook; this page is the contract. It covers the `velvet-brain` subcommands and their JSON, wiring
`velvet-brain mcp` into coding agents, the MCP tools, the setup and diagnostics HTTP endpoints, and the
error format.

**Two rules hold everywhere:**

1. **Secrets never transit the agent.** Credentials enter through an OAuth device code
   (`auth`, `velvet_start_device_auth`) or the brain's own setup page (`setup-url` →
   `/remote#setup`). No command, tool, or endpoint returns a secret value.
2. **JSON is additive.** New fields can appear in any object. Ignore unknown fields, and branch on
   documented fields and error `code`s, never on human-readable text.

---

## Install layouts

| | Prebuilt binary | Docker (`docker-compose.yml`) |
| --- | --- | --- |
| Binary | `~/.local/bin/velvet-brain` (+ `velvet` symlink) | `/usr/local/bin/velvet-brain` (+ `velvet`) |
| Config | `~/.config/velvet/velvet.toml` | `./config/velvet.toml` → `/config/velvet.toml` |
| Secrets | `~/.config/velvet/secrets.toml` (`0600`) | `./config/secrets.toml` → `/config/secrets.toml` (`0600`) |
| Data (Turso DB, artwork cache) | `~/.local/share/velvet/data` | `./data` → `/data` |
| Plugins (`*.component.wasm`) | `~/.local/share/velvet/plugins` | `/usr/share/velvet/plugins` (built in) |
| Run a command | `velvet-brain <cmd> … --config ~/.config/velvet/velvet.toml` | `docker compose exec velvet velvet <cmd> …` |
| Service | `velvet-brain service install` (systemd user unit / launchd agent) | `restart: unless-stopped` |

Release assets (stable names, so `releases/latest/download/<asset>` always works):

| Asset | Contents |
| --- | --- |
| `velvet-brain-x86_64-unknown-linux-gnu.tar.gz` | Linux x86_64 (glibc ≥ 2.36) |
| `velvet-brain-aarch64-unknown-linux-gnu.tar.gz` | Linux arm64: Raspberry Pi 4/5, ARM servers (glibc ≥ 2.36) |
| `velvet-brain-aarch64-apple-darwin.tar.gz` | macOS on Apple silicon |
| `velvet-plugins.tar.gz` | The provider `.component.wasm` files on their own |
| `velvet-tv.apk` | Android TV / Fire TV client, `armeabi-v7a` + `arm64-v8a` |
| `SHA256SUMS.txt` | Checksums for every asset above |

Each tarball contains `velvet-brain`, a `velvet` symlink, `plugins/*.component.wasm`,
`velvet.example.toml`, `README.md`, `LICENSE`, `VERSION`, and its own `SHA256SUMS.txt`.

Container image: `ghcr.io/0xbreadguy/velvet-brain:<version>` / `:latest`, `linux/amd64` + `linux/arm64`.
Build arguments, volumes, and environment are documented at the top of the [`Dockerfile`](../Dockerfile).

---

## CLI reference

Binary: `velvet-brain` (symlinked as `velvet`). Every subcommand accepts `--config PATH` (default
`./velvet.toml`). Commands that talk to a running brain accept `--brain URL` (default: the local brain,
`http://127.0.0.1:7420`). `--json` prints one machine-readable JSON document on stdout; logs and
progress go to stderr. A non-zero exit status means the command failed.

Configuration precedence: built-in defaults < `velvet.toml` < `VELVET_*` environment variables <
command-line flags. Secrets: `secrets.toml` < `VELVET_*_API_KEY` environment variables.

### `serve` (default)

```text
velvet-brain [serve] [--config PATH] [--bind ADDR] [--data-dir PATH] [--plugins-dir PATH] [--no-web-remote]
```

Runs the brain: HTTP + WebSocket on `bind_addr` (default `0.0.0.0:7420`), the `/remote` web app and
setup wizard, and mDNS advertisement of `_velvet._tcp.local.` for TV auto-discovery. Running with no
subcommand is the same as `serve`.

### `init`

```text
velvet-brain init [--config PATH] [--json]
```

Idempotently scaffolds `velvet.toml` (from the example) and an empty `secrets.toml` with mode `0600`
next to it. It also detects the LAN and Tailscale URLs the brain will advertise. Existing files and
values are left untouched, so it's safe to re-run. JSON reports the paths it wrote or kept and the
detected `lan_url` / `tailscale_url`.

### `doctor`

```text
velvet-brain doctor [--config PATH] [--brain URL] [--probe] [--json]
```

A full health report: config and paths, the running brain, loaded plugins, provider slot status, and
connected devices. `--probe` makes live, rate-limit-friendly calls to each configured provider so
`status` becomes `ok`, `invalid`, or `unreachable` instead of `unchecked`. It never prints secret values.

JSON is the [diagnostics report](#diagnostics-schema) plus `next_steps`: an ordered list of
human-readable suggestions such as which slot to configure or which command to run next. Agents should
surface `next_steps` rather than invent their own.

### `config get` / `config set`

```text
velvet-brain config get [KEY] [--config PATH] [--json]
velvet-brain config set <KEY> <VALUE> [--config PATH] [--json]
```

Reads and writes `velvet.toml` with dotted keys that mirror its sections. `get` with no key prints the
whole effective config. Useful keys:

| Key | Example |
| --- | --- |
| `brain.bind_addr` | `0.0.0.0:7420` |
| `brain.data_dir` | `/home/me/.local/share/velvet/data` |
| `brain.plugins_dir` | `/home/me/.local/share/velvet/plugins` |
| `brain.lan_url` | `http://192.168.1.50:7420` |
| `brain.tailscale_url` | `http://brain.tailnet.ts.net:7420` |
| `brain.require_auth` | `true` (Bearer token on control routes once clients are paired) |
| `brain.enable_web_remote` | `true` |
| `catalog.warm_interval_mins` | `30` |
| `catalog.prewarm_artwork` | `true` |

Use absolute paths. The brain doesn't expand `~`. Credentials are not config keys: use `auth` or
`setup-url`.

### `auth`

```text
velvet-brain auth <realdebrid|trakt> [--config PATH] [--brain URL] [--json]
```

Runs the provider's OAuth2 device-code flow. It prints `verification_url` and `user_code`, polls at the
provider's interval until the user approves, denies, or the code expires, then writes the token to
`secrets.toml` (`0600`) and tells the running brain to hot-reload. The raw token never appears on
stdout. Fields mirror `DeviceAuthStartResponse` and `DeviceAuthPollResponse` (see
[HTTP setup endpoints](#setup-endpoints)).

### `setup-url`

```text
velvet-brain setup-url [--config PATH] [--brain URL] [--json]
```

Mints a single-purpose setup token (15-minute lifetime) and returns a browser URL of the form
`http://<lan-url>/remote#setup?token=…`. The user opens it on any device on the network and pastes API
keys into the brain's own page. JSON mirrors `SetupTokenResponse`:
`{ "token": "…", "expires_in_secs": 900, "setup_url": "http://…/remote#setup?token=…" }`. The token only
authorizes writing secrets for this short window; it is not a credential to any provider.

### `service install`

```text
velvet-brain service install [--systemd|--launchd] [--print-only] [--config PATH]
```

Installs and starts a per-user background service: a systemd user unit on Linux, a launchd agent on
macOS (auto-detected; force with `--systemd` / `--launchd`). `--print-only` prints the unit or plist and
the commands it would run, without changing anything. Re-running updates the existing service in place.
On Linux, `loginctl enable-linger "$USER"` keeps it running without an active login.

### `tv discover` / `tv sideload`

```text
velvet-brain tv discover [--json]
velvet-brain tv sideload <HOST> [--apk PATH] [--json]
```

`discover` scans the LAN for Android TV / Fire TV devices and lists their host, model, and whether ADB
is reachable. `sideload` connects over ADB (`HOST` or `HOST:5555`), installs or upgrades the APK, and
launches Velvet. The first connection needs the user to accept the "Allow debugging" prompt on the TV.
Requires `adb` on the host running the command.

### `import`

```text
velvet-brain import <redlight|json> <PATH> [--brain URL] [--dry-run] [--json]
```

Imports watch history and resume points into the brain (`POST /api/v1/progress/batch`, idempotent,
batched). `redlight` reads a Kodi Red Light `watched.db`; `json` reads a canonical Velvet export.
`--dry-run` parses and reports counts without writing. Re-importing the same file is safe.

### `mcp`

```text
velvet-brain mcp [--brain URL] [--config PATH]
```

Runs a Model Context Protocol server on stdio exposing the [tools below](#mcp-tools). It's a thin
client of the brain's HTTP API, so the brain must be running. Logs go to stderr; stdout carries only
MCP frames.

---

## MCP server

Register `velvet-brain mcp` as a **stdio** server. Add `"--brain", "http://<host>:7420"` when the brain
runs on another machine. For Docker, run it inside the container:
command `docker`, args `["exec", "-i", "velvet-brain", "velvet", "mcp"]`.

**Claude Code**

```bash
claude mcp add velvet --scope user -- velvet-brain mcp
```

**Codex** (`~/.codex/config.toml`)

```toml
[mcp_servers.velvet]
command = "velvet-brain"
args = ["mcp"]
```

**Gemini CLI** (`~/.gemini/settings.json`), **Cursor** (`~/.cursor/mcp.json` or `.cursor/mcp.json`), and
most other clients use the same `mcpServers` shape:

```json
{
  "mcpServers": {
    "velvet": { "command": "velvet-brain", "args": ["mcp"] }
  }
}
```

**OpenCode** (`opencode.json`)

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "velvet": { "type": "local", "command": ["velvet-brain", "mcp"], "enabled": true }
  }
}
```

**Nanocode and other MCP clients:** register a local stdio server with command `velvet-brain` and
arguments `["mcp"]`, using the client's own config format.

If the client can't find the binary (GUI apps often have a minimal `PATH`), use the absolute path, for
example `/home/me/.local/bin/velvet-brain`.

### MCP tools

`tools/list` returns the authoritative JSON Schema for every tool. The summaries below say what each tool
is for and which HTTP contract its result mirrors.

| Tool | Purpose | Key inputs | Result |
| --- | --- | --- | --- |
| `velvet_doctor` | Health, slots, devices, `next_steps` | `probe` (bool) | [Diagnostics report](#diagnostics-schema) + `next_steps` |
| `velvet_start_device_auth` | Begin OAuth device code for `realdebrid` / `trakt` | `provider` | `DeviceAuthStartResponse`: `session_id`, `user_code`, `verification_url`, `expires_in_secs`, `interval_secs` |
| `velvet_poll_device_auth` | Check whether the user approved | `provider`, `session_id` | `DeviceAuthPollResponse`: `status` (`pending`/`authorized`/`expired`/`denied`), `retry_after_secs` |
| `velvet_get_setup_url` | Browser handoff for API keys | none | `SetupTokenResponse`: `setup_url`, `expires_in_secs` |
| `velvet_list_devices` | Connected TVs and remotes | none | `ConnectedDeviceSummary[]` with `profile` and `telemetry` |
| `velvet_set_device_audio_profile` | Tune ranking for the audio path | `device_id`, `audio_output` (`optical_spdif`/`hdmi_earc`/`stereo_pcm`) | Updated `DeviceProfile` |
| `velvet_test_resolve` | End-to-end scrape + debrid cache check + rank, no playback | `media_id`, `title`, `kind`, optional `tmdb_id`/`imdb_id`/`year`/`season`/`episode`/`device_id` | `StreamResolveResponse` summary: `elapsed_ms`, candidate counts, `auto_play`, top 10 ranked candidates |
| `velvet_search` | Find a title | `query`, optional `kind` | `MediaItem[]` |
| `velvet_play_on_tv` | Send `play_media` to a TV over `/ws/remote` | `device_id`, `media_id`, optional `season`/`episode`/`stream_id` | Dispatch receipt (`sent`; delivery has no TV acknowledgement) |
| `velvet_import_history` | Canonical JSON history migration (for Kodi Red Light SQLite, use `velvet-brain import redlight`) | `entries` or `path` (canonical JSON, ≤ 50 MiB), optional `dry_run` | Parsed / imported / skipped counts |

`velvet_play_on_tv` starts playback on someone's TV. Call it only when the user asked for that.

---

## HTTP API

Base: `http://<brain>:7420`. JSON bodies are defined canonically in
[`crates/velvet-proto/src/lib.rs`](../crates/velvet-proto/src/lib.rs). `GET /api/v1` returns a
self-describing index of the endpoints this brain serves, so check it when in doubt. The streaming, home,
progress, artwork, and WebSocket routes are listed in [ARCHITECTURE.md](ARCHITECTURE.md#http--websocket-api-contract-7420).

With `brain.require_auth = true`, control routes need `Authorization: Bearer <token>` from the pairing
exchange. `/health` and pairing stay open.

### Discovery and diagnostics

| Endpoint | Method | Purpose |
| --- | --- | --- |
| `/health` | `GET` | Liveness + uptime + plugin/ranker status (used by the Docker `HEALTHCHECK`) |
| `/api/v1` | `GET` | Endpoint index |
| `/api/v1/diagnostics` | `GET` | [Diagnostics report](#diagnostics-schema); `?probe=1` adds live provider checks |
| `/api/v1/devices` | `GET` | `ConnectedDeviceSummary[]` |
| `/api/v1/devices/{device_id}/profile` | `POST` | Body `DeviceProfilePatchRequest` (every field optional) → updated `DeviceProfile` |

### Setup endpoints

| Endpoint | Method | Body → Response |
| --- | --- | --- |
| `/api/v1/setup/status` | `GET` | → `SetupStatusResponse { needs_setup, require_auth, slots: SetupSlotInfo[] }` |
| `/api/v1/setup/token` | `POST` | → `SetupTokenResponse { token, expires_in_secs, setup_url }` |
| `/api/v1/setup/secrets` | `POST` | `SetupSecretUpdateRequest { slot, value, persist }` → `SetupSecretUpdateResponse { slot, configured, persisted, needs_setup }` |
| `/api/v1/setup/validate` | `POST` | `SetupValidateRequest { slot, value? }` → `SetupValidateResponse { slot, valid, status }` |
| `/api/v1/setup/auth/{provider}/start` | `POST` | `DeviceAuthStartRequest { client_id?, client_secret? }` → `DeviceAuthStartResponse` |
| `/api/v1/setup/auth/{provider}/poll` | `POST` | `DeviceAuthPollRequest { session_id }` → `DeviceAuthPollResponse { status, retry_after_secs }` |
| `/api/v1/admin/reload` | `POST` | Reload `secrets.toml` from disk and hot-swap plugin credentials without a restart |
| `/remote` | `GET` | Phone remote (embedded in the binary); `/remote#setup` is the secret-safe setup wizard |

`/api/v1/setup/secrets` and `/api/v1/setup/validate` accept secret values. They exist for the
`/remote#setup` page the **user** types into. Agents should not call them with real credentials.
`SetupSlotInfo` is `{ slot, label, role, auth_mode, docs_url, configured }`, and `docs_url` tells the
user where to get the key.

### Provider slots

| Slot | Role | `auth_mode` | Get it via |
| --- | --- | --- | --- |
| `tmdb` | catalog | `api_key` | `setup-url` |
| `trakt` | catalog | `oauth_device` | `auth trakt` |
| `mdblist` | catalog | `api_key` | `setup-url` |
| `realdebrid` | debrid | `oauth_device` | `auth realdebrid` (or `/apitoken` via `setup-url`) |
| `premiumize` | debrid | `api_key` | `setup-url` |
| `torbox` | debrid | `api_key` | `setup-url` *(requires TorBox plugin)* |
| `alldebrid` | debrid | `api_key` | `setup-url` *(requires AllDebrid plugin)* |

**Ready to stream** = **TMDb** (`tmdb`) plus at least one plugin-backed debrid slot (`realdebrid` or
`premiumize`, or another debrid plugin installed in `brain.plugins_dir`) with `status: "ok"`.

For non-blocking agent shells, pair `velvet-brain auth <provider> --no-wait --json` with
`velvet-brain auth poll <provider> <session_id> --json` (or use MCP `velvet_start_device_auth` /
`velvet_poll_device_auth`). Setup tokens minted by `setup-url` are reusable for 15 minutes.

---

## Diagnostics schema

`GET /api/v1/diagnostics`, `velvet_doctor`, and `velvet-brain doctor --json` share this core:

```jsonc
{
  "version": "0.2.0",
  "brain_name": "Velvet Brain",
  "uptime_secs": 8123,
  "require_auth": false,
  "needs_setup": false,
  "ranker": "goose-c",
  "plugins": [
    { "id": "tmdb", "name": "TMDb", "version": "0.1.0", "roles": ["catalog"] }
  ],
  "slots": [
    { "slot": "tmdb",       "configured": true,  "status": "ok" },
    { "slot": "realdebrid", "configured": true,  "status": "ok" },
    { "slot": "premiumize", "configured": false, "status": "missing" }
  ],
  "devices": [
    {
      "device_id": "…", "name": "Living Room", "screen": "home",
      "profile": { "model": "AFTDCT31", "audio_output": "optical_spdif", "supports_hevc": true, "…": "…" },
      "telemetry": {
        "video_codec": "video/hevc", "audio_codec": "audio/ac3", "audio_output": "optical_spdif",
        "width": 3840, "height": 2160, "dropped_frames": 0,
        "last_error": null, "updated_at": "2026-11-28T20:14:03Z"
      }
    }
  ],
  "recent_resolves": [
    {
      "timestamp": "2026-11-28T20:13:58Z", "device_id": "…", "elapsed_ms": 312,
      "candidate_count": 41, "cached_count": 17,
      "selected_title": "Movie.2160p.DV.HDR.AC3.5.1…", "selected_score": 9120, "error": null
    }
  ]
  // doctor adds: "next_steps": ["…", "…"]
}
```

| Field | Meaning |
| --- | --- |
| `slots[].status` | `missing` (not configured), `unchecked` (configured, not probed), `ok`, `invalid` (provider rejected it), `unreachable` (network/provider down; not proof the key is bad) |
| `devices[].profile.audio_output` | `optical_spdif`, `hdmi_earc`, or `stereo_pcm` (Rust: `OpticalSpdif`, `HdmiEarc`, `StereoPcm`) |
| `devices[].telemetry` | What the TV last reported from its player; `null` until it plays something |
| `recent_resolves[]` | Newest first; `error` is set when a resolve failed |

---

## Errors

HTTP errors use one JSON shape (`ApiErrorBody`):

```json
{ "code": "snake_case_identifier", "error": "Human-readable explanation", "hint": "What to do next (optional)" }
```

- **Branch on `code`.** It's stable and machine-readable. `error` is for logs, and its wording can change.
- **Show `hint` to the user** when it's present. It's written as the next action.
- Errors never contain secret values, even when a credential was the problem.

How to handle each status class:

| Status | Meaning | Agent action |
| --- | --- | --- |
| `400` / `422` | Malformed or invalid request | Fix the request; don't retry unchanged |
| `401` | Bearer token required (`require_auth`) or setup token expired | Pair, or mint a new `setup-url` |
| `403` | Not allowed from this client/origin | Use the CLI on the brain host or the tailnet URL |
| `404` | Unknown route, device, or media id | Re-list (`/api/v1/devices`, `/api/v1/search`) and retry with a real id |
| `409` | Conflicting state, such as an auth session already finished | Re-read state (`doctor`) before acting |
| `429` | Polling too fast or provider rate limit | Wait `retry_after_secs` / `interval_secs`, then retry |
| `502` / `504` | Upstream provider failed or timed out | Treat as `unreachable`; retry later; don't ask for a new key |
| `503` | Brain still starting, or the action needs setup first | Poll `/health`, then follow `next_steps` |

---

## Security model, briefly

- `secrets.toml` is created `0600` and the brain warns if it's readable by others. Never commit it, and
  never read it into an agent's context.
- Provider plugins are sandboxed WebAssembly components. The host injects a credential only for that
  slot's own domain and the plugin's declared role, and redacts echoes. Scrapers never see keys.
- The brain is meant for your LAN or tailnet. Don't port-forward `7420` to the internet. Use Tailscale
  for remote access. Note: `brain.require_auth = true` requires a paired Bearer token (`VELVET_TOKEN` /
  `VELVET_BEARER_TOKEN`) for non-setup MCP tools (`velvet_search`, `velvet_test_resolve`,
  `velvet_play_on_tv`, `velvet_import_history`) and is not yet supported by the Android TV / Fire TV
  client (leave `require_auth = false` while using TV clients on a trusted LAN/tailnet).
