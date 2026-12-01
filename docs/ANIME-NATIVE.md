# First-Class Anime on Velvet (Foundations 0–3)

Velvet treats anime as a native vertical built directly on Foundations 0–3 (Works Graph & Franchise Spine, Byte Truth & Goose v2, Print Pins & Structural Timelines, and WIT v2 & Declarative Lenses) — with **zero TMDb, IMDb, or Cinemeta critical-path dependency** and **zero required API keys** for anime discovery, metadata, curation, and scraping.

## 1. Zero-Key WIT v2 Plugins (`velvet:provider@0.2.0`)

All three plugins are compiled from MoonBit to sandboxed Wasmtime Components in `plugins/dist/`:

- **`plugins/anilist/impl.mbt`** (`evidence-plugin`, `graphql.anilist.co`):
  - Serves `read_lens` (`seasonal:<year>:<season>`, `airing`, `trending`, `popular`, `films`, `ova`, `genre:<slug>`, `tag:<slug>`, `studio:<anilist studio id>`, and Brain-private `ids:<id1>:...` / `episodes:<id>`), `lookup_work`, and `search`.
  - Emits works, aliases (`anilist`, `mal`), Latin + native titles, spoiler-flagged tags with ranks, `work_schedule` (`season`, `season_year`, `next_airing_at`, `next_episode`), studio/staff credits (`produced_by`), and franchise relation edges (`sequel`, `prequel`, `parent`, `side_story`, `alternative`, `spin_off`, `summary`).
  - Every work page (lenses, search, lookup) also carries each work's main animation studio as a `studio` credit (`studios(isMain:true)`), so ordinary lens warms create `produced_by` edges. The host keeps credits on lookup/search/read-lens pages (relations still drop). `studio:<id>` always credits the queried studio.
  - `episodes:<id>` returns AniList `streamingEpisodes` as `extra` work assertions numbered by an `anilist_episode` alias span (title + https thumbnail). The Brain reads them for episode stills/titles and never imports them as works.
  - Strips HTML from descriptions and maps HTTP `429` + `Retry-After` to typed `RateLimited` failures.
- **`plugins/seadex/impl.mbt`** (`scraper-plugin`, `seadex.moe`):
  - Queries SeaDex's PocketBase API by AniList ID (`alID`), skips private-tracker and `<redacted>` entries, and emits public info-hashes with `curation-hint` (`seadex:best|alt[;dual]`) and `release_group`.
- **`plugins/nyaa/impl.mbt`** (`scraper-plugin`, `nyaa.si`):
  - Runs at most 2 bounded RSS queries (`c=1_2`, episode + batch) through a zero-DTD XML reader, extracting `infoHash`, seeders, byte size, `[Group]`, and batch `size_scope`.

## 2. Anti-Spoofing Curation Fusion & Goose v2 Signals

- **`crates/velvet-plugins/src/v2.rs`**: Parses WIT v2 `ScrapeHints`, preserves `release_group` and `size_scope` (per-`file_idx`), and enforces **host-verified anti-spoofing** — only the built-in `seadex.component.wasm` component (verified by filename, manifest ID, and `allowed_hosts == ["seadex.moe"]`) may assert `curation-hint` tiers; any other plugin's curation hints are dropped before fusion.
- **`crates/velvet-plugins/src/lib.rs`**: Fuses SeaDex curation hints onto matching canonical `info_hash` candidates from other scrapers (e.g. Nyaa) so a cached Nyaa/debrid candidate inherits `Community pick` / `Dual audio` when its hash matches SeaDex, and gates `nyaa` / `seadex` strictly to anime targets.
- **`crates/velvet-ranker/src/v2.rs`**: Supplies plain-word `veto_line(veto)` copy (e.g. `"This TV can’t play this video format"`, `"This TV can’t show this Dolby Vision"`, `"No subtitles or dub in your language"`) populated on every vetoed `StreamCandidate`.
- **`crates/velvet-brain/src/lib.rs` & `scrape_target.rs`**:
  - `parse_tmdb_id` strictly accepts `movie|series|anime|tv|show` prefixes and never swallows `al:` or `work:`.
  - `scrape_target::anime_coordinates_native` resolves `(work_id, anilist_id, mal_id, title)` directly from the local Works Graph without TMDb.
  - `rank_with_goose_v2_signals` feeds `curation`, `pin_lineage_match` (via `VelvetDb::print_pin`), per-work `audio_mode` (`sub` / `dub` / `dual`), `has_hi10p_hw`, and `size_is_file` into Goose v2.

## 2b. One Anime Identity (live-testing polish, 2026-12)

- **Namespace-safe ids.** `velvet_db::parse_tmdb_media_id` only parses `movie:` / `series:` / `tv:` / `anime:` (and the internal `show:` key). `al:<id>` and `work:<id>` are never TMDb ids anywhere: progress fallbacks, history hydration candidates, Up Next anchors, progress aliasing and Brain hydration all go through it. Native Continue Watching / History titles hydrate from the works graph (`hydrate_anilist_work`) under their own id with `work_id` attached.
- **Self-heal.** On startup `purge_poisoned_native_catalog_rows` deletes `al:<n>` / `work:<n>` catalog rows whose cached `ids.tmdb == n` (unless a confirmed TMDb alias on that work proves it) plus their TMDb hydration marker; the startup hydration passes rebuild them from AniList.
- **TMDb ↔ AniList crosswalk** (`crates/velvet-brain/src/anime_crosswalk.rs`). There is no offline TMDb→AniList table, so links come from a strict match in both directions: TMDb → AniList through the plugin's `search` (TMDb names), and AniList → TMDb through TMDb `/search/tv` (franchise root's English/Romaji titles; needs a TMDb key) for works discovered on This Season / Studios / Genres. A match needs an exact folded title, a first-air year within one, an episodic format (films/OVAs/specials rejected), a minimum score and a unique winner (ties never guessed). Searches are tri-state (`Found` / `NotFound` / `Retryable`): only a search that ran and found nothing caches a miss (`anime:xwalk:tmdb:<id>` / `anime:xwalk:al:<id>`, a day); rate limits, missing slots and transport errors retry. Each direction is single-flight. Spans (`provenance = "crosswalk"`) cover one TMDb season per cour, one flat season over several cours (Frieren 209867 S1E1–28 → cour 1, S1E29–38 → cour 2) and long entries over several TMDb seasons (one span per season, cumulative `work_ep_start`); a trailing airing cour stays open-ended. Links re-reconcile when stale (new sequels, new TMDb seasons) without downgrading good spans when TMDb is unreachable. Reverse links run on Work detail (bounded) and in the background for lens cards.
- **Everywhere on the spine.** `/api/v1/works/by-media/anime:<tmdb>` lands on the cour holding the newest legacy progress; unmatched shows (and shows whose newest legacy bookmark no span covers) `404`, and the TV silently falls back to `/api/v1/series/{tmdb}`. Legacy TMDb progress is overlaid onto spine units; the spine's active cour follows the newest in-progress unit (native or mapped legacy) unless something was finished after it. Continue Watching gives watched native titles a spine Up Next (next unit, or the next main cour's first episode as its own card) and never resurfaces a legacy card whose franchise has newer native progress. Popular, Trending, Search, warm rails, CW and History anime cards carry their known `work_id`; Latin titles come from the work or cached TMDb alternative titles (misses warm in the background). Native cards never expose the crosswalk TMDb id; stream resolve instead maps a cour unit through its span so IMDb-only scrapers search the show's own numbering (cour 2 E2 = S01E30) while AniList/SeaDex/Nyaa stay cour-local. Season-rail labels strip the shared franchise prefix (`Season 2`, `Movie: …`).
- **Art.** `MediaItem.poster_has_title` (default `true`, omitted when `true`) is `false` for raw AniList `coverImage` key art; linked works prefer TMDb's poster, 16:9 backdrop and clearlogo (`anime_enrich.rs`), and units take TMDb episode stills/titles through the crosswalk span, else AniList `streamingEpisodes`, else the numeral slate.
- **Backdrops.** `velvet-artwork` frames 1280×720 backdrops for the TV hero window (`BACKDROP_COMP_FRAG_SRC` mode 0: art right of `x ≈ 0.40`, fading from `0.70 × hero height`): `1.15..=2.35` keeps `resize_to_fill`; ultra-wide banners span the full width pinned to the top (bottom edge feathered); portraits are scaled past full height, top-anchored and flush right with a soft left edge; both sit on a blurred ambient capped near warm Mineral Obsidian. Landscape crops of portrait art keep the faces. Non-TMDb backdrop and landscape cache keys carry `frame-v3` so older framings regenerate.
- **Studios on boot.** `/api/v1/anime/discovery` merges discovered studios with a verified flagship roster (MAPPA 569, ufotable 43, Madhouse 11, Kyoto Animation 2, Wit Studio 858, CloverWorks 6222, Bones 4, A-1 Pictures 561, Science SARU 6145, Studio Ghibli 21, Trigger 803, Toei Animation 18, Production I.G 10, Shaft 44), capped at 14, and is served whenever AniList is installed; a studio's first tap warms its works via `studio:<id>`.

## 3. Brain Work-Native Endpoints (Additive)

Queryless `GET /api/v1/discovery` stays **byte-identical** for legacy clients. All new anime-native capabilities are additive:

| Route | Purpose |
| --- | --- |
| `GET /api/v1/anime/discovery` | Season (`On Air`, current + previous cour), real anime genres/tags, dynamic `Studios` (index-pinned on `idx_entity_edges_dst`), and `Films` / `OVAs & Specials` / `Short Runs` |
| `GET /api/v1/feed/lens:*` | Paged lens feeds (`lens:on_air`, `lens:season:<y>:<s>`, `lens:tag:<slug>`, `lens:studio:<id>`, `lens:films`, `lens:ova`, `lens:short_runs`) with paced AniList cold-warming (`24 req/min` rolling window) |
| `GET /api/v1/works/by-media/{media_id}` | Resolves `al:<id>`, `work:<id>`, or legacy `anime:<tmdb>` to full `WorkDetailResponse` |
| `GET /api/v1/works/{work_id}` | Hydrates franchise relations (`ids:...`), studio credits, **Franchise Spine**, unaired-episode clamping, `next_unwatched_unit`, `crosses_format`, and Latin-safe display titles |
| `GET /api/v1/works/{work_id}/units` | Paginated unit slice for long-running shows |
| `GET\|POST /api/v1/works/{work_id}/units/{unit}/timeline` | Work-native structural timeline (AniSkip via confirmed MAL alias + MKV chapters + `?actual_duration_ms=` ±15s duration guard + `suppress_up_next` post-credits stinger guard) |
| `GET\|POST /api/v1/works/{work_id}/prefs` | Per-work `audio_mode` (`sub`, `dub`, `dual`) API inherited automatically by `/api/v1/streams/resolve`; TV track selection follows the actually selected audio track language |

## 4. Living-Room TV & Remote Craft

- **Hardware Truth & Outcome Loop (`client-tv/android/`)**:
  - `WorkDetailAdapter` + `LoadWork` / `LoadWorkSeason` route native `al:` / `work:` cards directly to `/api/v1/works/{work_id}` and `/api/v1/works/by-media/{media_id}` — never passing AniList IDs into TMDb `/api/v1/series/{tmdb_id}` — and stamp per-cour `work_id` across multi-cour Franchise Spine playback & Up Next.
  - `DeviceProfiles` + `MainActivity.probeCodecs()` probes API 29+ hardware-accelerated `AVCProfileHigh10` (`has_hi10p_hw`, explicitly `false` on `AFTDCT31` / `sabrina` and API < 29).
  - `MainActivity` reports `POST /api/v1/playback/outcome` (`ok` + `ttff_ms` on first frame, `decoder_error` / `network_error` classified strictly by Media3 error code range on captured session) and skips `veto != 0` candidates in `selectAutoPlayFallbacks`.
  - `TrackCatalog.pickAnimeTracks` implements the shared Sub / Dub / Signs & Songs / Commentary contract (including `"English [Full + Songs]"` and Japanese-only fallback under `"dub"` mode) tested identically in Rust and Kotlin against [`testdata/anime-track-policy.json`](../testdata/anime-track-policy.json).
- **Projection Room × Monolith UI (`client-tv/engine/`)**:
  - **Anime Discovery Tabs**: Keeps 6 tabs (`Continue Watching · This Season · Studios · Genres · Lists · History`) and automatically falls back to `Trending` / `Popular` when season or studio data is empty — zero empty shells.
  - **Spine-first routing**: every episodic anime card opens Work detail first (`load_work` with the card's `work_id` and, for legacy `anime:<tmdb>` cards, a `tmdb_id` fallback the shell uses only on `404`). A spine answer (`work_native`) switches the screen to the cour's native id.
  - **Textless poster scrim**: posters with `poster_has_title == false` get a bottom obsidian scrim and a Newsreader ivory title (≤2 lines, ≥20px) drawn with the focus spring; titled posters stay pure artwork.
  - **Back climbs one tier**: grid → category strip (selection, feed and scroll kept) → top tabs → drawer, and the footer names each step (`Back  Summer 2026`, `Back  Tabs`, `Back  Menu`).
  - **Source Picker**: Displays Goose v2 `provenance` with file size appended (`· {size}`), `—` in Pewter when height is unknown (never `SD`), hides `Audio unverified` on non-optical rooms, shows `Played cleanly here` when proven (`why & (1 << 27)`), and renders `veto_line` in the wide middle column at full Stone contrast (`>= 4.5:1`) with `OK Play anyway`.
  - **Fore-Edge Scrub Bar & Stinger Guard**: Renders 2px vertical chapter ticks in `SCRUB_BAR_FRAG_SRC`, suppresses Up Next / Credit Dark when `suppress_up_next == true`, and labels skip actions contextually (`Skip Opening` / `Watch Opening`, `Skip Credits`, `Skip Preview`) across both TV and Web Remote.
  - **Editorial Day-0 Slates & Local Airing Clock**: Renders centered Newsreader episode numeral slates when `still_path == null` (deduplicating the row numeral on both focused and unfocused rows), and formats next-episode times in 12-hour local living-room time (`E8 · In 25 min`, `Tonight 11:30 PM`, `Tomorrow 11:30 PM`, `Sat 11:30 PM` in Stone). All TV display strings stay within the Latin font atlas (`U+0020..=U+017F`).

## 5. Verification Proof

- `crates/velvet-brain/tests/anime_native_e2e.rs` verifies the full vertical slice (AniList cold lens → Franchise Spine + unaired clamping → `/api/v1/anime/discovery` → per-work prefs → SeaDex + Nyaa + Goose v2 Hi10P veto → work-native timeline with `suppress_up_next`) with **no TMDb, IMDb, or Cinemeta plugins loaded**.
- `client-tv/android/app/src/test/java/dev/bread/velvet/AnimeTrackPolicyTest.kt` verifies Kotlin track selection against `testdata/anime-track-policy.json`, `has_hi10p_hw`, `al:`/`work:` parsing, `veto != 0` fallback skipping, and `suppress_up_next` + Fore-Edge ticks.
- `client-tv/engine/src/core/tests.zig` verifies `WallClock.formatAiring`, Goose v2 candidate parsing, `SegmentKind` labels / manual-only auto-skip, `suppress_up_next`, Fore-Edge ticks, and Anime tab promotion/fallback.
