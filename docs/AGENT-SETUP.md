# Velvet for agents: CLI, MCP, and API reference

This is the reference behind the [`velvet-setup` skill](../skills/velvet-setup/SKILL.md). The skill is the
playbook; this page is the contract. It covers the `velvet-brain` subcommands and their JSON, wiring
`velvet-brain mcp` into coding agents, the MCP tools, the setup and diagnostics HTTP endpoints, and the
error format.

**Two rules hold everywhere:**

1. **Secrets never transit the agent.** Credentials enter through an OAuth device code
   (`auth`, `velvet_start_device_auth`), user-run host prompts (`addon add`, `adapter add`), or the brain's own setup page (`setup-url` →
   `/remote#setup?token=…`, with the token in the URL fragment only). No command, tool, or endpoint
   returns a provider secret or a custom addon URL, and no CLI flag accepts one.
2. **JSON is additive.** New fields can appear in any object. Ignore unknown fields, and branch on
   documented fields and error `code`s, never on human-readable text.

---

## Install layouts

| | Prebuilt binary | Docker (`docker-compose.yml`) |
| --- | --- | --- |
| Binary | `~/.local/bin/velvet-brain` (+ `velvet` symlink) | `/usr/local/bin/velvet-brain` (+ `velvet`) |
| Config | `~/.config/velvet/velvet.toml` | `./config/velvet.toml` → `/config/velvet.toml` |
| Secrets | `~/.config/velvet/secrets.toml` (`0600`) | `./config/secrets.toml` → `/config/secrets.toml` (`0600`) |
| Data (SQLite 3 DB, artwork cache) | `~/.local/share/velvet/data` | `./data` → `/data` |
| Local admin token | `<data_dir>/admin.token` (`0600`, new on every start) | `/data/admin.token` (`0600`) |
| MCP HTTP token | `<data_dir>/mcp.token` (`0600`, optional, for `mcp --http`) | `/data/mcp.token` (`0600`) |
| First-run setup link | `<data_dir>/first-run-setup.url` (`0600`, until setup completes) | `/data/first-run-setup.url` |
| Plugins (`*.component.wasm`) | `~/.local/share/velvet/plugins` | `./data/plugins` → `/data/plugins` (core files refreshed from `/usr/share/velvet/plugins`) |
| Run a command | `velvet-brain <cmd> … --config ~/.config/velvet/velvet.toml` | `docker compose exec velvet velvet <cmd> …` |
| Service | `velvet-brain service install` (systemd user unit / launchd agent) | `restart: unless-stopped` |

Release assets (stable names, so `releases/latest/download/<asset>` always works):

| Asset | Contents |
| --- | --- |
| `velvet-brain-x86_64-unknown-linux-gnu.tar.gz` | Linux x86_64 (glibc ≥ 2.28) |
| `velvet-brain-aarch64-unknown-linux-gnu.tar.gz` | Linux arm64: Raspberry Pi 4/5, ARM servers (glibc ≥ 2.28) |
| `velvet-brain-aarch64-apple-darwin.tar.gz` | macOS on Apple silicon |
| `velvet-brain-x86_64-apple-darwin.tar.gz` | macOS on Intel x86_64 |
| `velvet-brain-x86_64-pc-windows-msvc.zip` | Windows 10 / 11 x64 (`velvet-brain.exe` + windowless `velvet-brainw.exe`) |
| `velvet-plugins.tar.gz` | The three core catalog and metadata components on their own |
| `velvet-tv.apk` | Android TV / Fire TV client, `armeabi-v7a` + `arm64-v8a` |
| `velvet-webos.ipk` | LG webOS TV client |
| `velvet-tizen-unsigned.wgt` | Samsung Tizen TV client (beta). Unsigned: it installs only after the owner signs it for their TV |
| `THIRD_PARTY_NOTICES.md` | Third-party attributions and licenses |
| `SHA256SUMS.txt` | Checksums for every asset above |

Each Unix tarball contains `velvet-brain`, a `velvet` symlink, `plugins/*.component.wasm`,
`velvet.example.toml`, `README.md`, `LICENSE` (AGPL-3.0-only), `LICENSE-MIT` (`velvet-proto` + `wit/`),
`THIRD_PARTY_NOTICES.md`, `VERSION`, and its own `SHA256SUMS.txt`. The Windows zip
contains `velvet-brain.exe`, `velvet-brainw.exe`, and the same plugins and notices (with no symlink).

Container image: `ghcr.io/getvelvet/velvet-brain:<version>` / `:latest`, `linux/amd64` + `linux/arm64`.
Build arguments, volumes, and environment are documented at the top of the [`Dockerfile`](../Dockerfile).

### Manual setup & optional provider plugins

If you prefer manual steps over the interactive `velvet-brain setup` wizard:

```bash
cfg=~/.config/velvet/velvet.toml                                          # default on Windows: %APPDATA%\Velvet\velvet.toml
velvet-brain init --config "$cfg"                                         # scaffolds velvet.toml + private secrets.toml
velvet-brain config set brain.plugins_dir "$HOME/.local/share/velvet/plugins" --config "$cfg"
velvet-brain config set brain.data_dir "$HOME/.local/share/velvet/data" --config "$cfg"
velvet-brain service install --config "$cfg"                              # systemd on Linux, launchd on macOS, Task Scheduler on Windows
```

To add the optional MIT-licensed Wasm scraper and debrid plugins from [`getvelvet/provider-pack`](https://github.com/getvelvet/provider-pack) after setup:

```bash
velvet-brain plugin install https://github.com/getvelvet/provider-pack/releases/latest/download/velvet-provider-pack.tar.gz
```

---

## CLI reference

Binary: `velvet-brain` (symlinked as `velvet`). Every subcommand accepts `--config PATH`. Without `--config`, CLI subcommands and `mcp` use the trusted per-user config (`$XDG_CONFIG_HOME/velvet/velvet.toml` / `~/.config/velvet/velvet.toml` on Linux/macOS, `%APPDATA%\Velvet\velvet.toml` on Windows, or `/config/velvet.toml` inside Docker) and ignore an untrusted working-directory `./velvet.toml`; only `serve` checks `./velvet.toml` first for local checkouts.
Commands that talk to a running brain accept `--brain URL` (default: the local brain,
`http://127.0.0.1:7420`). `--json` prints one machine-readable JSON document on stdout; logs and
progress go to stderr. Exit code `0` means success, `1` means runtime failure or an incomplete/unhealthy `doctor` report, and `2` means usage or
confirmation error.

Configuration precedence: built-in defaults < `velvet.toml` < `VELVET_*` environment variables <
command-line flags. Secrets: `secrets.toml` < `VELVET_*_API_KEY` environment variables.

### Credentials: local admin token and environment variables

No subcommand takes a secret as a flag, because argv shows up in `ps`, shell history, and process
accounting. The old `--token`, `--setup-token`, and `--client-secret` flags are gone.

Every time `serve` starts, it writes a new random 64-hex-character admin token to
`<data_dir>/admin.token` with mode `0600`. The CLI and MCP read the local `admin.token` only for the configured local loopback URL. They read the file themselves and send it as
`X-Velvet-Admin-Token`. They ignore the file if the mode isn't exactly `0600` or the contents aren't a
64-character hex token. Run admin commands on the brain host as the brain's user; inside Docker,
`docker compose exec velvet velvet …` reads `/data/admin.token`. Loopback alone doesn't grant admin
access, and requests with `Forwarded` / `X-Forwarded-For` headers never count as local.

For a brain on another machine, the user sets environment variables in their own shell or MCP client
config. Set `VELVET_BRAIN_URL` to that brain’s URL. Ambient admin, setup and bearer tokens are bound to its origin (scheme, host and port). An explicit `--brain URL` targeting a different origin does not receive them.

| Variable | Read by | Purpose |
| --- | --- | --- |
| `VELVET_ADMIN_TOKEN` | CLI, `mcp` | Admin scope on a remote brain: the contents of that brain's `admin.token`. It changes whenever the brain restarts. |
| `VELVET_BEARER_TOKEN` (or `VELVET_TOKEN`) | CLI, `mcp` | Durable paired bearer token. It's honored only when the brain has `brain.require_auth = true`. |
| `VELVET_SETUP_TOKEN` | CLI, `mcp` | Setup token from `setup-url`: diagnostics, devices, device profiles, custom addons, adapters, local libraries, plugins, reload. It can't mint new setup tokens. |
| `VELVET_MCP_TOKEN` | `mcp --http` | Dedicated inbound bearer token required by Streamable HTTP mode (at least 32 visible ASCII chars, distinct from outbound Brain credentials). Overrides `<data_dir>/mcp.token`. |
| `VELVET_TRAKT_CLIENT_SECRET` | brain, `auth trakt` (loopback only) | Secret for the user's own Trakt app (with `VELVET_TRAKT_CLIENT_ID`), when it isn't in `secrets.toml`. Never forwarded to remote `--brain` URLs. |
| `VELVET_BUILTIN_SCRAPERS` | brain | `true` / `false`. Overrides `[scrapers] builtin`; `false` runs only custom Stremio addons |
| `VELVET_ADAPTER_SYNC_INTERVAL_MINS` | brain | Overrides `[catalog] adapter_sync_interval_mins`; `0` turns the background adapter sync off |
| `VELVET_ADDON_<ID>_URL` | brain | A [custom Stremio addon](PLUGINS.md#custom-stremio-addons)'s URL (a secret). `<ID>` is the addon id upper-cased with `_` for `-`: `home-comet` → `VELVET_ADDON_HOME_COMET_URL` |
| `VELVET_ADDON_<ID>_NAME` | brain | Optional label for that addon (defaults to the id) |
| `VELVET_ADDON_<ID>_TIMEOUT_MS` | brain | Optional per-addon timeout, 500–15000 ms (default 5000) |
| `VELVET_ADDON_<ID>_ALLOW_PRIVATE_NETWORK` | brain | `true` lets that addon use plain http and LAN/loopback/Tailscale addresses (host-only opt-in) |
| `VELVET_ADDON_<ID>_PLAYBACK_LINKS` | brain | `true` indicates that this addon supplies video links for setup readiness. It grants no access. |
| `VELVET_ADDON_<ID>_ALLOW_P2P_ENGINE` | brain | `true` lets this addon's own engine stream torrents using its connection. Host-only, off by default. |
| `VELVET_NO_UPDATE_CHECK` | brain | `1` / `true` disables the background GitHub release check (also configurable via `brain.update_check = false` or `VELVET_UPDATE_CHECK=false`) |
| `VELVET_RELEASE_BASE` | `update` | Optional flat public HTTPS mirror base URL for release assets (`<base>/<asset>` and `<base>/SHA256SUMS.txt`; requires `--version TAG`) |

Addons defined through `VELVET_ADDON_*` are read-only over HTTP and never written to `secrets.toml`.
Prefer `secrets.toml` (via [`addon add`](#addon-list--addon-add--addon-import--addon-remove) or `setup-url`) for
addon URLs anyway: environment values are visible to anyone who can read the systemd unit file or run
`docker inspect`.

Adapter overrides use the same ID convention: `home-nas` becomes `HOME_NAS`. An adapter created entirely through the environment needs both kind and URL. Any adapter touched by an environment override is managed on the host and read-only over HTTP. The operator supplies credential values outside the agent.

| Variable | Meaning |
| --- | --- |
| `VELVET_ADAPTER_<ID>_KIND` | `jellyfin`, `plex`, or `webdav` |
| `VELVET_ADAPTER_<ID>_URL` | Server base URL or WebDAV root |
| `VELVET_ADAPTER_<ID>_NAME` | Display label |
| `VELVET_ADAPTER_<ID>_TOKEN` | Jellyfin / Plex access token or WebDAV bearer token |
| `VELVET_ADAPTER_<ID>_USERNAME`, `VELVET_ADAPTER_<ID>_PASSWORD` | WebDAV Basic auth credentials |
| `VELVET_ADAPTER_<ID>_USER_ID`, `VELVET_ADAPTER_<ID>_SERVER_ID` | Upstream user ID and pinned server identity |
| `VELVET_ADAPTER_<ID>_ENABLED` | Enable the adapter |
| `VELVET_ADAPTER_<ID>_ALLOW_PRIVATE_NETWORK` | Host-only opt-in for a LAN server |
| `VELVET_ADAPTER_<ID>_SYNC_WATCH_STATE`, `VELVET_ADAPTER_<ID>_IMPORT_WATCH_STATE` | Send watch state upstream or import it during sync, respectively |
| `VELVET_ADAPTER_<ID>_TIMEOUT_MS` | Request timeout in milliseconds (500–30000, default 10000) |

### `serve` (default)

```text
velvet-brain [serve] [--config PATH] [--bind ADDR] [--data-dir PATH] [--plugins-dir PATH] [--log-file PATH] [--no-web-remote]
```

Runs the brain: HTTP + WebSocket on `bind_addr` (default `0.0.0.0:7420`), the `/remote` web app and
setup wizard, and mDNS advertisement of `_velvet._tcp.local.` for TV auto-discovery. Running with no
subcommand is the same as `serve`.

At startup it writes a new [`admin.token`](#credentials-local-admin-token-and-environment-variables).
If setup has never completed, it also writes a one-time setup link (30-minute lifetime) to
`<data_dir>/first-run-setup.url` (mode `0600`) and logs only that file's path, never the link.
The first time setup completes, the brain revokes every outstanding setup token and deletes the file.

### `setup`

```text
velvet-brain setup [--no-service] [--no-open] [--non-interactive] [--config PATH] [--json]
```

Idempotent single-command onboarding for a local Brain across Linux, macOS, and Windows:

1. Scaffolds `velvet.toml` and `secrets.toml` (`0600` / protected NTFS DACL). When `--config` is omitted,
   uses the per-user config (`~/.config/velvet/velvet.toml` on Linux/macOS,
   `%APPDATA%\Velvet\velvet.toml` on Windows) — or `/config/velvet.toml` inside Docker's `/config`
   working directory — with absolute `data_dir` and `plugins_dir`, ignoring any `./velvet.toml` in CWD.
2. Installs and starts (or reuses a matching running) per-user background service (`systemd`, `launchd`,
   or Windows Task Scheduler), unless `--no-service` is passed.
3. Waits for local Brain readiness (`/health` and private `admin.token`).
4. Probes optional `ffmpeg` availability for Watch Here and prints OS/distro copy-paste install hints
   when missing (never runs `sudo` automatically).
5. Mints a short-lived `/remote#setup?token=…` link (token strictly in the `#` fragment), renders a
   compact UTF-8 half-block QR code for scanning from a phone on non-loopback LAN URLs, and optionally
   prompts to open the browser in interactive local terminals (`--no-open` or `--non-interactive` skips).

`--json` returns one object containing `config_path`, `secrets_path`, `data_dir`, `plugins_dir`,
`created_config`, `created_secrets`, `lan_url`, `tailscale_url`, `service`, `brain_reachable`,
`ffmpeg`, `setup` (the exact `SetupTokenResponse` shape from `setup-url --json`), `opened_browser`,
and `next_steps`. Without `--no-service`, `setup` exits `0` only when the Brain is reachable and a
setup link was minted (exiting `1` otherwise); with `--no-service`, scaffold-only runs exit `0`.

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

A full health report: config and paths, the running brain, loaded plugins, provider slot status,
custom Stremio addons, and connected devices. A running Brain can include recent addon link results
without making any requests. `--probe` contacts configured providers and checks addon manifests.
For a stream addon it also tries a sample search. This can use indexer search quota. It never
opens a playback link. Check `status` for manifest health and `sample_note` for setup advice.

JSON includes the [diagnostics report](#diagnostics-schema), `scraper_plugin_installed`,
`debrid_plugin_installed`, `custom_addon_configured`, and `next_steps`. Surface the suggested
commands when a provider or stream source is missing. `doctor --json` exits `1` when setup is incomplete or a health check fails. Parse the report even on this exit code.

### `library list` / `library test` / `library add` / `library update` / `library remove` / `library rescan`

Manage native `[[local_libraries]]` folders without hand-editing `velvet.toml`. When a local (or
`--brain URL`) Brain is reachable, commands call the setup-authenticated HTTP API and hot-reload the
live scanner automatically; when the local Brain is stopped, `list`, `test`, `add`, `update`, and
`remove` operate directly on `velvet.toml` atomically while preserving comments.

```text
velvet-brain library list [--brain URL] [--config PATH] [--json]
velvet-brain library test PATH [--id ID] [--removable] [--sentinel NAME] [--brain URL] [--config PATH] [--json]
velvet-brain library add PATH --name NAME --kind <movies|series|anime|mixed|videos> [--id ID] [--disabled] [--removable] [--sentinel NAME] [--nfo-precedence <fallback|prefer-nfo>] [--own-tab] [--brain URL] [--config PATH] [--json]
velvet-brain library update ID [--path PATH] [--name NAME] [--kind KIND] [--enable|--disable] [--removable|--fixed] [--sentinel NAME|--clear-sentinel] [--nfo-precedence <fallback|prefer-nfo>] [--own-tab|--no-own-tab] [--brain URL] [--config PATH] [--json]
velvet-brain library remove ID [--brain URL] [--config PATH] [--json]
velvet-brain library rescan [ID] [--brain URL] [--config PATH] [--json]
```

`library test` runs TOCTOU-free, OS-specific pre-flight checks (macOS Privacy/TCC, `/Volumes/<Name> 1`
mount conflicts, Windows protected roots / UNC / reparse points, Linux permissions / autofs, symlink
escapes, sentinel presence) and exits `1` when `ok` is `false`.

`--nfo-precedence` decides whose title, plot, dates and artwork a matched title shows. With `fallback` (the
default), `.nfo` files and local images only fill gaps in the catalog's. With `prefer-nfo`, the local ones win.
An `.nfo` with `<lockdata>true</lockdata>` wins either way. Changing the setting on a running Brain rescans the
library. `library list` reports it as `nfo_precedence`, spelled `fallback` or `prefer_nfo`. The flag also accepts
`prefer_nfo`.

`--kind videos` is for home videos, clips and recordings: nothing in the library is looked up or matched, and each
top-level folder is one card under **Collections**. `--own-tab` gives a library of any kind a Library tab of its own and
takes its titles out of All, Movies, TV Shows and Anime. `--no-own-tab` mixes them in again. A `velvet.toml` that uses
either one is refused by Velvet versions that don't know them.

### `adapter list` / `adapter add` / `adapter remove` / `adapter test` / `adapter sync`

```text
velvet-brain adapter list [--probe] [--config PATH] [--json]
velvet-brain adapter add ID --kind <jellyfin|plex|webdav> --url URL [--name NAME] [--username USER] [--user-id UID] [--allow-private-network] [--sync-watch-state] [--import-watch-state] [--tab-libraries NAME,...] [--timeout-ms N] [--no-validate] [--config PATH] [--json]
velvet-brain adapter remove ID [--config PATH] [--json]
velvet-brain adapter test ID [--config PATH] [--json]
velvet-brain adapter sync ID [--brain URL] [--config PATH] [--json]
```

Run `list`, `add`, `remove` and `test` on the brain host. `list --probe` checks the configured servers, and `test ID` checks one connection and reports its status and visible libraries. The **user** runs `add` in their terminal with the server base URL and enters the Jellyfin/Plex token, WebDAV bearer token, or WebDAV password (with `--username`) at the hidden stdin prompt. For private servers, include `--allow-private-network`. Public HTTPS servers can also be added on the user’s `setup-url` page.

`add` validates before saving by default. `remove` detaches a file-configured adapter and preserves Velvet watch history. Both request a local hot reload. `sync` asks a running brain to index the adapter and returns an inventory receipt with `state`, `scanned`, `matched`, and `unmatched`. A running brain also syncs every enabled adapter by itself, first a minute after startup and then every `catalog.adapter_sync_interval_mins`. After a failure it retries sooner, then backs off. If a server is only briefly unreachable during a background sync, its library stays available; changed or rejected credentials, a different server, or a failed `sync` you asked for withdraw it until the next good sync. Watch-state import and outbound sync are separate opt-ins. WebDAV does not support outbound watch-state sync.

`--tab-libraries` names the libraries of a Jellyfin or Plex server that get a Library tab of their own. To change it later, edit
`tab_libraries` under `[adapters.<id>]` in `secrets.toml` on the brain host, for example
`tab_libraries = ["Home Videos", "Concerts"]`. The user edits that file: never open it for them, as it holds their
credentials. Public HTTPS servers have a switch per library under **Media Servers** on the setup page.

### `plugin list` / `plugin install` / `plugin remove`

The Brain ships TMDb, Trakt, and AniList. For Wasm stream scrapers or debrid providers, install the
[companion provider pack](https://github.com/getvelvet/provider-pack) release archive (SHA-256 verified
automatically via its sibling `SHA256SUMS.txt`) or build it from source:

```text
velvet-brain plugin list [--config PATH] [--json]
velvet-brain plugin install SOURCE [--sha256 HEX] [--config PATH] [--json]
velvet-brain plugin remove ID [--config PATH] [--json]
```

Pass `https://github.com/getvelvet/provider-pack/releases/latest/download/velvet-provider-pack.tar.gz`
(or a local `velvet-provider-pack.tar.gz` / `.zip`) as `SOURCE` to install the entire pack in one command.
Local sources include a `.component.wasm` file, a component directory, or a `.tar.gz`/`.tgz`/`.zip`
archive. Remote sources **must** be public `https://` URLs (port 443, no credentials or percent-encoded
paths) and are **always** SHA-256 verified before extraction or loading — either against `--sha256 HEX`
or a verified sibling `SHA256SUMS.txt` in the same directory (never executing unverified remote bytes).
Every component is pre-validated in an isolated zero-network Wasmtime host (both standalone and merged
with existing plugins) before atomic publication and live hot-reload with automatic rollback on failure.
JSON lists the affected files, verified `sha256`, `verification` mode, and `reloaded`. `plugin list --json`
includes live metadata under `loaded` when diagnostics are reachable.

Run the command as the Brain user. In Docker, run `docker compose exec velvet velvet plugin install SOURCE`
with an HTTPS URL or a path inside the container. The default plugin directory is `/data/plugins`, persisted via the `./data` mount. On container startup core plugins auto-refresh from `/usr/share/velvet/plugins`; companion installs survive container replacement. For stream discovery you can also [configure a custom Stremio addon](#addon-list--addon-add--addon-import--addon-remove).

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
| `brain.update_check` | `true` (periodic background GitHub Releases check, zero telemetry; disable with `false` or `VELVET_NO_UPDATE_CHECK=1`) |
| `catalog.warm_interval_mins` | `30` |
| `catalog.adapter_sync_interval_mins` | `15` (background sync of every enabled Jellyfin/Plex/WebDAV adapter; `0` syncs only on request). Restart the brain to apply. |
| `catalog.prewarm_artwork` | `true` |
| `scrapers.builtin` | `true` (bundled Torrentio/Comet/Torz). `false` scrapes only custom Stremio addons. Restart the brain to apply. |

Use absolute paths. The brain doesn't expand `~`. Credentials are not config keys: use `auth` or
`setup-url`. Neither are addon URLs: use [`addon add`](#addon-list--addon-add--addon-import--addon-remove) or
`setup-url`.

### `auth`

```text
velvet-brain auth <realdebrid|trakt> [--config PATH] [--brain URL] [--client-id ID] [--no-wait] [--json]
velvet-brain auth poll <realdebrid|trakt> <SESSION_ID> [--config PATH] [--brain URL] [--json]
```

Agents start the flow with `--no-wait --json` and run `auth poll <provider> <SESSION_ID> --json` at the returned interval. In interactive waiting mode, the CLI runs the provider’s OAuth2 device-code flow. It prints `verification_url` and `user_code`, polls at the
provider's interval until the user approves, denies, or the code expires, then writes the token to
`secrets.toml` (`0600`) and tells the running brain to hot-reload. The raw token never appears on
stdout. Fields mirror `DeviceAuthStartResponse` and `DeviceAuthPollResponse` (see
[HTTP setup endpoints](#setup-endpoints)). Trakt needs an application client ID and secret, taken from
`secrets.toml`, `--client-id`, or `VELVET_TRAKT_CLIENT_ID`, plus `VELVET_TRAKT_CLIENT_SECRET` (loopback / brain host only; never forwarded to remote `--brain` URLs). There's
no secret flag.

### `setup-url`

```text
velvet-brain setup-url [--config PATH] [--brain URL] [--json]
```

Mints a single-purpose setup token (15-minute lifetime) and returns a browser URL of the form
`http://<lan-url>/remote#setup?token=…`. The user opens it on any device on the network and pastes API
keys into the brain's own page. JSON mirrors `SetupTokenResponse`:
`{ "token": "…", "expires_in_secs": 900, "setup_url": "http://…/remote#setup?token=…" }`. The token only
authorizes writing secrets for this short window; it is not a credential to any provider. Minting
needs admin scope: the local `admin.token`, which is read automatically, or `VELVET_ADMIN_TOKEN`
against a remote brain (a paired bearer token also works when `brain.require_auth = true`).

The token lives in the URL fragment (`#setup?token=…`; `#setup&token=…` also works), which browsers
never send to the server. It stays out of request lines, access logs, preload requests, and `Referer`
headers, and the page also sets `<meta name="referrer" content="no-referrer">`. The web remote strips
the token from the address bar as soon as it reads it. It ignores and scrubs legacy
`?setup_token=…` query links, because by the time the page runs, that token has already been sent to
the server.

### `pair-url`

```text
velvet-brain pair-url [--config PATH] [--brain URL] [--json]
```

Mints a short-lived (5-minute), single-use, 256-bit browser pairing link via `POST /api/v1/pairing/link`
and prints `http://<lan-url>/remote#pair=<token>` (and in `--json`, `{ "brain_name", "pair_url",
"expires_in_secs": 300, "single_use": true, "mdns_pair_url"?, "tailscale_pair_url"? }`). All returned
URLs carry the same single-use token, so open only one link. Requires `brain.require_auth = true`
(returns `409 AUTH_NOT_REQUIRED` on open-LAN brains) and admin scope: the local `admin.token` (read
automatically on the brain host) or `VELVET_ADMIN_TOKEN` / an enrolled Remote `VELVET_BEARER_TOKEN`
against a remote brain. Unlike reading `/api/v1/pairing`, `pair-url` never prints the persistent
6-digit manual code.

### `addon list` / `addon add` / `addon import` / `addon remove`

```text
velvet-brain addon list [--probe] [--config PATH] [--json]
velvet-brain addon add <ID> [--name NAME] [--allow-private-network] [--allow-p2p-engine] [--timeout-ms N] [--no-validate] [--config PATH] [--json]
velvet-brain addon import aiomanager [--url URL] [--allow-private-network] [--dry-run] [--include-disabled] [--timeout-ms N] [--no-validate] [--config PATH] [--json]
velvet-brain addon remove <ID> [--config PATH] [--json]
```

Manages [custom Stremio addons](PLUGINS.md#custom-stremio-addons) (AIOStreams, self-hosted Comet,
MediaFusion, your own Torrentio) in the local `secrets.toml`. Run it on the brain host as the brain's
user. For Docker, that's `docker compose exec velvet velvet addon …`.

- `list` shows each addon's id, label, origin (`scheme://host[:port]`), and status, never the URL.
  `--probe` fetches each manifest so `status` becomes `ok`, `invalid`, or `unreachable`.
- `add` reads the URL from stdin: a hidden prompt on a terminal, or piped input otherwise. It never
  accepts the URL as an argument, because argv leaks through `ps` and shell history. It checks the
  addon's manifest first unless you pass `--no-validate`, and warns when a sample scrape returns
  unusable results. If the sample finds video links, the Brain saves `playback_links = true`.
  Adding an id that already exists replaces its entry and flags. `--timeout-ms` takes
  500–15000 (default 5000). Ids are 1–32 lowercase letters, digits, or dashes, and can't reuse a
  plugin id or credential slot.
- `--allow-private-network` lets the addon use plain http and LAN, loopback, Tailscale, or ULA
  addresses, for an addon running on your own network. It's a host-operator flag: the HTTP setup API
  can never set it, and addons that have it are read-only over HTTP. Link-local and cloud-metadata
  addresses stay blocked either way.
- `--allow-p2p-engine` opts into the addon's own torrent engine. Only the host can grant this,
  and it makes the addon read-only over HTTP. For Usenet, leave it off and keep the torrent
  engine disabled on the AIOStreams server. See the [setup guide](for-users/AIOSTREAMS.md).
- `import aiomanager` pulls a one-time snapshot from an AIOManager Hydra endpoint (`GET /hydra/addons`), skips meta-only, catalog-only and duplicate entries (add a catalog-only addon with `addon add`), validates manifests concurrently (unless `--no-validate`), and saves compatible stream/subtitle addons atomically in one `secrets.toml` write without storing the AIOManager API key. The API key is read only from stdin (hidden prompt on a TTY, never argv). `--dry-run` prints the display-safe preview without modifying `secrets.toml`. With `--allow-private-network`, public addons still save without the LAN flag so they stay editable from the phone remote; only addons that target plain `http` or private hosts are marked host-managed.
- `remove` deletes the addon's entry from `secrets.toml`.

After writing the file, the CLI asks the running local brain to reload (`POST /api/v1/admin/reload`).
That step is best effort: if the brain isn't running or doesn't answer, the change applies the next
time it starts. Addons defined through `VELVET_ADDON_*` live in the environment, so change them there.

Agents: don't run `addon add` on the user's behalf, because the URL would pass through your context.
Hand the user a `setup-url` link, or have them run `addon add` in their own terminal.

### `service install`

```text
velvet-brain service install [--systemd|--launchd|--schtasks] [--print-only] [--config PATH] [--json]
velvet-brain service status|restart|uninstall [--systemd|--launchd|--schtasks] [--config PATH] [--json]
```

Installs and manages a per-user background service: a systemd user unit on Linux, a launchd agent on
macOS, or a Task Scheduler task (`\Velvet\VelvetBrain`) on Windows (auto-detected; force with
`--systemd` / `--launchd` / `--schtasks`). `--print-only` prints the unit, plist, or XML and the
commands it would run, without changing anything. Re-running updates the existing service in place.
On Linux, `service install` and `setup` check user lingering automatically, enable it via `loginctl enable-linger <user>` when permitted, or warn with the exact `sudo loginctl enable-linger <user>` command when elevated privileges are required. `service status` and `doctor` report lingering state, and `service uninstall` only disables lingering if Velvet enabled it.

### `update`

```text
velvet-brain update [--check] [--version TAG] [--allow-downgrade] [--no-restart] [--config PATH] [--json]
```

Checks GitHub Releases (`getvelvet/velvet`) and safely self-updates a user-installed binary across
Linux, macOS, and Windows:

- `--check` performs a dry-run check (verifying the release checksum manifest when `--version TAG` is
  pinned) and exits `0` with `{ current_version, latest_version, tag, update_available, target, install_kind, source, release_url }`,
  where `install_kind` is `user | docker | package | unmanaged`.
- `--version TAG` (alias `--to TAG`) pins a specific release tag (e.g. `v0.2.0`). Downgrades are refused
  (`downgrade_refused`) unless `--allow-downgrade` is also passed.
- Downloads the platform archive (`tar.gz` on Linux/macOS, `.zip` on Windows) and `SHA256SUMS.txt` over
  public-IP-only HTTPS with a strict GitHub host redirect allowlist, verifies the single expected SHA-256
  entry in constant time before extracting anything, extracts only an exact allowlist of release files,
  and binds the version three ways (release tag, required archive `VERSION`, and `<staged> --version --json`).
- Atomically replaces `velvet-brain` (+ `velvet` symlink on Unix; `velvet-brain.exe`, `velvet-brainw.exe`,
  and `velvet.exe` via random `.old` rename-aside on Windows), restarts the background service if it was
  running and pointed at the updated binary (unless `--no-restart`), verifies `/health` reports the new
  version (rolling back on failure), and then refreshes only the bundled core plugins (preserving
  user-installed companion pack plugins).
- Refuses to overwrite Docker containers (`managed_install`), system packages, Cargo `target/` builds, or
  group/world-writable install directories (`unsafe_install_dir`).
- Typed CLI error codes emitted in `--json` mode: `checksum_mismatch`, `archive_invalid`,
  `version_mismatch`, `download_failed`, `rate_limited`, `downgrade_refused`, `uncomparable_version`,
  `unsupported_platform`, `invalid_version`, `managed_install`, `unsafe_install_dir`,
  `mirror_unsupported`, `service_unhealthy`, `service_restart_failed`.
- Trust note: `update` uses the same SHA-256 verification against the release's `SHA256SUMS.txt` as
  `/install.sh` and `/install.ps1`. The running Brain only notifies about updates and never auto-applies
  them.

### `uninstall`

```text
velvet-brain uninstall [--purge-data] [--dry-run] [--yes] [--keep-binary] [--systemd|--launchd|--schtasks] [--config PATH] [--json]
```

Cleanly tears down a local Velvet Brain install:

- Stops and removes the per-user background service (`systemd`, `launchd`, or Windows Task Scheduler).
- Removes verified user-installed binaries (`velvet-brain`, `velvet` symlink/alias, `velvet-brainw.exe`,
  and leftover `.old` files; on Windows, finishes self-deletion and user `PATH` cleanup via a detached
  helper after exit), unless `--keep-binary` is passed.
- **Preserves by default** `velvet.toml`, `secrets.toml`, `data_dir` (`velvet.db`, watch history, artwork),
  `plugins_dir`, and logs, printing every preserved path.
- `--purge-data` deletes config, secrets (`secrets.toml`), allowlisted Velvet files inside `data_dir`
  and `plugins_dir`, and logs (removing directories only if empty, preserving any unrelated files).
  Requires `--yes` in non-interactive/`--json` mode (exits `2` with `confirmation_required`) or typing
  `yes` on a TTY. Enforces strict safety guards (`unsafe_purge_target`) against relative paths,
  `..` traversal, symlinks/junctions, `$HOME` / roots, source checkouts, and configured `local_libraries`.
- JSON output: `--dry-run` returns `{ dry_run: true, purge_data, service, remove, kept, refused }`;
  real runs return `{ dry_run: false, purge_data, service, removed, deferred, kept, refused }`.
- Typed CLI error codes: `confirmation_required` (exit `2`), `cancelled` (exit `2`),
  `unsafe_purge_target`, `service_uninstall_failed`, `brain_still_running`, `cleanup_helper_failed`.

### `tv discover` / `tv sideload` / `tv profile`

```text
velvet-brain tv discover [--json]
velvet-brain tv sideload <HOST> [--apk PATH] [--brain-url URL] [--json]
velvet-brain tv profile <DEVICE_ID> --audio-output <optical_spdif|hdmi_earc|stereo_pcm> [--max-bitrate-mbps N] [--name NAME] [--brain URL] [--config PATH] [--json]
```

The APK supports Android 7.1+ and Fire OS 6+ (`minSdk 25`) with OpenGL ES 3.0+.
Hardware tests cover Android 9+ and Fire OS 7+. The community validated the Fire OS 6 Stick
(`AFTMM`). Full hardware testing is still pending for that model.

`discover` scans the LAN for Android TV / Fire TV devices and lists their host, model, and whether ADB
is reachable. `sideload` connects over ADB (`HOST` or `HOST:5555`), installs or upgrades the APK, and
launches Velvet. The first connection needs the user to accept the "Allow debugging" prompt on the TV.
Requires `adb` on the host running the command.

With `--brain-url`, `sideload` provisions the brain address before launching the app, through the TV
app's ADB-only provisioning receiver. This works on all supported release builds, including Fire TV.
If the TV rejects the URL, `sideload` returns `provision_failed` and leaves the APK installed.
To set the address by hand, run

```bash
adb shell am broadcast -n tv.getvelvet/.ProvisioningReceiver -a tv.getvelvet.ACTION_PROVISION \
  -f 0x20 --es brain_url http://<brain-lan-ip>:7420
```

`-f 0x20` (`FLAG_INCLUDE_STOPPED_PACKAGES`) reaches an app that hasn't been opened since install. The
receiver also takes `--es audio_output optical_spdif|hdmi_earc|stereo_pcm`, and `auto` for either
extra clears it. On success `am broadcast` prints `result=-1` with
`{"ok":true,"applied":[…],"brain_url":…}`. On failure it prints `result=0` with
`{"ok":false,"error":"<code>","message":…}`. The manifest guards the receiver with
`android.permission.DUMP`, which the ADB shell holds and ordinary apps can't get. Release builds
ignore launch-intent extras (`am start … --es brain_url`); those work only on debug builds.

`tv profile` sets a device’s audio output for stream ranking. Get the device ID from `doctor --json` or MCP `velvet_list_devices`. The CLI supplies the credential for the device profile route. MCP exposes the same operation as `velvet_set_device_audio_profile`.

**LG webOS TV (Preview).** Enable Developer Mode and configure SSH access to the TV (`~/.config/velvet/webos_tv_key` by default, or pass `--key PATH`). Download the release asset `velvet-webos.ipk`, then run this from a Velvet checkout to install and launch it without a Zig/Wasm rebuild:

```text
bash scripts/sideload-webos.sh --ipk velvet-webos.ipk --tv <tv-ip> [--key PATH]
```

**Samsung Tizen TV (Beta, 2020 and newer).** The TV accepts only packages signed with a Samsung certificate that lists its own device ID, so the user has to create one first in Samsung's Certificate Manager; an agent cannot do that step for them. With the certificate profile, Developer Mode, and the release asset `velvet-tizen-unsigned.wgt` in place, run this from a Velvet checkout ([full guide](../client-tv/tizen/README.md)):

```text
bash scripts/sideload-tizen.sh --wgt velvet-tizen-unsigned.wgt --profile <certificate-profile> --tv <tv-ip>
```

### `import`

```text
velvet-brain import <redlight|json> <PATH> [--brain URL] [--dry-run] [--batch-size N] [--dump-json PATH] [--json]
```

Imports watch history and resume points into the brain (`POST /api/v1/progress/batch`, idempotent,
batched). `redlight` reads a Kodi Red Light `watched.db`; `json` reads a canonical Velvet export (`-`
reads stdin). `--dry-run` parses and reports counts without writing. Re-importing the same file is
safe. On a `require_auth` brain, the bearer token comes from `VELVET_BEARER_TOKEN` or `VELVET_TOKEN`.

### `mcp`

```text
velvet-brain mcp [--brain URL] [--http ADDR] [--allow-non-loopback] [--config PATH]
```

Runs a Model Context Protocol server exposing the [tools below](#mcp-tools). It's a thin
client of the brain's HTTP API, so the brain must be running. By default it speaks newline-delimited
JSON-RPC on **stdio** (logs go to stderr; stdout carries only MCP frames). Pass `--http ADDR` (for
example `--http 127.0.0.1:7421`) to run the opt-in **Streamable HTTP** listener on `/mcp` instead.

Pass `--config /absolute/path/to/velvet.toml` for a nonstandard install. Without that flag MCP ignores an untrusted `./velvet.toml` in its launch directory. Against the configured loopback brain it reads `<data_dir>/admin.token` automatically and reloads the local token after a `401` (for example, when the brain restarts). For remote access it takes
origin-bound outbound credentials from `VELVET_ADMIN_TOKEN`, `VELVET_BEARER_TOKEN` / `VELVET_TOKEN`, or
`VELVET_SETUP_TOKEN` ([details](#credentials-local-admin-token-and-environment-variables)), never from flags.

In `--http` mode, inbound bearer auth is mandatory via `VELVET_MCP_TOKEN` or `<data_dir>/mcp.token`
(`0600` on Unix, private NTFS ACL on Windows) and must be distinct from outbound Brain credentials.
Binding is restricted to loopback (`127.0.0.1`, `[::1]`, `localhost`) unless `--allow-non-loopback`
is passed explicitly.

---

## MCP server

Register `velvet-brain mcp` as a **stdio** server on the brain host, where it picks up the local
`admin.token` by itself. For Docker, run it inside the container so it reads `/data/admin.token`:
command `docker`, args `["exec", "-i", "velvet-brain", "velvet", "mcp"]`. When the brain runs on
another machine, add `"--brain", "http://<host>:7420"`, and have the user put a credential in the
client's `env` block together with a matching `VELVET_BRAIN_URL`. On a `require_auth` brain, a paired `VELVET_BEARER_TOKEN` is the durable
choice. `VELVET_ADMIN_TOKEN` works on any brain but stops working when that brain restarts.

The stdio server negotiates MCP protocol versions `2025-11-25`, `2025-06-18`, `2025-03-26`, and `2024-11-05`.

**Claude Code**

```bash
claude mcp add velvet --scope user -- velvet-brain mcp
```

For a Docker install, register the container command instead:

```bash
claude mcp add velvet --scope user -- docker exec -i velvet-brain velvet mcp
```

**Claude Desktop** uses `~/Library/Application Support/Claude/claude_desktop_config.json` on macOS and `%APPDATA%\Claude\claude_desktop_config.json` on Windows. Set `command` to the actual absolute binary path. For example, on macOS:

```json
{
  "mcpServers": {
    "velvet": { "command": "/Users/user/.local/bin/velvet-brain", "args": ["mcp"] }
  }
}
```

On Windows, use `"command": "C:\\Users\\user\\AppData\\Local\\Velvet\\bin\\velvet-brain.exe"` in the same JSON. Replace `user` with the account name and restart Claude Desktop after saving.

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

### Streamable HTTP (`--http`)

When a remote MCP client or multi-server gateway (such as a self-hosted Executor) cannot spawn local
stdio processes on the brain host, run `velvet-brain mcp --http` as an opt-in Streamable HTTP
server on `/mcp`. It serves the exact same tool catalog and schemas as stdio (protocol versions
`2025-11-25`, `2025-06-18`, and `2025-03-26`), in stateless mode (`POST /mcp` returns JSON-RPC
responses or `202 Accepted` for notifications; `GET /mcp` and `DELETE /mcp` return `405 Method Not
Allowed` — no legacy SSE endpoint).

**1. Create a dedicated inbound MCP token** (at least 32 visible ASCII characters, separate from
any outbound Brain credential):

```bash
# Option A: private token file next to velvet.db (recommended on the brain host; umask avoids any permission race)
(umask 077; openssl rand -hex 32 > ~/.local/share/velvet/data/mcp.token)

# Option B: environment variable (useful in Docker or systemd EnvironmentFile)
export VELVET_MCP_TOKEN="$(openssl rand -hex 32)"
```

On Windows, `<data_dir>/mcp.token` must have a private NTFS ACL (granting access only to the
current user, `SYSTEM`, and `Administrators`), or pass `VELVET_MCP_TOKEN` in the environment.
`velvet-brain mcp --http` refuses to start if no MCP token is configured, if `mcp.token` has weak
permissions or is a symlink, or if the MCP token matches an outbound Brain credential. On the brain
host, the MCP server uses local `admin.token` (or your configured outbound credential), so treat the
MCP HTTP token as admin-equivalent for every exposed MCP tool.

**2. Start the loopback listener** and expose it through your own TLS-terminating reverse proxy or
encrypted tunnel (Caddy, Nginx, Tailscale Serve, etc.):

```bash
# On the brain host (uses local admin.token automatically, or VELVET_BEARER_TOKEN on a require_auth brain)
velvet-brain mcp --http 127.0.0.1:7421

# Long-running listener against a require_auth brain (durable paired bearer survives brain restarts)
VELVET_BRAIN_URL="http://127.0.0.1:7420" \
VELVET_BEARER_TOKEN="<paired-brain-token>" \
velvet-brain mcp --http 127.0.0.1:7421
```

Binding defaults strictly to loopback (`127.0.0.1:<port>`, `[::1]:<port>`, or `localhost:<port>`).
If you run inside a container or behind a proxy on another interface, pass `--allow-non-loopback`
explicitly and terminate TLS before traffic crosses any untrusted network — bearer tokens and
setup/pair links travel in plaintext on the listener socket itself. Set your reverse proxy's read
timeout to at least 120 seconds (calls such as `velvet_sync_adapter` can hold a buffered response
that long). Configure `brain.lan_url` so setup links from `velvet_get_setup_url` (and LAN pairing
links) point at a reachable address, and configure `brain.tailscale_url` if you want
`velvet_get_pair_url` to also return a `tailscale_pair_url`.

**Security behavior on `/mcp`:**
- Every request must carry `Authorization: Bearer <VELVET_MCP_TOKEN>` (verified in constant time
  before any body is read or Brain call runs; missing or wrong tokens get `401 Unauthorized`).
- Designed for non-browser MCP clients and gateways: `Origin` is validated on every request
  (non-loopback browser `Origin` or duplicate `Origin` headers get `403 Forbidden`; non-browser
  clients and gateways without an `Origin` header are allowed, and external `Host` headers
  forwarded by reverse proxies are preserved).
- Responses set `Cache-Control: no-store` and no CORS headers.
- `velvet_import_history` over HTTP requires inline `entries` (reading local host files via `path`
  is disabled over HTTP).

**3. Register with an HTTP MCP client or gateway:**

**Claude Code**

```bash
claude mcp add --transport http velvet https://mcp.example.com/mcp \
  --header "Authorization: Bearer <VELVET_MCP_TOKEN>"
```

**Gateways (Executor and other Streamable HTTP clients):** configure the endpoint URL
(`http://127.0.0.1:7421/mcp` or your TLS proxy URL) with header
`Authorization: Bearer <VELVET_MCP_TOKEN>`. Every tool in `tools/list` includes MCP `annotations`
(`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`) so gateways can auto-allow
read-only tools (`velvet_search`, `velvet_doctor`, `velvet_list_devices`, `velvet_plan_status`,
`velvet_test_resolve`, list/check tools) while requiring approval for tools that act on a TV, mint
setup/pairing credentials, or mutate Brain state (`velvet_play_on_tv`, `velvet_commit`,
`velvet_plan`, `velvet_set_device_audio_profile`, `velvet_import_history`, `velvet_get_setup_url`,
`velvet_get_pair_url`, `velvet_rescan_local_library`, `velvet_sync_adapter`, device auth, plugin
install/remove).

### MCP tools

`tools/list` returns the authoritative JSON Schema for every tool. The summaries below say what each tool
is for and which HTTP contract its result mirrors.

| Tool | Purpose | Key inputs | Result |
| --- | --- | --- | --- |
| `velvet_doctor` | Health, slots, devices, `next_steps` | `probe` (bool) | [Diagnostics report](#diagnostics-schema) + `next_steps` |
| `velvet_start_device_auth` | Begin OAuth device code for `realdebrid` / `trakt` | `provider`, optional `client_id` | `DeviceAuthStartResponse`: `session_id`, `user_code`, `verification_url`, `expires_in_secs`, `interval_secs` |
| `velvet_poll_device_auth` | Check whether the user approved | `provider`, `session_id` | `DeviceAuthPollResponse`: `status` (`pending`/`authorized`/`expired`/`denied`), `retry_after_secs` |
| `velvet_get_setup_url` | Browser handoff for API keys, custom addon URLs, and media-server credentials | none | `SetupTokenResponse`: `setup_url`, `expires_in_secs` |
| `velvet_get_pair_url` | Mint a short-lived (5 min), single-use browser pairing link for a `require_auth` brain | none | `PairingLinkResponse`: `brain_name`, `pair_url`, `expires_in_secs`, `single_use`, optional `mdns_pair_url`/`tailscale_pair_url` |
| `velvet_list_local_libraries` | List configured folders and scan status | none | Local library inventory |
| `velvet_test_local_library` | Check a folder before adding it | `path`, optional `id`, `removable`, `sentinel` | Local library diagnostic |
| `velvet_rescan_local_library` | Request a targeted scan | `id` | Scan receipt |
| `velvet_list_adapters` | Inspect configured media servers | none | Display-safe adapter inventory |
| `velvet_sync_adapter` | Refresh an adapter’s inventory | `id` | Adapter sync receipt |
| `velvet_list_plugins` | Inspect installed components | none | Plugin inventory |
| `velvet_install_plugin` | Install a verified public HTTPS component or pack within the HTTP plugin policy | `url`, optional `sha256` | Verified install receipt |
| `velvet_remove_plugin` | Remove an eligible third-party component | `id` | Removal receipt |
| `velvet_update_status` | Read the brain’s cached release check | none | `UpdateStatus` |
| `velvet_list_devices` | Connected TVs and remotes | none | `ConnectedDeviceSummary[]` with `profile` and `telemetry` |
| `velvet_set_device_audio_profile` | Tune ranking for the audio path | `device_id`, `audio_output` (`optical_spdif`/`hdmi_earc`/`stereo_pcm`) | Updated `DeviceProfile` |
| `velvet_test_resolve` | End-to-end scrape + debrid cache check + rank, no playback | `media_id`, `title`, `kind`, optional `tmdb_id`/`imdb_id`/`year`/`season`/`episode`/`device_id` | `StreamResolveResponse` summary: `elapsed_ms`, candidate counts, `auto_play`, top 10 ranked candidates |
| `velvet_search` | Find a title | `query`, optional `kind` | Compact bounded search results (`media_id`, `kind`, `title`, optional `year`, `tmdb_id`, `imdb_id`; free-text descriptions omitted) |
| `velvet_play_on_tv` | Start a title on a TV: plans, then commits once | `device_id`, `media_id`, optional `season`/`episode`/`stream_id` | `status` (`confirmed` once the TV is playing it, `sent` when it didn't confirm within 8 s), `plan_id`, `command_id`; `device_offline` when the TV isn't connected |
| `velvet_plan` | Preview a TV action without changing any screen | `intent` (`play`/`stop`), `device_id`, optional `media_id`/`season`/`episode`/`stream_id`/`start_secs`/`idempotency_key` | `PlanResponse`: `plan_id`, `expires_at` (120 s), `effects`, `risk`, `preconditions` |
| `velvet_commit` | Run a plan once; retries replay the stored result | `plan_id`, optional `idempotency_key` (the plan's own) | `CommitResponse`: `state` (`confirmed`/`sent_unconfirmed`/`stale`), `replayed`; a stale plan is refused with a plain-sentence `diff` |
| `velvet_plan_status` | Where a plan stands | `plan_id` | `planned`/`committed`/`expired`, plus the commit result |
| `velvet_import_history` | Canonical JSON history migration (for Kodi Red Light SQLite, use `velvet-brain import redlight`) | `entries` or `path` (canonical JSON, ≤ 50 MiB), optional `dry_run` | Parsed / imported / skipped counts |

`velvet_play_on_tv` and `velvet_commit` change what's on someone's TV. Call them only when the user asked
for that. `velvet_plan` is safe to call first: it previews the effects and touches nothing. Plans,
commits and the phone handoff are described in [HANDOFF.md](HANDOFF.md).

The user adds a Stremio addon in Velvet's setup page or at a hidden prompt on the host. Never ask
for an install link. Use `velvet_get_setup_url` for the private setup page and `velvet_doctor` for
the resulting status. Check recent link results before requesting a probe that may use search quota.

## HTTP API

Base: `http://<brain>:7420`. JSON bodies are defined canonically in
[`crates/velvet-proto/src/lib.rs`](../crates/velvet-proto/src/lib.rs). `GET /api/v1` returns a
self-describing index of the endpoints this brain serves, so check it when in doubt. The streaming, home,
progress, artwork, and WebSocket routes are listed in [ARCHITECTURE.md](ARCHITECTURE.md#http--websocket-api-contract-7420).

With `brain.require_auth = true`, control routes need `Authorization: Bearer <token>` from the pairing
exchange. `/health` and pairing stay open.

Admin and setup routes are scoped whether or not `require_auth` is on. Being on loopback isn't
enough, and requests carrying `Forwarded` / `X-Forwarded-For` are never treated as local:

| Routes | Accepted credentials |
| --- | --- |
| `POST /api/v1/setup/token` | `X-Velvet-Admin-Token`, or a paired bearer token (`require_auth` brains only) |
| `/api/v1/diagnostics`, `GET /api/v1/devices`, `POST /api/v1/devices/{id}/profile`, `/api/v1/admin/reload`, `/api/v1/setup/addons*`, `/api/v1/setup/adapters*`, `/api/v1/setup/local-libraries*`, `/api/v1/setup/plugins*` | Admin token, `X-Velvet-Setup-Token`, or a paired bearer token (`require_auth` brains only) |
| `/api/v1/setup/secrets`, `/api/v1/setup/validate`, `/api/v1/setup/auth/*` | Same, plus unauthenticated loopback/LAN access on an open brain until setup first completes |

Without a valid credential these return `401`. Every route except `/api/v1/setup/token` uses code
`SETUP_TOKEN_REQUIRED`, with a hint to use the first-run link or `velvet-brain setup-url`.

### Discovery and diagnostics

| Endpoint | Method | Purpose |
| --- | --- | --- |
| `/health` | `GET` | Liveness + `version` + uptime + plugin/ranker status + `custom_addon_count` (used by the Docker `HEALTHCHECK`). Public, so addons appear only as a count. |
| `/api/v1` | `GET` | Endpoint index |
| `/api/v1/system/update` | `GET` | Cached release update status (`UpdateStatus`: `current_version`, `latest_version`, `update_available`, `status`, `release_url`, `checked_at`, `enabled`, `install_kind`). Standard control route (accessible to enrolled TV and Remote bearers when `require_auth = true`). Strictly read-only from the 12h in-memory cache; never triggers outbound GitHub requests. |
| `/api/v1/diagnostics` | `GET` | [Diagnostics report](#diagnostics-schema) (includes cached `update` status); `?probe=1` adds live provider checks (never triggers update-check fetches) |
| `/api/v1/devices` | `GET` | `ConnectedDeviceSummary[]` |
| `/api/v1/devices/{device_id}/profile` | `POST` | Body `DeviceProfilePatchRequest` (every field optional) → updated `DeviceProfile` |

### Setup endpoints

| Endpoint | Method | Body → Response |
| --- | --- | --- |
| `/api/v1/setup/status` | `GET` | → `SetupStatusResponse { needs_setup, require_auth, playback_addon_configured, slots: SetupSlotInfo[] }` |
| `/api/v1/setup/token` | `POST` | → `SetupTokenResponse { token, expires_in_secs, setup_url }` |
| `/api/v1/setup/secrets` | `POST` | `SetupSecretUpdateRequest { slot, value, persist }` → `SetupSecretUpdateResponse { slot, configured, persisted, needs_setup }` |
| `/api/v1/setup/validate` | `POST` | `SetupValidateRequest { slot, value? }` → `SetupValidateResponse { slot, valid, status }` |
| `/api/v1/setup/auth/{provider}/start` | `POST` | Agent sends `{}` or `{ client_id }` → `DeviceAuthStartResponse` |
| `/api/v1/setup/auth/{provider}/poll` | `POST` | `DeviceAuthPollRequest { session_id }` → `DeviceAuthPollResponse { status, retry_after_secs }` |
| `/api/v1/setup/addons` | `GET` | → `SetupAddonsResponse { builtin_scrapers, max_addons, addons: AddonInfo[] }` |
| `/api/v1/setup/addons` | `POST` | `SetupAddonUpdateRequest { id?, name?, url?, timeout_ms?, catalogs?, clear, validate, persist }` → `SetupAddonUpdateResponse { id, addon, removed, persisted, validated?, warning? }` |
| `/api/v1/setup/addons/validate` | `POST` | `SetupAddonValidateRequest { id }` or `{ url }` → `SetupAddonValidateResponse { id?, valid, status, problem?, manifest_name?, sample_streams?, sample_torrents?, warning? }` |
| `/api/v1/setup/addons/aiomanager/preview` | `POST` | `SetupAioManagerPreviewRequest { url, api_key }` → `SetupAioManagerPreviewResponse { import_id, expires_in_secs, source_origin, total_remote, truncated, configured_addons, max_addons, remaining_slots, items }` |
| `/api/v1/setup/addons/aiomanager/import` | `POST` | `SetupAioManagerImportRequest { import_id, keys, validate?, persist? }` → `SetupAioManagerImportResponse { imported_count, skipped_count, failed_count, persisted, results, addons }` |
| `/api/v1/setup/local-libraries` | `GET` | → `{ libraries: SetupLocalLibraryView[], config_writable, os }` (setup-token scope, `no-store`) |
| `/api/v1/setup/local-libraries/test` | `POST` | `{ path, id?, removable?, sentinel? }` → `LocalLibraryDiagnostic` (rate-limited, zero config writes) |
| `/api/v1/setup/local-libraries` | `POST` | `{ id?, name, path, kind, enabled?, removable?, sentinel? }` → `201 { library, needs_setup, setup_completed }` |
| `/api/v1/setup/local-libraries/{id}` | `PATCH` | Partial `{ name?, path?, kind?, enabled?, removable?, sentinel? }` → `200 { library, needs_setup, setup_completed }` |
| `/api/v1/setup/local-libraries/{id}` | `DELETE` | → `200 { id, removed: true, needs_setup }` (preserves watch progress, history, pins, and release facts) |
| `/api/v1/setup/local-libraries/{id}/rescan` | `POST` | → `202 { id, job_id, state: "queued" \| "running", coalesced }` (single-flight targeted rescan) |
| `/api/v1/setup/plugins` | `GET` | → `{ plugins: SetupPluginView[], max_plugins }` (never exposes host filesystem paths) |
| `/api/v1/setup/plugins/install` | `POST` | `{ url, sha256? }` → `{ installed: SetupPluginView[], filenames, sha256, verification, source_origin, reloaded: true }` |
| `/api/v1/setup/plugins/{id}` | `DELETE` | → `{ id, filename, removed: true, reloaded: true }` (bundled core plugins refused with `409 PLUGIN_BUNDLED`) |
| `/api/v1/admin/reload` | `POST` | Refresh credentials from `secrets.toml`. Use `?plugins=1` (admin token) to reload Wasm components, or `?libraries=1` (admin token) to reload `[[local_libraries]]` from `velvet.toml`. |
| `/remote` | `GET` | Phone remote (embedded in the binary); `/remote#setup?token=…` is the secret-safe setup wizard |

`/api/v1/setup/secrets` and `/api/v1/setup/validate` accept secret values. They exist for the
`/remote#setup` page the **user** types into. Agents should not call them with real credentials.
`SetupSlotInfo` is `{ slot, label, role, auth_mode, docs_url, configured }`, and `docs_url` tells the
user where to get the key.

### Custom addon endpoints

The `/api/v1/setup/addons*` routes back the addon section of `/remote#setup`. They use the
setup-token scope from the table above, with no first-run exception. The addon `url` is a secret, just
like a slot value: agents never send one. Listing addons, validating one by `id`, and removing one the
user asked to remove don't involve the URL.

`AddonInfo`, the only view of an addon any endpoint returns:

```jsonc
{
  "id": "aiostreams",
  "name": "AIOStreams",
  "origin": "https://aio.example.com", // scheme://host[:port], never the path; null when the URL is invalid
  "private_network": false,            // host-only allow_private_network opt-in
  "from_env": false,                   // defined through VELVET_ADDON_* variables
  "managed_on_host": false,            // environment, host-only grants or a malformed entry
  "timeout_ms": 5000,
  "playback_links": true,              // optional hint for setup readiness
  "status": "unchecked",               // same values as slots[].status
  "problem": "…",                      // optional; fixed text, never the URL
  "catalogs": [                        // optional; catalog shelves and whether Lists shows them
    { "key": "movie:top", "name": "Top", "section": "movies", "enabled": true }
  ]
}
```

`POST /api/v1/setup/addons`:

- **Create or update:** `{ "name"?, "id"?, "url"?, "timeout_ms"?, "catalogs"?, "validate"?: true, "persist"?: true }`.
  With an explicit `id`, that addon is updated (or created); `url` is optional for an existing id and
  the stored URL is kept. Without `id`, the request only ever creates: the id is a slug of `name` (or
  of the manifest's name), suffixed `-2`, `-3`, … when taken or reserved, so adding a second
  "AIOStreams" never replaces the first one's URL. A URL sent over HTTP is always public scope (https,
  public host). LAN addons are set up on the brain host only.
- **Pick catalogs:** `{ "id": "aiostreams", "catalogs": ["movie:top"], "validate": false }` replaces the shelves shown
  under Lists; `[]` shows none. Without `catalogs` the pick is kept, unless `url` changes to another addon.
- **Remove:** `{ "id": "aiostreams", "clear": true }`.
- `persist: false` keeps the change in memory (until the next restart or reload) instead of writing
  `secrets.toml`.
- `validate` (default `true`) checks the manifest before saving and, for a new URL, runs the same
  sample scrape as `/validate`; `warning` says when nothing in it is playable. A validating save takes one
  slot of the 30-per-minute addon probe budget, which `/validate` and diagnostics `probe=1` (one slot
  per addon checked; the rest stay `unchecked`) share.
- Over HTTP, a hostname whose DNS answers are all private is reported exactly like one that doesn't
  resolve (`unreachable`, "request failed"), so probes can't map internal names. The brain host's
  `velvet-brain addon add` says precisely when a name resolves to a private address.
- `timeout_ms` outside 500–15000 is rejected with `INVALID_ADDON` (values hand-written in
  `secrets.toml` are clamped instead).

`POST /api/v1/setup/addons/validate` takes `{ "id" }` for a configured addon or `{ "url" }` for a
candidate. A manifest must advertise `stream`, `subtitles` or `catalog`. Only a stream addon gets a sample
search. `sample_streams` is the result count. `sample_torrents` and `sample_links` count torrent
hashes and usable video links. Optional counts explain other results, including `sample_nzb_only`,
`sample_login`, `sample_base_url_mismatch`, `sample_no_size` and `sample_unreachable`. Surface
`warning` even for a mixed sample. `manifest_name` can prefill the label. When validating a
configured non-host-managed addon by `id` finds `sample_links > 0`, the Brain upgrades its
`playback_links` readiness flag to `true`.

`POST /api/v1/setup/addons/aiomanager/preview` and `POST /api/v1/setup/addons/aiomanager/import`
implement stateless one-click import from AIOManager's Hydra pull endpoint (`GET /hydra/addons`):

- Preview enforces `NetworkScope::Public`, never follows redirects with `X-API-Key`, drops the API
  key immediately after fetching, and returns display-safe items plus a 10-minute RAM-only
  `import_id` (never returning `transportUrl` or upstream logos).
- Import accepts `{ import_id, keys, validate?, persist? }`, validates selected manifests
  concurrently without bulk stream scraping (sampling at most one stream addon when Velvet has no
  playback source yet), and writes all passing addons in one atomic `secrets.toml` update.
- Upstream key rejection returns `422 AIOMANAGER_KEY_REJECTED` (never Brain `401`); an expired
  preview returns `410 ADDON_IMPORT_EXPIRED`.

An addon link arrives as a candidate with an opaque `<addon>:play:<ticket>` id and no `info_hash`
or `direct_url`. `POST /api/v1/streams/play` resolves that ticket only when the user wants playback.
It can use provider bandwidth and indexer grabs. On success the player gets an eligible public
file or a private Brain URL. Use the returned lease for release. Never share or log either URL.
A ticket can expire or be evicted. Changing the addon can invalidate it earlier.

Live diagnostics can include `addons[].recent_plays`, the last six ticket resolutions within the
past hour, newest first. Each contains only `code` and `age_secs`. `RESOLVED` means a link was
obtained, with no guarantee of a decoded frame. Cached outcomes count as requests. This history
is in memory and is discarded when the addon is removed or replaced. Errors alone do not turn a
healthy manifest into a failed probe.

| Playback status | Code | What to do |
| --- | --- | --- |
| 409 | `ADDON_NOT_READY` | Wait for preparation or pick a different source. |
| 409 | `ADDON_P2P_REFUSED` | Choose a Usenet or debrid result. Leave the host's torrent policy alone. |
| 409 | `SUPERSEDED` | Another screen took over playback during recovery; yield instead of retrying. |
| 410 | `PLAYBACK_EXPIRED` | Resolve the title again. |
| 429 | `ADDON_RATE_LIMITED`, `ADDON_RETRY_PAUSED` | Wait a few minutes. Avoid retry loops. |
| 502 | `ADDON_ACCOUNT` | Have the user check their account in the addon. |
| 502 | `ADDON_BASE_URL_MISMATCH` | Match the configured scheme, host and port to AIOStreams' `BASE_URL`. |
| 502 | `ADDON_STREAM_UNSUPPORTED` | Choose a seekable video. Check for a proxy stripping byte ranges. |
| 502 | `ADDON_SOURCE_GONE`, `ADDON_PLAYBACK_FAILED` | Choose a different source. |
| 503 | `ADDON_PLAYBACK_BUSY` | Let another stream finish starting. |
| 503 | `BRAIN_NO_INTERNET` | Brain lost external internet; keep local/LAN copies playable and wait for WAN recovery. |

Addon error codes (same `ApiErrorBody` as [Errors](#errors); `error` is fixed text and never echoes the
URL):

| Status | `code` | Meaning | Agent action |
| --- | --- | --- | --- |
| `400` | `INVALID_ADDON` | Missing or malformed URL, bad id, or a private/LAN URL sent over HTTP | Have the user fix the input on the setup page |
| `404` | `ADDON_NOT_FOUND` | No addon with that id | Re-list with `GET /api/v1/setup/addons` |
| `409` | `ADDON_MANAGED_ON_HOST` | The addon is env-sourced or has a host-only network or torrent grant | Show `hint`: edit `secrets.toml` or `VELVET_ADDON_*` on the brain host |
| `409` | `ADDON_MANAGED_ON_HOST` | Also returned for hand-edited entries that `secrets.toml` can't parse | Fix the entry on the brain host |
| `409` | `ADDON_LIMIT` | Already at `max_addons` (16) | Remove one first |
| `409` | `ADDON_EXISTS` | Two creates raced for the same derived id | Retry |
| `422` | `VALIDATION_FAILED` | The manifest offers neither streams nor subtitles, or the addon rejected the request | Check the URL came from the addon's configure page |
| `502` | `VALIDATION_FAILED` | The addon was unreachable or timed out | Treat as `unreachable`; retry later |
| `429` | `RATE_LIMITED` | Addon probe budget spent (30 per minute) | Wait a minute, then retry |

### Local library setup endpoints

The `/api/v1/setup/local-libraries*` routes back the Local Libraries section of `/remote#setup`. They
require `SetupToken` scope (admin token, minted setup token, or enrolled Remote bearer when
`require_auth = true`) and are **never** reachable via the open first-run LAN path. All responses send
`Cache-Control: no-store`.

- `POST /api/v1/setup/local-libraries/test` validates lexical root policy before any syscall (protecting
  OS roots, automount trees such as `/net` and `/Network`, and Velvet's own data/config/secrets/plugins/web-remote
  directories), then inspects the directory via anchored `O_NOFOLLOW` / `FILE_OPEN_REPARSE_POINT` handles
  under a bounded blocking-pool permit and 5-second timeout (20 requests/min). Sentinel filenames must be
  dot-prefixed (e.g. `.velvet-mounted`). Returns structured
  `LocalLibraryDiagnostic { ok, status, os, checks[], issue?, fs_info?, sentinel }` with
  OS-specific remediation guidance (`permission_denied`, `protected_root`, `overlapping_root`,
  `symlink_refused`, `not_a_directory`, `not_found`, `mount_conflict`, `removable_not_mounted`,
  `sentinel_missing`, `sentinel_empty`, `sentinel_invalid`, `network_fs`, `timeout`) without echoing raw
  `io::Error` strings, filenames, entry counts, or canonical paths.
- `POST /api/v1/setup/local-libraries`, `PATCH /api/v1/setup/local-libraries/{id}`, and
  `DELETE /api/v1/setup/local-libraries/{id}` mutate `[[local_libraries]]` atomically in `velvet.toml`
  (preserving comments via `toml_edit`, file-locked, private atomic write-temp-rename), update SQLite in
  one transaction (rolling back `velvet.toml` on DB failure), hot-reload the live Brain snapshot, and
  rotate per-library playback leases so disabling/repointing/removing immediately revokes active tickets
  and streams.
- `POST /api/v1/setup/local-libraries/{id}/rescan` returns `202 Accepted` immediately with single-flight
  coalescing (`{ id, job_id, state, coalesced }`) and preserves `ScanCache` / diagnostics for unscanned
  libraries.

### Media-server adapter endpoints

The Jellyfin, Plex, and WebDAV setup routes require setup-token scope. Use an adapter ID to inspect, validate or sync an existing connection. When adding a public HTTPS server or updating credentials, the user enters the values in the brain’s setup page. Private-network and environment-managed adapters are configured on the host.

| Method and endpoint | Request and result |
| --- | --- |
| `GET /api/v1/setup/adapters` | Returns `{ adapters: AdapterInfo[], max_adapters }` with display-safe origin, status and inventory information. |
| `POST /api/v1/setup/adapters` | Create or edit with `SetupAdapterUpdateRequest` (kind, URL, credentials and optional settings). To remove, send `{ "id": "home", "clear": true }`. Returns `{ id, adapter, removed, persisted, validated?, warning? }`. |
| `POST /api/v1/setup/adapters/validate` | Send `{ id }` to probe a saved connection, or let the setup page submit candidate connection details. Returns `valid`, `status`, visible `libraries`, and optional server details or `problem`. |
| `POST /api/v1/setup/adapters/{id}/sync` | No body. Returns an `AdapterSyncReceipt` with state, counts and timestamps. |

The separate playback route `POST /api/v1/adapters/revoke` takes `{ uid, ticket }` to revoke an individual media, artwork or subtitle ticket. It returns `204` on success or `404` if there is no matching ticket.

### Verified remote plugin endpoints

The `/api/v1/setup/plugins*` routes require `SetupToken` scope (never first-run LAN) and return
`Cache-Control: no-store`.

- `GET /api/v1/setup/plugins` lists installed and loaded components (`id`, `filename`, sanitized `name`
  and `version`, `abi`, `roles`, `allowed_hosts`, `bundled`, `state: "loaded" | "unloaded"`), never host paths.
- `POST /api/v1/setup/plugins/install` accepts `{ "url": "https://…", "sha256"?: "<64 hex>" }` (6 installs
  per 10 minutes, single-flight concurrency guard → `409 INSTALL_IN_PROGRESS`). Local filesystem paths are
  strictly rejected over HTTP (`400 INVALID_URL`). Remote downloads enforce public HTTPS (port 443, no
  credentials, no `%`-encoded paths, no fragment), `PublicOnlyResolver` + `.no_proxy()`, max 5 public-HTTPS
  redirects, exact HTTP `200`, 20 MiB cap, and mandatory constant-time SHA-256 verification via explicit
  `sha256` (pinned digest) or a sibling `SHA256SUMS.txt` publisher integrity manifest (64 KiB cap; query
  strings forbidden in sibling mode; never falls back on mismatch). Supports `.component.wasm`, `.tar.gz`,
  `.tgz`, and `.zip` packs. Pre-validates every component standalone and merged with the existing inventory
  under a zero-network Wasmtime transport, enforces `meta.id == filename_stem`, reserves bundled core,
  curation, and credential-bearing provider-pack plugin IDs (`tmdb`, `trakt`, `anilist`, `seadex`, `mdblist`,
  `realdebrid`, `premiumize`, `torbox`, `alldebrid`) for host CLI / `velvet-brain update` (`409 ID_RESERVED`),
  rejects custom-addon and case-insensitive filename collisions (`409 ID_COLLISION`), and activates via
  checked reload with automatic backup restoration on failure (`422 ROLLED_BACK`).
- `DELETE /api/v1/setup/plugins/{id}` removes third-party `.component.wasm` files without following
  symlinks and hot-reloads; core bundled plugins (`tmdb`, `trakt`, `anilist`) are protected with
  `409 PLUGIN_BUNDLED`.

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

**Ready to stream** means the user has TMDb and a debrid provider or playback addon, an indexed
local folder, or a synced Jellyfin/Plex/WebDAV adapter. With a playback addon, check
`playback_addon_configured` on setup status or `addons[].playback_links` in diagnostics. A missing
debrid plugin alone does not mean setup failed. A subtitle or hash-only addon cannot supply video
on its own. A sample search can miss a working addon. See [setup detection](PLUGINS.md#behaviour).

For non-blocking agent shells, pair `velvet-brain auth <provider> --no-wait --json` with
`velvet-brain auth poll <provider> <session_id> --json` (or use MCP `velvet_start_device_auth` /
`velvet_poll_device_auth`). Setup tokens minted by `setup-url` are reusable for 15 minutes.

---

## Diagnostics schema

`GET /api/v1/diagnostics`, `velvet_doctor`, and `velvet-brain doctor --json` share this core:

```jsonc
{
  "version": "0.1.0",
  "brain_name": "Velvet Brain",
  "uptime_secs": 8123,
  "require_auth": false,
  "needs_setup": false,
  "ranker": "goose-c",
  "plugins": [
    { "id": "tmdb", "name": "TMDb", "version": "0.2.0", "roles": ["catalog"] }
  ],
  "slots": [
    { "slot": "tmdb",       "configured": true,  "status": "ok" },
    { "slot": "realdebrid", "configured": true,  "status": "ok" },
    { "slot": "premiumize", "configured": false, "status": "missing" }
  ],
  "builtin_scrapers": true,
  "addons": [
    {
      "id": "aiostreams", "name": "AIOStreams", "origin": "https://aio.example.com",
      "private_network": false, "from_env": false, "managed_on_host": false,
      "timeout_ms": 5000, "status": "ok"
    }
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
  // Additional fields serialized include lan_url, tailscale_url, optional tailscale_name_url, slots[].{label,role},
  // devices[].{model,online,now_playing}, and recent_resolves[].{media_id,title}.
  // doctor --json also adds: brain_reachable, config_path, config_ok, secrets_path,
  // secrets_permissions_ok, and next_steps.
}
```

| Field | Meaning |
| --- | --- |
| `slots[].status` | `missing` (not configured), `unchecked` (configured, not probed), `ok`, `invalid` (provider rejected it), `unreachable` (network/provider down; not proof the key is bad) |
| `builtin_scrapers` | Whether the bundled Torrentio/Comet/Torz scrapers run (`[scrapers] builtin`). `false` means only custom addons scrape. |
| `addons[]` | Custom Stremio addons as [`AddonInfo`](#custom-addon-endpoints): id, label, origin, flags, `timeout_ms`, `status`. `probe=1` turns `unchecked` into `ok`, `invalid`, or `unreachable` by fetching each manifest. An entry with `problem` is misconfigured and isn't scraped. Never includes the URL. |
| `adapters[]` | Configured media servers (omitted when empty). Includes ID, kind, display origin, signed-in state, health, and inventory counts when available. |
| `tailscale_url`, `tailscale_name_url` | Tailnet address and optional MagicDNS URL. Available through HTTP, MCP and CLI when detected or configured. |
| `ffmpeg`, `update` | Optional first line of the server’s FFmpeg version and cached `UpdateStatus` object. |
| `devices[].profile.audio_output` | `optical_spdif`, `hdmi_earc`, or `stereo_pcm` (Rust: `OpticalSpdif`, `HdmiEarc`, `StereoPcm`) |
| `devices[].telemetry` | What the TV last reported from its player; `null` until it plays something |
| `recent_resolves[]` | Newest first; `error` is set when a resolve failed |

Both MCP and CLI doctor add `next_steps`. The CLI also inspects its host and adds:

| CLI field | Meaning |
| --- | --- |
| `tailscale` | `state` (`running`, `stopped`, `not_found`) and `source` (`config`, `detected`, `none`) |
| `host` | OS, architecture, FFmpeg and ADB availability, with service, local library and power checks where available |
| `readahead` | Effective mode, config source, worker limit, chunk size in KiB, and per-stream and total limits in MiB |
| `firewall` | Optional Windows firewall status (`allowed`, `blocked`, `no_rule`, `unknown`) |
| `scraper_plugin_installed`, `debrid_plugin_installed`, `custom_addon_configured` | Booleans indicating available plugin roles and whether a custom stream source is configured |

---

## Errors

HTTP errors use one JSON shape (`ApiErrorBody`):

```json
{ "code": "SCREAMING_SNAKE_CASE", "error": "Human-readable explanation", "hint": "What to do next (optional)" }
```

- **Branch on `code`.** It's stable and machine-readable (`SCREAMING_SNAKE_CASE` on HTTP routes such as `SETUP_TOKEN_REQUIRED` / `UNAUTHORIZED` / `RATE_LIMITED`; lowercase `snake_case` on CLI/MCP local errors such as `brain_unreachable` / `provision_failed`). `error` is for logs, and its wording can change.
- **Show `hint` to the user** when it's present. It's written as the next action.
- Errors never contain secret values, even when a credential was the problem.

How to handle each status class:

| Status | Meaning | Agent action |
| --- | --- | --- |
| `400` / `422` | Malformed or invalid request | Fix the request; don't retry unchanged |
| `401` | Bearer token required (`require_auth`), `SETUP_TOKEN_REQUIRED` (no admin/setup/bearer credential), or setup token expired | Run the CLI on the brain host so it reads `admin.token`, pair, or mint a new `setup-url` |
| `403` | Not allowed from this client/origin | Use the CLI on the brain host or the tailnet URL |
| `404` | Unknown route, device, or media id | Re-list (`/api/v1/devices`, `/api/v1/search`) and retry with a real id |
| `409` | Conflicting state, such as an auth session already finished | Re-read state (`doctor`) before acting |
| `429` | Polling too fast or provider rate limit | Wait `retry_after_secs` / `interval_secs`, then retry |
| `502` / `504` | Upstream provider failed or timed out | Treat as `unreachable`; retry later; don't ask for a new key |
| `503` | Brain still starting, or the action needs setup first | Poll `/health`, then follow `next_steps` |

---

## Security model, briefly

- `secrets.toml` is created `0600` and the brain warns and repairs permissions back to `0600` on startup if it's readable by others. Never commit it, and
  never read it into an agent's context.
- `admin.token` and `first-run-setup.url` are `0600` files in the data directory. The CLI and MCP server
  read the admin token themselves, so agents never need to print it. The admin token rotates on every
  start. The first-run link is revoked and deleted once setup completes.
- Setup tokens travel only in URL fragments, and the web remote sets a `no-referrer` policy
  (`<meta name="referrer">`), so links don't leak through server logs or `Referer` headers.
- Provider plugins are sandboxed WebAssembly components. The host injects a credential only for that
  slot's own domain and the plugin's declared role, and redacts echoes. Scrapers never see keys.
- Custom Stremio addon URLs are secrets too. They live in `secrets.toml` (or `VELVET_ADDON_*`), a
  host-side client calls them, and every surface shows only id, label, and origin. Over HTTP an addon
  can only be https on a public host. LAN addons (`allow_private_network`) are a brain-host decision.
- The brain is meant for your LAN or tailnet. Don't port-forward `7420` to the internet. Use Tailscale
  for remote access. Note: `brain.require_auth = true` requires a paired Bearer token (`VELVET_TOKEN` /
  `VELVET_BEARER_TOKEN`) for non-setup MCP tools (including `velvet_update_status`, `velvet_search`, `velvet_test_resolve`,
  `velvet_play_on_tv`, `velvet_plan`, `velvet_commit`, `velvet_plan_status`, `velvet_import_history`). On TV clients, each TV enrolls once with the
  eight-digit code in `<data_dir>/tv-pairing-code` on the Brain host and pins the Brain's P-256
  identity fingerprint.
