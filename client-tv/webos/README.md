# Velvet for LG webOS (`client-tv/webos`)

Zero-framework, 60 fps hardware-composited **Velvet v3 (Nap × Oxblood)** preview client for LG webOS 6+ TVs (`tv.getvelvet`): the shared Zig engine compiled to `wasm32` inside a retained-DOM cinema shell, connecting to `velvet-brain` over LAN or Tailscale.

## Package & Sideload

No `ares-cli` or Node SDK required:

```bash
# Install a released package, with no Zig or Wasm build
curl -fsSLO https://github.com/getvelvet/velvet/releases/latest/download/velvet-webos.ipk
./scripts/sideload-webos.sh --ipk velvet-webos.ipk --tv <TV_IP>

# Build Wasm core + package only -> client-tv/webos/dist/tv.getvelvet_0.1.0_all.ipk
./scripts/sideload-webos.sh --build --pack-only

# Build Wasm core, package, install, and launch (auto-detects root SSH :22 or Developer Mode SSH :9922)
./scripts/sideload-webos.sh --build --tv <TV_IP>
```

## Architecture & Hardware Benchmarks (LG `50UR8000AUA`, webOS 25 / SDK `10.3.1`)

Before building this client, we ran a hardware falsification spike directly on a 1.2 GB RAM LG `50UR8000AUA` (PowerVR B-Series BXE-4-32, Chromium 120 `WebAppMgr`):

- **Why GPU-composited DOM over WebGL 2.0:** While `client-tv/engine` compiled cleanly to `wasm32-freestanding` (1.5 MB, `0.50 ms` p50 layout CPU), full-screen 1080p WebGL 2.0 fragment passes on PowerVR BXE-4-32 peaked at `22.1 fps` (`66.8 ms` p95), whereas Chromium's threaded GPU-composited DOM (`translate3d` rails, zero `backdrop-filter`) held a locked **`59.2 fps` (`16.8 ms` p95)** with ~45–77 MB renderer RSS.
- **Zero-copy 4K HDR10 MKV direct play:** LG's Starfish `<video>` (`UMSExtension`) direct-plays raw 4K 10-bit HEVC/AV1/VP9 HDR10 + AC-3/E-AC-3 `.mkv` streams straight from Debrid with zero transcoding, enumerates & live-switches embedded MKV audio tracks via `video.audioTracks`, and runs with `#app` hidden (`display: none`) during playback for zero UI compositing cost.
- **Projection Glass Captions:** Full CJK/UTF-8 WebVTT & SRT captions rendered in a top DOM layer synced to the media clock with transform-only lift when the OSD opens.
- **Live Luna Hardware Probing:** Uses public `PalmServiceBridge` calls (`systemproperty/getSystemInfo`, `settings/getSystemSettings`, `config/getConfigs`) to auto-register an accurate `DeviceProfile` (4K, HEVC/AV1, HDR10, Dolby Vision presence, live sound output route).
- **Platform-aware Settings (`VelvetPlatform.info.coreFlag`):** `Match frame rate` (handled natively by LG Real Cinema; no app-level panel refresh API on webOS) and `Volume leveling` (Web Audio graph tapping breaks/mutes multichannel/HDR Starfish direct play on webOS 5+) are gated out on webOS while keeping household `playback_prefs` intact for Android TV clients.

## Layout

| File | Role |
| :--- | :--- |
| `appinfo.json` | webOS package manifest (`tv.getvelvet`, `1920x1080`, `#0A0908` obsidian ground, `#5C1420` oxblood icon tile) |
| `js/platform.js` | The `VelvetPlatform` contract over `PalmServiceBridge`: hardware & live sound output probe, network, `platformBack`, `keepScreenOn` |

Shared with [Samsung Tizen](../tizen/README.md), in `client-tv/web-shell/` (`scripts/stage-web-tv.py` puts the two together):

| File | Role |
| :--- | :--- |
| `index.html`, `styles.css` | Fixed 1080p Velvet v3 (Nap × Oxblood + 5-Dye Swatch Book) layout, bundled Fraunces Soft SemiBold + Plus Jakarta Sans + JetBrains Mono + Noto Sans WOFF2 |
| `js/brain.js` | Velvet Brain HTTP API, bounded offline `HomeSnapshot` cache, LAN `/24` discovery, pairing & `/ws/remote` client |
| `js/captions.js` | Projection Glass SRT/WebVTT parser & synced caption renderer |
| `js/player.js` | 4K `<video>` controller (Starfish here, AVPlay on Tizen), live `audioTracks` switcher, Cinema OSD, fenced progress & Up Next |
| `js/source-rollback.js` | When a manual source switch goes back to the previous source (same machine as Android’s `SourceRollback.kt`) |
| `js/app.js` | Unified 5-way D-pad + Magic Remote focus engine, Home/Movies/TV/Anime/Search/Settings views, Detail & Source picker |
| `js/core-host.js`, `js/abi_layout.js`, `wasm/` | Wasm32 core host (FrameBlock reads, dirty-region snapshots, command drain), the generated ABI table, and the MVP + SIMD core builds (all three are outputs of `zig build wasm`) |

## D-pad scroll pipeline

Profiles and Release Radar use ABI v3. Rebuild the Wasm modules and the generated `js/abi_layout.js` together with `zig build wasm` in `client-tv/engine`. The shell checks the version at startup.

The Zig core tells the shell what changed through per-region revisions. A focus move on the wall dirties two small regions, `hero` (the focused title) and `chrome` (its backdrop key), about 1 KB of JSON in total. The wall itself is the `grid` region of slim cards and only changes when the cards do, so loading flips and focus moves never rebuild it.

The shell holds up its end of that:

- A key frame never reads layout. The focus lamp is placed from `ABI.LAYOUT` and the track width, and every DOM sink is written only when its value changed.
- `renderGrid` reconciles per index. An unchanged card keeps its node and its decoded poster; paging only appends.
- The backdrop and hero clearlogo are debounced and decoded on an idle layer before a 280 ms crossfade, so a held D-pad pays for one backdrop, the one you land on. The title text shows immediately.
- Posters load in a window around the focused row; rows about to scroll in go through a bounded prefetch queue that yields to focused artwork.
- Typed search waits for a pause, skips IME composition, and aborts the superseded request.

The knobs live in `TUNE` at the top of `js/app.js`. `backdropDebounceMs` is 160 because that is the lowest value that starts zero wasted backdrop decodes at a held remote's ~110 ms key repeat; 60 and 100 both start 30+.

### Benchmarks

```bash
# Core: tick cost and snapshot bytes per focus move on a 120-poster wall
(cd client-tv/engine && zig build webos-bench -Doptimize=ReleaseFast)

# Shell: 72-key lawnmower sweep in headless Chromium, 4x and 1x CPU, 16/32/50 ms cadence,
# plus a short Detail / Search / Settings tour. Needs Playwright and a Chromium binary.
node client-tv/webos/tests/scroll-burst.mjs
node client-tv/webos/tests/scroll-burst.mjs --quick   # 4x CPU, 32 ms only
```

Both print `METRIC name=value` lines. The scroll harness exits non-zero when a functional check fails (lost keys, rebuilt cards, lamp off the card, wrong backdrop or hero after the dwell). Frame pacing under 4x throttling is sensitive to whatever else the host is doing, so compare runs with similar `host_spin_ms`; `SCROLL_BURST_TUNE="backdropDebounceMs=220"` re-runs a sweep point without editing the shell.
