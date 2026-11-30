# Projection Glass Subtitles

Velvet renders subtitles and closed captions natively on Android Canvas through [`VelvetSubtitleView`](../client-tv/android/app/src/main/java/dev/bread/velvet/VelvetSubtitleView.kt) rather than letting Media3's stock `SubtitleView` paint raw neon CEA-608 boxes or trying to sample video through OpenGL.

Because video decodes directly onto a zero-copy hardware `SurfaceView` to keep 4K HDR and Dolby Vision intact, nothing above that surface can sample video pixels for real backdrop blur. **Projection Glass** achieves the same calm, theater-room legibility cheaply: a smoked-espresso translucent glass plate with a top-lit 1 px warm ivory hairline, clipped outside-only drop shadow, HDR-safe ink that never hits blinding `#FFFFFF` (default Crisp White `#F6F6F4`, with Warm Ivory `#ECE6DC` and Cinema Gold `#F4D87B` options), and a dynamic atmospheric bottom scrim that fades out when no cues are on screen.

![Velvet TV Settings Subtitles tab showing live Projection Glass preview and appearance controls](images/settings-subtitles.webp)

## Settings Appearance Controls

Subtitle preferences live under **Settings → Subtitles** in the TV UI, persist locally on the device, and sync across the JNI boundary (`set_subtitle_settings` / `nativeSetSettingsJson`, plus the legacy 3-argument `nativeSetSubtitleSettings`) in real time:

### Default Track & Language

- **Default subtitles (`SubtitleDefaultMode`):** `On` (`on`, default), `Forced only` (`forced_only`), or `Off` (`off`).
- **Preferred language (`SubtitleLanguagePref`):** `Device default` (`device_default`), `English` (`en`), `Japanese` (`ja`), `Spanish` (`es`), or `French` (`fr`).

### Style (`CaptionStyle`) & Text Color (`CaptionColor`)

| Setting | Wire value | Visual treatment |
| :--- | :--- | :--- |
| **Minimal** *(default)* | `minimal` | Frameless crisp text with a subtle dark obsidian hairline edge and down-left directional drop shadow — zero box and zero bottom scrim (legacy `"off"` saves migrate here) |
| **Glass** | `glass` | Tight stepped smoked-espresso translucent silhouette hugging each line's width with smooth concave fillets (`12 px` radius, 1 px warm ivory hairline, zero dead side space) + gentle dynamic bottom scrim |
| **Cinema** | `cinema` | No plate and no outline — floating text with a soft 3-pass halo over a deeper atmospheric bottom scrim |
| **High Contrast** | `high_contrast` | Tight stepped basalt plate (`86%` alpha), stronger hairline border, bold ink, and `+4 px` text/line-height bump |

- **Stepped plate edges (`Glass` / `High Contrast`):** adjacent row edges closer than `20 px` (`PLATE_STEP_SNAP`) snap outward to the wider row, repeated until stable (up to 8 passes), so even a steadily widening 4+ line cue has no sub-character jaggies; genuine steps of `20 px` or more keep their concave fillets.
- **Plate opacity (`CaptionOpacity`, applies to `Glass`):** `Subtle` (`subtle`, `0.72×`), `Default` (`default`, `1.0×`), or `Solid` (`solid`, `1.32×`).
- **Text color (`CaptionColor`):** `Crisp White` (`white`, default — `#F6F6F4`), `Warm Ivory` (`ivory` — `#ECE6DC`), or `Cinema Gold` (`gold` — `#F4D87B`).

### Size & Position (`CaptionSize` & `CaptionPosition`, in `1920x1080` virtual space)

| Setting | Wire value | Text size | Line height |
| :--- | :--- | :--- | :--- |
| **Small** | `small` | `40 px` (`44 px` in High Contrast) | `50 px` (`54 px` in High Contrast) |
| **Default** | `default` | `46 px` (`50 px` in High Contrast) | `58 px` (`62 px` in High Contrast) |
| **Large** | `large` | `54 px` (`58 px` in High Contrast) | `68 px` (`72 px` in High Contrast) |

- **Vertical position (`CaptionPosition`):** `Low` (`low`, resting bottom `y = 1012`), `Default` (`default`, `y = 980`), or `Raised` (`raised`, `y = 936`).

### Stream Styling (`StreamStyling`)

- **`Velvet` (`velvet`, default)** — Runs cues through [`CaptionNormalizer`](../client-tv/android/app/src/main/java/dev/bread/velvet/CaptionNormalizer.kt) to strip gaudy embedded stream paint (neon CEA-608/708 colors, opaque per-line black boxes, monospace/size jumps) while keeping real semantic structure:
  - True italic font (`NotoSans-MediumItalic.ttf`) and bold weights (`NotoSans-Bold.ttf`).
  - Speaker labels (Quiet Champagne `#E9DABB`; `#FFF2C2` under Cinema Gold), muted multi-speaker tinting (the chosen Text color's ink, its speaker champagne, then cool `#C9D3D6`), italics in a softened tone of the Text color, and sound-effect / SDH styling (muted, slightly scaled down — `#C8C2B8` for Crisp White, `#BDB6AB` Warm Ivory, `#D8C68E` Cinema Gold) — toggleable via **Speaker & SFX styling** (`sub_speaker_sfx`, on by default).
  - CJK ruby annotations, line breaks, and top / bottom / positioned sign bands.
  - Bitmap subtitles (PGS / VobSub) tinted with a subtle warm-ivory `ColorMatrixColorFilter` so bright white Blu-ray bitmaps don't sear HDR scenes.
- **`As authored` (`as_authored`)** — Preserves the stream's own colors, styling spans, and authored positions unchanged (useful for heavily styled anime ASS/SSA signs).

## Playback OSD & The Projectionist Rail

Captions never collide with the playback scrub bar, Projectionist Rail, or modal overlays:

- **Resting (`CaptionSafeRect.RESTING`):** `[0, 96, 1920, 980]` (or `1012` Low / `936` Raised) — captions sit comfortably above the bottom overscan margin.
- **OSD open (`CaptionSafeRect.OSD_OPEN`):** `[0, 196, 1920, 868]` — when the playback HUD opens, the engine sends `caption_safe_rect` and `VelvetSubtitleView` smoothly animates captions upward above the transport bar (or snaps immediately when **Reduced motion** is enabled). The OSD control row is ordered `Pause | Subtitles <live> | Audio <live> | Sources | Stop` and hydrates live track labels from Media3 via `nativeSetPlaybackTracksJson`.
- **The Projectionist Rail (right-edge `600 px` slide-over):** Pressing **Up** on bare video or **OK** on the OSD `Subtitles` / `Audio` pills opens the right-edge Smoked Espresso rail (`Subtitles` · `Audio` · `Style`), leaving the left 69% of the movie completely undimmed while `caption_safe_rect` reflows live subtitles into `[48, 96, 1280, restingBottom]` so tracks and appearance settings can be auditioned in real time. **Left / Right** step directly between `Subtitles`, `Audio`, and `Style` (`Left` from `Subtitles` closes the rail). `Off` is pinned at row 0 (auto-closes on OK); preferred-language tracks sit immediately beneath it; other languages tuck behind an expandable row (auto-expanded when no preferred-language track exists, alongside **Search online subtitles** and **Switch video source…**).
- **Modal overlays (e.g. Source Picker):** When `hidden = true`, captions fade out cleanly behind the overlay and return when it closes.

## When Subtitle Styling Cannot Take Over

Projection Glass styles selectable text cues rendered by Velvet (`SRT`, `ASS`/`SSA`, `WebVTT`, `TTML`, `TX3G`, `CEA-608`/`708`, and online sidecar tracks). In a few stream conditions, real-time style changes cannot replace or restyle what appears on screen, and the Projectionist Rail (`Subtitles` & `Style` tabs) and **Settings → Subtitles** surface those limits plainly:

- **Burned-in (hardcoded) video subtitles:** Common in anime fansubs and streaming web-rips where subtitles are encoded directly into the video pixels rather than carried as a separate track. No player can hide, move, or restyle burned-in text — turning subtitles **Off** or changing **Style** leaves them untouched, and enabling an online subtitle track renders above them rather than replacing them. Switching to a video source with selectable text tracks is required.
- **Image-based / bitmap tracks (`PGS`, `VobSub`, `DVB`):** Blu-ray, DVD, and broadcast bitmap tracks deliver pre-rendered raster images (`cue.bitmap`) rather than text. **Style** (Minimal outline / Glass / Cinema / High Contrast plate), **Text color**, **Plate opacity**, **Size**, and **Speaker & SFX styling** do not apply to bitmap tracks. Only **Position** (subtle vertical shift for bottom cues) and **Stream styling** (`Velvet` HDR-safe warm-ivory dimming vs. `As authored`) take effect. Media3 1.6's VobSub parser emits each bitmap cue with a fixed 5-second duration (or until replaced by the next cue). Picking a text track or searching online subtitles in the **Subtitles** tab unlocks full Projection Glass styling.
- **Unsupported embedded subtitle codecs:** Embedded tracks Media3 cannot decode are excluded from selection and counted as unsupported in the **Subtitles** tab.
- **Subtitles turned Off:** Changing **Style** controls while subtitles are **Off** saves preferences for future text tracks without a live on-screen preview.

## External Online Subtitles & Language-Aware Selection

- **Brain subtitle proxy:** `POST /api/v1/subtitles/search` queries OpenSubtitles v3 (resolving IMDb IDs from the local catalog / TMDb when needed), passes the sanitized playing release `filename` as a Stremio extra-arg (`/filename=<encoded>.json`) with automatic fallback to the bare title/episode query on error or empty results, caches results per release, ranks matches by language & filename overlap, and registers validated upstream URLs under opaque SHA-256 tokens served via `GET /api/v1/subtitles/file/{token}.{ext}` (auto-decompressing gzip and normalizing UTF-16 / Windows-1252 / Latin-1 to clean UTF-8).
- **Automatic fallback & on-demand search:** When a stream has zero supported embedded tracks in the viewer's preferred language, Android automatically fetches online sidecar subtitles from Brain and attaches them via `MediaItem.SubtitleConfiguration` while preserving playback position and audio selection. Viewers can also trigger **Search online subtitles** from the Projectionist Rail at any time.
- **Language-aware ranking:** Stremio scrapers preserve language markers from multi-line descriptions and `velvet-brain` penalizes explicitly foreign-only encodes (`-650`) when the viewer prefers another language, preventing Optical S/PDIF audio scoring from preferring Chinese-only encodes over Western English releases.

## Implementation Files

- [`client-tv/android/app/src/main/java/dev/bread/velvet/TrackCatalog.kt`](../client-tv/android/app/src/main/java/dev/bread/velvet/TrackCatalog.kt) — ISO 639-1/2(B/T) + script normalization, Media3 `codecs` format detection, smart Remux sorting/disambiguation, Latin-safe sanitization, and `PlaybackTracksJson` serialization.
- [`client-tv/android/app/src/main/java/dev/bread/velvet/CaptionConfig.kt`](../client-tv/android/app/src/main/java/dev/bread/velvet/CaptionConfig.kt) — Enums (`CaptionStyle`, `CaptionSize`, `CaptionOpacity`, `CaptionPosition`, `StreamStyling`), `CaptionSafeRect`, and Projection Glass color/layout tokens.
- [`client-tv/android/app/src/main/java/dev/bread/velvet/CaptionNormalizer.kt`](../client-tv/android/app/src/main/java/dev/bread/velvet/CaptionNormalizer.kt) — Semantic cue normalization, speaker-slot sampling, band resolution, and region merging.
- [`client-tv/android/app/src/main/java/dev/bread/velvet/VelvetSubtitleView.kt`](../client-tv/android/app/src/main/java/dev/bread/velvet/VelvetSubtitleView.kt) — Native Canvas renderer, scrim/safe-rect animators, and bitmap ivory filter.
- [`crates/velvet-brain/src/subtitles.rs`](../crates/velvet-brain/src/subtitles.rs) — Brain OpenSubtitles v3 search and UTF-8 normalizing subtitle file proxy.
- [`client-tv/android/README.md`](../client-tv/android/README.md#engine-contract) — `nativeSetSubtitleSettings`, `nativeSetPlaybackTracksJson`, `set_subtitle_settings`, `select_subtitle`, `select_audio`, `fetch_external_subtitles`, and `caption_safe_rect` JNI contract.
