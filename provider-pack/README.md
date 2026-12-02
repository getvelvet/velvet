```text
VELVET
+-- provider pack
```

# Velvet Provider Pack

[![License MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

Give Velvet Brain stream sources and debrid playback. The core Brain ships TMDb, Trakt, and AniList. Install this pack alongside them, then connect the debrid account you use in Velvet's setup sheet.

| Plugins | What they do |
| --- | --- |
| Torrentio, Comet, Torz | Find streams for movies and TV |
| SeaDex, Nyaa | Find anime releases by catalog ID or episode |
| Real-Debrid, Premiumize, TorBox | Check cache availability and resolve a file for playback |

## Build and package

Install `moon`, `wit-bindgen` with MoonBit support, and `wasm-tools`. From this directory, run:

```sh
./build.sh
./package.sh
```

The build writes eight shipping components to `dist/` and the two frozen v1 test components to `dist/v1/`. Use `./build.sh --prod-only` to build just the shipping components. The builder checks size budgets and reuses a build when the SHA-256 fingerprint of its sources and toolchain matches. In a Velvet checkout it uses the parent project's WIT and shared MoonBit helpers. A standalone checkout ships its own copies under `wit/` and `common/`.

The package command produces `dist/velvet-provider-pack.tar.gz` and `dist/SHA256SUMS.txt`. The checksum file covers the eight components and the archive.

## Install in Velvet Brain

Run this on the Brain host with the same config and user as the service:

```sh
velvet-brain plugin install dist/velvet-provider-pack.tar.gz
```

Add `--config PATH` if the service uses a different config file. You can pass a public HTTPS URL in place of the path. For an archive you received separately, pass its trusted SHA-256 digest as `--sha256 HEX`.

Velvet validates the components, installs them in `brain.plugins_dir`, and reloads a running local Brain when its admin token is available. Use `velvet-brain plugin list --json` to see what's on disk and what the Brain has loaded. To remove one component, run `velvet-brain plugin remove <id>`. Provider credentials are managed separately in Velvet's setup sheet.
