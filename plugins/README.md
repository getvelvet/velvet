# Velvet provider plugins (MoonBit → Wasm Components)

Every catalog, scraper, and debrid provider is a WebAssembly Component that targets
one of two ABIs: the frozen [`wit/velvet-provider.wit`](../wit/velvet-provider.wit)
(`velvet:provider@0.1.0`) or [`wit/velvet-provider-v2.wit`](../wit/velvet-provider-v2.wit)
(`velvet:provider@0.2.0`). They're written in MoonBit and loaded by `crates/velvet-plugins`
(Wasmtime 51, Component Model), both ABIs side by side.

| Plugin | World | What it does |
| --- | --- | --- |
| `tmdb` | `catalog-plugin` | Trending and popular movies, TV, and anime; search; artwork; and `details:<movie\|tv>:<id>` enrichment (IMDb id, runtime, certification, clearlogo, trailer key) |
| `trakt` | `catalog-plugin` | Trending and popular movies, shows, and anime (public API) |
| `anilist` | `evidence-plugin` @0.2.0 | Zero-key AniList GraphQL anime catalog (`seasonal:<y>:<s>`, `airing`, `trending`, `popular`, `films`, `ova`, `genre:<slug>`, `tag:<slug>`, batch `ids:...`), franchise relations, credits, airing schedules, and spoiler-flagged tags |
| `seadex` | `scraper-plugin` @0.2.0 | Zero-key SeaDex (`seadex.moe`) PocketBase curated anime release lookup by AniList ID; drops private/redacted hashes and emits `curation-hint` (`seadex:best\|alt[;dual]`) |
| `nyaa` | `scraper-plugin` @0.2.0 | Zero-key Nyaa (`nyaa.si`) RSS search (`c=1_2`) with zero-DTD XML parsing, bounded 2-query episode + batch lookup, and release-group / `size_scope` extraction |
| `torrentio` | `scraper-plugin` | Torrentio Stremio addon (`torrentio.strem.fun`) |
| `comet` | `scraper-plugin` | Comet Stremio addon in torrent-only mode |
| `torz` | `scraper-plugin` | StremThru Torz Stremio addon (P2P store; MediaFusion uses the same format) |
| `premiumize` | `debrid-plugin` @0.2.0 | Typed `/api/cache/check`, `/api/transfer/directdl` with exact or episode-aware file pick |
| `realdebrid` | `debrid-plugin` @0.2.0 | Typed cache check, read-only `inspect`, account hashes, account fast path, then `addMagnet` → `selectFiles` → `unrestrict/link` |

Test-only fixtures build into `dist-test/`, never into `dist/`: `fixtures/sandbox-probe` (a hostile
plugin), `fixtures/spin` (a guest that spins the CPU forever), the frozen v1 debrid builds
(`realdebrid-v1`, `premiumize-v1`, from `realdebrid/v1/` and `premiumize/v1/`), and the v2 fixtures
`fixtures/evidence-v2`, `fixtures/scraper-v2` and `fixtures/debrid-v2-probe`.

## Build

```sh
./plugins/build.sh            # all plugins + test fixtures
./plugins/build.sh tmdb       # just one
```

You need `moon`, `wit-bindgen` (with `moonbit` support), and `wasm-tools` on `PATH`. The
script adds `~/.local/bin` and `~/.moon/bin` to `PATH` itself. Each plugin's line in `PLUGINS`
names its ABI (`v1` or `v2`). For each plugin the script generates fresh guest bindings from that
ABI's WIT file in `plugins/_build/<name>/`, copies in the ABI-neutral `common/*.mbt`, that ABI's
shims from `common/v1/` or `common/v2/`, and the plugin's own `*.mbt`, compiles with
`moon build --target wasm --release`, then runs `wasm-tools component embed --encoding utf16`,
`component new`, and `validate`. Output goes to `plugins/dist/<name>.component.wasm` (gitignored).

Every build is checked against a size budget (`VELVET_WASM_BUDGET_<NAME>` overrides it, in bytes),
on cached builds too, so a plugin can't quietly grow.

## Writing a plugin

Implement the export functions of your world, such as `meta`, `scrape`, `check_cache`, or
`resolve`, in `plugins/<name>/impl.mbt`. Then add a line to `PLUGINS` in `build.sh` with its ABI.
New plugins should target v2. `common/` has forgiving JSON accessors and torrent file selection;
`common/v1/` and `common/v2/` have each ABI's HTTP wrapper (v2 requests always say what they're
for, with an `op`) and, for v1, Stremio stream parsing.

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
