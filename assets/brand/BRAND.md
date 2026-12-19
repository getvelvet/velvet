# Velvet Brand Identity — "Nap × Oxblood" (v3)

Approved brand system for **Velvet**, evolving our living-room identity from theatrical curtains to **Nap: the couch, not the curtain** — tactile brushed upholstery led by **Velvet Oxblood**.

> This file is the approved identity record and asset inventory. The full cross-surface rules (5-dye Swatch Book, 2AM OLED dark-room physics, unified OFL type stack, materials, motion, surface playbooks, and voice) live in [**docs/BRAND-LANGUAGE.md**](../../docs/BRAND-LANGUAGE.md).

> **These assets aren't open source.** Velvet's code licenses (`AGPL-3.0-only` and `MIT`) don't cover the Velvet name, the Notched Swatch marks, or anything in this directory. Public forks and redistributions must replace them and say they're unofficial. See the [**Trademark and Brand Policy**](../../docs/legal/TRADEMARK.md).

## 1. Mark System: Notched Swatch + `velvet` Wordmark

- **Notched Swatch symbol:** A soft rounded upholstery swatch with a pinking-shears `V`-notch cut from its bottom edge, split diagonally across the nap (with-nap sheen vs against-nap shadow). Below `20px` and in 1-color monochrome, drop the diagonal split and render the solid notched square.
- **`velvet` wordmark:** Lowercase `velvet` set in `Fraunces` Soft SemiBold (`wght: 600`, `SOFT: 100`, `opsz: 72`, `letter-spacing: -0.028em`), outlined to font-independent SVG paths across master brand assets.

| Surface | Approved Mark | Rule |
| :--- | :--- | :--- |
| App Icon (`1024×1024`, Android adaptive & monochrome) | Standalone **Notched Swatch** | Symbol only — zero text |
| Browser & PWA Favicon (`16px` / `32px`, maskable `512px`) | Standalone **Notched Swatch** (micro-cut on Oxblood tile) | Symbol only |
| Monumental debossed hero / backdrop supergraphics | Standalone **`velvet` wordmark** | Wordmark only — debossed tone-on-tone |
| Website nav, Phone Remote header, TV Launcher Banner, README & Docs | **Lockup** (Notched Swatch + `velvet`) or standalone **`velvet` wordmark** | Clean horizontal lockup; never substitute the swatch for the `v` |
| 16:9 Title Card / Open Graph Preview | **Lockup** over debossed `velvet` nap ground | Centered inside matte safe frame |

## 2. Color System: Lead Dye + 5-Dye Swatch Book + 2AM OLED Dark

### Lead Dye — Velvet Oxblood (default home & brand dye)
| Plane | Hex | Role |
| :--- | :--- | :--- |
| Sheen (with-nap highlight) | `#7A1E2E` | Diagonal nap highlight, active scrub fill, border catch |
| **Velvet Oxblood** (with-nap) | `#5C1420` | Lead upholstery dye, primary brand surfaces & active controls |
| Against-Nap (shadow) | `#3D0C15` | Diagonal shadow plane, brushed card depth, focus ground |
| Deep / Deboss | `#24070D` | Debossed `velvet` supergraphics & grounded shadow |
| Warm Ivory Ink | `#F5EFEA` | Primary ink on dyed surfaces (`12.1:1` AAA on `#5C1420`) |
| Muted Rose Ivory | `#DEC6CA` | Secondary copy & telemetry on Oxblood surfaces |

### Film-Adaptive Swatch Book (for `/remote` & adaptive living-room states)
When a film is playing, Velvet maps the poster's dominant hue to one of 5 OKLCH-balanced upholstery dyes (falling back to **Velvet Oxblood** when idle, neutral, or browsing):

| Dye | With-Nap | Against-Nap | Sheen | Deep |
| :--- | :--- | :--- | :--- | :--- |
| **Velvet Oxblood** (Lead / Default) | `#5C1420` | `#3D0C15` | `#7A1E2E` | `#24070D` |
| **Bottle Green** | `#245940` | `#184332` | `#337958` | `#0F2B1F` |
| **Warm Ochre** | `#8F5614` | `#673C0D` | `#B36E1E` | `#3E2206` |
| **Terracotta Rust** | `#8A321C` | `#602011` | `#AE4328` | `#381108` |
| **Deep Teal** | `#1A5263` | `#113946` | `#266E83` | `#0A232C` |

### 2AM OLED Dark-Room Ground (TV UI & in-app dark surfaces)
| Token | Hex | Role |
| :--- | :--- | :--- |
| Mineral Obsidian | `#0A0908` | Primary OLED ground (films bring all the color) |
| Smoked Espresso | `#131110` | Elevated cards, sheets, console panels |
| Warm Basalt | `#1C1917` | Resting controls, keys, scrub tracks |
| Warm Ivory | `#F2EFEA` | Primary ink on dark, watched checks, quiet hairlines |
| Stone / Pewter | `#B8B1A7` / `#888178` | Secondary / tertiary metadata |
| **Quiet Champagne** (`--lamp`) | `#E9DABB` | Subtle lamplight highlights only — focus rings, selection highlights, bevel top-sheen, and linear progress/scrub filaments (never solid surface fills) |

## 3. Unified OFL Typography Stack

Every face is SIL OFL-licensed and bundleable across Web, Web Remote, webOS, and Zig/GLES:

| Role | Family | Use |
| :--- | :--- | :--- |
| **Brand Display & Editorial Titles** | **Fraunces** (`SOFT 100`, `opsz 72`, `400–700`, SemiBold `600` lead) | Lowercase `velvet` wordmark, debossed hero supergraphics, site headlines, TV banner, and 10-ft / phone film & section titles. |
| **App UI & Body Copy** | **Plus Jakarta Sans** (`400–700`) | Every in-app button, label, control, metadata line, synopsis, and body paragraph. |
| **Hardware Telemetry & CLI** | **JetBrains Mono** (`400–500`) | Codecs, bitrates, timestamps (`Ends at 9:42 PM`), and install commands. |
| **CJK Anime Fallback** | **Noto Sans JP** (`400–700`) | Native AniList / SeaDex anime titles (`葬送のフリーレン`). |

## 4. Asset Inventory & Production Wiring

| Asset (`assets/brand/`) | Purpose & Dimensions | Production Wiring |
| :--- | :--- | :--- |
| `velvet-icon-1024.svg` | `1024×1024` master app icon (Notched Swatch inside maskable safe circle) | `assets/icon.svg`, `web-remote/icons/icon.svg`, rendered `icon-192/512.png`, `icon-maskable-512.png`, `apple-touch-icon.png` |
| `velvet-icon-adaptive-bg.svg` | `108×108` Android adaptive Oxblood nap background | Android adaptive icon background |
| `velvet-icon-adaptive-fg.svg` | `108×108` Android adaptive Notched Swatch foreground (`66dp` safe zone) | Android adaptive icon foreground |
| `velvet-icon-mono.svg` | `108×108` monochrome adaptive layer (API 33+) | Android monochrome themed icon |
| `velvet-tv-banner.svg` | `1280×720` (`16:9`) Leanback launcher banner | Android TV / Fire TV launcher banner |
| `velvet-favicon-32.svg` | `32×32` micro-cut Notched Swatch on Oxblood tile | `web-remote/icons/favicon.svg`, `site/public/assets/brand/velvet-favicon-32.svg` |
| `velvet-mark-color.svg` | `100×100` two-tone Oxblood Notched Swatch | `site/public/assets/brand/velvet-mark-color.svg`, transparent badges |
| `velvet-mark-mono-light.svg` | `100×100` single-color ivory Notched Swatch | Light-on-dark badges & CLI stamps |
| `velvet-mark-mono-dark.svg` | `100×100` single-color obsidian Notched Swatch | Dark-on-light print & stamps |
| `velvet-wordmark-dark.svg` | Outlined ivory `Fraunces` Soft SemiBold `velvet` wordmark | `site/public/assets/brand/velvet-wordmark-dark.svg`, wide dark-ground headers |
| `velvet-wordmark-light.svg` | Outlined obsidian `Fraunces` Soft SemiBold `velvet` wordmark | Light-ground headers |
| `velvet-lockup-dark.svg` | Outlined Notched Swatch + `Fraunces` Soft SemiBold `velvet` (dark ground) | `site/public/assets/brand/velvet-lockup-dark.svg`, `README.md` dark mode |
| `velvet-lockup-light.svg` | Outlined Notched Swatch + `Fraunces` Soft SemiBold `velvet` (light ground) | `README.md` light mode |
| `velvet-titlecard-16x9.svg` | `1920×1080` (`16:9`) boot / Open Graph card | `site/public/assets/brand/og-titlecard.png` (`1200×675` via `sync-assets.sh`) |
