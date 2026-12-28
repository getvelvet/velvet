# Product Vision, Scope & Direction

Velvet is a private, split-brain living-room streaming engine built for households that want instant, full-quality playback on modest TV hardware without turning their living room into a maintenance project.

One always-on headless brain (`velvet-brain`) handles catalogs, artwork, metadata, sandboxed provider plugins, container inspection, hardware-aware stream ranking, and watch state. Every TV stays thin: a 60 fps native UI that hands direct streams straight to the TV's hardware decoder with zero video transcoding.

## What Velvet Is

- **A split-brain home-cinema engine.** Heavy work runs on a machine you already own (Linux, macOS, Windows, Raspberry Pi, or NAS); TVs stay lean, fast, and responsive even on low-RAM Android TV, Fire TV, and smart TV hardware.
- **Hardware-honest playback.** Streams are ranked against each TV's real video decoders, HDR/Dolby Vision profile support, and audio path (optical S/PDIF, HDMI eARC, or stereo PCM), verified from container headers where possible rather than guessed from release names alone.
- **Debrid, local folders, and existing libraries.** Works with user-installed [scraper/debrid plugins](https://github.com/getvelvet/provider-pack), user-configured Stremio addons, mounted local video folders (`[[local_libraries]]` in `velvet.toml`), and existing Jellyfin, Plex, or WebDAV libraries. Torrent results resolve through Real-Debrid, Premiumize, or TorBox (cached torrents only; configurable per-provider IP policy under `[debrid.<provider-id>]`).
- **First-class anime alongside movies, TV, and opt-in wrestling.** Native AniList catalog/franchise structure, cour-aware episode mapping, sub/dub/Signs & Songs track selection, chapter/stinger-aware timelines, and an optional wrestling shelf in Settings.
- **Living-room craft with phone handoff.** Zero-GMS Android TV/Fire TV, LG webOS (preview), and Samsung Tizen (beta) clients paired with a self-hosted `/remote` PWA for search, setup, diagnostics, and **Watch Here** (`-c:v copy` remuxing when a browser needs a compatible container or stereo downmix). See [Hardware Compatibility & Playback Support](COMPATIBILITY.md) for tested devices and codec details.
- **Open protocol and plugin boundaries.** Core applications are `AGPL-3.0-only`, while [`crates/velvet-proto`](../crates/velvet-proto/) and [`wit/`](../wit/) are `MIT`-licensed so independent clients and WebAssembly plugins can be built freely under any license.

## What Velvet Is Not

- **Not a video transcoding server.** Velvet does not re-encode video for TVs or maintain a Plex/Jellyfin-style transcoding farm.
- **Not a media-acquisition suite.** Velvet leaves indexer searches, NZBs and downloads to external tools. It can play video served by [AIOStreams](for-users/AIOSTREAMS.md).
- **Not a hosted or multi-tenant streaming service.** Velvet is built for one household over LAN or Tailscale (never port-forwarded to the public internet).
- **Not a bundled scraper/piracy app.** Core ships only metadata/catalog plugins (`tmdb`, `trakt`, `anilist`). Users bring their own providers, addons, or local libraries.
- **Not a Google Play Services / Firebase TV app.** Android clients stay strictly zero-GMS so Fire TV and de-Googled Android TV remain first-class targets.
- **Not a kitchen-sink skinnable media center.** UI layout, typography, and motion follow one cohesive dark-room design language ([`BRAND-LANGUAGE.md`](BRAND-LANGUAGE.md)) rather than arbitrary third-party skins.

## Third-Party Requests

When you enable metadata or playback providers, Velvet contacts those services directly from your brain host: TMDb, AniList, and Trakt for metadata, the scrapers or Stremio addons you configure, your debrid service, and OpenSubtitles for online subtitles. Requests carry what each lookup needs — title IDs, episode numbers, search queries, release filenames, and file or torrent hashes. Host-managed provider keys and tokens are injected only for their authorized provider, never sent to another provider, and remain hidden from Wasm plugins. Custom Stremio addon URLs may contain credentials you embedded yourself; Velvet sends those only to the addon host you configured.

## Future Direction

Where Velvet is heading next (deliberately no dates):

1. **Physical TV hardware verification:** End-to-end verification of 4K HDR/Dolby Vision switching, optical S/PDIF and HDMI eARC passthrough, subtitles, episode tray, and seamless binge across Fire TV, Chromecast with Google TV, and LG webOS hardware (see [`HARDWARE-VERIFICATION.md`](HARDWARE-VERIFICATION.md)).
2. **More thin TV clients from one Zig core:** Expanding the shared `client-tv/engine/src/core/` state machine to Samsung Tizen 5.5+ (in beta, sharing the webOS Wasm shell), Apple tvOS (C-ABI `XCFramework`), Desktop (`SDL3`/`GLFW` + `libmpv`), and a CoreELEC/`mpv` target for Dolby Vision Profile 7 FEL playback (see [`MULTI-OS-CLIENTS.md`](MULTI-OS-CLIENTS.md)).
3. **Closed-loop playback truth:** Completing end-to-end playback outcome telemetry and credits-window pin staging across clients so rankings continuously adapt to what actually plays cleanly on each TV.
4. **Ecosystem growth on WIT v2:** Growing independent providers and clients on the MIT-licensed `velvet:provider@0.2.0` ABI and `:7420` `velvet-proto` contract without expanding the core repository's footprint.
