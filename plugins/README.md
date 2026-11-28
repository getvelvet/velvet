# Velvet provider plugins (MoonBit → Wasm Components)

Every catalog, scraper, and debrid provider is a WebAssembly Component that targets
[`wit/velvet-provider.wit`](../wit/velvet-provider.wit). They're written in MoonBit
and loaded by `crates/velvet-plugins` (Wasmtime 51, Component Model).

| Plugin | World | What it does |
| --- | --- | --- |
| `tmdb` | `catalog-plugin` | Trending and popular movies, TV, and anime; search; artwork; and `details:<movie\|tv>:<id>` enrichment (IMDb id, runtime, certification, clearlogo, trailer key) |
| `trakt` | `catalog-plugin` | Trending and popular movies, shows, and anime (public API) |
| `torrentio` | `scraper-plugin` | Torrentio Stremio addon (`torrentio.strem.fun`) |
| `comet` | `scraper-plugin` | Comet Stremio addon in torrent-only mode |
| `torz` | `scraper-plugin` | StremThru Torz Stremio addon (P2P store; MediaFusion uses the same format) |
| `premiumize` | `debrid-plugin` | `/api/cache/check` and `/api/transfer/directdl`, with episode-aware file pick |
| `realdebrid` | `debrid-plugin` | `instantAvailability`, then `addMagnet` → `selectFiles` → `unrestrict/link` |

`fixtures/sandbox-probe` (a hostile plugin) and `fixtures/spin` (a guest that spins the CPU forever)
are test-only. They build into `dist-test/`, never into `dist/`.

## Build

```sh
./plugins/build.sh            # all plugins + test fixtures
./plugins/build.sh tmdb       # just one
```

You need `moon`, `wit-bindgen` (with `moonbit` support), and `wasm-tools` on `PATH`. The
script adds `~/.local/bin` and `~/.moon/bin` to `PATH` itself. For each plugin it generates
fresh guest bindings in `plugins/_build/<name>/`, copies in `common/` and the plugin's
`*.mbt`, compiles with `moon build --target wasm --release`, then runs
`wasm-tools component embed --encoding utf16`, `component new`, and `validate`.
Output goes to `plugins/dist/<name>.component.wasm` (gitignored).

## Writing a plugin

Implement the export functions of your world, such as `meta`, `scrape`, `check_cache`, or
`resolve`, in `plugins/<name>/impl.mbt`. Then add a line to `PLUGINS` in `build.sh`.
`common/` has the HTTP wrapper, forgiving JSON accessors, Stremio stream parsing, and
torrent file selection.

Plugins **never handle credentials**. They make requests with `slot=Some("tmdb")` (or
`trakt`, `mdblist`, `premiumize`, `realdebrid`, `torbox`, `alldebrid`). The host injects
the secret only if all of these hold:

- The URL's host is that slot's own domain.
- The plugin's *implemented world* grants the slot's role: catalog slots go to catalog
  plugins, debrid slots to debrid plugins.
- The user has configured that credential.

The host also redacts any echo of a secret in responses before the plugin sees it.

Every request must be `https`, use the default port, and target a host listed in
`meta().allowed_hosts`. IP literals, `localhost`/`.local`-style names, and DNS answers
that resolve to private addresses are refused.
