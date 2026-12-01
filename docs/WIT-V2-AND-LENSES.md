# Foundation 3B: WIT v2, addon `idPrefixes`, and Declarative Lenses

Status: **implemented, revision 14.** The design closed at revision 6; revisions 7–14 record what the implementation reviews changed, and the last section records the final sign-offs and gate runs. Revision 6 closes Sol's fifth-round items (one P0: verifiable path identity). Revision 5 closed the fourth round (Neon: APPROVE-WITH-CHANGES, zero P0s; Sol: two remaining P0s, both now implemented and tested). Revision 4 folded in the third round (Sol: REJECT on a short list of precise blockers; Neon: APPROVE-WITH-CHANGES, "implementation can proceed without another full design round"); its amendments supersede everything above them. Revision 2 answered the Coding Triad's first design review (GPT-6.2 Sol: REJECT, 13 P0s; Gemini 4 Neon: APPROVE-WITH-CHANGES, 7 P0 / 7 P1). Revision 3 folds in the second round (Sol: REJECT on refinements; Neon: APPROVE-WITH-CHANGES, "no further full round once the surgical fixes land"). Where the reviewers disagreed, the stricter answer won, and the reason is given inline. The finding maps trace every finding to its resolution.

Foundation 3B adds three things without breaking anything that ships today:

- **Part A: `velvet:provider@0.2.0`.** A second WIT package next to the frozen `@0.1.0`, a deterministic dual-version Wasmtime loader, and v2 Real-Debrid and Premiumize builds. v2 gives typed cache truth, a non-mutating inventory call, exact file selection with host-verified identity, account hashes, opaque host-owned cursors, conditional requests, and per-request metering under prepaid allowances.
- **Part B: Stremio addon `idPrefixes`.** Custom addons are scraped with whatever `(type, id)` their manifest declares (`kitsu:`, `tmdb:`, `tt`), and **addon subtitles work end to end**.
- **Part C: Declarative Lenses.** A typed `LensQuery`, a bounded index-pinned executor over Foundation 1's `works` graph, authenticated keyset cursors, an evidence import path that actually fills the graph, and `POST|GET /api/v1/discovery`.

## Invariants (non-negotiable)

1. **v1 is frozen.** `wit/velvet-provider.wit` is byte-for-byte unchanged, and a test pins its SHA-256. All seven shipping v1 plugins keep their worlds and paths. The v1 debrid builds keep running as fixtures (`dist-test/{realdebrid,premiumize}-v1`) against today's suite. v1 host policy and route tables don't change.
2. **Secrets never enter guest memory.**
   - **What's guaranteed:** the host never writes a configured secret into guest memory, and it scrubs literal and percent-encoded echoes from every response field it hands back: status, headers, body, `etag`, `last-modified`, and redirect `location`. All of it is extracted from the already-redacted response.
   - **Trust boundary:** upstream APIs are trusted not to return credentials in transformed form, and the plugin directory (brain-owned, operator-installed) is trusted for plugin identity.
   - **v2 is stricter:** a v2 plugin may only use the credential slot whose name equals its own plugin id (see A2).
3. **No speculative account mutation.** v2 `check-cache`, `inspect`, and `account-hashes` run in a **read-only call mode** fixed at `Store` creation, before instantiation. Every credentialed request must be `GET` or `HEAD`, carry no body, and match an **exact** read-only route pattern with validated segments and query keys. Only `resolve` may mutate, and the brain only calls it for a real play. v2 never auto-follows redirects: every hop is a new, fully authorized, metered request.
4. **The sandbox is bounded at lift time, not after.** Every v2 guest call runs with a per-call Wasmtime **hostcall-lift allowance**, `Store::set_hostcall_fuel(4 MiB)`. Wasmtime copies it into every `LiftContext`, including export results, and charges each lifted list (native element size) and string (encoded guest bytes) *before* allocating. v1 stores keep Wasmtime's 128 MiB default, so no v1 call that lifts today starts trapping. The 4 MiB figure is an allowance, not a measured peak: host and guest peaks are measured separately (Verification). The other limits are unchanged:
   - one memory (128 MiB), table and instance caps, and epoch preemption;
   - a 64-fetch budget (v1), and per-op allowances in v2;
   - caps on every nested collection.

   Retained heap after repeated v2 calls is gated at `0.00 MiB`, meaning under 5 KiB of growth over 100 calls.
5. **Bounded lens work.** Every lens statement pins its index with `INDEXED BY`. `EXPLAIN QUERY PLAN` tests assert the **bound columns** of each seek, not just the absence of `SCAN`. Each request has a hard visit budget. Turso 0.8.4 rules apply: no `fts5`, no `MAX(id)`, `prepare_cached` only for fixed-shape SQL, and `lock_conn` everywhere.
6. **Backward-compatible HTTP.** `GET /api/v1/discovery` with no query string, or an empty one (`?`), delegates to today's handler: the byte-identical `DiscoveryCatalog`, pinned by a router-level test that includes `Content-Type`. `/api/v1/home`, `/api/v1/media/{id}`, and `/api/v1/series/{tmdb_id}` are untouched.
7. **No conflict with Foundation 3A.** No edits to 3A's files. The shared files get one-to-three-line hooks:
   - `velvet-{db,proto}/src/lib.rs` get a `pub mod lenses;` placed away from where 3A's `pins` and `timeline` declarations will land, plus one schema call in `migrate()`.
   - `velvet-brain/src/http.rs` gets two route lines and one allowance constant swap in `resolve_debrid_budgeted`.
   - `velvet-brain/src/lib.rs` gets the scrape-target and subtitle hooks.

---

## Part A: `velvet:provider@0.2.0`

### A0. Files and parsing

`wit/velvet-provider-v2.wit` declares `package velvet:provider@0.2.0`. A WIT directory resolves as one package, so every consumer names a file:

- `bindings.rs`: `path: "../../wit/velvet-provider.wit"` and `"../../wit/velvet-provider-v2.wit"`.
- `build.sh`: the per-ABI `wit_file`.

### A1. `http` (v2)

- **`request`** = `{ method: enum(get|head|post|put|patch|delete), url, headers, body, auth-slot, timeout-ms, conditional: option<{if-none-match, if-modified-since}>, op: op-tag }`.
  - **`op` is required.** The brief said "optional"; making it required is deliberate. Metering needs every request classified, and `other` exists for anything else.
- **Headers.** v2 accepts only a **positive allowlist**: `accept`, `accept-language`, `content-type`. At most 16 headers, each value ≤ 1 KiB, visible ASCII. Anything else is dropped. That includes `authorization`, method overrides, and `if-*`.
- **`conditional`** is allowed on `GET`/`HEAD` only:
  - `if-none-match` must be 1..=256 bytes of visible ASCII in strong or weak entity-tag syntax (`"…"`, `W/"…"`, or a comma list of those);
  - `if-modified-since` must parse as an IMF-fixdate.

  An invalid value is a request error, never silently forwarded. The host builds those headers itself.
- **`response`** = `{ status, headers, body, etag, last-modified, not-modified }`.
  - `etag` and `last-modified` come from the **redacted** headers, re-validated with the same rules.
  - `not-modified` is true only for `304` on a conditional request, and the body is forced empty.
  - A 3xx is returned to the guest as-is, with `location` redacted. It's never followed.

### A2. Credentials and call modes

- **v2 slot grant.** The slot must be a known slot, the plugin's world must grant the slot's role, and **the slot name must equal the plugin id** (`realdebrid` → `realdebrid`). A v2 debrid plugin can no longer ask for another provider's key. v1 keeps its role-based rule.
- **Duplicate ids** resolve deterministically (A6), so the id → slot binding is unambiguous.
- **Call modes.** `CallMode` is set on `PluginState` when the `Store` is created, before instantiation:

| Mode | Used by | Network | Credentialed requests |
| :--- | :--- | :--- | :--- |
| `Init` | `meta`, `capabilities`, `accepted-keys` at load | none (empty allowlist) | refused |
| `ReadOnly(allowance)` | `check-cache`, `inspect`, `account-hashes` | allowlist + SSRF | `GET`/`HEAD`, no body, exact `READ_ONLY_ROUTES` |
| `Mutating(allowance)` | `resolve` | allowlist + SSRF | slot routes (v2 table) |
| `Standard` | evidence, scrape | allowlist + SSRF, 64 fetches | slot routes (v2 table) |

- **Read-only covers every request.** In `ReadOnly` mode every request, credentialed or not, must be `GET` / `HEAD` with no body. Query keys **and values** are validated (counts, bounded repeats, info-hash syntax).
- **Exact route patterns.** v2 route tables use `RouteMatch::{Exact, Prefix, Pattern}` with segment validators. `GET /rest/1.0/torrents` is **Exact**, so it no longer opens the subtree. `READ_ONLY_ROUTES` (v2 only):
  - `realdebrid`:
    - `GET /rest/1.0/torrents` (query keys ⊆ `page, limit`)
    - `GET /rest/1.0/torrents/info/{id}` (id `[A-Za-z0-9]{1,64}`)
    - `GET /rest/1.0/torrents/instantAvailability/{h}(/{h}){0,99}` (each h hex-40 or base32-32)
    - `GET /rest/1.0/user`
  - `premiumize`: `GET /api/cache/check` (query keys ⊆ `items[]`).
  - `torbox`: `GET /v1/api/torrents/checkcached`, `GET /v1/api/torrents/mylist`.
  - `alldebrid`: `GET /v4/magnet/status`, `GET /v4/user`.
- **Premiumize `directdl` is excluded from read-only.** Neon would allow it for `inspect`, but the stricter view wins: Premiumize documents it as link generation, so read-only stays GET-only. Premiumize therefore advertises **no** `inspect`.
- **Premiumize cache checks stay on GET.** Premiumize documents `POST /api/cache/check`. The stock plugins have used its `GET` form in production since launch, with `items[]` in the query, which is the evidence for keeping read-only calls GET-only rather than parsing request bodies host-side.
- **Short secrets are refused.** A v2 credential shorter than 8 bytes is refused, because echo redaction only covers secrets of 4 bytes or more.
- **New v2-only routes.** The v2 credential tables add `GET /rest/1.0/torrents` (Exact). v1 tables are unchanged.

### A3. Allowances, metering, typed failures (Foundation 2 budget)

- **Prepaid allowances are the request caps.** The brain prepays tokens before a call (the existing `DebridBudgetPool::acquire`). The host enforces a per-call request allowance **equal to what was prepaid**, admitting each request at dispatch. A request beyond the allowance is refused before it reaches the network and counted as `refused`. There is no post-call debt, and concurrent calls can't overspend.

| Call | Allowance (= prepaid tokens) |
| :--- | :--- |
| `check-cache(n)` | `velvet_plugins::check_cache_allowance(n) = min(1 + n/40, 10)`, which `oracle::check_cost` now delegates to |
| `inspect` | 4 |
| `account-hashes` | 1 per page (Background priority) |
| `resolve` | `PluginHost::resolve_allowance(provider)`: v1 → 5 (today's charge, unchanged), v2 `realdebrid` → 7 (account-ref probe + 5 + cleanup), v2 `premiumize` → 2, other v2 → 7 |

- **The one `http.rs` edit.** `resolve_debrid_budgeted` charges `resolve_allowance(provider)` instead of the literal `5.0`.
- **`CallMeter`.** Atomic counters survive traps and cancellation: requests by op, `refused`, `not_modified`. They come back with every outcome (`DebridCacheCheck.meters`, `DebridResolveOutcome.meter`) and are logged at debug.
- **Refunds.** Oracle-driven calls settle through a one-shot `BudgetPermit::settle(used)`. It consumes the permit and refunds `reserved - used` only to the provider buckets that permit charged. Clamped to `burst` and woken waiters, it can't mint tokens or refund twice. A play resolve doesn't settle, because its permit lives in `http.rs`. That's a documented over-charge of at most one allowance per play.
- **One dispatch is one network attempt.** The v2 reqwest client disables both redirects and automatic protocol-NACK retries (`reqwest::retry::never()`). A real-socket test proves a same-origin `302` comes back to the guest unfollowed.
- **Play-path `Retry-After`.** The host remembers the last typed `retry_after` per provider (`PluginHost::retry_after_hint`). `resolve_debrid_budgeted` penalizes for that duration (default 30 s). That's the second, and last, one-line `http.rs` edit.
- **`DebridFailure`** = `NotCached | NoMatchingFile | RateLimited { retry_after: Option<Duration> } | AuthFailed | Unsupported | Upstream(String) | Host(String)`.
  - `retry_after` is clamped to 1..=600 s.
  - `Upstream` is capped at 512 bytes and redacted.
  - `Host` covers traps, timeouts, policy refusals, and fuel exhaustion.
- **Typed check outcomes.** `DebridCacheCheck.outcomes: Vec<(String, Result<Vec<CacheAnswer>, DebridFailure>)>`. `oracle::check_provider` penalizes with the typed `retry_after` (default 30 s) instead of matching `"429"`.
- **Legacy string paths keep their exact wording** whenever a v2 failure flows through `resolve_debrid`'s `anyhow` error:

| Failure | Wording |
| :--- | :--- |
| `NotCached` | `{id}: torrent is not cached` (`is_definitive_miss`) |
| `NoMatchingFile` | `{id}: no file matches the requested episode`, or `{id}: no playable video file in torrent` for `best` (the anime retry chain) |
| `RateLimited` | `{id}: rate limited (HTTP 429)` (`is_rate_limited`) |
| `AuthFailed` | `{id}: authentication failed` |

### A4. Cache truth and account inventory (kept separate)

- **Durable misses need authority.** `CacheAnswer::Unavailable` is persisted (30 min) **only** from an authoritative, successful, cardinality-checked answer about that specific hash.
  - **The rule:** any v2 provider's typed `unavailable` is persisted, because the ABI defines it as definitive. A legacy v1 `false` maps to `unknown` and is never persisted.
  - **What the shipped plugins emit:**
  - **Real-Debrid never emits `unavailable`.** `instantAvailability` is gone from RD's public API, so empty variants and disabled answers are `unknown`.
  - **Premiumize** `/api/cache/check` `status=success` with `response.len() == chunk.len()` gives `false` → `unavailable`. Missing or malformed gives `unknown`.
  - `Pending` and `Unknown` are never stored. Newest-wins and `invalidate_ready`'s tombstone are unchanged, and a later `ready` supersedes a negative.
- **Per-provider ask.** `check_cached` now asks each provider only for hashes *that provider* has no fresh row for, so Premiumize's fresh `unavailable` isn't re-asked because Real-Debrid is `unknown`.
- **Account inventory is not cache truth.** `AccountSnapshot` lives in memory in `PreflightService`, one per provider:
  - **Bound to `PluginHost::credential_generation()`.** It's dropped when that changes, and a refresh flight publishes only if the generation it started under is still current.
  - **Positive-only.** Absence proves nothing. Entries answer only "ready in this account on provider P".
  - **Capped** at 50,000 hashes per provider. Hashes are canonicalized: base32 → hex, lowercase.
- **Expiry.** Every entry records the sweep that last saw it. Pages accumulate into a staging set that is swapped in only when a sweep completes, so torrents that vanished from the account are retired. A failed play (`NotCached`, `NoMatchingFile` on an exact selector, an `invalidate_ready`) evicts that `(provider, hash)` from the snapshot and from the host's account-ref map. `account-ref` values are capped at 128 bytes of printable ASCII.
- **Refresh.** Stale-while-revalidate:
  - **Off the foreground path.** A refresh is triggered from `check_cached` when the snapshot is older than 10 min, spawned on a detached task, single-flight per provider, **never awaited**.
  - **Bounded.** Background priority, at most 3 pages per tick. A continuation cursor carries across ticks until the account has been covered, then the cycle restarts.
  - **Backoff and reset.** Failures back off 2 min, and credential changes clear the snapshot.
  - **Use.** Foreground checks consult the snapshot before `plan()`.
- **Account refs.** RD account hashes carry an `account-ref` (the RD torrent id). The host keeps a bounded `(provider, generation) → hash → ref` map (16,384 entries, LRU) filled by `account-hashes`, and passes the ref to `resolve`. RD then serves the play from the existing torrent with no `addMagnet` when the requested file is already selected there, and falls back to the add flow otherwise.
- **Premiumize** advertises **no** `account-hashes`. Its transfer list has no documented info-hash field.

### A5. File identity

- **`file-idx` is `option<u32>` and, when present, always 0-based torrent order (normative in the WIT).** `provider-file-id` is the provider's native opaque id:
  - **RD:** `file-idx = id - 1`. That's the mapping Velvet has always used for Torrentio's `fileIdx` against RD file ids, and it's empirical, not documented by RD. `provider-file-id` is the decimal RD file id.
  - **Premiumize:** `file-idx = none`, because array position isn't proven to be torrent order. `provider-file-id` is the in-torrent path. An exact selector with a `file-idx` is `unsupported` there.
- **Exact selection.** It's `exact(exact-file { file-idx?, provider-file-id?, byte-length? })`, with at least one id set. The plugin must pick the video file matching **every** set field, or fail with `no-matching-file`, and it never falls back to heuristics. A known `byte-length` (3A's pinned prints carry it) cross-checks the identity independently of any provider index mapping.
- **The host verifies returned identity.** For an exact selector, every set field must equal what the plugin reports in `selected-file`. A mismatch is an error that's never played.
- **The account-ref fast path is verified in the plugin.** RD checks that the referenced torrent's hash is the requested one, and that the selected file is among the torrent's selected files with its own link, before unrestricting.
- **Expiry in the memo.** `ResolvedPlayback.expires_at_epoch` is honoured: `ResolveMemo` reuses a result for at most `min(120 s, expiry − 60 s)`.
- **Bounded inventory.** `torrent-inventory` carries `complete: bool`, so partial views (one availability variant, a host cap of 2,048 files) are flagged.
- **The memo key in `http.rs` is unchanged.** It already includes `file_idx`, `season`, and `episode`, which is the full heuristic selector, and the memo is cleared on credential change. Exact selectors are only reachable through `resolve_debrid_on`, which has no fallback.
- **The anime retry chain in `http.rs` is pre-existing and heuristic-only.** It's kept as-is, outside 3B's scope, and the wording in A3 keeps it working.

### A6. Deterministic loader

- **One export.** A component must export exactly **one** `velvet:provider/*-provider@{0.1.x|0.2.x}` interface, or it's rejected.
- **Same-version imports.** Its `velvet:provider/*` imports must all come from that export's version, so a component can't import both `http@0.1.0` and `http@0.2.0`.
- **Duplicate ids:** only components that finished initialization (`meta` and capability probes) compete. The higher ABI wins. Within one ABI, the first by sorted filename wins, and the others are skipped with a warning.
- **Linker.** One linker registers `http` and `types` for each version exactly once.
- **Capability probes.** `capabilities()` and `accepted-keys()` are called once at load in the `Init` store and cached on `LoadedPlugin`.

### A7. Cursors (evidence)

- **A host-side handle store, not a signed payload.** Cursors are bounded at 4,096 entries, TTL 30 min, with LRU eviction. A handle is `ec_<32 hex>` from `getrandom`.
- **What an entry binds:** `{ abi, plugin id, component digest (SHA-256 prefix), credential generation, op, sha256(canonical op args, page excluded), guest cursor }`.
- **ETags are bound too.** Evidence `etag` validators go back to callers as handles from the same store (kind `et_`), with the same binding, so a caller can never hand a guest an arbitrary validator.
- **Generation and credentials are one snapshot.** Each `Store` captures the credentials and the credential generation together, and a publication under a stale generation is dropped.
  - **Verification** checks every binding, so a cursor from `search("Naruto")` can't continue `search("Bleach")`. Failures are a fixed `cursor expired or does not match this request` error.
  - **Reuse.** Handles stay usable until expiry, so retrying a page works.
  - **Visibility.** Clients never see guest or upstream tokens.
- **Page validation.**
  - `not-modified` requires empty `items`, `has-more=false`, and no cursor; otherwise the page is an error.
  - `has-more` requires `next-cursor` (≤ 1 KiB printable ASCII).
  - `!has-more` drops any cursor.
  - Items whose variant doesn't match the op are dropped. Ops not advertised in `capabilities()` are refused without a call.

### A8. Interfaces (the `.wit` file is normative)

- **`types`.** `external-ids` has the nine Foundation 1 namespaces plus `others: list<other-id>`, with namespaces `[a-z0-9_]{1,32}`, so a new provider never needs an ABI release. `episode-ref` and `plugin-meta` are unchanged.
- **`evidence-provider`.** Typed evidence comes back in a `page-result` (`lookup-work`, `search`, `read-lens`, `credits`, `relations`, `changes`; the lookup export is `lookup-work` because a bare `lookup` collides with a local in Wasmtime 51's `bindgen!` output).
  - **Work fields.** `work-assertion` carries:
    - **Identity and titles:** `kind: entity-kind`, `domain`, titles by kind, and `aliases: list<alias-assertion {namespace, kind, id, span, confidence}>`, which covers Foundation 1 spans.
    - **Classification:** spoiler-flagged ranked tags and `status`.
    - **Release and airing:** `season`/`season-year`, `next-airing-at`, `next-airing-episode`.
    - **Presentation:** artwork, overview, and genres.
  - **Credits and relations.** Credit roles and relation kinds map 1:1 onto `EdgeKind` with fixed directions (see C6).
  - **Typed errors.** Errors are `variant provider-error { not-found, rate-limited(option<u32>), auth-failed, unsupported, upstream(string) }`.
  - **`read-lens`.** Its `lens` is a string the host validates as `[a-z0-9:_-]{1,64}`.
- **`scraper-provider`.**
  - `scrape-key` = `imdb | tmdb | tvdb | anilist | mal | kitsu | anidb | title-query`, plus `accepted-keys()`.
  - `scrape-query` = `{ keys, kind, episode: option<episode-ref> (provider/TMDb coordinates), relative-episode: option<u32> (work-relative, for cour-scoped anime ids), absolute-episode: option<u32> (franchise-absolute) }`. There's one coordinate set per query, so ids and titles can never disagree.
  - `raw-stream` adds `size-scope`, `release-group`, `sub-langs`, `curation-hint`, and `matched-key`.
  - **Rank size:** `file` → bytes, `pack` → none, and `unknown` → bytes for movies and none for episodes. That last case is today's v1 rule.
  - **Hints are host-only for now.** `release-group`, `sub-langs`, `curation-hint`, and `matched-key` are validated and capped host-side, and logged at debug. They aren't put on `StreamCandidate` yet, because that's a TV wire change that 3A's candidate work may also touch, so it lands as a follow-up.
- **`debrid-provider`.** As shipped in the WIT:
  - `check-cache`, `inspect`, and `account-hashes(cursor)` are read-only, and `resolve(info-hash, file-selector, account-ref)` is the only mutating call.
  - Errors are the typed `debrid-error`.
  - `capabilities()` returns `inspect` / `account-hashes`.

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

### A10. MoonBit (`plugins/`)

- **ABI-split `common/`.** `json`, `text`, and `files` stay at the top level. `http` and `stremio` move to `common/v1/`, and `common/v2/http.mbt` is the v2 wrapper.
- **`build.sh`** carries an ABI column per plugin and stages only `common/*.mbt`, `common/<abi>/*.mbt`, and `common/moon.pkg`. Fingerprints cover only that ABI's WIT file, and size budgets are checked on cached builds too:
  - `realdebrid` ≤ 133,000 B (**amended by Governor decision (A)**, see "Measurements": the v2 ABI with v1-equivalent features stays within +10% of the v1 baseline; `account-hashes`, read-only `inspect` and the verified account-ref fast path are the rest);
  - `premiumize` ≤ 118,394 B (its measured v1 baseline, 107,631 B, + 10%).
- **Real-Debrid v2.**
  - `check-cache` returns typed `ready` / `unknown`.
  - `inspect` reads the user's own `/torrents` (≤ 2 pages) and then `torrents/info`, falling back to `instantAvailability` variants (`complete=false`). It never adds a magnet. A disabled endpoint gives `{unknown, [], complete=false}`.
  - `account-hashes` pages with `X-Total-Count`.
  - `resolve` takes an account-ref fast path first, then the add flow with exact or heuristic selectors, and returns typed errors.
- **Premiumize v2.**
  - `check-cache` returns typed `ready` / `unavailable` / `unknown`.
  - It advertises no inspect or account hashes; those calls return `unsupported`.
  - `resolve` uses `directdl`, exact by path or heuristic, with typed errors.
- **Fixtures** (in `dist-test/`):
  - `realdebrid-v1` and `premiumize-v1`: today's sources, frozen;
  - `evidence-v2`: capabilities, a three-page cursor walk, `ETag` → `304`, typed errors, and a `flood` lens that must trip lift fuel;
  - `scraper-v2`: kitsu, anilist, and title-query keys, `relative-episode`, size scope, and `matched-key`;
  - `debrid-v2-probe`: mutation attempts in read-only calls, cross-slot credential use, an allowance overrun, and a header-smuggling attempt.

---

## Part B: Stremio addon `idPrefixes` and addon subtitles

### B1. Manifest capabilities

- **Bounded decoding.** The streaming decoder collects the top-level `types` and `idPrefixes` and every `resources` entry, and **resolves inheritance only after the object ends**, because key order is arbitrary.
- **Per-resource capabilities.** Each resource (`stream`, `subtitles`) gets `ResourceCaps { types: Option<Vec>, id_prefixes: Prefixes }`, where `Prefixes = Omitted | List(Vec) | Malformed`.
  - **Inheritance:** a long-form entry's own `types` / `idPrefixes` win, and an absent field inherits the top-level one. A string entry inherits both.
  - **Multiple entries for one resource union**, up to 16 prefixes.
- **Effective prefixes:**
  - `Omitted` or `Malformed` gives `["tt"]` (the brief's conservative default).
  - An **explicit `[]` matches nothing**, exactly like Stremio core. Neon suggested treating it as absent; protocol fidelity wins.
  - A prefix is 1..=32 visible ASCII bytes.
- **Matching.** Stremio's own rule: the requested `type` must be listed when `types` is declared, **and** the id must `starts_with` one prefix.

### B2. Cache (stale-while-revalidate, never on the warm path)

- **Keys and lifetimes.** Entries are keyed by `(addon id, normalized secret URL, scope)`:
  - **Positive answers** live 6 h. The last good entry is kept through transient failures.
  - **Failures with no good entry** are cached as "tt-only" for 5 min.
  - **Changes.** A late refresh never repopulates an addon that has since been removed or changed.
- **Single-flight.** The fetch runs on a **detached task**, so one caller's timeout never aborts another.
- **Waiting.**
  - An IMDb target never waits: it uses the cached caps, or `tt` while cold, and refreshes in the background.
  - A non-IMDb target with no caps waits at most `min(1.5 s, addon timeout / 3)`, and the remaining scrape deadline goes to the scrape itself.
- **Size cap at the transport.** Manifests are capped at 1 MiB by a new `HttpTransport::send_capped(req, max)`, which the reqwest transport enforces while streaming. The default implementation checks after the fact.
- **Who populates it.** Only configured-addon probes (`probe_addons*`) refresh the cache. `probe_addon_url` for an unconfigured URL never writes to it.

### B3. Targets and coordinates

- **`ScrapeTarget`** (`crates/velvet-plugins/src/target.rs`) = `{ ids: ExternalIds, anime: AnimeIds { kitsu, anilist, mal, anidb, tvdb }, kind, title, titles, year, season, episode, relative_episode, absolute_episode }`. It feeds v1 scrapers (unchanged), v2 scrapers (`scrape-query`), and addons. `scrape_all(…)` stays as a wrapper.
- **Candidate `(type, id)` pairs, in order:**
  - `tt…[:S:E]` (request coordinates)
  - `kitsu:<id>[:rel]`, `anilist:<id>[:rel]`, `mal:<id>[:rel]`, `anidb:<id>[:rel]` (work-relative episode)
  - `tmdb:<id>[:S:E]`

  The first pair the addon's stream resource accepts is used, so it's one request per addon. Every id component is validated as digits, or `tt` + digits.
- **Filling the anime ids.** The brain fills `AnimeIds` and `relative_episode` from Foundation 1:
  - `resolve_work(tmdb, tv, id, hint)` gives `ResolvedWork { work_id, relative_unit }`;
  - that work's **confirmed** `kitsu` / `anilist` / `mal` / `anidb` aliases supply the ids;
  - an `Ambiguous` or no-match resolution gives **no** anime ids. It never guesses.

  The richer target is wired through the brain's existing `resolve_streams` path, including its remap fallback.
- **Error text.** `AddonError::MissingImdb` becomes `MissingId` ("no id this addon accepts"), keeping fixed text.

### B4. Addon subtitles (end to end, in 3B)

- **Plugin host search.** `PluginHost::addon_subtitles(&ScrapeTarget, langs) -> Vec<AddonSubtitle { addon_id, lang, format, ticket }>`.
  - Each addon whose `subtitles` resource accepts the target gets `GET <base>/subtitles/<type>/<id>.json`, with the same bounded decoder and caps (≤ 100 per addon).
  - **The URL stays in the host.** Each subtitle URL stays inside a host-side `SubtitleTickets` store: HMAC ids under a per-boot key, TTL 6 h, at most 4,096 entries, and invalidated when the addon changes or is removed.
- **Plugin host fetch.** `PluginHost::fetch_addon_subtitle(ticket) -> Result<Vec<u8>, AddonError>`:
  - **Network scope** is the addon's own scope for a same-origin URL, and public `https` only for any other host. Private opt-in never extends to other hosts.
  - **Limits:** same-origin redirects only, a 2 MiB cap, and fixed errors.
- **Brain.** `search_subtitles` fans out to addon subtitles in parallel with OpenSubtitles, using the target from the request. With no IMDb id, it resolves via TMDb id + Foundation 1 aliases.
  - **Results** are merged into `ExternalSubtitle` entries whose `url` is a brain token URL (`/api/v1/subtitles/file/<token>.<ext>`). The registry stores `Addon(ticket)`, never the addon URL. `fetch_file` serves addon tokens through `fetch_addon_subtitle`, and a stale ticket gives a 404.
  - **Unchanged:** the TV, the wire types, and the OpenSubtitles path.
- **Secrecy.** No addon URL or config appears in any client response or log, and a log-capture test extends `addon_logs.rs`.

---

## Part C: Declarative Lenses

### C1. Wire contract (`velvet-proto/src/lenses.rs`)

- **`LensQuery`.** The normalized, fully specified query: the brief's fields plus `max_episodes: Option<u32>`, which the `miniseries` preset needs.
  - **Validation.** `LensParams::resolve()` validates and returns a closed `LensError` with fixed text.
  - **Tags** are slugs `[a-z0-9_:-]{1,64}`, at most 16 per list.
  - **Ranges:** `min_tag_rank` 0..=100, `season_year` 1900..=2100, `min_year ≤ max_year`, `max_runtime_mins` 1..=1000, `max_episodes` 1..=10,000, and `limit` clamped to 1..=100 (default 24).
  - **Spellings:** `season` is a closed `AnimeSeason` (`WINTER|SPRING|SUMMER|FALL`, case-insensitive input) and requires `season_year`. `airing_status` is `WorkStatus` (AniList spellings accepted).
  - **Ids:** `studio_id` and `person_id` are 1..=256 chars.
- **`LensParams`.** Every field is optional, plus `preset`. GET lists use comma-separated values through a `StringOrSeq` deserializer, and an empty element is an error. POST takes JSON arrays. Both use `deny_unknown_fields`, and a full `LensQuery` JSON parses as a `LensParams` body.
- **`LensSort`** and its global order (identical in SQL and Rust):

| Sort | Key | Direction | Tie |
| :--- | :--- | :--- | :--- |
| `year_desc` | `year` | DESC | `work_id` DESC |
| `year_asc` | `year` | ASC | `work_id` ASC |
| `runtime_asc` | `runtime_mins` | ASC | `work_id` ASC |
| `title_asc` | `sort_title` (BINARY = UTF-8 bytewise) | ASC | `work_id` ASC |
| `updated` | `updated_at` | DESC | `work_id` DESC |
| `next_airing` | `next_airing_at` | ASC | `work_id` ASC |
| `relevance` | max visible matched tag rank over `tags_all ∪ tags_any` | DESC | `work_id` ASC |

- **NULL keys** (year, runtime) sort **after** all non-NULL keys in both directions. They're ordered by `work_id` in the sort's tie direction.
- **`relevance`** resolves to an *effective sort*:
  - **with positive tags** and the tag driver within the candidate cap: as in the table;
  - **otherwise:** `year_desc`.

  The effective sort is echoed in `applied_lens`, so a fallback is explicit, never silent.
- **`DiscoveryPage`** = `{ items, has_more, next_cursor, total_estimate: Option<u64>, partial: bool, applied_lens: AppliedLens { preset, query, effective_sort } }`. `partial` means the visit budget ended this page early. `has_more` and the cursor still continue the walk correctly.
- **`LensItem`.**
  - **Identity:** `work_id` and `media_id: Option<String>`.
  - **Classification:** kind, domain, status, and up to 5 `tags`.
  - **Display:** title, year, runtime, episode count, and artwork.
  - **Airing:** season, season year, `next_airing_at`, `next_episode`.

  `media_id` is emitted only when `/api/v1/media/{id}` can serve it:
  - an **un-spanned confirmed** TMDb alias gives `movie:` / `series:` / `anime:` by `works.domain`;
  - otherwise the legacy bridge key gives `movie:N` as-is, or `show:N` rewritten to `series:N` / `anime:N` by domain;
  - otherwise it's `None`. Clients use `work_id` for cours and franchises without a TMDb page.

### C2. Storage (`velvet-db/src/lenses.rs`; lens-owned, created idempotently in `migrate()`)

- **`work_schedule`** = `(work_id PK → works ON DELETE CASCADE, season, season_year, next_airing_at, next_episode, updated_at)`. Indexes:
  - `idx_work_schedule_season (season_year, season, work_id)`
  - `idx_work_schedule_next (next_airing_at, work_id) WHERE next_airing_at IS NOT NULL`

  A test proves `delete_work` cascades on Turso 0.8.4.
- **Lens indexes on `works`.** Only new indexes, with no column change:
  - `idx_works_lens_year (domain, entity_kind, year, work_id)`
  - `idx_works_lens_title (domain, entity_kind, sort_title, work_id)`
  - `idx_works_lens_updated (domain, entity_kind, updated_at, work_id)`
  - `idx_works_lens_runtime (domain, entity_kind, runtime_mins, work_id)`
  - `idx_works_lens_status (status, work_id) WHERE status IS NOT NULL`
- **Cursor key.** A random 32-byte `lens.cursor_key` is stored once in `brain_kv`, so cursors survive restarts.

### C3. The bounded executor

Probing Turso 0.8.4 (`EXPLAIN QUERY PLAN`, recorded in tests) showed six things:

- An equal-key tail seek works: `(domain=? AND entity_kind=? AND year=? AND work_id<?)`.
- So do strict range seeks (`year<?`) and `IS NULL` seeks (`year=? AND work_id<?`).
- `INDEXED BY sqlite_autoindex_work_tags_1` reliably pins `(work_id=? AND tag_slug=?)` probes, for both `EXISTS` and `NOT EXISTS`.
- An unpinned correlated `EXISTS` picks the slug index, which is O(works × hits).
- An unpinned person `UNION` picks the edge PK on `src_kind` alone.
- `CROSS JOIN` and `INDEXED BY` pin a schedule-ordered walk.

So **every statement pins its index**, and work is bounded two ways.

**Walk (ordered stream, the default).**
- **Ordered streams:**
  - one per requested `(domain, entity_kind)` partition, at most 27, over the sort's lens index;
  - or a single stream over `idx_work_schedule_next` for `next_airing`.
- **Seeks.** Each stream fetches **chunks of 64 rows** with exact seeks:
  - an equal-key tail (`col = ?k AND work_id <op> ?id`);
  - a strict range (`col <op> ?k`, or `col >= ?min` on the first ASC page, which skips NULLs by seek);
  - then the NULL phase (`col IS NULL AND work_id <op> ?id`).
- **Residuals in the row.** Each row carries an `ok` column computed in SQL from every residual predicate: year, runtime, episodes, and status checks, plus PK-pinned tag, credit, and schedule probes.
- **Merge.** Rust k-way-merges the streams in global order, emits `ok` rows, and counts every popped row against a **visit budget of 4,096 rows per request**.
- **When the budget runs out:**
  - the page ends with `partial: true`;
  - `has_more` stays true;
  - the cursor sits on the last *visited* row, so the next page resumes exactly there.

  Lock time per request is therefore bounded by construction, whatever the selectivity, skew, or depth.

**Driver (bounded candidate set).**
- **When it applies:** a set predicate is present and its candidates are few.
- **Driver order:** `person_id` → `studio_id` → `season(+year)` → `tags_all` → `tags_any` → `airing_status ∈ {releasing, upcoming, cancelled}`.
  - **`next_airing` always walks** the schedule index: it's index-ordered with no sorter, so `currently_airing` has no sorter.
  - **`finished` is never a driver.** It's a walk residual.
- **Count probe.** The first driver present gets a pinned count probe, `SELECT COUNT(*) FROM (SELECT 1 … LIMIT 1001)`, capped at 1,000 candidates. If it fits, one statement runs:
  - the driver subquery, one row per work (see below);
  - joined to `works` by PK;
  - `ok` residuals and the keyset applied;
  - `ORDER BY` the effective key with `LIMIT n+1`, which sorts at most 1,000 rows.

  Otherwise the next driver is probed, and if none fits, the request walks.
- **One row per work:**
  - `person_id` is **two separate pinned queries** (`idx_entity_edges_dst` for `work directed_by|written_by|scored_by person`; the edge PK for `person acted_in work`), `UNION`-deduped with `CAST(… AS INTEGER)` ids;
  - `studio_id` covers `work produced_by studio` (and `distributed_by`) through `idx_entity_edges_dst`;
  - `tags_any` is `GROUP BY work_id` with `MAX(rank)` over visible rows;
  - `tags_all` is PK-joined;
  - season and status are unique per work by construction.
- **`total_estimate`:**
  - in a driver plan: the exact count of filtered candidates (≤ 1,000);
  - when a page has `!has_more`: the number of items emitted so far, with no extra query;
  - otherwise: `None`.

**Spoilers.** With `exclude_spoilers=true` (the default), spoiler-flagged tag rows are invisible *before* driver membership, exclusions, relevance, the count, and the item `tags`. The proof is a test that runs every preset against a copy with spoiler rows physically deleted, and the results must be identical. Exclusion ignores `min_tag_rank`: any visible rank excludes.

**SQL hygiene.**
- **`prepare_cached` only for fixed shapes:** walk chunk statements per (sort × bound kind), PK hydration, the tag and alias batch lookups (bucketed `IN` arities 1/4/16/64), and count probes.
- **Dynamic shapes** (residual combinations) use uncached `prepare`, so the statement cache can't grow without bound.

### C4. Cursor

- **Format.** `lc1.<b64url(payload)>.<b64url(HMAC-SHA256₁₆(key, "lc1" ‖ payload))>`, where payload = `{ fp, sort, phase, key, id }`. MACs are compared in constant time.
- **`fp`.** SHA-256 of the canonical effective lens, truncated to 64 bits. It covers resolved season defaults and the effective sort, and excludes `limit` and `cursor`.
- **Validation.**
  - The key's JSON type must match `(sort, phase)`.
  - A mismatch is the fixed 400 `cursor does not match this lens`; tampering is the fixed 400 `invalid cursor`.
- **Live keyset semantics (documented).** A row whose sort key changes during a traversal may be skipped or seen twice. Positions never drift by offset. Phase-0 → phase-1 boundaries are tested at exactly `limit` rows.

### C5. Presets (`GET /api/v1/discovery/lenses`)

| Preset | Vertical | Lens |
| :--- | :--- | :--- |
| `under_95_min` | Movie | domain movie · formats [movie] · max runtime 95 · year_desc |
| `miniseries` | TV | domain tv · formats [series] · max episodes 13 · year_desc |
| `seasonal_anime` | Anime | domain anime · formats [cour, ona, short] · season + season_year (default: the current season from the request clock) · title_asc |
| `currently_airing` | Anime | domain anime · status releasing · next_airing |
| `anime_films` | Anime | domain anime · formats [movie] · year_desc |
| `anime_ova_ona` | Anime | domain anime · formats [ova, ona, special] · year_desc |

Studio, person, tag-rank, and format lenses are arbitrary parameters on any preset or none.

### C6. Evidence import (a real data source for lenses)

- **Wire types.** `velvet-proto/src/lenses.rs` defines `WorkEvidence`, `CreditEvidence`, and `RelationEvidence`, which mirror the WIT v2 assertions in Foundation 1 vocabulary.
- **Conversion.** `velvet-plugins` converts lifted `page-result`s into them.
- **Import.** `VelvetDb::import_evidence(provider, &[WorkEvidence], &[CreditEvidence], &[RelationEvidence])` (`velvet-db/src/lenses.rs`) uses only Foundation 1's public API (`resolve_work_id`, `create_work`, `update_work`, `upsert_alias`, `upsert_work_titles`, `upsert_work_tags`, `upsert_edge`) plus `upsert_work_schedules`.

**Identity.**
- A work is found through its **confirmed** aliases: the `ids` fields, plus `aliases` with spans.
- An ambiguous match is skipped and counted, never guessed.
- With no match, the work is created and every id becomes a confirmed alias with `provenance = <provider>`.

**Ownership.**
- **Provider fields.** The provider updates `year`, `runtime`, `episode count`, `status`, artwork, `overview`, and `original_lang`. It never touches `sort_title` overrides, and it never touches works that only the legacy bridge owns, beyond adding aliases.
- **Tags.** Tags are replaced per work on each import (a replacement deletes at most 64 stale rows, so tags left by other writers converge over imports, Rev. 7), so the last import wins (Foundation 1's tag table has no provenance column; this is documented).
- **Schedule.** The schedule row is replaced.
- **Deletes.** Edges and aliases are upserted, never deleted. Imports never delete works.
- **Relations and credits never create works** (Rev. 7): both ends must already resolve to exactly one work.

**Edges.** `<work> directed_by|written_by|scored_by <person:entity-id>`, `<work> produced_by|distributed_by <studio:entity-id>`, `<person> acted_in <work>`. A relation `sequel` reads "target sequel_to subject", and `franchise` reads "subject part_of_franchise target" (only when the target is a franchise work).

**Brain hook.** `lenses::import_evidence_page(state, plugin_id, page)` is the supported import path. It's exercised end to end, from the `evidence-v2` fixture through the real Wasmtime host to the import and a lens query, by an integration test. A **production** evidence plugin (AniList / TMDb v2) is Foundation 4. 3B ships the path, the proof, and no scheduler.

### C7. HTTP (`velvet-brain/src/lenses.rs` + two route lines in `http.rs`)

- **`GET /api/v1/discovery`.** With `uri.query()` empty or absent, it delegates to the existing handler (byte-identical). Otherwise it strictly parses the lens parameters, where an unknown parameter is a 400 with fixed text, and returns a `DiscoveryPage`.
- **`POST /api/v1/discovery`.** A `LensParams` JSON body.
- **`GET /api/v1/discovery/lenses`.** Preset descriptors.
- **Auth and errors.** The same auth layer as the other `/api/v1` routes. `LensError` is a 400 with its fixed text, and a database failure is a 503 with fixed text.
- **Admin index.** `http/admin.rs` lists the new routes.

---

## Verification plan

- **WIT:** v1 SHA pinned, `wasm-tools validate` on every component, size budgets enforced in `build.sh`, and the v2 `external-ids` set equal to Foundation 1's namespace list.
- **Host:**
  - the v1 suite against the v1 fixtures, unchanged;
  - mixed v1 + v2 in one host, including duplicate-id precedence and rejection of cross-version imports and multi-export components;
  - v2 debrid: typed states, `inspect` with zero mutating requests in the transport log, exact-selector identity verification, account-ref fast path, typed errors and their legacy wording, allowance refusal, and metering;
  - `debrid-v2-probe`: read-only refusals, cross-slot refusal, header allowlist, and no redirect following;
  - evidence: cursor binding, tamper, cross-args replay, expiry, `ETag` → `304`, `not-modified` normalization, capability gating, and variant/op drops;
  - lift fuel tripping on `flood`;
  - v2 scraper: key preference, relative episode, size scope;
  - heap: retained < 5 KiB over 100 v2 calls (reported as `0.00 MiB`), and peak bounded under 16 concurrent hostile calls.
- **Addons:**
  - prefix and type parsing in any key order, unions, `[]` vs omitted vs malformed;
  - target selection, including `kitsu:` when IMDb is absent;
  - the stale-while-revalidate cache: detached single-flight, URL change, no writes from unconfigured probes;
  - the hostile 1 MiB manifest;
  - subtitles end to end through `/api/v1/subtitles/search` and the file endpoint;
  - log redaction.
- **Lenses:**
  - **Plans:** pinned-plan assertions with bound columns for every statement shape.
  - **Correctness:** keyset walk equals the full ordered result (every sort, both plans, NULL phases, page sizes 1/7/24/100, exact-`limit` phase boundaries), plus skewed equal-key runs, empty partitions, deep pages, and budget exhaustion with `partial`.
  - **Semantics:** dedupe, spoiler-stripped-copy equality, cursor mismatch/tamper, presets, and cascade.
  - **Import:** evidence import end to end.
  - **Performance:** release perf on 5,000 works, p95 < 5 ms per page, including first-page `total_estimate` (`VELVET_PERF_GATES`).
- **HTTP:** legacy-catalog byte and header pin through the router, GET/POST round trips, 400 texts, auth, and the unchanged `/home`, `/media`, and `/series`.
- **Gates, all unpiped:** `./scripts/verify.sh --tier2`, `./scripts/verify.sh --perf`, `cargo clippy --workspace --all-targets -- -D warnings`, and `git merge-tree --write-tree origin/master HEAD`.

## Finding map (design review round 1)

| Finding | Resolution |
| :--- | :--- |
| Sol P0-1: read-only enforcement at every dispatch; redirects; headers; PM directdl | A1, A2, Inv. 3 |
| Sol P0-2: credential grant; host-side sensitive fields | A2, Inv. 2 (guarantee stated precisely; full host-side response projection rejected: it would move every provider's parser into the host and defeat the plugin model) |
| Sol P0-3 / Neon P0-1: cursor opacity and binding | A7 |
| Sol P0-4: dispatch-time admission; typed rate limits | A3 |
| Sol P0-5 / Neon P0-7: account inventory vs cache truth; async refresh | A4 |
| Sol P0-6: durable-miss authority | A4 |
| Sol P0-7 / Neon P0-3: selector identity; 0-based; memo; retry | A5, A3 |
| Sol P0-8 / Neon P0-4: deterministic mixed loading; v1 fixtures | A6, A10 |
| Sol P0-9 / Neon P1-14: bounded lifting; nested caps; heap gates | Inv. 4, A9 |
| Sol P0-10 / Neon P0-6 / Neon P1-10: bounded lens work; driver priority; plan assertions | C3 |
| Sol P0-11 / Neon P0-5: one row per work; edge directions; casts | C3, C6 |
| Sol P0-12 / Neon P1-12: real data source; truthful `media_id` | C6, C1 |
| Sol P0-13 vs Neon Q5: addon subtitles | B4 (ships in 3B; stricter view) |
| Neon P0-2: exact routes; redacted `etag`; conditional validation | A1, A2 |
| Sol P1 order/cursor / Neon P2-15 | C1, C4 |
| Sol P1 resource type + prefix / Neon P1-13 | B1, B2 |
| Sol P1 manifest refresh off warm path | B2 |
| Sol P1 wire semantics / Neon P1-8 | A8 |
| Neon P1-9: statement cache; `total_estimate` | C3 |
| Neon P1-11: per-provider ask; typed outcomes | A4, A3 |
| Neon P2-16: `StringOrSeq`, `?`, cascade | C1, C7, C2 |
| Neon P2-17: staging, budgets, refunds | A10, A3 |
| Sol P2: legacy discovery pin through the router | Inv. 6, C7 |

## Revision 3 amendments (design re-check round 2)

These supersede earlier text where they conflict.

**Part B.**
- **Clauses, never unions.** A resource keeps `Vec<ResourceRule>` (at most 16), each one `(types, prefixes)` after top-level inheritance. A `(type, id)` candidate matches only if **one** rule accepts both, so `[{movie, tt}, {anime, kitsu:}]` never admits `(anime, tt…)`.
- **Long-form omission.** A long-form entry with no `idPrefixes` anywhere means "unrestricted" upstream. Velvet deliberately narrows it to `["tt"]`.
- **Refresh triggers.** Ordinary configured scrapes and subtitle lookups trigger the shared detached refresh when an entry is stale, under the same publication guard as probes.
- **Subtitle-only addons are valid.** `probe_manifest` accepts manifests offering `stream` **or** `subtitles`. Scrapes skip addons without a stream resource, and subtitle lookups skip addons without a subtitles resource.
- **Subtitle failures are distinguishable.** `fetch_addon_subtitle` keeps an expired, unknown, or changed ticket (→ 404) apart from a fetch failure (→ 502).
- **Subtitle fetches.** File fetches send `accept: */*` and go through `send_capped(2 MiB)` and the existing normalizer.
- **Subtitle caches.** Addon-backed subtitle caches are invalidated when addons change. OpenSubtitles and addon searches fail independently.
- **Coordinates:**
  - `resolve_work` uses `movie` for movies and `tv` otherwise;
  - `relative_episode` = `relative_unit`, else the request episode when the alias has no span, or a season-only span matching the season;
  - an episode request never emits a bare anime id;
  - a target alias with its own span is mapped into that numbering, and skipped when the span doesn't cover the episode;
  - candidate types try `series`, then `anime`, for episodes, and `movie`, then `anime`, for anime films.

**Part C.**
- **Raw hits are capped before dedupe.** Raw index hits are capped per pinned driver branch *before* grouping or dedupe, and the driver reuses that bounded set.
- **Walk chunks are debited up front.** Each chunk counts against the visit budget before it's fetched.
- **Hydration is per-work bounded.** Tags are capped per work, never an unbounded `IN`.
- **Tests count rows.** Tests assert rows visited, not only plan text.
- **The cursor freezes traversal choices.** It carries the effective sort and any resolved defaults (the season and season year), and continuation uses them. A `relevance` continuation whose driver no longer fits is a fixed 400: `cursor is stale; restart the lens`.
- **`total_estimate`:**
  - driver plan: the filtered count without the cursor predicate, so it's stable across pages;
  - walk plan: only when it's the first page and `!has_more`;
  - otherwise: `None`.
- **`media_id`.**
  - **Candidate:** an un-spanned confirmed TMDb alias, by the **alias** kind (`movie` → `movie:N` even in the anime domain; `tv` → `anime:N` / `series:N` by domain); else the legacy key rewrite.
  - **Emission:** only when `catalog_items` holds exactly that id, so the detail route can serve it offline too.
- **Evidence import:**
  - **Atomic.** A work and its aliases are created atomically, and tag replacement is atomic, through small additive `pub(crate)` helpers appended to Foundation 1's `impl VelvetDb`.
  - **Span-aware.** Identity resolves through `resolve_work` (`Resolution::Ambiguous` → skip), and credits and relations name works through `work-ref { ids, kind, span }`.
  - **Tags are replaced only when the evidence carries tags.**
  - **Legacy-owned works keep their identity fields but gain empty metadata.**
- **Smaller fixes:**
  - tag slugs are `[a-z0-9_-]{1,64}`;
  - `season` requires `season_year`, but not the reverse;
  - the studio driver is `DISTINCT`;
  - partial-index predicates are repeated explicitly;
  - `relevance` is available whenever any driver fits and positive tags exist.

## Finding map (design review round 2)

| Finding | Resolution |
| :--- | :--- |
| Sol R2 P0-1 / Neon R2 P0-1: unknown torrent order | A5 (`option<u32>`, `exact-file` with `byte-length`, host re-check, verified account-ref fast path) |
| Sol R2 P0-2: v1 lift ceiling | Inv. 4 (v1 keeps 128 MiB) |
| Sol R2 P0-3: allowance as a transport invariant; one-shot refunds | A3 (`retry::never`, `settle`) |
| Sol R2 P0-4: Premiumize cache-check route | A2 (GET kept, citing production evidence; body parsing deliberately avoided) |
| Sol R2 P0-5: SQL input caps before dedupe | Rev. 3, Part C |
| Sol R2 P0-6 / Neon R2 P1-6: atomic, span-aware import | Rev. 3, Part C; WIT `work-ref` |
| Sol R2 P1-7 / Neon R2 P1-5: frozen cursor choices; `total_estimate` | Rev. 3, Part C |
| Sol R2 P1-8 / Neon R2 P2-2: clause matching; refresh triggers | Rev. 3, Part B |
| Sol R2 P1-9 / Neon R2 P1-2: account expiry and ref eviction | A4 |
| Sol R2 P1-10 / Neon R2 P0-2: truthful `media_id` | Rev. 3, Part C |
| Sol R2 round-1 partials: read-only for all requests, query values, short secrets, validator binding, durable-negative rule, memo expiry, duplicate eligibility, play-path `Retry-After` | A2, A3, A4, A5, A6, A7 |
| Neon R2 P1-1: v2 no-redirect transport split | A3 (`send_no_redirect` on a dedicated client + real-socket test) |
| Neon R2 P1-3: subtitle-only addons, 404 vs 502, cache invalidation | Rev. 3, Part B |
| Neon R2 P1-4: coordinates, movie kind, type pairs | Rev. 3, Part B |
| Neon R2 P2-1 / P2-3 / P2-4: slug regex, DISTINCT, partial predicates, refund caps, page validation | Rev. 3, Part C; A3; A7 |

## Revision 4 amendments (design re-check round 3)

These supersede every earlier statement they touch.

**Part A.**
- **Real-Debrid exact identity.** RD's `id − 1` torrent order stays a **heuristic** for scraper `fileIdx` hints only.
  - **What RD reports:** `file-idx = none` in `inventory-file` and `selected-file`. `provider-file-id` is the RD file id.
  - **Exact selection:** an exact selector with a `file-idx` returns `unsupported` on RD. Exact selection goes by `provider-file-id` (from `inspect`), optionally cross-checked by `byte-length`.
- **Account-ref fast path.** It's taken only when the referenced torrent's hash is the requested one, it has **exactly one** selected file, that file is the chosen one, and there's exactly one link. Otherwise the add flow runs.
- **Legacy loading.** v1-only components keep the historical export choice (catalog, then scraper, then debrid) when they export several interfaces. The exact-one rule applies to v2 and mixed components, and a v1 fixture pins it.
- **Echo guarantee at the HTTP boundary.** Every secret a v2 injection places, auxiliary ones included (Trakt's OAuth bearer), must be at least 8 bytes of RFC 3986 unreserved characters. No percent, form, or JSON encoding changes such a value, so the raw-spelling scrubber covers every encoded echo. Other credentials are refused for v2.
- **Per-attempt `Retry-After`.** There's no provider-wide hint.
  - **Oracle paths** carry the typed delay in each outcome.
  - **The play path** carries it in the legacy text (`… retry after N s`), and `velvet_plugins::retry_after_from_message` reads it back for that attempt's penalty. That's the one-line `http.rs` change, besides the allowance constant.
- **ETag handles** bind to the page they validate (that page's cursor handle) and the effective page size, as well as everything A7 binds.
- **Account fencing:**
  - an invalidation records its time, and a staging page observed before it can't republish that hash;
  - the snapshot is not served once its last completed sweep is older than 30 min;
  - a fresh `unknown` tombstone in `debrid_cache_state` (what `invalidate_ready` writes after a failed play) newer than a snapshot entry suppresses and evicts that positive, so failed plays evict through Foundation 2's existing write, with no new `http.rs` hook;
  - snapshots are in memory and generation-bound, so nothing account-dependent is persisted across credential rotation.
- **Per-key coordinates.** `ScrapeTarget.anime` carries only aliases whose own numbering **is** the work-relative numbering: an un-spanned alias, or a span whose `ep_start` equals its `work_ep_start` and whose season is unset or 1.
  - **Shifted aliases** are left out of v2 queries and addon targets (a deliberate, documented loss: the IMDb or TMDb coordinates still scrape).
  - **The un-spanned fallback** to the request episode applies only to season unset or 1.
- **WIT changes.** `credits`, `relations`, and `change-assertion` carry `kind: option<media-kind>`, because TMDb and Trakt movie and TV ids collide. `work-ref` = `{ primary: alias-assertion (namespace, kind, id, exact span), corroborating: external-ids, kind }`.

**Part C.**
- **Import identity** never goes through `resolve_work`, which is a playback resolver that can fold cours into whole series. Every asserted id (`ids` fields, `aliases`, a `work-ref`'s primary alias) is looked up **exactly**: `(namespace, entity_kind, external_id, normalized span_json)` on confirmed aliases through `idx_entity_aliases_identity`.
  - A spanned id matches only the same span.
  - An un-spanned id matches only `span IS NULL`.
  - The resolved set of works decides: 0 → create (a work) or skip (a credit or relation); 1 → update or attach; 2 or more → skip and count as ambiguous.
  - A `work-ref` whose corroborating ids resolve to a different work is skipped as conflicting.
- **Atomic per assertion.** Each work assertion is one cancellation-safe transaction covering work, aliases, titles, tags, and schedule. Each credit or relation assertion is one transaction. Small additive `pub(crate)` helpers appended to Foundation 1's `impl VelvetDb` reuse its connection recovery and post-commit cache publication.
- **One driver budget.**
  - **Shared cap.** Driver probes share **one cumulative raw-hit budget of 1,000 rows** across all branches (16 tags count against the same 1,000).
  - **Overflow.** An overflow sentinel row rejects the driver; it's never truncated. The executor moves to the next driver, or walks.
  - **Consistency.** Membership, ordering, and the count come from that one bounded set, read under one connection lock. The brain's single connection mutex makes that a consistent snapshot.
- **Bounded hydration.**
  - **Aliases:** at most 8 raw alias rows per work through `idx_entity_aliases_work`; overflow suppresses `media_id`.
  - **Tags:** a new `idx_work_tags_work_rank (work_id, is_spoiler, rank DESC, tag_slug)` makes top-5 tag hydration a 5-row seek per work.
- **Cursor order of operations:**
  1. Authenticate the cursor first.
  2. Substitute its frozen season defaults only where the request omits them, and its frozen effective sort only when the requested sort is `relevance`.
  3. Hash **both** the requested and the effective sort, plus the explicit or frozen defaults, into `fp`.
- **Count semantics.** `total_estimate` is exact for the current request's snapshot. The graph can change between pages.

## Finding map (design review round 3)

| Finding | Resolution |
| :--- | :--- |
| Sol R3 P0 exact RD playback | Rev. 4 A (RD `file-idx = none`, exact by provider id, verified single-link fast path) |
| Sol R3 P0 atomic import / Neon R3 P0-1 identity collapse | Rev. 4 C (exact-span lookup, 0/1/2+ rule, one transaction per assertion) |
| Sol R3 P0 bounded driver results / Neon R3 P2-3 overflow | Rev. 4 C (shared 1,000-row budget, overflow sentinel, one snapshot, bounded alias hydration) |
| Sol R3 P0 `work-ref` span ownership | Rev. 4 A (WIT `work-ref.primary`) + C |
| Sol R3 P0 legacy multi-export loading | Rev. 4 A |
| Sol R3 P0 v2 echo guarantee | Rev. 4 A (unreserved-charset rule for every injected secret) |
| Sol R3 P1 ETag binding | Rev. 4 A |
| Sol R3 P1 per-attempt `Retry-After` / Neon R3 P2-3 stale hint | Rev. 4 A |
| Sol R3 P1 account fencing / Neon R3 P2-3 eviction wiring | Rev. 4 A (invalidation times, max served age, tombstone-driven eviction) |
| Sol R3 P1 per-key coordinates / Neon R3 P1-1 | Rev. 4 A (identity-offset aliases only; season guard) |
| Sol R3 P2 count semantics | Rev. 4 C |
| Neon R3 P1-2 `kind` on credits, relations, changes | Rev. 4 A (WIT) |
| Neon R3 P2-1 cursor `fp` order | Rev. 4 C |
| Neon R3 P2-2 tag hydration index | Rev. 4 C |

## Revision 5 amendments (design re-check round 4)

- **The echo guarantee is enforced by scanning every encoding, not only argued from the charset.** Every v2 response header and body goes through two scrubbers before it's lowered into guest memory:
  - the literal and form-encoded scrubber, as before;
  - `policy::redact_encoded`, which matches each configured secret spelled with **any** mix of `%XX` (either hex case) and JSON `\uXXXX` escapes.

  Candidates are found with `memchr`, and a buffer without `%` or `\` is returned untouched, with no scan or allocation. The v2 credential charset narrows to `[A-Za-z0-9._-]`: `~` is dropped because form encoding escapes it.
- **Real-Debrid exact selection fails closed without a stable identity.** RD file ids are scoped to one torrent record, and `resolve` may select on a new record. So an exact selector on RD must carry `provider-file-id` **and** a stable in-torrent identity: `file-path` (new optional field on `exact-file`) or `byte-length`. The plugin verifies both on the record it selects, and returns `unsupported` without them.
- **The ETag wording in the WIT** now says the handle for *this same page* (same cursor, same page size).
- **Durable cache rows are provider-global truth.** `debrid_cache_state` rows come only from check-cache answers and resolve outcomes, which describe the provider's cache, not one account. Account-derived positives live only in the in-memory, generation-fenced snapshot and are never persisted.
- **Edges attach only through a unique primary match.** A credit or relation attaches only when its `work-ref.primary` alias resolves to exactly one work. Corroborating ids can only **veto**, and when colliding namespaces (TMDb, Trakt) need an entity kind, it comes from `work-ref.kind`, else `primary.kind`.
- **Index use:**
  - **Import identity** seeks `idx_entity_aliases_lookup (namespace, entity_kind, external_id, state = 'confirmed')` and filters `COALESCE(span_json, '')`. That's bounded by one external id's alias fan-out, capped at 32 rows, and overflow is ambiguous.
  - **Tag hydration** with spoilers included is two 5-row seeks on `idx_work_tags_work_rank` (`is_spoiler` 0 and 1), merged in Rust.
  - **`media_id` hydration** reads only the legacy partial index (`idx_entity_aliases_legacy_work`, at most 1 row) and a new lens-owned partial index, `idx_entity_aliases_work_tmdb ON entity_aliases(work_id) WHERE namespace = 'tmdb' AND state = 'confirmed' AND span_json IS NULL`, with `LIMIT 2`: one row emits, two suppress. That replaces the 8-row cap, which could falsely suppress well-mapped works.
- **Coordinates:**
  - **Anime keys are withheld** from v2 queries and addon targets whenever the request has a provider episode but no `relative_episode`.
  - **Identity-offset spanned aliases** are also checked for `[ep_start, ep_end]` containment.

## Finding map (design review round 4)

| Finding | Resolution |
| :--- | :--- |
| Sol R4 P0 v2 echo guarantee | Rev. 5 (`redact_encoded` on every v2 header and body + tests; charset without `~`) |
| Sol R4 P0 RD file-id scope | Rev. 5 (`exact-file.file-path` / `byte-length` required on RD, verified on the selected record) |
| Sol R4 P1 ETag page binding | Rev. 5 (WIT wording; binding per Rev. 4) |
| Sol R4 P1 account fencing / durable rows | Rev. 5 (durable rows provider-global; snapshot in memory and fenced) |
| Sol R4 P1 unique primary match | Rev. 5 |
| Sol R4 P1 index bounds / Neon R4 P2-1, P2-2 | Rev. 5 |
| Neon R4 P1-1 `~` in the charset | Rev. 5 |
| Neon R4 P1-2 targeted `media_id` hydration | Rev. 5 |
| Neon R4 P2-3 coordinate edge cases | Rev. 5 |

## Revision 6 amendments (design re-check round 5)

- **Path identity is verifiable end to end.** `selected-file` carries `file-path` (in-torrent, no leading `/`). For an exact selector with a `file-path`, the host requires that path to match the plugin's report.
  - **Real-Debrid exact selection requires `file-path`.** A byte length alone can't tell two equally sized files apart after ids are reassigned on a new record, so a size-only exact selector is `unsupported`. The size remains an optional extra check.
- **The ETag boundary is stated in the WIT.** Callers outside the host hold only an opaque handle. The host verifies it (plugin, op, arguments, cursor, page size) and hands the guest **its own earlier validator** in `page-request.if-none-match`.
- **The encoding-aware scrubber keeps bounded scratch space.**
  - **No position list.** It makes one copy-on-first-match pass per secret and never records match positions.
  - **The response cap holds after scrubbing** ("[redacted]" can lengthen a body over a short secret).
  - **Tested** against a body made entirely of escaped echoes.
- **Account-served plays aren't cache truth.** `ResolvedPlayback.account_scoped` is set whenever a resolve was handed an account ref. The play path records `mark_ready` only when it's false, a one-condition edit next to the two allowance lines.
- **Import identity caps raw hits before the span filter:** `SELECT … FROM (SELECT span_json, work_id FROM entity_aliases INDEXED BY idx_entity_aliases_lookup WHERE … AND state = 'confirmed' LIMIT 33) WHERE COALESCE(span_json, '') = ?`. More than 32 raw rows counts as ambiguous.

## Revision 7 amendments (implementation review)

The implementation review (Sol and Neon, both REJECT at `886b7eb`) found divergences between this document and the code, and a few gaps in the document itself. These amendments are what shipped.

- **Credentials and transport.**
  - The v2 dispatch client never uses an environment proxy (`no_proxy`): the public-only resolver always decides where a credentialed request connects. Own test binary.
  - Addon subtitle files are refused, never cached or served, when their **decoded** content (after gzip and UTF-16/CP1252 normalization) spells any configured secret, literally, form-encoded or through `%XX` / `\uXXXX`. Long addon URL path segments (≥ 16 bytes) are redaction values on their own.
  - `secret_values` is longest-first, like the literal needles.
- **Allowances and metering.**
  - v1 requests are metered (untagged), so budget settlement charges what a v1 check sent. v1 policy is otherwise unchanged; the v2 metadata limits (id length, 64 hosts, role dedup, name/version caps) apply to v2 components only.
  - Resolve permits settle against the requests a resolve actually sent (`resolve_debrid_metered`).
  - **Real-Debrid's worst case fits its allowance and deadline with its cleanup:** account probe + five add-flow requests + `DELETE` = 7 of 7, at 2.5 s per request (17.5 s < 20 s). A failed unrestrict through the account's own link is the answer (no add flow behind it), and the host forgets a ref after any non-rate-limit failure through it.
  - Never-honourable exact selectors (`file-idx`; RD without `file-path`) are refused before any request.
- **Rate limits.** Cache checks return a typed `rate-limited` instead of unknowns. `Retry-After` (delta-seconds, ≤ 1 day) is read **host-side** from every 429/503 a call receives and fills a guest's `rate-limited(none)`, for debrid and evidence providers alike. This replaced parsing in each guest, which cost ~4 KB per plugin.
- **Generations.** A resolve looks its account ref up under the generation of the store it runs with. `account-hashes` reports the generation its page was read under; a refresh drops such pages and stops before spending budget once credentials rotate. A definitive play miss evicts the hash from the account snapshot and the host's ref map **at once**, fenced against in-flight sweeps.
- **Coordinates and ids.**
  - `ScrapeTarget.tmdb_episode` carries TMDb's own coordinates when the brain remapped the provider ones for IMDb: `tmdb:` addon ids use them, and the v2 `tmdb` key is withheld when the numbering differs.
  - Base32 and hex info hashes canonicalize to one key in cache checks, legacy resolves and the brain's `normalize_hash`.
  - Alias kind `work` (Wikidata) is accepted at the Wasm boundary and documented in the WIT.
- **Manifest learning (B2 restored).** A cold IMDb target with another id (TMDb or anime) starts the detached manifest fetch, so a `tmdb:`-only addon is learned without a probe. Only a target whose sole id is IMDb never fetches.
- **Import (C6).**
  - Spans compare by meaning: an omitted `work-ep-start` and an explicit `1` are one span (canonical on write; the bounded fan-out is decoded and canonicalized on read), and aliases already held by the matched work are not rewritten.
  - Relations never create works (the Rev. 5 rule): an unresolved end skips the assertion.
  - Bounded writes: each new title indexes its own tokens (no whole-work rebuild), titles stop at 64 per work, and a tag replacement reads at most `keep + 64` rows in primary-key order and deletes at most 64. The import reads are production constants checked by the plan test.
- **Smaller fixes.** An empty `conditional` is unconditional; scrape targets carry the TMDb id a media id implies; the v2 JSON helper drops parse errors unformatted (−4.6 KB per v2 plugin).

## Finding map (implementation review)

| Finding | Resolution |
| :--- | :--- |
| Sol P0-1 subtitle content echo | Rev. 7 (decoded-content refusal + router test; segment redaction values) |
| Sol P0-2 env proxy | Rev. 7 (`no_proxy` + `v2_no_proxy` test binary) |
| Sol P0-3 v1 refund | Rev. 7 (v1 metering; RD v1 meter test) |
| Sol P0-4 RD cleanup allowance | Rev. 7 (worst case 7/7 with `DELETE`, 2.5 s requests; transport-log test) |
| Sol P0-5 generation races / Neon P1-6 | Rev. 7 (store-generation lookup; page generation; refresh fence; store redactions; rotation test) |
| Sol P0-6 remapped TMDb coordinates / Neon P2-11 | Rev. 7 (`tmdb_episode`; key withheld; media-id TMDb id) |
| Sol P0-7 unbounded import work | Rev. 7 (incremental tokens, title cap, bounded tag deletes; heavy-work test; plan test) |
| Sol P0-8 relation stub works / Neon P2-9 | Rev. 7 (removed; test corrected) |
| Sol P0-9 span canonicalization | Rev. 7 (both spellings tested both ways) |
| Sol P0-10 v1 loader limits | Rev. 7 (v2-only) |
| Sol P0-11 / Neon P1-7 sizes | Governor decision (A); A10 amended; measurements below |
| Sol P1-12 / Neon P0-1 rate limits | Rev. 7 (typed failures; host-side `Retry-After`; tests on both shipped components) |
| Sol P1-13 Wikidata `work` | Rev. 7 |
| Sol P1-14 cold TMDb-only addons | Rev. 7 (B2 restored; learning test) |
| Sol test claims (flood, plans, log, perf names, whitespace) | Flood asserts the hostcall-fuel trap; import reads in the plan test; successful echoing download in the log test; `REPRESENTATIVE_P95` / `BUDGET_BOUND_P95`, reported only under the gate; whitespace fixed |
| Neon P0-2 mutation before `unsupported` | Rev. 7 (refused up front; zero-request tests) |
| Neon P0-3 failed play vs snapshot | Rev. 7 (synchronous eviction; sweep-fence test) |
| Neon P1-4 longest-first secrets | Rev. 7 (+ overlap test) |
| Neon P1-5 base32 | Rev. 7 |
| Neon P1-8 resolve settlement | Rev. 7 |
| Neon P2-10 empty conditional | Rev. 7 |
| Neon P2-12 snapshot for `known_uncached` | Follow-up (no shipped provider emits both) |
| Neon P2-13 torbox/alldebrid query rules | Follow-up (tighten to `Query::Keys` before either ships) |
| Neon P2-14 lying-guest e2e | Test through `debrid-v2-probe`: the host refuses a mismatched served file |

## Revision 8 amendments (final re-check, round 1)

Sol rejected `886b249` again (ten findings on deeper interleavings); Neon approved with changes (one P1, three P2). These amendments supersede the matching Rev. 7 text.

- **Subtitle refusal holds across rotation.** The host captures the compiled secret set when the download is requested; the brain refuses a file whose decoded content spells a secret from that set **or** the current one, revalidates the ticket before caching or serving, and rechecks cached bytes once the credential generation has changed. The check is one Aho-Corasick pass over the bytes plus one over their escape-decoded view (what a standard decoder reveals), linear whatever the number of secrets. Addon config segments also contribute their decoded credential values: the percent-decoded segment, its long `[A-Za-z0-9._-]` tokens, and the string values of a base64(url) JSON config (≤ 16 per segment).
- **Generation fences cover dispatch and eviction.** An account page is only sent when the store's generation equals the one the cursor was read under. Ref and snapshot eviction carry the failing resolve's generation (returned by `resolve_debrid_metered`) and touch only state of that generation; a caller holding an older generation never resets a newer snapshot.
- **A resolve's deadline covers execution only.** Queueing for a guest-call slot is bounded separately (10 s, refused before anything is sent); the 20 s window then belongs to the call, so the 17.5 s worst case (probe + add flow + cleanup) always has its cleanup time.
- **One coordinate per query.** The v1 query drops a TMDb id whose numbering was remapped for IMDb; the v2 `tvdb` key is sent only when the work-relative numbering it was chosen for equals the provider coordinate; a v2 scraper that accepts only TMDb gets a TMDb-coordinate query (one call per scraper either way).
- **Alias reads are bounded.** A scrape reads at most 64 aliases per work by an index seek and withholds anime ids beyond that; imports stop adding aliases at 64 per work. An alias is "already held" when any row for the id and work means the same span, whatever its state or spelling, so a user's contested alias is never re-added as confirmed.
- **Backoff is the upstream's, not the guest's wording.** The meter flags a 429, or a 503 with `Retry-After`, for v1 and v2 calls alike, and the oracle backs off on that flag even when the check returned answers. Guests return `rate-limited` only when nothing was answered yet; a limit on a later chunk keeps the answers already read.
- **Hash spellings.** `normalize_hash` keeps the caller's lowercased spelling (persisted release facts, outcomes and cache rows stay keyed as before), v1 plugins receive that spelling as they always did, and canonical hex is used for v2 calls and the in-memory snapshot and ref keys. Each spelling is asked and answered under its own key.
- **Import cleanup is exact.** A tag replacement is all-or-nothing over at most 512 rows (a work holding more is left unchanged). A title whose normal form changed rebuilds the work's token index from at most 65 titles; a work past the title cap keeps the stored form.
- **Perf labels.** The 27-partition worst case asserts it exhausts the 4,096-row budget (`BUDGET_BOUND_P95`); the anime-only case asserts it finishes inside the budget and is gated as an exhaustive walk (`EXHAUSTIVE_WALK_P95`).
- **Neon's P2s.** `resolve_debrid_on` meters its v1 fallback. Candidate hashes keep the scraper's spelling (re-keying them would strand persisted rows); duplicate spellings of one torrent are each answered under their own key.

## Finding map (final re-check, round 1)

| Finding | Resolution |
| :--- | :--- |
| Sol RC1 P0-1 / Neon RC1 P1-1 subtitle rotation | Rev. 8 (fetch-time + current secret sets, ticket revalidation, cache recheck; decoded config values; rotation router test) |
| Sol RC1 P0-2 generation fences | Rev. 8 (page admission, generation-scoped eviction, stale-reader throwaway; tests) |
| Sol RC1 P0-3 cleanup deadline | Rev. 8 (execution-only deadline; queue/timeout unit test) |
| Sol RC1 P0-4 numbering at the Wasm boundary | Rev. 8 (v1 TMDb drop, TVDB rule, TMDb-coordinate query; unit tests on the guest inputs) |
| Sol RC1 P0-5 alias fan-out | Rev. 8 (capped seek + per-work cap; plan test; overflow test) |
| Sol RC1 P1-6 rate limits | Rev. 8 (meter flag + oracle backoff; partial-chunk test) |
| Sol RC1 P1-7 base32 | Rev. 8 (spellings preserved for persisted keys and v1) |
| Sol RC1 P1-8 import cleanup | Rev. 8 (atomic tags; bounded re-normalization; tests) |
| Sol RC1 P1-9 matcher cost | Rev. 8 (Aho-Corasick; 2 MiB / 200-secret linearity test) |
| Sol RC1 P2-10 perf labels | Rev. 8 |
| Neon RC1 P2-2 sticky aliases | Rev. 8 (state- and spelling-blind identity; test) |
| Neon RC1 P2-3 v1 meter on `resolve_debrid_on` | Rev. 8 |
| Neon RC1 P2-4 candidate base32 | Rev. 8 (declined in favour of Sol P1-7: spellings stay; each is answered) |

## Revision 9 amendments (final re-check, round 2)

Sol rejected `801a908` (four P0, four P1 on interleavings and bounds); Neon approved with changes (two P1 on backoff, P2s). These amendments supersede the matching Rev. 8 text.

- **Subtitle publication.** The fetch captures its secret set and ticket after it is admitted (holding its addon permit). The brain then runs one validation per credential snapshot (secrets of the request and of the snapshot, plus ticket liveness), publishes the bytes stamped with that generation, and serves them only if the generation is still the same; otherwise it validates again (three tries, then a refusal, never unchecked bytes). A cached entry carries a serial: a re-check re-stamps only the entry it checked, never a replacement.
- **Redaction coverage.** Decoded config values are no longer truncated (the segment's length bounds them) and the JSON walk is iterative. Both scrubbers (the verbatim matcher and the guest-bound `redact_encoded`) decode the standard JSON escapes (`\/`, `\\`, `\"`, `\b`, `\f`, `\n`, `\r`, `\t`) besides `%XX` and `\uXXXX`. A matcher that cannot be built fails closed (every check matches).
- **Bounded scrape resolution.** The play path resolves its TMDb id through `scrape_resolve_work`: a capped prefix probe of the external id's aliases (`LIMIT 65`) first, and no resolution past the cap.
- **The remap retry is TMDb-numbered throughout.** It carries the TMDb (and anime) ids at TMDb's coordinates and no IMDb id.
- **Account refs.** A ref is never overwritten by one from an older generation; publication checks the generation under the refs lock; a rotation retires only older-generation refs; a resolve that sent no request (refused while queueing) or was rate limited evicts nothing.
- **Backoff.** `Retry-After` is read as delta-seconds or an IMF-fixdate; the meter's wait is clamped to 1 s ..= 10 min. After an upstream limit a v2 call sends nothing more except cleanup (the host refuses it), so a 503 the guest reads as an upstream error still stops the remaining chunks. The resolve path and the account refresh back off on the meter's flag as the cache check does.
- **Aliases.** An identity probe that fills its 33-row window without finding the alias fails closed (no insert). Imports keep every asserted identity (dropping one could split a work later); the scrape read stays capped and withholds ids past it.
- **Token rebuilds are bounded.** A re-normalization rebuilds the token index only while the work holds at most 4,096 token rows (an indexed `LIMIT 4097` probe); otherwise the stored form is kept and nothing is deleted.
- **Kept as is:** guest-bound scrubbing keeps the exact per-secret escape matcher (`redact_encoded`) rather than the matcher fast path, so overlapping escape spellings stay covered; its cost is `memchr`-bounded per secret on responses capped at `MAX_RESPONSE_BYTES`.

## Finding map (final re-check, round 2)

| Finding | Resolution |
| :--- | :--- |
| Sol RC2 P0-1 subtitle validation races | Rev. 9 (admitted capture; single-snapshot validate; generation-fenced publish; serial-scoped re-stamp; cached re-check test) |
| Sol RC2 P0-2 / Neon RC2 P2-3 decoded credentials | Rev. 9 (no truncation; JSON escapes in both scrubbers; fail-closed matcher; 17-value and `\/` tests) |
| Sol RC2 P0-3 unbounded external-id lookup | Rev. 9 (`scrape_resolve_work`; plan test) |
| Sol RC2 P0-4 retry numbering | Rev. 9 (`play_targets`; unit test of both targets) |
| Sol RC2 P1-5 ref races | Rev. 9 (generation-ordered insert, locked publication, retire-before, no eviction without sends; unit test) |
| Sol RC2 P1-6 / Neon RC2 P1-1, P1-2 backoff | Rev. 9 (HTTP-date; clamp; host stop after a limit; resolve and refresh penalties; 503 three-chunk test) |
| Sol RC2 P1-7 / Neon RC2 P2-4 alias overflow | Rev. 9 (fail-closed probe; identities kept; scrape cap) |
| Sol RC2 P1-8 token delete | Rev. 9 (token-range probe; overflow test) |
| Neon RC2 P2-5 scrub fast path | Kept as is (exactness of guest-bound scrubbing) |
| Neon RC2 P2-6 test gaps | Cached re-check, stale page generation, v1 `resolve_debrid_on` meter, hex + base32 in one call |

## Revision 10 amendments (final re-check, round 3)

Sol rejected `009e7e4` on one P0 (a pre-existing leak through addon stream metadata) and five P1s. These amendments supersede the matching Rev. 9 text.

- **Client-visible stream text is scrubbed.** Every scraped stream's title and filename (addon and Wasm, torrent and ticketed) passes the literal, form-encoded and escape-aware redactors for the credentials in force when the scrape began and at merge, before ranking or returning it.
- **Escapes spell any UTF-8 scalar.** `\uXXXX` decodes to the full scalar (surrogate pairs joined, a lone surrogate left literal), and secret values are no longer limited to ASCII, in both the verbatim matcher and the guest-bound scrubber. v1 responses now get the same escape-aware scrub as v2 (the v1 WIT and route policy are unchanged; only echoed secrets differ).
- **Play numbering follows the retry.** A torrent found by the TMDb-numbered retry is recorded (media, TMDb episode, hash; bounded); a play of it selects its file at TMDb's coordinates, never remapped to IMDb's.
- **The post-limit exception is host-verified.** After an upstream limit only a `DELETE` labelled cleanup in a mutating call may go out (still under the route table).
- **A rate-limit answer keeps its signal.** For a 429 or 503 the transport returns status and headers even when the body is oversized, broken or stalled (read for at most a second; the body then comes back empty).
- **Cooldowns before refunds.** The resolve path, the account refresh and the cache oracle install the cooldown before settling the permit, so nothing queued for that provider is woken first.
- **Smaller fixes.** The bounded scrape resolver normalizes the id exactly as the resolution reads it; a fresh subtitle download never evicts a cached entry another fetch published; the token-range probe runs only when a rebuild is possible, once per transaction; a cooldown takes the upstream's `Retry-After` first and the plugin's own figure when the header has none.

## Revision 11 amendments (final re-check, round 4)

Sol rejected `bd5ba9f` (one P0, three P1); these amendments supersede the matching Rev. 10 text.

- **Every client-visible addon field is scrubbed or refused.** A ticket's title and filename are scrubbed before it is minted (an over-long filename is dropped whole, never cut), and the play path scrubs the filename again with the current credentials. A playback redirect target that spells a credential (decoded config values included) is refused (`LeaksSecret`). A stream whose info hash or URL spells a credential is dropped. Fields over the candidate cap are dropped whole before scrubbing, so the work stays bounded.
- **Numbering rides each route.** The host reports which hashes only TMDb-numbered routes found (a `tmdb:` addon pair at TMDb's coordinates, or a v2 TMDb-coordinate query) while the target's coordinates are IMDb's (`scrape_all_target_numbered`); the brain marks those from the primary scrape as well as everything the TMDb retry found, in a bounded map sized for several resolves (8,192 marks). A hash an IMDb route also found is not marked.
- **The rate-limit signal survives the fetch deadline.** Callers' outer guards add 1.5 s to a request's own timeout, so the transport's own timeout (and its 429/503 header-keeping path) always resolves first.
- **Cleanup is tied to the call's own record.** After an upstream limit, the only request a call may send is an authenticated `DELETE` of a record that same call created: the host records ids from successful creation answers (`CREATED_RECORDS`; Real-Debrid `addMagnet`) and checks the delete route against them.
- **Smaller fixes.** A title's re-normalization is decided on its own (a language change beside it no longer skips it); scrape resolution is one capped indexed read whose rows are the ones ranked; the cache oracle installs one cooldown per provider with the same precedence as the other paths (header, typed delay, a v1 plugin's worded wait, default).
- **Neon's round-4 additions.** An addon scrape reads its addon URLs and their credentials as one snapshot (under the context lock, in `update_secrets`' order) and that snapshot joins the request-time and current ones in the metadata scrub; a fresh subtitle publish that has to re-validate updates or evicts its own entry; the sandbox test reflects the key escaped (`%XX`, `\u`, `\/`) and proves no spelling reaches a v1 guest's output.

## Finding map (final re-check, round 3)

Neon approved `009e7e4`; its three P2s are folded here.

| Finding | Resolution |
| :--- | :--- |
| Sol RC3 P0 stream metadata | Rev. 10 (request + current scrub of titles and filenames; router test with torrent and ticketed echoes) |
| Sol RC3 P1 Unicode escapes / v1 lowering | Rev. 10 (scalar decoding with surrogate pairs; non-ASCII values; v1 escape-aware scrub; test) |
| Sol RC3 P1 retry play numbering | Rev. 10 (TMDb-numbered marks; play skips the remap; unit test) |
| Sol RC3 P1 cleanup label | Rev. 10 (DELETE in a mutating call only) |
| Sol RC3 P1 broken 429/503 bodies | Rev. 10 (status and headers kept; real-socket test) |
| Sol RC3 P1 cooldown order | Rev. 10 (penalty before settlement in all three paths) |
| Sol RC3 P2 / Neon RC3 P2-1 resolver normalization | Rev. 10 (normalized probe; 65-alias overflow test with padded input) |
| Sol RC3 P2 refused fetch eviction | Rev. 10 (serial-only eviction) |
| Sol RC3 P2 / Neon RC3 P2-2 eager token probe | Rev. 10 (lazy, once per transaction) |
| Neon RC3 P2-3 doc comment, guest wait | Rev. 10 |

## Finding map (final re-check, round 4)

| Finding | Resolution |
| :--- | :--- |
| Sol RC4 P0 ticket / hash / redirect disclosure | Rev. 11 (scrub at mint and play; dropped credential hashes; refused targets; play-path router test; hash test) |
| Sol RC4 P1 play numbering | Rev. 11 (per-route reporting; primary and retry marks; 8,192-mark map; route test; capacity test) |
| Sol RC4 P1 stalled body at the deadline | Rev. 11 (outer guard grace; stalled-429 socket test) |
| Sol RC4 P1 cleanup target | Rev. 11 (created-record table; refusal test with the probe; worst-case test keeps the allowed cleanup) |
| Sol RC4 P2 language vs re-normalization | Rev. 11 (combined-change test) |
| Sol RC4 P2 hydration outgrowing the probe | Rev. 11 (single capped read) |
| Sol RC4 P2 oracle cooldowns | Rev. 11 |
| Sol RC4 P2 oversized metadata | Rev. 11 (dropped whole before scrubbing) |
| Neon RC4 P0-1, P1-2, P1-3, P2-1, P2-2, P2-3 | Same items as Sol RC4 (Rev. 11) |
| Neon RC4 P1-1 addon snapshot | Rev. 11 (consistent ctx + routes snapshot in the scrub) |
| Neon RC4 P2-4 own subtitle entry | Rev. 11 |
| Neon RC4 P2-5 v1 escape scrub test | Rev. 11 (sandbox test with escaped reflections) |

## Revision 12 amendments (final re-check, round 5)

Sol rejected `1dec060` on one P0 and two P1s (round 5 counted only defects reachable in ordinary deployments as P0/P1).

- **Playback targets are checked against the admitted credentials too.** The ticket's route and its credential context are read as one snapshot; the redirect target must spell neither those credentials nor the current ones, and is checked before it is cached or returned (a cached target is checked again). The ticket filename is scrubbed against both.
- **Each primary scrape decides its own marks.** For every hash a remapped primary scrape found, the mark is set when only TMDb-numbered routes found it and cleared otherwise, so an earlier scrape's mark never outlives an IMDb-numbered find of the same torrent. (Eviction needs more than 8,192 newer marks, which only TMDb-only finds under a remap create.)
- **A rate limit is recorded when its headers arrive.** The transport reports status and headers to the calling guest's meter through a task-local the moment they are received, so a whole-call deadline (the 5 s cache check) that cancels the call while the body stalls still leaves the backoff signal; the fan-out reads the meter after a timeout.
- **Smaller fixes.** A scraped hash is checked as given and as stored (lowercased), and must not be a case-folded spelling of (part of) a credential; fields that could never become a candidate (an oversized URL or hash) are dropped before any check; the worded-wait parser is case-insensitive; ticket metadata is scrubbed outside the ticket lock.
- **Neon's round 5** approved with changes: its P1 is the playback item above; the v1 boundary test now runs through the TMDb catalog plugin (whose items are not scrubbed again afterwards) with a percent-escaped echo.

## Finding map (final re-check, round 5)

| Finding | Resolution |
| :--- | :--- |
| Sol RC5 P0 playback rotation | Rev. 12 (admitted + current check before caching; decoded-credential redirect test) |
| Sol RC5 P1 stale marks | Rev. 12 (note / clear per scrape; unit test) |
| Sol RC5 P1 whole-call deadline | Rev. 12 (header-time observation; cancelled-call socket test) |
| Sol RC5 P2 lowercase hash, worded case, ticket lock | Rev. 12 |
| Neon RC5 P1-1 playback snapshot | Same item as Sol RC5 P0 (Rev. 12) |
| Neon RC5 P2-1 v1 boundary test | Rev. 12 (escaped echo through the v1 TMDb catalog plugin) |
| Neon RC5 P2-2 bounded / case-folded hash checks | Rev. 12 (test with an upper-case configured key) |

## Revision 13 amendments (final re-check, round 6 delta)

Sol's delta re-check of `2500387` confirmed the playback-rotation P0 and the cancelled-call rate-limit P1 resolved, and left the numbering P1 partial.

- **Marks follow the torrent, and the newest note wins eviction.** Marks are keyed by the canonical hash (hex and base32 spellings of one torrent share a mark, so an IMDb-numbered find under either spelling clears it), and noting a mark again makes it the most recent (least-recently-noted eviction, stale queue entries skipped lazily and compacted).
- **Smaller fixes.** Playback re-checks the target and scrubs the filename against one final snapshot (after the pre-cache check against the admitted and current ones); the raw hash cap applies after trimming; the mark update uses a binary search over the producer's sorted list.
- **Neon's round 6** approved `2500387` (task-local observer isolated per call and covering both ABIs). Its two P2s: the case-folded credential check now compares only a valid info hash (an invalid one never becomes a candidate, so it cannot cause a false drop), and the distinct credential values are lowercased once per merge, with repeated snapshots of one context skipped.

## Finding map (final re-check, round 6 delta)

| Finding | Resolution |
| :--- | :--- |
| Sol RC6 P1 (partial) numbering marks | Rev. 13 (canonical keys; refresh-on-note eviction; spelling and turnover tests) |
| Sol RC6 P2 two playback snapshots | Rev. 13 |
| Sol RC6 P2 raw hash cap before trim | Rev. 13 |
| Sol RC6 P2 quadratic mark update | Rev. 13 |
| Neon RC6 P2 case-folded check on invalid hashes | Rev. 13 (gated on a valid info hash) |
| Neon RC6 P2 per-candidate secret folding | Rev. 13 (folded once per merge; contexts deduplicated) |

## Revision 14 amendments (final re-check, round 6b delta)

Sol's narrow confirmation of `2f407c4` found five of the six round-6 items resolved and the numbering marks still partial in one case: within one scrape, numbering was decided per spelling, so an IMDb-numbered find of a torrent in base32 and a TMDb-numbered find of it in hex left a mark when the TMDb candidate came last.

- **Numbering is decided per torrent within a scrape.** The host groups the routes that found a hash by its canonical hash before deciding, and lists every spelling of a torrent that only TMDb-numbered routes found; an IMDb-numbered find under one spelling clears the others, in either merge order.
- **Smaller fixes.** A scraped hash is trimmed before the length cap, so padding never reaches the credential matchers; clearing a mark removes it instead of refreshing it, so a cleared entry never displaces a live mark.

## Finding map (final re-check, round 6b delta)

| Finding | Resolution |
| :--- | :--- |
| Sol RC6b P1 mixed spellings in one scrape | Rev. 14 (canonical grouping; test in both merge orders, failing without the change) |
| Sol RC6b P2 padded hash reaches the matchers | Rev. 14 (trimmed before the cap) |
| Sol RC6b P2 clearing refreshes a mark | Rev. 14 (removed; unit test with queue compaction under repeated refresh) |

## Measurements

**Component sizes** (`plugins/build.sh`, release, `wasm-tools validate`d; clean rebuilds vary by a few bytes):

| Component | Bytes | Budget | vs v1 baseline |
| :--- | ---: | ---: | ---: |
| `realdebrid` (v2) | 127,203 | 133,000 | +14.8% (110,785) |
| `premiumize` (v2) | 114,242 | 118,394 | +6.1% (107,631) |
| `realdebrid-v1` fixture | 110,785 | — | frozen |
| `premiumize-v1` fixture | 107,623 | — | frozen |

**Real-Debrid ablation** (what the extra bytes buy). As approved at `886b7eb`: the v2 ABI with v1-equivalent features was **120,656 B (+8.9%)**, and the full plugin 131,705 B; the extra ~11 KB bought `account-hashes`, read-only `inspect` and the verified account-ref fast path. Re-measured on the Rev. 7 source (variants generated from it by stubbing those features; the v2 JSON helper change since `886b7eb` saves ~4.6 KB in every variant; Rev. 8 adds 11 B):

| Variant | Bytes | Step |
| :--- | ---: | ---: |
| v1-equivalent features | 117,633 (+6.2%) | — |
| + `account-hashes` | 124,023 | +6,390 |
| + read-only `inspect` | 125,389 | +1,366 |
| + account-ref fast path (shipped) | 127,186 | +1,797 |

**Runtime heap** (`tests/v2_memory.rs`, counting allocator): 100 rounds of v2 debrid calls (typed check, inspect, account hashes, fast-path resolve, add-flow resolve) after warm-up retain **0 bytes**; 16 concurrent hostile evidence floods each fail with the hostcall-fuel trap at a peak host heap of **0.2 MiB**.

**Lens latency** (release, 5,000 works, p95; `VELVET_PERF_GATES`): see "Gates" for the final run. Representative pages stay under `REPRESENTATIVE_P95` (5 ms). Of the two ~1%-selective worst cases (overflowing driver), the 27-partition one spends the whole 4,096-row visit budget (`partial`, gated at `BUDGET_BOUND_P95`, 15 ms) and the anime-only one finishes its walk inside it (gated at `EXHAUSTIVE_WALK_P95`, 15 ms): lowering the budget to 2,048 was tried and broke first-chunk progress across 27 partitions (the walk-progress tests), so the budget stays and the bound is named.

## Triad sign-offs and measurements

**Design** (revisions 1–6): Gemini 4 Neon approved with changes at round 4 (zero P0s); GPT-6.2 Sol approved with changes at round 6 (no P0s).

**Implementation** (revisions 7–14). Where the reviewers disagreed, the stricter answer won; from round 6 on, the Governor scoped each check to the delta since the last one.

| Round | Commit | GPT-6.2 Sol (xhigh) | Gemini 4 Neon (high) |
| :--- | :--- | :--- | :--- |
| Implementation review | `886b7eb` | REJECT | REJECT |
| Final re-check 1 | `886b249` | REJECT | APPROVE-WITH-CHANGES |
| Final re-check 2 | `801a908` | REJECT | APPROVE-WITH-CHANGES |
| Final re-check 3 | `009e7e4` | REJECT | APPROVE |
| Final re-check 4 | `bd5ba9f` | REJECT | REJECT |
| Final re-check 5 | `1dec060` | REJECT (1 P0, 2 P1) | APPROVE-WITH-CHANGES (1 P1) |
| Round 6 delta (`1dec060..`) | `2500387` | REJECT (1 P1 partial) | **APPROVE** (2 P2) |
| Round 6b delta (`2500387..`) | `2f407c4` | REJECT (1 P1) | — |
| Round 6c delta (`2f407c4..`) | `8c8c35f` | **APPROVE** | — |
| Round 6b delta (`2500387..`) | `2fb6dab` | — | **APPROVE** (no findings) |

Every finding is traced to its resolution in the finding maps above. Open follow-ups (none blocks the merge): the `known_uncached` snapshot (Neon P2-12); TorBox and AllDebrid `Query::Keys`; moving 3A's Premiumize pin resolver onto `resolve_debrid_on`; v2 scraper hints on `StreamCandidate`; a production evidence plugin (F4); the v1 client's proxy behaviour; Real-Debrid's id−1 heuristic.

### Gates

Run unpiped on `2fb6dab` (the code of the pushed head; later commits touch only this document):

| Gate | Result |
| :--- | :--- |
| `./scripts/verify.sh --tier2` | exit 0 in 129 s: 629 Rust tests (strict Wasm plugins, CLI, MCP), Zig core + UI, Android armv7 + arm64 cross-compile, contracts |
| `./scripts/verify.sh --perf` | exit 0 (release) |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |
| `git merge-tree --write-tree origin/master HEAD` | clean against `3a83bc4` (PR #53 merge) |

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

Other release gates in the same run: ranking 500 candidates in 0.67 ms (v2 median 0.31 ms); 500-key release-facts lookup 3.43 ms; 500-row cache-state upsert 3.26 ms; dual-write heartbeat p95 0.17 ms.

**Components and heap:** `realdebrid` v2 127,203 B (budget 133,000), `premiumize` v2 114,242 B (budget 118,394); 100 rounds of v2 debrid calls retain 0 bytes; 16 concurrent hostile v2 floods peak at 0.2 MiB of host heap; a 1 MiB hostile manifest peaks at 1.03 MiB and retains nothing.
