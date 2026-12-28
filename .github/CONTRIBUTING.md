# Contributing to Velvet

Thanks for wanting to work on Velvet. A candid note before you start: Velvet is built by one maintainer with an agent stack. Writing code is cheap here. Reviewing it isn't. Review time is the bottleneck, so these rules exist to spend it on changes that make Velvet better for the people watching TV with it.

> **Before your first PR:** sign the one-time [Contributor License Agreement](../docs/legal/CLA.md). Your first external PR gets a check that links to a 1-click GitHub sign-in and a short human check. You keep your copyright. If you plan to fork or redistribute Velvet, read the [Trademark and Brand Policy](../docs/legal/TRADEMARK.md) too.

---

## What to Send

### Welcome as a Pull Request

Open a PR directly for:

- **Focused bug fixes.**
- **Crash and regression fixes.**
- **Hardware, codec, and audio compatibility fixes:** a specific TV or box, decoder, HDR mode, subtitle format, or optical/eARC path.
- **Measurable performance wins,** with before and after numbers.
- **Documentation corrections.**

A small fix for an obvious bug doesn't need an issue first. For anything bigger, link the issue that shows the bug.

### Discussion First, Then Code

Start a [GitHub Discussion](https://github.com/getvelvet/velvet/discussions) and wait for a maintainer to approve it before you write code for:

- **New features.**
- **UI/UX overhauls,** restyles, or new surfaces.
- **New providers or plugins** (catalogs, scrapers, debrid services) to bundle in this repo. You don't need permission to build one in your own repo: the [`wit/`](../wit/) plugin ABI is MIT-licensed.
- **Protocol changes:** [`crates/velvet-proto`](../crates/velvet-proto/), [`wit/`](../wit/), the `:7420` HTTP/WS contract, or the JNI contract.
- **Architectural refactors.**

An unsolicited large PR in one of these categories may be closed without review. That's about review capacity, not the quality of your work.

### Reporting Bugs

Use the [bug report form](https://github.com/getvelvet/velvet/issues/new?template=bug_report.yml). It asks for your install method, Velvet version, and sanitized `doctor` output: `velvet-brain doctor --json` on a native install, or `docker exec <container> velvet-brain doctor --json` for Docker. If you or your agent file from the CLI instead (`gh issue create`), add the `bug` label and include the same details. Never paste secrets, tokens, or addon URLs.

### PR Hygiene

- **One problem per PR.** Include everything the fix needs (code, tests, docs) and nothing else. Cleanups, refactors, and a second fix go in their own PRs.
- **Small, readable diffs.** No drive-by reformatting, mass renames, or generated churn. If a fix really needs a big diff, explain why in the description.
- **Concrete evidence, not "tests pass."** Say how you found the problem, how you checked the fix, and what you saw:
  - **Bug fixes:** add a test that fails before your change and passes after it, and name it in the PR.
  - **UI or motion changes:** attach [`velvet-sim`](#using-velvet-sim-without-tv-hardware) captures or real screenshots, before and after. For motion or timing, add a short screen recording. Attach media to the PR instead of committing it.
  - **Hardware, codec, or audio fixes:** name the device, OS version, and stream (codec, HDR format, audio format), and include logs or a capture from the real device.
  - **Performance:** include before and after numbers and how you measured them.
- **Run the checks for the layers you touched** (see [Running Tests Locally](#running-tests-locally)) and keep `./scripts/check-hygiene.sh` passing.
- **AI-assisted code is welcome** if you've personally reviewed and verified all of it. You're responsible for everything you submit, and the [CLA](../docs/legal/CLA.md) asks you to confirm that.

### Licensing and Brand

Your contribution ships under the license of the code it touches: [`AGPL-3.0-only`](../LICENSE) for most of the repo, and [MIT](../docs/legal/LICENSE-MIT) for `crates/velvet-proto` and `wit/`. The separate [`getvelvet/provider-pack`](https://github.com/getvelvet/provider-pack) companion repository is also MIT-licensed. The [CLA](../docs/legal/CLA.md) also lets the maintainer ship it in official store and packaged builds. The Velvet name and the Notched Swatch marks aren't covered by either license. Public forks have to rebrand and say they're unofficial; see [TRADEMARK.md](../docs/legal/TRADEMARK.md).

---

## Repository Map

The codebase spans a few languages, **but you only need the toolchain for the layer you're editing.** You don't need the Android NDK to fix a brain endpoint, and you don't need MoonBit or Goose to tweak the TV UI.

| Path | Stack | What it owns |
| :--- | :--- | :--- |
| `crates/velvet-proto` | Rust (MIT) | Canonical HTTP/WS wire structs, device profiles, and network helpers |
| `crates/velvet-ranker` | Rust + C (Goose) | Zero-allocation release title parser and optical/HDR/codec stream scorer |
| `crates/velvet-db` | Rust (Turso 0.8) | Embedded async database for watch progress, warm rails, palettes, devices, and tokens |
| `crates/velvet-artwork` | Rust | Pre-sized artwork cache (JPEG q84 opaque + WebP clearlogo) and adaptive focus RGB extraction |
| `crates/velvet-plugins` | Rust (Wasmtime 51) | Component Model plugin host, capability-gated HTTP, `auth-slot` injection, SSRF guards |
| `crates/velvet-mcp` | Rust | MCP server (stdio and opt-in Streamable HTTP) exposing safe setup, diagnostics, and playback tools |
| `crates/velvet-brain` | Rust (Axum) | Control plane on `:7420`, background warming, trailers, CLI, mDNS, `/ws/remote`, `/remote` |
| `wit/` | WIT (MIT) | Provider plugin ABI (`velvet-provider.wit`, `velvet-provider-v2.wit`) |
| `plugins/` | MoonBit → WIT | 3 core catalog/metadata plugins (`tmdb`, `trakt`, `anilist`) + test fixtures under `fixtures/`; optional scraper/debrid plugins live in [`getvelvet/provider-pack`](https://github.com/getvelvet/provider-pack) (MIT) |
| `client-tv/engine` | Zig + Clay + GLES 3.0 | TV cinema UI engine, build-time pre-baked LZ4 font atlas, shader binary cache, headless EGL simulator |
| `client-tv/android` | Kotlin + Media3 | Zero-GMS Android TV / Fire TV shell, JNI bridge, zero-copy `SurfaceView`, Projection Glass subtitles |
| `client-tv/web-shell` | Wasm32 + JS/CSS | Cinema UI shared by LG webOS and Samsung Tizen (`wasm32` Zig core + retained DOM) |
| `client-tv/webos`, `client-tv/tizen` | JS | LG webOS 6+ and Samsung Tizen 5.5+ manifests and platform adapters |
| `web-remote/` | Vanilla HTML/CSS/JS | Self-hosted zero-install companion PWA and `/remote#setup` wizard |
| `site/` | TypeScript (Cloudflare Worker) | `getvelvet.tv` landing page, hosted installers (`/install.sh`, `/install.ps1`, `/apk`), roadmap probe, and 1-click `/cla` |
| `assets/brand/` | SVG / PNG | Nap × Oxblood (v3) brand identity assets (Notched Swatch mark, wordmark) and usage rules |

---

## Prerequisites (Only Install What You Touch)

- **Rust workspace (`crates/`):**
  - [`rust-toolchain.toml`](../rust-toolchain.toml) pins Rust `1.99` with Clippy and rustfmt, matching CI. The workspace MSRV is Rust `>= 1.97` (edition 2024, Wasmtime 51).
  - A host C compiler (`cc`) for compiling `crates/velvet-ranker`.
  - For `./scripts/verify.sh --cross`, install the Rust targets you want to check with `rustup target add x86_64-pc-windows-gnu aarch64-apple-darwin`. Windows GNU builds use `windres` for Turso’s version resource. The verifier also accepts `x86_64-w64-mingw32-windres`, `llvm-windres` or the LLVM tools from an installed Android NDK.
  - **Goose is NOT required** unless you are editing [`crates/velvet-ranker/goose/ranker.goose`](../crates/velvet-ranker/goose/ranker.goose). The emitted C kernel ([`crates/velvet-ranker/generated/ranker_goose.c`](../crates/velvet-ranker/generated/ranker_goose.c)) is checked in and compiled directly by `cc`. See [`crates/velvet-ranker/goose/BUILD.md`](../crates/velvet-ranker/goose/BUILD.md) for regeneration steps.
- **TV UI engine (`client-tv/engine`):**
  - Zig `0.17.1`.
  - On Linux, `libegl-dev` and `libgles-dev` (or distro equivalents) are only needed for `zig build` and the headless `velvet-sim` simulator (`zig build test` is GL-free).
  - Android NDK `27.2.12479018` (or another NDK under `ANDROID_HOME/ndk/`) is only required when cross-compiling `zig build android-armv7` or `zig build android-arm64`.
- **Android TV / Fire TV shell (`client-tv/android`):**
  - JDK 17.
  - Android SDK with `platforms;android-35`, `build-tools;35.0.0`, and `ndk;27.2.12479018`.
  - **Zero-GMS rule:** Never introduce `com.google.android.gms` or `com.google.firebase` dependencies (directly or transitively). Velvet must run identically on Fire OS and de-Googled Android TV builds.
- **Provider plugins (`plugins/`):**
  - `moon`, `wit-bindgen` (with MoonBit support), and `wasm-tools`. Exact pinned versions and SHA-256 digests are kept in [`.github/workflows/ci.yml`](workflows/ci.yml) and [`.github/workflows/release.yml`](workflows/release.yml).
- **Web Remote (`web-remote/`):**
  - No build step and no npm dependencies. Edit HTML, CSS, or JS directly and reload `/remote`. Node.js is required to run `node --test` and `./scripts/verify.sh`.
- **Site (`site/`):** Node.js >= 22.18 and npm. Install the locked dependencies with `npm ci` in `site/`.
- **LG webOS and Samsung Tizen (`client-tv/web-shell`, `webos`, `tizen`):** Zig 0.17.1 builds the Wasm cores, and Node.js runs the shell and Wasm tests. No TV and no LG or Samsung SDK is required for these tests.
- **Cross-layer contract checks (`scripts/check-contracts.py`):**
  - Python 3 with `PyYAML` (`python3 -m pip install pyyaml` or your distro's `python3-yaml` / `python-yaml` package).
  - To inspect Android libraries, the verifier can use the NDK’s `llvm-nm` and `llvm-readelf`. Set `ANDROID_NDK_HOME` for a custom NDK location. The usual Android SDK directories are detected automatically.

---

## Running Tests Locally

Run `./scripts/verify.sh --lane NAME` for one layer (`contracts`, `rust`, `zig`, `site`, or `android`). For a broader sweep or direct commands:

```bash
# Tiered local verification (fast PR gate vs full suite with compiled plugins + Android ABIs)
./scripts/verify.sh --tier1
./scripts/verify.sh --tier2

# Or run individual stacks:
# Rust workspace, no MoonBit toolchain required
VELVET_SKIP_PLUGINS=1 cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings

# Include the plugin integration tests when the MoonBit toolchain is installed
./plugins/build.sh && VELVET_REQUIRE_PLUGINS=1 cargo test --workspace --locked

# Zig TV engine unit tests (GL-free) + headless 1920x1080 EGL simulator (no TV hardware needed)
(cd client-tv/engine && zig build test && zig build && ./zig-out/bin/velvet-sim --output-dir /tmp/velvet-sim-out)

# Site (including a fresh checkout)
(cd site && npm ci && npm run typecheck && npm test)

# LG webOS and Samsung Tizen shell and Wasm tests (builds Wasm, syncs client-tv/web-shell/, and runs tests)
./scripts/verify.sh --lane zig

# Android TV / Fire TV shell unit tests + lint
(cd client-tv/android && ./gradlew testDebugUnitTest lintDebug)
```

### Using `velvet-sim` Without TV Hardware

`velvet-sim` renders every major TV surface (Continue Watching, Browse, Drawer, Genres, Series/Episodes, Detail, Source Picker, Playback OSD, Search, Settings tabs, and Phone Pairing QR) at 1920×1080 into `zig-out/sim-captures` (or `--output-dir`) and runs frame-status, Clay headroom, and EGL context-recreation assertions. Useful flags:

- `--output-dir <dir>` — destination directory for captured PNGs.
- `--real-art <dir>` — render using real artwork fixtures from `<dir>` instead of procedural stills.
- `--preload-atlas` — verify the background font-atlas preload path used on Android startup.

---

## Writing a WIT Provider Plugin

Every catalog, evidence, scraper, and Debrid integration is a WebAssembly Component targeting one of two ABIs loaded side by side by `crates/velvet-plugins`: [`wit/velvet-provider-v2.wit`](../wit/velvet-provider-v2.wit) (`velvet:provider@0.2.0`) or the frozen [`wit/velvet-provider.wit`](../wit/velvet-provider.wit) (`velvet:provider@0.1.0`). **New plugins should target WIT v2.** Start with:

- [`plugins/README.md`](../plugins/README.md) — ABI table, MoonBit build flow, `plugins/common/` helpers, and wiring a new plugin into `plugins/build.sh`.
- [`docs/WIT-V2-AND-LENSES.md`](../docs/WIT-V2-AND-LENSES.md) — WIT v2 contracts, read-only call modes, allowances, metering, and exact file selection.
- [`docs/PLUGINS.md`](../docs/PLUGINS.md) — capability boundary, `auth-slot` credential injection, SSRF rules, and host limits.

Plugins never touch raw API keys, raw sockets, or the filesystem. Tag authenticated requests with a named `auth-slot`, declare the exact upstream hostnames in `meta().allowed-hosts`, and add tests covering hostile inputs.

---

## Design & Brand Rules

If you're changing TV UI, subtitles, launcher assets, or Web Remote styling, read:

- [`docs/BRAND-LANGUAGE.md`](../docs/BRAND-LANGUAGE.md) — palette tokens, typography, materials, motion, and surface playbooks.
- [`assets/brand/BRAND.md`](../assets/brand/BRAND.md) — Nap × Oxblood (v3) Notched Swatch identity rules.
- [`docs/legal/TRADEMARK.md`](../docs/legal/TRADEMARK.md) — who may use the Velvet name and marks, and what forks must change.

Two hard rules:
1. **Mark usage:** Use the standalone **Notched Swatch** on app icons and favicons (zero text), the standalone `velvet` wordmark on debossed supergraphics, and the horizontal lockup on banners, navbars, and docs — never swap the Notched Swatch for the initial `v` of `velvet`.
2. **Dark-room discipline:** Follow the **Nap × Oxblood** (v3) palette — Mineral Obsidian (`#0A0908`) ground, Espresso/Basalt surfaces, the 5-dye OKLCH Swatch Book led by Velvet Oxblood (`#5C1420`) for tactile felt controls, and Quiet Champagne (`#E9DABB`) strictly for subtle lamplight highlights (never solid cream fills, neon strokes, or outer glow halos).

---

## Hygiene & Secrets

Never commit credentials, local databases, personal LAN IPs, or scratch simulator renders. The following are gitignored and should stay local:

- `secrets.toml`, `.env`, `*.local.toml`
- `velvet.db`, `velvet.db-*`, `*.db-shm`, `*.db-wal`, `data/`, `cache/`

If you find a security issue, please follow [`SECURITY.md`](SECURITY.md) instead of opening a public issue or pull request.
