# Provider Plugins (Wasmtime 51 + MoonBit WIT)

Velvet never runs untrusted Python addons inside the TV process. Every catalog, stream scraper, and Debrid resolver is a WebAssembly Component targeting [`wit/velvet-provider.wit`](../wit/velvet-provider.wit), loaded and isolated by `crates/velvet-plugins` on **Wasmtime 51** (Component Model + async).

## Shipped Plugins (`plugins/`)

All seven production providers are written in **MoonBit** and share common helpers in [`plugins/common/`](../plugins/common/) (HTTP wrapper, forgiving JSON accessors, Stremio stream parsing, and episode-aware torrent file selection):

| Plugin | WIT World | Responsibility |
| :--- | :--- | :--- |
| `tmdb` | `catalog-plugin` | Trending and popular movies, TV, and anime; search; artwork; `details:<movie\|tv>:<id>` enrichment (IMDb ID, runtime, certification, clearlogo, trailer key) |
| `trakt` | `catalog-plugin` | Trending and popular movies, shows, and anime |
| `torrentio` | `scraper-plugin` | Torrentio Stremio addon (`torrentio.strem.fun`) |
| `comet` | `scraper-plugin` | Comet Stremio addon in torrent-only mode |
| `torz` | `scraper-plugin` | StremThru Torz Stremio addon (P2P store; compatible with MediaFusion format) |
| `premiumize` | `debrid-plugin` | `/api/cache/check` and `/api/transfer/directdl` with episode-aware file selection |
| `realdebrid` | `debrid-plugin` | `instantAvailability`, plus `addMagnet` → `selectFiles` → `unrestrict/link` |

Two additional test-only fixtures live under `plugins/fixtures/` and compile into `dist-test/` (never `dist/`):
- `sandbox-probe` — exercises hostile URL/host/secret-exfiltration attempts against the policy layer.
- `spin` — infinite-loop guest verifying epoch-based CPU preemption and timeouts.

## Capability & Secret Security Model

The host policy lives in [`crates/velvet-plugins/src/policy.rs`](../crates/velvet-plugins/src/policy.rs) and [`transport.rs`](../crates/velvet-plugins/src/transport.rs):

- **Plugins never see user secrets.** Guests request credentials symbolically by setting `auth-slot` on an outbound `velvet:provider/http.request` (supported slots: `tmdb`, `trakt`, `mdblist`, `premiumize`, `realdebrid`, `torbox`, `alldebrid`).
- **Four-way injection check:** The host injects a credential only if:
  1. The slot is a known slot configured in `secrets.toml` or `VELVET_*` env vars.
  2. The plugin's **implemented WIT world** grants the slot's role (`catalog`/`metadata` for catalog slots, `debrid` for Debrid slots — a scraper can never ask for your Debrid key).
  3. The request URL's host matches that slot's dedicated API domain.
  4. The HTTP method and path prefix match `credential_route_allowed`.
- **Response redaction:** Any accidental echo of a configured secret in an HTTP response is scrubbed before bytes reach the guest.
- **Strict SSRF & host allowlisting:** Every request must use `https` on port `443`, carry no userinfo, target a hostname listed in the plugin's `meta().allowed-hosts`, and resolve exclusively to public IP addresses (IP literals, `localhost`/`.local` names, private/loopback DNS answers, and unsafe cross-host redirects are rejected).
- **Per-call isolation & preemption:** Each plugin invocation runs in a fresh Wasmtime `Store` with memory caps and `epoch_deadline_async_yield_and_update(1)` so a stuck guest cancels cleanly when its timeout expires.

## Building & Writing Plugins

```bash
# Build all 7 production plugins + test fixtures (outputs plugins/dist/*.component.wasm)
./plugins/build.sh

# Build a single plugin
./plugins/build.sh tmdb

# Run host + sandbox security tests
cargo test -p velvet-plugins
```

For toolchain prerequisites (`moon`, `wit-bindgen`, `wasm-tools`), build pipeline internals, and step-by-step authoring notes, see [`plugins/README.md`](../plugins/README.md). Because the interface is standard WIT ([`wit/velvet-provider.wit`](../wit/velvet-provider.wit)), third-party providers can also be compiled from Rust, Go, or JS without recompiling `velvet-brain`.
