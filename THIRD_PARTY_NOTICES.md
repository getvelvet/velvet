# Third-Party Notices

Velvet itself is licensed under the [MIT License](LICENSE).

This repository vendors or bundles the following third-party source libraries, generated runtime code, and font assets, each governed by its respective license.

## Summary

| Component | Version / Ref | Location | License | Scope |
| :--- | :--- | :--- | :--- | :--- |
| Clay | `0.14` | [`client-tv/engine/deps/clay.h`](client-tv/engine/deps/clay.h) | zlib/libpng | Shipped in TV engine & simulator |
| `stb_truetype` | `1.28` | [`client-tv/engine/deps/stb_truetype.h`](client-tv/engine/deps/stb_truetype.h) | MIT or Public Domain (Unlicense) | Host-only build/simulator tool (excluded from Android `.so`) |
| `stb_image_write` | `1.19` | [`client-tv/engine/deps/stb_image_write.h`](client-tv/engine/deps/stb_image_write.h) | MIT or Public Domain (Unlicense) | Host-only simulator PNG output |
| Goose Runtime / Compiler | Runtime `ce832afee04f` / Compiler `96bc6e2` | [`crates/velvet-ranker/generated/ranker_goose.c`](crates/velvet-ranker/generated/ranker_goose.c) | Apache-2.0 | Compiled into `velvet-ranker` |
| Inter | `4.1` (variable subset) | `web-remote/fonts/inter-variable.woff2` | SIL OFL 1.1 | Bundled in Web Remote PWA |
| Newsreader | `1.003` | `client-tv/engine/assets/Newsreader-{Regular,Display}.ttf`, `client-tv/android/app/src/main/assets/fonts/Newsreader-Display.ttf`, `web-remote/fonts/newsreader-regular.woff2` | SIL OFL 1.1 | TV atlas baking, Android fallback UI, Web Remote PWA |
| Noto Sans | `2.015` | `client-tv/engine/assets/NotoSans-{Regular,Bold}.ttf`, `client-tv/android/app/src/main/assets/fonts/NotoSans-*.ttf`, `web-remote/fonts/noto-sans-*.woff2` | SIL OFL 1.1 | TV atlas baking, Android subtitles, Web Remote PWA |

---

## Vendored Libraries & Generated Code

### Clay v0.14

- **Files:** [`client-tv/engine/deps/clay.h`](client-tv/engine/deps/clay.h)
- **Copyright:** `Copyright (c) 2024 Nic Barker`
- **License:** zlib/libpng License (full notice embedded at the bottom of [`client-tv/engine/deps/clay.h`](client-tv/engine/deps/clay.h))
- **Usage:** Layout engine compiled into both `libvelvet_engine.so` (Android TV / Fire TV) and `velvet-sim` (Linux headless simulator).

### stb_truetype v1.28

- **Files:** [`client-tv/engine/deps/stb_truetype.h`](client-tv/engine/deps/stb_truetype.h)
- **Copyright:** `Copyright (c) 2017 Sean Barrett` (authored 2009–2021 by Sean Barrett / RAD Game Tools)
- **License:** Dual-licensed under the MIT License or Public Domain (Unlicense) (full text embedded at the bottom of [`client-tv/engine/deps/stb_truetype.h`](client-tv/engine/deps/stb_truetype.h))
- **Usage:** Host-only build and simulator tool (`velvet-bake-atlas` and `velvet-sim`). Excluded from Android `.so` builds via `-DVELVET_NO_STB_TRUETYPE`.

### stb_image_write v1.19

- **Files:** [`client-tv/engine/deps/stb_image_write.h`](client-tv/engine/deps/stb_image_write.h)
- **Copyright:** `Copyright (c) 2017 Sean Barrett`
- **License:** Dual-licensed under the MIT License or Public Domain (Unlicense) (full text embedded at the bottom of [`client-tv/engine/deps/stb_image_write.h`](client-tv/engine/deps/stb_image_write.h))
- **Usage:** Host-only PNG output in `velvet-sim`; not compiled into Android targets.

### Goose Runtime (`ce832afee04f`) & Compiler (`96bc6e2`)

- **Upstream:** `aardappel/goose`
- **Files:** [`crates/velvet-ranker/generated/ranker_goose.c`](crates/velvet-ranker/generated/ranker_goose.c), [`crates/velvet-ranker/generated/GOOSE-LICENSE`](crates/velvet-ranker/generated/GOOSE-LICENSE)
- **License:** Apache License, Version 2.0 (full license text in [`crates/velvet-ranker/generated/GOOSE-LICENSE`](crates/velvet-ranker/generated/GOOSE-LICENSE))
- **Usage:** Pre-emitted C kernel and embedded Goose runtime headers compiled via `cc` into `crates/velvet-ranker`.

---

## Bundled Fonts

All bundled fonts are licensed under the **SIL Open Font License, Version 1.1**. The full SIL OFL 1.1 license text is included in [`web-remote/fonts/Inter-OFL.txt`](web-remote/fonts/Inter-OFL.txt).

### Inter 4.1 (variable subset)

- **Files:** `web-remote/fonts/inter-variable.woff2`
- **Copyright:** `Copyright (c) 2016 The Inter Project Authors (https://github.com/rsms/inter)`
- **License:** SIL Open Font License, Version 1.1 ([`web-remote/fonts/Inter-OFL.txt`](web-remote/fonts/Inter-OFL.txt))

### Newsreader v1.003

- **Files:**
  - `client-tv/engine/assets/Newsreader-Regular.ttf`
  - `client-tv/engine/assets/Newsreader-Display.ttf`
  - `client-tv/android/app/src/main/assets/fonts/Newsreader-Display.ttf`
  - `web-remote/fonts/newsreader-regular.woff2`
- **Copyright:** `Copyright 2020 The Newsreader Project Authors (http://github.com/productiontype/Newsreader)`
- **License:** SIL Open Font License, Version 1.1

### Noto Sans v2.015

- **Files:**
  - `client-tv/engine/assets/NotoSans-Regular.ttf`
  - `client-tv/engine/assets/NotoSans-Bold.ttf`
  - `client-tv/android/app/src/main/assets/fonts/NotoSans-*.ttf`
  - `web-remote/fonts/noto-sans-*.woff2`
- **Copyright:** `Copyright 2022 The Noto Project Authors (https://github.com/notofonts/latin-greek-cyrillic)`
- **License:** SIL Open Font License, Version 1.1

---

## Additional Notes

- **Navigation sound effects:** The bundled WAV files in `client-tv/android/app/src/main/res/raw/nav_*.wav` are procedurally synthesized in-repo by [`scripts/generate-nav-sounds.py`](scripts/generate-nav-sounds.py) and contain no third-party audio samples.
- **Package-managed dependencies:** External Rust, Android/Kotlin, and MoonBit dependencies resolved at build time carry their own licenses as declared in [`Cargo.lock`](Cargo.lock), [`client-tv/android/app/build.gradle.kts`](client-tv/android/app/build.gradle.kts), and plugin package manifests.
