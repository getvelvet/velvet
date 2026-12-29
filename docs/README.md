# Velvet Documentation

Everything deeper than the top-level [README](../README.md) lives here, organized by audience so you can jump straight to what you need.

## Using Velvet

- **[Hardware Compatibility & Playback Support](COMPATIBILITY.md)** — Supported brain hosts, Android TV/Fire TV/LG webOS/Samsung Tizen status, video/HDR/Dolby Vision and audio passthrough details, and the read-only `velvet-profile` skill for untested setups.
- **[What Velvet means for your setup](FOR-YOUR-SETUP.md)** — Guides for people coming from [Stremio](for-users/STREMIO.md), [debrid](for-users/DEBRID.md), [AIOStreams & Usenet](for-users/AIOSTREAMS.md), [Jellyfin](for-users/JELLYFIN.md), [Plex](for-users/PLEX.md), [Kodi](for-users/KODI.md), or [local folders & WebDAV](for-users/LOCAL-LIBRARIES.md).
- **[Phone Pairing & Web Remote](REMOTE-AND-PAIRING.md)** — Pure-Zig QR modal and 6-digit pair code in TV Settings, the self-hosted `/remote` PWA, The Throw, and optional `require_auth` pairing.
- **[Watch Here & TV ↔ Phone Handoff](HANDOFF.md)** — Fenced playhead lease, room selection and Guest night, `Plan → Commit` (HTTP and MCP), and watch sessions (direct, sub-GOP fMP4 remux, Infuse/VLC/IINA handoff) behind **Watch Here** and **Send to the TV**.
- **[Household Profiles and Release Radar](PROFILES-AND-RADAR.md)** — Separate watch history, PIN-locked/kid-safe profiles, TV defaults, Release Radar arrivals in Saved, and source matching preferences.
- **[Projection Glass Subtitles](SUBTITLES.md)** — Native Canvas subtitle renderer, Settings appearance controls (`Minimal`, `Glass`, `Cinema`, `High Contrast`, plus Text color), `CaptionNormalizer`, and playback OSD safe-rect coordination.
- **[Watch History Import](HISTORY-IMPORT.md)** — Generic `POST /api/v1/progress/batch` endpoint, `velvet-brain import` CLI (`redlight` SQLite and canonical `json`), and MCP `velvet_import_history`.

## Operations & Setup

- **[Agent Setup, CLI & MCP Reference](AGENT-SETUP.md)** — `velvet-brain` setup subcommands (`setup`, `init`, `doctor`, `auth`, `setup-url`, `config`, `library`, `adapter`, `plugin`, `addon`, `service`, `tv`, `import`, `update`, `uninstall`, `mcp`), `velvet-brain mcp` (stdio and opt-in Streamable HTTP), and the setup/diagnostics HTTP contract.
- **[Deploying `velvet-brain` on Linux](DEPLOY-LINUX.md)** — `velvet-brain setup`, build/sync script, `velvet.toml` & `secrets.toml`, systemd user service with lingering, and TV sideloading.
- **[Docker and NAS setup](DEPLOY-NAS.md)** — Run the published image on Linux, Docker Compose, Unraid XML and TrueNAS SCALE YAML templates, plus mDNS/Docker Desktop networking guidance.
- **[Physical TV Hardware Verification](HARDWARE-VERIFICATION.md)** — Repeatable `tv-qa-matrix.py` verification workflow, living-room safety guards, sanitized reporting, and living-room eyes/ears sign-off across Fire TV, Chromecast, and LG webOS.
- **[Release Signing & Distribution](RELEASE-SIGNING.md)** — Linux `glibc 2.28` / static `musl` qualification, Apple Developer ID + notarization, Windows Authenticode (Azure Artifact Signing or PFX), and Homebrew/Scoop/WinGet manifest automation.

## Architecture & Internals

- **[Product Vision, Scope & Direction](VISION.md)** — What Velvet is, what it explicitly is not, and where the project is heading next.
- **[Architecture & Interface Contract](ARCHITECTURE.md)** — Split-brain layout, `:7420` HTTP and WebSocket API, headless-first module boundaries, security model, and v3 visual direction.
- **[HTTP & WebSocket API Reference](API.md)** — Every `velvet-brain` route, auth tier, viewer header, error code, and `/ws/remote` frame, with a machine-readable [OpenAPI 3.1 document](openapi.yaml) for client generators.
- **[Provider Plugins](PLUGINS.md)** — Wasmtime 51 Component Model host, MoonBit WIT plugins (core + companion provider pack), capability-gated `auth-slot` injection, and authoring guide (pairs with [`plugins/README.md`](../plugins/README.md), [`wit/velvet-provider-v2.wit`](../wit/velvet-provider-v2.wit), and [`wit/velvet-provider.wit`](../wit/velvet-provider.wit)).
- **[WIT v2, Addon `idPrefixes`, and Declarative Lenses](WIT-V2-AND-LENSES.md)** — `velvet:provider@0.2.0` contracts, read-only call modes, prepaid allowances, Stremio addon `idPrefixes` and subtitles, bounded index-pinned discovery lenses, and atomic evidence import.
- **[AIOStreams Playback Integration](AIOSTREAMS.md)** — Engineering specification for relaying Usenet/proxy streams through AIOStreams without NZB parsing or credential leaks.
- **[Work Identity, Aliases, Graph & Watch Receipts](WORK-IDENTITY.md)** — Canonical works, non-1:1 external aliases, multilingual local title search, the typed franchise/credit graph, audience-aware receipts, and the zero-disruption bridge from `watch_progress`.
- **[First-Class Anime on Velvet](ANIME-NATIVE.md)** — Zero-key AniList evidence, TMDb ↔ AniList crosswalk, Franchise Spine, SeaDex/Nyaa curation fusion, and native anime track/timeline craft.
- **[Ranker Kernel](../crates/velvet-ranker/src/lib.rs)** — Zero-allocation Rust release parser and optical/HDR/codec scorer in `crates/velvet-ranker` (Goose v2).
- **[Byte Truth](BYTE-TRUTH.md)** — Container preflight (64 KiB Range probes, Matroska/MP4/HEVC/Dolby Vision parsing), Goose v2 vetoes, lexicographic key and provenance, the debrid budget pool, cache truth, and closed-loop playback outcomes.
- **[Whole-Season Playback](SEASON-PLAYBACK.md)** — Season and anime-cour pack planning, verified-print continuity across episodes, and manual override rules.
- **[Print Pins & Structural Timeline v2](PINS-AND-TIMELINE.md)** — Pack inventory and playback binding, exact-file verification, IntroDB/AniSkip/chapter timeline merging, Up Next stinger suppression, Chapter Snap, and seamless binge adoption.
- **[LAN Read-Ahead Benchmark](READAHEAD-BENCHMARK.md)** — How to enable single-response buffering, measure CDN dips on a finite TV buffer and test the parallel-range scheduler.
- **[TV Client & Zig Engine](TV-CLIENT.md)** — Surface layering, build-time pre-baked font atlas, GLES 3.0 compiled shader binary cache, headless EGL simulator, and Android cross-compilation.
- **[Multi-OS TV & Client Architecture](MULTI-OS-CLIENTS.md)** — Shared Zig `core/` across Android TV/Fire TV (GLES), LG webOS and Samsung Tizen (Path A2 `wasm32` + retained DOM), and planned tvOS, and Desktop targets.
- **[Android TV / Fire TV Shell & JNI Contract](../client-tv/android/README.md)** — Zero-GMS Kotlin + Media3 host, exact JNI symbol/command contract, texture prefetch budgets, remote keys, network guards, and hardware verification checklist.

## Brand, Contributing & Policies

- **[Brand Language](BRAND-LANGUAGE.md)** — Canonical tokens, typography, materials, motion, surface playbooks, and voice across TV, subtitles, launcher, Web Remote, and release surfaces.
- **[Brand Identity — Nap × Oxblood](../assets/brand/BRAND.md)** — Notched Swatch mark, `Fraunces` Soft wordmark, 5-dye Swatch Book, unified OFL typography, and asset inventory.
- **[Contributing Guide](../.github/CONTRIBUTING.md)** — What to send as a PR vs. a Discussion first, PR evidence rules, repository map, per-stack prerequisites, local test commands, `velvet-sim`, and plugin authoring.
- **[Contributor License Agreement](legal/CLA.md)** — One-time plain-English CLA for external PRs, including the AI/agent-assisted code clause.
- **[Trademark and Brand Policy](legal/TRADEMARK.md)** — The Velvet name and Notched Swatch marks are outside the `AGPL-3.0-only` / `MIT` code licenses; what public forks must change.
- **[Security Policy](../.github/SECURITY.md)** — Private vulnerability disclosure, Brain/Wasmtime/Android trust boundaries, and deployment caveats.
- **[Third-Party Notices](legal/THIRD_PARTY_NOTICES.md)** — Attributions and licenses for vendored libraries, package-managed dependencies, and bundled fonts.
