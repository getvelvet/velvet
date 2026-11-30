# Projection Glass Subtitles

Velvet renders subtitles and closed captions natively on Android Canvas through [`VelvetSubtitleView`](../client-tv/android/app/src/main/java/dev/bread/velvet/VelvetSubtitleView.kt) rather than letting Media3's stock `SubtitleView` paint raw neon CEA-608 boxes or trying to sample video through OpenGL.

Because video decodes directly onto a zero-copy hardware `SurfaceView` to keep 4K HDR and Dolby Vision intact, nothing above that surface can sample video pixels for real backdrop blur. **Projection Glass** achieves the same calm, theater-room legibility cheaply: a smoked-espresso translucent glass plate with a top-lit 1 px warm ivory hairline, clipped outside-only drop shadow, HDR-safe warm ivory ink (`#ECE6DC` rather than blinding `#FFFFFF`), and a dynamic atmospheric bottom scrim that fades out when no cues are on screen.

![Velvet TV Settings Subtitles tab showing live Projection Glass preview and appearance controls](images/settings-subtitles.webp)

## Settings Appearance Controls

Subtitle preferences live under **Settings → Subtitles** in the TV UI, persist locally on the device, and sync across the JNI boundary (`set_subtitle_settings` / `nativeSetSettingsJson`, plus the legacy 3-argument `nativeSetSubtitleSettings`) in real time:

### Default Track & Language

- **Default subtitles (`SubtitleDefaultMode`):** `On` (`on`, default), `Forced only` (`forced_only`), or `Off` (`off`).
- **Preferred language (`SubtitleLanguagePref`):** `Device default` (`device_default`), `English` (`en`), `Japanese` (`ja`), `Spanish` (`es`), or `French` (`fr`).

### Style (`CaptionStyle`)

| Setting | Wire value | Visual treatment |
| :--- | :--- | :--- |
| **Glass** *(default)* | `glass` | Top-lit smoked-espresso translucent plate (`16 px` radius, warm ivory hairline border) + gentle dynamic bottom scrim |
| **Cinema** | `cinema` | No plate — floating warm ivory text over a slightly deeper atmospheric bottom scrim |
| **High Contrast** | `high_contrast` | Darker basalt plate (`86%` alpha), stronger hairline border, higher-contrast `#F2EFEA` ink, and `+4 px` text/line-height bump |
| **No background** | `off` | Bare text with shadow only — no plate and no scrim |

- **Plate opacity (`CaptionOpacity`, applies to `Glass`):** `Subtle` (`subtle`, `0.72×`), `Default` (`default`, `1.0×`), or `Solid` (`solid`, `1.32×`).

### Size & Position (`CaptionSize` & `CaptionPosition`, in `1920x1080` virtual space)

| Setting | Wire value | Text size | Line height |
| :--- | :--- | :--- | :--- |
| **Small** | `small` | `40 px` (`44 px` in High Contrast) | `52 px` (`56 px` in High Contrast) |
| **Default** | `default` | `46 px` (`50 px` in High Contrast) | `60 px` (`64 px` in High Contrast) |
| **Large** | `large` | `54 px` (`58 px` in High Contrast) | `70 px` (`74 px` in High Contrast) |

- **Vertical position (`CaptionPosition`):** `Low` (`low`, resting bottom `y = 1012`), `Default` (`default`, `y = 980`), or `Raised` (`raised`, `y = 936`).

### Stream Styling (`StreamStyling`)

- **`Velvet` (`velvet`, default)** — Runs cues through [`CaptionNormalizer`](../client-tv/android/app/src/main/java/dev/bread/velvet/CaptionNormalizer.kt) to strip gaudy embedded stream paint (neon CEA-608/708 colors, opaque per-line black boxes, monospace/size jumps) while keeping real semantic structure:
  - True italic font (`NotoSans-MediumItalic.ttf`) and bold weights (`NotoSans-Bold.ttf`).
  - Speaker labels (`#E9DABB` Quiet Champagne), muted multi-speaker tinting (`#ECE6DC`, `#E9DABB`, `#C9D3D6`), and sound-effect / SDH styling (`#BDB6AB` slightly scaled down) — toggleable via **Speaker & SFX styling** (`sub_speaker_sfx`, on by default).
  - CJK ruby annotations, line breaks, and top / bottom / positioned sign bands.
  - Bitmap subtitles (PGS / VobSub) tinted with a subtle warm-ivory `ColorMatrixColorFilter` so bright white Blu-ray bitmaps don't sear HDR scenes.
- **`As authored` (`as_authored`)** — Preserves the stream's own colors, styling spans, and authored positions unchanged (useful for heavily styled anime ASS/SSA signs).

## Playback OSD Safe-Rect Coordination

Captions never collide with the playback scrub bar or modal overlays:

- **Resting (`CaptionSafeRect.RESTING`):** `[0, 96, 1920, 980]` — captions sit comfortably above the bottom overscan margin.
- **OSD open (`CaptionSafeRect.OSD_OPEN`):** `[0, 196, 1920, 868]` — when the playback HUD opens, the engine sends `caption_safe_rect` and `VelvetSubtitleView` smoothly animates captions upward above the transport bar (or snaps immediately when **Reduced motion** is enabled).
- **Modal overlays (e.g. Source Picker):** When `hidden = true`, captions fade out cleanly behind the overlay and return when it closes.

## Implementation Files

- [`client-tv/android/app/src/main/java/dev/bread/velvet/CaptionConfig.kt`](../client-tv/android/app/src/main/java/dev/bread/velvet/CaptionConfig.kt) — Enums (`CaptionStyle`, `CaptionSize`, `CaptionOpacity`, `CaptionPosition`, `StreamStyling`), `CaptionSafeRect`, and Projection Glass color/layout tokens.
- [`client-tv/android/app/src/main/java/dev/bread/velvet/CaptionNormalizer.kt`](../client-tv/android/app/src/main/java/dev/bread/velvet/CaptionNormalizer.kt) — Semantic cue normalization, speaker-slot sampling, band resolution, and region merging.
- [`client-tv/android/app/src/main/java/dev/bread/velvet/VelvetSubtitleView.kt`](../client-tv/android/app/src/main/java/dev/bread/velvet/VelvetSubtitleView.kt) — Native Canvas renderer, scrim/safe-rect animators, and bitmap ivory filter.
- [`client-tv/android/README.md`](../client-tv/android/README.md#engine-contract) — `nativeSetSubtitleSettings`, `set_subtitle_settings`, and `caption_safe_rect` JNI contract.
