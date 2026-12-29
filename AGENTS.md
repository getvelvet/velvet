# AGENTS.md

Contributor guide for coding agents working in `getvelvet/velvet`.

> Looking to install, configure, or troubleshoot a user's Velvet setup instead of developing the repo? Use [skills/velvet-setup/SKILL.md](skills/velvet-setup/SKILL.md) and [docs/AGENT-SETUP.md](docs/AGENT-SETUP.md).

## Repository map

| Path | Role |
| --- | --- |
| `crates/velvet-brain` | Headless Rust server (`axum`, LAN/mDNS discovery, playback proxy & LAN ignition, local libraries, Jellyfin/Plex/WebDAV adapters, Watch Here playback, web remote host, CLI) |
| `crates/velvet-db` | Embedded statically linked SQLite 3 (`rusqlite` bundled, WAL mode) database, watch history, pins, and schema migrations |
| `crates/velvet-plugins` | Wasmtime WASI Preview 2 / Component Model plugin host |
| `crates/velvet-ranker` | Pure-Rust release parser and stream ranker (Goose v2) |
| `crates/velvet-artwork`, `crates/velvet-mcp` | Artwork cache/encoding (`VET2`/`ETC2`) and MCP server |
| `crates/velvet-proto`, `wit/` | Wire types and WIT v2 plugin interface contracts (**MIT-licensed**) |
| `plugins/` | Built-in MoonBit Wasm catalog/metadata plugins (TMDb, Trakt, AniList); optional scraper/debrid plugins live in the separate MIT-licensed [`getvelvet/provider-pack`](https://github.com/getvelvet/provider-pack) repo |
| `client-tv/engine` | Zig (`0.17.1`) TV UI/layout/GL/Wasm core + desktop `velvet-sim` |
| `client-tv/android` | Kotlin Android TV / Fire TV shell (package `tv.getvelvet`, provisioning action `tv.getvelvet.ACTION_PROVISION`, Zero-GMS, Media3 ExoPlayer, JNI bridge) |
| `client-tv/web-shell` | Shared LG webOS + Samsung Tizen shell (`wasm32` Zig core + retained DOM); `scripts/stage-web-tv.py` overlays a platform on it |
| `client-tv/webos`, `client-tv/tizen` | Per-TV manifest and `js/platform.js` (the `VelvetPlatform` contract); Tizen adds `js/avplay-video.js`, AVPlay behind a media-element surface |
| `web-remote/` | Phone web remote and setup UI served by `velvet-brain` |
| `site/` | `getvelvet.tv` Cloudflare Worker site, installers (`/install.sh`, `/install.ps1`), and agent discovery (`/llms.txt`, `/SKILL.md`, `/PROFILE.md`) |
| `skills/` | End-user AI agent skills: guided onboarding (`velvet-setup/`) and redacted hardware/environment profiling (`velvet-profile/`) |

## Runtime & security gotchas

- **Live `velvet.db` locking:** `velvet.db` uses embedded SQLite 3 in WAL mode with a separate single-writer process lock (`velvet.db.lock`): read-only inspection via `sqlite3 "file:velvet.db?mode=ro"` is safe while `velvet-brain` is running, though only one `velvet-brain` process may open a database read-write at a time; prefer the brain HTTP/MCP API for normal queries and never write to `velvet.db` out-of-band while the brain is running.
- **Golden Secret Rule:** Never read, print, commit, or pass credentials (`secrets.toml`, `admin.token`, custom addon URLs, media-server tokens/passwords, API keys, `.jks`/`.keystore`). Inspect health via `velvet-brain doctor --json` and route user credentials through `velvet-brain auth <provider> --no-wait --json` or `velvet-brain setup-url --json`.

## Invariants

- **License boundary:** Core repository code is `AGPL-3.0-only` ([LICENSE](LICENSE)); `crates/velvet-proto` and `wit/` are `MIT` ([docs/legal/LICENSE-MIT](docs/legal/LICENSE-MIT)). Do not pull AGPL code into MIT crates or components (or into the separate MIT-licensed `getvelvet/provider-pack` companion repo).
- **Zero-GMS Android:** `client-tv/android` must never add Google Play Services or Firebase dependencies; it targets Fire TV and de-Googled Android TV as first-class devices.
- **Native OS parity:** `velvet-brain` ships natively on Linux, macOS (`aarch64`/`x86_64`), and Windows (`x86_64-pc-windows-msvc`). Keep local library filesystem safety, service integration (`systemd` / `launchd` / Task Scheduler), and file-permission handling cross-platform.
- **Cross-layer contracts & pins:** Any change to Kotlin/Zig JNI bindings, shared wire enums, release packaging files, discovery catalogs, web-remote font budgets, or toolchain pins (`RUST_VERSION`, `ZIG_VERSION`, MoonBit, `wasm-tools`, `wit-bindgen`, Android NDK in [.github/workflows/ci.yml](.github/workflows/ci.yml)) must pass `python3 scripts/check-contracts.py`.
- **Brand & TV aesthetic:** Follow the Velvet v3 **Nap × Oxblood** visual language (`#0A0908` Mineral Obsidian ground, `#131110` Espresso / `#1C1917` Basalt surfaces, 5-dye OKLCH Swatch Book anchored in `#5C1420` Velvet Oxblood for tactile felt surfaces, `#E9DABB` Quiet Champagne reserved strictly for subtle lamplight highlights — every focus ring, selection highlight, ambient lamp bloom, bevel sheen, and all linear progress/scrub filaments including card pills, detail watched bars, trailer/OSD scrub, start-time tracks, and countdowns, never solid surface fills; `#F2EFEA` Warm Ivory reserved for text ink, scrub thumbs/watched checks, and quiet resting hairlines; `Fraunces` Soft SemiBold (`SOFT=100`, `opsz=72`) for the lowercase `velvet` lockup, display headlines & editorial titles, `Plus Jakarta Sans` for UI & body copy, `JetBrains Mono` for telemetry & CLI; zero neon or retired iris hexes). See [docs/BRAND-LANGUAGE.md](docs/BRAND-LANGUAGE.md).
- **Repo hygiene:** Never commit local scratch directories, personal home paths, personal hostnames, secrets, signing material, or database files; `bash scripts/check-hygiene.sh` checks for tracked secret/database/signing filenames and hardcoded `/home/...` / `/Users/...` personal home paths.

## Toolchain pins

| Layer | Tools |
| --- | --- |
| Rust | Rust 1.99 via `rust-toolchain.toml` (Clippy and rustfmt) |
| TV engine and webOS Wasm | Zig 0.17.1 |
| Android | JDK 17 (the verifier also checks `mise`), Android SDK at `ANDROID_HOME`, NDK 27.2.12479018 |
| Site | Node.js >= 22.18 and npm |
| Contract checks | Python 3 + PyYAML |

## Verification

### Hands & Eyes

| What to verify | Where to start |
| --- | --- |
| TV interaction | Build with `(cd client-tv/engine && zig build)`, then run `client-tv/engine/zig-out/bin/velvet-sim --mcp` over stdio (or `--ndjson`) for scripted input and snapshots. |
| D-pad regressions | Inspect [recorded journeys](client-tv/engine/src/dpad_journeys.json) and replay them with `(cd client-tv/engine && zig build test)`. |
| Physical TVs | Read [hardware verification](docs/HARDWARE-VERIFICATION.md) before using `python3 scripts/tv-qa-matrix.py --help`. The matrix defaults to read-only. |
| Platform-specific Rust | `./scripts/verify.sh --cross` runs Clippy for installed rustup targets `x86_64-pc-windows-gnu` and `aarch64-apple-darwin`; it requires `zig` on `PATH` to cross-compile the C and assembly in `libsqlite3-sys` and `ring`. CI runs native Windows MSVC tests; native macOS tests run only in `release.yml` and on your own Mac (see below). |

### Local checks

Run checks unpiped and check exit codes directly:

```bash
# Fast local per-change sweep (contracts, hygiene, packaging, web-remote, site, fmt, Clippy, fast Rust/CLI/MCP, Zig, auto-discovered pure-JVM Android)
./scripts/verify.sh --tier1

# Full local pre-merge sweep (adds MoonBit Wasm plugins, strict Rust tests, headless EGL sim, Android ABI nm -D, full Robolectric, release assemble + lint)
./scripts/verify.sh --tier2

# A single layer: ./scripts/verify.sh --lane <contracts|rust|zig|site|android>
./scripts/verify.sh --lane rust

# Companion plugins or release perf gates
./scripts/verify.sh --provider-pack
./scripts/verify.sh --perf
```

Targeted checks for faster iteration:

```bash
bash scripts/check-hygiene.sh
python3 scripts/check-contracts.py
VELVET_SKIP_PLUGINS=1 cargo test --workspace --locked
(cd client-tv/engine && zig build test)
./scripts/verify.sh --lane zig   # builds Wasm, syncs client-tv/web-shell/, and runs webOS + Tizen tests
node --test web-remote/app.test.mjs
(cd site && npm ci && npm run typecheck && npm test)
```

[.github/workflows/ci.yml](.github/workflows/ci.yml) runs automatically on pushes to `master` and pull requests. Contracts, web-remote, and site checks always run; its `plan` job selects the other lanes from the changed files, and `CI Gate` fails unless every selected job passes. Markdown never selects a lane.

| Lane | Runs when these change |
| --- | --- |
| Linux Rust (`rust-lint`: fmt + Clippy; `rust-linux`: MoonBit plugins + strict tests) | Rust sources, `plugins/`, or `web-remote/` (except `app.test.mjs`) |
| arm64 NEON artwork tests + macOS cross-Clippy, on a Linux arm64 runner | Rust sources or `scripts/verify.sh` |
| Native Windows MSVC (`windows-clippy`, `windows-brain`, `windows-crates`) | Rust sources |
| `windows-installer` (PowerShell 7 and 5.1) | `site/src/install-ps1.ts`, `site/src/index.ts`, `site/test/routes.test.ts`, or `ci.yml` |
| Zig + webOS + Tizen; Android Robolectric | Their client sources and shared fixtures |

"Rust sources" are `crates/`, `wit/`, `testdata/`, `.cargo/`, `.github/actions/`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, and `ci.yml`.

CI has no native macOS lane: PRs and `master` get `aarch64-apple-darwin` cross-Clippy plus the NEON tests on `ubuntu-24.04-arm`. For macOS-specific changes, run the `verify-macos` commands from [release.yml](.github/workflows/release.yml) on a Mac. Releases run them before signing or publishing: `v*` tags on the self-hosted `velvet-release-macos` runner, manual `master` dispatches on GitHub-hosted `macos-15`. The self-hosted runner is a persistent machine, not a disposable VM. The `release-macos-build` and `release-signing` environments admit only `master` and `v*` tags, the runner's own pre-job hook admits only `release.yml` on `v*` tags, and `check-contracts.py` allows only the three tag-guarded macOS jobs in `release.yml` to select it.

CI supports manual `workflow_dispatch` (`tier=tier1|tier2|perf`, `lane=default|all|contracts|rust|windows|zig|android`); `tier=tier2` runs every lane, and `tier=perf` accepts only `lane=default|all|rust`.

## Further reading

- [.github/CONTRIBUTING.md](.github/CONTRIBUTING.md) — development environment setup, PR guidelines, and CLA
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — system architecture and crate boundaries
- [docs/AGENT-SETUP.md](docs/AGENT-SETUP.md) — CLI, MCP, and HTTP setup/diagnostics contract
- [docs/MULTI-OS-CLIENTS.md](docs/MULTI-OS-CLIENTS.md) — Android TV, Fire TV, and LG webOS client architecture
- [docs/BRAND-LANGUAGE.md](docs/BRAND-LANGUAGE.md) — Velvet v3 Nap × Oxblood visual design system
