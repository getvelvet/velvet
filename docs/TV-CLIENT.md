# TV Client & Zig Engine

Velvet's TV app splits cleanly into two halves:

- **`client-tv/engine`** — A modular **Zig + Clay + OpenGL ES 3.0+** cinema UI compiled to native shared libraries (`libvelvet_engine.so` for 32-bit `armeabi-v7a` and 64-bit `arm64-v8a`) plus a headless Linux EGL simulator (`velvet-sim`).
- **`client-tv/android`** is a thin, zero-GMS Kotlin + **Media3 (`ExoPlayer`)** shell for Android 7.1+ and Fire OS 6+ (`minSdk 25`). The community validated the Fire OS 6 Stick (`AFTMM`), which still awaits the full hardware test matrix. Hardware tests on Fire OS 7+ and Android 9+ cover the Insignia Fire TV (`AFTDCT31`, Fire OS 7 / API 28, `armeabi-v7a`) and Chromecast with Google TV (`sabrina`, `arm64-v8a`).

For the exact JNI symbol signatures, texture prefetch budgets, remote key mappings, network guards, and hardware verification checklist, see [`client-tv/android/README.md`](../client-tv/android/README.md).

## Layering & Zero-Copy Video

```text
Top    │  VelvetSubtitleView (native Android Canvas — Projection Glass captions) + notices
Middle │  VelvetEngineView   (translucent RGBA8888 GLSurfaceView — Zig + Clay + GLES 3.0 HUD)
Bottom │  SurfaceView        (Media3 / MediaCodec hardware decode — 4K HDR / Dolby Vision)
```

Video never takes a trip through OpenGL. During playback, the engine clears the video area to `(0, 0, 0, 0)` (premultiplied alpha) so the hardware-decoded `SurfaceView` shows straight through at full HDR / Dolby Vision fidelity while the 60 fps OSD floats above it. Subtitles render on a dedicated native `View` on top so captions stay legible above both video and UI chrome.

## Engine Module Layout (`client-tv/engine/src/`)

| Layer | Files | Role |
| :--- | :--- | :--- |
| `core/` | `state.zig`, `types.zig`, `motion.zig`, `json_parse.zig`, `clock.zig`, `qr.zig`, `tests.zig` | Renderer-agnostic TV state store, spatial D-pad focus navigation, critically-damped spring motion, JSON parsers, and pure-Zig ISO/IEC 18004 QR encoder. Zero GL or Clay dependencies. |
| `ui/` | `ui.zig`, `theme.zig`, `custom.zig` | Swappable Clay layout tree and v3 "Nap × Oxblood" tokens (`1920x1080` virtual coordinate space). |
| `render/` | `render.zig`, `shaders.zig`, `text.zig`, `textures.zig` | Velvet domain layer over [Kiln](https://github.com/0xBreadguy/kiln) `v1.0.0-rc.1` (`kiln.gfx.Renderer`, GLES 3.0 bindings, Clay `0.14`): translates Velvet custom Clay commands onto Kiln SDF primitives, `CustomPass`es, and the keyed ambient-backdrop `GpuViewport` (linear-light Gaussian blur cache), plus baked text metrics, the shared texture LRU, and the shader binary cache. |
| `platform/` | `engine.zig`, `jni.zig`, `sim.zig`, `sim_real_art.zig` | Frame loop (Kiln `FramePacer` retained replay gated on `GlesRenderer.canReplayRetained()`), thin Android JNI entrypoints, and the headless Linux EGL capture driver. |

## Build-Time Pre-Baked Font Atlas

Shipping raw `.ttf` blobs and running `stb_truetype` rasterization and GPOS/kerning lookups on a 32-bit Fire TV burns startup time and RAM. Instead, Kiln's host-side `kiln-bake-atlas` tool runs during `zig build`, wired through `kiln_build.addBakeAtlasStep` in [`client-tv/engine/build.zig`](../client-tv/engine/build.zig):

- Builds `kiln-bake-atlas` on the host and rasterizes exactly the faces, pixel sizes, and per-size glyph subsets the UI uses from `assets/`: `PlusJakartaSans-Regular`, `PlusJakartaSans-Bold`, `Fraunces-SoftSemiBold` (display titles plus the lowercase `velvet` lockup), and `JetBrainsMono-Medium` (clock, timecode, pairing digits).
- Packs the glyphs into one `2048`-wide atlas with metrics and kerning tables, encodes the bitmap as EAC R11, and LZ4-compresses the result into `velvet_atlas.bin` (`KLA1`).
- Embeds `velvet_atlas.bin` into `libvelvet_engine.so` and `velvet-sim` as the `baked_atlas` module, so no `.ttf` bytes ship for the GL engine on device (the simulator alone embeds `PlusJakartaSans-Bold` to rasterize its synthetic Clearlogos).

Zig regenerates the atlas automatically whenever the fonts or the atlas spec change. You can also run it explicitly (writes `zig-out/velvet_atlas.bin`):

```bash
cd client-tv/engine
zig build bake-atlas
```

## GLES 3.0 Compiled Shader Binary Cache

Compiling and linking Velvet's 10 domain GLSL ES 3.00 programs (plus Kiln's built-in SDF/text/image programs) from source on cold boot adds noticeable startup latency on Mali-G52 and low-end TV GPUs. Kiln's `ProgramCache` (re-exported from [`shaders.zig`](../client-tv/engine/src/render/shaders.zig)) eliminates repeat shader compilation:

1. Before `nativeInit`, the Android shell passes an app-private cache directory (`File(context.cacheDir, "velvet-shaders")`) via `nativeSetShaderCacheDir`.
2. `ProgramCache` queries `GL_NUM_PROGRAM_BINARY_FORMATS` and builds a driver signature from `GL_VENDOR | GL_RENDERER | GL_VERSION | GL_SHADING_LANGUAGE_VERSION`.
3. Each program key hashes the driver signature together with its vertex and fragment shader source; binaries live in an isolated `<cacheDir>/ksh1` subdirectory (Kiln `KSH1` format).
4. On a hit, the engine loads the cached binary directly via `glProgramBinary` and verifies `GL_LINK_STATUS`. On a miss (first launch or after a driver/shader update), it compiles `QUAD_VERT_SRC` at most once across all quad programs, links with `GL_PROGRAM_BINARY_RETRIEVABLE_HINT`, and atomically writes the binary via a `.tmp` file rename (`glGetProgramBinary`).

## Building, Testing & Headless Simulator

```bash
cd client-tv/engine

# Core state/motion/QR tests + CPU-only baked text atlas tests (no GL context required)
zig build test

# Build headless Linux EGL + GLES 3.0 simulator (writes PNG captures to zig-out/sim-captures/)
zig build
./zig-out/bin/velvet-sim

# Capture real TMDb artwork fixtures through the simulator
zig build sim -- --real-art /path/to/art-dir

# Cross-compile native Android libraries (auto-detects NDK from ANDROID_NDK_HOME / ANDROID_HOME, API 25)
zig build android-armv7   # zig-out/android-armv7/libvelvet_engine.so (Fire TV AFTDCT31)
zig build android-arm64   # zig-out/android-arm64/libvelvet_engine.so (Chromecast sabrina)
```

> **Note on `CLAY_DISABLE_SIMD`:** Kiln compiles `clay.h` with `-DCLAY_DISABLE_SIMD` for every target (a mandatory Kiln guardrail) because Clay's NEON string hash drops bytes 9–16 of the tail block on ARM64, causing ID cache collisions.

To bundle both `.so` libraries into the multi-ABI APK automatically, run `./scripts/build-all.sh` from the repository root.
