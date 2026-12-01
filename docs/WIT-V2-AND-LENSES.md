# Foundation 3B: WIT v2, addon `idPrefixes`, and Declarative Lenses

Status: **design (pre-implementation)**. This record is the contract the Coding Triad reviews before code lands; sign-offs and measurements are appended at the end.

Foundation 3B adds three things without breaking anything that ships today:

- **Part A: `velvet:provider@0.2.0`.** A second WIT package next to `@0.1.0`, a dual-version Wasmtime loader, and v2 Real-Debrid + Premiumize builds. v2 gives typed cache truth, a non-mutating inventory call, exact file selection, account hashes, opaque host-owned cursors, conditional requests, and per-request metering.
- **Part B: Stremio addon `idPrefixes`.** Custom addons get scraped with whatever id they declare (`kitsu:`, `tmdb:`, `tt`), not only IMDb.
- **Part C: Declarative Lenses.** A typed `LensQuery`, an index-only SQL compiler over Foundation 1's `works` graph, keyset pagination, and `POST|GET /api/v1/discovery`.

## Invariants (non-negotiable)

1. **Every `@0.1.0` component keeps loading and behaving byte-for-byte as before.** `wit/velvet-provider.wit` is untouched. All seven shipping plugins and both fixtures keep their worlds, and the host keeps every v1 code path.
2. **Secrets never enter guest memory.** v2 keeps `auth-slot` injection, the four-way slot check, method + path allowlists, and response redaction. New typed request fields (`conditional`, `op`) are validated host-side, and a guest can't use them to smuggle a header the v1 filter would refuse.
3. **No speculative account mutation.** v2 `check-cache`, `inspect`, and `account-hashes` run in a host-enforced **read-only call mode**: a credentialed request outside the slot's read-only route table is refused before it reaches the network. Only `resolve` may add a magnet or unrestrict a link. The brain only calls it on a real play.
4. **Sandbox limits are unchanged.** One memory (128 MiB), table and instance caps, epoch preemption, a 64-fetch budget per call, list caps (500), string caps (32 KiB), and a fresh `Store` per call. New guest-returned collections get explicit caps.
5. **No full-table scans on lens paths.** Every compiled lens statement has an `EXPLAIN QUERY PLAN` test. A plan line `SCAN <table>` without `USING … INDEX` fails the test. Turso 0.8.4 rules apply: no `fts5`, no `MAX(id)`, `prepare_cached` fixed shapes, and `lock_conn` everywhere.
6. **Backward-compatible HTTP.** `GET /api/v1/discovery` with no query string still returns the byte-identical `DiscoveryCatalog` the TV parses today (`VelvetBrainClient.kt:511`). `/api/v1/home`, `/api/v1/media/{id}`, and `/api/v1/series/{tmdb_id}` are untouched.
7. **No conflict with Foundation 3A.** Only the files listed in the brief are touched. Shared files (`velvet-db/src/lib.rs`, `velvet-proto/src/lib.rs`, `velvet-brain/src/lib.rs`, `http.rs`) get one-to-three-line hooks placed away from where 3A's `pins`/`timeline` declarations will land.

---

## Part A: `velvet:provider@0.2.0`

### File layout and parsing

`wit/velvet-provider-v2.wit` declares `package velvet:provider@0.2.0;`. A WIT directory is parsed as one package, and two package names in `wit/` can't share a resolve. So every consumer now names **files**, not the directory:

| Consumer | v1 | v2 |
| :--- | :--- | :--- |
| `crates/velvet-plugins/src/bindings.rs` (`wasmtime::component::bindgen!`) | `path: "../../wit/velvet-provider.wit"` | `path: "../../wit/velvet-provider-v2.wit"` (module `bindings::v2`) |
| `plugins/build.sh` (`wit-bindgen moonbit`, `wasm-tools component embed`) | `$WIT/velvet-provider.wit` | `$WIT/velvet-provider-v2.wit` |

The v1 file's bytes don't change, and a test pins its SHA-256 so a stray edit fails CI.

### Interfaces (summary; the `.wit` file is normative)

**`http` (v2).** `request` gains two fields:

- `op: op-tag`, required: `lookup | search | read-lens | credits | relations | changes | cache-check | inventory | account | resolve | unrestrict | cleanup | other`.
- `conditional: option<conditional>`, which carries `if-none-match` and `if-modified-since`.

`response` gains two fields:

- `etag: option<string>`: the response `ETag`, validated as visible ASCII and ≤ 256 bytes.
- `not-modified: bool`: true only for a `304` answer to a conditional request. The host forces an empty body.

The host does four things with these fields:

- Builds `If-None-Match` / `If-Modified-Since` from `conditional` itself. A guest-supplied header with either name is dropped, so there's exactly one typed path.
- Counts every upstream request per guest call by `op` into a `CallMeter { requests, by_op[13], not_modified }`. The op is guest-declared and used for attribution only; the count is host truth.
- In read-only call mode, refuses any credentialed request whose `(method, path)` isn't in that slot's `READ_ONLY_ROUTES`, whatever op it claims.
- Keeps every v1 rule: allowlist, SSRF guards, slot/role/domain/route check, redaction, the 1 MiB request cap, and the 8 MiB response cap.

**`types` (v2).** `external-ids` = `tmdb, imdb, trakt, tvdb, anilist, mal, anidb, kitsu, wikidata`. These are exactly the Foundation 1 `entity_aliases.namespace` spellings, and a test pins the mapping. The record also keeps `episode-ref` and `plugin-meta` (unchanged).

**`evidence-provider` (catalog/metadata v2).**

```wit
enum capability { lookup, search, read-lens, credits, relations, changes }
variant evidence { work(work-assertion), credit(credit-assertion),
                   relation(relation-assertion), change(change-assertion) }
record page-request { cursor: option<string>, if-none-match: option<string>, limit: u32 }
record page-result  { items: list<evidence>, has-more: bool, next-cursor: option<string>,
                      etag: option<string>, not-modified: bool }
meta / capabilities
lookup(ids, kind, page) / search(query, kind, page) / read-lens(lens, page)
credits(ids, page) / relations(ids, page) / changes(since-epoch, page)   -> result<page-result, string>
```

- **Typed evidence.** `work-assertion` carries Foundation 1's vocabulary: `entity-kind`, `work-domain`, `work-status`, titles by kind, spoiler-flagged ranked tags, `season`/`season-year`, `next-airing-at`, plus artwork and ids. Credits, relations, and changes carry typed roles and kinds that map 1:1 onto `EdgeKind`.
- **Checked against the op and capabilities.** The host drops items whose variant doesn't match the op, and refuses an op the plugin didn't advertise in `capabilities()`.
- **Opaque, host-owned cursors.** The guest's `next-cursor` (printable ASCII, ≤ 1 KiB) never leaves the host as-is. The host returns `vc2.<b64url(plugin ‖ op ‖ guest-cursor)>.<b64url(HMAC-SHA256₁₆)>` under a per-boot key, the same construction as playback tickets. On the next call it verifies the MAC in constant time and the plugin/op binding before handing the guest its own cursor back.
- **Why sealed.** Clients can't inject arbitrary strings into guest calls, can't replay one plugin's cursor against another, and never see upstream page tokens.
- **No length heuristics.** `has-more` is authoritative, which retires the `raw_items.len() >= 15` pagination guesses.
- **Conditional reads.** The caller passes `if-none-match` from the last page's `etag`. A `304` comes back as `not-modified: true` with no items.

**`scraper-provider` (v2).**

```wit
variant scrape-key { imdb(string), tmdb(u64), anilist(u64), kitsu(u64), anidb(u64), title-query(title-query) }
record title-query  { titles: list<string>, year: option<u16>, airing-window: option<airing-window>, episode-count: option<u32> }
record scrape-query { keys: list<scrape-key>, kind: media-kind, episode: option<episode-ref>, absolute-episode: option<u32> }
enum size-scope { file, pack, unknown }
record raw-stream { …v1 fields…, size-scope, release-group: option<string>, sub-langs: list<string>,
                    curation-hint: option<string>, matched-key: option<key-kind> }
```

- **Every known key in one call.** The host sends all keys it has, best first, and the guest uses the first kind it supports. That's one request per scraper, not one per key.
- **Deliberate deviation from the brief.** `episode` and `absolute-episode` live on the query, not inside `title-query`. One episode coordinate applies to every key, so a scraper can never receive an IMDb key and a title query that disagree about the episode.
- **Pack sizes, closed at the ABI.** `size-scope` settles Phase 0's pack-size provenance. The host's rank size is `file` → bytes, `pack` → none, and `unknown` → bytes for movies and none for episodes. That last case is exactly today's v1 rule.

**`debrid-provider` (v2).**

```wit
enum cache-state { ready, pending, unavailable, unknown }
enum debrid-capability { inspect, account-hashes }
variant debrid-error { not-cached, no-matching-file, rate-limited(option<u32>), auth-failed, unsupported, upstream(string) }
record inventory-file    { file-idx: u32, file-path: string, byte-length: u64, provider-file-id: option<string> }
record torrent-inventory { cache: cache-state, files: list<inventory-file> }
variant file-selector    { file-idx(u32), provider-file-id(string), episode(episode-hint), best(option<u32>) }
record episode-hint      { season: option<u16>, episode: u16, file-idx-hint: option<u32> }
record selected-file     { file-idx: u32, provider-file-id: option<string>, filename: string, byte-length: u64 }
record resolved-file     { direct-url: string, file: selected-file, expires-at-epoch: option<u64>, headers: list<tuple<string,string>> }
record account-hash      { info-hash: string, state: cache-state }
record hash-page         { hashes: list<account-hash>, has-more: bool, next-cursor: option<string> }
meta / capabilities
check-cache(info-hashes)  -> result<list<cache-state>, debrid-error>      // read-only mode
inspect(info-hash)        -> result<torrent-inventory, debrid-error>      // read-only mode
account-hashes(cursor)    -> result<hash-page, debrid-error>              // read-only mode
resolve(info-hash, file-selector) -> result<resolved-file, debrid-error>  // the only mutating call
```

**`file-selector` semantics.**

- `file-idx` and `provider-file-id` are **exact**: a pinned print (Foundation 3A `print_pin_files`) gets that file or a `no-matching-file` error.
- `episode` and `best` preserve today's `select_file` heuristics, so the scraper's `fileIdx` stays a *hint*. The brain maps today's `(file_idx, season, episode)` triple onto `episode(...)` or `best(file_idx)`.
- **Typed errors** replace the brittle string matching in `http.rs::is_definitive_miss` and `is_rate_limited` for v2 providers. v1 providers keep the string fallback.

**Read-only route tables** (credentialed requests during `check-cache`, `inspect`, `account-hashes`):

| Slot | Allowed |
| :--- | :--- |
| `realdebrid` | `GET /rest/1.0/torrents`, `GET /rest/1.0/torrents/info/*`, `GET /rest/1.0/torrents/instantAvailability/*`, `GET /rest/1.0/user` |
| `premiumize` | `GET\|POST /api/cache/check`, `GET /api/transfer/list`, `GET /api/item/details`, `POST /api/transfer/directdl` (cache-only direct link; doesn't add a transfer) |
| `torbox` | `GET /v1/api/torrents/checkcached`, `GET /v1/api/torrents/mylist` |
| `alldebrid` | `GET /v4/magnet/status`, `GET /v4/user` |

The general `CREDENTIAL_ROUTES` table gains `GET /rest/1.0/torrents` (exact) and `GET /api/transfer/list`. Both are reads.

### Host: dual-version loader (`crates/velvet-plugins`)

- **One engine, one linker, both packages.** `@0.1.0` and `@0.2.0` are distinct instance names in Wasmtime's linker, and 0.x minors are never semver-compatible, so the two `http` hosts coexist. `PluginState` implements both `Host` traits over one shared fetch core (`fetch_core(…, V2Extras)`), so policy can't drift between versions.
- **Detection.** The loader reads `component_type().exports()` and dispatches on the export name *with its version*: `velvet:provider/{catalog,scraper,debrid}-provider@0.1.0` gives a v1 kind, and `velvet:provider/{evidence,scraper,debrid}-provider@0.2.0` gives a v2 kind. An unknown version is skipped with a warning.
- **`PluginKind`** grows `EvidenceV2`, `ScraperV2`, and `DebridV2`. Role derivation (`world_roles`) maps `EvidenceV2` to the catalog roles, so credential role checks are identical across versions.
- **Routing.** Debrid routes hold both versions in load order. Scrape fan-out sends v1 scrapers the v1 query and v2 scrapers the v2 query, built from a new `ScrapeTarget` that also carries anime ids and the absolute episode. `scrape_all(…)` stays as a thin wrapper, so no call site has to change.
- **Typed cache answers.** `DebridCacheCheck.outcomes` becomes `Vec<(String, Result<Vec<CacheAnswer>, String>)>`. v1 `true` maps to `Ready` and v1 `false` to `Unknown`, because a v1 negative proves nothing (Foundation 2's own note). v2 answers map 1:1.
- **New host API.** `debrid_capabilities(id)`, `inspect_debrid(id, hash)`, `debrid_account_hashes(id, cursor)`, and `resolve_debrid_on(id, hash, selector)`. That last one returns `DebridResolveOutcome { result: Result<ResolvedPlayback, DebridFailure>, meter }`. `ResolvedPlayback` gains `selected: Option<SelectedFile>`.
- **Evidence API.** `evidence_{lookup,search,read_lens,credits,relations,changes}` all return `EvidencePage` with sealed cursors.

### Brain: Debrid v2 bridge (Foundation 2 integration)

- **Cache truth (`preflight/oracle.rs`).** `absorb` persists `Ready` for 6 h, as before, and now also `Unavailable` for 30 min, *only* when the provider answered with typed v2 truth. `Pending` and `Unknown` aren't stored. `plan()` already honours `unavailable` rows, so `known_uncached` starts working for v2 providers with no change to `plan`.
- **Account hashes.** When a provider advertises `account-hashes`, `check_cached` refreshes that provider's account snapshot at most every 10 min, single-flight per provider. The refresh costs 1 to 3 pages, under **background** priority, so it never starves a play. It upserts `Ready` rows for downloaded hashes before planning, so hashes already in the user's cloud are cache hits with no magnet added.
- **Metering.** `resolve_debrid_budgeted` uses `resolve_debrid_on`, maps typed `DebridFailure` to the penalize / invalidate decisions, and reconciles the budget: it acquires with the 5-token estimate, then calls `DebridBudgetPool::charge(provider, actual - estimate)` when the metered count exceeds it. That method is new: a debit that can't block and can take a bucket negative, so the next acquire waits for the refill.
- **No new speculative mutations.** Inspect and account reads are read-only by construction (see invariant 3), and nothing calls `resolve` outside a play.

### MoonBit (`plugins/`)

- **`common/` split by ABI.** `json.mbt`, `text.mbt`, and `files.mbt` are ABI-neutral and stay put. `http.mbt` and `stremio.mbt` move to `common/v1/`. `common/v2/http.mbt` is the v2 wrapper, which takes a required `op` and an optional conditional. `build.sh` copies `common/*.mbt` plus `common/<abi>/*.mbt` into the staged `common` package. The generated MoonBit package paths carry no version, so `@http` and `@types` resolve the same way under both ABIs.
- **`build.sh`.** The `PLUGINS` entries grow an ABI column (`name:src:world:out:kind:abi`). The world, export interface, WIT file, and common shim are chosen per ABI. The input fingerprint covers only that ABI's WIT file and shim, and `wasm-tools validate` still runs on every component. Each build prints the component's byte size, and a size budget (`VELVET_WASM_BUDGET_*`) fails the build when `realdebrid` exceeds 121,863 B (+10% over the 110,785 B baseline).
- **Real-Debrid v2.** `check-cache` maps `instantAvailability` to typed states: `disabled_endpoint` or 404/410 give `unknown`, never `false`. `inspect` reads the user's own torrent list and `torrents/info` with **no `addMagnet`**, falling back to `instantAvailability` variants. `account-hashes` pages `GET /torrents?page=N&limit=100`, where `downloaded` gives `ready` and other statuses give `pending`. `resolve` keeps today's flow behind exact or heuristic selection and returns the selected file. Typed errors cover not-cached, rate-limited (429 / error codes 34, 5), and bad-token.
- **Premiumize v2.** `check-cache` returns typed `ready` / `unavailable` from `/api/cache/check`, which is a definitive answer. `inspect` uses `directdl` content listing. `account-hashes` uses `/api/transfer/list` filtered to finished transfers. `resolve` uses exact or heuristic selection.
- **Shipping v1 plugins** (`tmdb`, `trakt`, `torrentio`, `comet`, `torz`) are unchanged and keep loading side by side.
- **The v1 debrid builds stay available** as `realdebrid` / `premiumize` at `0.1.0` for one release. `dist/` ships the v2 builds (same plugin ids). A v1 debrid component in a user's plugin dir still loads and works.
- **Fixtures** (`plugins/fixtures/`, built to `dist-test/`):
  - `evidence-v2` exercises capabilities, a three-page opaque cursor walk, `ETag` → `304 Not Modified`, op tags, and a hostile oversize cursor.
  - `scraper-v2` covers `kitsu`, `anilist`, and `title-query` keys, `size-scope` file / pack / unknown, and `matched-key`.
  - `debrid-v2-probe` tries mutating routes during `check-cache` and `inspect`, which the read-only mode must refuse.

---

## Part B: Stremio addon `idPrefixes`

- **Manifest capabilities.** `WireManifest` decoding grows a bounded `AddonCapabilities { stream: Option<ResourceCaps>, subtitles: Option<ResourceCaps> }`, where `ResourceCaps { id_prefixes: Vec<String> }`. Rules:
  - A resource object's own `idPrefixes` wins over top-level `manifest.idPrefixes`.
  - A string resource (`"stream"`) inherits the top-level value.
  - When neither declares prefixes, the result is `["tt"]`. This is the brief's conservative reading: strict Stremio semantics would mean "any id", but sending `kitsu:` ids to an addon that never asked for them only wastes its budget.
  - Prefixes are capped at 16 per resource, 1 to 32 visible ASCII bytes each.
- **Cache.** Capabilities are cached in memory per addon URL in `Inner`:
  - **Positive answers** live 6 h. Doctor probes (`probe_addons*`) refresh them.
  - **Failures** are cached as "tt only" for 5 min.
  - **Single-flight.** Concurrent scrapes share one in-flight fetch per addon.
  - **Budget.** The fetch spends the addon's own scrape timeout, so it never adds a new wait.
  - **No dead-ends.** A manifest failure never blocks a scrape: it falls back to today's IMDb-only behaviour.
  - **Expiry.** Entries go when the addon's URL changes or the addon is removed (same rule as `proxy_addons`). Nothing about the URL is persisted.
- **Target selection.** `stremio_target_for(&ScrapeIds, kind, episode, prefixes)` builds candidate ids in preference order and returns the first one a declared prefix covers (`id.starts_with(prefix)`, exactly like Stremio):
  - `tt…[:S:E]`
  - `kitsu:<id>[:<abs-or-relative ep>]`
  - `tmdb:<id>[:S:E]`
  - `anilist:<id>[:ep]`, `mal:<id>[:ep]`, `anidb:<id>[:ep]`

  Every id component is validated as digits or `tt` + digits, so nothing a client sends becomes a path segment unchecked. That's one request per addon.
- **Unlocking anime.** The brain fills `ScrapeIds` from Foundation 1 aliases: `resolve_work` gives the work and its relative unit, and the work's `kitsu` / `anilist` / `anidb` / `mal` aliases supply the rest. So anime without an IMDb id reaches `kitsu:` addons with the cour-relative episode.
- **Error text.** `AddonError::MissingImdb` becomes `MissingId` with fixed text ("no id this addon accepts"). The closed-enum and fixed-text rules hold.
- **Subtitles.** Resource capabilities and `subtitle_target_for` (same id builder) are parsed, cached, and tested. The addon subtitle **fetch** path (registering addon subtitle URLs in the brain's token registry under the addon network policy) is a listed follow-up: it needs its own secret-URL design, because subtitle URLs from configured addons can embed the config blob.
- **Security and memory invariants are unchanged.** URLs stay inside `AddonSecret` / `AddonUrl`, errors are closed fixed-text enums, and playback goes through tickets. The manifest decode stays bounded (1 MiB cap, streaming visitor, no `Value` tree). `addon_memory` gains a hostile 1 MiB `idPrefixes` manifest case.

---

## Part C: Declarative Lenses

### Wire contract (`velvet-proto/src/lenses.rs`)

- **`LensQuery`.** The normalized, fully specified query. Field order and defaults are as in the brief, plus one addition, `max_episodes: Option<u32>`, which the `miniseries` preset needs.
  - **Validated by `LensParams::resolve()`**, which returns a closed `LensError` with fixed text.
  - **Tags** are lowercase slugs `[a-z0-9_:-]{1,64}`, at most 16 per list.
  - **Ranges:** `min_tag_rank` 0..=100, `season_year` 1900..=2100, `min_year ≤ max_year`, `max_runtime_mins` 1..=1000, and `limit` clamped to 1..=100 (default 24).
  - **Spellings:** `season` is upper-cased and **requires** `season_year`. `airing_status` uses `WorkStatus` spellings and also accepts AniList's (`RELEASING`, `NOT_YET_RELEASED` → `upcoming`, `HIATUS` → `releasing`).
  - **Ids:** `studio_id` and `person_id` are 1 to 256 chars, the Foundation 1 endpoint rule.
- **`LensParams`.** Every field is optional, plus `preset`. The same struct parses the GET query string (comma lists) and the POST JSON body (arrays), with `deny_unknown_fields`. A full `LensQuery` JSON is a valid `LensParams` body. Resolution starts from the preset, applies overrides, then normalizes.
- **`LensSort`.** `relevance | updated | year_desc | year_asc | runtime_asc | title_asc | next_airing`. `relevance` resolves deterministically to an *effective sort*, which is echoed back:
  - with positive tag filters: strongest matched tag rank, descending;
  - otherwise: `year_desc`.
- **`DiscoveryPage`** carries:
  - `items: Vec<LensItem>`, `has_more`, `next_cursor`, and `total_estimate: Option<u64>` (first page only, exact count when ≤ 10 000, otherwise `None`);
  - `applied_lens: AppliedLens { preset, query, effective_sort }`.
- **`LensItem`.** Work id, `media_id` (from the legacy bridge key or TMDb/IMDb alias, so the TV can open the existing `/api/v1/media/{id}`), kind, domain, title, year, runtime, episode count, status, artwork, season, season year, next airing (epoch seconds and episode), and up to 5 `tags`. Spoiler tags are never included unless `exclude_spoilers=false`.
- **Cursor.** `lc1.<b64url(json{fp, sort, phase, key, id})>`. `fp` is a 64-bit fingerprint of the normalized query with `cursor` and `limit` removed, so a cursor replayed against a different lens is a 400 `cursor does not match this lens`. A cursor is deterministic and unsigned, and tampering is harmless: every value it carries is a bound parameter and only moves the keyset start.

### Storage (`velvet-db/src/lenses.rs`, lens-owned, created idempotently on open)

- **`work_schedule`**: `(work_id PK → works ON DELETE CASCADE, season TEXT, season_year INTEGER, next_airing_at INTEGER, next_episode INTEGER, updated_at TEXT)`. These are frequently changing airing facts, so a weekly next-airing refresh never rewrites a `works` row. Indexes are `(season_year, season, work_id)` and `(next_airing_at, work_id) WHERE next_airing_at IS NOT NULL`. API: `upsert_work_schedules(&[WorkSchedule])` (chunked fixed-shape upserts, one transaction), `work_schedule(work_id)`, and `clear_work_schedule(work_id)`.
- **Lens indexes on `works`.** Partition-ordered and covering for the keyset columns:
  - `idx_works_lens_year (domain, entity_kind, year, work_id)`
  - `idx_works_lens_title (domain, entity_kind, sort_title, work_id)`
  - `idx_works_lens_updated (domain, entity_kind, updated_at, work_id)`
  - `idx_works_lens_runtime (domain, entity_kind, runtime_mins, work_id)`
  - `idx_works_lens_status (status, work_id) WHERE status IS NOT NULL`

  These are only new indexes, with no column change to Foundation 1's table, so no 3A overlap. Works writes are rare (catalog sync), so the write amplification is acceptable.
- **Read-only from Foundation 1.** `work_tags`, `entity_edges`, `entity_aliases`, and `works` are only read. Studio and person credits use the existing `idx_entity_edges_dst` and the edge PK, and tags use `idx_work_tags_slug_rank` plus the `(work_id, tag_slug)` PK.

### Compiler (two plans, picked statically)

Probing Turso 0.8.4's planner (recorded in the tests) settled four facts:

- Row-value or `OR` keysets don't become range seeks: only a leading-column equality is used.
- A correlated `EXISTS` on `work_tags` with a spoiler predicate picks the slug index and degrades to O(works × tag hits).
- `IN (subquery)` and joins driven from `work_tags` or `entity_edges` use their indexes plus a PK probe.
- `ORDER BY` over a filtered driver adds a sorter.

So:

**Plan A: partition merge (no set predicates).**
- **Partitions** are the requested (domain × entity_kind) pairs: `domain` or all three, times `formats` or all nine.
- **One statement per partition.** Each partition runs a single `prepare_cached` statement over the matching lens index: `WHERE domain=?1 AND entity_kind=?2 AND <seekable keyset> AND <residuals> ORDER BY <col> <dir>, work_id <dir> LIMIT n+1`. The keyset is written as `col <op>= ?k AND (col <op> ?k OR work_id <op> ?id)`, so the leading bound is a range seek.
- **Residuals** are `year`, `runtime`, `status`, and `max_episodes` checks.
- **NULL sort keys** (year, runtime) always sort **last**. Each partition runs a non-null phase, then a NULL phase ordered by `work_id`, and the cursor's `phase` resumes the right one.
- **Merge.** A k-way merge in Rust takes `n` and sets `has_more`.
- **Cost:** O(partitions × n) index reads. That's at most 27 seeks, and in practice about 8 non-empty partitions. There's no sorter and no table scan.

**Plan B: set driver (any of tags, studio, person, season or season year, airing status, or the `next_airing` sort).**
- **Driver.** The most specific predicate drives the candidate set, using a static priority with a documented rationale: `person_id` → `studio_id` → `season(+year)` → `tags_all` → `tags_any` → `airing_status` → `next_airing`. The driver comes from its own index.
- **Probing the rest:**
  - Other set predicates become **joins or `IN` lists on primary keys**. `tags_all` and `tags_any` probes go through the `(work_id, tag_slug)` PK, so the bad correlated-`EXISTS` plan never appears.
  - `tags_exclude` is a `NOT EXISTS` on the PK (Turso plans this one correctly).
- **Order.** Results are ordered by the effective sort with the same keyset and NULL phases, plus a sorter over the candidates, then `LIMIT n+1`.
- **Cost:** O(candidates of the driver). Drivers are selective by construction: one person's credits, one studio, one season, one tag.
- **`next_airing`** lists only works with a known next airing, soonest first. The driver is the partial schedule index, which is index-ordered with no sorter when it's the sole set predicate.

**Spoilers.** With `exclude_spoilers=true` (the default), spoiler-flagged tag rows are invisible everywhere. Positive filters, exclusions, relevance rank, and item `tags` all read only `is_spoiler = 0`, so a lens behaves exactly as it would on a database with no spoiler rows. Exclusion ignores `min_tag_rank`: any visible rank excludes.

**Presets** (static, listed by `GET /api/v1/discovery/lenses`):

| Preset | Vertical | Lens |
| :--- | :--- | :--- |
| `under_95_min` | Movie | domain movie · formats [movie] · max runtime 95 · year_desc |
| `miniseries` | TV | domain tv · formats [series] · max episodes 13 · year_desc |
| `seasonal_anime` | Anime | domain anime · formats [cour, ona, short] · season + season year (default: the current season from `now`) · title_asc |
| `currently_airing` | Anime | domain anime · airing status releasing · next_airing |
| `anime_films` | Anime | domain anime · formats [movie] · year_desc |
| `anime_ova_ona` | Anime | domain anime · formats [ova, ona, special] · year_desc |

Studio, person, tag-rank, and format lenses are arbitrary parameters on any preset or none, for example `?preset=seasonal_anime&studio_id=anilist:studio:569&min_tag_rank=60&tags_all=mecha`.

### HTTP (`velvet-brain/src/lenses.rs` + route lines in `http.rs`)

- **`GET /api/v1/discovery`**
  - With an empty query string: the legacy `DiscoveryCatalog`, byte-identical (a test pins the JSON).
  - With any query string: lens parameters, strictly parsed. An unknown parameter is a 400. Returns `DiscoveryPage`.
- **`POST /api/v1/discovery`.** A `LensParams` / `LensQuery` JSON body, returning `DiscoveryPage`.
- **`GET /api/v1/discovery/lenses`.** Preset descriptors.
- **Auth and errors.** The same auth layer as the other `/api/v1` routes. `LensError` maps to 400 with its fixed text; a database failure is a 503 with fixed text.

---

## Verification plan

- **WIT**
  - v1 file SHA pinned.
  - `wasm-tools validate` on every component, with sizes recorded below.
  - A Rust test asserts the v2 `external-ids` field set equals Foundation 1's alias namespace list.
- **Host** (`tests/plugin_host.rs` + unit tests)
  - The v1 suite runs unchanged, plus v1 and v2 loaded side by side in one host.
  - v2 debrid: typed states, `inspect` with zero mutating requests in the transport log, exact selectors, account-hash paging, typed errors, and metering counts.
  - Read-only refusal via `debrid-v2-probe`.
  - Evidence: cursor seal / tamper / cross-plugin replay, `ETag` → `304`, capability gating, and variant/op mismatch drops.
  - v2 scraper: key preference and `size-scope` mapping.
  - Retained heap after 100 v2 calls < 1 MiB.
- **Addons:** prefix parsing (top-level, per-resource, string resources, the default), target selection (`kitsu:` when IMDb is absent), the cache (single-flight, TTL, URL change), the hostile manifest memory case, and the unchanged URL-redaction log test.
- **Lenses**
  - Every plan shape has an `EXPLAIN QUERY PLAN` assertion with no `SCAN <table>` lacking `USING … INDEX`, and no sorter on Plan A.
  - Keyset walk equals the full ordered result: no gaps or duplicates, NULL phases included, page sizes 1/7/24/100, every sort, both plans.
  - Spoiler invisibility, the preset golden queries, and a cursor/lens mismatch.
  - Release perf on 5,000 works (tags, edges, schedules), p95 < 5 ms per page, gated by `VELVET_PERF_GATES`.
- **HTTP:** a legacy-catalog byte pin, GET/POST round trips with cursors, 400 texts, auth required, and `/home` / `/media` / `/series` unchanged (existing tests).
- **Gates, all unpiped:** `./scripts/verify.sh --tier2`, `./scripts/verify.sh --perf`, `cargo clippy --workspace --all-targets -- -D warnings`, and `git merge-tree --write-tree origin/master HEAD`.

## Questions for reviewers

1. **Seal or pass through?** Is sealing evidence cursors in the host (stateless HMAC, per-boot key) preferable to passing guest cursors through unsigned?
2. **`episode` placement.** Is moving `episode` out of `title-query` onto `scrape-query` acceptable, given the single-coordinate argument?
3. **PM `directdl` in read-only mode.** Is `POST /api/transfer/directdl` acceptable for Premiumize, given that it's cache-only and doesn't add a transfer?
4. **Plan A partitions.** Is the 27-seek bound acceptable versus adding `(domain, <sort>, work_id)` indexes and treating formats as a residual?
5. **Addon subtitles.** Is shipping the subtitle fetch path as a follow-up acceptable, given that addon subtitle URLs can embed config?

## Triad sign-offs and measurements

_Pending._
