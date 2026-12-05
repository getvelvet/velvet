# Third-Party Notices

Velvet's own code ships under two licenses:

- **Applications and core engine:** the [GNU Affero General Public License v3.0 only](../../LICENSE) (`AGPL-3.0-only`). That covers everything not listed in the next bullet, including `velvet-brain` and the other workspace crates, the provider plugins in `plugins/`, the TV engine, the Android shell, and the Web Remote.
- **Wire protocol and plugin ABI:** the [MIT License](LICENSE-MIT) for [`crates/velvet-proto/`](../../crates/velvet-proto/LICENSE) and [`wit/`](../../wit/LICENSE), so independent clients and plugins can build on them under a license of their choice.

Neither license grants rights to the Velvet name, the Notched Swatch mark, or other brand assets; see [TRADEMARK.md](TRADEMARK.md).

This repository vendors or bundles the following third-party source libraries, generated runtime code, and font assets, each governed by its respective license. All of them are compatible with distributing Velvet under `AGPL-3.0-only` (and with the MIT-licensed protocol crate, which uses none of them):

- **Clay** (zlib/libpng) and **`stb_truetype` / `stb_image_write`** (MIT or Unlicense) are permissive and GPL-compatible.
- **Goose runtime** (Apache-2.0) can be combined into GPLv3-family works, including AGPLv3; its full license text stays with the generated code in [`GOOSE-LICENSE`](../../crates/velvet-ranker/generated/GOOSE-LICENSE).
- **Fraunces, Plus Jakarta Sans, JetBrains Mono, Inter, Newsreader, and Noto Sans** (SIL OFL 1.1) may be bundled with software under any license, as long as the fonts aren't sold on their own.

## Summary

| Component | Version / Ref | Location | License | Scope |
| :--- | :--- | :--- | :--- | :--- |
| Clay | `0.14` | [`client-tv/engine/deps/clay.h`](../../client-tv/engine/deps/clay.h) | zlib/libpng | Shipped in TV engine & simulator |
| `stb_truetype` | `1.28` | [`client-tv/engine/deps/stb_truetype.h`](../../client-tv/engine/deps/stb_truetype.h) | MIT or Public Domain (Unlicense) | Host-only build/simulator tool (excluded from Android `.so`) |
| `stb_image_write` | `1.19` | [`client-tv/engine/deps/stb_image_write.h`](../../client-tv/engine/deps/stb_image_write.h) | MIT or Public Domain (Unlicense) | Host-only simulator PNG output |
| Goose Runtime / Compiler | Runtime `ce832afee04f` / Compiler `96bc6e2` | [`crates/velvet-ranker/generated/ranker_goose.c`](../../crates/velvet-ranker/generated/ranker_goose.c) | Apache-2.0 | Compiled into `velvet-ranker` |
| Fraunces | `1.000` (`SOFT=100`, `opsz=72`) | `client-tv/engine/assets/Fraunces-SoftSemiBold.ttf`, `client-tv/webos/fonts/fraunces-soft-semibold.woff2`, `web-remote/fonts/fraunces-variable.woff2`, `site/public/assets/fonts/fraunces-variable.woff2` | SIL OFL 1.1 | Brand display, wordmark, and editorial titles across TV engine, webOS, Web Remote, and `getvelvet.tv` |
| Plus Jakarta Sans | `2.7` | `client-tv/engine/assets/PlusJakartaSans-{Regular,SemiBold,Bold}.ttf`, `client-tv/android/app/src/main/assets/fonts/PlusJakartaSans-{Regular,SemiBold}.ttf`, `client-tv/webos/fonts/plus-jakarta-sans-*.woff2`, `web-remote/fonts/plus-jakarta-sans-variable.woff2`, `site/public/assets/fonts/plus-jakarta-sans-variable.woff2` | SIL OFL 1.1 | Primary UI & display typeface across TV, webOS, Web Remote, and `getvelvet.tv` |
| JetBrains Mono | `2.304` | `client-tv/engine/assets/JetBrainsMono-Medium.ttf`, `client-tv/android/app/src/main/assets/fonts/JetBrainsMono-Medium.ttf`, `client-tv/webos/fonts/jetbrains-mono-medium.woff2`, `web-remote/fonts/jetbrains-mono-variable.woff2`, `site/public/assets/fonts/jetbrains-mono-variable.woff2` | SIL OFL 1.1 | Tabular clocks, timecodes, pair codes, and technical copy |
| Inter | `4.1` (variable subset) | `web-remote/fonts/inter-variable.woff2` | SIL OFL 1.1 | Retained legacy Web Remote font asset |
| Newsreader | `1.003` | `web-remote/fonts/newsreader-regular.woff2` | SIL OFL 1.1 | Retained legacy Web Remote font asset |
| Noto Sans | `2.015` | `client-tv/android/app/src/main/assets/fonts/NotoSans-{Regular,Medium,MediumItalic,Bold,BoldItalic}.ttf`, `client-tv/webos/fonts/noto-sans-*.woff2`, `web-remote/fonts/noto-sans-*.woff2` | SIL OFL 1.1 | Android subtitles, webOS caption/script fallback, Web Remote script fallback |

---

## Vendored Libraries & Generated Code

### Clay v0.14

- **Files:** [`client-tv/engine/deps/clay.h`](../../client-tv/engine/deps/clay.h)
- **Copyright:** `Copyright (c) 2024 Nic Barker`
- **License:** zlib/libpng License (reproduced in [License Texts](#license-texts) below and embedded at the bottom of [`client-tv/engine/deps/clay.h`](../../client-tv/engine/deps/clay.h))
- **Usage:** Layout engine compiled into both `libvelvet_engine.so` (Android TV / Fire TV) and `velvet-sim` (Linux headless simulator).

### stb_truetype v1.28

- **Files:** [`client-tv/engine/deps/stb_truetype.h`](../../client-tv/engine/deps/stb_truetype.h)
- **Copyright:** `Copyright (c) 2017 Sean Barrett` (authored 2009–2021 by Sean Barrett / RAD Game Tools)
- **License:** Dual-licensed under the MIT License or Public Domain (Unlicense) (full text embedded at the bottom of [`client-tv/engine/deps/stb_truetype.h`](../../client-tv/engine/deps/stb_truetype.h))
- **Usage:** Host-only build and simulator tool (`velvet-bake-atlas` and `velvet-sim`). Excluded from Android `.so` builds via `-DVELVET_NO_STB_TRUETYPE`.

### stb_image_write v1.19

- **Files:** [`client-tv/engine/deps/stb_image_write.h`](../../client-tv/engine/deps/stb_image_write.h)
- **Copyright:** `Copyright (c) 2017 Sean Barrett`
- **License:** Dual-licensed under the MIT License or Public Domain (Unlicense) (full text embedded at the bottom of [`client-tv/engine/deps/stb_image_write.h`](../../client-tv/engine/deps/stb_image_write.h))
- **Usage:** Host-only PNG output in `velvet-sim`; not compiled into Android targets.

### Goose Runtime (`ce832afee04f`) & Compiler (`96bc6e2`)

- **Upstream:** `aardappel/goose`
- **Files:** [`crates/velvet-ranker/generated/ranker_goose.c`](../../crates/velvet-ranker/generated/ranker_goose.c), [`crates/velvet-ranker/generated/GOOSE-LICENSE`](../../crates/velvet-ranker/generated/GOOSE-LICENSE)
- **License:** Apache License, Version 2.0 (full license text in [`crates/velvet-ranker/generated/GOOSE-LICENSE`](../../crates/velvet-ranker/generated/GOOSE-LICENSE))
- **Usage:** Pre-emitted C kernel and embedded Goose runtime headers compiled via `cc` into `crates/velvet-ranker`.

---

## Bundled Fonts

All bundled fonts are licensed under the **SIL Open Font License, Version 1.1**. The full SIL OFL 1.1 license text is reproduced in [License Texts](#license-texts) below (and also kept in [`web-remote/fonts/Inter-OFL.txt`](../../web-remote/fonts/Inter-OFL.txt)).

### Fraunces v1.000

- **Files:**
  - `client-tv/engine/assets/Fraunces-SoftSemiBold.ttf`
  - `client-tv/webos/fonts/fraunces-soft-semibold.woff2`
  - `web-remote/fonts/fraunces-variable.woff2`
  - `site/public/assets/fonts/fraunces-variable.woff2`
- **Copyright:** `Copyright 2020 The Fraunces Project Authors (https://github.com/undercasetype/Fraunces)`
- **License:** SIL Open Font License, Version 1.1 ([`web-remote/fonts/Fraunces-OFL.txt`](../../web-remote/fonts/Fraunces-OFL.txt))

### Plus Jakarta Sans v2.7

- **Files:**
  - `client-tv/engine/assets/PlusJakartaSans-{Regular,SemiBold,Bold}.ttf`
  - `client-tv/android/app/src/main/assets/fonts/PlusJakartaSans-{Regular,SemiBold}.ttf`
  - `client-tv/webos/fonts/plus-jakarta-sans-*.woff2`
  - `web-remote/fonts/plus-jakarta-sans-variable.woff2`
  - `site/public/assets/fonts/plus-jakarta-sans-variable.woff2`
- **Copyright:** `Copyright 2020 The Plus Jakarta Sans Project Authors (https://github.com/tokotype/PlusJakartaSans)`
- **License:** SIL Open Font License, Version 1.1

### JetBrains Mono v2.304

- **Files:**
  - `client-tv/engine/assets/JetBrainsMono-Medium.ttf`
  - `client-tv/android/app/src/main/assets/fonts/JetBrainsMono-Medium.ttf`
  - `client-tv/webos/fonts/jetbrains-mono-medium.woff2`
  - `web-remote/fonts/jetbrains-mono-variable.woff2`
  - `site/public/assets/fonts/jetbrains-mono-variable.woff2`
- **Copyright:** `Copyright 2020 The JetBrains Mono Project Authors (https://github.com/JetBrains/JetBrainsMono)`
- **License:** SIL Open Font License, Version 1.1

### Inter 4.1 (variable subset)

- **Files:** `web-remote/fonts/inter-variable.woff2`
- **Copyright:** `Copyright (c) 2016 The Inter Project Authors (https://github.com/rsms/inter)`
- **License:** SIL Open Font License, Version 1.1 ([`web-remote/fonts/Inter-OFL.txt`](../../web-remote/fonts/Inter-OFL.txt))

### Newsreader v1.003

- **Files:**
  - `web-remote/fonts/newsreader-regular.woff2`
- **Copyright:** `Copyright 2020 The Newsreader Project Authors (http://github.com/productiontype/Newsreader)`
- **License:** SIL Open Font License, Version 1.1

### Noto Sans v2.015

- **Files:**
  - `client-tv/android/app/src/main/assets/fonts/NotoSans-Regular.ttf`
  - `client-tv/android/app/src/main/assets/fonts/NotoSans-Medium.ttf`
  - `client-tv/android/app/src/main/assets/fonts/NotoSans-MediumItalic.ttf`
  - `client-tv/android/app/src/main/assets/fonts/NotoSans-Bold.ttf`
  - `client-tv/android/app/src/main/assets/fonts/NotoSans-BoldItalic.ttf`
  - `client-tv/webos/fonts/noto-sans-*.woff2`
  - `web-remote/fonts/noto-sans-*.woff2`
- **Copyright:** `Copyright 2022 The Noto Project Authors (https://github.com/notofonts/latin-greek-cyrillic)`
- **License:** SIL Open Font License, Version 1.1

---

## Additional Notes

- **Android APK packaging:** `velvet-tv.apk` bundles `LICENSE` (AGPL-3.0-only), `LICENSE-MIT`, and `THIRD_PARTY_NOTICES.md` under `assets/licenses/`. Release tarballs and the container image (`/usr/share/velvet/`) carry the same files plus `GOOSE-LICENSE`.
- **Navigation sound effects:** The bundled WAV files in `client-tv/android/app/src/main/res/raw/nav_*.wav` are procedurally synthesized in-repo by [`scripts/generate-nav-sounds.py`](../../scripts/generate-nav-sounds.py) and contain no third-party audio samples.
- **Package-managed dependencies:** External Rust, Android/Kotlin, and MoonBit dependencies resolved at build time carry their own licenses as declared in [`Cargo.lock`](../../Cargo.lock), [`client-tv/android/app/build.gradle.kts`](../../client-tv/android/app/build.gradle.kts), and plugin package manifests.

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
