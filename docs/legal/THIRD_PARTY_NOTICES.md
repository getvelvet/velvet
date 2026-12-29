# Third-Party Notices

Velvet's own code ships under two licenses:

- **Applications and core engine:** the [GNU Affero General Public License v3.0 only](../../LICENSE) (`AGPL-3.0-only`). That covers everything not listed in the next bullet, including `velvet-brain` and the other workspace crates, the provider plugins in `plugins/`, the TV engine, the Android shell, and the Web Remote.
- **Wire protocol and plugin ABI:** the [MIT License](LICENSE-MIT) for [`crates/velvet-proto/`](../../crates/velvet-proto/LICENSE) and [`wit/`](../../wit/LICENSE), so independent clients and plugins can build on them under a license of their choice.

Neither license grants rights to the Velvet name, the Notched Swatch mark, or other brand assets; see [TRADEMARK.md](TRADEMARK.md).

This repository vendors or bundles the following third-party source libraries, generated runtime code, and font assets, each governed by its respective license. All of them are compatible with distributing Velvet under `AGPL-3.0-only` (and with the MIT-licensed protocol crate, which uses none of them):

- **Kiln** (MIT), **Clay** (zlib/libpng, bundled via Kiln), and **`stb_truetype`** (MIT or Unlicense) are permissive and GPL-compatible.
- **Goose runtime** (Apache-2.0) can be combined into GPLv3-family works, including AGPLv3; its full license text stays with the generated code in [`GOOSE-LICENSE`](../../crates/velvet-ranker/generated/GOOSE-LICENSE).
- **Fraunces, Plus Jakarta Sans, JetBrains Mono, and Noto Sans** (SIL OFL 1.1) may be bundled with software under any license, as long as the fonts aren't sold on their own.

## Summary

| Component | Version / Ref | Location | License | Scope |
| :--- | :--- | :--- | :--- | :--- |
| Kiln | `v1.0.0-rc.1` (`50b3a05`) | [`client-tv/engine/build.zig.zon`](../../client-tv/engine/build.zig.zon) (`0xBreadguy/kiln`) | MIT | TV engine micro-engine (`kiln`, `kiln-core`) across Android TV, simulator, and webOS Wasm32 |
| Clay | `0.14` | Provided via Kiln `v1.0.0-rc.1` (`deps/clay.h`) | zlib/libpng | Shipped in TV engine & simulator |
| `stb_truetype` | `1.28` | Provided via Kiln `v1.0.0-rc.1` (`deps/stb_truetype.h`) | MIT or Public Domain (Unlicense) | Host-only simulator synthetic Clearlogo tool (excluded from Android `.so`) |
| Goose Runtime / Compiler | Runtime `ce832afee04f` / Compiler `96bc6e2` | [`crates/velvet-ranker/generated/ranker_goose.c`](../../crates/velvet-ranker/generated/ranker_goose.c) | Apache-2.0 | Compiled into `velvet-ranker` |
| Fraunces | `1.000` (`SOFT=100`, `opsz=72`) | `client-tv/engine/assets/Fraunces-SoftSemiBold.ttf`, `client-tv/web-shell/fonts/fraunces-soft-semibold.woff2`, `web-remote/fonts/fraunces-variable.woff2`, `site/public/assets/fonts/fraunces-variable.woff2` | SIL OFL 1.1 | Brand display, wordmark, and editorial titles across TV engine, webOS, Web Remote, and `getvelvet.tv` |
| Plus Jakarta Sans | `2.7` | `client-tv/engine/assets/PlusJakartaSans-{Regular,Bold}.ttf`, `client-tv/android/app/src/main/assets/fonts/PlusJakartaSans-{Regular,SemiBold}.ttf`, `client-tv/web-shell/fonts/plus-jakarta-sans-*.woff2`, `web-remote/fonts/plus-jakarta-sans-variable.woff2`, `site/public/assets/fonts/plus-jakarta-sans-variable.woff2` | SIL OFL 1.1 | Primary UI & display typeface across TV, webOS, Web Remote, and `getvelvet.tv` |
| JetBrains Mono | `2.304` | `client-tv/engine/assets/JetBrainsMono-Medium.ttf`, `client-tv/android/app/src/main/assets/fonts/JetBrainsMono-Medium.ttf`, `client-tv/web-shell/fonts/jetbrains-mono-medium.woff2`, `web-remote/fonts/jetbrains-mono-variable.woff2`, `site/public/assets/fonts/jetbrains-mono-variable.woff2` | SIL OFL 1.1 | Tabular clocks, timecodes, pair codes, and technical copy |
| Noto Sans | `2.015` | `client-tv/android/app/src/main/assets/fonts/NotoSans-{Regular,Medium,MediumItalic,Bold,BoldItalic}.ttf`, `client-tv/web-shell/fonts/noto-sans-*.woff2`, `web-remote/fonts/noto-sans-*.woff2` | SIL OFL 1.1 | Android subtitles, webOS caption/script fallback, Web Remote script fallback |

---

## Vendored Libraries & Generated Code

### Kiln v1.0.0-rc.1 (`50b3a05`)

- **Upstream:** `https://github.com/0xBreadguy/kiln` (pinned in [`client-tv/engine/build.zig.zon`](../../client-tv/engine/build.zig.zon))
- **Copyright:** `Copyright (c) 2026 BREAD (0xBreadguy)`
- **License:** MIT License
- **Usage:** Standalone Zig + Clay + GLES3/OpenGL micro-engine (`kiln` native/Android module and libc-free `kiln-core` module shared with LG webOS Wasm32).

### Clay v0.14

- **Source:** Provided via Kiln `v1.0.0-rc.1` (`deps/clay.h`)
- **Copyright:** `Copyright (c) 2024 Nic Barker`
- **License:** zlib/libpng License (reproduced in [License Texts](#license-texts) below)
- **Usage:** Layout engine compiled into both `libvelvet_engine.so` (Android TV / Fire TV) and `velvet-sim` (Linux headless simulator).

### stb_truetype v1.28

- **Source:** Provided via Kiln `v1.0.0-rc.1` (`deps/stb_truetype.h` + `deps/stb_truetype_impl.c`; no longer vendored in this repository)
- **Copyright:** `Copyright (c) 2017 Sean Barrett` (authored 2009–2021 by Sean Barrett / RAD Game Tools)
- **License:** Dual-licensed under the MIT License or Public Domain (Unlicense) (full text embedded at the bottom of Kiln's `deps/stb_truetype.h`)
- **Usage:** Host-only simulator synthetic Clearlogo rasterizer in `velvet-sim` (compiled from Kiln's `deps/stb_truetype_impl.c`) and Kiln's host-only `kiln-bake-atlas` build tool; excluded from Android `.so` builds.

### Goose Runtime (`ce832afee04f`) & Compiler (`96bc6e2`)

- **Upstream:** `aardappel/goose`
- **Files:** [`crates/velvet-ranker/generated/ranker_goose.c`](../../crates/velvet-ranker/generated/ranker_goose.c), [`crates/velvet-ranker/generated/GOOSE-LICENSE`](../../crates/velvet-ranker/generated/GOOSE-LICENSE)
- **License:** Apache License, Version 2.0 (full license text in [`crates/velvet-ranker/generated/GOOSE-LICENSE`](../../crates/velvet-ranker/generated/GOOSE-LICENSE))
- **Usage:** Pre-emitted C kernel and embedded Goose runtime headers compiled via `cc` into `crates/velvet-ranker`.

---

## Bundled Fonts

All bundled fonts are licensed under the **SIL Open Font License, Version 1.1**. The full SIL OFL 1.1 license text is reproduced in [License Texts](#license-texts) below (and also kept in [`web-remote/fonts/Fraunces-OFL.txt`](../../web-remote/fonts/Fraunces-OFL.txt)).

### Fraunces v1.000

- **Files:**
  - `client-tv/engine/assets/Fraunces-SoftSemiBold.ttf`
  - `client-tv/web-shell/fonts/fraunces-soft-semibold.woff2`
  - `web-remote/fonts/fraunces-variable.woff2`
  - `site/public/assets/fonts/fraunces-variable.woff2`
- **Copyright:** `Copyright 2020 The Fraunces Project Authors (https://github.com/undercasetype/Fraunces)`
- **License:** SIL Open Font License, Version 1.1 ([`web-remote/fonts/Fraunces-OFL.txt`](../../web-remote/fonts/Fraunces-OFL.txt))

### Plus Jakarta Sans v2.7

- **Files:**
  - `client-tv/engine/assets/PlusJakartaSans-{Regular,Bold}.ttf`
  - `client-tv/android/app/src/main/assets/fonts/PlusJakartaSans-{Regular,SemiBold}.ttf`
  - `client-tv/web-shell/fonts/plus-jakarta-sans-*.woff2`
  - `web-remote/fonts/plus-jakarta-sans-variable.woff2`
  - `site/public/assets/fonts/plus-jakarta-sans-variable.woff2`
- **Copyright:** `Copyright 2020 The Plus Jakarta Sans Project Authors (https://github.com/tokotype/PlusJakartaSans)`
- **License:** SIL Open Font License, Version 1.1

### JetBrains Mono v2.304

- **Files:**
  - `client-tv/engine/assets/JetBrainsMono-Medium.ttf`
  - `client-tv/android/app/src/main/assets/fonts/JetBrainsMono-Medium.ttf`
  - `client-tv/web-shell/fonts/jetbrains-mono-medium.woff2`
  - `web-remote/fonts/jetbrains-mono-variable.woff2`
  - `site/public/assets/fonts/jetbrains-mono-variable.woff2`
- **Copyright:** `Copyright 2020 The JetBrains Mono Project Authors (https://github.com/JetBrains/JetBrainsMono)`
- **License:** SIL Open Font License, Version 1.1

### Noto Sans v2.015

- **Files:**
  - `client-tv/android/app/src/main/assets/fonts/NotoSans-Regular.ttf`
  - `client-tv/android/app/src/main/assets/fonts/NotoSans-Medium.ttf`
  - `client-tv/android/app/src/main/assets/fonts/NotoSans-MediumItalic.ttf`
  - `client-tv/android/app/src/main/assets/fonts/NotoSans-Bold.ttf`
  - `client-tv/android/app/src/main/assets/fonts/NotoSans-BoldItalic.ttf`
  - `client-tv/web-shell/fonts/noto-sans-*.woff2`
  - `web-remote/fonts/noto-sans-*.woff2`
- **Copyright:** `Copyright 2022 The Noto Project Authors (https://github.com/notofonts/latin-greek-cyrillic)`
- **License:** SIL Open Font License, Version 1.1

---

## Additional Notes

- **TV & release packaging:** `velvet-tv.apk` bundles `LICENSE` (AGPL-3.0-only), `LICENSE-MIT`, and `THIRD_PARTY_NOTICES.md` under `assets/licenses/`, and `velvet-webos.ipk` and `velvet-tizen-unsigned.wgt` bundle the same three files inside the application root. Release tarballs and the container image (`/usr/share/velvet/`) carry the same files plus `GOOSE-LICENSE`.
- **Container runtime packages:** The official `ghcr.io/getvelvet/velvet-brain` image (`debian:bookworm-slim`) installs stock Debian packages (`ca-certificates`, `curl`, `ffmpeg`, `tini`). `velvet-brain` invokes `ffmpeg` only as a separate subprocess (never linked) for Watch Here remuxing; Debian's `ffmpeg` and its runtime libraries are distributed under their upstream LGPL/GPL/permissive licenses with per-package notices at `/usr/share/doc/*/copyright` inside the image and corresponding source packages published in the Debian Bookworm archive.
- **Navigation sound effects:** The bundled WAV files in `client-tv/android/app/src/main/res/raw/nav_*.wav` and `client-tv/web-shell/audio/nav_*.wav` are procedurally synthesized in-repo by [`scripts/generate-nav-sounds.py`](../../scripts/generate-nav-sounds.py) and contain no third-party audio samples.
- **Package-managed dependencies:** All redistributed Rust, Android/Kotlin, and MoonBit runtime dependencies—together with their crate-specific notices and full license texts—are inventoried in [Package-Managed Dependencies](#package-managed-dependencies) below and kept in sync with [`Cargo.lock`](../../Cargo.lock), [`client-tv/android/app/build.gradle.kts`](../../client-tv/android/app/build.gradle.kts), and [`.github/workflows/ci.yml`](../../.github/workflows/ci.yml) via `scripts/update-third-party-notices.py --check`.

---

## License Texts

### zlib/libpng License (Clay)

```text
zlib/libpng license

Copyright (c) 2024 Nic Barker

This software is provided 'as-is', without any express or implied warranty.
In no event will the authors be held liable for any damages arising from the
use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

    1. The origin of this software must not be misrepresented; you must not
    claim that you wrote the original software. If you use this software in a
    product, an acknowledgment in the product documentation would be
    appreciated but is not required.

    2. Altered source versions must be plainly marked as such, and must not
    be misrepresented as being the original software.

    3. This notice may not be removed or altered from any source
    distribution.
```

### SIL Open Font License, Version 1.1

```text
SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007

PREAMBLE
The goals of the Open Font License (OFL) are to stimulate worldwide
development of collaborative font projects, to support the font creation
efforts of academic and linguistic communities, and to provide a free and
open framework in which fonts may be shared and improved in partnership
with others.

The OFL allows the licensed fonts to be used, studied, modified and
redistributed freely as long as they are not sold by themselves. The
fonts, including any derivative works, can be bundled, embedded,
redistributed and/or sold with any software provided that any reserved
names are not used by derivative works. The fonts and derivatives,
however, cannot be released under any other type of license. The
requirement for fonts to remain under this license does not apply
to any document created using the fonts or their derivatives.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this license and clearly marked as such. This may
include source files, build scripts and documentation.

"Reserved Font Name" refers to any names specified as such after the
copyright statement(s).

"Original Version" refers to the collection of Font Software components as
distributed by the Copyright Holder(s).

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to a
new environment.

"Author" refers to any designer, engineer, programmer, technical
writer or other person who contributed to the Font Software.

PERMISSION AND CONDITIONS
Permission is hereby granted, free of charge, to any person obtaining
a copy of the Font Software, to use, study, copy, merge, embed, modify,
redistribute, and sell modified and unmodified copies of the Font
Software, subject to the following conditions:

1) Neither the Font Software nor any of its individual components,
in Original or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy
contains the above copyright notice and this license. These can be
included either as stand-alone text files, human-readable headers or
in the appropriate machine-readable metadata fields within text or
binary files as long as those fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font
Name(s) unless explicit written permission is granted by the corresponding
Copyright Holder. This restriction only applies to the primary font name as
presented to the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font
Software shall not be used to promote, endorse or advertise any
Modified Version, except to acknowledge the contribution(s) of the
Copyright Holder(s) and the Author(s) or with their explicit written
permission.

5) The Font Software, modified or unmodified, in part or in whole,
must be distributed entirely under this license, and must not be
distributed under any other license. The requirement for fonts to
remain under this license does not apply to any document created
using the Font Software.

TERMINATION
This license becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT
OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM
OTHER DEALINGS IN THE FONT SOFTWARE.
```

---

<!-- BEGIN GENERATED DEPENDENCY NOTICES (scripts/update-third-party-notices.py) -->

## Package-Managed Dependencies

The tables and license texts below are generated from [`Cargo.lock`](../../Cargo.lock), [`client-tv/android/app/build.gradle.kts`](../../client-tv/android/app/build.gradle.kts), and [`.github/workflows/ci.yml`](../../.github/workflows/ci.yml) by [`scripts/update-third-party-notices.py`](../../scripts/update-third-party-notices.py) and checked mechanically by `scripts/check-contracts.py`.

### Android TV / Fire TV Runtime Dependencies

Runtime libraries and core library desugaring configuration for `velvet-tv.apk`. The APK has no Google Play Services or Firebase dependencies.

| Artifact | Version | License | Copyright / Project |
| :--- | :--- | :--- | :--- |
| `androidx.media3:media3-exoplayer` | `1.9.5` | `Apache-2.0` | The Android Open Source Project |
| `androidx.media3:media3-exoplayer-hls` | `1.9.5` | `Apache-2.0` | The Android Open Source Project |
| `androidx.media3:media3-datasource-okhttp` | `1.9.5` | `Apache-2.0` | The Android Open Source Project |
| `androidx.media3:media3-ui` | `1.9.5` | `Apache-2.0` | The Android Open Source Project |
| `androidx.media3:media3-common` | `1.9.5` | `Apache-2.0` | The Android Open Source Project |
| `androidx.media3:media3-container` | `1.9.5` | `Apache-2.0` | The Android Open Source Project |
| `androidx.media3:media3-database` | `1.9.5` | `Apache-2.0` | The Android Open Source Project |
| `androidx.media3:media3-datasource` | `1.9.5` | `Apache-2.0` | The Android Open Source Project |
| `androidx.media3:media3-decoder` | `1.9.5` | `Apache-2.0` | The Android Open Source Project |
| `androidx.media3:media3-extractor` | `1.9.5` | `Apache-2.0` | The Android Open Source Project |
| `androidx.annotation:annotation` | `1.6.0` | `Apache-2.0` | The Android Open Source Project |
| `androidx.annotation:annotation-experimental` | `1.3.1` | `Apache-2.0` | The Android Open Source Project |
| `androidx.arch.core:core-common` | `2.1.0` | `Apache-2.0` | The Android Open Source Project |
| `androidx.arch.core:core-runtime` | `2.1.0` | `Apache-2.0` | The Android Open Source Project |
| `androidx.collection:collection` | `1.2.0` | `Apache-2.0` | The Android Open Source Project |
| `androidx.concurrent:concurrent-futures` | `1.0.0` | `Apache-2.0` | The Android Open Source Project |
| `androidx.core:core` | `1.8.0` | `Apache-2.0` | The Android Open Source Project |
| `androidx.core:core-ktx` | `1.5.0` | `Apache-2.0` | The Android Open Source Project |
| `androidx.customview:customview` | `1.0.0` | `Apache-2.0` | The Android Open Source Project |
| `androidx.customview:customview-poolingcontainer` | `1.0.0` | `Apache-2.0` | The Android Open Source Project |
| `androidx.exifinterface:exifinterface` | `1.3.6` | `Apache-2.0` | The Android Open Source Project |
| `androidx.lifecycle:lifecycle-common` | `2.3.1` | `Apache-2.0` | The Android Open Source Project |
| `androidx.lifecycle:lifecycle-runtime` | `2.3.1` | `Apache-2.0` | The Android Open Source Project |
| `androidx.recyclerview:recyclerview` | `1.3.0` | `Apache-2.0` | The Android Open Source Project |
| `androidx.versionedparcelable:versionedparcelable` | `1.1.1` | `Apache-2.0` | The Android Open Source Project |
| `com.android.tools:desugar_jdk_libs` | `2.1.5` | `GPL-2.0-with-classpath-exception` | [OpenJDK desugared libraries](https://github.com/google/desugar_jdk_libs/blob/master/LICENSE) |
| `com.android.tools:desugar_jdk_libs_configuration` | `2.1.5` | `BSD-3-Clause` | [Copyright (c) 2016, the R8 project authors](https://r8.googlesource.com/r8/+/refs/heads/main/LICENSE) |
| `com.google.guava:guava` | `33.3.1-android` | `Apache-2.0` | Google LLC |
| `com.google.guava:failureaccess` | `1.0.2` | `Apache-2.0` | Google LLC |
| `com.squareup.okhttp3:okhttp` | `4.12.0` | `Apache-2.0` | Square, Inc. |
| `com.squareup.okio:okio` | `3.6.0` | `Apache-2.0` | Square, Inc. |
| `org.jetbrains.kotlin:kotlin-stdlib` | `2.0.21` | `Apache-2.0` | JetBrains s.r.o. |
| `org.jetbrains.kotlin:kotlin-stdlib-jdk7` | `1.9.10` | `Apache-2.0` | JetBrains s.r.o. |
| `org.jetbrains.kotlin:kotlin-stdlib-jdk8` | `1.9.10` | `Apache-2.0` | JetBrains s.r.o. |
| `org.jetbrains:annotations` | `13.0` | `Apache-2.0` | JetBrains s.r.o. |

### MoonBit Wasm Plugin Runtime

Compiled into the core WebAssembly provider components (`tmdb`, `trakt`, `anilist`).

| Component | Version | License | Upstream |
| :--- | :--- | :--- | :--- |
| MoonBit `core` standard library | `1.0.0-rc1+3c0520448` | `Apache-2.0` | `https://github.com/moonbitlang/core` |
| `wit-bindgen` guest runtime | `0.63.0` | `Apache-2.0 WITH LLVM-exception` | `https://github.com/bytecodealliance/wit-bindgen` |

### Rust Workspace Dependencies (435 crates)

Compiled into `velvet-brain` release binaries and container images (across Linux, macOS, and Windows targets). Every crate carries an AGPL-3.0-compatible permissive license; `velvet-proto`'s transitive dependencies are strictly permissive and MIT-compatible.

| Crate | Version | License | Source |
| :--- | :--- | :--- | :--- |
| `addr2line` | `0.26.1` | `Apache-2.0 OR MIT` | https://github.com/gimli-rs/addr2line |
| `adler2` | `2.0.1` | `0BSD OR MIT OR Apache-2.0` | https://github.com/oyvindln/adler2 |
| `aead` | `0.5.2` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/traits |
| `aegis` | `0.9.22` | `MIT` | https://github.com/jedisct1/rust-aegis |
| `aes` | `0.8.4` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/block-ciphers |
| `aes-gcm` | `0.10.3` | `Apache-2.0 OR MIT` | https://github.com/RustCrypto/AEADs |
| `aho-corasick` | `1.1.5` | `Unlicense OR MIT` | https://github.com/BurntSushi/aho-corasick |
| `allocator-api2` | `0.2.22` | `MIT OR Apache-2.0` | https://github.com/zakarumych/allocator-api2 |
| `allocator-api2` | `0.4.0` | `MIT OR Apache-2.0` | https://github.com/zakarumych/allocator-api2 |
| `android_system_properties` | `0.1.6` | `MIT OR Apache-2.0` | https://github.com/nical/android_system_properties |
| `antithesis_sdk` | `0.3.0` | `MIT` | https://github.com/antithesishq/antithesis-sdk-rust |
| `anyhow` | `1.0.105` | `MIT OR Apache-2.0` | https://github.com/dtolnay/anyhow |
| `arbitrary` | `1.5.0` | `MIT OR Apache-2.0` | https://github.com/rust-fuzz/arbitrary/ |
| `arc-swap` | `1.9.5` | `MIT OR Apache-2.0` | https://github.com/vorner/arc-swap |
| `aristo` | `0.4.1` | `MIT` | https://github.com/aretta-ai/aristo |
| `aristo-macros` | `0.4.1` | `MIT` | https://github.com/aretta-ai/aristo |
| `assoc` | `0.1.3` | `MIT` | https://github.com/mingyli/assoc |
| `async-compression` | `0.4.54` | `MIT OR Apache-2.0` | https://github.com/Nullus157/async-compression |
| `async-trait` | `0.1.92` | `MIT OR Apache-2.0` | https://github.com/dtolnay/async-trait |
| `atomic-waker` | `1.1.2` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/atomic-waker |
| `autocfg` | `1.5.1` | `Apache-2.0 OR MIT` | https://github.com/cuviper/autocfg |
| `axum` | `0.8.9` | `MIT` | https://github.com/tokio-rs/axum |
| `axum-core` | `0.5.6` | `MIT` | https://github.com/tokio-rs/axum |
| `axum-macros` | `0.5.1` | `MIT` | https://github.com/tokio-rs/axum |
| `base64` | `0.22.1` | `MIT OR Apache-2.0` | https://github.com/marshallpierce/rust-base64 |
| `base64` | `0.23.1` | `MIT OR Apache-2.0` | https://github.com/marshallpierce/rust-base64 |
| `bigdecimal` | `0.4.11` | `MIT/Apache-2.0` | https://github.com/akubera/bigdecimal-rs |
| `bindgen` | `0.69.5` | `BSD-3-Clause` | https://github.com/rust-lang/rust-bindgen |
| `bitflags` | `2.13.2` | `MIT OR Apache-2.0` | https://github.com/bitflags/bitflags |
| `bitvec` | `1.1.1` | `MIT` | https://github.com/bitvecto-rs/bitvec |
| `block-buffer` | `0.10.4` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/utils |
| `branches` | `0.4.6` | `MIT` | https://github.com/fereidani/branches |
| `bumpalo` | `3.20.4` | `MIT OR Apache-2.0` | https://github.com/fitzgen/bumpalo |
| `bytemuck` | `1.25.2` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/bytemuck |
| `bytemuck_derive` | `1.12.1` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/bytemuck |
| `byteorder` | `1.5.0` | `Unlicense OR MIT` | https://github.com/BurntSushi/byteorder |
| `byteorder-lite` | `0.1.0` | `Unlicense OR MIT` | https://github.com/image-rs/byteorder-lite |
| `bytes` | `1.12.2` | `MIT` | https://github.com/tokio-rs/bytes |
| `cc` | `1.12.0` | `MIT OR Apache-2.0` | https://github.com/rust-lang/cc-rs |
| `cexpr` | `0.6.0` | `Apache-2.0/MIT` | https://github.com/jethrogb/rust-cexpr |
| `cfg-if` | `1.0.5` | `MIT OR Apache-2.0` | https://github.com/rust-lang/cfg-if |
| `cfg_aliases` | `0.2.2` | `MIT` | https://github.com/katharostech/cfg_aliases |
| `cfg_block` | `0.1.1` | `Apache-2.0` | https://github.com/pluots/cfg_block |
| `chacha20` | `0.10.2` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/stream-ciphers |
| `chrono` | `0.4.45` | `MIT OR Apache-2.0` | https://github.com/chronotope/chrono |
| `cipher` | `0.4.4` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/traits |
| `clang-sys` | `1.9.1` | `Apache-2.0` | https://github.com/KyleMayes/clang-sys |
| `cobs` | `0.3.0` | `MIT OR Apache-2.0` | https://github.com/jamesmunns/cobs.rs |
| `compression-codecs` | `0.4.49` | `MIT OR Apache-2.0` | https://github.com/Nullus157/async-compression |
| `compression-core` | `0.4.34` | `MIT OR Apache-2.0` | https://github.com/Nullus157/async-compression |
| `concurrent-queue` | `2.5.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/concurrent-queue |
| `core-foundation-sys` | `0.8.7` | `MIT OR Apache-2.0` | https://github.com/servo/core-foundation-rs |
| `core_detect` | `1.0.0` | `MIT/Apache-2.0` | https://github.com/thomcc/core_detect |
| `cpp_demangle` | `0.5.1` | `MIT OR Apache-2.0` | https://github.com/gimli-rs/cpp_demangle |
| `cpufeatures` | `0.2.17` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/utils |
| `cpufeatures` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/utils |
| `cranelift-assembler-x64` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://crates.io/crates/cranelift-assembler-x64 |
| `cranelift-assembler-x64-meta` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://crates.io/crates/cranelift-assembler-x64-meta |
| `cranelift-bforest` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `cranelift-bitset` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `cranelift-codegen` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `cranelift-codegen-meta` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `cranelift-codegen-shared` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `cranelift-control` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `cranelift-entity` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `cranelift-frontend` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `cranelift-isle` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime/tree/main/cranelift/isle |
| `cranelift-native` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `cranelift-srcgen` | `0.138.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `crc32c` | `0.6.9` | `MIT OR Apache-2.0` | https://github.com/zowens/crc32c |
| `crc32fast` | `1.5.6` | `MIT OR Apache-2.0` | https://github.com/srijs/rust-crc32fast |
| `crossbeam-channel` | `0.5.17` | `MIT OR Apache-2.0` | https://github.com/crossbeam-rs/crossbeam |
| `crossbeam-epoch` | `0.9.21` | `MIT OR Apache-2.0` | https://github.com/crossbeam-rs/crossbeam |
| `crossbeam-utils` | `0.8.23` | `MIT OR Apache-2.0` | https://github.com/crossbeam-rs/crossbeam |
| `crypto-common` | `0.1.7` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/traits |
| `ctr` | `0.9.2` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/block-modes |
| `data-encoding` | `2.11.1` | `MIT` | https://github.com/ia0/data-encoding |
| `deranged` | `0.5.9` | `MIT OR Apache-2.0` | https://github.com/jhpratt/deranged |
| `digest` | `0.10.7` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/traits |
| `displaydoc` | `0.2.7` | `MIT OR Apache-2.0` | https://github.com/yaahc/displaydoc |
| `either` | `1.19.0` | `MIT OR Apache-2.0` | https://github.com/rayon-rs/either |
| `embedded-io` | `0.4.0` | `MIT OR Apache-2.0` | https://github.com/embassy-rs/embedded-io |
| `embedded-io` | `0.6.1` | `MIT OR Apache-2.0` | https://github.com/rust-embedded/embedded-hal |
| `encoding_rs` | `0.8.44` | `(Apache-2.0 OR MIT) AND BSD-3-Clause` | https://github.com/hsivonen/encoding_rs |
| `env_filter` | `2.1.0` | `MIT OR Apache-2.0` | https://github.com/rust-cli/env_logger |
| `env_logger` | `0.11.12` | `MIT OR Apache-2.0` | https://github.com/rust-cli/env_logger |
| `equivalent` | `1.0.3` | `Apache-2.0 OR MIT` | https://github.com/indexmap-rs/equivalent |
| `errno` | `0.3.15` | `MIT OR Apache-2.0` | https://github.com/lambda-fairy/rust-errno |
| `fallible-iterator` | `0.3.0` | `MIT/Apache-2.0` | https://github.com/sfackler/rust-fallible-iterator |
| `fastbloom` | `0.14.1` | `MIT OR Apache-2.0` | https://github.com/tomtomwombat/fastbloom/ |
| `fastrand` | `2.5.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/fastrand |
| `fdeflate` | `0.3.7` | `MIT OR Apache-2.0` | https://github.com/image-rs/fdeflate |
| `filetime` | `0.2.30` | `MIT/Apache-2.0` | https://github.com/alexcrichton/filetime |
| `find-msvc-tools` | `0.1.16` | `MIT OR Apache-2.0` | https://github.com/rust-lang/cc-rs |
| `flate2` | `1.1.11` | `MIT OR Apache-2.0` | https://github.com/rust-lang/flate2-rs |
| `flume` | `0.12.0` | `Apache-2.0/MIT` | https://github.com/zesterer/flume |
| `fnv` | `1.0.7` | `Apache-2.0 / MIT` | https://github.com/servo/rust-fnv |
| `foldhash` | `0.2.0` | `Zlib` | https://github.com/orlp/foldhash |
| `form_urlencoded` | `1.2.3` | `MIT OR Apache-2.0` | https://github.com/servo/rust-url |
| `funty` | `2.0.0` | `MIT` | https://github.com/myrrlyn/funty |
| `futures` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs |
| `futures-channel` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs |
| `futures-core` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs |
| `futures-executor` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs |
| `futures-io` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs |
| `futures-macro` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs |
| `futures-sink` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs |
| `futures-task` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs |
| `futures-util` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs |
| `genawaiter` | `0.99.1` | `MIT` | https://github.com/whatisaphone/genawaiter |
| `genawaiter-macro` | `0.99.1` | `MIT/Apache-2.0` | https://github.com/whatisaphone/genawaiter |
| `generator` | `0.8.12` | `MIT/Apache-2.0` | https://github.com/Xudong-Huang/generator-rs.git |
| `generic-array` | `0.14.7` | `MIT` | https://github.com/fizyk20/generic-array.git |
| `getrandom` | `0.2.17` | `MIT OR Apache-2.0` | https://github.com/rust-random/getrandom |
| `getrandom` | `0.3.4` | `MIT OR Apache-2.0` | https://github.com/rust-random/getrandom |
| `getrandom` | `0.4.3` | `MIT OR Apache-2.0` | https://github.com/rust-random/getrandom |
| `ghash` | `0.5.1` | `Apache-2.0 OR MIT` | https://github.com/RustCrypto/universal-hashes |
| `gimli` | `0.33.0` | `MIT OR Apache-2.0` | https://github.com/gimli-rs/gimli |
| `glob` | `0.3.4` | `MIT OR Apache-2.0` | https://github.com/rust-lang/glob |
| `h2` | `0.4.21` | `MIT` | https://github.com/hyperium/h2 |
| `hashbrown` | `0.16.1` | `MIT OR Apache-2.0` | https://github.com/rust-lang/hashbrown |
| `hashbrown` | `0.17.2` | `MIT OR Apache-2.0` | https://github.com/rust-lang/hashbrown |
| `heck` | `0.5.0` | `MIT OR Apache-2.0` | https://github.com/withoutboats/heck |
| `hermit-abi` | `0.5.3` | `MIT OR Apache-2.0` | https://github.com/hermit-os/hermit-rs |
| `hex` | `0.4.3` | `MIT OR Apache-2.0` | https://github.com/KokaKiwi/rust-hex |
| `home` | `0.5.12` | `MIT OR Apache-2.0` | https://github.com/rust-lang/cargo |
| `http` | `1.5.0` | `MIT OR Apache-2.0` | https://github.com/hyperium/http |
| `http-body` | `1.1.0` | `MIT` | https://github.com/hyperium/http-body |
| `http-body-util` | `0.1.5` | `MIT` | https://github.com/hyperium/http-body |
| `httparse` | `1.10.1` | `MIT OR Apache-2.0` | https://github.com/seanmonstar/httparse |
| `httpdate` | `1.0.3` | `MIT OR Apache-2.0` | https://github.com/pyfisch/httpdate |
| `hyper` | `1.13.0` | `MIT` | https://github.com/hyperium/hyper |
| `hyper-rustls` | `0.27.10` | `Apache-2.0 OR ISC OR MIT` | https://github.com/rustls/hyper-rustls |
| `hyper-util` | `0.1.21` | `MIT` | https://github.com/hyperium/hyper-util |
| `iana-time-zone` | `0.1.65` | `MIT OR Apache-2.0` | https://github.com/strawlab/iana-time-zone |
| `iana-time-zone-haiku` | `0.1.2` | `MIT OR Apache-2.0` | https://github.com/strawlab/iana-time-zone |
| `icu_collator` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_collator_data` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_collections` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_locale` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_locale_core` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_locale_data` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_locale_fallback` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_locale_fallback_data` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_normalizer` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_normalizer_data` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_properties` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_properties_data` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `icu_provider` | `2.4.0` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `id-arena` | `2.3.0` | `MIT/Apache-2.0` | https://github.com/fitzgen/id-arena |
| `idna` | `1.1.0` | `MIT OR Apache-2.0` | https://github.com/servo/rust-url/ |
| `idna_adapter` | `1.2.2` | `Apache-2.0 OR MIT` | https://github.com/hsivonen/idna_adapter |
| `if-addrs` | `0.15.0` | `MIT OR BSD-3-Clause` | https://github.com/messense/if-addrs |
| `image` | `0.25.10` | `MIT OR Apache-2.0` | https://github.com/image-rs/image |
| `image-webp` | `0.2.4` | `MIT OR Apache-2.0` | https://github.com/image-rs/image-webp |
| `indexmap` | `2.14.2` | `Apache-2.0 OR MIT` | https://github.com/indexmap-rs/indexmap |
| `inout` | `0.1.4` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/utils |
| `intrusive-collections` | `0.9.7` | `Apache-2.0/MIT` | https://github.com/Amanieu/intrusive-rs |
| `io-uring` | `0.7.16` | `MIT OR Apache-2.0` | https://github.com/tokio-rs/io-uring |
| `ipnet` | `2.12.2` | `MIT OR Apache-2.0` | https://github.com/krisprice/ipnet |
| `itertools` | `0.12.1` | `MIT OR Apache-2.0` | https://github.com/rust-itertools/itertools |
| `itertools` | `0.14.0` | `MIT OR Apache-2.0` | https://github.com/rust-itertools/itertools |
| `itertools` | `0.15.0` | `MIT OR Apache-2.0` | https://github.com/rust-itertools/itertools |
| `itoa` | `1.0.19` | `MIT OR Apache-2.0` | https://github.com/dtolnay/itoa |
| `js-sys` | `0.3.107` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/js-sys |
| `lazy_static` | `1.5.1` | `MIT OR Apache-2.0` | https://github.com/rust-lang-nursery/lazy-static.rs |
| `lazycell` | `1.3.0` | `MIT/Apache-2.0` | https://github.com/indiv0/lazycell |
| `leb128fmt` | `0.1.0` | `MIT OR Apache-2.0` | https://github.com/bluk/leb128fmt |
| `libc` | `0.2.191` | `MIT OR Apache-2.0` | https://github.com/rust-lang/libc |
| `libloading` | `0.8.9` | `ISC` | https://github.com/nagisa/rust_libloading/ |
| `libm` | `0.2.16` | `MIT` | https://github.com/rust-lang/compiler-builtins |
| `linkme` | `0.3.38` | `MIT OR Apache-2.0` | https://github.com/dtolnay/linkme |
| `linkme-impl` | `0.3.38` | `MIT OR Apache-2.0` | https://github.com/dtolnay/linkme |
| `linux-raw-sys` | `0.12.1` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/sunfishcode/linux-raw-sys |
| `linux-raw-sys` | `0.4.15` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/sunfishcode/linux-raw-sys |
| `litemap` | `0.8.3` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `lock_api` | `0.4.14` | `MIT OR Apache-2.0` | https://github.com/Amanieu/parking_lot |
| `log` | `0.4.35` | `MIT OR Apache-2.0` | https://github.com/rust-lang/log |
| `loom` | `0.7.3` | `MIT` | https://github.com/tokio-rs/loom |
| `lru-slab` | `0.1.3` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/Ralith/lru-slab |
| `mach2` | `0.6.0` | `BSD-2-Clause OR MIT OR Apache-2.0` | https://github.com/JohnTitor/mach2 |
| `matchers` | `0.2.0` | `MIT` | https://github.com/hawkw/matchers |
| `matchit` | `0.8.4` | `MIT AND BSD-3-Clause` | https://github.com/ibraheemdev/matchit |
| `mdns-sd` | `0.22.0` | `Apache-2.0 OR MIT` | https://github.com/keepsimple1/mdns-sd |
| `memchr` | `2.8.3` | `Unlicense OR MIT` | https://github.com/BurntSushi/memchr |
| `memfd` | `0.6.6` | `MIT OR Apache-2.0` | https://github.com/lucab/memfd-rs |
| `memoffset` | `0.9.1` | `MIT` | https://github.com/Gilnaa/memoffset |
| `miette` | `7.6.0` | `Apache-2.0` | https://github.com/zkat/miette |
| `miette-derive` | `7.6.0` | `Apache-2.0` | https://github.com/zkat/miette |
| `mime` | `0.3.18` | `MIT OR Apache-2.0` | https://github.com/hyperium/mime |
| `minimal-lexical` | `0.2.1` | `MIT/Apache-2.0` | https://github.com/Alexhuszagh/minimal-lexical |
| `miniz_oxide` | `0.8.9` | `MIT OR Zlib OR Apache-2.0` | https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide |
| `miniz_oxide` | `0.9.1` | `MIT OR Zlib OR Apache-2.0` | https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide |
| `mio` | `1.2.5` | `MIT` | https://github.com/tokio-rs/mio |
| `moxcms` | `0.8.1` | `BSD-3-Clause OR Apache-2.0` | https://github.com/awxkee/moxcms.git |
| `multiversion_no_op` | `1.0.0` | `Apache-2.0 OR MIT` | https://github.com/hsivonen/multiversion_no_op |
| `nom` | `7.1.3` | `MIT` | https://github.com/Geal/nom |
| `nu-ansi-term` | `0.50.3` | `MIT` | https://github.com/nushell/nu-ansi-term |
| `num-bigint` | `0.4.8` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-bigint |
| `num-conv` | `0.2.2` | `MIT OR Apache-2.0` | https://github.com/jhpratt/num-conv |
| `num-integer` | `0.1.47` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-integer |
| `num-traits` | `0.2.19` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-traits |
| `object` | `0.40.0` | `Apache-2.0 OR MIT` | https://github.com/gimli-rs/object |
| `once_cell` | `1.21.4` | `MIT OR Apache-2.0` | https://github.com/matklad/once_cell |
| `opaque-debug` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/utils |
| `owo-colors` | `3.5.0` | `MIT` | https://github.com/jam1garner/owo-colors |
| `pack1` | `1.1.0` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/pack1 |
| `parking_lot` | `0.12.5` | `MIT OR Apache-2.0` | https://github.com/Amanieu/parking_lot |
| `parking_lot_core` | `0.9.12` | `MIT OR Apache-2.0` | https://github.com/Amanieu/parking_lot |
| `pastey` | `0.2.3` | `MIT OR Apache-2.0` | https://github.com/as1100k/pastey |
| `percent-encoding` | `2.3.2` | `MIT OR Apache-2.0` | https://github.com/servo/rust-url/ |
| `pin-project-lite` | `0.2.18` | `Apache-2.0 OR MIT` | https://github.com/taiki-e/pin-project-lite |
| `png` | `0.18.1` | `MIT OR Apache-2.0` | https://github.com/image-rs/image-png |
| `polling` | `3.11.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/polling |
| `polyval` | `0.6.2` | `Apache-2.0 OR MIT` | https://github.com/RustCrypto/universal-hashes |
| `postcard` | `1.2.0` | `MIT OR Apache-2.0` | https://github.com/jamesmunns/postcard |
| `potential_utf` | `0.1.6` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `powerfmt` | `0.2.1` | `MIT OR Apache-2.0` | https://github.com/jhpratt/powerfmt |
| `ppv-lite86` | `0.2.21` | `MIT OR Apache-2.0` | https://github.com/cryptocorrosion/cryptocorrosion |
| `prettyplease` | `0.2.37` | `MIT OR Apache-2.0` | https://github.com/dtolnay/prettyplease |
| `proc-macro2` | `1.0.107` | `MIT OR Apache-2.0` | https://github.com/dtolnay/proc-macro2 |
| `prost` | `0.14.6` | `Apache-2.0` | https://github.com/tokio-rs/prost |
| `prost-derive` | `0.14.6` | `Apache-2.0` | https://github.com/tokio-rs/prost |
| `pulley-interpreter` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime/tree/main/pulley |
| `pulley-macros` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime/tree/main/pulley/macros |
| `pxfm` | `0.1.30` | `BSD-3-Clause OR Apache-2.0` | https://github.com/awxkee/pxfm |
| `qrcodegen` | `1.8.0` | `MIT` | https://github.com/nayuki/QR-Code-generator |
| `quick-error` | `2.0.1` | `MIT/Apache-2.0` | http://github.com/tailhook/quick-error |
| `quinn` | `0.11.12` | `MIT OR Apache-2.0` | https://github.com/quinn-rs/quinn |
| `quinn-proto` | `0.11.19` | `MIT OR Apache-2.0` | https://github.com/quinn-rs/quinn |
| `quinn-udp` | `0.5.16` | `MIT OR Apache-2.0` | https://github.com/quinn-rs/quinn |
| `quote` | `1.0.47` | `MIT OR Apache-2.0` | https://github.com/dtolnay/quote |
| `r-efi` | `5.3.0` | `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | https://github.com/r-efi/r-efi |
| `r-efi` | `6.0.0` | `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | https://github.com/r-efi/r-efi |
| `radium` | `0.7.0` | `MIT` | https://github.com/bitvecto-rs/radium |
| `rand` | `0.10.4` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand |
| `rand` | `0.8.8` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand |
| `rand` | `0.9.5` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand |
| `rand_chacha` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand |
| `rand_chacha` | `0.9.0` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand |
| `rand_core` | `0.10.1` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand_core |
| `rand_core` | `0.6.4` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand |
| `rand_core` | `0.9.5` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand |
| `rand_pcg` | `0.10.3` | `MIT OR Apache-2.0` | https://github.com/rust-random/rngs |
| `rand_pcg` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand |
| `rapidhash` | `4.5.1` | `MIT OR Apache-2.0` | https://github.com/hoxxep/rapidhash |
| `redox_syscall` | `0.5.18` | `MIT` | https://gitlab.redox-os.org/redox-os/syscall |
| `regalloc2` | `0.15.3` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/regalloc2 |
| `regex` | `1.13.2` | `MIT OR Apache-2.0` | https://github.com/rust-lang/regex |
| `regex-automata` | `0.4.19` | `MIT OR Apache-2.0` | https://github.com/rust-lang/regex |
| `regex-syntax` | `0.8.12` | `MIT OR Apache-2.0` | https://github.com/rust-lang/regex |
| `reqwest` | `0.12.28` | `MIT OR Apache-2.0` | https://github.com/seanmonstar/reqwest |
| `ring` | `0.17.14` | `Apache-2.0 AND ISC` | https://github.com/briansmith/ring |
| `roaring` | `0.11.5` | `MIT OR Apache-2.0` | https://github.com/RoaringBitmap/roaring-rs |
| `rustc-demangle` | `0.1.28` | `MIT/Apache-2.0` | https://github.com/rust-lang/rustc-demangle |
| `rustc-hash` | `1.1.0` | `Apache-2.0/MIT` | https://github.com/rust-lang-nursery/rustc-hash |
| `rustc-hash` | `2.1.3` | `Apache-2.0 OR MIT` | https://github.com/rust-lang/rustc-hash |
| `rustc_version` | `0.4.1` | `MIT OR Apache-2.0` | https://github.com/djc/rustc-version-rs |
| `rustc_version_runtime` | `0.3.0` | `MIT` | https://github.com/seppo0010/rustc-version-runtime-rs |
| `rustix` | `0.38.44` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/rustix |
| `rustix` | `1.1.6` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/rustix |
| `rustls` | `0.23.46` | `Apache-2.0 OR ISC OR MIT` | https://github.com/rustls/rustls |
| `rustls-pki-types` | `1.16.0` | `MIT OR Apache-2.0` | https://github.com/rustls/pki-types |
| `rustls-webpki` | `0.103.17` | `ISC` | https://github.com/rustls/webpki |
| `rustversion` | `1.0.23` | `MIT OR Apache-2.0` | https://github.com/dtolnay/rustversion |
| `ryu` | `1.0.23` | `Apache-2.0 OR BSL-1.0` | https://github.com/dtolnay/ryu |
| `scoped-tls` | `1.0.1` | `MIT/Apache-2.0` | https://github.com/alexcrichton/scoped-tls |
| `scopeguard` | `1.2.0` | `MIT OR Apache-2.0` | https://github.com/bluss/scopeguard |
| `semver` | `1.0.28` | `MIT OR Apache-2.0` | https://github.com/dtolnay/semver |
| `serde` | `1.0.229` | `MIT OR Apache-2.0` | https://github.com/serde-rs/serde |
| `serde_core` | `1.0.229` | `MIT OR Apache-2.0` | https://github.com/serde-rs/serde |
| `serde_derive` | `1.0.229` | `MIT OR Apache-2.0` | https://github.com/serde-rs/serde |
| `serde_json` | `1.0.154` | `MIT OR Apache-2.0` | https://github.com/serde-rs/json |
| `serde_path_to_error` | `0.1.20` | `MIT OR Apache-2.0` | https://github.com/dtolnay/path-to-error |
| `serde_spanned` | `1.1.3` | `MIT OR Apache-2.0` | https://github.com/toml-rs/toml |
| `serde_urlencoded` | `0.7.1` | `MIT/Apache-2.0` | https://github.com/nox/serde_urlencoded |
| `sha1` | `0.10.7` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/hashes |
| `sha1_smol` | `1.0.1` | `BSD-3-Clause` | https://github.com/mitsuhiko/sha1-smol |
| `sha2` | `0.10.9` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/hashes |
| `sharded-slab` | `0.1.7` | `MIT` | https://github.com/hawkw/sharded-slab |
| `shlex` | `1.3.0` | `MIT OR Apache-2.0` | https://github.com/comex/rust-shlex |
| `shlex` | `2.0.1` | `MIT OR Apache-2.0` | https://github.com/comex/rust-shlex |
| `shuttle` | `0.8.1` | `Apache-2.0` | https://github.com/awslabs/shuttle |
| `signal-hook-registry` | `1.4.8` | `MIT OR Apache-2.0` | https://github.com/vorner/signal-hook |
| `simd-adler32` | `0.3.10` | `MIT` | https://github.com/mcountryman/simd-adler32 |
| `simdutf8` | `0.1.5` | `MIT OR Apache-2.0` | https://github.com/rusticstuff/simdutf8 |
| `simsimd` | `6.5.16` | `Apache-2.0` | https://github.com/ashvardanian/SimSIMD |
| `siphasher` | `1.0.4` | `MIT OR Apache-2.0` | https://github.com/jedisct1/rust-siphash |
| `slab` | `0.4.12` | `MIT` | https://github.com/tokio-rs/slab |
| `smallvec` | `1.16.6` | `MIT OR Apache-2.0` | https://github.com/smallvec/smallvec |
| `socket-pktinfo` | `0.4.2` | `MIT` | https://github.com/pixsper/socket-pktinfo |
| `socket2` | `0.6.5` | `MIT OR Apache-2.0` | https://github.com/rust-lang/socket2 |
| `softaes` | `0.1.8` | `MIT` | https://github.com/jedisct1/rust-softaes |
| `spin` | `0.9.9` | `MIT` | https://github.com/mvdnes/spin-rs.git |
| `stable_deref_trait` | `1.2.1` | `MIT OR Apache-2.0` | https://github.com/storyyeller/stable_deref_trait |
| `strum` | `0.26.3` | `MIT` | https://github.com/Peternator7/strum |
| `strum_macros` | `0.26.4` | `MIT` | https://github.com/Peternator7/strum |
| `subtle` | `2.6.1` | `BSD-3-Clause` | https://github.com/dalek-cryptography/subtle |
| `symlink` | `0.1.0` | `MIT/Apache-2.0` | https://gitlab.com/chris-morgan/symlink |
| `syn` | `2.0.119` | `MIT OR Apache-2.0` | https://github.com/dtolnay/syn |
| `syn` | `3.0.10` | `MIT OR Apache-2.0` | https://github.com/dtolnay/syn |
| `sync_wrapper` | `1.0.2` | `Apache-2.0` | https://github.com/Actyx/sync_wrapper |
| `synstructure` | `0.14.0` | `MIT` | https://github.com/mystor/synstructure |
| `tap` | `1.0.1` | `MIT` | https://github.com/myrrlyn/tap |
| `tar` | `0.4.46` | `MIT OR Apache-2.0` | https://github.com/composefs/tar-rs |
| `target-lexicon` | `0.13.6` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/target-lexicon |
| `tempfile` | `3.27.0` | `MIT OR Apache-2.0` | https://github.com/Stebalien/tempfile |
| `termcolor` | `1.4.1` | `Unlicense OR MIT` | https://github.com/BurntSushi/termcolor |
| `thiserror` | `2.0.21` | `MIT OR Apache-2.0` | https://github.com/dtolnay/thiserror |
| `thiserror-impl` | `2.0.21` | `MIT OR Apache-2.0` | https://github.com/dtolnay/thiserror |
| `thread_local` | `1.1.10` | `MIT OR Apache-2.0` | https://github.com/Amanieu/thread_local-rs |
| `time` | `0.3.55` | `MIT OR Apache-2.0` | https://github.com/time-rs/time |
| `time-core` | `0.1.9` | `MIT OR Apache-2.0` | https://github.com/time-rs/time |
| `time-macros` | `0.2.32` | `MIT OR Apache-2.0` | https://github.com/time-rs/time |
| `tinystr` | `0.8.5` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `tinyvec` | `1.13.3` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/tinyvec |
| `tokio` | `1.54.1` | `MIT` | https://github.com/tokio-rs/tokio |
| `tokio-macros` | `2.7.2` | `MIT` | https://github.com/tokio-rs/tokio |
| `tokio-rustls` | `0.26.6` | `MIT OR Apache-2.0` | https://github.com/rustls/tokio-rustls |
| `tokio-tungstenite` | `0.29.0` | `MIT` | https://github.com/snapview/tokio-tungstenite |
| `tokio-util` | `0.7.20` | `MIT` | https://github.com/tokio-rs/tokio |
| `toml` | `1.2.3+spec-1.1.0` | `MIT OR Apache-2.0` | https://github.com/toml-rs/toml |
| `toml_datetime` | `1.1.3+spec-1.1.0` | `MIT OR Apache-2.0` | https://github.com/toml-rs/toml |
| `toml_edit` | `0.25.21+spec-1.1.0` | `MIT OR Apache-2.0` | https://github.com/toml-rs/toml |
| `toml_parser` | `1.1.7+spec-1.1.0` | `MIT OR Apache-2.0` | https://github.com/toml-rs/toml |
| `toml_writer` | `1.2.0+spec-1.1.0` | `MIT OR Apache-2.0` | https://github.com/toml-rs/toml |
| `tower` | `0.5.3` | `MIT` | https://github.com/tower-rs/tower |
| `tower-http` | `0.6.11` | `MIT` | https://github.com/tower-rs/tower-http |
| `tower-layer` | `0.3.3` | `MIT` | https://github.com/tower-rs/tower |
| `tower-service` | `0.3.3` | `MIT` | https://github.com/tower-rs/tower |
| `tracing` | `0.1.44` | `MIT` | https://github.com/tokio-rs/tracing |
| `tracing-appender` | `0.2.5` | `MIT` | https://github.com/tokio-rs/tracing |
| `tracing-attributes` | `0.1.31` | `MIT` | https://github.com/tokio-rs/tracing |
| `tracing-core` | `0.1.36` | `MIT` | https://github.com/tokio-rs/tracing |
| `tracing-log` | `0.2.0` | `MIT` | https://github.com/tokio-rs/tracing |
| `tracing-subscriber` | `0.3.23` | `MIT` | https://github.com/tokio-rs/tracing |
| `try-lock` | `0.2.5` | `MIT` | https://github.com/seanmonstar/try-lock |
| `tungstenite` | `0.29.0` | `MIT OR Apache-2.0` | https://github.com/snapview/tungstenite-rs |
| `turso` | `0.8.4` | `MIT` | https://github.com/tursodatabase/turso |
| `turso_core` | `0.8.4` | `MIT` | https://github.com/tursodatabase/turso |
| `turso_ext` | `0.8.4` | `MIT` | https://github.com/tursodatabase/turso |
| `turso_macros` | `0.8.4` | `MIT` | https://github.com/tursodatabase/turso |
| `turso_parser` | `0.8.4` | `MIT` | https://github.com/tursodatabase/turso |
| `turso_sdk_kit` | `0.8.4` | `MIT` | https://github.com/tursodatabase/turso |
| `turso_sdk_kit_macros` | `0.8.4` | `MIT` | https://github.com/tursodatabase/turso |
| `turso_sync_engine` | `0.8.4` | `MIT` | https://github.com/tursodatabase/turso |
| `turso_sync_sdk_kit` | `0.8.4` | `MIT` | https://github.com/tursodatabase/turso |
| `twox-hash` | `2.1.5` | `MIT` | https://github.com/shepmaster/twox-hash |
| `typenum` | `1.20.1` | `MIT OR Apache-2.0` | https://github.com/paholg/typenum |
| `uncased` | `0.9.10` | `MIT OR Apache-2.0` | https://github.com/SergioBenitez/uncased |
| `unicode-ident` | `1.0.27` | `(MIT OR Apache-2.0) AND Unicode-3.0` | https://github.com/dtolnay/unicode-ident |
| `unicode-width` | `0.1.14` | `MIT OR Apache-2.0` | https://github.com/unicode-rs/unicode-width |
| `universal-hash` | `0.5.1` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/traits |
| `untrusted` | `0.9.0` | `ISC` | https://github.com/briansmith/untrusted |
| `url` | `2.5.9` | `MIT OR Apache-2.0` | https://github.com/servo/rust-url |
| `utf16_iter` | `1.1.0` | `Apache-2.0 OR MIT` | https://github.com/hsivonen/utf16_iter |
| `utf8_iter` | `1.1.0` | `Apache-2.0 OR MIT` | https://github.com/hsivonen/utf8_iter |
| `utf_types` | `1.0.0` | `Apache-2.0 OR MIT` | https://github.com/hsivonen/utf_types |
| `uuid` | `1.29.3` | `Apache-2.0 OR MIT` | https://github.com/uuid-rs/uuid |
| `valuable` | `0.1.1` | `MIT` | https://github.com/tokio-rs/valuable |
| `version_check` | `0.9.5` | `MIT/Apache-2.0` | https://github.com/SergioBenitez/version_check |
| `want` | `0.3.2` | `MIT` | https://github.com/seanmonstar/want |
| `wasi` | `0.11.1+wasi-snapshot-preview1` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasi |
| `wasip2` | `1.0.4+wasi-0.2.12` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasi-rs |
| `wasm-bindgen` | `0.2.130` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen |
| `wasm-bindgen-futures` | `0.4.80` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/futures |
| `wasm-bindgen-macro` | `0.2.130` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/macro |
| `wasm-bindgen-macro-support` | `0.2.130` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/main/crates/macro-support |
| `wasm-bindgen-shared` | `0.2.130` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/shared |
| `wasm-encoder` | `0.263.0` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasm-tools/tree/main/crates/wasm-encoder |
| `wasm-metadata` | `0.263.0` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasm-tools/tree/main/crates/wasm-metadata |
| `wasmparser` | `0.263.0` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasm-tools/tree/main/crates/wasmparser |
| `wasmprinter` | `0.263.0` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasm-tools/tree/main/crates/wasmprinter |
| `wasmtime` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `wasmtime-environ` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `wasmtime-internal-component-macro` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `wasmtime-internal-component-util` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `wasmtime-internal-core` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://crates.io/crates/wasmtime-internal-core |
| `wasmtime-internal-cranelift` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `wasmtime-internal-fiber` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `wasmtime-internal-jit-debug` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `wasmtime-internal-jit-icache-coherence` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `wasmtime-internal-unwinder` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `wasmtime-internal-versioned-export-macros` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `wasmtime-internal-wit-bindgen` | `51.0.0` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |
| `web-sys` | `0.3.107` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/web-sys |
| `web-time` | `1.1.0` | `MIT OR Apache-2.0` | https://github.com/daxpedda/web-time |
| `webpki-roots` | `1.0.12` | `CDLA-Permissive-2.0` | https://github.com/rustls/webpki-roots |
| `which` | `4.4.2` | `MIT` | https://github.com/harryfei/which-rs.git |
| `winapi-util` | `0.1.11` | `Unlicense OR MIT` | https://github.com/BurntSushi/winapi-util |
| `windows-core` | `0.100.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-core` | `0.62.2` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-implement` | `0.100.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-implement` | `0.60.2` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-interface` | `0.100.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-interface` | `0.59.3` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-link` | `0.100.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-link` | `0.2.1` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-result` | `0.100.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-result` | `0.4.1` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-strings` | `0.100.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-strings` | `0.5.1` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-sys` | `0.52.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-sys` | `0.59.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-sys` | `0.61.2` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows-targets` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows_aarch64_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows_aarch64_msvc` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows_i686_gnu` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows_i686_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows_i686_msvc` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows_x86_64_gnu` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows_x86_64_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `windows_x86_64_msvc` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |
| `winnow` | `1.0.5` | `MIT` | https://github.com/winnow-rs/winnow |
| `wit-bindgen` | `0.57.1` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wit-bindgen |
| `wit-component` | `0.263.0` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasm-tools/tree/main/crates/wit-component |
| `wit-parser` | `0.263.0` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasm-tools/tree/main/crates/wit-parser |
| `write16` | `1.0.0` | `Apache-2.0 OR MIT` | https://github.com/hsivonen/write16 |
| `writeable` | `0.6.4` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `wyz` | `0.5.1` | `MIT` | https://github.com/myrrlyn/wyz |
| `yoke` | `0.8.4` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `yoke-derive` | `0.8.4` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `zerocopy` | `0.8.66` | `BSD-2-Clause OR Apache-2.0 OR MIT` | https://github.com/google/zerocopy |
| `zerocopy-derive` | `0.8.66` | `BSD-2-Clause OR Apache-2.0 OR MIT` | https://github.com/google/zerocopy |
| `zerofrom` | `0.1.8` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `zerofrom-derive` | `0.1.8` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `zeroize` | `1.9.2` | `Apache-2.0 OR MIT` | https://github.com/RustCrypto/utils |
| `zerotrie` | `0.2.5` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `zerovec` | `0.11.9` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `zerovec-derive` | `0.11.7` | `Unicode-3.0` | https://github.com/unicode-org/icu4x |
| `zlib-rs` | `0.6.9` | `Zlib` | https://github.com/trifectatechfoundation/zlib-rs |
| `zmij` | `1.0.23` | `MIT` | https://github.com/dtolnay/zmij |
| `zune-core` | `0.5.3` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/etemesi254/zune-image |
| `zune-jpeg` | `0.5.15` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/etemesi254/zune-image/tree/dev/crates/zune-jpeg |

### Crate-Specific Notices & Attributions

#### `ring` (`Apache-2.0 AND ISC` + BoringSSL / OpenSSL / SSLeay)

```text
*ring* uses an "ISC" license, like BoringSSL used to use, for new code
files. See LICENSE-other-bits for the text of that license.

See LICENSE-BoringSSL for code that was sourced from BoringSSL under the
Apache 2.0 license. Some code that was sourced from BoringSSL under the ISC
license. In each case, the license info is at the top of the file.

See src/polyfill/once_cell/LICENSE-APACHE and src/polyfill/once_cell/LICENSE-MIT
for the license to code that was sourced from the once_cell project.

--- LICENSE-other-bits ---
Copyright 2015-2025 Brian Smith.

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY
SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION
OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN
CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

--- LICENSE-BoringSSL ---
Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright [yyyy] [name of copyright owner]

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.


Licenses for support code
-------------------------

Parts of the TLS test suite are under the Go license. This code is not included
in BoringSSL (i.e. libcrypto and libssl) when compiled, however, so
distributing code linked against BoringSSL does not trigger this license:

Copyright (c) 2009 The Go Authors. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

   * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above
copyright notice, this list of conditions and the following disclaimer
in the documentation and/or other materials provided with the
distribution.
   * Neither the name of Google Inc. nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.


BoringSSL uses the Chromium test infrastructure to run a continuous build,
trybots etc. The scripts which manage this, and the script for generating build
metadata, are under the Chromium license. Distributing code linked against
BoringSSL does not trigger this license.

Copyright 2015 The Chromium Authors. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

   * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above
copyright notice, this list of conditions and the following disclaimer
in the documentation and/or other materials provided with the
distribution.
   * Neither the name of Google Inc. nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

#### `cfg_block` (`LICENSE` — Apache-2.0)

```text
Copyright 2022 Trevor Gross

Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    http://www.apache.org/licenses/LICENSE-2.0

Unless required by applicable law or agreed to in writing, software
distributed under the License is distributed on an "AS IS" BASIS,
WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
See the License for the specific language governing permissions and
limitations under the License.
```

#### cfg_aliases 0.2.2 (`NOTICES.md`)

```text
# 3rd Party Notices

The `cfg_aliases!` macro uses a lot of the code from [`tectonic_cfg_support::target_cfg!`] macro which is under the following license:

[`tectonic_cfg_support::target_cfg!`]: https://github.com/tectonic-typesetting/tectonic/blob/f2439b936470ad27bdf92882064bc4702ee01899/cfg_support/src/lib.rs#L166

    tectonic_cfg_support is licensed under the MIT License.

    Permission is hereby granted, free of charge, to any person obtaining a copy
    of this software and associated documentation files (the “Software”), to deal
    in the Software without restriction, including without limitation the rights
    to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
    copies of the Software, and to permit persons to whom the Software is
    furnished to do so, subject to the following conditions:

    The above copyright notice and this permission notice shall be included in all
    copies or substantial portions of the Software.

    THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
    IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
    FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
    AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
    LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
    OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
    SOFTWARE.
---
```

#### shuttle 0.8.1 (`NOTICE`)

```text
Shuttle
Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
```

### Dependency License Texts

#### Apache License, Version 2.0 (with LLVM Exception)

```text
Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright [yyyy] [name of copyright owner]

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.


--- LLVM Exceptions to the Apache 2.0 License ----

As an exception, if, as a result of your compiling your source code, portions
of this Software are embedded into an Object form of such source code, you
may redistribute such embedded portions in such Object form without complying
with the conditions of Sections 4(a), 4(b) and 4(d) of the License.

In addition, if you combine or link compiled forms of this Software with
software that is licensed under the GPLv2 ("Combined Software") and if a
court of competent jurisdiction determines that the patent provision (Section
3), the indemnity provision (Section 9) or other Section of the License
conflicts with the conditions of the GPLv2, you may retroactively and
prospectively choose to deem waived or otherwise exclude such Section(s) of
the License, but only in their entirety and only with respect to the Combined
Software.
```

#### MIT License

```text
Permission is hereby granted, free of charge, to any
person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the
Software without restriction, including without
limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice
shall be included in all copies or substantial portions
of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
```

#### BSD 3-Clause License

```text
Copyright (c) 2016-2017 Isis Agora Lovecruft, Henry de Valence. All rights reserved.
Copyright (c) 2016-2024 Isis Agora Lovecruft. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

1. Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

#### ISC License

```text
// Copyright 2015-2016 Brian Smith.
//
// Permission to use, copy, modify, and/or distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHORS DISCLAIM ALL WARRANTIES
// WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHORS BE LIABLE FOR
// ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
// WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
// ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
// OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
```

#### zlib License

```text
zlib License

(C) zune-image developers

This software is provided 'as-is', without any express or implied
warranty. In no event will the authors be held liable for any damages
arising from the use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not
   claim that you wrote the original software. If you use this software
   in a product, an acknowledgment in the product documentation would be
   appreciated but is not required.
2. Altered source versions must be plainly marked as such, and must not be
   misrepresented as being the original software.
3. This notice may not be removed or altered from any source distribution.
```

#### Unicode License v3 (`Unicode-3.0`)

```text
UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 2020-2024 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.

SPDX-License-Identifier: Unicode-3.0

—

Portions of ICU4X may have been adapted from ICU4C and/or ICU4J.
ICU 1.8.1 to ICU 57.1 © 1995-2016 International Business Machines Corporation and others.
```

#### Community Data License Agreement — Permissive, Version 2.0 (`CDLA-Permissive-2.0`)

```text
# Community Data License Agreement - Permissive - Version 2.0

This is the Community Data License Agreement - Permissive, Version
2.0 (the "agreement"). Data Provider(s) and Data Recipient(s) agree
as follows:

## 1. Provision of the Data

1.1. A Data Recipient may use, modify, and share the Data made
available by Data Provider(s) under this agreement if that Data
Recipient follows the terms of this agreement.

1.2. This agreement does not impose any restriction on a Data
Recipient's use, modification, or sharing of any portions of the
Data that are in the public domain or that may be used, modified,
or shared under any other legal exception or limitation.

## 2. Conditions for Sharing Data

2.1. A Data Recipient may share Data, with or without modifications, so
long as the Data Recipient makes available the text of this agreement
with the shared Data.

## 3. No Restrictions on Results

3.1. This agreement does not impose any restriction or obligations
with respect to the use, modification, or sharing of Results.

## 4. No Warranty; Limitation of Liability

4.1. All Data Recipients receive the Data subject to the following
terms:

THE DATA IS PROVIDED ON AN "AS IS" BASIS, WITHOUT REPRESENTATIONS,
WARRANTIES OR CONDITIONS OF ANY KIND, EITHER EXPRESS OR IMPLIED
INCLUDING, WITHOUT LIMITATION, ANY WARRANTIES OR CONDITIONS OF TITLE,
NON-INFRINGEMENT, MERCHANTABILITY OR FITNESS FOR A PARTICULAR PURPOSE.

NO DATA PROVIDER SHALL HAVE ANY LIABILITY FOR ANY DIRECT, INDIRECT,
INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING
WITHOUT LIMITATION LOST PROFITS), HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE DATA OR RESULTS,
EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGES.

## 5. Definitions

5.1. "Data" means the material received by a Data Recipient under
this agreement.

5.2. "Data Provider" means any person who is the source of Data
provided under this agreement and in reliance on a Data Recipient's
agreement to its terms.

5.3. "Data Recipient" means any person who receives Data directly
or indirectly from a Data Provider and agrees to the terms of this
agreement.

5.4. "Results" means any outcome obtained by computational analysis
of Data, including for example machine learning models and models'
insights.
```

<!-- END GENERATED DEPENDENCY NOTICES -->
