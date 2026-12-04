# Velvet Brand Identity — "The Parted Curtain"

Approved brand system for **Velvet**, extending the v2 **"Projection Room x Monolith"** UI into a complete surface-level identity.

> This file is the approved identity record and asset inventory. The full cross-surface rules (palette scoping, type scale, materials, motion, surface playbooks and voice) live in [**docs/BRAND-LANGUAGE.md**](../../docs/BRAND-LANGUAGE.md).

> **These assets aren't open source.** Velvet's code licenses (`AGPL-3.0-only` and `MIT`) don't cover the Velvet name, the Parted Curtain marks, or anything in this directory. Public forks and redistributions must replace them and say they're unofficial. See the [**Trademark and Brand Policy**](../../docs/legal/TRADEMARK.md).

## 1. Core Rule: Strict Either / Or (Netflix / Criterion Standard)

**Never** combine the Parted Curtain `V` symbol and the `velvet` wordmark in the same lockup, and **never** substitute the Parted Curtain `V` for the initial `v` in `velvet`.

| Surface | Approved Mark | Rule |
| :--- | :--- | :--- |
| App Icon (`1024x1024`, Android adaptive & monochrome) | Standalone **Parted Curtain `V`** | Symbol only — zero text |
| Browser & PWA Favicon (`16px` / `32px`, maskable `512px`) | Standalone **Parted Curtain `V`** (micro-cut) | Symbol only |
| Android TV / Fire TV Launcher Banner (`320x180dp` / `1280x720`) | Standalone **`velvet` wordmark** | Wordmark only — no `V` emblem beside it |
| TV UI Header (`velvet | ≡ Movies`) & Slide Drawer | Standalone **`velvet` wordmark** (`Newsreader`) | Wordmark only |
| Companion Web Remote Header (`/remote`) | Standalone **`velvet` wordmark** (`Newsreader`) | Wordmark only |
| Pre-Roll / Boot Title Card (`16:9`) & Teaser Poster (`2:3`) | Standalone **Parted Curtain `V`** | Centerpiece emblem only |

### Do / Don't
- **Do** use the Parted Curtain `V` on square, micro, and atmospheric showcase surfaces.
- **Do** use the lowercase `velvet` wordmark on wide, editorial, and navigation surfaces.
- **Don't** place `V` next to or stacked above `velvet` (avoids `V + v` redundancy).
- **Don't** replace the initial `v` of `velvet` with the Parted Curtain `V`.
- **Don't** introduce Theatrical Oxblood inside in-app browsing/detail/OSD UI chrome — films supply the color inside the player.

## 2. Palette Split

### In-App TV & Remote UI Chrome (Unchanged)

This includes the Web Remote and the brain fallback page. Their only ambient light is a faint Quiet Champagne lamp spill, never oxblood.

| Token | Hex | Role |
| :--- | :--- | :--- |
| Mineral Obsidian | `#0A0908` | Primary canvas & OLED ground |
| Smoked Espresso | `#12100E` | Elevated cards, sheets, drawer surface |
| Warm Basalt | `#1C1815` | Controls & input fields |
| Warm Ivory | `#F2EFEA` | Primary ink & primary `V` curtain fold |
| Quiet Champagne | `#E9DABB` | Primary accent, focus ring & secondary `V` fold |

### Brand Surfaces Only (Icon, TV Banner, Splash, Poster)
| Token | Hex | Role |
| :--- | :--- | :--- |
| Theatrical Oxblood | `#5C1420` | Restrained plush curtain glow |
| Deep Oxblood | `#4E121D` | Center radial focal warmth behind mark |
| Oxblood Shadow | `#22080D` | Mid-falloff drapery fold depth |

## 3. Typography & Optical Kerning

- **Display Wordmark:** `Newsreader-Display` (lowercase `velvet`), outlined as font-independent SVG paths across master brand assets.
  - Base tracking: `-0.022em`
  - Pair overrides: `v-e -0.048em`, `e-l -0.012em`, `l-v -0.026em`, `e-t -0.016em`
- **UI & Companion Body:** `Noto Sans` (`400` / `700`) on the TV engine; `Inter` on the Web Remote, bundled as `web-remote/fonts/inter-variable.woff2`, with Noto Sans as the glyph fallback.

## 4. Asset Inventory & Production Wiring

| Asset (`assets/brand/`) | Purpose & Dimensions | Production Wiring |
| :--- | :--- | :--- |
| `velvet-icon-1024.svg` | `1024x1024` master app icon (mark inside the maskable safe circle) | `assets/icon.svg`, `web-remote/icons/icon.svg`, and the rendered `icon-192/512.png`, `icon-maskable-512.png`, `apple-touch-icon.png` |
| `velvet-icon-adaptive-bg.svg` | `108x108` Android adaptive background layer | `client-tv/android/.../res/drawable/ic_velvet_background.xml` |
| `velvet-icon-adaptive-fg.svg` | `108x108` Android adaptive foreground (`66dp` safe zone) | `client-tv/android/.../res/drawable/ic_velvet_foreground.xml` |
| `velvet-icon-mono.svg` | `108x108` monochrome adaptive layer (API 33+) | `client-tv/android/.../res/drawable/ic_velvet_monochrome.xml` |
| `velvet-tv-banner.svg` | `1280x720` (`16:9`) Leanback launcher banner | `client-tv/android/.../res/drawable/velvet_banner.xml` |
| `velvet-favicon-32.svg` | `32x32` optically bolded micro-cut favicon | `web-remote/index.html` (`<link rel="icon">`) |
| `velvet-mark-color.svg` | `100x100` transparent two-tone `V` symbol | Transparent lockups and badges. The `V` geometry is shared with the app icon master |
| `velvet-mark-mono-light.svg` | `100x100` single-color ivory `V` symbol | Light-on-dark lockups & badges |
| `velvet-mark-mono-dark.svg` | `100x100` single-color obsidian `V` symbol | Dark-on-light lockups & print |
| `velvet-wordmark-dark.svg` | Outlined ivory `velvet` wordmark (dark ground) | Wide dark-ground lockups |
| `velvet-wordmark-light.svg` | Outlined obsidian `velvet` wordmark (light ground) | Wide light-ground lockups |
| `velvet-titlecard-16x9.svg` | `1920x1080` (`16:9`) boot / pre-roll title card | Canonical splash / pre-roll master |
| `velvet-poster-2x3.svg` | `1000x1500` (`2:3`) theatrical teaser poster | Canonical showcase poster |
