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
./gradlew testDebugUnitTest    # protocol, artwork, input, device profiles, network limits, boot and shell flows
```

`assembleRelease` builds a minified APK, but it's unsigned since there's no signing config yet.

To bundle the engine, copy it into `app/src/main/jniLibs/{armeabi-v7a,arm64-v8a}/libvelvet_engine.so` (`scripts/build-all.sh` does this). Those files are gitignored.

The standalone boot test runs the real activity under Robolectric at API 28 against a fake brain, and writes frames of the fallback screen to `app/build/reports/velvet-frames/`.

## Point it at a brain

```bash
adb shell am start -n dev.bread.velvet/.MainActivity --es brain_url http://<host>:7420
```

The URL is remembered, and it works while the app is already running. **Only debug builds accept `brain_url`.** A release build ignores it, so set its brain at build time. The build default is `http://127.0.0.1:7420`, which pairs with `adb reverse tcp:7420 tcp:7420`. Override it with `-PvelvetBrainUrl=...`.

Audio output comes from the device preset: both target devices default to optical SPDIF, and unknown hardware gets stereo PCM. If a TV is wired differently, pass `--es audio_output hdmi_earc` (or `optical_spdif`, `stereo_pcm`, or `auto` to go back to the preset).

The launcher activity is exported, so any app on the TV can send these extras. That's why release builds ignore `brain_url`; `audio_output` works in both. Only `http` and `https` brain URLs are accepted.

## Network limits

- Brain JSON responses are capped at 4 MiB and artwork downloads at 12 MiB.
- The player only opens `http(s)`, and every request it sends must go to a public address. That covers the stream, each HLS playlist, key and segment, and each redirect hop. The address rules match `velvet_proto::net::is_public_ip`: loopback, RFC1918, link-local, CGNAT and Tailscale (`100.64.0.0/10`), `0.0.0.0/8`, multicast, broadcast, reserved, documentation and benchmarking ranges are refused, along with IPv6 unique-local (including Tailscale's `fd7a:115c:a1e0::/48`), link-local, site-local, multicast, NAT64, and IPv4-mapped or IPv4-compatible forms of any of them.
- Names are refused outright when they only mean something locally: `localhost`, single-label names, `.local`, `.lan`, `.internal`, `.home.arpa` and `.localdomain`. Unusual IPv4 spellings like `127.1` or `2130706433` are refused too. Every other name is checked after DNS: if any address in the answer isn't public, the request fails. OkHttp connects only to the addresses that were checked, so DNS rebinding can't get around this.
- OkHttp's own redirect following is off. Velvet follows up to 5 redirects itself and checks each hop before sending it. A redirect can't change scheme, so HTTPS never falls back to HTTP, and it can't reach the brain from another origin.
- The configured brain's exact origin (scheme, host and port) is the one exception. Another port or scheme on the brain's host is refused, and so is the brain's address written another way or reached under another name.
- The player ignores system HTTP proxies, because a proxy would do its own DNS.
- Artwork that can't be decoded, or keeps returning an HTTP error, is given up on after three tries (`.svg` and oversized files immediately). It's remembered until the brain changes or the app restarts.

## Remote keys

| Key | While browsing | While a feature is playing |
| --- | --- | --- |
| D-pad | Sent to the engine | Sent to the engine |
| OK / hold OK (500 ms) | Select / LongSelect | Sent to the engine |
| Menu | LongSelect | LongSelect |
| Back | Sent to the engine (cancels a pending play first) | Forwarded to the engine (cancels a pending `fetch_streams` first) so it closes the source picker, dismisses the OSD / resumes playback, or emits `stop` when nothing is on screen |
| Play/Pause | Sent to the engine as `8` | Handled by the shell |
| Fast forward / Rewind | Ignored | Skip 15 s |
| `INFO`, `Y`, `T` | Trailer (`9`) | Sent to the engine |

Neither target remote has a trailer button, so the Trailer mappings cover CEC remotes, keyboards, the phone remote and `adb shell input keyevent KEYCODE_T`.

In the fallback screen, OK reconnects. During playback, OK toggles pause, left/right skip 15 s, up cycles audio, down cycles subtitles, and Back dismisses the OSD (resuming if paused) or stops playback when the OSD is already hidden.

## Engine contract

This is what the shell does at the JNI boundary. The C signatures alone don't pin these values down, so match them in `client-tv/engine` or change both sides together.

### Symbols

`VelvetNativeBridge` is a Kotlin `object` without `@JvmStatic`, so each export is `Java_dev_bread_velvet_VelvetNativeBridge_<name>(JNIEnv*, jobject, ...)`.

| Method | JNI signature |
| --- | --- |
| `nativeSetShaderCacheDir` | `(Ljava/lang/String;)V` |
| `nativeInit`, `nativeResize` | `(II)V` |
| `nativeFrame` | `(F)V` |
| `nativeOnDpad` | `(I)V` |
| `nativeSetHomeJson`, `nativeSetStreamsJson` | `(Ljava/lang/String;)V` |
| `nativeSetDiscoveryJson`, `nativeSetSeriesJson`, `nativeSetPairingJson` | `(Ljava/lang/String;)V` |
| `nativeSetFeedJson` | `(Ljava/lang/String;Z)V` |
| `nativeSetPlaybackState` | `(ZZFFLjava/lang/String;Ljava/lang/String;)V` |
| `nativeSetSubtitleSettings` | `(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V` |
| `nativeSetNavSound` | `(Ljava/lang/String;)V` |
| `nativeSetSettingsJson` | `(Ljava/lang/String;)V` |
| `nativePollNavSound` | `()I` |
| `nativePollCommand` | `()Ljava/lang/String;` |
| `nativeUploadTextureRgba` | `(Ljava/lang/String;II[B)V` |
| `nativeDestroy` | `()V` |

JNI strings are *modified* UTF-8. Emoji and other characters outside the BMP arrive from `GetStringUTFChars` as surrogate pairs, and `NewStringUTF` needs the same encoding on the way back.

### Threads and lifecycle

- Every call happens on the one GL thread with the context current.
- If the EGL context is lost, the shell calls `nativeInit` again **without** `nativeDestroy`. The engine must keep its UI state, rebuild its GL resources and clear its texture cache. The shell drops pending uploads, replays discovery JSON and playback state, republishes Home with any search rail last (so focus doesn't jump to Search), then uploads artwork again.
- Each frame the shell calls `nativeFrame` (`dt` is clamped to 0.1 s), then polls commands until `null`, up to 16.
- The surface is `RGBA8888` with 16-bit depth and composites **premultiplied** alpha. Clear to `(0,0,0,0)` wherever video should show through. The engine owns clearing.
- On panels wider than 1920 px, the surface is fixed at 1920×1080.
- A missing symbol or a Java-side exception switches to the fallback screen. A native crash can't be caught.

### Textures

- The key is the **exact string** from `poster_path`, `landscape_path`, `backdrop_path` or `clearlogo_path`.
- Pixels are tightly packed RGBA8, top row first, with **straight** (non-premultiplied) alpha.
- Maximum widths: poster 300, landscape 480, backdrop 640, clearlogo 500.
- The shell prefetches the most visible Home art, up to 80 textures and 48 MB of RGBA, at about 3 MB of uploads per frame. Each feed page, series or season adds up to 48 more, ahead of anything still queued and outside the 48 MB budget. For anything else, send `{"cmd":"load_art","key":"<path>"}`. That includes art your cache has evicted: the shell can't see evictions.
- A key can be uploaded more than once. Replace the old texture.
- At most 24 decoded textures wait for upload. Past that, the oldest low-priority one is dropped and can be requested again.
- Opening another feed, series or season cancels the previous screen's queued art. Appending a page doesn't.
- The 48 MB prefetch is GPU memory on top of the app's own. The `<50 MB` idle target hasn't been measured on a device, so treat this budget as the first thing to tune.

### Home, search and sources

- `nativeSetHomeJson` gets a raw `HomeSnapshot`.
- Search results arrive through the same call, as an extra poster rail with `id` and `section` both `"search"`. It's **first** only when the results are new, so that's your cue to move focus there. On later home refreshes it goes last. Home clears it, and so does `{"cmd":"search","query":""}`.
- Every `fetch_streams` you don't cancel gets an answer. If the lookup fails or finds nothing, it's `{"media_id":…,"elapsed_ms":0,"candidates":[]}`. Back while it's loading is forwarded to you and the late answer is dropped. If something else cancels the lookup (Home or a phone-remote play), the shell sends you Back to close the picker. If it's cancelled because playback is being stopped, no Back is sent: close a picker over video yourself when playback stops.
- While a feature plays, the shell resolves sources for **that** title and episode, whatever `fetch_streams` names.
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
- **A failed `load_feed`, `load_series` or `load_season` is still answered, with an empty string.** Treat a payload that doesn't parse as that request failing: clear the loading state and let the viewer retry. Don't treat it as an empty result.
- Nothing is sent when a request is superseded or the app stops mid-request. Don't let a loading state block the viewer from asking again.
- After an episode of the series on screen stops, the shell sends a fresh `SeriesDetailResponse` unasked. If the viewer is on another season, `active_season` and `episodes` are replaced with that season's. If the refresh fails, nothing is sent.

### Playback state

| Situation | `playing` | `badge` |
| --- | --- | --- |
| Feature playing or paused | `true` (`paused` says which) | Stream badge, or a track name for 3 s after cycling |
| Trailer loading | `false` | `""` |
| Trailer's first frame is on screen | `false` | `"TRAILER"` |
| Idle | `false` | `""` |
| A requested trailer is over, and you didn't stop it | `false` | `"TRAILER_STOPPED"` |

Wait for `"TRAILER"` before making the hero transparent, which avoids flashing a black or stale video surface.

`"TRAILER_STOPPED"` is sent once when a trailer can't be found, is refused, fails, ends, or the shell stops it (for example when the activity pauses). Clear your trailer state on it. It isn't sent for your own `stop_trailer`, or while a feature is playing. The ordinary idle state may arrive before or after it.

Position and duration are filled in for features and trailers.

### Commands

The required set works as specified, with these details:

- `play_media` and `fetch_streams` accept optional `season` and `episode`. Without them, a series resumes its saved episode or starts at S1 E1. Once a series or season has loaded, each of its episodes resumes from its own progress.
- `play_media` with `"start_from_beginning": true` starts at 0, including auto-fallbacks and a pick from the source picker that opens when nothing can auto-play.
- `load_feed` takes `feed`, `page` (default 1) and `append` (default false). `load_series` takes `tmdb_id` and an optional `media_id`. `load_season` takes `tmdb_id` and `season` (0 is the specials).
- `seek.secs` is an **absolute** position. Send `"relative": true` for a skip. A negative value is always treated as relative.
- `play_trailer` takes `url` (a stream, or a `/api/v1/trailer/...` endpoint) or `media_id`. An optional `muted` wins; otherwise it's muted unless the Trailer key was pressed in the last 4 s.
- `play_trailer` also takes `rect`, `[x, y, w, h]` in 1920×1080 coordinates. The video is letterboxed and centred in that box, without subtitles. A missing or invalid `rect` means fullscreen. `stop_trailer`, `play_media`, and the trailer ending or failing all restore fullscreen.
- `set_trailer_muted` takes a required `muted` boolean. It also applies to a trailer that's still loading, if it arrives after that `play_trailer`.
- Trailers are ignored while a feature is playing. While one is starting, or the activity is paused, they're refused with `"TRAILER_STOPPED"`.
- For `play_stream`, the shell shows its own badge when it knows the candidate (it adds optical compatibility) and uses your `badge` otherwise.
- Optional extras: `fetch_pairing`, `load_art` (`key`), `playback_play`, `set_subtitle_settings`, `set_nav_sound` (`sound`), `caption_safe_rect`, `stop` and `exit`. Back is always forwarded while browsing, so send `exit` from the root screen if Back should leave the app.

During playback the shell forwards Back to the engine (cancelling a loading `fetch_streams` first) so the engine can close the source picker, dismiss the OSD and resume if paused (`playback_play`), or emit `stop` when nothing is on screen. The picker stays yours after a failed lookup, so Back closes it without dismissing the OSD underneath or stopping playback.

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
