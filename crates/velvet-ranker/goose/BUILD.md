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
