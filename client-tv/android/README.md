# Velvet TV shell (Android TV / Fire TV)

The Kotlin host for the Velvet TV client, with no Google Play Services. Media3 decodes straight into a full-screen `SurfaceView`, and the Zig + Clay engine draws on a translucent `GLSurfaceView` above it, so video never takes a trip through GL.

It targets the Insignia Fire TV (`AFTDCT31`, Fire OS 7 / API 28, 32-bit `armeabi-v7a`) and Chromecast with Google TV (`sabrina`). It builds and boots without `libvelvet_engine.so`: you get a status and pairing screen, and the phone remote can still start playback.

## Build

You need JDK 17, `platforms;android-34`, `build-tools;34.0.0` and `ndk;27.2.12479018`.

```bash
export JAVA_HOME=$(mise where java@temurin-17.0.21+9)
export ANDROID_HOME=$HOME/Android/Sdk
cd client-tv/android
./gradlew assembleDebug        # app/build/outputs/apk/debug/app-debug.apk
./gradlew testDebugUnitTest    # protocol, artwork, input, device profiles, boot and shell flows
```

`assembleRelease` builds a minified APK, but it's unsigned since there's no signing config yet.

To bundle the engine, copy it into `app/src/main/jniLibs/{armeabi-v7a,arm64-v8a}/libvelvet_engine.so` (`scripts/build-all.sh` does this). Those files are gitignored.

The standalone boot test runs the real activity under Robolectric at API 28 against a fake brain, and writes frames of the fallback screen to `app/build/reports/velvet-frames/`.

## Point it at a brain

```bash
adb shell am start -n dev.bread.velvet/.MainActivity --es brain_url http://<host>:7420
```

The URL is remembered, and it works while the app is already running. The build default is `http://127.0.0.1:7420`, which pairs with `adb reverse tcp:7420 tcp:7420`. Override it with `-PvelvetBrainUrl=...`.

Audio output comes from the device preset: both target devices default to optical SPDIF, and unknown hardware gets stereo PCM. If a TV is wired differently, pass `--es audio_output hdmi_earc` (or `optical_spdif`, `stereo_pcm`, or `auto` to go back to the preset).

The launcher activity is exported, so any app on the TV can send these extras. Only `http` and `https` brain URLs are accepted.

## Remote keys

| Key | While browsing | While a feature is playing |
| --- | --- | --- |
| D-pad | Sent to the engine | Sent to the engine |
| OK / hold OK (500 ms) | Select / LongSelect | Sent to the engine |
| Menu | LongSelect | LongSelect |
| Back | Sent to the engine (cancels a pending play first) | Stops playback, unless the source picker is open |
| Play/Pause | Sent to the engine as `8` | Handled by the shell |
| Fast forward / Rewind | Ignored | Skip 15 s |
| `INFO`, `Y`, `T` | Trailer (`9`) | Sent to the engine |

Neither target remote has a trailer button, so the Trailer mappings cover CEC remotes, keyboards, the phone remote and `adb shell input keyevent KEYCODE_T`.

In the fallback screen, OK reconnects. During playback, OK toggles pause, left/right skip 15 s, up cycles audio and down cycles subtitles.

## Engine contract

This is what the shell does at the JNI boundary. The C signatures alone don't pin these values down, so match them in `client-tv/engine` or change both sides together.

### Symbols

`VelvetNativeBridge` is a Kotlin `object` without `@JvmStatic`, so each export is `Java_dev_bread_velvet_VelvetNativeBridge_<name>(JNIEnv*, jobject, ...)`.

| Method | JNI signature |
| --- | --- |
| `nativeInit`, `nativeResize` | `(II)V` |
| `nativeFrame` | `(F)V` |
| `nativeOnDpad` | `(I)V` |
| `nativeSetHomeJson`, `nativeSetStreamsJson` | `(Ljava/lang/String;)V` |
| `nativeSetDiscoveryJson`, `nativeSetSeriesJson` | `(Ljava/lang/String;)V` |
| `nativeSetFeedJson` | `(Ljava/lang/String;Z)V` |
| `nativeSetPlaybackState` | `(ZZFFLjava/lang/String;Ljava/lang/String;)V` |
| `nativePollCommand` | `()Ljava/lang/String;` |
| `nativeUploadTextureRgba` | `(Ljava/lang/String;II[B)V` |
| `nativeDestroy` | `()V` |

JNI strings are *modified* UTF-8. Emoji and other characters outside the BMP arrive from `GetStringUTFChars` as surrogate pairs, and `NewStringUTF` needs the same encoding on the way back.

### Threads and lifecycle

- Every call happens on the one GL thread with the context current.
- If the EGL context is lost, the shell calls `nativeDestroy`, `nativeInit`, replays the latest discovery JSON, home JSON and playback state, then uploads artwork again. It doesn't replay streams, feed or series JSON.
- Each frame the shell calls `nativeFrame` (`dt` is clamped to 0.1 s), then polls commands until `null`, up to 16.
- The surface is `RGBA8888` with 16-bit depth and composites **premultiplied** alpha. Clear to `(0,0,0,0)` wherever video should show through. The engine owns clearing.
- On panels wider than 1920 px, the surface is fixed at 1920×1080.
- A missing symbol or a Java-side exception switches to the fallback screen. A native crash can't be caught.

### Textures

- The key is the **exact string** from `poster_path`, `landscape_path`, `backdrop_path` or `clearlogo_path`.
- Pixels are tightly packed RGBA8, top row first, with **straight** (non-premultiplied) alpha.
- Maximum widths: poster 300, landscape 480, backdrop 960, clearlogo 500.
- The shell prefetches the most visible Home art, up to 80 textures and 48 MB of RGBA, at about 3 MB of uploads per frame. Each feed page, series or season adds up to 48 more, ahead of anything still queued and outside the 48 MB budget. For anything else, send `{"cmd":"load_art","key":"<path>"}`. That includes art your cache has evicted: the shell can't see evictions.
- A key can be uploaded more than once. Replace the old texture.
- The 48 MB prefetch is GPU memory on top of the app's own. The `<50 MB` idle target hasn't been measured on a device, so treat this budget as the first thing to tune.

### Home, search and sources

- `nativeSetHomeJson` gets a raw `HomeSnapshot`.
- Search results arrive through the same call, as an extra poster rail with `id` and `section` both `"search"`. It's **first** only when the results are new, so that's your cue to move focus there. On later home refreshes it goes last. Home clears it, and so does `{"cmd":"search","query":""}`.
- `nativeSetStreamsJson` gets a `StreamResolveResponse`. A candidate with no `direct_url` gets a `velvet-stream:<id>` placeholder, so echo `direct_url` back as `play_stream.url` and the shell does the rest. `stream_id` works too.
- The shell also sends streams JSON without being asked when `play_media` finds candidates but nothing to auto-play.

### Discovery, feeds and series

All three calls get the brain's response unchanged.

| Call | JSON | When |
| --- | --- | --- |
| `nativeSetDiscoveryJson` | `DiscoveryCatalog` | On connect, retried on the next live Home if that failed. Switching brains sends `{"categories":[]}` first |
| `nativeSetFeedJson(json, append)` | `FeedPageResponse` | Answers `load_feed`, echoing its `append` |
| `nativeSetSeriesJson` | `SeriesDetailResponse` or `SeasonEpisodesResponse` | Answers `load_series` or `load_season` |

- A `load_feed` with `append: false` drops every feed request still in flight. A newer append drops an older one, but never a first page.
- A newer `load_series` drops older series and season requests. A newer `load_season` drops older seasons.
- **Nothing is sent when a request fails** (the shell shows a notice), or when it's dropped or the app stops mid-request. Don't let a loading state block the viewer from asking again.

### Playback state

| Situation | `playing` | `badge` |
| --- | --- | --- |
| Feature playing or paused | `true` (`paused` says which) | Stream badge, or a track name for 3 s after cycling |
| Trailer loading | `false` | `""` |
| Trailer's first frame is on screen | `false` | `"TRAILER"` |
| Idle, or the trailer ended or failed | `false` | `""` |

Wait for `"TRAILER"` before making the hero transparent, which avoids flashing a black or stale video surface.

Position and duration are only filled in for features.

### Commands

The required set works as specified, with these details:

- `play_media` and `fetch_streams` accept optional `season` and `episode`. Without them, a series resumes its saved episode or starts at S1 E1. Once a series or season has loaded, each of its episodes resumes from its own progress.
- `play_media` with `"start_from_beginning": true` starts at 0, including auto-fallbacks and a pick from the source picker that opens when nothing can auto-play.
- `load_feed` takes `feed`, `page` (default 1) and `append` (default false). `load_series` takes `tmdb_id` and an optional `media_id`. `load_season` takes `tmdb_id` and `season` (0 is the specials).
- `seek.secs` is an **absolute** position. Send `"relative": true` for a skip. A negative value is always treated as relative.
- `play_trailer` takes `url` (a stream, or a `/api/v1/trailer/...` endpoint) or `media_id`. An optional `muted` wins; otherwise it's muted unless the Trailer key was pressed in the last 4 s.
- `play_trailer` also takes `rect`, `[x, y, w, h]` in 1920×1080 coordinates. The video is letterboxed and centred in that box, without subtitles. A missing or invalid `rect` means fullscreen. `stop_trailer`, `play_media`, and the trailer ending or failing all restore fullscreen.
- `set_trailer_muted` takes a required `muted` boolean. It also applies to a trailer that's still loading, if it arrives after that `play_trailer`.
- Trailers are ignored while a feature is playing.
- For `play_stream`, the shell shows its own badge when it knows the candidate (it adds optical compatibility) and uses your `badge` otherwise.
- Optional extras: `load_art` (`key`), `stop` and `exit`. Back is always forwarded while browsing, so send `exit` from the root screen if Back should leave the app.

During playback the shell takes Back. It forwards it only after you send `fetch_streams` (or the shell opens the picker itself), until the next Back or `play_stream`. If the OSD gains another modal that needs Back, this rule has to change.

## Brain assumptions

`velvet-proto` doesn't define these yet:

- **`POST /api/v1/streams/play`** gets `media_id`, `device_id`, `stream_id`, `season`, `episode`, `info_hash`, `file_idx`, `provider`, `debrid_provider` and the full `candidate`. Empty optional fields are left out. The shell reads `url`, `direct_url` or `stream_url` from the response.
- **`/ws/remote`:** the TV only acts on events whose `target_device_id` matches its own. It sends `register_device` on connect, and `device_state` every second during playback, every 10 s otherwise, and on changes.
- **`GET /api/v1/media/{id}`** returns a `MediaItem`, either at the top level or under `item` or `media`.
- **Progress** is posted every 15 s, on pause and on stop. 90% counts as watched.

## What still needs hardware

The tests cover the wire format, input handling and the standalone boot path. They can't cover any of this, so check it on both TVs:

- 4K HEVC, AV1 and Dolby Vision decode, plus HDR switching
- what actually comes out of optical SPDIF, including AC-3 and DTS passthrough
- layering of the video and engine surfaces, and subtitles above them
- audio and subtitle track cycling on real multi-track files
- remote key codes and long-press feel, cold boot time and memory use

There's no frame-rate or display-mode switching for Fire OS 7, and no `MediaSession`, so don't expect Alexa or Assistant transport commands to work.

Media3 is pinned to 1.4.1 to stay on `compileSdk 34`.
