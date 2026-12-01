# First-Class Anime on Velvet (Foundations 0–3)

Velvet treats anime as a native vertical built directly on Foundations 0–3 (Works Graph & Franchise Spine, Byte Truth & Goose v2, Print Pins & Structural Timelines, and WIT v2 & Declarative Lenses) — with **zero TMDb, IMDb, or Cinemeta critical-path dependency** and **zero required API keys** for anime discovery, metadata, curation, and scraping.

## 1. Zero-Key WIT v2 Plugins (`velvet:provider@0.2.0`)

All three plugins are compiled from MoonBit to sandboxed Wasmtime Components in `plugins/dist/`:

- **`plugins/anilist/impl.mbt`** (`evidence-plugin`, `graphql.anilist.co`):
  - Serves `read_lens` (`seasonal:<year>:<season>`, `airing`, `trending`, `popular`, `films`, `ova`, `genre:<slug>`, `tag:<slug>`, and Brain-private `ids:<id1>:...`), `lookup_work`, and `search`.
  - Emits works, aliases (`anilist`, `mal`), Latin + native titles, spoiler-flagged tags with ranks, `work_schedule` (`season`, `season_year`, `next_airing_at`, `next_episode`), studio/staff credits (`produced_by`), and franchise relation edges (`sequel`, `prequel`, `parent`, `side_story`, `alternative`, `spin_off`, `summary`).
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
  - **Source Picker**: Displays Goose v2 `provenance` with file size appended (`· {size}`), `—` in Pewter when height is unknown (never `SD`), hides `Audio unverified` on non-optical rooms, shows `Played cleanly here` when proven (`why & (1 << 27)`), and renders `veto_line` in the wide middle column at full Stone contrast (`>= 4.5:1`) with `OK Play anyway`.
  - **Fore-Edge Scrub Bar & Stinger Guard**: Renders 2px vertical chapter ticks in `SCRUB_BAR_FRAG_SRC`, suppresses Up Next / Credit Dark when `suppress_up_next == true`, and labels skip actions contextually (`Skip Opening` / `Watch Opening`, `Skip Credits`, `Skip Preview`) across both TV and Web Remote.
  - **Editorial Day-0 Slates & Local Airing Clock**: Renders centered Newsreader episode numeral slates when `still_path == null` (deduplicating the row numeral on both focused and unfocused rows), and formats next-episode times in 12-hour local living-room time (`E8 · In 25 min`, `Tonight 11:30 PM`, `Tomorrow 11:30 PM`, `Sat 11:30 PM` in Stone). All TV display strings stay within the Latin font atlas (`U+0020..=U+017F`).

## 5. Verification Proof

- `crates/velvet-brain/tests/anime_native_e2e.rs` verifies the full vertical slice (AniList cold lens → Franchise Spine + unaired clamping → `/api/v1/anime/discovery` → per-work prefs → SeaDex + Nyaa + Goose v2 Hi10P veto → work-native timeline with `suppress_up_next`) with **no TMDb, IMDb, or Cinemeta plugins loaded**.
- `client-tv/android/app/src/test/java/dev/bread/velvet/AnimeTrackPolicyTest.kt` verifies Kotlin track selection against `testdata/anime-track-policy.json`, `has_hi10p_hw`, `al:`/`work:` parsing, `veto != 0` fallback skipping, and `suppress_up_next` + Fore-Edge ticks.
- `client-tv/engine/src/core/tests.zig` verifies `WallClock.formatAiring`, Goose v2 candidate parsing, `SegmentKind` labels / manual-only auto-skip, `suppress_up_next`, Fore-Edge ticks, and Anime tab promotion/fallback.
