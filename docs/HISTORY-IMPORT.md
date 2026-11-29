# Watch History Import & Batch Progress API

The `velvet-brain` HTTP server does not read third-party app databases directly; instead it exposes a generic, idempotent **`POST /api/v1/progress/batch`** endpoint. On the client side, you can import external history using either the built-in CLI (`velvet-brain import <redlight|json> <path>`) or the standalone zero-dependency Python 3 script ([`scripts/import_history.py`](../scripts/import_history.py)).

## CLI Usage (`scripts/import_history.py`)

Supported sources:

- `redlight <watched.db>` — Reads a Kodi Red Light SQLite database (`watched` and `progress` tables) in **read-only** mode.
- `json <path>` — Reads a canonical Velvet `WatchProgress` JSON array (or `{"items": [...]}`), or `-` for `stdin`.

### Examples

```bash
# Import directly from a Kodi Red Light watched.db
./scripts/import_history.py redlight ~/watched.db --brain http://127.0.0.1:7420

# Preview and export normalized JSON without touching the brain
./scripts/import_history.py redlight ~/watched.db --dump-json history.json --dry-run

# Import canonical JSON into an auth-enabled brain (or set VELVET_TOKEN)
./scripts/import_history.py json history.json --brain http://brain:7420 --token "$VELVET_TOKEN"
```

### Flags & Environment Defaults

| Flag | Env fallback | Default | Purpose |
| :--- | :--- | :--- | :--- |
| `--brain URL` | `VELVET_BRAIN_URL` | `http://127.0.0.1:7420` | Target Velvet Brain base URL |
| `--token TOKEN` | `VELVET_TOKEN` | *(none)* | Bearer token (when `require_auth = true`) |
| `--batch-size N` | — | `500` | Items per `POST /api/v1/progress/batch` call (`1..5000`) |
| `--dry-run` | — | `false` | Parse, merge, and print summary stats without uploading |
| `--dump-json PATH` | — | *(none)* | Write normalized `{"items": [...]}` JSON to `PATH` (or `-` for stdout) |

## Canonical JSON Schema & Endpoint Contract

`POST /api/v1/progress/batch` accepts up to **5,000** `WatchProgress` entries per request inside an `{"items": [...]}` envelope and upserts them transactionally into Turso DB:

```json
{
  "items": [
    {
      "media_id": "movie:561",
      "kind": "movie",
      "title": "Constantine",
      "season": null,
      "episode": null,
      "position_secs": 1846.0,
      "duration_secs": 7260.0,
      "percent": 25.4,
      "watched": false,
      "last_played": "2026-11-28T05:12:00Z"
    }
  ]
}
```

### Normalization & Merge Rules

- **Canonical IDs:** Bare IDs without a prefix are normalized to `movie:<id>` or `series:<id>` (valid `kind` values: `movie`, `series`, `anime`).
- **Movies vs episodes:** Movies clear `season` and `episode` to `null`; series and anime keep non-negative integer season/episode numbers.
- **Percentages & watched state:** Fractional values `(0, 1]` from Red Light are scaled to `0..100`; entries at `>= 95%` are marked `watched: true` during import.
- **Idempotent deduplication:** Duplicate `(media_id, season, episode)` rows keep the newest `last_played` timestamp, without letting an older or same-timestamp in-progress entry overwrite an already-watched entry. Re-running the importer is safe.
- **Metadata hydration:** Once imported, `velvet-brain` automatically hydrates Continue Watching artwork and metadata in the background so your Continue Watching rail appears on every paired TV.
