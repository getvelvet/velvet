# Work Identity, Aliases, Graph & Watch Receipts

Foundation 1 gives every title Velvet knows one canonical **work**, maps any number of external ids onto it, and records who watched which unit of which cut. It lives in [`crates/velvet-db/src/works.rs`](../crates/velvet-db/src/works.rs) (schema, legacy bridge, reconcile), [`works/api.rs`](../crates/velvet-db/src/works/api.rs) (the `VelvetDb` API), and [`works/text.rs`](../crates/velvet-db/src/works/text.rs) (title normalization). Wire types are in [`crates/velvet-proto/src/works.rs`](../crates/velvet-proto/src/works.rs).

Nothing the TV or Web Remote calls changed. Every existing endpoint, JSON contract, and `watch_progress` reader behaves exactly as before.

## Tables

| Table | Holds |
| :--- | :--- |
| `work_id_sequence` | Durable, monotonic work-id allocator. A deleted work's id is never handed out again, so a delayed alias or receipt can't land on another title. |
| `works` | One row per franchise, movie, series, cour, OVA, ONA, special, short, or extra. Anime structure is first-class: a franchise holds cours and films directly, with no synthetic `season` row. `domain` (`movie` / `tv` / `anime`) sets the watched threshold. |
| `entity_aliases` | External ids → works, deliberately **not** 1:1. One TMDb show can map to several anime cours, each with a `span_json` such as `{"season":1,"ep_start":25,"ep_end":47}`. Uniqueness is `(namespace, entity_kind, external_id, work_id, COALESCE(span_json, ''))`, so re-imports never duplicate. Each alias carries `confidence`, `provenance`, and a `state` of `confirmed`, `proposed`, or `contested`. |
| `work_titles` | Localized titles (`en`, `romaji`, `native`, `synonym`, `alt`) plus a folded `norm_title` key. |
| `work_title_tokens` | Derived search index (see below). It can be rebuilt from the titles at any time. |
| `work_tags` | AniList-style tags weighted 0–100 with an `is_spoiler` flag. |
| `entity_edges` | The typed graph. An edge reads "`src` *kind* `dst`": `X sequel_to Y` means X comes after Y; `work directed_by person`; `person acted_in work`; `X part_of_franchise F`. |
| `watch_receipts` | Audience-aware progress per `(viewer, work, unit kind, season, unit range, cut)`. A merged double episode is one receipt covering `1..=2`. Viewer defaults to the silent `household`, so the TV never prompts. |

## Resolution

`resolve_work(namespace, kind, id, hint)` ranks every alias of an external id:

1. Spans that don't cover the hinted episode are dropped.
2. Ranking order is state first, then user decisions over automated ones, then a covering span over a whole-show alias (whole-show wins when there's no hint), then confidence, narrower span, and lowest id.
3. Equally supported aliases of different works come back as `Resolution::Ambiguous`. So do several cour-only matches with no hint. Velvet never guesses an identity.

An empty `EpisodeHint` (no season, no episode) resolves exactly like no hint.

`ResolvedWork.relative_unit` translates a provider episode into the work's own numbering:
- TMDb S1E30 inside a span starting at 25 is cour episode 6.
- When one work spans several provider seasons, each season's span carries `work_ep_start`, so TMDb S2E1 can map to work episode 13.

`resolve_legacy_media_id` accepts `movie:123`, `series:456`, `anime:456`, `tv:456`, a bare number, or `tt…`. Legacy titles are answered from memory.

Aliases with provenance `user` are sticky: an automated import never overwrites them. The `legacy` namespace is reserved for the bridge.

## The legacy bridge

`watch_progress` stays the source of truth for everything the legacy API can express.

- **One work per legacy title.** Every legacy title key gets one work, recorded as `('legacy', 'work', '<title key>')` with the same key `history_tombstones` use, such as `movie:27205` or `show:95479`.
  - TMDb and IMDb ids also get a `seed` alias. If a confirmed work already exists for that id, it is adopted instead of duplicated — unless that work already holds household/default receipts at legacy coordinates. Those native receipts would otherwise be handed to the projection.
  - If something else already maps the id — a curated franchise, a cour span, or another spelling earlier in the same batch — the seed is only `proposed`, so it never creates an ambiguity.
  - A work belongs to at most one legacy key, and the database enforces this.
- **The projection space.** This is viewer `household`, cut `default`, on a legacy-backed work, at a coordinate a legacy row can express:
  - an episode row maps to `episode`;
  - season 0 maps to `special`;
  - a row with no episode maps to `film`.
- **What a projected receipt holds.** Inside that space a receipt is always the *winning* legacy row:
  - the newest `last_played` wins;
  - ties go `series:` → `anime:` → `tv:`, the episode-detail rule;
  - rows covered by a tombstone never project.

  Receipts store the reported `watched` flag. Reads apply 88% for anime and 90% otherwise, so a later tv → anime promotion takes effect without rewriting anything.
- **Single, batch, remove, and restore** each update the projection in the same transaction, under the same connection lock, as the legacy write.
  - A native `upsert_watch_receipt` that lands inside the projection space is routed through the legacy write path instead, so tombstones apply.
  - Only shapes every legacy reader understands can be routed: a whole film, a seasonal episode (season ≥ 1), or a season-0 special. Other projection-space coordinates are rejected.
  - Receipts outside the space are native: other viewers, other cuts, merged ranges, recaps, and non-legacy works. History removal, tombstones, and reconcile never touch them.
- **Domain promotion.** A catalog write that shows a tv-domain title is anime promotes its work atomically, on all four catalog write paths. Promotion only goes tv → anime, never back.
- **Removal scope (a deliberate decision).** `remove_history` deletes the legacy rows and rebuilds the title's projection from the rows that survive. That means spellings it doesn't remove, such as `show:<raw>`, that are newer than the new tombstone — usually none. Nothing else is touched.
  - This keeps `removed_rows`, Undo tokens, and the TV's Undo gate byte-identical.
  - No native household writer exists yet. A future one must extend `remove_history` to snapshot its own receipts under the same `removal_id`.
- **Every open reconciles** the projection against `watch_progress`.
  - On first open this is the backfill.
  - After a pre-Foundation-1 binary has written history, it is the repair.
  - On a consistent database it costs two narrow scans and writes nothing.

## Local title search

Turso 0.8 has no FTS5 in this workspace's configuration. A test asserts that, so the design gets revisited if it ever changes. Search runs on `work_title_tokens` instead:

- **Folding:** titles fold diacritics (romaji macrons included) and full-width forms to ASCII, lowercase, drop apostrophes, and treat other punctuation as spaces.
- **Tokens:** every word becomes a token. Each title also gets two *whole-title* tokens: one marker plus the complete normalized title, and a second marker plus the article-stripped title. They are never truncated, and titles are bounded at 1,024 bytes on write, so distinct titles never share a token. Both query forms (full and article-stripped) probe both title forms. So "A-Team" finds "The A-Team", and "The A-Team" finds "A-Team". Each work ranks by its best (exact-first, then shorter) pair. That is exactly what SQL orders each probe by, so merging the probes' top-N lists is exact. That gives canonical and alternative titles the same exact/prefix tier, independent of custom sort titles.
- **Word tokens:** Every suffix of each CJK run does too, so `巨人` finds `進撃の巨人`. A compact form with no spaces is added as well, so `rezero` finds `Re:Zero`.
- **Ranking:** exact title matches first, then whole-title prefixes, then word matches.
  - Each tier ranks *distinct works* inside SQL, so one work's many titles never crowd out another work.
  - SQL orders by the same key the final ranking uses (matched length, sort title, id) before `LIMIT`, so the limit never changes the winner.

Search returns at most 2,000 hits per query; larger limits are clamped, and every tier applies the same limit. On 5,000 works with 4 titles each, release p50 is ≈0.4 ms and p95 ≈1.2 ms. The gate is p95 < 5 ms.

`works.tokenizer_version` in `brain_kv` records the tokenizer. It is checked before reconcile on every open. Bumping `TOKENIZER_VERSION`, or finding the stamp missing on a database that already has works (an interrupted upgrade), rebuilds every work's tokens in one transaction.

Titles are bounded at 1,024 bytes when written: on create, or when an update changes the canonical title. Longer titles stored earlier stay editable. Legacy-derived titles are trimmed and clamped, and fall back to their title key — or `work <id>` — when nothing printable is left. Blank titles written by earlier builds — including titles made only of Unicode whitespace — are repaired during the tokenizer rebuild that a version bump forces.

## Franchise spines and next units

`franchise_spine(work)` collects a franchise's members plus every work reachable through `sequel_to` / `prequel_to`.

- **Order:** works are ordered topologically, with priority by ordinal, then year, then id.
- **Cycles:** each strongly connected component is condensed and emitted as a group, so `A ↔ B → C` still puts C after both. Spines report `cycle_broken` and `truncated` (cap 512).

`next_unwatched_unit(viewer, work, policy)` walks that spine:

- **Single-sitting works:** films and single-episode specials or OVAs are one unit.
- **Counted works:** cours, OVAs and ONAs with an `episode_count` enumerate `1..=n` in work-relative numbering.
- **Seasonal series:** TMDb-style `series` works are known only from their receipts. After the furthest watched episode, the next unit is the earliest played-but-unwatched episode at or beyond that season's next gap, if one exists. Otherwise it's the first open episode of a later season someone already started. Only after that does it extrapolate, and an extrapolated unit is flagged `speculative`.
- **Policies:** `Frontier` means catch-up — the first unwatched unit after the furthest watched one. `FirstIncomplete` means the first gap, for screening plans.
- **No per-unit enumeration:** selection works on merged receipt intervals. A merged range of any length counts in full, and a huge `episode_count` costs nothing.

A partial merged receipt reports its whole unit range in `ResumePoint`.

## Crew & collection graph and local recall (Wave 3A)

The graph only holds what the household touches. Opening a title's Detail (or a Tonight lens row) hydrates *that* title's director or creator, composer, cinematographer, studio or network, and collection, plus the provider's title count for each, then stops. Nothing walks outward from there. A title's graph is re-read at most every 14 days; a cold Detail waits at most 4 s for it before answering. Brain side: [`velvet-brain/src/connections.rs`](../crates/velvet-brain/src/connections.rs). Read side: [`velvet-db/src/works/graph.rs`](../crates/velvet-db/src/works/graph.rs). Wire types: [`velvet-proto/src/connections.rs`](../crates/velvet-proto/src/connections.rs).

| Table | Holds |
| :--- | :--- |
| `entity_names` | Display name, folded `norm_name` and provider title count for every credit node (`person`, `studio`, `collection`), written in the same transaction as the edge that introduced it. |
| `entity_name_tokens` | Prefix-searchable name tokens, so "deakins" or "evan call" is one index range scan. |

**Connections on a title.** `select_connections` keeps one node per fixed slot, in this order: director or creator, composer, studio, collection. Cinematographers never take a slot. Nodes with fewer than two titles are dropped, and a title gets at most four. Detail payloads carry the result as `connections` (omitted when empty), and `GET /api/v1/media/{id}/connections` returns the same list as a bare JSON array.

**Connection Walls.** `GET /api/v1/connections/{kind}/{id}?role=&local=1&device=`, where `kind` is `person`, `studio` or `collection`. Kind, id and role must name one node or the brain answers `400` before asking any provider: `person` takes `tmdb:person:<n>` or `anilist:staff:<n>` (`al:staff:<n>`) with a person role, `studio` takes `tmdb:company:<n>`, `tmdb:network:<n>` or `anilist:studio:<n>` (`al:studio:<n>`) with `produced_by`, and `collection` takes `tmdb:collection:<n>` with `in_collection`. With `local=1` it answers from the local graph only (the instant first paint). Without it, one cached provider call (a filmography, a collection, a company's newest page) enriches the wall, waiting at most 5 s before answering locally with `enriched: false`. People come back newest first, collections in release order, with a ready summary (`11 films · 4 watched`).

**Recall.** `GET /api/v1/recall?q=` is the sub-50 ms local-first tier: title tokens, entity names, works reached through a matched entity, and spoiler-safe tags, every probe an index range scan and never a provider call. It returns up to 12 `works` plus Entity Hops (`Director · Denis Villeneuve — 6 titles`, `Studio · A24`) and `elapsed_us`. TV and Phone Remote paint it first, then merge `/api/v1/search` without moving a painted row.

**"4K ready".** `print_ready` is set only when this TV's last resolve of that film picked a cached, unvetoed winner whose stored `release_facts` row measured a 2160p picture. A `2160p` file name beside container or audio facts is not enough. The ledger is in memory and per device: a restart forgets, and a later resolve without one clears it. Each verdict is bound to the TV's own enrolled id (a TV bearer can't write for another TV) and to the film actually scraped (`movie:<tmdb>` or a native `work:<id>` whose client-named TMDb, IMDb and work ids all agree), and stamped with when its resolve started, so a slow older resolve never undoes a newer one.

**Tonight pages** are cached for six hours, except a page whose detail lookups failed upstream and came out empty or under-filled: that one is served as-is and rebuilt on the next request.

## Connection safety

`VelvetDb::lock_conn` repairs whatever a cancelled request future left on the shared connection:

- a transaction left open is rolled back;
- a COMMIT whose cache publish never ran makes the caches reload from disk.

Every cache-publishing commit goes through `commit_and_publish`, which brackets the COMMIT so an interruption is detectable.

Receipt timestamps are fixed-width UTC (`…T12:00:00.000000000Z`), so text comparison and `ORDER BY` in SQL are always chronological.
