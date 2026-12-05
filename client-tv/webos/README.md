# Velvet for LG webOS (`client-tv/webos`)

Zero-framework, 60 fps hardware-composited **Projection Room × Monolith** TV client for LG webOS TVs (`dev.bread.velvet`), connecting to `velvet-brain` over LAN or Tailscale.

## Architecture & Hardware Benchmarks (LG `50UR8000AUA`, webOS 25 / SDK `10.3.1`)

Before building `client-tv/webos`, a 4-model Architecture Council ran a hardware falsification spike directly on a 1.2 GB RAM LG `50UR8000AUA` (PowerVR B-Series BXE-4-32, Chromium 120 `WebAppMgr`):

- **Why GPU-composited DOM over WebGL 2.0:** While `client-tv/engine` compiled cleanly to `wasm32-freestanding` (1.5 MB, `0.50 ms` p50 layout CPU), full-screen 1080p WebGL 2.0 fragment passes on PowerVR BXE-4-32 peaked at `22.1 fps` (`66.8 ms` p95), whereas Chromium's threaded GPU-composited DOM (`translate3d` rails, zero `backdrop-filter`) held a locked **`59.2 fps` (`16.8 ms` p95)** with ~45–77 MB renderer RSS.
- **Zero-copy 4K HDR10 MKV direct play:** LG's Starfish `<video>` (`UMSExtension`) direct-plays raw 4K 10-bit HEVC/AV1/VP9 HDR10 + AC-3/E-AC-3 `.mkv` streams straight from Debrid with zero transcoding, enumerates & live-switches embedded MKV audio tracks via `video.audioTracks`, and runs with `#app` hidden (`display: none`) during playback for zero UI compositing cost.
- **Projection Glass Captions:** Full CJK/UTF-8 WebVTT & SRT captions rendered in a top DOM layer synced to the media clock with transform-only lift when the OSD opens.
- **Live Luna Hardware Probing:** Uses public `PalmServiceBridge` calls (`systemproperty/getSystemInfo`, `settings/getSystemSettings`, `config/getConfigs`) to auto-register an accurate `DeviceProfile` (4K, HEVC/AV1, HDR10, Dolby Vision presence, live sound output route).

## Package & Sideload

No `ares-cli` or Node SDK required:

```bash
# Package only -> client-tv/webos/dist/dev.bread.velvet_0.1.0_all.ipk
./scripts/sideload-webos.sh --pack-only

# Package, install, and launch (auto-detects root SSH :22 or Developer Mode SSH :9922)
./scripts/sideload-webos.sh --tv <TV_IP>
```

## Layout

| File | Role |
| :--- | :--- |
| `appinfo.json` | webOS package manifest (`dev.bread.velvet`, `1920x1080`, `#0A0908` obsidian ground, `#5C1420` oxblood icon tile) |
| `index.html`, `styles.css` | Fixed 1080p Velvet v3 (Nap × Oxblood + 5-Dye Swatch Book) layout, bundled Fraunces Soft SemiBold + Plus Jakarta Sans + JetBrains Mono + Noto Sans WOFF2 |
| `js/luna.js` | `PalmServiceBridge` hardware & live sound output probe + `platformBack` / `keepScreenOn` |
| `js/brain.js` | Velvet Brain HTTP API, bounded offline `HomeSnapshot` cache, LAN `/24` discovery, pairing & `/ws/remote` client |
| `js/captions.js` | Projection Glass SRT/WebVTT parser & synced caption renderer |
| `js/player.js` | Starfish 4K `<video>` controller, live `audioTracks` switcher, Cinema OSD, fenced progress & Up Next |
| `js/app.js` | Unified 5-way D-pad + Magic Remote focus engine, Home/Movies/TV/Anime/Search/Settings views, Detail & Source picker |
