# Velvet Brand Language

The canonical reference for how Velvet looks, moves and speaks on every surface: the TV, the
subtitles, the launcher, the phone remote, the recovery screens, and anything we put on GitHub or
social.

Every value here was checked against the code merged on `master`. When this document and the code
disagree, **the code wins**. Fix whichever one is wrong, and log anything left unresolved in
[Known drift](#10-known-drift). Companion documents:

| Document | Owns |
| :--- | :--- |
| [`assets/brand/BRAND.md`](../assets/brand/BRAND.md) | The approved Parted Curtain identity: the either/or rule and the master asset inventory and wiring |
| [`docs/images/`](images/) | Curated simulator & web-remote showcase captures |
| [`docs/ARCHITECTURE.md`](ARCHITECTURE.md) | System design: why the TV UI floats over a hardware `SurfaceView` |
| **This document** | The unified rules: tokens, type, materials, motion, surface playbooks, voice |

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
10. [Known drift](#10-known-drift)

---

## 0. Quick reference

```text
CHROME (in-app)                          BRAND SURFACES ONLY
  #0A0908  Mineral Obsidian  canvas        #5C1420  Theatrical Oxblood  curtain glow
  #12100E  Smoked Espresso   surfaces      #4E121D  Deep Oxblood        focal warmth
  #1C1815  Warm Basalt       controls      #22080D  Oxblood Shadow      fold depth
  #F2EFEA  Warm Ivory        primary ink
  #DCD6CC  Body Ivory        body copy   TYPE
  #BDB6AB  Stone             secondary     Newsreader (Display opsz=72 / text cut)  editorial
  #8E877D  Pewter            tertiary      Noto Sans 400 / 500 / 700  TV functional
  #E9DABB  Quiet Champagne   the accent    Inter (variable, bundled)  Web Remote body
                                           TV micro-caps floor: 20px Bold +0.12em

MARKS: Parted Curtain V  ←  either / or  →  lowercase "velvet" wordmark. Never both.
```

---

## 1. Brand essence & positioning

**What Velvet is.** Velvet is a split-brain, headless-first living-room streaming engine. An
always-on brain keeps catalogs warm, ranks streams for each TV's real codec and audio path, and
syncs watch state. The TV client is a thin, fast cinema surface over the hardware decoder. Video
is never transcoded.

**What the brand has to say.** *Quiet theatrical craft instead of noisy streaming clutter.* The
direction is named **Projection Room × Monolith**:

- **Projection Room.** Warm mineral darkness, ivory ink and a single champagne lamp. It should feel
  like a private screening room, not a storefront. The films bring all the color.
- **Monolith.** One calm surface, generous space, one line of metadata, no badge confetti. The
  collapsible drawer gives the full 1920px canvas back to the art.
- **The Parted Curtain.** The identity: the moment the curtains open. On brand surfaces this is a
  restrained oxblood drape lit by an overhead projector throw. Inside the app the curtain is already
  open, so the oxblood goes away.

**Brand attributes, and what each one rules out:**

| We are | We are not |
| :--- | :--- |
| Calm, dark, warm | Neon, glossy, gamer-RGB |
| Editorial (serif display, micro-caps captions) | Generic app chrome, pill soup |
| Tactile (springs, lamp bloom, glass) | Bouncy, attention-seeking motion |
| Precise about hardware truth ("Optical native", "Ends at 9:42 PM") | Marketing claims inside the UI |
| Self-hosted and personal ("your Velvet Brain") | A branded addon or a streaming service |

Positioning lines that already exist in our brand art (outlined in `velvet-poster-2x3.svg` and
`velvet-titlecard-16x9.svg`): **PRIVATE LIVING ROOM CINEMA** · **ZERO TRANSCODE · PURE SIGNAL** ·
**4K HDR · DOLBY VISION · 60 FPS** · **THE PROJECTION ROOM**.

---

## 2. Mark architecture

### 2.1 Two marks, never together

| Mark | What it is | Master files |
| :--- | :--- | :--- |
| **Parted Curtain `V`** | Two asymmetric tapering folds that almost meet at the base: a wide warm-ivory fold (left) and a narrower champagne "gilt" fold (right), with a thin parting gap where light comes through | `velvet-mark-color.svg`, `velvet-mark-mono-light.svg`, `velvet-mark-mono-dark.svg`, `velvet-favicon-32.svg` (micro-cut) |
| **`velvet` wordmark** | Lowercase `velvet` in Newsreader Display, optically kerned and outlined to font-independent paths | `velvet-wordmark-dark.svg` (ivory, for dark grounds), `velvet-wordmark-light.svg` (obsidian, for light grounds) |

### 2.2 The either/or rule (Netflix / Criterion standard)

1. **Never lock the marks up.** No `V` beside, above, below or behind `velvet`, on any surface,
   at any size.
2. **Never substitute.** The Parted Curtain `V` never replaces the initial `v` of `velvet`.
3. **Pick by shape.** Square, micro and atmospheric showcase surfaces get the **symbol**. Wide,
   editorial and navigation surfaces get the **wordmark**.
4. **The symbol carries no text.** Supporting captions (micro-caps lines on the poster and title card)
   are allowed, but they must never spell the product name next to the `V`.

The rule is enforced in the master art itself. The TV banner's wordmark group is commented
"Netflix / Criterion Rule: zero double-V", and the poster's emblem group "Either/Or: emblem speaks
alone".

### 2.3 Surface matrix

| Surface | Mark | Production file |
| :--- | :--- | :--- |
| Master app icon `1024×1024` | `V` | `assets/icon.svg` (byte-identical to `assets/brand/velvet-icon-1024.svg`) |
| Android adaptive icon (API 26+) | `V` | `client-tv/android/app/src/main/res/mipmap-anydpi-v26/ic_launcher.xml` → `drawable/ic_velvet_background.xml` + `drawable/ic_velvet_foreground.xml` |
| Android themed/monochrome icon (API 33+) | `V` (mono) | `mipmap-anydpi-v33/ic_launcher.xml` adds `drawable/ic_velvet_monochrome.xml` |
| Android TV / Fire TV launcher banner `320×180dp` | **wordmark** | `drawable/velvet_banner.xml` (viewport `1280×720`), set as `android:banner` in `AndroidManifest.xml` |
| Web Remote favicon (`32` / `16px`) | `V` micro-cut | `web-remote/icons/favicon.svg` (byte-identical to `velvet-favicon-32.svg`) |
| Web Remote PWA icons | `V` | `web-remote/icons/icon.svg`, `icon-192.png`, `icon-512.png`, `icon-maskable-512.png`, `apple-touch-icon.png` (180). All are rendered from `velvet-icon-1024.svg`. Its `V` stays within 302/1024 of the center, inside the 409.6 maskable safe circle, so the master doubles as the maskable source |
| Brain fallback page favicon | `V` micro-cut | Inline data-URI in `remote_fallback()`, `crates/velvet-brain/src/http.rs` |
| TV top bar (`velvet │ ≡ Movies`) and slide drawer | **wordmark** | `client-tv/engine/src/ui/ui.zig` `buildTopBar` / drawer (live Newsreader text) |
| Web Remote header | **wordmark** | `web-remote/index.html` `.wordmark-svg` (inlined master wordmark path) |
| TV fallback / recovery screen | **wordmark** | `VelvetFallbackView.kt` (live Newsreader Display) |
| Brain "remote unavailable" page | **wordmark** | `<h1>velvet</h1>` in `remote_fallback()` |
| Boot / pre-roll title card `16:9` | `V` | `assets/brand/velvet-titlecard-16x9.svg` (`1920×1080`) |
| Theatrical teaser poster `2:3` | `V` | `assets/brand/velvet-poster-2x3.svg` (`1000×1500`) |
| README / repo collateral | outlined wordmark SVG (`<picture>` dark/light), the word **Velvet** in prose | `README.md` |

### 2.4 Parted Curtain construction

Measured from `velvet-mark-color.svg` (`viewBox 0 0 100 100`):

| Property | Master | Micro-cut (`velvet-favicon-32.svg`) |
| :--- | :--- | :--- |
| Mark bounds | x `14.5–85.5`, y `17–83` (71 × 66, ≈ 1.08 : 1) | x `13–87`, y `16–84` (74 × 68) |
| Ivory fold top width | `23.0` | `25.0` (bolder) |
| Champagne fold top width | `13.3` | `17.5` (bolder) |
| Fold tips at base | `3.1` each | `4.2` each |
| Parting gap at base | `5.0` (x `47.5–52.5`) | `6.8` (x `46.6–53.4`) |
| Colors | `#F2EFEA` left · `#E9DABB` right | same, on an oxblood tile |

The asymmetry carries meaning. The ivory fold is the dominant drape and the champagne fold catches
the light. **Never mirror the mark, equalize the folds, close the gap, or swap the fold colors.**

On dimensional brand surfaces (`icon-1024`, adaptive foreground, title card, poster) the folds take
tactile gradients:

- Ivory fold: `#FAF7F2 → #F2EFEA → #DCD5C9`
- Champagne fold: `#F5E9D0 → #E9DABB → #C6AC7D`
- Grounded drop shadow (`#000` at ≈26% in the adaptive layer) and a faint central aperture
  hair-beam in champagne.

### 2.5 Clear space & sizing

All measured from the merged masters. Treat these proportions as the minimum clear space when you
build new art.

| Asset | Mark size | Placement |
| :--- | :--- | :--- |
| `icon-1024` / `assets/icon.svg` | 458 × 426 px (**≈45% of tile width**) | Centered on x; optical center y≈528 (slightly low, leaving headroom for the lamp cone). Full-bleed square, platform applies the mask |
| Adaptive foreground (`108dp` canvas) | 45.8 × 42.6 dp | Fully inside the **66dp safe zone** (21–87dp) with ≥10dp to spare on every side, so any launcher mask shape is safe |
| Favicon micro-cut (`32px`) | 18.9 × 17.4 px (**≈59% of tile**) | On a `rx=7` rounded oxblood tile. It runs larger and bolder so it reads at 16px |
| Title card `1920×1080` | 273 × 254 px (≈14% of width) | Centered x=960, cy≈502, inside CinemaScope 2.39:1 matte guides |
| Poster `1000×1500` | 494 × 459 px (≈49% of width) | Monumental centerpiece, cy≈690, inside a proscenium frame with registration ticks |
| Wordmark masters | 349.7 × 105.7 units | **Exactly 24 units clear space on all four sides** inside the `397.7 × 153.7` viewBox (≈ 0.23 × wordmark height). Never crop the viewBox tighter |
| TV launcher banner | wordmark 680 × 207 of 1280 × 720 (**≈53% width**) | Centered on x (299.8→980.2), baseline y=422, inside a 28px-inset proscenium hairline |

**Minimum sizes.** Use the master `V` at 24px and up. Below 24px, use only the micro-cut
(`velvet-favicon-32.svg`). The wordmark has no outlined master below 22px tall (the Web Remote
header size). Don't go smaller.

### 2.6 Wordmark specification

- **Face:** Newsreader Display (`opsz=72` static instance), lowercase only.
- **Base tracking:** `-0.022em`.
- **Optical pair kerning** (outlined into the master paths): `v-e −0.048em`, `e-l −0.012em`,
  `l-v −0.026em`, `e-t −0.016em`.
- **Color:** Warm Ivory `#F2EFEA` on dark grounds, Mineral Obsidian `#0A0908` on light grounds.
  The wordmark is always solid and single-color. The banner allows only a subtle top-lit ivory
  gradient (`#FAF7F2 → #F2EFEA → #DED7CC`) with a soft drop shadow.

How each surface renders the wordmark:

| Surface | Rendering | Size | Tracking / kerning |
| :--- | :--- | :--- | :--- |
| Launcher banner, Web Remote header, `velvet-wordmark-*.svg` | **Outlined master paths** (identical path data) | Banner 680 units wide, remote `22px` tall | Baked in |
| TV top bar and drawer | Live `FONT_SERIF` → display cut (≥34px) | `SIZE_WORDMARK` = `44px` | Engine auto-tracking `-0.022em` for serif ≥40px (`render/text.zig`) plus Newsreader GPOS kerning |
| TV fallback screen | Live `Newsreader-Display.ttf` | `76px` | `letterSpacing = -0.022` |
| Brain fallback page | Live CSS `Newsreader` 400 | `2rem` | `letter-spacing: -0.022em` |

Use the outlined masters wherever the wordmark is an image. Use live text only inside the
engine, Android views or HTML, where the bundled Newsreader font is guaranteed.

### 2.7 Monochrome & micro-cut

- **`velvet-mark-mono-light.svg`**: both folds `#F2EFEA`, for light-on-dark badges and lockups.
- **`velvet-mark-mono-dark.svg`**: both folds `#0A0908`, for print and light grounds.
- **`ic_velvet_monochrome.xml`**: both folds `#F2EFEA` at the adaptive transform
  (`scale 0.645`, `translate 21.75, 23.35`). Android 13+ re-tints it to the user's theme, so the
  shape has to carry the mark on its own.
- **Micro-cut favicon**: always on its oxblood tile (`#48101A → #14090B → #0A0908` radial, `rx=7`).
  Never drop the bare micro-cut onto a light browser tab strip.

### 2.8 Misuse

- ✗ `V` + `velvet` side by side, stacked, or `V` as a watermark behind the wordmark
- ✗ `Velvet` / `VELVET` as a logotype (the wordmark is lowercase; prose uses **Velvet**)
- ✗ Swapping the wordmark's `v` for the Parted Curtain
- ✗ Re-typesetting the wordmark in another serif, or in Newsreader without the pair kerning
- ✗ Recoloring folds (no champagne-left, no oxblood folds, no gradients outside §2.4)
- ✗ Outlines, bevels, glows, neon strokes, or rotation
- ✗ Putting the mark on busy key art without the oxblood/obsidian ground

---

## 3. Color architecture

### 3.1 In-app chrome palette

This is the full palette for the TV UI, the phone remote and the recovery screens. There is
**one accent**. Everything else is warm neutral.

| Token | Value | Role | Defined in |
| :--- | :--- | :--- | :--- |
| Mineral Obsidian | `#0A0908` | Canvas, OLED ground, scrim base, light-ground ink | `theme.zig` `N_CANVAS`, `colors.xml` `velvet_canvas`, CSS `--canvas` |
| Smoked Espresso | `#12100E` | Elevated cards, sheets, ink on champagne (`ON_ACCENT`) | `colors.xml` `velvet_surface`, CSS `--surface` / `--on-accent` |
| Warm Basalt | `#1C1815` | Controls, inputs, keys, progress tracks | `theme.zig` `COLOR_BASALT`, CSS `--control` |
| Warm Ivory | `#F2EFEA` | Primary ink, focused-button fill, primary `V` fold | `COLOR_INK`, `velvet_ivory`, `--text` |
| Body Ivory | `#DCD6CC` | Synopsis and body paragraphs | `COLOR_BODY` |
| Stone | `#BDB6AB` | Secondary text, icons, unfocused drawer items | `COLOR_STONE`, `--muted` |
| Pewter | `#8E877D` | Tertiary text, hints, micro-caps headings, idle borders | `COLOR_PEWTER`, `--control-border` |
| Quiet Champagne | `#E9DABB` | The accent: focus ring, lamp bloom, active markers, progress, secondary `V` fold | `COLOR_ACCENT`, `velvet_accent`, `--accent` / `--focus-ring` |
| Ivory plate | `rgba(242,239,234,0.065)` | Resting tile and plate fill | `COLOR_PLATE` |
| Divider | `rgba(242,239,234,0.14)` | Hairlines, card borders | `COLOR_DIVIDER`, `--divider` |
| Glass | `rgba(24,19,16,0.84)` | Smoked-espresso glass panels (see §5.1) | `ui.zig`, trailer pill |
| Lamp | `rgba(233,218,187,0.18)` | Warm bloom around focus | `ui.zig`, `render/shaders.zig` |

Android's window theme (`values/styles.xml`) paints window, status bar and navigation bar
`#0A0908` and sets `colorAccent` to `#E9DABB`. Nothing white ever flashes on boot.

### 3.2 Theatrical Oxblood: brand surfaces only

| Token | Value | Role |
| :--- | :--- | :--- |
| Theatrical Oxblood | `#5C1420` | Restrained plush curtain glow |
| Deep Oxblood | `#4E121D` | Center radial focal warmth behind the mark |
| Oxblood Shadow | `#22080D` | Mid-falloff drapery fold depth |

**Where oxblood is allowed:** app icon and adaptive background, launcher banner, favicon and PWA
tiles, title card, poster, and repo/social collateral.

**Where oxblood is forbidden:** anywhere in TV browsing, detail, episodes, search, settings,
pairing, the playback OSD and subtitles, **and in the Web Remote and brain fallback page**.
Inside the player the films supply the color.

**Gradient derivatives.** The master art builds its drapes from oxblood-family stops near the
tokens: `#52131E`, `#4A111B`, `#48101A`, `#5B1421`, `#27090F`, `#1E080C`, and fold highlights
`#6B1927` / `#6E1928` / `#7A1D2D`, all falling off into obsidian (`#0B0908 … #070605`). These live
only inside gradients. **Never use a derivative as a flat fill or a UI token.**

**The companion lamp spill.** The phone remote and the brain fallback page have no film art to
supply warmth, so their canvas carries one faint top radial of **Quiet Champagne**, a projector
lamp spilling from above:
`radial-gradient(120% 44% at 50% -10%, rgb(233 218 187 / 0.06), transparent 68%)`. The brain page
uses `45%` height. At its brightest it lifts the canvas from `#0A0908` to about `#110F0D`. It is
test-locked: `web_remote_and_fallback_use_v2_branding_and_manual_pairing_ui` in
`crates/velvet-brain/src/http.rs` asserts the champagne spill and the **absence** of the old
oxblood glow (`rgb(78 18 29)`). These are in-app chrome, so oxblood doesn't belong here
(BRAND.md §2).

### 3.3 Functional state colors

These are the only non-palette hues allowed in chrome. Each one has a single job:

| Value | Job | Where |
| :--- | :--- | :--- |
| `#9AC8A2` sage | "Online / connected" status dot | CSS `--online`, `VelvetFallbackView.ONLINE` |
| `#E6C184` warm amber | Warning / attention state in Setup & Diagnostics | CSS `--warn` |
| `#E5A09A` dusty rose | Inline form error text | `.pair-feedback[data-state="error"]` |
| `#C9D3D6` cool slate | Third speaker color in captions | `VelvetCaptionTokens.SPEAKER_PALETTE` |

All four are muted on purpose. If you need a new state color, keep it muted and pass 4.5:1 on
`#12100E` (§3.5). Never use pure red, green or blue.

### 3.4 Adaptive poster-matched palette

The brain extracts an `AdaptivePalette` from every poster (`extract_adaptive_palette` in
`crates/velvet-artwork/src/lib.rs`) and sends it in `velvet-proto`:

```rust
pub struct AdaptivePalette {
    pub focus_rgb:    [u8; 3], // default [233, 218, 187]  Quiet Champagne
    pub ambient_rgb:  [u8; 3], // default [24, 19, 16]     Smoked Espresso
    pub on_focus_rgb: [u8; 3], // default [18, 16, 14]     On-Accent
}
```

**Extraction rules:**

1. Sample about 12,000 pixels and skip transparent ones. Weight each pixel by *vibrance*
   (saturation, plus a preference for mid-lightness near 0.52). The heaviest 4-bit color bucket wins.
2. **Near-greyscale art (saturation < 0.18) gets warm champagne hue 40° at saturation 0.48.** Grey
   posters stay in the brand.
3. Clamp saturation to `0.46–0.90` and focus lightness to `0.50–0.72`.
4. **4.5:1 WCAG floor.** Lighten in 0.008 steps until `focus_rgb` reaches ≥4.5:1 against
   `#0A0908`. If it still fails, fall back to a desaturated (×0.35) pale tint at lightness 0.88.
5. `ambient_rgb` is the same hue at saturation `×0.46` (clamped `0.16–0.42`) and lightness `0.095`,
   which is always a deep, moody tint.
6. `on_focus_rgb` is whichever of Warm Ivory `#F2EFEA` or `#12100E` has the higher contrast on the
   focus color.

**How each surface uses it:**

| Surface | Rule |
| :--- | :--- |
| TV focus ring | **Always Quiet Champagne.** The poster palette never recolors the 2px ring |
| TV lamp bloom | Starts champagne at the ring and drifts toward `mix(warm, focus_rgb, 0.5)` over 6→20px outside the art (card shader in `render/shaders.zig`) |
| TV ambient backdrop | `ambient_rgb` is desaturated (`mix(lum, rgb, 0.45)`), warmed, and **capped at ~8% lift over the obsidian floor** |
| Web Remote `--media-accent` | Now Playing border, glow, scrub fill, primary play button and optical badge take the poster's `focus_rgb`. `legibleAccent()` in `web-remote/app.js` re-checks 4.5:1 on `#0A0908`, lightening in 12% steps. Legacy iris `[139,124,255]` is rejected and falls back to champagne |
| Captions, OSD text, wordmark | Never adaptive |

### 3.5 Contrast guarantees

WCAG 2.x ratios, computed from the tokens:

| Pair | Ratio | | Pair | Ratio |
| :--- | ---: | --- | :--- | ---: |
| Ivory `#F2EFEA` / canvas | 17.35 | | Ivory / espresso `#12100E` | 16.55 |
| Body Ivory `#DCD6CC` / canvas | 13.77 | | Stone / espresso | 9.44 |
| Stone `#BDB6AB` / canvas | 9.89 | | Pewter / espresso | 5.34 |
| Pewter `#8E877D` / canvas | 5.60 | | Champagne / espresso | 13.75 |
| Champagne `#E9DABB` / canvas | 14.41 | | `#12100E` on champagne | 13.75 |
| Caption ink `#ECE6DC` / canvas | 16.03 | | Ivory / basalt `#1C1815` | 15.38 |
| Ivory / Oxblood `#5C1420` | 11.62 | | Champagne / Oxblood | 9.65 |

**Rules:**

- Text reaches **≥4.5:1** against the surface it sits on. Pewter is the lightest-weight ink allowed
  on `#0A0908` and `#12100E`. Don't put Pewter text on Basalt (`4.96:1`, which passes, but only just).
- Adaptive accents are generated at ≥4.5:1 by construction (§3.4). Don't hand-pick poster colors.
- Text over moving video always gets a scrim or a plate (§5.3). Never rely on the art behind it.

---

## 4. Typography

### 4.1 Families

| Role | Family | Files |
| :--- | :--- | :--- |
| **Editorial display**: wordmark, section titles, hero fallbacks, drawer, modal titles, pair codes, Now Playing titles | **Newsreader** | Engine: `client-tv/engine/assets/Newsreader-Display.ttf` (static `opsz=72`), `Newsreader-Regular.ttf` (text cut). Android: `app/src/main/assets/fonts/Newsreader-Display.ttf`. Web: `web-remote/fonts/newsreader-regular.woff2` |
| **Functional UI (TV, Android)**: metadata, buttons, hints, micro-caps, captions, controls | **Noto Sans** | Engine: `NotoSans-Regular.ttf`, `NotoSans-Bold.ttf`. Android captions: `NotoSans-Medium`, `-MediumItalic`, `-Bold`, `-BoldItalic`, `-Regular` |
| **Companion body (Web Remote)**: labels, buttons, status, sheets | **Inter** (BRAND.md §3), Noto Sans as glyph fallback | Web: `web-remote/fonts/inter-variable.woff2` (Inter 4.1 variable, subsetted `wght 400–700` / `opsz 14` Latin + UI glyphs, preloaded; OFL in `Inter-OFL.txt`). Fallback: `noto-sans-regular/medium/bold.woff2` |
| Diagnostics only | System monospace | Brain URLs and `adb` lines in fallback/diagnostic panels, plus the remote's badges, timecodes and pair input |

**Optical sizing in the engine** (`render/text.zig`): serif at ≤30px uses the 16pt text cut, and
serif at ≥34px switches automatically to the high-contrast `opsz=72` display cut. Serif at ≥40px
gets automatic `-0.022em` tracking. The baked atlas covers ASCII, Latin-1, Latin Extended-A and
typographic punctuation, so curly quotes, `…`, `–`, `·` and accented titles render correctly.

### 4.2 10-foot TV type scale

Pixels at the `1920×1080` virtual canvas (`client-tv/engine/src/ui/theme.zig`):

| Token | px | Face | Use |
| :--- | ---: | :--- | :--- |
| `SIZE_HERO_SERIF` | 72 | Newsreader Display | Hero title fallback, pair code (`+0.04em`) |
| `SIZE_WORDMARK` | 44 | Newsreader Display | `velvet` wordmark, series section title. OSD title uses `44 + 4 = 48` |
| `SIZE_DRAWER_MAJOR` | 44 | Newsreader Display | Drawer: Movies · TV Shows · Anime |
| `SIZE_SEASON` | 40 | Newsreader Display | Season names, modal titles ("Phone Pairing") |
| `SIZE_EPISODE_TITLE_FOCUS` | 40 | Newsreader Display | Focused episode row |
| `SIZE_EPISODE_TITLE` | 34 | Newsreader Display | Episode rows |
| `SIZE_STRIP` | 34 | Newsreader | Genre / List word strip |
| `SIZE_DRAWER_MINOR` | 30 | Newsreader text cut | Drawer: Search · Settings |
| `SIZE_NAV` / `SIZE_TAB` / `SIZE_CLOCK` | 26 | Noto Sans | Top-bar section label, tab bar, clock |
| `SIZE_METADATA` | 25 | Noto Sans | The one metadata line (Year · Cert · Runtime · Ends at) |
| `SIZE_BUTTON` | 24 | Noto Sans (Bold when focused or primary) | Action buttons |
| `SIZE_SYNOPSIS` | 23 | Noto Sans Regular, Body Ivory | Two-line hero synopsis |
| `SIZE_BODY` / `SIZE_HINT` | 22 | Noto Sans | Overviews, couch hints |
| `SIZE_MICRO_CAPS` / `SIZE_OPTICAL` | **20** | Noto Sans Bold | Micro-caps labels, optical/source spec lines |

**The 20px floor.** Nothing on the TV renders smaller than 20px. Micro-caps are the smallest
type, and they make up for it with weight and tracking:

```zig
// ui.zig: Micro-caps label with generous editorial tracking (+0.12em).
text(s, theme.tracked(theme.FONT_BOLD, theme.SIZE_MICRO_CAPS, 0.12), theme.SIZE_MICRO_CAPS, color, 24);
```

Micro-caps are UPPERCASE, Noto Sans Bold 20px, `+0.12em`, line height 24, and colored Pewter (or
Champagne for the one label that names the panel's purpose, e.g. `COMPANION REMOTE`,
`PAIR CODE`). Separate groups with a spaced middle dot: `SEASON 2  ·  10 EPISODES`. The engine
uses two spaces on each side.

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
  - Speaker labels `#E9DABB` at `38/46` scale.
  - Multi-speaker colors map onto `#ECE6DC` / `#E9DABB` / `#C9D3D6`.
  - Leading speaker dashes are normalized to an en dash: `– `.

### 4.4 Web Remote type

From `web-remote/styles.css`:

| Element | Spec |
| :--- | :--- |
| Body | `15px/1.4` Inter (bundled variable font, preloaded). Noto Sans covers any glyph Inter lacks |
| Display headings | Newsreader (`newsreader-regular.woff2`, loaded at weight `500`). Titles use `500` at 16–22px (`.now-title` 17px, `.sheet-head h2` 22px) |
| Pair code | Newsreader 500 `36px`, `+0.08em` |
| OK key label | Inter 600 `15px`, `+0.14em` |
| Panel labels | Inter 600 `13px`, Champagne |
| Badges, timecode, pair input | Monospace (`11–18px`). The pair input uses `+0.14em` |
| Search input | `17px` (≥16px, so iOS doesn't zoom on focus) |

---

## 5. Materials, depth & motion

### 5.1 Materials

| Material | Recipe | Where |
| :--- | :--- | :--- |
| **Obsidian canvas** | `#0A0908`, opaque | Every screen ground |
| **Smoked-espresso glass** | Cached GPU backdrop blur behind the panel, tinted `rgba(14,12,10,0.84)`, crisp 1px right hairline, 56px cast shadow onto content | TV slide drawer (`450px`) |
| **Modal plate** | Screen dim `rgba(10,9,8,0.84)`, plate `rgba(24,19,16,0.96)` | Pairing modal, source picker |
| **Settings canvas** | Pure Mineral Obsidian `#0A0908` + whisper-quiet overhead champagne throw (`0.042`), `1px` drafting hairlines (`rgba(242,239,234,0.08)`), unboxed resting rows & open inspector | Settings (`BackdropMode.monolith`) |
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
| Textless poster title (`poster_has_title == false`) | bottom of the card, shader-rounded with it | eases in from 34% height, peaks `0.82`; Newsreader Warm Ivory title, ≤2 lines, never under 20px |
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

- **The lamp** (`ui.zig` `lamp()`): soft top-lit ivory fill, a **crisp 2px Quiet Champagne ring**
  and a warm champagne radial bloom (strength `0.16`). Used for drawer rows, settings rows, the
  source picker and episode rows.
- **Artwork halo** (card shader): a 2px champagne ring sitting **4px outside** the art, then a lamp
  bloom that drifts toward the title's own palette (§3.4). The bloom breathes.
- **Scale:** posters spring to **`1.06×`** and landscape cards to **`1.035×`**
  (`FOCUS_SCALE_TARGET` / `FOCUS_SCALE_LANDSCAPE`).
- **Recession:** unfocused posters rest at **80% luminance** (`UNFOCUSED_DIM`), and art outside the
  grid rests at 86%. It reads like a screening-room gallery wall, where the lit work is the one
  you're looking at.
- **Buttons, where fill follows focus:** the focused button is solid warm ivory with obsidian ink
  and a lamp glow (`0.18`, radius `12`, height `64`). The rest sit in smoked plate with a
  hairline rim. The primary action gets a brighter rim (40%), never a different fill. OK's
  target is never ambiguous.
- **Active vs focused:** the active drawer section shows an 8px champagne dot, and the focused row
  gets the lamp.
- **Web Remote:** `:focus-visible` gets a `2px` champagne outline at `2px` offset. D-pad wedges
  tint `rgb(233 218 187 / 0.24)` while pressed and `0.34` on keyboard focus.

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
  Pewter micro-caps (`DIRECTED BY`, `MUSIC BY`, `STUDIO`, `PART OF`), name in Newsreader 30
  (fitted down to 24), Stone at rest and Ivory with a 2px champagne underline when focused.
  Down from the bottom action row (or Right from the right column) enters slot 0; Up returns to
  the remembered action; Right from a lone button on an odd last row enters it too. Hint:
  `OK  See all films` (`See all titles` for series).
- **Connection Wall** is full screen on the Monolith canvas, with `velvet │ ← Connections` in the
  top bar. The trailer `video_hole` is torn down first. Role line at `y=150` in Champagne
  micro-caps (`DIRECTOR`, `COMPOSER`), name at `y=180` in Newsreader 72 (fitted down to 44), and
  sibling connections right-aligned in 30px Stone. The line at `y=272` (`272..306`) reads
  `11 films · 4 watched` at rest and the focused film (`Arrival · 2016 · 1h 56m · Watched March
  2024`) on the grid, at most four segments with later ones dropped. The 6-column grid starts at
  `y=344` (`256×384`, pitch 424) with peekFade: its clip opens at `y=316`, clear of that line,
  leaving ~20px above the 1.06× focused poster's ring and bloom. The film you came from carries
  an 8px Champagne dot inside a 2px Mineral Obsidian ring, so it holds on bright key art. The
  Back hint names the trail (`Back  Dune: Part Two`, `Back  Denis Villeneuve`) and restores exact
  focus; Home collapses the trail.
- **Search Entity Hops** sit under the search field: role in micro-caps over the name in
  Newsreader 28, with a person's count after a middle dot (`Denis Villeneuve · 6 titles`). A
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
- Use real Clearlogos. Fall back to Newsreader set in ivory, never to a generic sans.
- Show a Stone star and one decimal place in the right metadata column of each rated anime
  spine entry when at least two entries have AniList scores. Keep TV scores free of provider names, badges, and
  color coding. Phone Remote Title Detail can add one Stone provenance word, as in
  `★ 8.6 · AniList`.
- Show progress as slim champagne bars (4px) or radial rings. Show watched as a quiet check.
- State hardware truth plainly in source rows: optical badge, cached state, remux, size.
- Put remote hints at the bottom in 22px Stone, with the key name (`OK`, `Back`) in Bold ivory:
  on Browse the left hint names where Back steps out to (`Back  A24` / `Back  HBO` /
  `Back  Summer 2026` from the grid, `Back  Tabs` from the strip, `Back  Menu` from the tabs;
  other screens keep `← Menu`), contextual `OK` / `Hold OK` on the right. The strip hint names
  its tier (`Left / Right  Switch studio`, `… network`, `… season`, `… genre`, `… list`), and so
  does an empty shelf (`Nothing here yet` · `Try another studio.`).

**Don't**
- No oxblood, neon, saturated badges or pill clusters.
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

- **Banner** (`velvet_banner.xml`, `320×180dp`): the **wordmark only**, on an obsidian/oxblood
  radial (`#52131E → #27090F → #0F0B0A → #090807`). Pleated curtain shadows at the edges, a soft
  champagne projector throw from the top center, top/bottom vignette, and an inner proscenium
  hairline (`28px` inset, `rx 8`, `#E9DABB` at 12%, `1.5px`). **Never add the `V`.**
- **Adaptive background** (`ic_velvet_background.xml`): radial `#4E121D → #22080D → #0B0908 →
  #080706`, drapery folds, champagne lamp cone. No mark lives in the background layer.
- **Adaptive foreground** (`ic_velvet_foreground.xml`): the `V` only, at `scale 0.645`, inside the
  66dp safe zone, with its drop shadow and aperture hair-beam. Don't scale it up. Launchers crop
  up to the safe zone.
- **Monochrome** (`ic_velvet_monochrome.xml`, API 33+): flat ivory folds, no gradient or shadow.
- `android:icon` and `android:roundIcon` both point at `@mipmap/ic_launcher`. The app label is
  **Velvet**.

### 6.4 Mobile Web Remote PWA (`web-remote/`)

- **Identity:** wordmark header (`22px` outlined SVG, `aria-label="Velvet"`), micro-cut favicon,
  Parted Curtain PWA icons. Manifest `name` is "Velvet Remote", `short_name` is "Velvet", and
  `theme_color` / `background_color` are `#0A0908`, so splash and status bar match the canvas.
- **Layout:** single column, `max-width 460px`, 16px gutters plus safe-area insets. The D-pad is
  `min(68vw, 29dvh, 288px)` (smaller on short phones and with the setup banner, so Back/Home/Trailer stay above the mode bar). Every touch target is **≥44px**.
- **Color:** chrome palette plus the champagne lamp spill (§3.2). No oxblood. The live media accent
  comes from the playing poster (§3.4) and resets to champagne when idle.
- **Icons:** 24-unit line icons, `22px`, `stroke-width 1.9`, round caps and joins. Only play,
  pause and stop are solid.
- **Connections:** Title Detail chips mirror the TV strip: role in Pewter micro-caps
  (`10.5px`, Bold, `+0.12em`) over the name in Newsreader 17 Stone, Ivory when pressed. The
  Connection Sheet sits on the canvas with a Champagne micro-caps role and a Newsreader 30 name;
  the origin film keeps an 8px Champagne dot.
- **Tonight:** a leading `Tonight` chip with lights-out picks. Each poster on a Tonight shelf gets
  exactly one 12px muted reason line (`Ends at 10:43 PM`), never two.

**Do:** keep the D-pad in the thumb zone. Mirror TV state honestly ("Connecting…", "No TV
connected"). Keep diagnostics behind "Brain details".
**Don't:** put the `V` in the header, add marketing copy, or use any accent other than champagne
or the poster accent.

### 6.5 Fallback & recovery states

Velvet degrades with dignity. A broken state still looks like Velvet and always tells the viewer
what to do next.

- **TV fallback** (`VelvetFallbackView.kt`): shown when `libvelvet_engine.so` is missing or fails.
  Obsidian canvas with a champagne radial halo (`α 0.18 → 0.055 → 0`), the **`velvet` wordmark**
  (76px), and two espresso cards (radius `28`): **Brain** (status dots in sage or pewter,
  "Press OK to reconnect") and **Pair your phone** (92px Newsreader code grouped `XXX XXX`). During
  playback it collapses to a scrimmed OSD or a small glass "Trailer" pill.
- **Brain "remote unavailable" page** (`remote_fallback()` in `http.rs`): espresso card with a
  champagne eyebrow micro-caps (`Companion Remote`), the `velvet` wordmark in Newsreader, and the
  message in Stone. Test-locked colors.
- **In-engine empty and error states:** a serif headline plus one plain sentence that names the fix
  ("Couldn’t reach your Velvet Brain", "Check brain connection and refresh").

**Do:** keep the mark, palette and type identical to the healthy state. Pair every error with a
recovery action. Confine technical detail (engine reason, URLs, `adb` hint in debug builds only)
to clearly secondary lines.
**Don't:** show stack traces, raw status codes or jargon as the headline. Don't switch to a stock
Android/browser error look.

### 6.6 Title card, poster, GitHub & social collateral

- **Title card** (`velvet-titlecard-16x9.svg`): the `V` alone, centered, on the oxblood drape, with
  CinemaScope matte guides and a micro-caps caption, **THE PROJECTION ROOM**.
- **Poster** (`velvet-poster-2x3.svg`): the monumental `V`, a projector beam and center light seam,
  pleats, 35mm grain, a proscenium frame with registration ticks, a header (*PROJECTION ROOM ·
  EDITION II*), the tagline (*PRIVATE LIVING ROOM CINEMA*) and a technical colophon. All text is
  outlined, tracked sans micro-caps in champagne/stone. **No wordmark.**
- **Social / Open Graph:** use the title card for 16:9 slots and the poster for 2:3. For wide
  banners that need the name, use the wordmark on an oxblood drape, never the `V` alongside it.
- **GitHub README:** the outlined lowercase `velvet` wordmark SVG (`<picture>` switching between `velvet-wordmark-dark.svg` and `velvet-wordmark-light.svg`), with accessible `alt="Velvet"`. Badges use
  brand tokens only. Theatrical Oxblood `#5C1420` is the one seal (license), because a README is a
  brand/social surface. Then Smoked Espresso `#12100E` (brain), Warm Basalt `#1C1815` (ranker,
  plugins) and Quiet Champagne `#E9DABB` (TV client, where shields.io renders dark text). No
  ecosystem or rainbow colors.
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
4. **No jargon in viewer-facing UI.** "Debrid", "WebSocket", "JNI", status codes and URLs belong
   only in diagnostic panels ("Brain details", fallback engine line, debug builds).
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
| Brain fallback page and branding test | `crates/velvet-brain/src/http.rs` |
| Adaptive palette | `crates/velvet-artwork/src/lib.rs`, `crates/velvet-proto/src/lib.rs` |
| Master brand art | `assets/brand/*.svg`, `assets/icon.svg` |

**When you change brand-bearing code, run:**

```bash
cargo test -p velvet-brain web_remote_and_fallback_use_v2_branding   # locked web/fallback tokens
cargo test -p velvet-artwork                                         # adaptive palette + 4.5:1 floor
(cd client-tv/engine && zig build test)                              # springs, reduced motion, text atlas
(cd client-tv/android && ./gradlew testDebugUnitTest)                # caption normalizer & config
cmp assets/icon.svg assets/brand/velvet-icon-1024.svg               # production icon == master
rsvg-convert -w 512 assets/brand/velvet-icon-1024.svg | cmp - web-remote/icons/icon-maskable-512.png  # maskable == master render
cmp web-remote/icons/favicon.svg assets/brand/velvet-favicon-32.svg # production favicon == master
```

Curated visual evidence for the current direction lives in [`docs/images/`](images/) (WebP
captures of the TV browse wall, detail trailer, source picker, playback OSD, pairing, settings,
and companion Web Remote). Running `./zig-out/bin/velvet-sim` writes fresh PNG captures to
`client-tv/engine/zig-out/sim-captures/` (gitignored).

---

## 10. Known drift

Places where artifacts on `master` disagreed, and how each was settled. The code values above are
canonical.

| # | Drift | Resolution |
| :--- | :--- | :--- |
| 1 | `colors.xml` `velvet_oxblood_deep` held `#22080D`, which BRAND.md calls Oxblood Shadow | **Fixed.** `velvet_oxblood_deep` = `#4E121D` and `velvet_oxblood_shadow` = `#22080D`, matching BRAND.md. `BrandResourcesTest` locks both |
| 2 | Web Remote and brain fallback carried a `#4E121D` oxblood top glow in in-app chrome | **Fixed.** Replaced with the champagne lamp spill (§3.2). The test now asserts that oxblood is absent |
| 3 | CSS listed `"Inter"` first but bundled only Noto Sans | **Fixed.** Inter 4.1 variable is bundled and preloaded (§4.4), per BRAND.md §3 |
| 4 | `icon-maskable-512.png` was a flat composite with no SVG master | **Fixed.** Re-rendered from `velvet-icon-1024.svg`, which already sits inside the maskable safe circle (§2) |
| 5 | README technology badges used ecosystem colors (`#E89B4F`, `#6C5CE7`, `#F7A41D`). `#6C5CE7` echoed the retired iris | **Fixed.** Re-tinted to brand tokens, as recommended by the Parted Curtain identity author (§6.6) |
