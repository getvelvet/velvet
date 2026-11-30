# TV Client & Zig Engine

Velvet's TV app splits cleanly into two halves:

- **`client-tv/engine`** — A modular **Zig + Clay + OpenGL ES 3.2** cinema UI compiled to native shared libraries (`libvelvet_engine.so` for 32-bit `armeabi-v7a` and 64-bit `arm64-v8a`) plus a headless Linux EGL simulator (`velvet-sim`).
- **`client-tv/android`** — A thin, zero-GMS Kotlin + **Media3 (`ExoPlayer`)** shell targeting the Insignia Fire TV (`AFTDCT31`, Fire OS 7 / API 28, `armeabi-v7a`) and Chromecast with Google TV (`sabrina`, `arm64-v8a`).

For the exact JNI symbol signatures, texture prefetch budgets, remote key mappings, network guards, and hardware verification checklist, see [`client-tv/android/README.md`](../client-tv/android/README.md).

## Layering & Zero-Copy Video

```text
Top    │  VelvetSubtitleView (native Android Canvas — Projection Glass captions) + notices
Middle │  VelvetEngineView   (translucent RGBA8888 GLSurfaceView — Zig + Clay + GLES 3.2 HUD)
Bottom │  SurfaceView        (Media3 / MediaCodec hardware decode — 4K HDR / Dolby Vision)
```

Video never takes a trip through OpenGL. During playback, the engine clears the video area to `(0, 0, 0, 0)` (premultiplied alpha) so the hardware-decoded `SurfaceView` shows straight through at full HDR / Dolby Vision fidelity while the 60 fps OSD floats above it. Subtitles render on a dedicated native `View` on top so captions stay legible above both video and UI chrome.

## Engine Module Layout (`client-tv/engine/src/`)

| Layer | Files | Role |
| :--- | :--- | :--- |
| `core/` | `state.zig`, `types.zig`, `motion.zig`, `json_parse.zig`, `clock.zig`, `qr.zig`, `tests.zig` | Renderer-agnostic TV state store, spatial D-pad focus navigation, critically-damped spring motion, JSON parsers, and pure-Zig ISO/IEC 18004 QR encoder. Zero GL or Clay dependencies. |
| `ui/` | `ui.zig`, `theme.zig`, `custom.zig`, `clay_c.zig` | Swappable Clay layout tree and v2 "Projection Room x Monolith" tokens (`1920x1080` virtual coordinate space). |
| `render/` | `render.zig`, `shaders.zig`, `text.zig`, `textures.zig`, `gl.zig` | OpenGL ES 3.2 renderer consuming Clay commands, SDF rounded rects + optical focus halos, 9-tap separable linear-light Gaussian blur, interleaved gradient noise dithering, baked text renderer, and shader binary cache. |
| `platform/` | `engine.zig`, `jni.zig`, `sim.zig`, `sim_real_art.zig` | Thin Android JNI entrypoints and headless Linux EGL capture driver. |

## Build-Time Pre-Baked Font Atlas

Shipping raw `.ttf` blobs and running `stb_truetype` rasterization and GPOS/kerning lookups on a 32-bit Fire TV burns startup time and RAM. Instead, [`client-tv/engine/src/bake_atlas.zig`](../client-tv/engine/src/bake_atlas.zig) runs on the build host during `zig build`:

- Compiles `velvet-bake-atlas` (`ReleaseFast`) on the host against `NotoSans-Regular`, `NotoSans-Bold`, `Newsreader-Regular`, and `Newsreader-Display`.
- Shelf-packs all required glyphs tallest-first into a single R8 bitmap atlas, precomputes ASCII kerning tables (accented letters fold onto base pairs at runtime), and compresses the bitmap with LZ4 into `velvet_atlas.bin`.
- Embeds `velvet_atlas.bin` into `libvelvet_engine.so` and `velvet-sim` as the `baked_atlas` module — Android builds define `-DVELVET_NO_STB_TRUETYPE` and never ship `.ttf` bytes for the GL engine.

Zig regenerates the atlas automatically whenever the fonts or atlas code change. You can also run it explicitly:

```bash
cd client-tv/engine
zig build bake-atlas
```

## GLES 3.0 Compiled Shader Binary Cache

Compiling and linking 12 GLSL ES 3.00 shaders from source on cold boot adds noticeable startup latency on Mali-G52 and low-end TV GPUs. [`ProgramCache`](../client-tv/engine/src/render/shaders.zig) eliminates repeat shader compilation:

1. Before `nativeInit`, the Android shell passes an app-private cache directory (`File(context.cacheDir, "velvet-shaders")`) via `nativeSetShaderCacheDir`.
2. `ProgramCache` queries `GL_NUM_PROGRAM_BINARY_FORMATS` and builds a driver signature from `GL_VENDOR | GL_RENDERER | GL_VERSION | GL_SHADING_LANGUAGE_VERSION`.
3. Each program key hashes the driver signature together with its vertex and fragment shader source (`vsh1_<hash>.bin`).
4. On a hit, the engine loads the cached binary directly via `glProgramBinary` and verifies `GL_LINK_STATUS`. On a miss (first launch or after a driver/shader update), it compiles `QUAD_VERT_SRC` at most once across all quad programs, links with `GL_PROGRAM_BINARY_RETRIEVABLE_HINT`, and atomically writes the binary via a `.tmp` file rename (`glGetProgramBinary`).

## Building, Testing & Headless Simulator

```bash
cd client-tv/engine

# Core state/motion/QR tests + CPU-only baked text atlas tests (no GL context required)
zig build test

# Build headless Linux EGL + GLES 3.2 simulator (writes PNG captures to zig-out/sim-captures/)
zig build
./zig-out/bin/velvet-sim

# Capture real TMDb artwork fixtures through the simulator
zig build sim -- --real-art /path/to/art-dir

# Cross-compile native Android libraries (auto-detects NDK from ANDROID_NDK_HOME / ANDROID_HOME, API 28)
zig build android-armv7   # zig-out/android-armv7/libvelvet_engine.so (Fire TV AFTDCT31)
zig build android-arm64   # zig-out/android-arm64/libvelvet_engine.so (Chromecast sabrina)
```

> **Note on `CLAY_DISABLE_SIMD`:** Android and host builds pass `-DCLAY_DISABLE_SIMD` when compiling `clay.h` because Clay's NEON string hash drops bytes 9–16 of the tail block on ARM64, causing ID cache collisions.

To bundle both `.so` libraries into the multi-ABI APK automatically, run `./scripts/build-all.sh` from the repository root.
