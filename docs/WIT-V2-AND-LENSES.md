# WIT v2, Addon `idPrefixes`, and Declarative Lenses

This specification covers three additive capabilities built on Velvet's plugin host, custom addon scraper, and canonical [works graph](WORK-IDENTITY.md) without breaking existing v1 integrations:

- **Part A: `velvet:provider@0.2.0`.** A second WIT package alongside the frozen `@0.1.0`, a deterministic dual-version Wasmtime loader, and v2 evidence/scraper/debrid components. v2 provides typed cache truth, non-mutating inventory inspection, exact file selection with host-verified identity, account hashes, opaque host-owned cursors, conditional requests, and per-request metering under prepaid allowances.
- **Part B: Stremio addon `idPrefixes` and addon subtitles.** Custom addons are scraped using whatever `(type, id)` pairs their manifest declares (`kitsu:`, `tmdb:`, `tt`), and addon subtitles work end to end with full credential redaction.
- **Part C: Declarative Lenses.** A typed `LensQuery`, a bounded index-pinned executor over the `works` graph, authenticated keyset cursors, an atomic evidence import pipeline, and `POST|GET /api/v1/discovery`.

## Invariants

1. **v1 is frozen.** `wit/velvet-provider.wit` is byte-for-byte unchanged, and a test pins its SHA-256. Core ships three bundled plugins (`tmdb` and `trakt` on v1; `anilist` on v2), while optional scraper and debrid components (including v2 Real-Debrid and Premiumize) live in the separate MIT-licensed [`getvelvet/provider-pack`](https://github.com/getvelvet/provider-pack) repository. Deterministic v1 and v2 host fixtures (`plugins/dist-test/`) keep both ABIs covered in CI. v1 host policy and route tables remain unchanged.
2. **Secrets never enter guest memory.**
   - **What's guaranteed:** the host never writes a configured secret into guest memory, and it scrubs literal, form-encoded, and escape-encoded (`%XX`, JSON `\uXXXX` including UTF-16 surrogate pairs, and standard JSON escapes `\/`, `\\`, `\"`, `\b`, `\f`, `\n`, `\r`, `\t`) echoes from every response field handed back (status, headers, body, `etag`, `last-modified`, redirect `location`). All derived fields are extracted from the already-redacted response. Scrubbing uses longest-first matching, supports non-ASCII secret values, runs in bounded scratch space (one copy-on-first-match pass per secret with no position list), and enforces the response cap after scrubbing.
   - **Trust boundary:** upstream APIs are trusted not to return credentials in arbitrary custom encodings, and the plugin directory (brain-owned, operator-installed) is trusted for plugin identity.
   - **v2 is stricter:** a v2 plugin may only use the credential slot whose name equals its own plugin id (see A2), and every v2 injected secret (including auxiliary credentials such as Trakt's OAuth bearer) must be at least 8 bytes of `[A-Za-z0-9._-]`.
3. **No speculative account mutation.** v2 `check-cache`, `inspect`, and `account-hashes` run in a **read-only call mode** fixed at `Store` creation, before instantiation. Every request in read-only mode (credentialed or not) must be `GET` or `HEAD`, carry no body, and (when credentialed) match an **exact** read-only route pattern with validated segments and query keys/values. Only `resolve` may mutate, and the brain calls it only for a real play. v2 never auto-follows redirects: every hop is a new, fully authorized, metered request.
4. **The sandbox is bounded at lift time, not after.** Every v2 guest call runs with a per-call Wasmtime **hostcall-lift allowance**, `Store::set_hostcall_fuel(4 MiB)`. Wasmtime copies it into every `LiftContext`, including export results, and charges each lifted list (native element size) and string (encoded guest bytes) *before* allocating. v1 stores keep Wasmtime's 128 MiB default so existing v1 calls do not trap. The 4 MiB figure is an allowance, not a measured peak. The other limits remain in force:
   - one memory (128 MiB), table and instance caps, and epoch preemption;
   - a 64-fetch budget (v1), and per-op prepaid allowances in v2;
   - caps on every nested collection.

   Retained heap after repeated v2 calls is gated at `0.00 MiB` (under 5 KiB of growth over 100 calls).
5. **Bounded lens work.** Every lens statement pins its index with `INDEXED BY`. `EXPLAIN QUERY PLAN` tests assert the **bound columns** of each seek (not just the absence of `SCAN`) and count rows visited. Each request has a hard visit budget. Turso 0.8.4 rules apply: no `fts5`, no `MAX(id)`, `prepare_cached` only for fixed-shape SQL, and `lock_conn` everywhere.
6. **Backward-compatible HTTP.** `GET /api/v1/discovery` with no query string, or an empty one (`?`), delegates to the legacy handler and returns the byte-identical `DiscoveryCatalog` (pinned by a router-level test including `Content-Type`). `/api/v1/home`, `/api/v1/media/{id}`, and `/api/v1/series/{tmdb_id}` are unchanged.

---

## Part A: `velvet:provider@0.2.0`

### A0. Files and parsing

`wit/velvet-provider-v2.wit` declares `package velvet:provider@0.2.0`. Because a WIT directory resolves as one package, every consumer names a file explicitly:

- `bindings.rs`: `path: "../../wit/velvet-provider.wit"` and `"../../wit/velvet-provider-v2.wit"`.
- `plugins/build.sh`: the per-ABI `wit_file`.

### A1. `http` (v2)

- **`request`** = `{ method: enum(get|head|post|put|patch|delete), url, headers, body, auth-slot, timeout-ms, conditional: option<{if-none-match, if-modified-since}>, op: op-tag }`.
  - **`op` is required** so metering classifies every request (`other` exists for unclassified calls).
- **Headers.** v2 accepts only a **positive allowlist**: `accept`, `accept-language`, `content-type`. At most 16 headers, each value ≤ 1 KiB, visible ASCII. Anything else (including `authorization`, method overrides, and `if-*`) is dropped.
- **`conditional`** is allowed on `GET`/`HEAD` only (an empty `conditional` is treated as unconditional):
  - `if-none-match` must be 1..=256 bytes of visible ASCII in strong or weak entity-tag syntax (`"…"`, `W/"…"`, or a comma list of those);
  - `if-modified-since` must parse as an IMF-fixdate.

  An invalid value is a request error, never silently forwarded. The host builds those headers itself.
- **`response`** = `{ status, headers, body, etag, last-modified, not-modified }`.
  - `etag` and `last-modified` come from the **redacted** headers, re-validated with the same rules.
  - `not-modified` is true only for `304` on a conditional request, and the body is forced empty.
  - A 3xx is returned to the guest as-is, with `location` redacted; it is never followed.
- **Transport isolation.** The v2 dispatch client disables environment proxies (`no_proxy`), redirects, and automatic protocol-NACK retries (`reqwest::retry::never()`), so one dispatch is always one network attempt through the public-only DNS resolver.

### A2. Credentials and call modes

- **v2 slot grant.** The slot must be a known slot, the plugin's world must grant the slot's role, and **the slot name must equal the plugin id** (`realdebrid` → `realdebrid`). A v2 debrid plugin cannot request another provider's key. v1 keeps its role-based rule.
- **Duplicate ids** resolve deterministically (A6), so the id → slot binding is unambiguous.
- **Call modes.** `CallMode` is set on `PluginState` when the `Store` is created, before instantiation:

| Mode | Used by | Network | Credentialed requests |
| :--- | :--- | :--- | :--- |
| `Init` | `meta`, `capabilities`, `accepted-keys` at load | none (empty allowlist) | refused |
| `ReadOnly(allowance)` | `check-cache`, `inspect`, `account-hashes` | allowlist + SSRF | `GET`/`HEAD`, no body, exact `READ_ONLY_ROUTES` |
| `Mutating(allowance)` | `resolve` | allowlist + SSRF | slot routes (v2 table) |
| `Standard` | evidence, scrape | allowlist + SSRF, 64 fetches | slot routes (v2 table) |

- **Read-only covers every request.** In `ReadOnly` mode every request, credentialed or not, must be `GET` / `HEAD` with no body. Query keys **and values** are validated (counts, bounded repeats, info-hash syntax).
- **Exact route patterns.** v2 route tables use `RouteMatch::{Exact, Prefix, Pattern}` with segment validators. `GET /rest/1.0/torrents` is **Exact** (it does not open the subtree). `READ_ONLY_ROUTES` (v2 only):
  - `realdebrid`:
    - `GET /rest/1.0/torrents` (query keys ⊆ `page, limit`)
    - `GET /rest/1.0/torrents/info/{id}` (id `[A-Za-z0-9]{1,64}`)
    - `GET /rest/1.0/torrents/instantAvailability/{h}(/{h}){0,99}` (each `h` hex-40 or base32-32)
    - `GET /rest/1.0/user`
  - `premiumize`: `GET /api/cache/check` (query keys ⊆ `items[]`).
  - `torbox`: `GET /v1/api/torrents/checkcached`, `GET /v1/api/torrents/mylist`.
  - `alldebrid`: `GET /v4/magnet/status`, `GET /v4/user`.
- **Premiumize `directdl` is excluded from read-only.** Because Premiumize documents `directdl` as link generation, read-only calls stay GET-only and Premiumize advertises no `inspect`. Premiumize cache checks use `GET /api/cache/check` with `items[]` query parameters.
- **Credential charset and minimum length.** Every v2 injected secret must be at least 8 bytes of `[A-Za-z0-9._-]`; shorter or non-matching credentials are refused for v2.
- **New v2-only routes.** The v2 credential tables add `GET /rest/1.0/torrents` (Exact). v1 tables are unchanged.

### A3. Allowances, metering, and typed failures

- **Prepaid allowances are the request caps.** The brain prepays tokens before a call via `DebridBudgetPool::acquire` (see [`BYTE-TRUTH.md`](BYTE-TRUTH.md#4-debrid-budget-pool-and-cache-oracle)). The host enforces a per-call request allowance **equal to what was prepaid**, admitting each request at dispatch. A request beyond the allowance is refused before it reaches the network and counted as `refused`. There is no post-call debt, and concurrent calls cannot overspend.

| Call | Allowance (= prepaid tokens) |
| :--- | :--- |
| `check-cache(n)` | `velvet_plugins::check_cache_allowance(n) = min(1 + n/40, 10)` (delegated from `oracle::check_cost`) |
| `inspect` | 4 |
| `account-hashes` | 1 per page (Background priority) |
| `resolve` | `PluginHost::resolve_allowance(provider)`: v1 → 5, v2 `realdebrid` → 7 (account-ref probe + 5 add-flow requests + `DELETE` cleanup, at 2.5 s/req = 17.5 s < 20 s), v2 `premiumize` → 2, other v2 → 7 |

- **Execution-only resolve deadlines.** Queueing for a guest-call slot is bounded separately (10 s, refused before anything is sent); the 20 s resolve window belongs entirely to execution so Real-Debrid's worst-case cleanup always fits.
- **`CallMeter` and settlement.** Atomic counters survive traps and cancellation (requests by `op`, `refused`, `not_modified`, rate-limit signals) and cover both v1 and v2 calls (`DebridCacheCheck.meters`, `DebridResolveOutcome.meter`, and v1 fallbacks in `resolve_debrid_on`). Permits settle through a one-shot `BudgetPermit::settle(used)` (including `resolve_debrid_metered`), refunding `reserved - used` only to the buckets charged, clamped to `burst`. Cooldowns are always installed *before* settling a permit so queued waiters for a cooling provider are not woken prematurely.
- **Rate limits and backoff.**
  - `Retry-After` (delta-seconds or IMF-fixdate, clamped to 1 s..=10 min) is read **host-side** from every 429/503 response and fills a guest's `rate-limited(none)` for debrid and evidence providers alike.
  - Status and headers are reported to the calling guest's meter via a task-local observer as soon as headers arrive, and callers' outer guards add 1.5 s above a request's own timeout. Even if a 429/503 body is oversized, broken, or stalled (bounded at 1 s read, returning empty body), or a whole-call deadline cancels the call mid-body, the backoff signal is preserved.
  - Backoff is driven by the upstream meter flag (429 or 503 with `Retry-After`) across cache checks, resolves, and account refreshes, with precedence: upstream header → typed delay → v1 worded wait (case-insensitive) → default (30 s). Guests return `rate-limited` when nothing was answered yet and preserve partial answers if a later chunk is rate-limited.
  - After an upstream rate limit, the host refuses every further request from that call except an authenticated `DELETE` labelled cleanup for a record created by that same call (`CREATED_RECORDS`, e.g. Real-Debrid `addMagnet`).
- **`DebridFailure`** = `NotCached | NoMatchingFile | RateLimited { retry_after: Option<Duration> } | AuthFailed | Unsupported | Upstream(String) | Host(String)`.
  - `retry_after` is clamped to 1..=600 s.
  - `Upstream` is capped at 512 bytes and redacted.
  - `Host` covers traps, timeouts, policy refusals, and fuel exhaustion.
- **Typed check outcomes.** `DebridCacheCheck.outcomes: Vec<(String, Result<Vec<CacheAnswer>, DebridFailure>)>`.
- **Legacy string paths keep their exact wording** whenever a v2 failure flows through `resolve_debrid`'s `anyhow` error (carrying per-attempt `retry after N s` when rate-limited, parsed by `velvet_plugins::retry_after_from_message`):

| Failure | Wording |
| :--- | :--- |
| `NotCached` | `{id}: torrent is not cached` (`is_definitive_miss`) |
| `NoMatchingFile` | `{id}: no file matches the requested episode`, or `{id}: no playable video file in torrent` for `best` (anime retry chain) |
| `RateLimited` | `{id}: rate limited (HTTP 429)` (`is_rate_limited`) |
| `AuthFailed` | `{id}: authentication failed` |

### A4. Cache truth and account inventory (kept separate)

- **Durable cache rows are provider-global truth.** `debrid_cache_state` rows come only from check-cache answers and non-account-scoped resolve outcomes, never from account-only inventory. `CacheAnswer::Unavailable` is persisted (30 min) **only** from an authoritative, successful, cardinality-checked answer about that specific hash:
  - Any v2 provider's typed `unavailable` is persisted; a legacy v1 `false` maps to `unknown` and is never persisted.
  - **Real-Debrid never emits `unavailable`** (its public `instantAvailability` endpoint is unavailable, so empty/disabled answers map to `unknown`).
  - **Premiumize** `/api/cache/check` `status=success` with `response.len() == chunk.len()` maps `false` → `unavailable`; missing or malformed answers map to `unknown`.
  - `Pending` and `Unknown` are never stored. Newest-wins and `invalidate_ready`'s tombstone remain unchanged, and a later `ready` supersedes a negative.
- **Per-provider ask and hash spellings.** `check_cached` asks each provider only for hashes *that provider* has no fresh row for. `normalize_hash` preserves the caller's lowercased spelling for persisted rows (`release_facts`, outcomes, `debrid_cache_state`) and v1 plugins, while v2 calls and the in-memory account snapshot/ref maps canonicalize base32 and hex to lowercase 40-char hex.
- **Account inventory (`AccountSnapshot`)** lives in memory in `PreflightService`, one per provider:
  - **Generation-fenced.** Bound to `PluginHost::credential_generation()`, dropped on credential change. Each page is only dispatched and published when the store's generation matches the generation the cursor started under; rotation stops a refresh before spending further budget.
  - **Positive-only & bounded.** Absence proves nothing; capped at 50,000 canonical hex hashes per provider; not served once its last completed sweep is older than 30 min.
  - **Expiry and eviction.** Pages accumulate into a staging set swapped in only on sweep completion so removed torrents retire. A failed play (`NotCached`, `NoMatchingFile` on an exact selector, or a fresh `unknown` tombstone newer than the snapshot entry) synchronously evicts that `(provider, hash)` under the failing resolve's generation and fences against in-flight sweeps. A resolve that sent no request or was rate-limited evicts nothing.
  - **Off-path refresh.** Triggered from `check_cached` when older than 10 min on a detached, single-flight task (never awaited), Background priority, at most 3 pages per tick with a continuation cursor, and 2 min failure backoff. Foreground checks consult the snapshot before `plan()`.
- **Account refs.** Real-Debrid `account-hashes` returns an `account-ref` (RD torrent id, ≤ 128 bytes printable ASCII). The host keeps a bounded `(provider, generation) → hash → ref` LRU map (16,384 entries) with generation-ordered insertion and retirement. `resolve` looks up refs under the store's generation; `ResolvedPlayback.account_scoped` is set whenever a resolve used an account ref so the play path does not record provider-global `mark_ready`.
- **Premiumize** advertises no `account-hashes` (its transfer list has no documented info-hash field).

### A5. File identity

- **`file-idx` is `option<u32>` and, when present, always 0-based torrent order (normative in the WIT).** `provider-file-id` is the provider's native opaque id:
  - **Real-Debrid:** reports `file-idx = none` in `inventory-file` and `selected-file`; `provider-file-id` is the decimal RD file id. RD's `id − 1` mapping remains a heuristic for scraper `fileIdx` hints only.
  - **Premiumize:** reports `file-idx = none`; `provider-file-id` is the in-torrent path.
- **Exact selection fails closed.** `exact(exact-file { file-idx?, provider-file-id?, file-path?, byte-length? })` requires at least one id and never falls back to heuristics:
  - Never-honourable exact selectors (`file-idx` on RD/Premiumize; RD without both `provider-file-id` and `file-path`) are refused up front with `unsupported` before any network request. (A byte length alone cannot distinguish two equally sized files after RD reassigns file ids on a new torrent record; `byte-length` stays an optional extra cross-check.)
  - `selected-file` carries `file-path` (in-torrent, no leading `/`). The host verifies every set field in the exact selector against the plugin's `selected-file`; any mismatch is rejected and never played.
- **Verified account-ref fast path.** Real-Debrid uses the referenced torrent only when its hash matches the requested hash, it has **exactly one** selected file matching the target, and it has **exactly one** link. A failed unrestrict on the account's own link returns directly (without falling through to `addMagnet`), and the host forgets the ref after any non-rate-limit failure.
- **Expiry in the memo.** `ResolveMemo` honours `ResolvedPlayback.expires_at_epoch`, reusing a result for at most `min(120 s, expiry − 60 s)`.
- **Bounded inventory.** `torrent-inventory` carries `complete: bool` so partial views (one availability variant, or a host cap of 2,048 files) are flagged explicitly.

### A6. Deterministic loader

- **Exports.** v2 and mixed components must export exactly **one** `velvet:provider/*-provider@{0.1.x|0.2.x}` interface, or they are rejected. v1-only components retain the historical precedence (catalog → scraper → debrid) when exporting multiple interfaces.
- **Same-version imports.** A component's `velvet:provider/*` imports must all match its export's version (a component cannot mix `http@0.1.0` and `http@0.2.0`).
- **Duplicate ids:** only components that complete initialization (`meta` and capability probes) compete. The higher ABI wins; within one ABI, the first by sorted filename wins and others are skipped with a warning. v2 metadata limits (id length, 64 hosts, role deduplication, name/version caps) apply to v2 components only.
- **Linker & probes.** One linker registers `http` and `types` for each version once. `capabilities()` and `accepted-keys()` run once at load in the `Init` store and are cached on `LoadedPlugin`.

### A7. Cursors and ETag handles (evidence)

- **Host-side handle store.** Cursors (`ec_<32 hex>`) and ETag validators (`et_<32 hex>`) come from a bounded host store (4,096 entries, 30 min TTL, LRU eviction) backed by `getrandom`. Clients never see guest or upstream tokens.
- **Bindings.** Each handle binds `{ abi, plugin id, component digest (SHA-256 prefix), credential generation, op, sha256(canonical op args, page excluded), guest token }`. ETag handles additionally bind the page's cursor handle and effective page size so a caller can only validate the exact same page.
- **Generation snapshot.** Each `Store` captures credentials and `credential_generation` together; publication under a stale generation is dropped.
- **Verification & reuse.** Mismatched or expired handles fail with the fixed error `cursor expired or does not match this request`. Valid handles remain reusable until expiry so page retries work.
- **Page validation.** `not-modified` requires empty `items`, `has-more=false`, and no cursor; `has-more` requires `next-cursor` (≤ 1 KiB printable ASCII); `!has-more` drops any cursor; items whose variant does not match the op are dropped; unadvertised ops are refused without a call.

### A8. Interfaces (`wit/velvet-provider-v2.wit` is normative)

- **`types`.** `external-ids` carries the canonical work namespaces plus `others: list<other-id>` (`[a-z0-9_]{1,32}`), including Wikidata `work` alias kinds, so new providers do not require an ABI release. `episode-ref` and `plugin-meta` are unchanged.
- **`evidence-provider`.** Returns typed evidence in a `page-result` (`lookup-work`, `search`, `read-lens`, `credits`, `relations`, `changes`; the lookup export is named `lookup-work` to avoid colliding with a local in Wasmtime 51's `bindgen!` output).
  - **Work fields (`work-assertion`):** `kind: entity-kind`, `domain`, titles by kind, `aliases: list<alias-assertion {namespace, kind, id, span, confidence}>`, spoiler-flagged ranked tags, `status`, `season`/`season-year`, `next-airing-at`, `next-airing-episode`, artwork, overview, and genres.
  - **Credits and relations:** `credits`, `relations`, and `change-assertion` carry `kind: option<media-kind>` (since TMDb/Trakt movie and TV ids collide), and name targets through `work-ref { primary: alias-assertion, corroborating: external-ids, kind }`. Credit roles and relation kinds map 1:1 onto `EdgeKind` with fixed directions (see C6).
  - **Typed errors:** `variant provider-error { not-found, rate-limited(option<u32>), auth-failed, unsupported, upstream(string) }`.
  - **`read-lens`:** `lens` is validated host-side as `[a-z0-9:_-]{1,64}`.
- **`scraper-provider`.**
  - `scrape-key` = `imdb | tmdb | tvdb | anilist | mal | kitsu | anidb | title-query`, plus `accepted-keys()`.
  - `scrape-query` = `{ keys, kind, episode: option<episode-ref>, relative-episode: option<u32>, absolute-episode: option<u32> }` — one coordinate set per query so ids and titles cannot disagree.
  - `raw-stream` adds `size-scope`, `release-group`, `sub-langs`, `curation-hint`, and `matched-key`.
  - **Rank size:** `file` → bytes, `pack` → none, `unknown` → bytes for movies and none for episodes (matching v1).
- **`debrid-provider`.** `check-cache`, `inspect`, and `account-hashes(cursor)` are read-only; `resolve(info-hash, file-selector, account-ref)` is the sole mutating call; `capabilities()` advertises `inspect` / `account-hashes`; errors use `debrid-error`.

### A9. Nested caps (host-enforced after lift; lift fuel bounds the lift itself)

| Field | Cap |
| :--- | :--- |
| Page items | 500 |
| `titles` | 32 |
| `tags` | 64 |
| `aliases` | 16 |
| `genres` | 32 |
| `sub-langs` | 32 |
| `sources` | 16 |
| Inventory files | 2,048 (with `complete=false` when truncated) |
| `hash-page.hashes` | 1,000 |
| `resolved-file.headers` | 32 |
| `scrape-query.keys` | 8 |
| `title-query.titles` | 8 |
| Strings | 32 KiB |
| URLs | dropped when oversized |

### A10. MoonBit components (`plugins/`)

- **ABI-split `common/`.** `json`, `text`, and `files` stay at the top level; `common/v1/` holds v1 HTTP and Stremio helpers; `common/v2/http.mbt` is the v2 HTTP wrapper.
- **`plugins/build.sh`** specifies an ABI column (`v1` or `v2`) per plugin, stages only `common/*.mbt`, `common/<abi>/*.mbt`, and `common/moon.pkg`, fingerprints only that ABI's WIT file, and checks per-plugin Wasm size budgets on cached builds as well.
- **Core vs. companion pack:**
  - Core (`plugins/`) ships `tmdb` (v1), `trakt` (v1), and `anilist` (v2 `evidence-plugin`), plus deterministic v1/v2 fixtures in `plugins/dist-test/` (`evidence-v2`, `scraper-v2`, `debrid-v2-probe`, `debrid-v1-fixture`, `debrid-v1-legacy`, `debrid-v2-fixture`, `debrid-v2-pin`, `scraper-v1-fixture`, `sandbox-probe`, `spin`).
  - Optional scraper and debrid plugins (including v2 `realdebrid` and `premiumize`, plus `seadex`, `nyaa`, etc.) live in [`getvelvet/provider-pack`](https://github.com/getvelvet/provider-pack):
    - **Real-Debrid v2:** `check-cache` (`ready`/`unknown`), read-only `inspect` (`/torrents` ≤ 2 pages + `torrents/info`, fallback `instantAvailability` with `complete=false`), `account-hashes` paged via `X-Total-Count`, and `resolve` (verified account-ref fast path or add flow with exact `provider-file-id` + `file-path` or heuristic selection). Size budget ≤ 133,000 B.
    - **Premiumize v2:** `check-cache` (`ready`/`unavailable`/`unknown`), no `inspect`/`account-hashes` (`unsupported`), and `resolve` via `directdl` (exact by path or heuristic). Size budget ≤ 118,394 B.

---

## Part B: Stremio addon `idPrefixes` and addon subtitles

### B1. Manifest capabilities

- **Bounded decoding.** The streaming decoder collects top-level `types` and `idPrefixes` and all `resources` entries, resolving inheritance only after the object ends so arbitrary JSON key order works.
- **Per-resource clauses (never cross-clause unions).** Each resource (`stream`, `subtitles`) stores `Vec<ResourceRule>` (at most 16 rules), each `(types, prefixes)` after top-level inheritance. A `(type, id)` candidate matches only if a **single** rule accepts both `type` and `id` (so `[{movie, tt}, {anime, kitsu:}]` never admits `(anime, tt…)`).
- **Effective prefixes:**
  - `Omitted` or `Malformed` (including a long-form entry with no `idPrefixes` anywhere) narrows to `["tt"]`.
  - An **explicit `[]` matches nothing**, matching Stremio core semantics.
  - Each prefix is 1..=32 visible ASCII bytes.
- **Subtitle-only addons are valid.** `probe_manifest` accepts manifests declaring `stream` **or** `subtitles`. Scrapes skip addons without `stream`, and subtitle lookups skip addons without `subtitles`.

### B2. Manifest cache (stale-while-revalidate)

- **Keys and lifetimes.** Keyed by `(addon id, normalized secret URL, scope)`:
  - Positive answers live 6 h (last good entry kept through transient failures).
  - Failures with no good entry cache as `tt`-only for 5 min.
  - A late refresh never repopulates an addon that has since been removed or changed.
- **Single-flight & triggers.** Fetches run on a **detached task** so one caller's timeout never aborts another. Configured probes, scrapes, and subtitle lookups all trigger detached refreshes when stale (including cold IMDb targets that also carry TMDb or anime ids, so `tmdb:`-only addons are learned without a separate probe; only a target whose sole id is IMDb skips cold fetching). Unconfigured `probe_addon_url` calls never write to the cache.
- **Waiting & size cap.** An IMDb target never waits on cold caps; a non-IMDb target with no caps waits at most `min(1.5 s, addon timeout / 3)`. Manifests are capped at 1 MiB while streaming via `HttpTransport::send_capped(req, max)`.

### B3. Targets, coordinates, and play numbering

- **`ScrapeTarget`** (`crates/velvet-plugins/src/target.rs`) holds `{ ids: ExternalIds, anime: AnimeIds { kitsu, anilist, mal, anidb, tvdb }, kind, title, titles, year, season, episode, tmdb_episode, relative_episode, absolute_episode }`. It feeds v1 scrapers, v2 scrapers (`scrape-query`), and custom addons (`scrape_all` remains a wrapper).
- **Candidate `(type, id)` pairs, in order:**
  - `tt…[:S:E]` (request coordinates)
  - `kitsu:<id>[:rel]`, `anilist:<id>[:rel]`, `mal:<id>[:rel]`, `anidb:<id>[:rel]` (work-relative episode; episode requests never emit bare anime ids)
  - `tmdb:<id>[:S:E]` (`tmdb_episode` coordinates when remapped)

  Candidate types try `series` then `anime` for episodes, and `movie` then `anime` for anime films. The first pair accepted by a rule on the addon's `stream` resource is used (one request per addon). Every id component is validated as digits or `tt` + digits.
- **Bounded work resolution & per-key coordinate rules:**
  - The brain resolves works via `scrape_resolve_work` (one capped indexed read of at most 65 rows on normalized external id, reading at most 64 aliases per work; `Ambiguous`, overflow, or no-match emits no anime ids).
  - `ScrapeTarget.anime` carries only confirmed aliases whose numbering **equals** work-relative numbering (un-spanned, or a span with `ep_start == work_ep_start`, season unset or 1, and `[ep_start, ep_end]` containing the episode). Shifted aliases are withheld rather than mis-numbered; anime keys are also withheld whenever a provider episode is present without `relative_episode`.
  - One coordinate set per query: v1 queries drop a TMDb id whose numbering was remapped for IMDb; v2 `tvdb` is sent only when work-relative matches provider coordinates; a v2 scraper accepting only TMDb receives a TMDb-coordinate query; the remap retry carries TMDb (and matching anime) coordinates with no IMDb id.
- **Play numbering follows the route.** Within each remapped scrape, the host groups routes by canonical info hash and reports torrents found *only* by TMDb-numbered routes (`scrape_all_target_numbered`). The brain records those marks (keyed by canonical hash, bounded at 8,192 marks with LRU refresh on note and removal on clear, noting/clearing per scrape so an IMDb-numbered find in either spelling clears the mark) and selects files at TMDb coordinates when playing marked hashes.
- **Error text.** `AddonError::MissingId` uses the fixed message `"no id this addon accepts"`.

### B4. Addon subtitles and client-visible metadata scrubbing

- **Plugin host search & fetch:**
  - `PluginHost::addon_subtitles(&ScrapeTarget, langs) -> Vec<AddonSubtitle { addon_id, lang, format, ticket }>` fetches `GET <base>/subtitles/<type>/<id>.json` (≤ 100 entries per addon) and keeps every subtitle URL inside a host-side `SubtitleTickets` store (HMAC ids under a per-boot key, 6 h TTL, 4,096 entries, invalidated on addon change/removal).
  - `PluginHost::fetch_addon_subtitle(ticket)` sends `accept: */*`, uses the addon's network scope for same-origin URLs and public `https` only for other hosts (same-origin redirects only, 2 MiB cap via `send_capped`), and keeps expired/unknown/changed tickets (`404`) distinct from upstream fetch errors (`502`).
  - `search_subtitles` runs OpenSubtitles and addon subtitles in parallel (failing independently), serves addon subtitles through `/api/v1/subtitles/file/<token>.<ext>`, and invalidates addon-backed subtitle caches when addons change.
- **Decoded subtitle refusal across rotation.** Every subtitle fetch captures its admitted secret set and ticket after permit admission. Before caching or serving, the brain scans the decoded content (after gzip and UTF-16/CP1252 normalization) with linear Aho-Corasick over both raw bytes and an escape-decoded view against the admitted and current secret sets (including decoded addon URL config segments: percent-decoded values, long `[A-Za-z0-9._-]` tokens, and iterative base64url JSON string values). Cached entries carry a serial and credential generation, re-validating if credentials rotated (up to 3 retries, failing closed on error or match).
- **Client-visible stream & redirect scrubbing.** Every scraped stream title, filename, ticket metadata, and playback redirect target is scrubbed or refused against request-time, consistent addon-snapshot, and current credentials:
  - Oversized fields (over candidate caps) are dropped whole before scrubbing.
  - Scraped hashes are trimmed before the length cap; valid hashes or URLs spelling any credential (case-folded) are dropped.
  - Playback redirect targets spelling any credential (including decoded config values) are refused with `LeaksSecret`, re-checked before caching and on serve.
  - No addon URL or secret appears in any client response or log.

---

## Part C: Declarative Lenses

### C1. Wire contract (`velvet-proto/src/lenses.rs`)

- **`LensQuery`** (normalized query including `max_episodes: Option<u32>` for `miniseries`):
  - **Validation:** `LensParams::resolve()` returns a closed `LensError` with fixed text.
  - **Tags:** slugs `[a-z0-9_-]{1,64}`, at most 16 per list.
  - **Ranges:** `min_tag_rank` 0..=100, `season_year` 1900..=2100, `min_year ≤ max_year`, `max_runtime_mins` 1..=1000, `max_episodes` 1..=10,000, `limit` clamped to 1..=100 (default 24).
  - **Spellings:** `season` is a closed `AnimeSeason` (`WINTER|SPRING|SUMMER|FALL`, case-insensitive) and requires `season_year` (not vice versa); `airing_status` is `WorkStatus` (AniList spellings accepted).
  - **Ids:** `studio_id` and `person_id` are 1..=256 chars.
- **`LensParams`.** All fields optional, plus `preset`. GET lists parse comma-separated values via `StringOrSeq` (empty element is an error); POST takes JSON arrays. Both use `deny_unknown_fields`, and any full `LensQuery` JSON parses as `LensParams`.
- **`LensSort`** and global total order (identical in SQL and Rust):

| Sort | Key | Direction | Tie |
| :--- | :--- | :--- | :--- |
| `year_desc` | `year` | DESC | `work_id` DESC |
| `year_asc` | `year` | ASC | `work_id` ASC |
| `runtime_asc` | `runtime_mins` | ASC | `work_id` ASC |
| `title_asc` | `sort_title` (BINARY = UTF-8 bytewise) | ASC | `work_id` ASC |
| `updated` | `updated_at` | DESC | `work_id` DESC |
| `next_airing` | `next_airing_at` | ASC | `work_id` ASC |
| `relevance` | max visible matched tag rank over `tags_all ∪ tags_any` | DESC | `work_id` ASC |

- **NULL keys** (year, runtime) sort **after** all non-NULL keys in both directions, ordered by `work_id` in the sort's tie direction.
- **`relevance`** resolves to an explicit `effective_sort` echoed in `applied_lens`: the relevance score whenever positive tags exist and a driver fits within the candidate budget; otherwise `year_desc`.
- **`DiscoveryPage`** = `{ items, has_more, next_cursor, total_estimate: Option<u64>, partial: bool, applied_lens: AppliedLens { preset, query, effective_sort } }`. `partial` means the visit budget ended the page early; `has_more` and `next_cursor` continue the walk cleanly.
- **`LensItem`** carries `work_id`, `media_id: Option<String>`, kind, domain, status, up to 5 `tags`, title, year, runtime, episode count, artwork, and airing schedule (`season`, `season_year`, `next_airing_at`, `next_episode`).
  - `media_id` is emitted only when `catalog_items` holds that exact id, resolved from an un-spanned confirmed TMDb alias (by the alias's `entity_kind`: `movie` → `movie:N` even in the anime domain; `tv` → `anime:N`/`series:N` by domain) or the legacy bridge key rewrite. Otherwise it is `None` and clients use `work_id`.

### C2. Storage (`velvet-db/src/lenses.rs`)

- **`work_schedule`** = `(work_id PK → works ON DELETE CASCADE, season, season_year, next_airing_at, next_episode, updated_at)`:
  - `idx_work_schedule_season (season_year, season, work_id)`
  - `idx_work_schedule_next (next_airing_at, work_id) WHERE next_airing_at IS NOT NULL`
- **Lens indexes on `works`, `work_tags`, and `entity_aliases`** (additive only, no column changes):
  - `idx_works_lens_year (domain, entity_kind, year, work_id)`
  - `idx_works_lens_title (domain, entity_kind, sort_title, work_id)`
  - `idx_works_lens_updated (domain, entity_kind, updated_at, work_id)`
  - `idx_works_lens_runtime (domain, entity_kind, runtime_mins, work_id)`
  - `idx_works_lens_status (status, work_id) WHERE status IS NOT NULL`
  - `idx_work_tags_work_rank (work_id, is_spoiler, rank DESC, tag_slug)` (bounded 5-row top-tag hydration)
  - `idx_entity_aliases_work_tmdb ON entity_aliases(work_id) WHERE namespace = 'tmdb' AND state = 'confirmed' AND span_json IS NULL` (`LIMIT 2` `media_id` hydration)
- **Cursor key.** A random 32-byte `lens.cursor_key` persisted once in `brain_kv` so cursors survive restarts.

### C3. The bounded executor

Every statement pins its index with `INDEXED BY` (including `INDEXED BY sqlite_autoindex_work_tags_1` for tag probes and explicit partial-index predicates), and work is bounded in both execution modes:

**Walk (ordered stream, the default):**
- Runs one ordered stream per requested `(domain, entity_kind)` partition (at most 27) over the sort's lens index, or a single stream over `idx_work_schedule_next` for `next_airing`.
- Fetches chunks of 64 rows with exact keyset seeks (equal-key tail → strict range → NULL phase), computing residual predicates (`ok`) in SQL.
- K-way-merges streams in Rust, debiting each chunk up front against a **4,096-row visit budget per request**. When exhausted, returns `partial: true`, `has_more: true`, and a cursor positioned at the last visited row so lock time is strictly bounded regardless of selectivity or page depth.

**Driver (bounded candidate set):**
- Probed in priority order when a set predicate is present: `person_id` → `studio_id` → `season(+year)` → `tags_all` → `tags_any` → `airing_status ∈ {releasing, upcoming, cancelled}`. (`next_airing` always walks the schedule index; `finished` is always a walk residual.)
- All branches of a driver share **one cumulative raw-hit budget of 1,000 rows** capped *before* dedupe/grouping. An overflow sentinel row rejects the driver (never truncating) and falls through to the next driver or Walk.
- One row per work:
  - `person_id`: two pinned queries (`idx_entity_edges_dst` for `work directed_by|written_by|scored_by person`; edge PK for `person acted_in work`), `UNION`-deduped with `CAST(… AS INTEGER)`.
  - `studio_id`: `DISTINCT` over `work produced_by|distributed_by studio` via `idx_entity_edges_dst`.
  - `tags_any`: `GROUP BY work_id` with `MAX(rank)` over visible rows; `tags_all`: PK-joined.
- Membership, ordering, and `total_estimate` (filtered count without the cursor predicate) run under one connection lock as a consistent snapshot. On a Walk plan, `total_estimate` is populated only on the first page when `!has_more`, otherwise `None`.

**Bounded hydration & spoilers:**
- Top-5 tag hydration uses `idx_work_tags_work_rank` (one 5-row seek with `exclude_spoilers=true`, or two 5-row seeks merged in Rust when spoilers are included).
- `media_id` hydration reads only `idx_entity_aliases_legacy_work` (at most 1 row) and `idx_entity_aliases_work_tmdb` (`LIMIT 2`: one row emits, two suppress).
- With `exclude_spoilers=true` (default), spoiler-flagged tag rows are invisible *before* driver membership, exclusions, relevance, counts, and item `tags` (verified by equivalence against a physically spoiler-stripped copy). Tag exclusions ignore `min_tag_rank`.
- **SQL cache hygiene:** `prepare_cached` is used only for fixed-shape statements; dynamic residual combinations use uncached `prepare`.

### C4. Cursor

- **Format:** `lc1.<b64url(payload)>.<b64url(HMAC-SHA256₁₆(key, "lc1" ‖ payload))>`, where `payload = { fp, sort, phase, key, id, frozen_defaults }` and MACs compare in constant time.
- **Order of operations:**
  1. Authenticate the cursor first (`invalid cursor` 400 on tampering).
  2. Substitute frozen season defaults where omitted by the request, and frozen `effective_sort` when requesting `relevance`.
  3. Verify `fp` (64-bit SHA-256 of canonical effective lens, hashing both requested and effective sort plus explicit/frozen defaults, excluding `limit` and `cursor`; mismatch returns `cursor does not match this lens` 400). A `relevance` continuation whose driver no longer fits returns `cursor is stale; restart the lens` 400.
- **Live keyset semantics:** a row whose sort key changes mid-traversal may be skipped or seen twice, but positions never drift by offset.

### C5. Presets (`GET /api/v1/discovery/lenses`)

| Preset | Vertical | Lens |
| :--- | :--- | :--- |
| `under_95_min` | Movie | domain movie · formats [movie] · max runtime 95 · year_desc |
| `miniseries` | TV | domain tv · formats [series] · max episodes 13 · year_desc |
| `seasonal_anime` | Anime | domain anime · formats [cour, ona, short] · season + season_year (default: current season from request clock) · title_asc |
| `currently_airing` | Anime | domain anime · status releasing · next_airing |
| `anime_films` | Anime | domain anime · formats [movie] · year_desc |
| `anime_ova_ona` | Anime | domain anime · formats [ova, ona, special] · year_desc |

Studio, person, tag-rank, and format lenses compose freely on top of any preset or standalone query.

### C6. Evidence import

- **Wire & DB path:** `velvet-proto/src/lenses.rs` defines `WorkEvidence`, `CreditEvidence`, and `RelationEvidence`. `velvet-plugins` lifts WIT v2 `page-result`s into them, and `VelvetDb::import_evidence` (`velvet-db/src/lenses.rs`) / `lenses::import_evidence_page` writes them into the works graph. The bundled `anilist` plugin (`plugins/anilist/`) is the production v2 evidence source, alongside the `evidence-v2` fixture.
- **Exact-span identity:** every asserted id is looked up through `idx_entity_aliases_lookup` with a 33-row raw cap before span filtering (`LIMIT 33`; > 32 raw rows fails closed as ambiguous). Spans compare by canonical meaning (omitted `work-ep-start` equals `1`); spanned ids match only equal spans and un-spanned ids match only `span IS NULL`. Zero matches creates a work (or skips a credit/relation); one updates/attaches; two or more skips as ambiguous.
- **Atomic & bounded writes:**
  - Each work assertion runs in one cancellation-safe transaction (work, aliases, titles, tags, schedule); each credit or relation assertion runs in one transaction.
  - Aliases already held by the matched work (regardless of state or span spelling) are not rewritten; imports retain all asserted identities.
  - Titles are capped at 64 per work; new titles index their own tokens incrementally, and re-normalization rebuilds a work's token index only when a lazy `LIMIT 4097` range probe confirms ≤ 4,096 existing tokens (decided per title independently of language changes).
  - Tags are replaced atomically all-or-nothing only when evidence carries tags and the work holds ≤ 512 tag rows.
  - Schedule rows are replaced; edges and aliases are upserted and imports never delete works.
  - Legacy-owned works keep their identity fields while accepting missing metadata and aliases.
- **Edges:** `<work> directed_by|written_by|scored_by <person:entity-id>`, `<work> produced_by|distributed_by <studio:entity-id>`, `<person> acted_in <work>`. `sequel` reads "target `sequel_to` subject" and `franchise` reads "subject `part_of_franchise` target" (only when target is a franchise work). Credits and relations attach only when `work-ref.primary` resolves to one unique work (corroborating ids can veto conflicts) and never create stub works.

### C7. HTTP (`velvet-brain/src/lenses.rs`)

- **`GET /api/v1/discovery`:** empty or absent query delegates byte-identically to the legacy handler; otherwise strictly parses lens parameters (unknown parameter → 400 with fixed text) and returns `DiscoveryPage`.
- **`POST /api/v1/discovery`:** accepts a `LensParams` JSON body.
- **`GET /api/v1/discovery/lenses`:** returns preset descriptors.
- **Auth, errors & admin index:** protected by the standard `/api/v1` auth layer (`LensError` → 400, DB errors → 503 with fixed text) and listed in `http/admin.rs`.

---

## Verification & Measurements

### Test coverage

- **WIT & Host:** pinned v1 SHA-256; `wasm-tools validate` and size budgets in `plugins/build.sh`; mixed v1/v2 loading and cross-version rejection; v2 debrid read-only enforcement, exact-selector verification, account-ref fast path, allowances, `Retry-After` & stalled-429 header capture, `no_proxy` / no-redirect transport tests, and `CREATED_RECORDS` cleanup enforcement; evidence cursor/ETag binding, tamper, expiry, and `flood` hostcall-fuel trap; v1/v2 escape-aware redaction tests; runtime heap gate (0 bytes retained across 100 rounds, 0.2 MiB peak under 16 concurrent floods).
- **Addons:** arbitrary key-order manifest decoding, clause matching (`[]` vs omitted vs malformed), 1 MiB streaming cap, detached stale-while-revalidate refresh, non-IMDb target selection (`kitsu:`, `tmdb:`), play numbering marks across mixed hex/base32 spellings, end-to-end addon subtitles, rotation-safe decoded-byte refusal, and stream/redirect redaction tests.
- **Lenses:** pinned-plan assertions checking bound columns and visited row counts; keyset walk equality across every sort, plan, NULL phase, page size, and budget-exhausted `partial` boundary; spoiler-stripped-copy equivalence; cursor tamper/mismatch/stale checks; atomic evidence import; legacy `/api/v1/discovery` byte/header pin; release latency gates (`VELVET_PERF_GATES`).

### Reference measurements

**Debrid component sizes** (release, `wasm-tools validate`d, measured against v1 baselines):

| Component | Bytes | Budget | vs. v1 baseline |
| :--- | ---: | ---: | ---: |
| `realdebrid` (v2) | 127,203 | 133,000 | +14.8% (110,785) |
| `premiumize` (v2) | 114,242 | 118,394 | +6.1% (107,631) |

Real-Debrid v2 size breakdown: v1-equivalent features compile to 117,633 B (+6.2%); adding `account-hashes` (+6,390 B), read-only `inspect` (+1,366 B), and the verified account-ref fast path (+1,797 B) accounts for the remainder.

**Runtime heap (`tests/v2_memory.rs`, counting allocator):** 100 warm rounds of v2 debrid calls retain **0 bytes**; 16 concurrent hostile evidence floods trap on hostcall fuel at **0.2 MiB** peak host heap; a 1 MiB hostile manifest peaks at **1.03 MiB** and retains 0 bytes.

**Lens latency** (release, 5,000 works, `VELVET_PERF_GATES`):

| Page | p50 | p95 | Gate |
| :--- | ---: | ---: | ---: |
| Representative overall (all presets and drivers) | 1.14 ms | **3.26 ms** (max 3.61) | 5 ms |
| Unfiltered `year_desc`, 27 partitions | 1.13 ms | 2.13 ms | 5 ms |
| Seasonal anime (season driver) | 1.16 ms | 1.23 ms | 5 ms |
| `tags_any` relevance (driver) | 3.27 ms | 3.53 ms | 5 ms |
| Studio driver, `title_asc` | 2.22 ms | 2.32 ms | 5 ms |
| Deep page 6, unfiltered | 1.17 ms | 1.21 ms | 5 ms |
| `tags_all` + finished, 27 partitions (budget-bound, `partial`) | 9.75 ms | 10.07 ms | 15 ms |
| `tags_all` + finished, anime only (exhaustive walk) | 8.61 ms | 9.15 ms | 15 ms |

**Open follow-ups:** `known_uncached` interaction with account snapshots when a provider emits both; tightening TorBox/AllDebrid query validators to `Query::Keys` before shipping; migrating the Premiumize pin resolver onto `resolve_debrid_on`; exposing v2 scraper hints on `StreamCandidate` where needed; v1 client proxy parity; and documenting/revisiting Real-Debrid's empirical `id − 1` heuristic.
