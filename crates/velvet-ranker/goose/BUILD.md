# Goose ranker kernel

Cargo builds the checked-in C with the platform C compiler through `cc`.
To regenerate it after editing `ranker.goose`, run this from the crate directory.

```sh
GOOSE=/path/to/goose bash goose/regenerate.sh
```

The checked-in C was emitted by Goose 96bc6e2 (runtime ce832afee04f).
The script retains the generated functions and strips the compiler's default
runtime startup and export wrappers. The kernel uses immutable byte slices
and fixed-size values. It performs no allocation and has no mutable shared
state. `kernel.c` adapts the generated functions to the Rust ABI. The
Rust wrapper converts the returned codes to the protocol's owned strings.

The parser uses years, scene episode markers, explicit raster tags, and
compound source names to separate the title from release metadata. A bracketed
technical block can put its tags before its source or raster. Compact labels
without an anchor can still supply tags. Bare `REMUX` can be a title word:
when there is a suffix boundary, it counts within that suffix or immediately
before its raster, not as an anchor on its own. Compound `BDRemux` can anchor
the suffix. Distinctive CAM markers and short CAM markers immediately before
a raster can also identify yearless releases. When a year or episode anchors
the suffix, CAM markers before that anchor are treated as title words. A
terminal `.ts` is a container extension in either input, not a scene `TS`
tag, even with trailing ASCII whitespace. Filenames are scanned from the
last path separator. Bare `SBS` is ambiguous on a WEB release, so it waits
for source evidence rather than depending on tag order. Explicit 3D
tags such as `Half-SBS` still count on WEB releases. Bit-depth tags such as
`10-bit`, `12bit`, and `Hi10P` count within the metadata suffix or directly
before its raster, not as words in the title.

The suffix probe and the parser share the ASCII byte classifier and word
walker. The walker folds up to eight bytes into a lowercase key, records
whether the word contains a digit, and classifies its first delimiter. The
probe skips inert title words and saves at most two scalar keys with packed
byte start/end offsets and digit flags. The parser replays those keys before
entering the suffix loop. If a third key or an out-of-range offset is needed,
it walks the prefix again from byte zero up to the discovered boundary.
The suffix loop needs neither replay state nor per-word title/CAM boundary
checks.

The probe and reducer use the same 512-slot multiplicative `TAG_KEYS` hash
for short tag and trigger words. The reducer reads the action from
`TAG_ACTIONS` only after the full key matches. A short digit-free miss is
inert. Digit-bearing misses can carry attached channels, rasters, or
revisions; a reserved zero key selects the long-alias checks. Literal
lookahead compares packed, case-folded chunks. A single input goes straight
to normalization without a merge.

The parser prefers filename metadata for codec, audio, and source. For
resolution, an explicit raster (`1080p`, `1080i`, `BD1080p`, etc.) wins over
pixel dimensions, which win over weak hints such as `UHD`, `4K`, and bare
numbers. At the same level, the filename basename wins over the label. The
Rust dimension fallback uses the width tier for scope crops like `1920x800`
and `2560x1072`. The 1440p tier can come from an explicit raster or dimensions.

Scene `WEB` is WEB-DL and `BD`, BDRip and BRRip are BluRay encodes. The
protocol's `is_webdl` flag represents both WEB-DL and WEBRip. Ordinary BluRay
releases have all three source flags clear. A CAM-family warning in either
input survives the merge. HDR layer tags also merge across inputs: bare `HDR`
means HDR10, and `HDR10P` is an alias for HDR10+. `AVC1` is AVC; H.26x and
x.26x accept common release separators. `DDPA` and `DD+` are E-AC-3, including
when the channel count is attached (e.g. `DD+8CH`). `2CH`, `6CH`, and `8CH`
map to `2.0`, `5.1`, and `7.1`; those decimal counts may also end in `ch`.
A standalone count is used only when the selected audio tag has no count.
DTS-HD's `MA` and `HRA` and a Dolby track's `Atmos` qualifier can sit before
the channel count. That count stays with its codec, even when other audio
is listed.

PROPER and REPACK indicate revision 2. An attached scene episode revision
(`SxxExxvN`) needs an independent technical or track marker; a resolution
alone is not enough. A `-Raws` group is RAW evidence, except for known subbed
groups or when explicit subtitle evidence appears in either input.

Dolby Vision profile and enhancement-layer tags are evidence from release
names. A DV remux without an explicit profile or a Hybrid tag in the release
metadata is treated as likely Profile 7. A generic Hybrid tag is less specific
than a profile or enhancement-layer tag. Advertised HDR10 or HDR10+ gives
Profile 7 and FEL releases partial credit on devices with DV but without FEL
support. Without usable HDR10 fallback, these releases receive the
incompatible-video penalty.
Clients that can decode and composite FEL can advertise `supports_dv_fel`
alongside `supports_dolby_vision` for full DV credit.

## Goose v2

`velvet_score_v2` returns `{ veto: u32, key: u64, why: u32 }` for one release. It takes the parsed
release, optional container truth (`release_facts` reduced in Rust), device capabilities, room
preferences, and per-candidate signals (cache, identity, language fit, curation, outcomes). The
parser also reads bit depth, episode revisions and anime release tags into `Release.bit_depth`,
`Release.revision` and `Release.tags`; the legacy score ignores them, so `velvet_score` is
unchanged. `kernel.c` mirrors every v2 struct with naturally aligned C types and static size
assertions, and `src/v2.rs` asserts the same layouts on the Rust side. Veto bits, key layout and
provenance bits are documented in [`docs/BYTE-TRUTH.md`](../../../docs/BYTE-TRUTH.md).
Unverified releases take the `velvet_score_v2_name` fast path through
`velvet_kernel_score_v2_name`; Rust does not build or pass empty container
truth. Sparse HDR tables pack fit and provenance, with a separate DV lookup
for profile, fallback layer, and veto. A bounded audio table uses the named
codec, channel class, compatibility/Opus markers and device output to return
fit, provenance and the optical badge together. The verified scorer instead
picks the playback track once and reuses it for those three decisions; when
verified track facts are absent, it uses the same named-audio table.

The name-only path packs the score and provenance before link evaluation.
For ordinary movie/TV link budgets below 60%, it compares bytes directly to
exact integer-percent cuts, with no division on that path. The 60%-and-up
and byte-scale overflow paths share the outlined `bitrate_fit` tree with the
verified scorer. They compare `floor(size_bytes / 1250)` against integer
block thresholds, which is exact and avoids overflow at maximum duration and
link capacity. Anime has no relative link fit; it only checks the trusted
116% veto. That veto requires both trusted size and trusted duration.

Ranking prepares the room once, applies verified codes before allocating
protocol strings, and consumes the stable permutation in place.

Movie/TV height fit gives 1440p a distinct tier (5), between 1080p (4) and
2160p (6). Anime groups 1440p with 1080p and 2160p. The height veto uses the
actual tier, and 1440p uses the previously unused provenance class 6 without
renumbering existing classes. Verified container tiers still override names.
