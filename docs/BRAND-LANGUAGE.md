# Velvet Brand Language

The canonical reference for how Velvet looks, moves and speaks on every surface: the TV, the
subtitles, the launcher, the phone remote, the recovery screens, and anything we put on GitHub or
social.

Every value here was checked against the code merged on `master`. When this document and the code
disagree, **the code wins** — fix whichever one is wrong. Companion documents:

| Document | Owns |
| :--- | :--- |
| [`assets/brand/BRAND.md`](../assets/brand/BRAND.md) | The approved **Nap × Oxblood** (v3) identity: Notched Swatch mark, `Fraunces` Soft wordmark, 5-dye Swatch Book, and master asset inventory |
| [`docs/images/`](images/) | Curated simulator & web-remote showcase captures |
| [`docs/ARCHITECTURE.md`](ARCHITECTURE.md) | System design: why the TV UI floats over a hardware `SurfaceView` |
| **This document** | The unified rules: tokens, Swatch Book, type, materials, motion, surface playbooks, voice |

---

## Contents

0. [Quick reference](#0-quick-reference)
1. [Brand essence & positioning](#1-brand-essence--positioning)
2. [Mark architecture](#2-mark-architecture)
3. [Color architecture](#3-color-architecture)
4. [Typography](#4-typography)
5. [Materials, depth & motion](#5-materials-depth--motion)
6. [Surface playbooks](#6-surface-playbooks)
7. [Voice & copy](#7-voice--copy)
8. [Retired & forbidden](#8-retired--forbidden)
9. [Source-of-truth map & verification](#9-source-of-truth-map--verification)

---

## 0. Quick reference

```text
LEAD DYE — VELVET OXBLOOD                2AM OLED DARK-ROOM GROUND
  #7A1E2E  Oxblood Sheen     with-nap     #0A0908  Mineral Obsidian  canvas
  #5C1420  Velvet Oxblood    lead dye     #131110  Smoked Espresso   surfaces
  #3D0C15  Smoked Bordeaux   against-nap  #1C1917  Warm Basalt       controls
  #24070D  Deep Deboss       recessed     #F2EFEA  Warm Ivory        primary ink
  #F5EFEA  Warm Ivory Ink    12.1:1 AAA   #B8B1A7  Stone             secondary
  #DEC6CA  Muted Rose Ivory  secondary    #888178  Pewter            tertiary
                                          #E9DABB  Quiet Champagne   focus · scrub lamp

FILM-ADAPTIVE SWATCH BOOK (5 OKLCH-BALANCED DYES)
  Oxblood #5C1420 (lead/idle) · Bottle Green #245940 · Warm Ochre #8F5614
  Terracotta Rust #8A321C · Deep Teal #1A5263

UNIFIED OFL TYPE STACK (TV · WEB REMOTE · SITE)
  Fraunces Soft 600   Brand display, lowercase "velvet" wordmark, site headlines & editorial titles (SOFT=100, opsz=72)
  Plus Jakarta Sans   All app UI, buttons, controls, synopses & body copy (400–700)
  JetBrains Mono      Hardware-truth telemetry, timestamps, pair codes, CLI & install blocks (400–500)
  Noto Sans JP        CJK anime title fallback (400–700)

MARKS: Notched Swatch (pinking-shears V-notch, diagonal nap split) + Fraunces Soft "velvet" wordmark.
       Standalone swatch on icons/favicons; standalone wordmark on debossed supergraphics;
       clean horizontal lockup in navbars, banners, and documentation.
```

---

## 1. Brand essence & positioning

**What Velvet is.** Velvet is a private, self-hosted home-cinema app you run on a computer you already own. It finds the version of a movie or show that actually plays cleanly on your TV and soundbar, starts immediately in full quality, and follows you to your phone when you head to bed.

**What the brand has to say.** *Nap: the couch, not the curtain.* The v3 direction evolves Velvet from theatrical curtains into **tactile living-room upholstery** led by **Velvet Oxblood**:

- **The Couch, Not the Curtain.** Velvet is warm domestic fabric with a directional nap — soft, quiet, brushed two ways (with the nap vs against the nap) for tone-on-tone depth instead of gold borders, neon accents, or stiff private-club gloss.
- **The Swatch Book.** Five curated, OKLCH-balanced upholstery dyes led by **Velvet Oxblood (`#5C1420`)**. When a film plays on `/remote` or adaptive surfaces, the velvet subtly shifts toward the film's closest curated dye — and returns to Oxblood when idle.
- **2AM OLED Physics.** In a dark living room on a 4K OLED TV, the dye steps back into warm obsidian (`#0A0908`) and focus reads as a calm luminance-step nap reversal — never a bright glowing halo. The films bring all the color.

**Brand attributes, and what each one rules out:**

| We are | We are not |
| :--- | :--- |
| Soft, tactile, warm, dark-room calm | Neon, glossy, gamer-RGB, loud or jagged |
| Human and consumer-clear on the surface | Developer-jargon walls on public pages |
| Tone-on-tone brushed depth & debossed craft | Gold-on-black luxury clichés or pill soup |
| Honest about what your room can play ("Optical native", "Ends at 9:42 PM") | Mystery buffering or fake quality labels |
| Free, private, built in the open by one person | A storefront, subscription, or surveillance feed |

---

## 2. Mark architecture

### 2.1 Two elements: Notched Swatch + `velvet` wordmark

| Mark | What it is | Master files |
| :--- | :--- | :--- |
| **Notched Swatch** | A soft rounded upholstery square (`rx = 12.5` on `100×100`) with a crisp pinking-shears `V`-notch cut from the bottom center (`x 40.625 → 50 → 59.375`), split diagonally into a lighter with-nap plane and darker against-nap plane | `velvet-mark-color.svg`, `velvet-mark-mono-light.svg`, `velvet-mark-mono-dark.svg`, `velvet-favicon-32.svg` (micro-cut) |
| **`velvet` wordmark** | Lowercase `velvet` set in `Fraunces` Soft SemiBold (`wght: 600`, `SOFT: 100`, `opsz: 72`) at `-0.028em` tracking, outlined to font-independent SVG paths (`viewBox 0 0 308 112`) | `velvet-wordmark-dark.svg` (`#F5EFEA`), `velvet-wordmark-light.svg` (`#0A0908`) |
| **Horizontal lockup** | Notched Swatch paired to the left of the outlined `Fraunces` Soft SemiBold `velvet` wordmark (`viewBox 0 0 414 128`) | `velvet-lockup-dark.svg`, `velvet-lockup-light.svg` |

### 2.2 Pairing & reduction rules

1. **Icons & favicons use the Notched Swatch alone** — zero text. Below `20px` and in 1-color monochrome, drop the diagonal split and render the solid notched square.
2. **Monumental debossed headers use the `velvet` wordmark alone** — tone-on-tone debossed into the brushed upholstery ground (`#24070D` on `#5C1420`).
3. **Navbars, TV launcher banners, title cards, and docs use the horizontal Lockup** (Notched Swatch + `velvet`) or standalone wordmark — never substitute the Notched Swatch for the initial `v` of `velvet`.
4. **Clear space:** keep at least `0.25×` swatch width clear on all four sides.

### 2.3 Surface matrix

| Surface | Mark | Production file |
| :--- | :--- | :--- |
| Master app icon `1024×1024` | Two-Nap Warm Ivory / Champagne-Stone Notched Swatch (45° diagonal) on Pressed-Merino Oxblood wool | `assets/brand/velvet-icon-1024.png` (and `assets/icon.svg` == `assets/brand/velvet-icon-1024.svg`) |
| Google Play Store icon & feature graphic | Full-bleed `512×512` Pressed-Merino icon + `1024×500` feature graphic | `assets/brand/velvet-icon-play-512.png`, `assets/brand/velvet-play-feature-1024x500.png` |
| macOS Dock / App Store icon | Apple HIG `824×824` continuous squircle Merino cushion + multi-res `.icns` (`16..512@2x`) | `assets/brand/velvet-icon-macos-1024.png`, `assets/brand/velvet-macos.icns` |
| Web Remote favicon (`32` / `16px`) | Notched Swatch micro-cut (Warm Ivory on Oxblood tile) | `web-remote/icons/favicon.svg` (byte-identical to `velvet-favicon-32.svg`) |
| Web Remote PWA & iOS icons (`192`, `512`, maskable `512`, `180` Apple touch) | Pressed-Merino Oxblood tile + Two-Nap Notched Swatch (`66%` ordinary / `56%` maskable safe circle) | `web-remote/icons/icon*.png`, `apple-touch-icon.png` (baked via `scripts/render-brand-assets.mjs`) |
| LG webOS TV launcher icons (`80×80`, `130×130`) | Restrained-nap Oxblood tile + micro-cut Two-Nap Notched Swatch | `client-tv/webos/assets/icon.png`, `largeIcon.png` |
| Website (`getvelvet.tv`) navbar & OG card | Lifted dyeable horizontal Lockup + Pressed-Merino Oxblood OG card | `site/public/assets/brand/velvet-lockup-dark.svg`, `og-titlecard.png` (`1200×675`) |
| GitHub README | Horizontal Lockup (`<picture>` dark/light) | `assets/brand/velvet-lockup-dark.svg`, `velvet-lockup-light.svg` |
| TV launcher & store banner `1280×720` | Centered Two-Nap Lockup over Pressed-Merino Oxblood wool | `assets/brand/velvet-tv-banner-1280x720.png`, `client-tv/android/app/src/main/res/drawable-nodpi/velvet_banner.png` |
| Boot / pre-roll title card `1920×1080` | Centered Two-Nap Lockup over Oxblood nap with subtle Quiet Champagne top-edge lamp hairline | `assets/brand/velvet-titlecard-16x9.svg` |

### 2.4 Misuse

- ✗ Swapping the initial `v` of `velvet` for the Notched Swatch
- ✗ Using `Fraunces` for dense body paragraphs, buttons, or hardware-truth telemetry (keep those in `Plus Jakarta Sans` and `JetBrains Mono`)
- ✗ Neon strokes, outer glow halos, gold-on-black private-club gradients, film reels, or play-button triangles as the mark
- ✗ Mid-tone or bright upholstery fills flooding the 2AM OLED TV browse/playback canvas

---

## 3. Color architecture

### 3.1 Lead dye — Velvet Oxblood (`#5C1420`)

Velvet Oxblood is the default brand, website, icon, and resting `/remote` upholstery dye. In OKLCH (`L = 0.319, C = 0.103, H = 16.0°`), it matches the chroma density of the rest of the Swatch Book while delivering `12.1:1` AAA contrast against Warm Ivory ink.

| Plane | Value | Role |
| :--- | :--- | :--- |
| Oxblood Sheen | `#7A1E2E` | Diagonal with-nap highlight, felt sheen bloom, active hairline catch |
| **Velvet Oxblood** | `#5C1420` | Lead with-nap upholstery dye, primary brand & tactile control fill |
| Smoked Bordeaux | `#3D0C15` | Against-nap shadow plane, brushed card depth, focused row ground |
| Deep Deboss | `#24070D` | Debossed `velvet` supergraphics & grounded shadow |
| Warm Ivory Ink | `#F5EFEA` | Primary ink on dyed surfaces (`12.1:1` on `#5C1420`) |
| Muted Rose Ivory | `#DEC6CA` | Secondary copy & quiet telemetry on Oxblood |

### 3.2 Film-adaptive Swatch Book (5 curated dyes)

Instead of passing arbitrary raw poster colors straight into UI chrome (which can produce muddy yellows or harsh neons), `/remote` and adaptive surfaces quantize a playing film's poster hue onto 5 OKLCH-tuned upholstery dyes. Idle, browsing, and low-saturation art return to **Velvet Oxblood**.

| Dye | With-Nap | Against-Nap | Sheen | Deep / Deboss | Ink / Muted | Line (`--dye-line`) |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Velvet Oxblood** (Lead / Idle) | `#5C1420` | `#3D0C15` | `#7A1E2E` | `#24070D` | `#F5EFEA` / `#DEC6CA` | `#C45C6C` |
| **Bottle Green** | `#245940` | `#184332` | `#337958` | `#0F2B1F` | `#F2F5F2` / `#B9D4C6` | `#52A87E` |
| **Warm Ochre** | `#8F5614` | `#673C0D` | `#B36E1E` | `#3E2206` | `#FAF5EC` / `#E5D0B4` | `#CF8A36` |
| **Terracotta Rust** | `#8A321C` | `#602011` | `#AE4328` | `#381108` | `#FAF2EE` / `#E2C0B6` | `#D4694E` |
| **Deep Teal** | `#1A5263` | `#113946` | `#266E83` | `#0A232C` | `#EFF5F7` / `#B3D0D9` | `#499EB8` |

### 3.3 2AM OLED Dark-Room Ground

On 10-foot TV surfaces and dark in-app shells, the ground stays deep warm mineral obsidian so the films carry all the color.

| Token | Value | Role |
| :--- | :--- | :--- |
| Mineral Obsidian | `#0A0908` | Primary OLED ground, scrim base |
| Smoked Espresso | `#131110` | Elevated cards, sheets, console panels |
| Warm Basalt | `#1C1917` | Resting controls, keys, scrub tracks |
| Warm Ivory | `#F2EFEA` | Primary ink on dark |
| Body Ivory | `#DCD6CC` | Paragraphs and synopses |
| Stone | `#B8B1A7` | Secondary text, icons |
| Pewter | `#888178` | Tertiary hints, micro-caps labels |
| Divider | `rgba(242,239,234,0.12)` | Hairlines and card borders |
| **Quiet Champagne** (`--lamp`) | `#E9DABB` | Subtle lamplight highlights only — focus rims, ambient lamp bloom, bevel top-sheen, thin scrub/countdown filaments, active tab icon, hero kicker. Never replaces velvet felt surfaces as a solid fill. |

### 3.4 Functional state colors

| Value | Job | Where |
| :--- | :--- | :--- |
| `#9AC8A2` sage | "Online / connected" status dot | `/remote` room pill, TV fallback |
| `#E6C184` warm amber | Warning / attention state in Setup & Diagnostics | Setup banner, diagnostics |
| `#E5A09A` dusty rose | Inline form error text | Pairing & form feedback |
| `#C9D3D6` cool slate | Third speaker color in captions | `VelvetCaptionTokens.SPEAKER_PALETTE` |

### 3.5 Contrast guarantees

All text must meet **≥4.5:1** WCAG contrast against its ground (`#F5EFEA` on `#5C1420` is `12.1:1`; all 5 Swatch Book dyes exceed `5.4:1` against Warm Ivory ink). Text over moving video always gets a scrim or plate (§5.3).

---

## 4. Typography

### 4.1 Unified OFL families

Every face is SIL OFL-licensed and bundled locally (zero remote font requests at runtime):

| Role | Family | Files | Strict Rule |
| :--- | :--- | :--- | :--- |
| **Brand Display & Editorial Titles** | **Fraunces** (`SOFT 100`, `opsz 72`, `400–700`, SemiBold `600` lead) | `web-remote/fonts/fraunces-variable.woff2`, `site/public/assets/fonts/fraunces-variable.woff2`, `client-tv/web-shell/fonts/fraunces-soft-semibold.woff2` | Lowercase `velvet` wordmark, debossed hero supergraphics, site headlines, TV banner, and 10-ft / phone film & section titles. |
| **App UI & Body Copy** | **Plus Jakarta Sans** (`400–700`) | `web-remote/fonts/plus-jakarta-sans-variable.woff2`, `site/public/assets/fonts/plus-jakarta-sans-variable.woff2` | Every button, label, metadata line, synopsis, and body paragraph across web, `/remote`, and TV. |
| **Hardware Telemetry & CLI** | **JetBrains Mono** (`400–500`) | `web-remote/fonts/jetbrains-mono-variable.woff2`, `site/public/assets/fonts/jetbrains-mono-variable.woff2` | Codec lines, timestamps (`Ends at 9:42 PM`), pair codes, bitrate specs, and copyable install commands. |
| **CJK Anime Fallback** | **Noto Sans JP** (`400–700`) | System / bundled CJK fallback | Native AniList & SeaDex anime titles (`葬送のフリーレン`). |

**TV font atlas** (`render/text.zig` / Kiln `kiln-bake-atlas` in `build.zig`): five baked static OFL cuts — Plus Jakarta Sans
Regular and Bold, Fraunces Soft SemiBold (`FONT_TITLE` for titles/headers/drawer/episodes and `FONT_BRAND`
at 36px / `-0.028em` for the lowercase `velvet` lockup), and JetBrains Mono Medium. Titles at ≥40px get
automatic `-0.025em` tracking. The baked atlas covers ASCII, Latin-1, Latin Extended-A and typographic
punctuation, so curly quotes, `…`, `–`, `·` and accented titles render correctly.

### 4.2 10-foot TV type scale

Pixels at the `1920×1080` virtual canvas (`client-tv/engine/src/ui/theme.zig`, Velvet v3 Nap × Oxblood):

| Token | px | Face | Use |
| :--- | ---: | :--- | :--- |
| `SIZE_HERO_SERIF` | 64 | **Fraunces Soft SemiBold (600)** | Hero title fallback (`-0.025em`); pair code uses `FONT_MONO` 64 (`+0.06em`) |
| `SIZE_OSD_TITLE` | 44 | **Fraunces Soft SemiBold (600)** | Playback OSD title |
| `SIZE_DRAWER_MAJOR` | 40 | **Fraunces Soft SemiBold (600)** | Drawer: Movies · TV Shows · Anime |
| `SIZE_SEASON` | 36 | **Fraunces Soft SemiBold (600)** | Season names, modal titles ("Phone Pairing") |
| `SIZE_EPISODE_TITLE_FOCUS` | 36 | **Fraunces Soft SemiBold (600)** | Focused episode row |
| `SIZE_WORDMARK` | 36 | **Fraunces Soft SemiBold (600)** (`FONT_BRAND`) | `velvet` lockup beside the 32×32 (28px visible) active-dye Notched Swatch (sole `FONT_BRAND` call site) |
| `SIZE_EPISODE_TITLE` | 30 | **Fraunces Soft SemiBold (600)** | Episode rows |
| `SIZE_STRIP` | 30 | **Fraunces Soft SemiBold (600)** | Genre / List word strip |
| `SIZE_DRAWER_MINOR` | 26 | Plus Jakarta Sans Regular (400) | Drawer: Search · Settings |
| `SIZE_NAV` / `SIZE_TAB` | 26 | Plus Jakarta Sans Regular / Bold | Top-bar section label, tab bar |
| `SIZE_CLOCK` | 24 | **JetBrains Mono Medium (500)** | Living-room clock, OSD timecodes (tabular figures, zero jitter) |
| `SIZE_METADATA` | 25 | Plus Jakarta Sans Regular (400) | The one metadata line (Year · Cert · Runtime · `Ends at` in Mono 22) |
| `SIZE_BUTTON` | 24 | Plus Jakarta Sans (Bold when focused or primary) | Action buttons |
| `SIZE_SYNOPSIS` | 23 | Plus Jakarta Sans Regular (400), Body Ivory | Two-line hero synopsis |
| `SIZE_BODY` / `SIZE_HINT` | 22 | Plus Jakarta Sans Regular (400) | Overviews, couch hints |
| `SIZE_MICRO_CAPS` / `SIZE_OPTICAL` | **20** | Plus Jakarta Sans Bold (700) | Micro-caps labels, optical/source spec lines |

**The 20px floor.** Nothing on the TV renders smaller than 20px. Micro-caps are the smallest
type, and they make up for it with weight and tracking:

```zig
// ui.zig: Micro-caps label with generous editorial tracking (+0.12em).
text(s, theme.tracked(theme.FONT_BOLD, theme.SIZE_MICRO_CAPS, 0.12), theme.SIZE_MICRO_CAPS, color, 24);
```

Micro-caps are UPPERCASE, Plus Jakarta Sans Bold 20px, `+0.12em`, line height 24, and colored
Pewter (or active `dye.muted` for the one label that names the panel's purpose, e.g.
`COMPANION REMOTE`, `PAIR CODE`, `PROJECTION GLASS`). Separate groups with a spaced middle dot:
`SEASON 2  ·  10 EPISODES`. The engine uses two spaces on each side.

### 4.3 Projection Glass subtitle type

From `CaptionConfig.kt` and `VelvetSubtitleView.kt`, in px at 1080p:

| Size | Text / line height | High Contrast |
| :--- | :--- | :--- |
| Small | 40 / 52 | 44 / 56 |
| **Default** | **46 / 60** | 50 / 64 |
| Large | 54 / 70 | 58 / 74 |

- **Face:** Noto Sans **Medium**. High Contrast switches to **Bold**. Italic spans map to Medium
  Italic (or Bold Italic in HC or bold).
- **Tracking** `+0.01em`. **Max measure** `1180px`.
- **Semantic ink** (stripped in High Contrast, which uses pure `#F2EFEA`):
  - Dialogue `#ECE6DC`: a slightly lowered ivory that stays comfortable on HDR highlights.
  - Italics `#DCD6CC`.
  - SFX lines `#BDB6AB` at `42/46` scale.
  - Speaker labels `#E5D0B4` (warm sand / Swatch Book `ochre.muted`) at `38/46` scale.
  - Multi-speaker colors map onto `#F6F6F4` / `#E5D0B4` / `#C9D3D6`.
  - Leading speaker dashes are normalized to an en dash: `– `.

### 4.4 Web Remote type

From `web-remote/styles.css` (Velvet v3 Nap × Oxblood):

| Element | Spec |
| :--- | :--- |
| Brand wordmark | Inline outlined Notched Swatch + `Fraunces` Soft SemiBold lowercase `velvet` lockup SVG (`22px` tall) |
| Editorial titles & sheets | `Fraunces` (`SOFT 100`, `opsz 72`, `400–700`, variable WOFF2 preloaded) for Now Playing, idle, detail, rail, and sheet titles |
| Body & controls | `Plus Jakarta Sans` (`400–700`, variable WOFF2 preloaded). `Noto Sans` stays as glyph fallback |
| Pair code | `JetBrains Mono` `36px`, `+0.08em`, tabular numerals |
| OK key label | `Plus Jakarta Sans 600` `14.5px`, `+0.14em` |
| Panel labels | `Plus Jakarta Sans 600` `13px`, active dye muted ink (`--accent-text`) |
| Badges, timecode, pair input, sleep pills | `JetBrains Mono` (`400–600`, preloaded, `11–18px`). The pair input uses `+0.14em` |
| Search input | `17px` (≥16px, so iOS doesn't zoom on focus) |

---

## 5. Materials, depth & motion

### 5.1 Materials

| Material | Recipe | Where |
| :--- | :--- | :--- |
| **Obsidian canvas** | `#0A0908`, opaque | Every screen ground |
| **Pressed wool felt** | Calibrated pressed-Merino wool fiber relief with Sony Charlie microfiber grazing sheen and dye-locked wine-black subsurface pores (`deep` trough → `sheen` crest, zero plastic 1px bevels): 256×256 curved-Merino normal/height/AO atlas + rolled cushion GLES 3.0 in `SDF_RECT_FRAG_SRC`, shared-context WebGL2 + dark-room combable GPU nap buffer on Site (`felt.js`) and Web Remote `#velvet-pad` (`web-remote/felt.js`), and pre-baked `96×96` curved-Merino `soft-light` CSS tile (`--felt-wool-tile`) on LG webOS & non-WebGL fallbacks | TV `focusedButtonPill()` / `lamp()`, Web Remote `.velvet-pad`, Site CTAs & Install pad, webOS focused controls |
| **Smoked-espresso glass** | Cached GPU backdrop blur behind the panel, tinted `rgba(14,12,10,0.84)`, crisp 1px right hairline, 56px cast shadow onto content | TV slide drawer (`450px`) |
| **Modal plate** | Screen dim `rgba(10,9,8,0.84)`, plate `rgba(24,19,16,0.96)` | Pairing modal, source picker |
| **Settings canvas** | Pure Mineral Obsidian `#0A0908` + whisper-quiet overhead Oxblood sheen throw (`0.042`), `1px` drafting hairlines (`rgba(242,239,234,0.08)`), unboxed resting rows & open inspector | Settings (`BackdropMode.monolith`) |
| **Projection Glass** (captions) | *Painted* glass. Nothing above a hardware `SurfaceView` can sample video pixels, so captions fake depth with a top-lit espresso gradient (`α 0.50 → 0.58 → 0.66`), a 1px top-lit ivory hairline (`α 0.18 → 0.04`), an outside-only `28px` shadow (`#000` at 30%, y+10), radius `16`, padding `13 / 30 / 15` | `VelvetSubtitleView.kt` |
| **Ivory plate** | `rgba(242,239,234,0.065–0.08)` with an ivory rim at 16–40% | Resting buttons, chips |
| **Cards** | Radius `10`, quiet ivory hairline rim at 10% that fades as focus arrives | Poster (`256×384`) and landscape (`552×310`) tiles |
| **Web sheet** | Top radius `26px`, backdrop `rgb(10 9 8 / 0.84)` | Search, pairing, setup & diagnostics sheets |

### 5.2 Ambient backdrop & bokeh

- The focused title's art is blurred at `240×135` in linear light. Two separable passes produce
  wide, ghost-free bokeh.
- Backdrop changes **crossfade over 280ms** (`backdrop_crossfade`).
- `ambient_rgb` tints the floor, capped at ~8% lift (§3.4).
- In hero mode the title and synopsis column (x < ~770px) sits on clean obsidian, and the art
  holds through the tab bar.

### 5.3 Scrims

Every scrim is Mineral Obsidian at varying alpha. There are no black or tinted scrims.

| Scrim | Geometry | Alpha |
| :--- | :--- | :--- |
| Top-bar vignette | `0–148px` | `0.68 → 0` |
| Full-screen trailer preview, left | `0–1100px` horizontal | `0.86 → 0` |
| Full-screen trailer preview, bottom | `440–1080px` | `0 → 0.94` |
| Playback OSD, top | `0–280px` | `0.90 → 0` |
| Playback OSD, bottom | `740–1080px` | `0 → 0.94` |
| Grid and episode-list bottom fade | to solid canvas | `0 → 1.0` |
| Textless poster title (`poster_has_title == false`) | bottom of the card, shader-rounded with it | eases in from 34% height, peaks `0.82`; Plus Jakarta Sans SemiBold Warm Ivory title, ≤2 lines, never under 20px |
| Caption scrim, Glass | from `y=700` | peaks at `0x47` (≈28%) |
| Caption scrim, Cinema | from `y=660` | peaks at `0x6B` (≈42%) |
| TV fallback OSD | `640–1080px` | `0 → 0.92` |
| House Lights veil (paused, 25 s idle) | full screen, plus `0–1100px` horizontal | flat `0.82`, plus `0.55 → 0` left |
| Credit Dark (behind exact-credits Up Next) | full screen, plus `600–1080px` | flat `0.30`, plus `0 → 0.40` bottom |

The playback OSD center stays at **alpha 0**: nothing touches the picture. The two exceptions
are House Lights and Credit Dark. Each dims the picture only when nobody is watching it move:
the film has been paused for 25 s, or the credits are rolling behind Up Next.

### 5.4 Focus framing

Focus is the brand's main interaction moment. Every focused element is unambiguous from 10 feet,
and it is never neon.

- **The lamp** (`ui.zig` `lamp()`): dyed Against-Nap row fill (`mix(against, with, 0.35)` top →
  `against` bottom at α0.92), a **crisp 2px Quiet Champagne (`#E9DABB`) inset ring**, and a dyed sheen
  radial bloom (strength `0.16`). Primary text uses `dye.ink`; secondary text uses `dye.muted`.
  Used for drawer rows, settings rows, the source picker, episode rows, and the Projectionist Rail.
- **Artwork halo** (card shader): a **3px Obsidian keyline** + **3px Quiet Champagne (`#E9DABB`) ring**
  sitting outside the art, then a film-dyed `focus_dye.sheen` bloom (`α0.30`). Artwork progress pills
  use Quiet Champagne (`#E9DABB`); watched checks and resting hairlines stay Warm Ivory (`#F2EFEA`)
  over Obsidian — never dyed.
- **Scale:** posters spring to **`1.06×`** and landscape cards to **`1.035×`**
  (`FOCUS_SCALE_TARGET` / `FOCUS_SCALE_LANDSCAPE`).
- **Recession:** unfocused posters rest at **80% luminance** (`UNFOCUSED_DIM`), and art outside the
  grid rests at 86%. It reads like a screening-room gallery wall, where the lit work is the one
  you're looking at.
- **Buttons, where fill follows focus:** the focused button wears dyed **With-Nap** fill (`with`
  top → `mix(with, against, 0.35)` bottom), a **2px Quiet Champagne (`#E9DABB`) inset ring**, and `dye.ink` Bold
  (radius `12`, height `64`). Every unfocused button — including resting `Play` / `Resume` once focus
  moves elsewhere — rests in smoked plate with a hairline rim so OK's target is never ambiguous.
- **5-Dye Swatch Book scope on TV:** Adaptive Color defaults **Off**, locking the Notched Swatch
  logo, chrome, poster halos, detail buttons, and playback controls to the chosen Default Felt
  (Velvet Oxblood by default). When Adaptive Color is turned **On**, Browse, Search, Settings,
  Drawer, Pairing, and Connection Wall stay anchored in Default Felt while title-scoped screens
  (Detail, Series, Source Picker, Resume prompt, Playback OSD/Rail/UpNext/Episode Tray/House
  Lights/Post-Episode Slate) adopt the active title's OKLCH-quantized dye (Velvet Oxblood, Bottle
  Green, Warm Ochre, Terracotta Rust, Deep Teal).
- **Active vs focused:** active drawer/settings/rail items show an 8px `dye.line` dot; focused
  rows get the lamp; focused tab underlines use Quiet Champagne (`#E9DABB`) while active unfocused
  underlines use `dye.line`.
- **Web Remote:** `:focus-visible` gets a `2px` Quiet Champagne (`#E9DABB`, `--focus-ring: var(--lamp)`)
  outline at `2px` offset. D-pad wedges tint `color-mix(in srgb, var(--dye-sheen) 38%, transparent)`
  while pressed and `rgb(233 218 187 / 0.36)` on keyboard focus.

### 5.5 Motion language

Motion is **tactile, brief and interruptible**. It confirms an action and never performs for
attention.

| Motion | Spec | Source |
| :--- | :--- | :--- |
| Focus spring | Critically damped, stiffness **260**, damping **28**, ~180ms settle, sub-stepped ≤1/120s, fully interruptible | `core/motion.zig` `Spring` |
| Luminance recession | 180ms exponential ease-out | `card_anims.luminance` |
| Halo, overlays, episode expand | 220ms | `SmoothFloat` defaults |
| Grid scroll | 240ms | `grid_scroll_y` |
| Backdrop crossfade | 280ms | `backdrop_crossfade` |
| OSD fade | 200ms, auto-hide after **4s** | `osd_alpha`, `OSD_AUTO_HIDE_SECS` |
| Drawer | **240ms in / 180ms out**, cubic ease-out, reversible mid-flight | `Tween` |
| Search caret | 1.06s cycle (steady under reduced motion) | `ui.zig` |
| Caption lift (OSD opens) | 240ms, `PathInterpolator(0.2, 0, 0, 1)` | `VelvetSubtitleView` |
| Caption settle | 180ms, accelerate | 〃 |
| Caption scrim | 220ms in, holds 1.5s, 400ms out. Hidden fade 140ms | 〃 |
| Web press / glide | `120ms` / `280ms`, `cubic-bezier(0.22, 1, 0.36, 1)` | `styles.css` |
| House Lights | Veil **1.2s** in, **180ms** out. Text waits 400ms, then 800ms in. Chrome 200ms. Any press lifts it; Left / Right / FF / RW also seek on that same press | `house_veil`, `house_text`, `house_chrome` (`motion.Fade`) |
| House Lights drift | Text block wanders ±12px × ±8px over 180s × 127s (≤0.4px/s), whole pixels | `house_drift_secs` |
| Credit Dark | Waits 240ms behind Up Next, then 700ms in. **160ms** out on dismiss, suppression, seek-out or OSD wake. Snaps off on item change | `credit_dark` |
| The Print (Source Picker) | 700ms dwell, then 220ms in, 100ms out. Slot reserved, so nothing jumps | `print_fade` |
| Connection Wall swap | Sibling chosen: content dips **140ms** out to the Monolith canvas, the new wall installs at the floor, **140ms** back in (280ms total). No stack push; 80ms each way under reduced motion | `wall.content` (`Tween`) |
| Phone Connection Sheet swap | Content fades in over `280ms` (`--glide`); the sheet itself stays put | `.connection-body[data-swap]` |

**Reduced motion is a first-class mode, not a degraded one.** It's a TV Settings row ("Reduced
motion") and a phone OS preference:

- **TV engine:** springs and tweens snap instantly, and any value fade is capped at an **80ms**
  crossfade. The layout is identical, so nothing is lost.
- **House Lights drift is exempt.** Its fades drop to 80ms, but the drift keeps running. It is
  OLED burn-in protection, not animation: at most 0.4px a second in whole-pixel steps, too slow
  to read as motion. The Print's 80ms fade-in has no fade-out under reduced motion.
- **Captions:** lift, settle and scrim changes apply instantly (`settings.reducedMotion`).
- **Web Remote:** `prefers-reduced-motion` drops all animation, sets transitions to `1ms`, opens
  sheets with an 80ms fade, and removes press-scale transforms.

**Never:** bounce or overshoot on focus, parallax drift, auto-playing decorative loops, or motion
that delays the user's next D-pad press. (House Lights' sub-perceptual burn-in drift is not
parallax: it moves one text block on a paused screen, never layers against each other.)

---

## 6. Surface playbooks

### 6.1 10-foot TV UI (`client-tv/engine`)

**Frame.**
- `1920×1080` virtual canvas, viewed from 8–12 ft.
- `88px` side padding (content width `1744`). Edge affordances sit at `x=36`, outside the overscan
  risk zone.
- Top bar at `y=40`, `60px` tall: `velvet │ [icon] Section` on the left, clock on the right.
  The wordmark is pinned to the same coordinates when the drawer opens, so it never jumps.
- Browse uses a 6-column poster wall (`256×384`, row pitch 424) or a 3-column landscape wall
  for Continue Watching (`552×310`).
- Every browsable section shares one six-tab cadence, with slot 3 promoted to the section's
  own shelf of houses: Movies `Continue Watching | Trending | Studios | Genres | Lists | History`,
  TV Shows `… | Trending | Networks | …`, Anime `… | This Season | Studios | …`. A promoted tab
  appears only when the brain's catalog serves its group (Studios / Networks need TMDb), and
  otherwise stays `Trending` / `Popular`. `Popular Movies` and `Popular Shows` live in Lists. The
  promotion table is `tabPromotionFor` in `core/state.zig`.
- Studio and network names are set in title case, as the house writes them (`Warner Bros.`,
  `Apple TV`, `Disney+`, `Laika`, `Starz`). Capitals are kept only for true marks: `A24`, `NEON`,
  `HBO`, `FX`, `AMC`, `BBC`.
- **Detail Connection Strip** at `x=750, y=880`, `1080px` wide, up to four slots in fixed order
  (director or creator, composer, studio, collection), split evenly with a 48px gap. Role in
  Pewter micro-caps (`DIRECTED BY`, `MUSIC BY`, `STUDIO`, `PART OF`), name in Plus Jakarta Sans SemiBold 30
  (fitted down to 24), Stone at rest and Ivory with a 2px Quiet Champagne (`#E9DABB`) underline when focused.
  Down from the bottom action row (or Right from the right column) enters slot 0; Up returns to
  the remembered action; Right from a lone button on an odd last row enters it too. Hint:
  `OK  See all films` (`See all titles` for series).
- **Connection Wall** is full screen on the Monolith canvas, with `velvet │ ← Connections` in the
  top bar. The trailer `video_hole` is torn down first. Role line at `y=150` in Oxblood `dye.muted`
  micro-caps (`DIRECTOR`, `COMPOSER`), name at `y=180` in Plus Jakarta Sans SemiBold 72 (fitted down to 44), and
  sibling connections right-aligned in 30px Stone. The line at `y=272` (`272..306`) reads
  `11 films · 4 watched` at rest and the focused film (`Arrival · 2016 · 1h 56m · Watched March
  2024`) on the grid, at most four segments with later ones dropped. The 6-column grid starts at
  `y=344` (`256×384`, pitch 424) with peekFade: its clip opens at `y=316`, clear of that line,
  leaving ~20px above the 1.06× focused poster's ring and bloom. The film you came from carries
  an 8px Quiet Champagne (`#E9DABB`) dot inside a 2px Mineral Obsidian ring, so it holds on bright key art. The
  Back hint names the trail (`Back  Dune: Part Two`, `Back  Denis Villeneuve`) and restores exact
  focus; Home collapses the trail.
- **Search Entity Hops** sit under the search field: role in micro-caps over the name in
  Plus Jakarta Sans SemiBold 28, with a person's count after a middle dot (`Denis Villeneuve · 6 titles`). A
  focused hop's hints read `Back  Keyboard`, `OK  See all titles`, `Right  Results`.
- **Tonight's Screening Plan** keeps the six tabs. Time lenses lead the Lists strip:
  `Ends Before 11 PM` (follows the `Lights out` setting, default 11:00 PM, 10-minute margin,
  budget frozen while the grid has focus), `Under 95 Minutes`, `One-Weekend Miniseries`. On a
  lens the metadata line is lens-led: the lead segment in Bold Ivory (`Ends at 10:43 PM`,
  `1h 28m`, `6 episodes`), the rest in Stone, at most four segments on one line. `4K ready`
  appears only for a verified cached print on this TV. Empty:
  `Nothing ends before 11 tonight` · `Try Under 95 Minutes.`

**Do**
- Keep **one** metadata line (`Year · Cert · Runtime · Ends at`) and **two** synopsis lines on Browse.
- Use real Clearlogos. Fall back to Fraunces Soft SemiBold set in Warm Ivory (`-0.025em`).
- Show a Stone star and one decimal place in the right metadata column of each rated anime
  spine entry when at least two entries have AniList scores. Keep TV scores free of provider names, badges, and
  color coding. Phone Remote Title Detail can add one Stone provenance word, as in
  `★ 8.6 · AniList`.
- Show progress as slim bars (`3–4px`, Quiet Champagne `#E9DABB` lamplight filaments on card progress pills, detail watched bars, trailer & OSD scrub, start-time tracks, and countdowns) or radial rings. Show watched as a quiet Warm Ivory check.
- State hardware truth plainly in source rows: optical badge, cached state, remux, size.
- Put remote hints at the bottom in 22px Stone, with the key name (`OK`, `Back`) in Bold ivory:
  on Browse the left hint names where Back steps out to (`Back  A24` / `Back  HBO` /
  `Back  Summer 2026` from the grid, `Back  Tabs` from the strip, `Back  Menu` from the tabs;
  other screens keep `← Menu`), contextual `OK` / `Hold OK` on the right. The strip hint names
  its tier (`Left / Right  Switch studio`, `… network`, `… season`, `… genre`, `… list`), and so
  does an empty shelf (`Nothing here yet` · `Try another studio.`).

**Don't**
- No neon, saturated badges, pill clusters, retired iris hexes, or solid cream/champagne surface fills replacing dyed velvet controls.
- No hover states or cursor assumptions. Everything is D-pad.
- No text smaller than 20px. Don't put text over art without a scrim.
- Don't cover the center of the picture during playback.

### 6.2 Projection Glass subtitles (`VelvetSubtitleView.kt`, `CaptionConfig.kt`, `CaptionNormalizer.kt`)

**Styles**, in Settings → Subtitles:

| Style | Plate | Scrim | Ink treatment |
| :--- | :--- | :--- | :--- |
| **Minimal** (default) | None | None | Crisp White `#F6F6F4` (configurable: Warm Ivory / Cinema Gold), subtle dark obsidian hairline edge, directional down-left drop shadow |
| **Glass** | Tight stepped per-line espresso glass silhouette (concave fillets, 1px hairline) | Glass scrim | 2-pass soft shadow (`10px` at 32%, `2px` at 55%) |
| **Cinema** | None | Stronger scrim | 3-pass soft cinema halo (`18 / 6 / 2px`), no contour |
| **High Contrast** | Tight stepped `#0A0908` at 86%, stronger hairline | Glass scrim | No shadow, Bold, high-contrast ink, +4px |

**Placement.** The resting safe rect is `y 96–980`. When the OSD opens, captions lift to
`y 196–868` so they never collide with controls. Multi-cue stacks are drawn bottom-up with a
`12px` gap. Top-band cues stay at the top.

**Stream styling.** **Velvet** (default) strips gaudy embedded paint: neon CEA-608/708 colors,
opaque per-line blocks, monospace and size jumps. It keeps the meaning: italics, speakers, SFX,
line breaks, ruby, and top/bottom placement. Bitmap subtitles are drawn at 94% alpha.
**As authored** honors the stream's own colors and positions.

**Do:** keep captions inside the measure. Let speaker and SFX semantics carry through color and
scale, not brackets in other colors.
**Don't:** add oxblood or adaptive colors to captions, use pure white `#FFFFFF`, or blur video
(we can't, and faking it with opaque boxes breaks the glass).

### 6.3 Launcher, adaptive & monochrome icons (`client-tv/android/.../res`)

- **Banner** (`drawable-nodpi/velvet_banner.png`, `1280×720` exact `16:9`): full-bleed Pressed-Merino
  Velvet Oxblood wool ground with warm upper-left lamp falloff and the centered Two-Nap horizontal
  lockup (Warm Ivory / Champagne-Stone Notched Swatch + outlined `Fraunces` Soft SemiBold lowercase
  `velvet`). No colliding background watermark.
- **Adaptive background** (`drawable-nodpi/ic_velvet_background.png`, `432×432`): full-bleed
  Pressed-Merino Velvet Oxblood wool felt (`#5C1420` with-nap, `#3D0C15` against-nap, `#7A1E2E` sheen,
  `#24070D` subsurface pores). No mark lives in the background layer.
- **Adaptive foreground** (`drawable-nodpi/ic_velvet_foreground.png`, `432×432`): raised Two-Nap
  Notched Swatch (Warm Ivory `#F5EFEA` upper-left with-nap + Warm Champagne-Rose Stone lower-right
  against-nap along the exact 45° corner bisector, Quiet Champagne upper-left grazing catch, soft
  contact shadow) scaled to `56%` (`~60.5dp` box / `53dp` glyph) inside the `66dp` adaptive safe zone.
- **Monochrome** (`drawable/ic_velvet_monochrome.xml`, API 33+): single-tone flat `#FFF5EFEA`
  optical micro-cut Notched Swatch silhouette (`56%` scale) — no diagonal split, gradient, or shadow.
- `android:icon` and `android:roundIcon` both point at `@mipmap/ic_launcher`. The app label is
  **Velvet**.
- **In-app TV mark** (`BRAND_SWATCH_FRAG_SRC` in `shaders.zig`, `32×32` box / `28px` mark): optical
  miniature of the pressed-felt cushion using the active dye's lifted `with`/`sheen` planes, exact 45°
  diagonal bisector, optical micro-cut V-notch, derivative-aware `fwidth` AA, and a crisp ~1px Quiet
  Champagne (`#E9DABB`) upper-left grazing rim + lifted dye-sheen selvedge so all 5 Swatch Book dyes
  remain unmistakable against `#0A0908` Mineral Obsidian from 10 feet.

### 6.4 Mobile Web Remote PWA (`web-remote/`)

- **Identity:** inline Notched Swatch + `Fraunces` Soft SemiBold `velvet` lockup header (`22px` outlined SVG, `aria-label="Velvet"`), Notched Swatch favicon and PWA icons. Manifest `name` is "Velvet Remote", `short_name` is "Velvet", and `theme_color` / `background_color` are `#0A0908`, so splash and status bar match the canvas.
- **Layout:** single column, `max-width 460px`, 16px gutters plus safe-area insets. A flex `.nav-deck` (`132–248px`, `container-type: size`) switches between the classic circular **D-Pad** and the dyed upholstery **Velvet Pad**, keeping the 4-key thumb row (`Back · Home · Trailer · Search`) clear of the bottom bar at `390×844` and `375×667`. Every touch target is **≥44px**.
- **Color (5-Dye Felt Swatch Book + Quiet Champagne Lamplight):** Obsidian `#0A0908` canvas, Espresso `#131110` surfaces, Basalt `#1C1917` resting controls, dyed velvet felt for all physical controls (Velvet Pad, Pause, active pills/tabs), and Quiet Champagne `#E9DABB` reserved strictly for subtle lamplight highlights (hairline bevel rims, slim scrub filament, active tab icon, focus rings). Idle/neutral states default to **Velvet Oxblood** (`#5C1420`); active films quantize `AdaptivePalette.focus_rgb` via OKLCH hue into Oxblood, Bottle Green, Warm Ochre, Terracotta Rust, or Deep Teal.
- **Dynamic Watch Here tab:** the bottom mode bar runs 2 tabs (`Remote · Browse`) while idle and expands a center `Watch Here` tab when a stream is catchable or playing on this phone. Tapping `Watch Here` while the TV plays opens a staged confirmation pane with an explicit **`Watch here`** commit button so brushing the tab bar never pauses the living room.
- **Bedside controls:** active Watch Here surfaces an inline `Late-night audio` switch and 5-step Sleep timer pills (`Off · 15m · 30m · 45m · End`) beneath the player while stepping the active dye down to a low-glare hairline.
- **Icons:** 24-unit line icons, `22px`, `stroke-width 1.9`, round caps and joins. Only play, pause and stop are solid.
- **Connections & Tonight:** Browse keeps its 3-column poster grid, retyped in `Plus Jakarta Sans` + `JetBrains Mono`. Tonight shelves keep one muted reason line (`Ends at 10:43 PM`), never two.

**Do:** keep the pad deck in the thumb zone, mirror TV state honestly ("Connecting…", "No TV connected"), and keep diagnostics behind "Brain details".
**Don't:** put text on Warm Ochre sheen (`#B36E1E`), flood solid cream/champagne fills onto felt buttons, reintroduce retired iris hexes, or add marketing copy.

### 6.5 Fallback & recovery states

Velvet degrades with dignity. A broken state still looks like Velvet and always tells the viewer
what to do next.

- **TV fallback** (`VelvetFallbackView.kt`): shown when `libvelvet_engine.so` is missing or fails.
  Obsidian canvas with an Oxblood sheen radial halo (`#7A1E2E → #5E1220 → 0`), the **`velvet_lockup`**
  VectorDrawable (Notched Swatch + Fraunces Soft SemiBold `velvet`), and two Espresso `#131110` cards (radius `28`):
  **Brain** (Oxblood muted heading, status dots in sage or pewter, "Press OK to reconnect") and
  **Pair your phone** (80px JetBrains Mono code grouped `XXX XXX`). During playback it collapses to
  a scrimmed OSD with a Quiet Champagne `#E9DABB` scrub fill, Warm Ivory thumb, and Mono timecodes, or a small Espresso "Trailer" pill.
- **Brain "remote unavailable" page** (`remote_fallback()` in `http.rs`): espresso card with an
  Oxblood muted eyebrow micro-caps (`Companion Remote`), the inline outlined Notched Swatch +
  `Fraunces` Soft SemiBold `velvet` lockup SVG, and the message in Stone. Test-locked colors.
- **In-engine empty and error states:** a serif headline plus one plain sentence that names the fix
  ("Couldn’t reach your Velvet Brain", "Check brain connection and refresh").

**Do:** keep the mark, palette and type identical to the healthy state. Pair every error with a
recovery action. Confine technical detail (engine reason, URLs, `adb` hint in debug builds only)
to clearly secondary lines.
**Don't:** show stack traces, raw status codes or jargon as the headline. Don't switch to a stock
Android/browser error look.

### 6.6 Title card, GitHub & social collateral

- **Title card & Open Graph** (`velvet-titlecard-16x9.svg`, baked with Pressed-Merino Wool Felt via `scripts/render-brand-assets.mjs` to `site/public/assets/brand/og-titlecard.png` at `1200×675` and `assets/brand/velvet-github-social-1280x640.png` at `1280×640` for GitHub social previews): the centered Two-Nap horizontal lockup (Notched Swatch + `Fraunces` Soft SemiBold `velvet`) over the full-bleed Pressed-Merino Velvet Oxblood wool field, finished with a subtle 1px Quiet Champagne (`#E9DABB`) top-edge lamplight hairline.
- **GitHub README:** Treat `README.md` as the product's compact front page (reference matrices, hardware compatibility, CLI catalogs, and roadmap belong in `docs/`). Lead with the horizontal lockup SVG (`<picture>` switching between `velvet-lockup-dark.svg` and `velvet-lockup-light.svg`, `alt="Velvet"`), restrained `flat-square` badges in brand tokens only (Velvet Oxblood `#5C1420`, Smoked Espresso `#131110`, Warm Basalt `#1C1917`, Quiet Champagne `#E9DABB` — licenses and release status only, never toolchain walls), the Pressed-Merino Oxblood TV + Phone composite hero (`docs/images/readme-hero.webp`), and the light/dark split-brain overview SVG (`assets/brand/velvet-architecture-{dark,light}.svg`). No ecosystem or rainbow colors, and no version numbers baked into images.
- **Writing about Velvet:** **Velvet** (capitalized) in prose, never `VELVET` or `velvet` outside the
  wordmark itself.

---

## 7. Voice & copy

Velvet talks like a calm projectionist: brief, warm, exact. The viewer is on a couch with a
remote, so every word has to be readable at 10 feet and actionable with five buttons.

### 7.1 Principles

1. **Say what's happening, then what to press.** Name the physical control: *OK*, *Back*,
   *Down*, *Right*.
   - "Couldn’t load episodes — press OK to try again"
   - "No cached streams found for this title — press Back to close."
2. **Calm, never alarmed.** No exclamation marks, no "Oops", no blame.
   - "Gathering titles…" · "Finding the best sources for your setup…" · "Fresh picks arrive from your Velvet Brain in a moment."
3. **Hardware truth, in plain words.** Be specific when it helps the viewer choose:
   "Optical native", "Optical downmix", "Heavy for optical", "HDMI passthrough", "Ends at 9:42 PM".
4. **No jargon in viewer-facing UI or public marketing copy.** "Transcode", "byte-probe", "demux",
   "remux", "Cues", "Rust", "Zig/GLES", "Wasm32", "Debrid", "WebSocket", "JNI", status codes, and
   URLs belong only in diagnostic panels, README architecture notes, or a quiet builder footnote —
   never in headlines or consumer feature pitches. Sell what people actually feel: *fast, quiet,
   smart, starts immediately, sound works on the first try, take the movie to bed.*
5. **Personal, self-hosted.** It's *your* brain: "Couldn’t reach your Velvet Brain", "Open
   Velvet on a TV and it appears here."
6. **No hype inside the product.** Positioning lines (PRIVATE LIVING ROOM CINEMA) live on brand
   surfaces only.

### 7.2 Mechanics

| Pattern | Rule | Examples |
| :--- | :--- | :--- |
| Playback verbs | One word | Play · Resume · Pause · Stop |
| TV action buttons | Short, Title Case | Choose Source · From Beginning · Episodes |
| Settings rows, statuses, web buttons | Sentence case | Reduced motion · Stream styling · Copy pair code · Pair another device |
| Product nouns | Capitalized | Velvet · Velvet Brain · Phone Remote · Companion Remote |
| Micro-caps labels | UPPERCASE, a noun phrase, no punctuation | SEASONS · PAIR CODE · OPEN ON YOUR PHONE |
| Separators | Spaced middle dot | `S1 · E4` · `LAN  ·  Tailscale` |
| In-progress | Present participle plus a real ellipsis `…` | Connecting… · Loading trailer… |
| Punctuation | Curly apostrophes and quotes, an em dash with spaces for a recovery clause | Couldn’t · Results for “Dune” |
| Codes | Grouped in threes | `482 913` |
| Hints | Control, then action | `OK Select  ·  Right Close` · `Hold OK for details` |

### 7.3 Don'ts

- ✗ "Error 503: upstream timeout" → ✓ "Couldn’t reach brain" + "Check brain connection and refresh"
- ✗ "Awesome! You're all set 🎉" → ✓ "Phone remote connected"
- ✗ "Click here" (there is no cursor) → ✓ "Press OK"
- ✗ Shouty marketing copy on screens the viewer uses

---

## 8. Retired & forbidden

| Retired | Why | Guard |
| :--- | :--- | :--- |
| Iris neon `#8B7CFF` (legacy focus color, `[139,124,255]`) | Neon/highlighter accent, off-brand | `http.rs` test asserts absence from fallback HTML and CSS. `app.js` rejects it as a media accent |
| Plum-black `#06050C` (v1 canvas) | Cold plum, replaced by warm Mineral Obsidian | `http.rs` test asserts absence |
| Generic addon branding, neon pills, badge clusters | Clutter. The films bring the color | Design review |

---

## 9. Source-of-truth map & verification

| Concern | Canonical file |
| :--- | :--- |
| TV palette, type scale, tracking helper | `client-tv/engine/src/ui/theme.zig` |
| TV layout, micro-caps, lamp, scrims, copy | `client-tv/engine/src/ui/ui.zig` |
| Springs, tweens, reduced motion | `client-tv/engine/src/core/motion.zig`, `core/state.zig` |
| Font cuts, auto-tracking, atlas coverage | `client-tv/engine/src/render/text.zig` |
| Focus ring, bloom, ambient shaders | `client-tv/engine/src/render/shaders.zig` |
| Android colors, theme, icons, banner | `client-tv/android/app/src/main/res/` |
| Caption tokens and behavior | `CaptionConfig.kt`, `VelvetSubtitleView.kt`, `CaptionNormalizer.kt` |
| TV fallback | `VelvetFallbackView.kt` |
| Web Remote | `web-remote/index.html`, `styles.css`, `app.js`, `manifest.webmanifest` |
| webOS TV & marketing site | `client-tv/web-shell/styles.css`, `site/public/assets/site.css` |
| Brain fallback page and branding test | `crates/velvet-brain/src/http.rs` |
| Cross-surface focus/lamp contract gate | `scripts/check-contracts.py` (`check_focus_lamp_parity`) |
| Adaptive palette | `crates/velvet-artwork/src/lib.rs`, `crates/velvet-proto/src/lib.rs` |
| Master brand art & baker | `assets/brand/*.svg`, `assets/brand/*.png`, `assets/brand/velvet-macos.icns`, `assets/icon.svg`, `scripts/render-brand-assets.mjs` |

**When you change brand-bearing code, run:**

```bash
python3 scripts/check-contracts.py                                   # cross-surface Quiet Champagne parity
cargo test -p velvet-brain web_remote_brand_and_font_assets_hold_velvet_v3_locks  # locked web/fallback tokens
cargo test -p velvet-artwork                                         # adaptive palette + 4.5:1 floor
(cd client-tv/engine && zig build test)                              # springs, reduced motion, text atlas
(cd client-tv/android && ./gradlew testDebugUnitTest)                # caption normalizer, BrandResourcesTest
node scripts/render-brand-assets.mjs                                 # rebake Pressed-Merino PNGs & macOS .icns
bash site/scripts/sync-assets.sh --check                             # site copies & OG stamp match masters
cmp assets/icon.svg assets/brand/velvet-icon-1024.svg               # production icon == master
cmp web-remote/icons/favicon.svg assets/brand/velvet-favicon-32.svg # production favicon == master
```

Curated visual evidence for the current direction lives in [`docs/images/`](images/) (WebP
captures of the TV browse wall, detail trailer, source picker, playback OSD, pairing, settings,
and companion Web Remote). Running `./zig-out/bin/velvet-sim` writes fresh PNG captures to
`client-tv/engine/zig-out/sim-captures/` (gitignored).
