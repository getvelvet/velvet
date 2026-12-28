# Provider Plugins (Wasmtime 51 + MoonBit WIT)

Velvet never runs untrusted Python addons inside the TV process. Every catalog, stream scraper, and Debrid resolver is a WebAssembly Component, loaded and isolated by `crates/velvet-plugins` on **Wasmtime 51** (Component Model + async). The one exception is [your own Stremio addons](#custom-stremio-addons): their URLs are secrets, so a host-side client scrapes them next to the plugins.

There are two provider ABIs, and the brain loads both side by side:

| ABI | WIT | What it's for |
| :--- | :--- | :--- |
| `velvet:provider@0.1.0` | [`wit/velvet-provider.wit`](../wit/velvet-provider.wit) | Frozen. Every v1 component keeps loading and behaving exactly as before. |
| `velvet:provider@0.2.0` | [`wit/velvet-provider-v2.wit`](../wit/velvet-provider-v2.wit) | Typed evidence pages with host-owned cursors, scrapers keyed by any id (not just IMDb), and debrid plugins with typed cache states, a non-mutating `inspect`, exact file selection and account hashes. |

[`docs/WIT-V2-AND-LENSES.md`](WIT-V2-AND-LENSES.md) is the full design record.

## Core and companion plugins

Core Docker images and release tarballs ship three MoonBit components.

| Plugin | WIT world | Responsibility |
| --- | --- | --- |
| `tmdb` | `catalog-plugin` | Movies, TV, search, artwork, details, Studios and Networks shelves |
| `trakt` | `catalog-plugin` | Trending and popular movies, shows, and anime |
| `anilist` | `evidence-plugin` @0.2.0 | Anime catalog, airing schedules, relationships, and credits |

The separate MIT-licensed [companion provider pack](https://github.com/getvelvet/provider-pack) contains Torrentio, Comet, Torz, SeaDex, and Nyaa for stream discovery, plus Real-Debrid, Premiumize, and TorBox for debrid playback.

Install the release archive on the Brain host in one command (SHA-256 verified automatically via its sibling `SHA256SUMS.txt`):

```sh
velvet-brain plugin install https://github.com/getvelvet/provider-pack/releases/latest/download/velvet-provider-pack.tar.gz
```

Or clone [`getvelvet/provider-pack`](https://github.com/getvelvet/provider-pack), run `./build.sh` and `./package.sh`, and pass the local `dist/velvet-provider-pack.tar.gz` path instead.

The CLI also accepts one component, a directory of components, or a public HTTPS component or archive URL. Use `--sha256 HEX` to verify a file or download against a trusted digest and `--config PATH` to match the service's configuration. `velvet-brain plugin list --json` reports installed files and live plugin metadata. `velvet-brain plugin remove <id>` removes one component by its filename stem. Installs and removals refresh a running local Brain through its admin token.

You can use [custom Stremio addons](#custom-stremio-addons) as stream sources alongside any installed scraper plugins. A debrid-mode addon can also play through the account configured with the addon.

### Studios & Networks shelves

Movies and Series promote their third tab to **Studios** / **Networks** from TMDb `/discover` (see [`docs/BRAND-LANGUAGE.md`](BRAND-LANGUAGE.md) §6.1 for the tab cadence):

- **Keys.** `studio:movie:<company ids>` and `network:tv:<network ids>`, where `|` ORs up to four TMDb ids for a house that spans several entries (`studio:movie:127929|43` is Searchlight Pictures + Fox Searchlight, `network:tv:4|332|3|100` is BBC One–Four). The plugin accepts only digit ids (no leading zero, at most four) and sends `|` as `%7C`; anything else is refused before a request is made. The brain serves only the curated keys in `series.rs` (`is_unknown_shelf_feed`, an HTTP `400` otherwise, including plugin-routed `tmdb/studio:…` keys), so clients can't mint arbitrary discover queries or cache rows. Shelf pages stay fresh for 12 hours, and a page TMDb confirms is empty replaces a stale cached copy.
- **Studios** read like a cinema shelf: `with_runtime.gte=60` and `without_genres=10770` drop shorts and TV movies (Pixar goes from 103 entries to 32 features), `vote_count.gte=100` hides unreleased placeholders, `sort_by=popularity.desc` puts new releases above the canon.
- **Networks** keep scripted, animated and documentary series: `without_genres` drops Kids, News, Reality, Soap and Talk (`10762|10763|10764|10766|10767`), `vote_count.gte=100` drops low-signal entries, and the brain drops Japanese animation (kind `anime`, the rule that makes a title Anime) from the final merged page so it stays in Velvet's Anime section. It filters after `has_more` is decided from TMDb's full page, and after hero enrichment and the catalog merge, which can both reveal an anime. TMDb's "anime" keyword is deliberately not used: it also tags English-language series such as Cyberpunk: Edgerunners, Blood of Zeus and Lazarus, which Velvet files under Series.
- **Availability.** The shelves need TMDb: `GET /api/v1/discovery` leaves the `studio` / `network` groups out unless the TMDb catalog plugin is loaded, keyed and at least version `0.2.0` (the first to answer shelf feeds). The TV then keeps its `Popular` tab. The TV re-checks discovery on every verified reconnect and applies it only when the catalog changed.
- **Verification.** Every id was checked against TMDb's daily `production_company_ids` / `tv_network_ids` exports and live `/discover` (2026-12-01). Same-name regional stubs (a GB "A24" with 1 film, an empty "Neon", Canadian/Czech "HBO") are deliberately left out. NEON's TMDb production credits are thin (~9 features): its famous releases are distribution credits, which `with_companies` does not index. `series.rs` pins the roster in a test, so any change has to be re-verified.

Test-only fixtures live under `plugins/fixtures/` and compile into `dist-test/` (never `dist/`):
- `sandbox-probe` — exercises hostile URL/host/secret-exfiltration attempts against the policy layer.
- `spin` — infinite-loop guest verifying epoch-based CPU preemption and timeouts.
- `scraper-v1-fixture`, `debrid-v1-fixture`, and `debrid-v1-legacy` exercise the frozen ABI against mock responses.
- `debrid-v2-fixture` covers typed cache, account references, multi-IP routing, and cancel-safe cleanup.
- `debrid-v2-pin` exercises exact-file selection and pinned resume.
- `evidence-v2`, `scraper-v2`, `debrid-v2-probe` — deterministic `@0.2.0` guests: cursor walks and `ETag`/`304`, v2 scrape keys and size scopes, and a hostile debrid guest that tries to mutate your account in read-only calls.

Build core and fixtures with `./plugins/build.sh`. The provider-specific integration suites look under `VELVET_PROVIDER_PACK_DIR` (pointing at a built `dist/` directory from [`getvelvet/provider-pack`](https://github.com/getvelvet/provider-pack)). To require their artifacts instead of skipping when unset, also set `VELVET_REQUIRE_PROVIDER_PACK=1`. Frozen Real-Debrid and Premiumize v1 test builds live under the pack's `dist/v1/`.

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

## What `velvet:provider@0.2.0` adds

Everything above still holds for v2. On top of it:

- **Call modes, fixed before the guest starts.** A debrid plugin's `check-cache`, `inspect` and `account-hashes` run read-only: every request must be `GET`/`HEAD` with no body, and a credentialed one must match an exact read-only route (for Real-Debrid: your torrent list, one torrent's info, availability, your user). Adding, selecting, unrestricting or deleting is only possible inside `resolve`.
- **Your slot, nobody else's.** A v2 plugin can only use the credential slot named after its own id: `realdebrid` gets the `realdebrid` key, and a plugin claiming to be `premiumize` can't ask for it.
- **Prepaid requests.** Every debrid call runs on an allowance the brain has already paid for out of its debrid budget (one request per 40 hashes for a cache check, a fixed few for `inspect` and `resolve`). A request past the allowance is refused before it leaves the host.
- **No surprises on the wire.** Requests take a fixed header allowlist (`accept`, `accept-language`, `content-type`); `If-None-Match` and `If-Modified-Since` only come from the typed, validated `conditional` field; redirects are handed back to the plugin instead of followed; and nothing retries behind its back.
- **Echoes are scrubbed in every spelling.** Besides literal and form-encoded copies, the host removes secrets spelled with `%XX` or JSON `\u00XX` escapes before a response reaches the plugin. v2 credentials must be at least 8 characters of `A-Z a-z 0-9 - . _`.
- **Results are bounded before they exist.** Each v2 call gets a 4 MiB allowance for everything the host lifts out of the guest; a result past it traps the call instead of being allocated.
- **Typed answers.** Cache checks say `ready`, `pending`, `unavailable` or `unknown`; failures say `not-cached`, `no-matching-file`, `rate-limited` (with `Retry-After`), `auth-failed`, `unsupported` or `upstream`. The brain only stores a cache miss when a v2 plugin says `unavailable`.
- **Exact files.** `resolve` can be asked for one exact file (a provider file id plus its in-torrent path and size), and the host checks the file the plugin says it served before the URL goes anywhere.

## Custom Stremio addons

Velvet searches your custom Stremio addons alongside installed scraper plugins. An addon can supply video links, torrent hashes, subtitles or a combination. The account that plays a video link lives in the addon. For a torrent hash, Velvet uses its own debrid plugins. Subtitle-only addons are fine too.

For Usenet, follow the [AIOStreams setup guide](for-users/AIOSTREAMS.md). AIOStreams handles the indexer, NZB, news server and unpacking. Velvet receives a seekable video.

### Why it isn't a Wasm plugin

AIOStreams, Comet, MediaFusion, and Torrentio put your debrid key and config blob right in the addon URL path, so the URL is a secret. A small Rust client in [`crates/velvet-plugins/src/addons.rs`](../crates/velvet-plugins/src/addons.rs) calls these addons from the host instead of a parameterized plugin:

- **The URL never enters plugin memory.** A guest would have to hold the URL to build its requests, breaking the "plugins never see secrets" rule above.
- **No holes in the plugin URL policy.** LAN addons need plain http, private IPs, and custom ports, which `policy.rs` refuses for every plugin. The sandbox stays exactly as strict as it was.
- **Same parsing as the installed scraper plugins.** Stream parsing is a port of [`plugins/common/v1/stremio.mbt`](../plugins/common/v1/stremio.mbt), pinned by golden-fixture tests: `cargo test -p velvet-plugins --test plugin_host host_parser` checks the host parser against the committed MoonBit output in `tests/fixtures/stremio_golden.json`, and against the live MoonBit components when `VELVET_PROVIDER_PACK_DIR` points at a built [`getvelvet/provider-pack`](https://github.com/getvelvet/provider-pack) `dist/` directory.

### Configure

Pick one:

| Where | How |
| :--- | :--- |
| `secrets.toml` | An `[addons.<id>]` table (below). The brain reads it at start and on `POST /api/v1/admin/reload`. |
| Setup page | `velvet-brain setup-url`, open the link, paste an addon URL or click **Import from AIOManager** to pull compatible addons in one step |
| CLI | `velvet-brain addon add <id>` or `velvet-brain addon import aiomanager` reads secrets at a hidden prompt, never from argv ([reference](AGENT-SETUP.md#addon-list--addon-add--addon-import--addon-remove)) |
| Environment | `VELVET_ADDON_<ID>_URL`, plus optional `_NAME`, `_TIMEOUT_MS`, `_ALLOW_PRIVATE_NETWORK`, `_PLAYBACK_LINKS`, `_ALLOW_P2P_ENGINE`. `<ID>` is the id upper-cased with `_` for `-` (`home-comet` → `VELVET_ADDON_HOME_COMET_URL`). Read-only over HTTP and never written to `secrets.toml`. |

```toml
# secrets.toml (0600)
[addons.aiostreams]
url = "https://aio.example.com/stremio/<uuid>/<config>/manifest.json"
name = "AIOStreams"            # optional label; defaults to the id
timeout_ms = 8000              # optional; 500..15000, default 5000

[addons.homecomet]
url = "http://192.168.1.20:8000/<config>/manifest.json"
allow_private_network = true   # host-only opt-in for LAN addons (see below)
```

- **Ids** are 1–32 lowercase letters, digits, or dashes, starting with a letter or digit. They can't reuse a reserved or loaded plugin id (`torrentio`, `comet`, `torz`, …) or a credential slot (`realdebrid`, `tmdb`, …). The id is the provider name on stream candidates.
- **Up to 16 addons.** Extras are listed with a `problem` but not scraped.
- **A broken entry stays contained.** An unknown key, wrong type, or bad URL shows up in `velvet-brain doctor` as that addon's `problem`, and that addon isn't scraped. The rest of `secrets.toml` loads normally, and saving any other credential writes the broken entry back untouched. Define each addon once, as a top-level `[addons.<id>]` table: if the same id also appears under `[secrets]`, Velvet refuses to rewrite `secrets.toml` (credential saves fail) until you fix it, rather than drop a copy.
- **Only your addons:** set `[scrapers] builtin = false` in `velvet.toml` (or `VELVET_BUILTIN_SCRAPERS=false`, or `velvet-brain config set scrapers.builtin false`) and restart. The installed Wasm scrapers stop running.

Env values are visible in systemd unit files and `docker inspect`, so prefer `secrets.toml` for anything real.

### Accepted URL forms

Paste whatever the addon's configure page gave you:

- base URL: `https://aio.example.com/stremio/<uuid>/<config>`
- manifest: `…/manifest.json`
- configure page: `…/configure`
- install link: `stremio://aio.example.com/…/manifest.json` (read as `https://`)

Trailing slashes and `#fragments` are dropped. A `?query` string, a `user:password@` part, spaces or control characters, or more than 4096 bytes get the URL rejected.

### Security model

- **https and public addresses by default.** Any port works, but the host has to be a public name or a public IP. Plain http, private and loopback IPs, IPv6 transition forms that can carry another target (6to4 with a non-public IPv4 inside, Teredo, `fec0::/10`, `100::/64`), and local names (`localhost`, single-label names, `.local`, `.lan`, `.internal`, `.home.arpa`, `.localdomain`) are refused.
- **DNS pinned to the scope.** The addon client's own resolver drops answers outside the allowed scope, so a public name that resolves or rebinds to a LAN address is refused. Proxy settings are bypassed so that resolver always gets the final say.
- **Manifest, search and subtitle requests** follow up to three redirects on the same scheme, host and port. The host uses GET, sends no Referer and limits connection setup to three seconds. Responses are capped while streaming. The limits are 1 MiB for manifests, 8 MiB and 500 results for streams, and 2 MiB for subtitle lists and files with up to 100 results per list. Playback has its own rules below.
- **Bounded decoding.** Responses are decoded straight into the few fields the parser reads, never into a full JSON tree, so a hostile 8 MiB body costs roughly its own size in memory. At most 8 addon scrapes run at once across all resolves, and a lone UTF-16 surrogate in one title can't spoil the whole response.
- **No DNS oracle over HTTP.** Setup and diagnostics report a name whose answers are all private the same way as a name that doesn't resolve. Addon checks share a 30-per-minute budget.
- **Private-network opt-in is host-only.** `allow_private_network = true` allows http plus LAN, loopback, CGNAT/Tailscale, and ULA addresses. Only the brain host can set it: in `secrets.toml`, with `velvet-brain addon add --allow-private-network`, or through `VELVET_ADDON_<ID>_ALLOW_PRIVATE_NETWORK`. The HTTP setup API can never set it, and won't edit or remove addons that have it. Even with the opt-in, link-local and cloud-metadata addresses (`169.254.0.0/16`, `fe80::/10`, `100.100.100.200`, `fd00:ec2::254`), multicast, broadcast, and unspecified addresses stay blocked.
- **The URL never shows up anywhere.** The API, `doctor`, and the setup page identify an addon by id, label, and origin (`scheme://host[:port]`), never the path. Links an addon hands back (debrid playback links, subtitle files) can carry the same config, so they stay in the brain behind opaque tickets too. Labels are stripped of control and invisible formatting characters (bidi overrides, zero-width spaces). Logs carry the addon id and a fixed error message, and no error text echoes the URL. Addon URLs are also on the redaction list, so a plugin response that echoes one is scrubbed before the guest sees it.

### Behaviour

- **Setup detection.** Adding an addon normally checks its manifest and runs a sample search if it offers streams. This can spend a search, but never presses play. When the sample includes a usable video link, the CLI and setup page remember `playback_links = true`. With TMDb configured, the Brain then treats the addon as a playback source even without a debrid plugin. A sample is only one movie. For a manually configured addon or an empty sample, the operator can set `playback_links = true` in the addon table or use `VELVET_ADDON_<ID>_PLAYBACK_LINKS=true` after confirming that the addon supplies video links. This setting only affects readiness. It grants no network access and never marks a stream cached.
- **Torrent hashes.** Velvet checks them with its own debrid plugins. Cache badges for the addon's account don't count toward that check.
- **Video links.** The Brain stores the URL and returns an opaque `<addon>:play:<ticket>` id with no hash or URL. Tickets are stable for a title and link within a Brain session. They expire after six hours and can be evicted earlier. Replacing or removing the addon invalidates its tickets. Only a play request resolves the link, which can spend an indexer grab, provider bandwidth or add a transfer to the addon's account.
  - An eligible public HTTPS file on another host goes straight to the player. The Brain checks the redirect for disallowed addresses and signs of the addon's credentials before returning it. A LAN opt-in only applies to the configured addon.
  - The Brain relays seekable video served from the configured origin, including AIOStreams' built-in Usenet engine and proxy. The player gets a temporary Brain link. A different `BASE_URL`, a URL with a login, a bare NZB or a server that ignores byte ranges needs a change upstream. A failed link no longer disables the addon.
  - Automatic playback needs evidence the source is ready. Velvet can read AIOStreams' optional `streamData` and falls back to recognized cache markers. You can still choose a source by hand.
- **The addon's own torrent engine** can use the server's internet connection for peer-to-peer transfers. Velvet refuses recognized engine torrents by default. For Usenet only, leave `TORRENT_ENGINE=false` in AIOStreams because a proxy can obscure the source. An operator who wants this feature can use `velvet-brain addon add <id> --allow-p2p-engine`, `allow_p2p_engine = true` in the addon table or the matching environment setting. The setup page cannot grant this permission or change an addon with it.
- **Each addon gets an id it accepts.** Velvet reads the addon's manifest (`resources`, `types`, `idPrefixes`) and sends one request per addon, `GET <base>/stream/<type>/<id>.json`, with the first of these the addon takes:
  1. `tt…` for a movie, `tt…:season:episode` for an episode (`series`);
  2. `kitsu:`, `anilist:`, `mal:`, or `anidb:` ids, numbered by the cour itself: `kitsu:<id>:<episode>` as `series`, then as `anime`, for an episode, and `kitsu:<id>` as `movie`, then as `anime`, for a film;
  3. `tmdb:<id>:season:episode` (`series`) or `tmdb:<id>` (`movie`).

  So an anime-only addon that takes `kitsu` ids works for titles that have no IMDb id at all, and an addon whose manifest only offers `subtitles` is never scraped for streams. Titles with no id an addon accepts skip that addon (`no id this addon accepts` in the log). See [Manifests](#manifests-and-ids) for the matching rules.
- **Parallel, each on its own clock.** Addons run alongside the installed scraper plugins. Each addon has its own timeout (`timeout_ms`, default 5000, range 500–15000). A late or failing addon is dropped and logged without touching the rest, but a resolve waits for the slowest source, up to its timeout. Keep `timeout_ms` as low as your addon allows.
- **Duplicates merge.** The same info hash and file from two sources becomes one candidate.

### Manifests and ids

- **Stremio's matching, one rule at a time.** Every `resources` entry for `stream` (or `subtitles`) is its own rule: its own `types` and `idPrefixes`, or the top-level ones when it doesn't set them. A `(type, id)` matches when one rule lists the type (if it lists types at all) and one of its prefixes starts the id. Two rules never mix, so `[{movie, tt}, {anime, kitsu:}]` never gets an `anime` request with a `tt` id.
- **One deliberate difference from Stremio.** With no `idPrefixes` anywhere, Stremio treats the addon as taking any id. Velvet only sends it `tt` ids, which is what every custom addon got before Velvet read manifests. The same goes for a malformed list. An explicit `"idPrefixes": []` matches nothing, exactly like Stremio.
- **Bounded.** At most 16 rules per resource, 16 prefixes and 16 types per rule, each 1 to 32 visible ASCII characters. Every part of an id is digits or `tt` plus digits before it becomes a path segment.
- **Where the anime ids come from.** The brain resolves the title's TMDb id through its [work identity graph](WORK-IDENTITY.md) and uses that work's confirmed `kitsu`, `anilist`, `mal`, and `anidb` aliases. TMDb S1E30 inside a cour that starts at episode 25 becomes `kitsu:<id>:6`. Velvet never guesses:
  - an ambiguous or unknown title gets no anime ids;
  - an alias that numbers episodes differently from the cour (a kitsu entry that starts mid-cour) is left out, and the IMDb and TMDb ids still go out;
  - an episode with no cour-relative number gets no anime ids at all.
- **Manifests are cached, off the play path.** Answers are reused for 6 hours and refreshed in the background after that; a failed refresh keeps the last good answer. If a fetch fails and there's no earlier answer, the addon is treated as `tt`-only for 5 minutes before Velvet tries again. One fetch per addon runs at a time, in the background, so a resolve that times out never cancels it for everyone else.
  - **A title with an IMDb id never waits.** It uses the cached rules, or `tt` while nothing's cached. If the title also has anime ids, the manifest loads in the background so the next resolve can use them.
  - **A title without one waits at most 1.5 seconds** (or a third of the addon's `timeout_ms`, whichever is shorter) for a manifest that isn't cached yet, and the rest of the timeout goes to the scrape.
  - **Only your configured addons fill the cache:** resolves, subtitle searches, and `doctor` / diagnostics probes. Checking a URL that isn't configured yet never writes to it, and changing or removing an addon drops its entry (a fetch still in flight for the old one is discarded).

### Subtitles

- **Asked only when offered.** A subtitle search goes to every addon whose manifest offers `subtitles` for one of the title's ids, in parallel with OpenSubtitles: `GET <base>/subtitles/<type>/<id>.json`, same ids and rules as streams. Stream-only addons are never asked, and an addon whose manifest hasn't loaded isn't asked either (the search waits for it the same bounded 1.5 seconds).
- **The two searches fail on their own.** An addon problem only drops that addon's results, and if OpenSubtitles fails or the title has no IMDb id, you still get the addon subtitles.
- **The brain fetches the file.** The TV gets the usual `/api/v1/subtitles/file/<token>.<ext>` link. Behind it, the brain keeps a ticket to the addon's subtitle URL, never the URL itself. Fetching follows the addon's network rules: its own scope only on its own host and port, public `https` anywhere else (a LAN opt-in never covers another host), same-origin redirects only, 2 MiB at most, then the same UTF-8 and timestamp cleanup OpenSubtitles files get.
- **Stale links read as gone.** A subtitle link whose addon was changed or removed, or that's older than 6 hours, is a 404 (search again). An addon that fails to serve the file is a 502.

## Building & Writing Plugins

```bash
# Build core components and test fixtures
./plugins/build.sh

# Build a single plugin
./plugins/build.sh tmdb

# Run host and sandbox tests with core components
VELVET_REQUIRE_PLUGINS=1 cargo test -p velvet-plugins

# Exercise the companion provider-pack implementations too (from a separate checkout)
VELVET_PROVIDER_PACK_DIR=/path/to/provider-pack/dist \
VELVET_REQUIRE_PROVIDER_PACK=1 \
  cargo test -p velvet-plugins
```

For toolchain prerequisites (`moon`, `wit-bindgen`, `wasm-tools`), build pipeline internals, and step-by-step authoring notes, see [`plugins/README.md`](../plugins/README.md). Because the interface is standard WIT ([`wit/velvet-provider.wit`](../wit/velvet-provider.wit)), third-party providers can also be compiled from Rust, Go, or JS without recompiling `velvet-brain`.
