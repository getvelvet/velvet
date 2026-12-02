# Byte Truth: container preflight, Goose v2, and the debrid budget

Status: Foundation 2 (Wave 1). Branch `t3/foundation-2-preflight-goose-v2`, base `5dffadd`. The
design and the final code (`3512a24`) were approved by the Coding Triad (Claude Opus 5.5, GPT-6.2
Sol, Gemini 4 Neon) and the provenance copy by the UI/UX triad (Claude Fable 5.2, Claude Opus 5.5,
Gemini 4 Neon); section 9 lists what review changed.

Velvet used to rank streams from release names alone. Foundation 2 adds three pieces that work
together:

1. **Preflight** reads the first bytes of a stream the TV is already playing (one 64 KiB HTTP
   Range request, plus a targeted `SeekHead` jump when needed) and stores what the container
   holds in `release_facts`.
2. **Goose v2** ranks every candidate with a hard veto bitmask, a lexicographic `u64` key and a
   `u32` provenance word. Container facts override filename guesses field by field.
3. **The debrid budget pool** puts brain-side debrid work behind one priority gate with a token
   bucket per provider, so an interactive play never queues behind background work.
   `debrid_cache_state` remembers definitive cache answers.

Playback outcomes reported by the TV (`release_outcome`) feed back into the ranking per device
model, which closes the loop.

## 1. Module map

| Concern | File |
| :--- | :--- |
| Tables and queries | `crates/velvet-db/src/releases.rs` (hooked from `lib.rs` `migrate`) |
| Prober, keys, facts to truth, attempts | `crates/velvet-brain/src/preflight.rs` |
| Pure Matroska parser | `crates/velvet-brain/src/preflight/mkv.rs` |
| Pure ISO-BMFF (MP4) parser | `crates/velvet-brain/src/preflight/mp4.rs` |
| `hvcC` + SPS VUI, `avcC`, `av1C`, `dvcC`/`dvvC`/`dvwC`, HDR classification | `crates/velvet-brain/src/preflight/codec.rs` |
| Shared parser types and sparse windows | `crates/velvet-brain/src/preflight/model.rs` |
| OpenSubtitles hash | `crates/velvet-brain/src/preflight/oshash.rs` |
| Debrid budget pool | `crates/velvet-brain/src/preflight/budget.rs` |
| Cache oracle, shared play resolves | `crates/velvet-brain/src/preflight/oracle.rs` |
| Goose v2 kernel | `crates/velvet-ranker/goose/ranker.goose`, `goose/kernel.c`, `src/v2.rs` |
| Pre-rank signals | `BrainState::rank_with_goose_v2` in `crates/velvet-brain/src/lib.rs` |
| Play hooks, outcome endpoint | `crates/velvet-brain/src/http.rs` |
| Hash-matched subtitles | `crates/velvet-brain/src/subtitles.rs` |
| Bounded Matroska `Cues` reader (Cue-Clock) | `crates/velvet-brain/src/preflight/mkv/cues.rs`, `Prober::read_cue_index` |
| Cue-Clock leases, alignment and re-timing | `crates/velvet-brain/src/subsync.rs`, `subsync/align.rs`, `subsync/timing.rs` |

## 2. Preflight

### 2.1 Pure parsers over sparse bytes

The parsers are synchronous functions over `SparseBytes`, a set of fetched windows (merged
when they touch) plus the total file size. A parser either returns facts or asks for exactly
one more window:

```text
parse(&SparseBytes) -> Step::Done(ContainerFacts) | Step::Need { offset, len } | Step::Fail(reason)
```

The async driver fetches the first window, runs the parser, fetches what it asks for and runs it
again. Re-parsing a few KiB costs microseconds, and all byte logic stays deterministic and
testable without a network.

### 2.2 Matroska rules (from live gate check G3)

- The first window is `bytes=0-65535`. On 5 of 6 real files it held `EBML`, `Segment`,
  `SeekHead`, `Info`, `Tracks` and `Chapters`.
- Top-level children are walked in order up to the first `Cluster`. When `Tracks` or `Chapters`
  lie past the fetched bytes, the parser jumps straight to the `SeekHead` offset. `Attachments`
  and `Cues` payloads are never targeted. `attachment_bytes` comes from the element size alone
  (One Pace: 11.35 MB of fonts at offset 45,041, `Chapters` at 11,399,797).
- `has_cues`: 1 when `SeekHead` lists `Cues` or a `Cues` header is seen; 0 only when a complete
  `SeekHead` (a nested one followed at most once) lists none; -1 (unknown) otherwise. Only a
  verified 0 can veto.
- `Tracks`: `CodecID`, `CodecPrivate`, `DefaultDuration` (snapped to exact rationals such as
  24000/1001), `Name`, `LanguageIETF` (preferred), `Language`, `FlagDefault`, `FlagForced`,
  `FlagHearingImpaired`, `FlagCommentary`, pixel size, `StereoMode`, channels and
  `BlockAdditionMapping`. A missing language is stored as undetermined, never as English.
  `A_DTS` becomes DTS-HD when the track name or channel count says so.
- HDR comes from three independent sources, because 3 of the 4 real 2160p HDR/DV files omitted
  `Colour`: the Matroska `Colour` element; the `hvcC` SPS VUI (`transfer_characteristics`,
  `colour_primaries`) and `avcC`/`av1C` bit depth (10-bit H.264 is Hi10P); and Dolby Vision
  configuration records (`dvcC`/`dvvC`/`dvwC`: profile, `el_present_flag`,
  `bl_signal_compatibility_id`). Compatibility 1 (8.1) or 6 (profile 7 UHD-BD) means an HDR10
  base layer. `BlockAddIDType` 4 counts as HDR10+ only over PQ.
- `hdr_evidence`, `tracks_complete` and `stereo_3d` record what the probe could actually verify,
  so missing evidence is never stored as a verified negative.

### 2.3 MP4 rules

Top-level boxes are walked by size, and a `moov` after `mdat` costs one hop. A `moov` up to
512 KiB is fetched in one window; larger ones fall back to 32 KiB per `trak`. Inside: `mvhd`,
`tkhd`, `mdhd`, `hdlr`, and `stsd` entries with `avcC`/`hvcC`/`av1C`/`dvcC`/`dvvC`/`colr`. A skipped
`trak` leaves `tracks_complete` false.

### 2.4 Probe policy

- **No speculative debrid work.** Real-Debrid, AllDebrid and TorBox resolves change the
  account (they add torrents), and `/streams/resolve` runs without play intent (the TV's resume
  prompt, next-episode prefetch, MCP). So probes only read URLs the TV is already playing:
  `/streams/play` resolves the stream, and the brain then probes it in the background.
- Probes run only when the requesting TV shares the brain's LAN. A debrid then sees one public
  IP, never the brain at home and a remote TV at once. Only private LAN addresses count:
  loopback never does (a TV is never on the brain's own host, so a loopback peer is a local
  proxy), and neither does a request carrying proxy headers (`Forwarded`, `X-Forwarded-For`,
  `X-Real-IP`, Tailscale identity).
- Budget: 2.5 s per probe including queueing, at most 6 windows including the OpenSubtitles
  tail, 4 MiB per targeted window, 8 MiB buffered, 4 probes in flight.
- The Range client uses the same public-IP-only resolver and per-hop redirect validation as
  artwork, requires `https` on port 443, and asks for identity encoding. A `206` must match the
  requested offset; a `200` is accepted only as an offset-zero prefix (no jumps, no hash). The
  total size and `ETag`/`Last-Modified` must agree across windows.
- When the server honours `Range` and the file is at least 128 KiB, the last 64 KiB are fetched
  alongside the parser's hops to compute `os_file_hash`.
- Facts are immutable per file, so they never expire. A probe error never reaches the viewer.
- **The one read outside preflight: Cue-Clock.** Preflight only learns *whether* a Matroska
  file has Cues. Reading them happens later, lazily, the first time Android fetches a leased
  `?sync=` subtitle (`docs/SUBTITLES.md`), never during a probe. It reuses the prober's client,
  resolver, `206`/validator checks and the 4-probe semaphore, with its own 2.5 s budget
  (queueing included) and the same 6-window, 8 MiB limits. It reads a 64 KiB head, then
  only the `Cues` element: exactly its 12-byte ID-and-size header, then exactly the rest of
  the element, never a padded window. The element's position must sit inside the segment and
  the file, its ID and size must be read before its payload is fetched, and it must fit 4 MiB,
  so an oversized index is refused before a byte of it is downloaded. Its requests send no
  `Referer` and bypass any system proxy, like probes. The result is cached in memory per
  `(info_hash, file key, stream)`, the stream being a SHA-256 of the URL the play resolved, so
  a source switch never reuses another file's index (16 entries, single-flight; failures are
  retried after 5 minutes, timeouts are not cached; an in-flight read with waiters is never
  evicted, one every waiter abandoned is removed at once, and a read cut short because its
  lease's I/O window closed is not cached). The 2.5 s budget is one deadline shared with the alignment that follows. It
  reaches upstream only for the direct LAN peer whose stream the brain remembers and to whom
  the lease was issued, under the same rule as probes.

### 2.5 File keys

`release_facts` and `release_outcome` are keyed `(info_hash, file_idx)` with a canonical,
non-null key:

| Key | Meaning |
| :--- | :--- |
| `>= 0` | The torrent file index |
| `-1` | A movie's whole torrent |
| `-(1,000,000,000 + season * 65,536 + episode)` | An episode of a season pack (distinct for every `u16` pair) |

A debrid may serve a different file than the index asked for when an episode match wins. So a
series index keys facts only when the served filename matches the candidate's; otherwise the
facts go to the episode key, and ranking reads both keys (the episode key first, since an
episode match beats a stale index). A movie's index
stands unless the names disagree, in which case nothing is stored. A probe that stopped at its
budget stores partial facts, which may be probed again after an hour; a retry merges into the
earlier row and never erases what a fuller probe verified (two partial track inventories combine
by track id; a complete one supersedes them). Facts are settled for good only when
the track inventory, the Cues lookup (Matroska only) and (for files of 128 KiB or more) the
OpenSubtitles tail all completed.

## 3. Goose v2

### 3.1 Inputs

| Input | Source |
| :--- | :--- |
| `KernelRelease` | The Goose filename/label parser, which now also reads bit depth (`10bit`, `Hi10P`), revisions (`01v2`, `v3`), and anime/source tags (`Dual Audio`, `Multi-Subs`, `RAW`, `Hardsub`, `Mini`, `Upscale`, `BD`, `HDTV`, `FLAC`, `Opus`) |
| `ContainerTruth` | `release_facts` reduced in Rust: resolution tier from both pixel dimensions, and audio/subtitle evidence from eligible tracks only (the viewer's or the original language, or undetermined; never commentary) |
| `DeviceCaps` | `DeviceProfile`, plus `has_hi10p_hw` and `supports_ordered_chapters` (both default false) |
| `RoomPrefs` | Domain, audio mode (Original/Sub/Dub/DualPreferred), runtime and whether it is trusted |
| `CandidateSignals` | Cache state, identity tier, language/track fit, curation, pin lineage, legacy container, size trust, outcome on this device model, container truth |

Truth merges field by field. A Dolby Vision configuration record is definitive about the base
layer; its EL flag cannot tell MEL from FEL, so a name that says MEL or FEL keeps that
classification. PQ or HLG seen in the stream without such a record plays as HDR10 or HLG whatever
the name says, because Media3 signals Dolby Vision only from the record; the name may still add
HDR10+. Verified SDR colour plays as SDR. A stream with no colour evidence never overrides the
name. Audio facts come from the language the TV will choose, for every kind (`SettingsConfig.kt`:
a chosen language then English, or the original language for "Original"; then the untagged or
default track). Within a codec the TV takes the default track, then the most channels
(`TrackCatalog.bestQuality`); across codecs it uses its per-output MIME order and breaks ties
between equally ranked codecs the same way. The kernel receives each codec's chosen-track channel
count and default flag, so the picked track is scored and reported on its own channels.

### 3.2 Veto bitmask

A non-zero veto never auto-plays, sorts below every feasible print, and carries the score
`i32::MIN`, the value the TV's automatic fallback already skips. Viewers can still choose a
vetoed print in the Source Picker.

| Bit | Name | Fires when |
| :--- | :--- | :--- |
| 0 | `VETO_CODEC_UNSUPPORTED` | HEVC or AV1 without device support |
| 1 | `VETO_HI10P_NO_HW_DECODE` | AVC at 10 bits or more (explicit `Hi10P`, AVC plus `10bit`, or `avcC`) without `has_hi10p_hw` |
| 2 | `VETO_DV_EL_UNSUPPORTED` | Explicit profile 7/FEL, or a verified EL, with no HDR10 base on a DV display without FEL support; DV without an HDR10 base on a non-DV display. An inferred profile 7 (a DV remux with no profile tag) is demoted, not vetoed. MEL plays as single-layer DV |
| 3 | `VETO_OVER_LINK` | Bitrate above `max_bitrate_mbps * 1.15`, only when both the size (one file: a movie, or an episode with an explicit index and a single-episode name; never a pack) and the runtime (metadata, never a fallback) are trusted |
| 4 | `VETO_CAM` | CAM, TS, telesync, screener |
| 5 | `VETO_3D_SBS` | Stereoscopic release tags (with the Phase 0 `SBS` broadcaster guard) or Matroska `StereoMode` |
| 6 | `VETO_LEGACY_CONTAINER` | AVI, XviD, DivX |
| 7 | `VETO_NOT_SEEKABLE` | Verified Matroska with no `Cues` |
| 8 | `VETO_ORDERED_CHAPTERS` | Verified ordered chapters on a device without support |
| 9 | `VETO_IDENTITY_AMBIGUOUS` | A single `SxxEyy` marker naming another episode (series only; anime numbering disagrees with TMDb too often) |
| 10 | `VETO_NO_TARGET_SUB_OR_AUDIO` | Anime only: a `RAW` print, or a complete verified track list with neither a dialogue subtitle nor a dub for the room's audio mode. An undetermined-language track (Matroska's schema default is English) keeps the list incomplete |
| 11 | `VETO_OUTCOME_FAILED` | Two decoder failures since the last successful play on this device model |
| 12 | `VETO_OVER_RESOLUTION` | Resolution tier above the device's `max_height` |

### 3.3 Lexicographic key

The key has 35 bits, packed from bit 34 down:

```text
bit  34      cached
bit  33      identity_exact
bit  32      pin_lineage_match
bits 31..30  lang_and_track_fit   0 foreign-only, 2 neutral, 3 verified track
bits 29..12  domain block (18 bits)
bits 11..8   outcome_bonus        8 neutral
bit   7      seekable_verified
bits  6..0   seeders (capped at 127)

Movie/TV block, MSB first:
  curation(2) height(3) hdr_fit(3) audio_fit(3) source(3) bitrate_fit(4)
Anime block, MSB first (16 bits, then 2 zero bits):
  curation(2) anti_upscale(2) source(3) res(2) sub_dub_fit(3) audio_fit(2) revision(2)
```

**Resolution comes before dynamic range** (unanimous triad ruling, a change from the governance
draft). With HDR first, a 720p Dolby Vision print outranks a 2160p HDR10 remux. Because
`hdr_fit` is device-aware, ordering it second only settles ties between prints of the same
resolution.

Field scales (higher is better):

- `height`: 2160 = 5, 1080 = 4, 720 = 3, 576/480 = 2, unknown = 1.
- `hdr_fit` on an HDR display: native DV 7, HDR10+ 6, HDR10 (or DV with an HDR10 base on a
  non-DV display) 5, DV EL with an HDR10 base on a non-FEL DV display 4, HLG or an inferred
  profile 7 3, SDR 2, PQ on a DV-only display 1. On an SDR display: SDR 3, HLG 2, PQ 1, DV
  vetoed.
- `audio_fit` scores the track the TV will actually play: its preferred MIME order for the
  output (`DeviceProfiles.kt`: optical AC-3 > DTS > PCM > AAC > E-AC-3; eARC TrueHD > DTS-HD >
  E-AC-3 > AC-3 > DTS; stereo PCM > AAC > AC-3), then unlisted codecs by channel count
  (`TrackCatalog.kt`). Movie/TV, optical: AC-3/DTS/PCM 7, a stereo AAC/FLAC/Opus pick 6,
  E-AC-3 5, unknown 4, multichannel lossy or FLAC 3, TrueHD/DTS-HD 1. eARC: TrueHD/DTS-HD or
  PCM/FLAC with surround channels 7, E-AC-3 6, AC-3/DTS or lossless stereo 5, lossy surround 4,
  unknown 3, lossy stereo 2. Stereo output: a stereo friendly pick 7, unknown channels 5,
  unknown 4, surround or heavy 1.
- `source` (Movie/TV): Remux 5, BluRay encode or WEB-DL 4, WEBRip 3, unknown 2, HDTV 1.
- `bitrate_fit` as a share of the link budget: up to 60% rises from 7 to 15, 60-85% holds at 15,
  85-100% falls to 10, 100-115% scores 2, above that 1 (vetoed when trusted); unknown 6.
- Anime. `anti_upscale`: native 3, unverified 2160p web 2, tagged upscale 1. `source`: BD 5,
  web 4, generic 3, mini encode 2, TV 1, hardsub 0. `res`: 1080p and 2160p 3, 720p 2, unknown
  1, 480p 0. `sub_dub_fit` per audio mode (Sub: ASS dialogue with Signs & Songs 7 down to raw 0;
  Dub: verified dub with Signs & Songs 7; Dual: dual audio with subtitles 7). `audio_fit` by
  output: on optical, AC-3/DTS/PCM and FLAC/Opus/AAC 2.0 (clean LPCM) 3, E-AC-3 2, unknown 1,
  heavy multichannel 0. `revision`: v2 1, v3 2, v4+ 3.
- `outcome_bonus`: 8 plus up to 4 clean plays, minus 4 after one decoder failure, minus 2 for
  heavy frame drops. Network failures are stored but never judge a release.

The Optical Remux Paradox is solved by facts. A remux whose `release_facts` list TrueHD 7.1 and
AC-3 5.1 in an eligible language (not commentary) has the AC-3 bit in `audio_codec_mask`, so it
scores optical native, and its provenance names AC-3 5.1, the track the TV will play.

### 3.4 Provenance word

```text
bit  0      verified (container facts applied)
bits 1..3   resolution class      bits 4..6   HDR class        bits 7..9   DV profile class
bits 10..11 DV base layer         bits 12..15 audio codec      bits 16..17 channels
bits 18..20 source class          bits 21..22 curation         bits 23..24 optical badge
bit  25     10-bit                bit  26     cached           bit  27     proven on this device
bit  28     dual audio            bit  29     Signs & Songs    bits 30..31 domain
```

`velvet_ranker::Why` decodes it. `Why::line_for` renders the source-picker line for one TV and
`Why::line` a display-agnostic version for diagnostics; the copy follows the UI/UX triad ruling
in section 7.

### 3.5 Compatibility

- `parse_release`, `score_candidate`, `rank_candidates` and `rank_candidates_for_duration` keep
  the legacy kernel and its exact scores, and all legacy tests pass unchanged.
- `rank_candidates_v2` orders by feasibility, then key, keeping input order on ties. Feasible
  prints get `score = 1 + (key >> 5)` (positive, following the list order); vetoed prints get
  `i32::MIN`. The brain's `auto_play = cached && score > 0` rule and the TV fallback filter keep
  working with no client change.
- `StreamCandidate` gains optional `veto`, `why` and `provenance` fields, `DeviceProfile` gains
  `has_hi10p_hw` and `supports_ordered_chapters`, and `SubtitleSearchRequest` gains `info_hash` and
  `file_idx`. All are skipped when empty, so the wire contract round-trips unchanged.

## 4. Debrid budget pool and cache oracle

### 4.1 `DebridBudgetPool`

The pool has 6 permits (2 reserved for interactive work) and one token bucket per provider
(4 tokens/s, burst 12, 4 reserved for interactive work). A cache check costs 1 token per
provider and a resolve costs 3. Permits and tokens are granted together under one lock, so
nobody holds a permit while waiting for tokens.

- A background request is never granted while an interactive request waits, and never takes
  reserved permits or tokens. Waiters in the same class are served in arrival order, except that
  a waiter stuck on its own provider's tokens or cooldown never holds back a waiter for other
  providers. Each provider's cache check runs under its own budget in batches of 160 hashes
  (1 token per 40 hashes, so about one token per upstream request); a resolve costs 5. A
  failure that names a rate limit pauses only the provider that returned it, for 30 s. A play
  without a pinned provider tries providers in load order, each under its own budget (waiting at
  most 3 s), so a cooling provider is skipped instead of holding the play.
- Every acquisition has a deadline. A dropped waiter leaves the queue at once, and a dropped
  permit wakes the next waiter.
- `penalize(provider, retry_after)` pauses one provider (HTTP 429) without slowing the others.

### 4.2 `debrid_cache_state`

Definitive per-provider answers are stored with a TTL: `ready` 6 h, `unavailable` 30 min. The
current plugin interface answers with booleans, and plugins fold rate limits, timeouts and
disabled endpoints into `false` (even for one chunk inside a batch), so only positives are stored
today; `unavailable` rows are honoured when present, ready for typed answers in WIT v2. A provider
error is never stored. Fresh rows answer first. A fresh `ready` row marks
the hash cached via that provider (load order wins). A hash every configured provider recently
called unavailable is known uncached. Only the remaining hashes reach the plugins. A successful
play refreshes `ready`. Inside the resolve flight, each provider's own answer updates its own cache truth: a success
refreshes `ready`, and a definitive "torrent is not cached" (the plugins' exact wording) writes an
`unknown` marker observed at the play's start. Writes are newest-wins and `unknown` wins ties, so the marker replaces an older
`ready` row and also rejects a slower check's positive observed at or before it, while a newer
observation survives. The next resolve then asks that provider live. Budget waits, rate limits,
timeouts, server errors and packs with no matching episode leave cache truth alone.

### 4.3 Shared play resolves

`/streams/play` resolves through a single-flight memo keyed by `(debrid, hash, file_idx, season,
episode)`. Each flight runs on its own task, which publishes its result (or drops its slot) as
soon as it finishes, so a play whose caller disconnects still completes, releases its debrid
permit, and never leaves a stale link for a much later caller. A double press or an automatic retry joins the resolve already
running, or reuses its result for 2 minutes. Errors are never memoized, and a credential change
clears the memo.

## 5. Closed loop

`/streams/play` returns a `playback_id` when it knows the playing TV (a device-bound TV bearer, or
`device_id` in the request) and the file's key. `POST /api/v1/playback/outcome` takes
`{playback_id, result: ok | decoder_error | network_error, ttff_ms?, drops_per_min?,
error_code?}`. Each attempt records at most one outcome, so retries never double-count, and a report the
database could not store can be retried. Clients without an attempt id may report `ok` or
`network_error` with `info_hash`, `file_idx`, `media_id`, season, episode and a registered
`device_id`; a `decoder_error`, which can veto a release, needs the attempt id. Frame drops count
only on clean plays. The device model always comes from the registered profile. Rows feed
`outcome_bonus` and `VETO_OUTCOME_FAILED`. `decoder_fails` is a streak that a successful play
resets, so a firmware or player fix can clear a veto.

The TV client does not report outcomes yet. Wiring Media3 first-frame and error callbacks to this
endpoint is the follow-up that closes the loop end to end.

## 6. Subtitles

When `release_facts` hold an `os_file_hash` for the playing file (found by `info_hash`/`file_idx`
on the request, or by the filename `/streams/play` served), the OpenSubtitles query becomes
`/videoHash=<hash>&videoSize=<bytes>[&filename=<name>].json`. If that returns nothing, the search
falls back to the filename-scoped query and then to the bare query. Hash matches (`m == "h"`)
gain less than one language step, so they lead within a language. A subtitle whose `fpsMilli`
differs from the stream's frame rate by more than 0.1% is demoted, because it would drift.
`fpsMilli` 0 means unknown. The search cache key includes the hash and size.

Search results carry `hash_match: true` when OpenSubtitles matched the hash. Hash-matched and
forced subtitles are never offered a Cue-Clock `sync_id`; everything else may be, when the
playing file is a Matroska file with Cues (`docs/SUBTITLES.md`).

## 7. Provenance line (UI/UX triad)

Reviewed by Claude Fable 5.2, Claude Opus 5.5 and Gemini 4 Neon against `docs/BRAND-LANGUAGE.md`
(all approved with changes; each point below carries at least two of the three):

```text
[dynamic range] · [audio + channels] · [Dual audio] · [Community pick | source]
```

- The line replaces the source row's middle spec line. The row's serif anchor already shows
  resolution, so the line never repeats it.
- Dynamic range is what this display will show: `DV`, `DV 7` or `DV 7 FEL` (no 8.x or 5 digits;
  they never change a choice), `HDR10+`, `HDR10`, `HLG`. A DV print with an HDR10 base reads
  `HDR10` on a display without Dolby Vision, and a FEL print reads `HDR10` on a display without
  FEL. SDR is silent. A vetoed print keeps the label that explains its veto.
- Audio names the track Velvet selects for the room's output, with the names printed on the
  viewer's own equipment: `DD`, `DD+`, `TrueHD`, `DTS`, `DTS-HD`, `FLAC`, `AAC`, `Opus`, `PCM`, and
  `2.0`/`5.1`/`7.1`. The optical badge beside it says what reaches the soundbar, so `DD+ 5.1` next
  to "Optical downmix" is consistent.
- `Dual audio` for anime. `Community pick` for a SeaDex best release (the judgment belongs to the
  community, not Velvet). A SeaDex alternate shows its source. Sources: `Remux`, `WEB-DL`,
  `WEBRip`, `Blu-ray`, `HDTV`.
- No word for container-checked facts ("Verified" over-claims and reads as a seal). The client
  styles checked lines from `why & 1`; details views can say "Read from the file".
- Single-spaced middle dots, at most four tokens.

Examples: `DV · DD 5.1 · WEB-DL`, `HDR10 · DD 5.1 · Remux` (a TrueHD remux on an optical TV),
`DV 7 FEL · TrueHD 7.1 · Remux` (eARC, FEL display), `FLAC 2.0 · Dual audio · Community pick`,
`AAC 2.0 · WEB-DL`.

Client follow-ups the reviewers raised: render `provenance` in `sourceRow` in place of the
current spec line; stop showing "Audio unverified" on non-optical outputs (the kernel only sets
an optical badge for optical rooms); stop printing "SD" for an unknown height; and give vetoed
rows a plain-words reason.

### 7.1 The Print

A second, fuller line that describes the release itself rather than this display. It appears
in the Source Picker after a 700 ms dwell on a row, in the paused OSD badge and on House
Lights. Goose computes it as `StreamCandidate.print` (`Why::print` in `velvet-ranker/src/v2.rs`):

```text
[resolution] · [dynamic range] · [audio + channels] · [bitrate] · [source | Community pick]
```

- Facts read from the container carry their full names: `Dolby Vision P8`, `P7 FEL`, and the
  measured bitrate (the container's own size over its own duration, durations of 60 s or more,
  at least 100 kbps; `62 Mbps`, or one decimal under 10, rounded half-up). Release-name facts
  stay generic (`Dolby Vision`, `HDR10`, `10-bit`) and never claim a bitrate. The size and
  duration come from the served file's own release facts, never from a pack's listed size.
- Verified means read. A verified Print takes its resolution, dynamic range and bit depth from
  the container's own facts (`PrintEvidence`), never from the ranker's merged word, which
  carries release-name hints. HDR10 stays HDR10 even when the name says `HDR10+`; a Dolby
  Vision profile is the measured one, and FEL / MEL (not in the container) are never claimed;
  `10-bit` appears only for a bit depth the container reported. A field the container did not
  read is left out, so `4K · Dolby Vision P8` never mixes a measured profile with a guessed
  resolution. On House Lights a verified Print is set in Stone and a release-name one in
  Pewter.
- At most five tokens, plain Latin and the middle dot, so the TV's atlas always has the glyphs.
- The client prefixes `Read from the file` when `why & 1`, else `From the release name`.

Example: `4K · Dolby Vision P8 · TrueHD 7.1 · 62 Mbps · Remux`.

## 8. Performance

Measured on the XPS 14 against the `5dffadd` baseline, release builds, ranker tests run alone
(`--test-threads=1`). The machine is shared, so every run is listed rather than one figure.

| Benchmark (500 candidates) | `5dffadd` | This branch |
| :--- | :--- | :--- |
| `ranks_500_candidates_under_five_milliseconds`, legacy kernel, one cold call (5 paired runs, quiet) | 395, 403, 405, 510, 715 µs (median 405) | 500, 500, 572, 770, 1,041 µs (median 572) |
| Same, final revision, loaded box (load avg 11-14) | 361, 601, 601, 633, 724 µs (median 601) | 685, 701, 735, 800, 810 µs (median 735) |
| Legacy kernel, warm median of 41 calls (3 runs) | 309, 312, 462 µs | 346, 353, 530 µs |
| Goose v2 `rank_candidates_v2` with provenance, median of 7 calls (5 runs, final revision) | n/a | 288, 315, 520, 523, 543 µs |
| Goose v2 in the `--perf` gate (workspace run, final revision) | n/a | 304 µs median |

Goose v2 is the brain's ranking path and stays under the 1 ms target in every run (the hard gate
is 5 ms). The legacy kernel's score is unchanged; its 15-25% cost increase comes from the parser
reading bit depth, revisions and anime tags, which second-byte dispatch keeps small. The
`releases` queries take 1.0-1.6 ms per 500-key batch. The addon heap gate is unchanged (8.0 MiB
peak, 0.00 MiB retained), and the Android engine libraries are byte-identical (armv7 2,579,868 B,
arm64 2,544,304 B).

## 9. What review changed

| Proposal | Ruling |
| :--- | :--- |
| HDR before resolution in the key | Resolution first (unanimous) |
| Negative scores for vetoed prints | `i32::MIN` for every veto, because the TV's fallback only skips that value (Sol, Neon) |
| Legacy post-rank penalties after v2 | Identity, language and legacy-container evidence become pre-rank signals; nothing re-sorts (Sol, Neon) |
| Prewarm the auto-play pick's debrid resolve | Dropped: account side effects, speculative resolves, multi-IP risk. Probes follow real plays only (Sol, Neon) |
| `(hash, -1)` for season packs | Canonical per-episode keys; facts follow the file actually served (Sol, Neon) |
| `unavailable` for every negative | Only definitive negatives (a batch with at least one positive); errors never stored (Sol, Neon) |
| Operation-only budget | Per-provider buckets, atomic permit and token grants, deadlines, cancellation safety, penalties (Sol, Neon) |
| Veto inferred profile 7 | Demote; veto only explicit or verified EL without an HDR10 base (Sol, Neon) |
| Decoder failures as a lifetime count | A streak reset by success, one report per playback attempt (Sol, Neon) |
| Missing Matroska language = English | Undetermined (Neon) |
| `A_DTS` always lossy | DTS-HD from the track name or channel count (Neon) |
| A name's DV over a checked PQ stream with no DV record | Plays and reports as HDR10 (Fable, UI/UX review) |
| Widest-track channels on the reported codec | Each codec carries its own track's channels; lossless surround needs lossless channels (Fable) |
| Unknown DV profiles as profile 8 | No profile code (Fable) |
| Shared resolve futures driven only by callers | Owned flight tasks, so cancelled plays never strand permits (Sol, final review) |
| Negatives from boolean cache answers | Positives only until typed answers (Sol, final review) |
| Read-then-delete cache invalidation | One guarded delete; budget waits and rate limits never invalidate (Sol, final review) |
| Requested index as the facts key for packs | Index only when the served filename confirms it; ranking reads index and episode keys (Sol, final review) |
| Audio pooled across languages | The TV's language choice first, then codec (Sol, final review) |
| Malformed SeekHead entries counted as complete | Any capped, malformed or unusable entry keeps cues unknown (Sol, final review) |
| Outcome claims consumed before the write | Released on failure; decoder reports need an attempt id (Sol, final review) |
| Socket peer trusted behind a proxy | Forwarded requests never count as local (Sol, final review) |
| Undetermined subtitle/dub languages as verified absence | Keep the track list incomplete, so no raw-anime veto (Neon, final review) |
| Pack filenames as single-file size proof | Series sizes need an explicit index and a single-episode name (Neon, final review) |
| Stereo pick by codec preference across tracks | Only codecs that have a stereo track can be the stereo pick (Neon, final review) |
| Release-name foreign guess over verified tracks | Verified target tracks win (Neon, final review) |
| Hex-only hashes in the brain | The plugin host's validator, base32 included (Neon, final review) |
| DTS Express as DTS-HD; `BitsPerChannel` over the bitstream | Lossy DTS; the bitstream's bit depth wins (Neon, final review) |
| Expired cache rows kept forever | Pruned at most hourly on cache checks (Neon, final review) |
| Memo slots left in flight after an abandoned play | The owned task publishes or drops its own slot (Sol, re-check) |
| One budget acquisition across all providers per cache check | Per-provider, 160-hash batches; only the 429ing provider cools down (Sol, re-check) |
| Deleting `ready` on failure | A newest-wins `unknown` marker at the play's start (Sol, re-check) |
| Index key before episode key for packs | Episode key first (Sol, re-check) |
| Audio fit from the best codec present | The TV's MIME order per output picks the track that is scored and reported (Sol, re-check) |
| A FEL name over a verified P7 without an EL | The verified absence wins (Sol, re-check) |
| MP4 child headers read past `moov`; settled rows missing Cues or hash; a skipped nested SeekHead | Bounded to the parent; retried after an hour; Cues stay unknown (Sol, re-check) |
| Loopback peers as LAN | Never: a loopback peer is a local proxy (Sol, re-check) |
| Waiters blocked through a chain of shared providers | Blocked providers accumulate along the queue (Neon, re-check) |
| Subtitle hints from the index key only | Episode key, index, then a filename of the same torrent (Neon and Sol, re-check) |
| One budget acquisition for every provider on an unpinned play | Providers tried in order, each under its own budget (Sol, sign-off) |
| Invalidation from the joined error string | Per provider, only on its own "not cached"; `unknown` wins ties (Sol, sign-off) |
| Fit from the widest lossless track | Per-codec channels in the kernel; the TV's language order (Sol, sign-off) |
| Retries replacing rows; MP4 retried for Cues; a second nested SeekHead target | Merged rows; Cues required for Matroska only; the index stays incomplete (Sol, sign-off) |
| Cache truth classified from the joined error text | Per provider inside the flight, on the plugins' exact "torrent is not cached" (Sol, final sign-off) |
| Anime playback language by audio mode | The TV's language order for every kind; dub availability separate (Sol, final sign-off) |
| Most channels per codec | The default track first, then the most channels, as the TV picks (Sol, final sign-off) |
| Two partial probes replacing each other's tracks | Partial inventories combine by track id (Sol, final sign-off) |
| A "not cached" substring anywhere in an error | Only a guest reason that starts with the miss wording (Sol, closing sign-off) |
| A fixed order for codecs the TV ranks equally | The TV's tie-break: default track, then channels (Sol, closing sign-off) |
| A sparser retry overwriting a track's flags | Same-id entries merge field by field (Sol, closing sign-off) |
| Outcome writes tied to the request | An owned write task (Sol, re-check) |
