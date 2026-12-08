# Velvet Documentation

Everything deeper than the top-level [README](../README.md) lives here, organized by subsystem so you can jump straight to what you're working on.

## Core system

- **[Architecture & Interface Contract](ARCHITECTURE.md)** — Split-brain layout, `:7420` HTTP and WebSocket API, headless-first module boundaries, security model, and v3 visual direction.
- **[Provider Plugins](PLUGINS.md)** — Wasmtime 51 Component Model host, MoonBit WIT plugins (core + companion provider pack), capability-gated `auth-slot` injection, and authoring guide (pairs with [`plugins/README.md`](../plugins/README.md) and [`wit/velvet-provider.wit`](../wit/velvet-provider.wit)).
- **[Work Identity, Aliases, Graph & Watch Receipts](WORK-IDENTITY.md)** — Canonical works, non-1:1 external aliases, multilingual local title search, the typed franchise/credit graph, audience-aware receipts, and the zero-disruption bridge from `watch_progress`.
- **[Goose Ranker Kernel](../crates/velvet-ranker/goose/BUILD.md)** — Zero-allocation C release parser and optical/HDR/codec scorer embedded in `crates/velvet-ranker`.
- **[Byte Truth](BYTE-TRUTH.md)** — Container preflight (64 KiB Range probes, Matroska/MP4/HEVC/Dolby Vision parsing), Goose v2 vetoes, lexicographic key and provenance, the debrid budget pool, cache truth, and closed-loop playback outcomes.

## TV client & companion remote

- **[TV Client & Zig Engine](TV-CLIENT.md)** — Surface layering, build-time pre-baked font atlas, GLES 3.0 compiled shader binary cache, headless EGL simulator, and Android cross-compilation.
- **[Android TV / Fire TV Shell & JNI Contract](../client-tv/android/README.md)** — Zero-GMS Kotlin + Media3 host, exact JNI symbol/command contract, texture prefetch budgets, remote keys, network guards, and hardware verification checklist.
- **[Projection Glass Subtitles](SUBTITLES.md)** — Native Canvas subtitle renderer, Settings appearance controls (`Minimal`, `Glass`, `Cinema`, `High Contrast`, plus Text color), `CaptionNormalizer`, and playback OSD safe-rect coordination.
- **[Phone Pairing & Web Remote](REMOTE-AND-PAIRING.md)** — Pure-Zig QR modal and 6-digit pair code in TV Settings, the self-hosted `/remote` PWA, haptics, and optional `require_auth` Bearer token exchange.
- **[The Catch: TV ↔ Phone Handoff](HANDOFF.md)** — The fenced playhead lease, Tonight’s audience and Guest night, `Plan → Commit` (HTTP and MCP), and watch sessions (direct, fMP4 remux, Infuse/VLC/IINA handoff) behind Watch here and Send to the TV.

## Operations & brand

- **[Agent Setup, CLI & MCP Reference](AGENT-SETUP.md)** — `velvet-brain` setup subcommands (`init`, `doctor`, `auth`, `setup-url`, `config`, `service`, `tv`, `import`), `velvet-brain mcp` stdio tools, and the setup/diagnostics HTTP contract.
- **[Deploying `velvet-brain` on Linux](DEPLOY-LINUX.md)** — Build/sync script, `velvet.toml` & `secrets.toml`, systemd user service with lingering, and TV sideloading.
- **[Release Signing & Distribution](RELEASE-SIGNING.md)** — Linux `glibc 2.28` / static `musl` qualification, Apple Developer ID + notarization, Windows Authenticode (Azure Artifact Signing or PFX), and Homebrew/Scoop/WinGet manifest automation.
- **[Watch History Import](HISTORY-IMPORT.md)** — Generic `POST /api/v1/progress/batch` endpoint, `velvet-brain import` CLI (`redlight` SQLite and canonical `json`), and MCP `velvet_import_history`.
- **[Brand Language](BRAND-LANGUAGE.md)** — Canonical tokens, typography, materials, motion, surface playbooks, and voice across TV, subtitles, launcher, Web Remote, and release surfaces.
- **[Brand Identity — Nap × Oxblood](../assets/brand/BRAND.md)** — Notched Swatch mark, `Fraunces` Soft wordmark, 5-dye Swatch Book, unified OFL typography, and SVG asset inventory.

## Contributing & policies

- **[Contributing Guide](../.github/CONTRIBUTING.md)** — What to send as a PR vs. a Discussion first, PR evidence rules, repository map, per-stack prerequisites, local test commands, `velvet-sim`, and plugin authoring.
- **[Contributor License Agreement](legal/CLA.md)** — One-time plain-English CLA for external PRs, including the AI/agent-assisted code clause.
- **[Trademark and Brand Policy](legal/TRADEMARK.md)** — The Velvet name and Notched Swatch marks are outside the `AGPL-3.0-only` / `MIT` code licenses; what public forks must change.
- **[Security Policy](../.github/SECURITY.md)** — Private vulnerability disclosure, Brain/Wasmtime/Android trust boundaries, and deployment caveats.
- **[Third-Party Notices](legal/THIRD_PARTY_NOTICES.md)** — Attributions and licenses for vendored libraries, Goose generated runtime, and bundled fonts.
