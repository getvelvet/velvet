# Projection Glass Subtitles

Velvet renders subtitles and closed captions natively on Android Canvas through [`VelvetSubtitleView`](../client-tv/android/app/src/main/java/tv/getvelvet/VelvetSubtitleView.kt) rather than letting Media3's stock `SubtitleView` paint raw neon CEA-608 boxes or trying to sample video through OpenGL.

Because video decodes directly onto a zero-copy hardware `SurfaceView` to keep 4K HDR and Dolby Vision intact, nothing above that surface can sample video pixels for real backdrop blur. **Projection Glass** achieves the same calm, theater-room legibility cheaply: a smoked-espresso translucent glass plate with a top-lit 1 px warm ivory hairline, clipped outside-only drop shadow, HDR-safe ink that never hits blinding `#FFFFFF` (default Crisp White `#F6F6F4`, with Warm Ivory `#ECE6DC` and Cinema Gold `#F4D87B` options), and a softly feathered bottom scrim that fades in smoothly once dialogue begins and stays steady across pauses on full subtitle tracks (while gently holding and fading out on sparse forced-only tracks, and cross-fading cleanly with the OSD).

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

- **`Velvet` (`velvet`, default)** — Runs cues through [`CaptionNormalizer`](../client-tv/android/app/src/main/java/tv/getvelvet/CaptionNormalizer.kt) to strip gaudy embedded stream paint (neon CEA-608/708 colors, opaque per-line black boxes, monospace/size jumps) while keeping real semantic structure:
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
- **Timing** appears below the selected track once Velvet has loaded a correction. Choose `Original timing` to restore the published cue times. Choose `Time to this file` to restore the correction without closing the rail.
- **Modal overlays (e.g. Source Picker) and House Lights:** When `hidden = true`, captions fade out cleanly behind the overlay and return when it closes. House Lights (the paused plate after 25 s idle) hides them the same way, with a dedicated `caption_safe_rect` reason.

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

## Automatic timing

Playback starts with the published captions. Brain first tries Cue-Clock for online subtitles, using the playing MKV’s dialogue index. Speech-Clock can check an online subtitle against the soundtrack when that index is missing or unusable. It also checks selected embedded SRT, WebVTT and MP4 `tx3g` tracks. Bitmap and styled ASS tracks keep their embedded timing.

### Speech-Clock

The start of a film belongs to the player. Brain leaves the soundtrack alone for the first 12 seconds of a play, and for up to 45 while the TV reports that it is still filling its buffer. Then it listens one window at a time and stops as soon as it knows enough.

**Already in sync.** Most subtitles inside a remux are, and that takes less evidence than finding a correction, because there is only one answer to test. After each window Brain asks whether leaving the subtitle alone beats every other offset within ±60 seconds. The best match has to fall within 140 ms of the published timing and beat anything over 600 ms away by 1.15×, and the first and last quarters of the film each have to match nearly as well there as anywhere else. A wrong frame rate or a different cut can line up at one end, but not at both. Two short windows can be enough. Noisy or sparse soundtracks take more, and some never get there.

**Anything else** is heard in full. Brain samples five or six 10–25 second windows spread across the film. It favors dialogue, compares the center channel with the front speakers on surround mixes, and falls back to vocal-band activity for stereo or a silent center. It compares 20 ms intervals across the seven frame-rate ratios below. A correction needs a distinct match in at least three quarters, including the first and last. Embedded repairs require a consistent shift over 250 ms or confirmed rate drift. Automatic selection can compare up to three matching-language OpenSubtitles cuts until you pick a track yourself.

The selected track’s `sync_id` starts a check on the first authenticated status request. While the state is `pending`, the original stays visible. A `timed` response identifies the corrected WebVTT variant. Direct players request `?v=<variant>`. Watch Here uses `timing=<variant>` alongside its media revision. Use `original=1` for published times. Android draws corrected cues at the current player position. LG webOS, Samsung Tizen and Watch Here swap caption windows once the replacement loads. [API.md](API.md#subtitles) documents the endpoints.

For Matroska, Brain copies the soundtrack's own packets out of the file and pipes them to a single low-priority FFmpeg, which never sees the video or opens a connection. Local files are read around the video, behind other disk users where the OS allows it. DTS-HD is decoded from its core. TrueHD is swapped for a surround AC-3 or E-AC-3 track in the same language when the file has one. MP4, and any Matroska file this can't handle, goes through a temporary loopback address with one FFmpeg per window. Audio stays in memory either way. Each attempt has an 18 second deadline, and all attempts at the same soundtrack share one 192 MiB read limit. An interrupted attempt keeps the windows it finished. Direct HTTP playback requires the same LAN peer that started the stream, and sampling ends when that play stops, is taken over or moves to another soundtrack. Missing FFmpeg, failed seeks, sparse speech and ambiguous cuts all leave the original in place.

**Heard once.** Brain keeps each verdict in its database, so a replay or a restart starts no FFmpeg at all. A row holds a digest, the correction and a date. The digest covers what the file is (size and modification time for a local file, info hash and file index for a release, item and revision for a media server), its soundtrack and every time in the subtitle. URLs, paths and titles are never stored, and a stream known only by its URL is not remembered. A changed file or subtitle is heard again, and so is a refusal after 30 days.

Only those cases answer `unavailable`. While a play has only just started, a Watch Here remux is starting or has stalled, playback is rebuffering, or another play has the decoder, the state stays `pending` and a later status request tries again. After three attempts are cut off mid-read, Brain stops trying that soundtrack and settles for Cue-Clock where it can. Waiting for a turn never counts. A decision keeps its `sync_id` for the lease's six hours.

When Cue-Clock would move an online subtitle, Speech-Clock checks it against the soundtrack and wins a clear disagreement. If a check shows that an embedded track is itself off, that track stops being a Cue-Clock reference and anything already timed against it is decided again.

A corrected window ends with `complete=1` when nothing follows it. That says nothing about earlier cues, so clients still load those after a seek back.

### Cue-Clock and legacy clients

**Why the Cues element works.** mkvmerge indexes key frames of video and subtitle tracks by default, and every subtitle block is a key frame, so the `Cues` element already lists the start (and usually the duration) of every line of the file's own subtitles. That is a few hundred KiB at the end of the file, not the file itself.

**Legacy requests without a playback ID**

1. `POST /api/v1/subtitles/search` returns `hash_match: true` on hash-matched results. For every result that is neither hash-matched nor forced, the brain may add a `sync_id` lease. It does so only when the request came from a direct LAN peer, the brain remembers that same TV's stream for this exact file (`/streams/play` for the same `info_hash`/file key from the same peer address, kept in memory for 4 h, 64 streams), and stored release facts don't already say the file isn't Matroska or has no Cues.
2. Android attaches a leased sidecar as `/api/v1/subtitles/file/{token}.{ext}?sync=<id>`. The first fetch reads the Cues lazily (see `docs/BYTE-TRUTH.md` §2.4), aligns, and serves the shifted bytes with `Cache-Control: private, no-store`. Every reply to a `?sync=` request carries that header, errors and 404s included. A live lease for this file presented by any other peer, or through a proxy, is a 404; an unknown or expired id serves the published timing, so a sidecar never fails to load. Without `?sync=`, the same URL serves the published timing.
3. Android polls the authenticated `GET /api/v1/subtitles/sync?id=<id>` for `{state, source:"mkv_cues", offset_ms?, from_fps_milli?, reason?}`, with `state` one of `pending`, `timed`, `unchanged` or `unavailable`. An unknown or expired id, or a request from any peer but the TV the lease was issued to (forwarded requests included), is a 404. Every reply on this route is `no-store`, a malformed request's 400 included. When the subtitle's bytes change after timing, the status says so instead of a stale `timed`. A sidecar that finishes loading after the poll gave up earns one more poll cycle, so a late `timed` still reaches the rail.

**Alignment.** The model is `t_file = ratio · t_subtitle + offset`, tried for seven ratios (1, and 25 / 24 / 23.976 fps in each direction) with offsets up to ±60 s voted in 40 ms bins. A candidate is refit over one-to-one, monotonic matches within 300 ms. It shifts only when all of these hold:

- at least 20 cues on both sides and a confident, unique vote;
- every quarter of the subtitle with 8 or more cues matches at least 30% of them, and each quarter's median residual stays within 120 ms (otherwise it is a different cut);
- every materially different model (more than 600 ms apart anywhere), including the other frame rates, loses by 1.3× overall and at both ends;
- the correction reaches 150 ms somewhere in the subtitle.

When the published timing (offset zero) already explains 80% of the winner's evidence, the subtitle is left alone, so a correctly timed file is never touched. Up to two of the file's subtitle tracks are tried as references: if either says the published timing is already right, the subtitle is left alone; if two both want a shift but disagree by more than 600 ms anywhere, nothing is shifted (`the file's subtitles disagree`). The alignment visits at most 20 million cue pairs, about 20× a dense two-hour SDH track; past that it answers `too dense to time` instead of guessing slowly. Text references (same language, matching SDH, busiest first; forced, commentary and sparse tracks excluded) are preferred over bitmap ones, which need a stricter score. Rate conversion is declined for ASS files with timed override tags (`\k`, `\t(`, `\move(`, `\fad`). WebVTT inline `<hh:mm:ss.mmm>` timestamps shift with their cue.

**Failure is silent and instant.** The index read and the alignment share one 2.5 s deadline (the alignment runs off the request workers), and the index has a 4 MiB cap and is read once per file and stream (single-flight; a failed read is retried after 5 min, a timed-out one is not remembered at all, and a read every requester abandoned is dropped at once). The index and the per-subtitle decision caches are keyed by the exact stream as well as the file, and a search leases against the TV's most recent play among the episode's keys, so switching sources on the same episode never reuses the old file's clock. On a timeout, an oversized index, a missing index or any parse error, the original subtitle is served and the status says `unavailable` with a fixed reason. A timeout or an expired lease stays with that one lease and never enters the shared per-file decision cache, so the next lease for the file can try again. Playback never waits on it. Each lease freezes its decision on first use, together with a SHA-256 of the subtitle bytes it timed: the shown offset always matches the bytes served, and if the upstream file later changes, the lease serves the published timing and says `subtitle changed since it was timed`.

**Capabilities.** A `sync_id` is 128 random bits bound to one subtitle token, one remembered stream and the TV it was issued to (its canonical peer address, so an IPv4-mapped IPv6 peer is the same TV). Another device on the LAN holding the id gets a 404. It can start upstream I/O for 10 minutes and expires after 6 h. The brain re-checks the direct-LAN peer before any upstream read, never logs ids or stream URLs (they carry debrid tokens), redacts `sync_id` from debug output, and keeps stream memory out of the database. Android never logs them either.

Both clocks search offsets up to ±60 seconds. A different cut can require edits that a single offset and frame-rate conversion cannot fix.

## Implementation Files

- [`client-tv/android/app/src/main/java/tv/getvelvet/TrackCatalog.kt`](../client-tv/android/app/src/main/java/tv/getvelvet/TrackCatalog.kt) — ISO 639-1/2(B/T) + script normalization, Media3 `codecs` format detection, smart Remux sorting/disambiguation, Latin-safe sanitization, and `PlaybackTracksJson` serialization.
- [`client-tv/android/app/src/main/java/tv/getvelvet/CaptionConfig.kt`](../client-tv/android/app/src/main/java/tv/getvelvet/CaptionConfig.kt) — Enums (`CaptionStyle`, `CaptionSize`, `CaptionOpacity`, `CaptionPosition`, `StreamStyling`), `CaptionSafeRect`, and Projection Glass color/layout tokens.
- [`client-tv/android/app/src/main/java/tv/getvelvet/CaptionNormalizer.kt`](../client-tv/android/app/src/main/java/tv/getvelvet/CaptionNormalizer.kt) — Semantic cue normalization, speaker-slot sampling, band resolution, and region merging.
- [`client-tv/android/app/src/main/java/tv/getvelvet/VelvetSubtitleView.kt`](../client-tv/android/app/src/main/java/tv/getvelvet/VelvetSubtitleView.kt) — Native Canvas renderer, scrim/safe-rect animators, and bitmap ivory filter.
- [`crates/velvet-brain/src/subtitles.rs`](../crates/velvet-brain/src/subtitles.rs) — Brain OpenSubtitles v3 search and UTF-8 normalizing subtitle file proxy.
- [`crates/velvet-brain/src/subsync.rs`](../crates/velvet-brain/src/subsync.rs) — Cue-Clock leases, stream memory, frozen decisions and status. `subsync/align.rs` is the offset/drift aligner, `subsync/timing.rs` parses and re-times SRT, WebVTT and ASS, and [`preflight/mkv/cues.rs`](../crates/velvet-brain/src/preflight/mkv/cues.rs) reads the bounded `Cues` element.
- [`crates/velvet-brain/src/subsync/speech.rs`](../crates/velvet-brain/src/subsync/speech.rs) — Speech-Clock leases, the launch hold and kept verdicts. `subsync/sample.rs` runs the decoder, `subsync/correlate.rs` holds the in-sync proof and the full fit, and [`preflight/mkv/audio.rs`](../crates/velvet-brain/src/preflight/mkv/audio.rs) copies one soundtrack out of a Matroska file. [`scripts/bench-speech-clock.py`](../scripts/bench-speech-clock.py) measures their cost and accuracy end to end on Linux.
- [`client-tv/android/app/src/main/java/tv/getvelvet/SubtitleSync.kt`](../client-tv/android/app/src/main/java/tv/getvelvet/SubtitleSync.kt) — `?sync=` sidecar URLs, status copy and the per-file `Original timing` choice.
- [`client-tv/android/README.md`](../client-tv/android/README.md#engine-contract) — `nativeSetSubtitleSettings`, `nativeSetPlaybackTracksJson`, `set_subtitle_settings`, `select_subtitle`, `select_audio`, `fetch_external_subtitles`, and `caption_safe_rect` JNI contract.
