# Title Reception: Multi-Source Scores & Two-Tier Community Reviews

Velvet surfaces title reception on the Phone Remote (`/remote`) using official, BYOK APIs and strict progressive disclosure — zero scraping, zero bundled keys, and zero clutter on the TV browse wall.

## Phase 1 (Shipped): Brain + Phone Remote

### 1. Multi-Source Score Ledger (MDBList, BYOK)
- **Trigger:** Hidden automatically until the household adds a free **MDBList** API key (`VELVET_MDBLIST_API_KEY` or Setup → Optional Catalogs → MDBList).
- **Critics tier:** Rotten Tomatoes Tomatometer (`%`), Metacritic (`/100`), Roger Ebert (`/4`, flagged thin as a single critic).
- **Audience tier:** IMDb (`/10`), Rotten Tomatoes Popcornmeter (`%`), Letterboxd (`/5`), Trakt (`%`), MyAnimeList (`/10`).
- **Presentation ("Velvet Ledger"):** Compact 4-column typographic hairline ledger above `Play on TV` on `#title-sheet`. Native scales are preserved (no blended score, no third-party color badges). When active, the duplicate TMDb score is omitted from the title meta line. Tapping the strip unfolds full source names and sample counts in place; low-sample counts (`< 20` critics, `< 50` audience, or single-critic Ebert) dim to Pewter ink.

### 2. Two-Tier Community Reviews (Opt-In)
- **Trigger:** Behind the household **Show community reviews** switch in Setup → Household & Remote (`GET|POST /api/v1/reception/settings`, persisted in its own `brain_kv` key `reception:reviews_enabled:v1` and broadcast over `/ws/remote` as `reception_prefs`). **Off by default** — while off, the brain makes zero upstream review requests.
- **Tier 1 — Quick Takes:** Trakt Shouts (`< 200` words, sorted by likes, using the existing public `trakt-api-key`) and AniList review summaries (no key required).
  - On **Films**, up to 2 Quick Takes render inline below the action row.
  - On **Series & Anime**, reviews collapse into a single `<details>` row above Release Radar so Season pills and Episodes stay near the fold.
- **Tier 2 — Full Reviews:** Long Trakt reviews (`>= 200` words), TMDb `/reviews`, and AniList full bodies open in a nested `#reviews-sheet` modal (`openSheet()`) with a `Full reviews | Quick takes` toggle, keeping `#title-sheet` mounted at its scroll offset.
- **Spoiler contract:**
  - Flagged Trakt spoilers (`spoiler: true`) sit behind a Pressed-Felt **Hold-to-Reveal Curtain** (500 ms hold tracing a 2 px Quiet Champagne bottom filament; scroll/move > 8 px cancels; Enter/Space reveals immediately for keyboard and screen readers). Spoiler text is kept **out of the DOM and accessibility tree** until revealed and resets when the title closes.
  - AniList inline `~!…!~` spoiler tags are parsed into structured `ReviewSegment::Spoiler` spans rendered as inline tap-to-reveal chips.
  - TMDb provides no upstream spoiler flag, so TMDb reviews live strictly in Tier 2 (`#reviews-sheet`) with `spoiler_checked: false` (`TMDb · Not spoiler-checked`).

### 3. API & Storage Contract
- **Wire types (MIT):** [`crates/velvet-proto/src/reception.rs`](../crates/velvet-proto/src/reception.rs) (`MediaReceptionResponse`, `ReceptionPrefs`, `ReceptionScore`, `ReceptionReview`, `ReviewSegment`). Rail cards (`MediaItem`, `HomeSnapshot`, `FeedPageResponse`) are untouched.
- **HTTP:**
  - `GET /api/v1/reception/settings` · `POST /api/v1/reception/settings` (`{"reviews_enabled": bool}`)
  - `GET /api/v1/media/{id}/reception?refresh=0|1` (enforces profile parental checks via `check_media`, `Cache-Control: no-store`)
- **Bounded SQLite cache (`reception_cache`, schema epoch `0x560B`):** Separate from `brain_kv` and durable user state. 14-day hit TTL, 24-hour empty-miss TTL, 30-day stale-on-error fallback grace, and a hard **1,500-entry LRU cap per kind** (`scores` / `reviews`). Per-provider cooldowns prevent hammering throttled upstreams.

## Phase 2 (Planned, On Hold): Circle Taste & Velvet-to-Velvet
- Viewer-scoped `circle_members` + `circle_ratings` tables + generic `POST /api/v1/taste/ingest`.
- Personal star ratings inside Velvet + P-256-signed static `TasteFeedV1` sharing between Velvet households (movies, TV, and anime).
- Opt-in Letterboxd official ZIP/CSV import (`ratings.csv`, `watchlist.csv`), public member RSS diary deltas, and outbound `letterboxd.com/tmdb/{id}` links.
