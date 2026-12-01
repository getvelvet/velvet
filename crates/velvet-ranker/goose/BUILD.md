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

The parser prefers filename metadata for resolution, codec, audio, and source
when available. It combines HDR layer tags across the label and filename and
keeps any CAM-family source warning. The protocol's `is_webdl` flag represents
both WEB-DL and WEBRip. Ordinary BluRay releases have all three source flags
clear.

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
