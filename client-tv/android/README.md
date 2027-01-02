# Velvet TV shell (Android TV / Fire TV)

The Kotlin host for the Velvet TV client, with no Google Play Services. Media3 decodes straight into a full-screen `SurfaceView`, and the Zig + Clay engine draws on a translucent `GLSurfaceView` above it, so video never takes a trip through GL.

Velvet supports Android 7.1+ and Fire OS 6+ (`minSdk 25`) with OpenGL ES 3.0+. Community testing confirmed the Fire OS 6 Stick (`AFTMM`) works. Full hardware verification is pending for that model. It uses live codec, display and audio probes.

Hardware testing on Fire OS 7+ and Android 9+ includes the Insignia Fire TV (`AFTDCT31`, Fire OS 7 / API 28, 32-bit `armeabi-v7a`) and Chromecast with Google TV (`sabrina`). It builds and boots without `libvelvet_engine.so`: you get a status and pairing screen, and the phone remote can still start playback.

## Build

You need JDK 17 (set `JAVA_HOME` if `java` on your `PATH` is not JDK 17), `platforms;android-35`, `build-tools;35.0.0` and `ndk;27.2.12479018`.

```bash
export ANDROID_HOME=$HOME/Android/Sdk          # Linux (macOS: $HOME/Library/Android/sdk)
cd client-tv/android
./gradlew assembleRelease      # app/build/outputs/apk/release/app-release.apk (R8 + resource shrink)
./gradlew assembleDebug        # app/build/outputs/apk/debug/app-debug.apk
./gradlew testDebugUnitTest    # protocol, artwork, input, device profiles, network limits, discovery, provisioning,
                               # Brain identity/enrollment, telemetry, settings, nav sounds, perf, boot and shell flows
./gradlew lintDebug
```

`assembleRelease` is the default for `scripts/build-all.sh` and `scripts/sideload-tv.sh`. It's minified with R8, shrinks resources, and is signed with the local debug keystore so it sideloads. `proguard-rules.pro` keeps all JNI entry points and the ADB `ProvisioningReceiver`; everything else on the wire is parsed by hand with `org.json`, so nothing needs reflection. GMS and Firebase are excluded from every configuration, transitively too.

To bundle the engine, copy it into `app/src/main/jniLibs/{armeabi-v7a,arm64-v8a}/libvelvet_engine.so` (`scripts/build-all.sh` does this). Those files are gitignored.

Gradle also stages `LICENSE` (AGPL-3.0-only), `docs/legal/LICENSE-MIT` (the `velvet-proto` wire protocol and `wit/` plugin ABI), and `docs/legal/THIRD_PARTY_NOTICES.md` into `assets/licenses/` inside every debug and release APK (covering the bundled SIL OFL fonts and Clay in `libvelvet_engine.so`) without duplicating those files under `client-tv/android/`.

The standalone boot test runs the real activity under Robolectric at APIs 25, 28 and 35 against a fake brain. With `velvet.dumpRenders=true` in the test JVM, it writes frames of the fallback screen to `app/build/reports/velvet-frames/`.

## Device profiles

Velvet reports the highest valid physical mode the display supports. A box with a 1080p interface can still report 4K to the Brain. The standard ranking budget is 65 Mbps at 2160p and above, 40 Mbps from 1080p through 2159p and 25 Mbps below 1080p. If Android reports no usable mode, generic devices fall back to 1080p. Chromecast with Google TV (`sabrina`) and Shield TV fall back to 4K. The Insignia Fire TV (`AFTDCT31`) has a fixed 4K preset at 65 Mbps.

All NVIDIA Shield TV presets report HEVC. Velvet checks the connected display for HDR10 each time it builds the profile. Dolby Vision requires support from both the decoder and the display on eligible models. No Shield preset advertises AV1 or hardware H.264 Hi10p decoding.

| Shield TV | Android codename | Dolby Vision | 4K ranking budget |
| --- | --- | --- | --- |
| 2015 / 2017 | `foster` / `darcy` | No | 120 Mbps |
| 2019 Tube | `sif` | If supported | 65 Mbps |
| 2019 Pro | `mdarcy` | If supported | 120 Mbps |
| `SHIELD Android TV` with unknown codename | Other | If supported | 65 Mbps |

The 120 Mbps budget gives high-bitrate UHD remuxes room in the Brain’s ranking. Actual network throughput and playback still need [hardware verification](../../docs/HARDWARE-VERIFICATION.md#nvidia-shield-tv-and-digital-audio).

### Automatic audio output

Explicit settings in Velvet or provisioning always win. In `auto`, the Insignia preset keeps `optical_spdif`. Other devices use the first matching rule below when Android Surround Sound is set to Auto.

1. HDMI or HDMI eARC with confirmed Dolby TrueHD or DTS-HD passthrough selects `hdmi_earc`.
2. Optical S/PDIF with confirmed AC-3 or DTS passthrough selects `optical_spdif`.
3. Everything else uses `stereo_pcm`. That includes HDMI ARC and mixed paths such as HDMI plus optical. HDMI and eARC also stay on stereo when the best available format is lossy, even if the receiver supports both DD+ Atmos and AC-3.

On API 33+, Velvet checks the active movie route and its direct playback profiles. An unknown active output keeps Velvet on stereo.

On older versions, Velvet ignores unclassified entries in the connected output list, such as telephony devices. If both HDMI and eARC appear, Velvet stays on stereo because it can't tell which path is active. Bluetooth, USB, wired headphones and other competing outputs keep Velvet on stereo. With a plain HDMI output, Velvet ignores the built-in speaker entry because source boxes such as Shield TV on Android 11 report a permanent `DummySpeaker`. A TV panel with built-in speakers and only ARC, eARC or optical stays on stereo.

Before API 33, the optical output must advertise the same AC-3 or DTS format that Android confirms for playback. API 29–32 uses `AudioTrack.isDirectPlaybackSupported`. On API 25–28, Media3 `AudioCapabilities` relies on the HDMI plug broadcast and external surround settings. A standalone optical box without an HDMI broadcast or external surround signal stays on `stereo_pcm`. If you know the receiver supports it, select Optical SPDIF in Velvet.

A missing route or Android Surround Sound set to Never, Always or Manual also gives stereo.

## Point it at a brain

Usually you don't have to. A TV that was never pointed anywhere finds a brain on its own: `velvet-brain` advertises `_velvet._tcp.local.` over mDNS, and the shell browses for it with the plain SDK `NsdManager` (no Play Services).

- It starts looking at launch when nothing is saved, and also whenever a brain it found earlier stops answering (a new DHCP lease, say).
- Each scan lasts at most 12 seconds. The Wi-Fi multicast lock is held only during a scan and released on timeout, on stop, and when the app goes to the background. A scan that finds nothing is retried after 15 s, then 30 s, up to every 2 minutes.
- A brain only gets adopted once its `GET /health` says exactly `"status": "ok"`. `{}`, any other status, a non-2xx reply or a redirect doesn't count: the address has to answer for itself. If the TXT `id` and the reply's `brain_id` are both there, they have to match. A `brain_id` only `/health` reports gets saved with the brain.
- The build default still gets its chance first: if it answers, scanning stops and nothing gets saved. If it fails, the TV switches, says "Connected to …", and remembers the brain (`brain_source=discovered`).
- When a saved brain is looked for again, a brain with the same advertised name gets picked right away. A differently named one is only taken if the scan ends without finding anything better.
- It never switches in the middle of a feature: it waits for the feature to stop.
- It never adopts a brain whose TXT says `auth=true`: enrolling needs a person to check the fingerprint and type the Brain host's code (see [Brain identity and enrollment](#brain-identity-and-enrollment)). Point the TV at such a brain explicitly instead.
- Addresses are picked in this order: private LAN IPv4, other IPv4, routable IPv6, IPv4 link-local, loopback. IPv6 link-local never gets used because it needs a zone index that a URL can't carry. TXT `name`, `auth`, `version` and a plain `path` are read.

To pin a brain explicitly, provision the TV over ADB. This works on release builds:

```bash
adb shell am broadcast -a tv.getvelvet.ACTION_PROVISION -n tv.getvelvet/.ProvisioningReceiver -f 0x20 \
    --es brain_url http://<host>:7420
# forget it and discover again:      --es brain_url auto
# audio wired differently:           --es audio_output hdmi_earc   (optical_spdif, stereo_pcm, or auto for the preset)
```

The URL is remembered. An explicit URL always wins: discovery never replaces it. Without one, a release build relies on discovery, or on the build-time default. That default is `http://127.0.0.1:7420`, which pairs with `adb reverse tcp:7420 tcp:7420`; override it with `-PvelvetBrainUrl=...`. A loopback URL saved before discovery existed counts as unconfigured.

### Provisioning

`ProvisioningReceiver` is exported, but the manifest only lets senders holding `android.permission.DUMP` reach it. That's a signature|privileged|development permission: the ADB shell (UID 2000) holds it on every API level the app supports (28 and up), and a third-party app can't get it without someone granting it over ADB.

- The `-n` is required: Android 8+ doesn't deliver implicit broadcasts to manifest receivers. `-f 0x20` (`FLAG_INCLUDE_STOPPED_PACKAGES`) makes sure the broadcast arrives even if the app was just installed and has never been opened.
- Only `tv.getvelvet.ACTION_PROVISION` is accepted. Pass `brain_url`, `audio_output` or both, as strings (`--es`). `auto` clears either one; `brain_url auto` also forgets the discovered brain's name and ID.
- Brain URLs go through the same normalization as everywhere else, and only `http` and `https` are accepted. Audio outputs have to be one of the names above.
- A request is all or nothing. If one value is invalid, nothing is written.
- Preferences are committed to disk before the result goes back, so an `am start` straight after sees them. A TV that's already running applies them at once: it switches brain, or rebuilds itself for a new audio output. One that's in the background picks them up when it comes back.
- Provisioning a `brain_url` (including `auto`) is the deliberate way to retarget a TV that has already pinned a Brain identity. It arms a one-shot re-pin: the next Brain that proves its identity replaces the pin, and any bearer bound to the old one is dropped. The flag clears as soon as a Brain verifies. Discovery and launch extras never set it.
- `scripts/sideload-tv.sh` with `BRAIN_URL=...` sends this broadcast for you, then launches the app.

`am broadcast` prints the result. `-1` is `RESULT_OK`, and the data is the saved state:

```text
Broadcast completed: result=-1, data="{"ok":true,"applied":["brain_url"],"brain_url":"http://192.168.1.50:7420","brain_source":"intent","audio_output":"auto"}"
```

`0` is `RESULT_CANCELED`, with `{"ok":false,"error":"<code>","message":"…"}`. The codes are `invalid_brain_url`, `invalid_audio_output`, `nothing_to_provision`, `unsupported_action`, `unreadable_extras` and `commit_failed`. If the receiver never ran, the result stays `0` with no data, so check for `result=-1`.

### Launch extras (debug builds only)

Debug builds also take the same two extras on the launch intent, and apply them while the app is running too:

```bash
adb shell am start -n tv.getvelvet/.MainActivity --es brain_url http://<host>:7420
adb shell am start -n tv.getvelvet/.MainActivity --es audio_output hdmi_earc
```

The launcher activity is exported, so any app on the TV can start it with extras. **Release builds ignore every launch extra that would change a setting**, and log `launch_extras_ignored` instead. A recreated activity doesn't replay its launch extras, so it can't undo a later provisioning. A launch-extra `brain_url` can move the address of the pinned Brain but never re-pin a different one.

## Telemetry and state logs

While a feature plays, every `device_state` on `/ws/remote` carries `velvet_proto::DeviceTelemetry`:

```json
"telemetry": {
  "video_codec": "video/hevc", "audio_codec": "audio/ac3", "audio_output": "optical_spdif",
  "width": 3840, "height": 2160, "dropped_frames": 0, "last_error": null,
  "updated_at": "2026-11-28T18:00:00Z"
}
```

Codecs are the sample MIME types the decoder actually got. The size is the decoded size (falling back to the container's). Dropped frames add up per item. Unknown values are JSON `null`, except `dropped_frames`, which is always a number. `last_error` is `ERROR_CODE_…: detail`, with URLs and `key=value` secrets stripped. It sticks around after a failed feature, so it still goes out with idle states, until a later feature reaches READY. With nothing playing and no error, `telemetry` is left out entirely.

Changes go out right away, but dropped frames only count when they cross an order of magnitude (1, 10, 100…). Otherwise the regular 1 s playback tick picks up the new count, so a rising counter can't flood the socket.

Key transitions also go to logcat as one JSON object per line, so an agent on ADB can parse them instead of grepping prose:

```bash
adb logcat -s VelvetState:I
# I VelvetState: {"event":"brain_discovered","at":"…","name":"Den","url":"http://192.168.1.50:7420",…}
```

Events: `discovery_started`, `brain_discovered`, `brain_probe` (`healthy`, `brain_id`, and `reason`: `unhealthy` or `brain_id_mismatch`), `brain_adopted`, `brain_connected`, `discovery_finished` (`outcome`, `brains_found`), `provisioned` (`applied`, `brain_url`, `brain_source`, `audio_output`), `provision_rejected` (`error`), `launch_extras_ignored` (`extras`), `audio_route_resolved` (`resolved`, `source`, `routed`, `connected`, `surround_untrusted`, `sdk`), `playback_started` and `playback_error` (`error_code`, codecs, size). Stream URLs never get logged.

## Brain identity and enrollment

Every session starts with `POST /api/v1/identity/challenge`: the Brain signs a fresh nonce (and its `require_auth` flag) with its P-256 key, and the TV pins the key's SHA-256 fingerprint in `brain-trust.json`. No other API call, and no bearer, leaves the TV until that proof checks out. A host that answers with a different key is refused with "Brain identity changed" and treated as unreachable, so discovery can go looking for the real one.

- **`require_auth = false`:** nothing to do. The first Brain the TV verifies is pinned silently (trust on first use), and discovery, provisioning and reconnects work as above.
- **`require_auth = true`:** the TV asks to be enrolled:
  1. Match the fingerprint in the TV's pairing prompt to the Brain startup log.
  2. On the Brain host, read the eight-digit code from `tv-pairing-code` in the configured Brain data directory and enter it on the TV. The file is private to the Brain user and the code rotates when used. (It's separate from the six-digit phone-remote code.)
  3. The TV keeps a device-bound bearer in app-private storage and re-verifies the same Brain key before every reconnect, including at a new address.

The TV sends its bearer as an `Authorization` header on `/ws/remote`; browsers use the single-use `?ticket=` from `POST /api/v1/ws/ticket` instead.

Keep `brain-identity.pk8` with the Brain data during a move or restore. To deliberately trust a different Brain, provision its `brain_url` over ADB (see [Provisioning](#provisioning)); that keeps the TV's settings and device ID. Clearing Velvet's app storage also works, but resets both.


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
| Back | Sent to the engine (cancels a pending play first) | Forwarded to the engine (cancels a pending `fetch_streams` first) so it closes the source picker, Projectionist Rail or Episode Tray, dismisses the OSD / resumes playback, or emits `stop` when nothing is on screen |
| Play/Pause | Sent to the engine as `8` | Handled by the shell (forwarded to the engine on the post-episode slate) |
| Fast forward / Rewind | Ignored | Tap: progressive skip ladder starting at the Seek Step setting; hold: steady scrub by Seek Step |
| Next / Previous (`MEDIA_NEXT`/`MEDIA_PREVIOUS`, `MEDIA_SKIP_FORWARD`/`MEDIA_SKIP_BACKWARD`) | Unchanged | First press goes to the engine as `10` / `11` (chapter hop; nothing on a file without chapters); repeats are swallowed |
| `INFO`, `Y`, `T` | Trailer (`9`) | Sent to the engine |

Playback overlays share one exclusive D-pad focus machine:

| Playback state | Key behavior |
| --- | --- |
| House Lights (paused 25 s with no input) | OK or Play/Pause resumes on the scrub bar; Back lifts to the paused OSD; Left/Right and FF/RW lift and seek on the same press, so a hold scans as always; Up/Down and media keys only lift, and their repeats are swallowed until release |
| Bare video | Left/Right tap-skip (or hold-scrub); OK pauses/wakes OSD; Down wakes Tier 1 OSD on the scrub bar; Up opens the Projectionist Rail (`Subtitles`); Back stops playback |
| Tier 1 OSD (scrub bar) | Left/Right tap-skip or hold-scrub; OK toggles pause; Down moves to the pill row; Up or Back dismisses OSD |
| Tier 1 OSD (pills: `Pause/Resume · Subtitles · Audio · [Chapters] · Sources · Stop`; `Chapters` only on chaptered files, opening the rail's chapter list) | Left/Right move across pills; OK activates the focused pill; Up returns to scrub bar; Down opens the Episode Tray on series/anime |
| Projectionist Rail (Subtitles / Audio / Style) | Up/Down move rows; Left/Right switch between Subtitles, Audio and Style (Left on Subtitles closes the rail); OK selects track, cycles style values, or searches OpenSubtitles; FF/REW or Back closes the rail |
| Episode Tray (series/anime) | Up/Down switch between season chips and episode cards; Left/Right browse; OK plays an episode; Menu/hold-OK opens its Source Picker; FF/REW or Back closes the tray |
| Up Next card (end credits) | OK plays the next episode immediately; Down wakes Tier 1 OSD on the scrub bar (cancels countdown); Up opens the Projectionist Rail (cancels countdown); Back cancels and dismisses for the rest of this episode |
| Post-episode slate | Left/Right between `Play Next` (with 8 s auto-play when enabled), `Episodes` and `Back to Show`; Back returns to the show |
| Source Picker over video | Up/Down browse ranked candidates; OK plays the chosen release; Back closes the picker without stopping playback |

Neither target remote has a trailer button, so the Trailer mappings cover CEC remotes, keyboards, the phone remote and `adb shell input keyevent KEYCODE_T`.

In the fallback screen, OK reconnects. During playback, OK toggles pause, Left/Right and FF/REW tap through the progressive skip ladder (hold to scrub by Seek Step), Up cycles audio, Down cycles subtitles, and Back dismisses the OSD (resuming if paused) or stops playback when the OSD is already hidden. The fallback screen has no Projectionist Rail, Episode Tray or Up Next.

## Engine contract

This is what the shell does at the JNI boundary. The C signatures alone don't pin these values down, so match them in `client-tv/engine` or change both sides together.

### Symbols

`VelvetNativeBridge` is a Kotlin `object` without `@JvmStatic`, so each export is `Java_tv_getvelvet_VelvetNativeBridge_<name>(JNIEnv*, jobject, ...)`.

There are 32, and `scripts/check-contracts.py` checks `VelvetNativeBridge.kt`, `jni.zig`, and the compiled Android `.so` libraries against one another.

| Method | JNI signature |
| --- | --- |
| `nativePreloadAtlas` | `()V` |
| `nativeSetShaderCacheDir` | `(Ljava/lang/String;)V` |
| `nativeInit` | `(II)I` |
| `nativeResize` | `(II)V` |
| `nativeFrame` | `(F)V` |
| `nativeFrameStatus` | `()I` |
| `nativeOnDpad` | `(I)V` |
| `nativeOnDpadEx`, `nativeOnSeekInput` | `(IZ)V` |
| `nativeRemoteSkipSegment` (optional; phone-remote Skip Intro/Recap or undo by `playbackId`/`offerId`, `1` handled / `0` rejected) | `(Ljava/lang/String;Ljava/lang/String;)I` |
| `nativeSetHomeJson` | `(Ljava/lang/String;Z)V` |
| `nativeSetStreamsJson` | `(Ljava/lang/String;)V` |
| `nativeSetDiscoveryJson`, `nativeSetSeriesJson`, `nativeSetPairingJson` | `(Ljava/lang/String;)V` |
| `nativeSetPlaybackQueueJson`, `nativeSetPlaybackTracksJson`, `nativeSetPlaybackInfoJson` | `(Ljava/lang/String;)V` |
| `nativeSetResumePromptJson`, `nativeSetHistoryActionJson` | `(Ljava/lang/String;)V` |
| `nativeSetFeedJson` | `(Ljava/lang/String;ZI)V` |
| `nativeSetPlaybackState` | `(ZZFFLjava/lang/String;Ljava/lang/String;)V` |
| `nativeSetSubtitleSettings` | `(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V` |
| `nativeSetNavSound` | `(Ljava/lang/String;)V` |
| `nativeSetSettingsJson` | `(Ljava/lang/String;)V` |
| `nativePollNavSound` | `()I` |
| `nativePollCommand` | `()Ljava/lang/String;` |
| `nativeUploadTextureRgba` | `(Ljava/lang/String;II[B)V` |
| `nativeUploadTextureDirect` | `(Ljava/lang/String;Ljava/nio/ByteBuffer;III)Z` |
| `nativeDestroy` | `()V` |

JNI strings are *modified* UTF-8. Emoji and other characters outside the BMP arrive from `GetStringUTFChars` as surrogate pairs, and `NewStringUTF` needs the same encoding on the way back.

### Threads and lifecycle

- Every call happens on the one GL thread with the context current, except `nativePreloadAtlas`, which runs once on a background thread during `onCreate` (before EGL exists) to inflate the glyph atlas early.
- The surface renders in `RENDERMODE_WHEN_DIRTY`. A frame runs only when the shell has something new (D-pad input, any JSON or settings push, nav sound preset, playback state, a queued texture) or when the last frame asked for another. Artwork workers pause during a feature, and with the OSD hidden playback state is pushed only when it changes, so fullscreen playback draws 0 overlay frames.
- If the EGL context is lost, the shell calls `nativeInit` again **without** `nativeDestroy`. The engine must keep its UI state, rebuild its GL resources and clear its texture cache. The shell drops pending uploads, replays discovery JSON and playback state, republishes Home with any search rail last (so focus doesn't jump to Search), then uploads artwork again.
- Each frame the shell calls `nativeFrame` (`dt` is clamped to 0.1 s), then `nativePollNavSound` (every frame, so a D-pad tick plays from the frame that move woke), then `nativeFrameStatus`. Its bits: `1` wants another frame, `2` has commands (the shell then polls `nativePollCommand` until `null`, up to 16), `4` transparent idle (video shows through and nothing animates, so even pending textures wait). A library without `nativeFrameStatus` gets `1|2`, the old continuous behaviour.
- The surface is `RGBA8888` with no depth buffer and composites **premultiplied** alpha. Clear to `(0,0,0,0)` wherever video should show through. The engine owns clearing.
- On panels wider than 1920 px, the surface is fixed at 1920×1080.
- A missing symbol or a Java-side exception switches to the fallback screen. A native crash can't be caught.

### Textures

- The key is the **exact string** from `poster_path`, `landscape_path`, `backdrop_path` or `clearlogo_path`.
- Pixels are tightly packed RGBA8, top row first, with **straight** (non-premultiplied) alpha.
- `nativeUploadTextureDirect` gets a direct `ByteBuffer` from a reusable pool (position 0, limit = byte count) and returns `false` to ask for the `nativeUploadTextureRgba` copy instead. A library without it gets the `byte[]` path.
- Maximum widths: poster 300, landscape 480, backdrop 640, clearlogo 500.
- The shell prefetches the most visible Home art, up to 80 textures and 48 MB of RGBA, at about 3 MB of uploads per frame. Each feed page, series or season adds up to 48 more, ahead of anything still queued and outside the 48 MB budget. For anything else, send `{"cmd":"load_art","key":"<path>"}`. That includes art your cache has evicted: the shell can't see evictions.
- A key can be uploaded more than once. Replace the old texture.
- At most 24 decoded textures wait for upload. Past that, the oldest low-priority one is dropped and can be requested again.
- Opening another feed, series or season cancels the previous screen's queued art. Appending a page doesn't.
- The 48 MB prefetch is GPU memory on top of the app's own. The `<50 MB` idle target hasn't been measured on a device, so treat this budget as the first thing to tune.

### Home, search and sources

- `nativeSetHomeJson` gets a raw `HomeSnapshot`, and whether the shell saved it earlier. The engine picks the section to open on from a saved one, then settles it on the first live one.
- Search results arrive through the same call, as an extra poster rail with `id` and `section` both `"search"`. It's **first** only when the results are new, so that's your cue to move focus there. On later home refreshes it goes last. Home clears it, and so does `{"cmd":"search","query":""}`.
- Every `fetch_streams` you don't cancel gets an answer echoing its optional `request_id`. If the lookup fails or finds nothing, it's `{"media_id":…,"unsolicited":false,"elapsed_ms":0,"candidates":[]}` (with optional `title`, `season`, `episode`, `request_id`). Back while it's loading, Home, or a phone-remote play that cancels an open/loading picker sends an idempotent `{"close":true}` payload through `nativeSetStreamsJson` and drops the late answer. If it's cancelled because playback is being stopped, no close payload is sent: close a picker over video yourself when playback stops.
- While a feature plays, the shell resolves sources for **that** title and episode (or another episode of the playing series when requested from the Episode Tray), and includes the authoritative `media_id`, `title`, `season` and `episode` in the reply.
- `nativeSetStreamsJson` gets a `StreamResolveResponse` enriched with optional target and correlation fields (`media_id`, `title`, `season`, `episode`, `request_id`, `resolve_id`, `unsolicited`) or `{"close":true}`. A candidate with no `direct_url` gets a `velvet-stream:<id>` placeholder, so echo `direct_url` back as `play_stream.url` (along with `resolve_id` when present) and the shell does the rest. `stream_id` works too.
- The shell also sends streams JSON with `"unsolicited": true` when `play_media` finds candidates but nothing to auto-play.

### Discovery, feeds and series

All three calls get the brain's response unchanged.

| Call | JSON | When |
| --- | --- | --- |
| `nativeSetDiscoveryJson` | `DiscoveryCatalog` | On connect, retried on the next live Home if that failed, and up to three times 2.5 s apart while the Brain reports `addon_catalogs_warming`. Switching brains sends `{"categories":[]}` first |
| `nativeSetFeedJson(json, append, gen)` | `FeedPageResponse` | Answers `load_feed`, echoing its `append` and `gen`. The engine drops an answer to a first page it has since asked for again |
| `nativeSetSeriesJson` | `SeriesDetailResponse` or `SeasonEpisodesResponse` | Answers `load_series` or `load_season` |
| `nativeSetPlaybackQueueJson` | Active episodic queue JSON (`{"active":false}` when idle/stopped) | Tracks active show/season/episode, Bottom Episode Tray season list, credits Up Next target, and `ended` slate handoff |

- A `load_feed` with `append: false` drops every feed request still in flight. A newer append drops an older one, but never a first page.
- A newer `load_series` drops older series and season requests. A newer `load_season` drops older seasons.
- **A failed `load_feed`, `load_series` or `load_season` is still answered, with an empty string.** Treat a payload that doesn't parse as that request failing: clear the loading state and let the viewer retry. Don't treat it as an empty result.
- Nothing is sent when a request is superseded or the app stops mid-request. Don't let a loading state block the viewer from asking again.
- After an episode of the series on screen stops, the shell sends a fresh `SeriesDetailResponse` unasked. If the viewer is on another season, `active_season` and `episodes` are replaced with that season's. If the refresh fails, nothing is sent.

### Playback state

| Situation | `playing` | `badge` |
| --- | --- | --- |
| Feature playing or paused | `true` (`paused` says which) | Stream badge while playing. Paused, the candidate's print (`4K · Dolby Vision P8 · …`) when known. A track name for 3 s after cycling |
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
- `load_feed` takes `feed`, `page` (default 1), `append` (default false) and `gen`, which goes back with the answer. `load_series` takes `tmdb_id` and an optional `media_id`. `load_season` takes `tmdb_id` and `season` (0 is the specials). For a `series:tt…` card both take `imdb_id` instead of `tmdb_id`, and `load_series` then needs `media_id`; the answer names the TMDb ID to go on with, if there is one.
- `load_feed` for a `library:*` feed also takes `watch` (`unwatched` or `in_progress`), `genre`, `tag` and `source`, each only when set. The feed key does not change with them, so an older answer must never follow a newer request.
- `fetch_library_facets` takes `section` (`all`, `movies`, `tv` or `anime`) and answers with the body of `GET /api/v1/library/facets`, or an empty string when that failed.
- `seek.secs` is an **absolute** position. Send `"relative": true` for a skip. A negative value is always treated as relative.
- `play_trailer` takes `url` (a stream, or a `/api/v1/trailer/...` endpoint) or `media_id`. An optional `muted` wins; otherwise it's muted unless the Trailer key was pressed in the last 4 s.
- `play_trailer` also takes `rect`, `[x, y, w, h]` in 1920×1080 coordinates. The video is letterboxed and centred in that box, without subtitles. A missing or invalid `rect` means fullscreen. `stop_trailer`, `play_media`, and the trailer ending or failing all restore fullscreen.
- `set_trailer_muted` takes a required `muted` boolean. It also applies to a trailer that's still loading, if it arrives after that `play_trailer`.
- Trailers are ignored while a feature is playing. While one is starting, or the activity is paused, they're refused with `"TRAILER_STOPPED"`.
- For `play_stream`, the shell shows its own badge when it knows the candidate (it adds optical compatibility) and uses your `badge` otherwise.
- Optional extras: `fetch_pairing`, `load_art` (`key`), `playback_play`, `select_subtitle` (`id`), `select_audio` (`id`), `fetch_external_subtitles`, `play_next_episode` (`media_id`, `season`, `episode`, `mark_current_watched`), `load_playback_season` (`media_id`, `season`), `playback_overlay_state` (`tray_open`, `up_next_visible`, `post_episode_active`), `set_playback_settings` (`auto_play_next`, `volume_leveling`), `set_subtitle_settings`, `set_nav_sound` (`sound`), `set_library_sort` (`sort`: `recent` or `az`; store it and send it back as `library_sort` in settings), `caption_safe_rect`, `subtitle_timing` (`original`: re-attach the active online subtitle with or without its Cue-Clock `?sync=` lease), `stop` and `exit`. Back is always forwarded while browsing, so send `exit` from the root screen if Back should leave the app.

During playback the shell forwards Back to the engine (cancelling a loading `fetch_streams` first) so the engine can close the source picker, dismiss the OSD and resume if paused (`playback_play`), or emit `stop` when nothing is on screen. The picker stays yours after a failed lookup, so Back closes it without dismissing the OSD underneath or stopping playback.

## Brain assumptions

`velvet-proto` doesn't define these yet:

- **`POST /api/v1/streams/play`** gets `media_id`, `device_id`, `stream_id`, `season`, `episode`, `info_hash`, `file_idx`, `provider`, `debrid_provider` and the full `candidate`. Empty optional fields are left out. The shell reads `url`, `direct_url` or `stream_url` from the response.
- **`/ws/remote`:** the TV only acts on events whose `target_device_id` matches its own. It sends `register_device` on connect, and `device_state` every second during playback, every 10 s otherwise, and on changes.
- **`GET /api/v1/media/{id}`** returns a `MediaItem`, either at the top level or under `item` or `media`.
- **Progress** is posted every 15 s, on pause and on stop. 90% counts as watched for movies/series and 88% for anime.

## What still needs hardware

The tests cover the wire format, input handling and the standalone boot path. They can't cover any of this, so check it on both TVs (and if you're testing on another Android TV / Fire TV box or eARC/optical AVR, run the read-only [`velvet-profile`](../../skills/velvet-profile/SKILL.md) skill via `npx skills add getvelvet/velvet --skill velvet-profile -y` or `https://getvelvet.tv/PROFILE.md` and attach the redacted `velvet-profile-v1` dossier to a [hardware compatibility issue](https://github.com/getvelvet/velvet/issues/new?template=hardware_playback.yml)):

- 4K HEVC, AV1 and Dolby Vision decode, plus HDR switching
- the display-mode probe on non-preset boxes (does a 1080p-UI box report its 4K mode?)
- Shield TV 2019 Dolby Vision Profile 5 and Profile 8 playback and TrueHD/DTS-HD passthrough to a compatible receiver
- what actually comes out of optical SPDIF, including AC-3 and DTS passthrough
- HDMI eARC bitstreaming of TrueHD, DTS-HD MA and DD+ Atmos, which depends on what each box's audio HAL reports (not yet tried on eARC/AVR gear)
- layering of the video and engine surfaces, and subtitles above them
- audio and subtitle track cycling on real multi-track files, plus online subtitle sidecars attached mid-playback without losing position or audio track
- VobSub bitmap subtitle positioning and 5-second cue timing on real DVD/MKV rips
- MKV-chapter credits detection that drives Up Next and Credit Dark
- media Next/Previous keys on each remote (and over CEC), and the seamless binge handoff into the same ExoPlayer on 4K HDR episodes
- House Lights on an OLED panel; a discrete `MEDIA_PAUSE` on an already paused film never reaches the engine, so the plate stays lit until another key (Play/Pause works)
- remote key codes and long-press feel, cold boot time and memory use

Playback → Match frame rate is off by default. During full playback, Velvet requests a same-resolution mode using the decoded video format’s frame rate and restores the previous preference on exit. It uses Android’s window display-mode API on Fire OS and Android TV. Available modes depend on the display and HDMI chain. The picture may briefly go dark during HDMI resync. Velvet disables Media3’s automatic surface refresh-rate votes so previews and opt-out playback keep the normal display mode.

There’s no `MediaSession`, so don’t expect Alexa or Assistant transport commands to work.
