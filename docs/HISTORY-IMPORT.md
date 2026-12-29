# Watch History Import & Batch Progress API

Velvet imports watch history through `POST /api/v1/progress/batch` using the built-in `velvet-brain import` CLI subcommand (or `velvet_import_history` via MCP for canonical JSON exports).

## CLI Usage (`velvet-brain import`)

Supported sources:

- `redlight <watched.db>` — Reads a Kodi Red Light SQLite database (`watched` and `progress` tables) in **read-only** mode.
- `json <path>` — Reads a canonical Velvet `WatchProgress` JSON array (or `{"items": [...]}`), or `-` for `stdin`.

### Examples

```bash
# Import directly from a Kodi Red Light watched.db
velvet-brain import redlight ~/watched.db --brain http://127.0.0.1:7420

# Preview and export normalized JSON without touching the brain
velvet-brain import redlight ~/watched.db --dump-json history.json --dry-run

# Import canonical JSON into a remote auth-enabled brain (bind ambient tokens to VELVET_BRAIN_URL)
VELVET_BRAIN_URL=http://brain:7420 VELVET_TOKEN=... velvet-brain import json history.json
```

For AI agents connected over stdio MCP (`velvet-brain mcp`), use the `velvet_import_history` tool with canonical JSON `entries` or a relative `path` under a non-root working directory (≤ 50 MiB, no parent-directory traversal).

### Flags & Environment Defaults

| Flag | Env fallback | Default | Purpose |
| :--- | :--- | :--- | :--- |
| `--brain URL` | `VELVET_BRAIN_URL` | local configured brain | Target Velvet Brain base URL |
| `--batch-size N` | — | `500` | Items per `POST /api/v1/progress/batch` call (`1..5000`) |
| `--dry-run` | — | `false` | Parse, merge, and print summary stats without uploading |
| `--dump-json PATH` | — | *(none)* | Write normalized `{"items": [...]}` JSON to `PATH` (or `-` for stdout) |
| `--json` | — | `false` | Emit machine-readable summary JSON |

Authentication uses `VELVET_TOKEN` (bound to `VELVET_BRAIN_URL` for non-loopback brains) or local configured credentials; passing secrets on the CLI command line is rejected.

## Canonical JSON Schema & Endpoint Contract

`velvet-brain import redlight` opens the source SQLite database strictly read-only. If the source file is in WAL mode without sidecar files, import from a local copy in a writable directory so SQLite can attach a read-only shared-memory index.

`POST /api/v1/progress/batch` accepts up to **5,000** `WatchProgress` entries per request inside an `{"items": [...]}` envelope and upserts them transactionally into SQLite:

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
