#!/usr/bin/env python3
"""Standalone watch-history importer for Velvet Brain.

Uses only the Python 3 standard library. Reads external watch-history sources,
normalizes them into Velvet's canonical `WatchProgress` JSON schema, and uploads
them idempotently to `POST /api/v1/progress/batch`.

Supported sources:
  - `redlight <watched.db>` : Kodi Red Light SQLite database (`watched` + `progress`)
  - `json <path>`           : Canonical Velvet `WatchProgress` JSON array (or `{"items": [...]}`)

Examples:
  ./scripts/import_history.py redlight ~/watched.db --brain http://127.0.0.1:7420
  ./scripts/import_history.py redlight ~/watched.db --dump-json history.json --dry-run
  ./scripts/import_history.py json history.json --brain http://brain:7420 --token "$VELVET_TOKEN"
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import pathlib
import sqlite3
import sys
import urllib.error
import urllib.request
from typing import Any

MAX_BATCH_SIZE = 5000
VALID_KINDS = {"movie", "series", "anime"}


def parse_timestamp(raw: Any) -> dt.datetime:
    """Parse RFC3339, SQLite timestamps, or Unix epoch into UTC datetime."""
    if raw is None:
        return dt.datetime(1970, 1, 1, tzinfo=dt.timezone.utc)
    if isinstance(raw, (int, float)):
        try:
            return dt.datetime.fromtimestamp(int(raw), tz=dt.timezone.utc)
        except (OSError, OverflowError, ValueError):
            return dt.datetime(1970, 1, 1, tzinfo=dt.timezone.utc)
    text = str(raw).strip()
    if not text:
        return dt.datetime(1970, 1, 1, tzinfo=dt.timezone.utc)

    iso_candidate = text[:-1] + "+00:00" if text.endswith(("Z", "z")) else text
    try:
        parsed = dt.datetime.fromisoformat(iso_candidate)
        if parsed.tzinfo is None:
            return parsed.replace(tzinfo=dt.timezone.utc)
        return parsed.astimezone(dt.timezone.utc)
    except ValueError:
        pass

    for fmt in ("%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S.%f"):
        try:
            return dt.datetime.strptime(text, fmt).replace(tzinfo=dt.timezone.utc)
        except ValueError:
            continue

    try:
        return dt.datetime.fromtimestamp(int(text), tz=dt.timezone.utc)
    except (OSError, OverflowError, ValueError):
        return dt.datetime(1970, 1, 1, tzinfo=dt.timezone.utc)


def format_rfc3339(ts: dt.datetime) -> str:
    return ts.astimezone(dt.timezone.utc).isoformat().replace("+00:00", "Z")


def sqlite_text(value: Any) -> str | None:
    if value is None or isinstance(value, (bytes, bytearray)):
        return None
    return str(value)


def sqlite_number(value: Any) -> float | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        return float(value)
    if isinstance(value, str) and value.strip():
        try:
            return float(value.strip())
        except ValueError:
            return None
    return None


def sqlite_nonneg_int(value: Any) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int) and value >= 0:
        return value
    if isinstance(value, float) and value >= 0.0:
        return int(round(value))
    if isinstance(value, str) and value.strip():
        try:
            n = int(value.strip())
            return n if n >= 0 else None
        except ValueError:
            return None
    return None


def normalize_percent(value: float) -> float:
    if 0.0 < value <= 1.0:
        return value * 100.0
    return value


def canonical_media_id(kind: str, raw: str) -> str:
    trimmed = raw.strip()
    if ":" in trimmed:
        return trimmed
    prefix = "movie" if kind == "movie" else "series"
    return f"{prefix}:{trimmed}"


def merge_progress(
    merged: dict[tuple[str, int | None, int | None], tuple[dt.datetime, dict[str, Any]]],
    ts: dt.datetime,
    item: dict[str, Any],
) -> None:
    key = (item["media_id"], item["season"], item["episode"])
    existing = merged.get(key)
    if existing is not None:
        existing_ts, existing_item = existing
        if existing_item["watched"] and not item["watched"] and existing_ts >= ts:
            return
        if existing_ts > ts:
            return
    merged[key] = (ts, item)


def build_redlight_item(
    db_type: Any,
    media_id: Any,
    season: Any,
    episode: Any,
    last_played: Any,
    title: Any,
    percent: float,
    position_secs: float,
    watched: bool,
) -> tuple[dt.datetime, dict[str, Any]]:
    raw_type = sqlite_text(db_type)
    if not raw_type:
        raise ValueError("missing db_type")
    raw_media_id = sqlite_text(media_id)
    if not raw_media_id or not raw_media_id.strip():
        raise ValueError("empty media_id")

    if raw_type == "movie":
        kind = "movie"
    elif raw_type in ("episode", "tvshow"):
        kind = "series"
    else:
        raise ValueError(f"unsupported Red Light db_type {raw_type!r}")

    clean_title = sqlite_text(title)
    if not clean_title or not clean_title.strip():
        clean_title = raw_media_id

    if kind == "movie":
        s_num, e_num = None, None
    else:
        s_num = sqlite_nonneg_int(season)
        e_num = sqlite_nonneg_int(episode)

    ts = parse_timestamp(sqlite_text(last_played))
    clamped_pct = max(0.0, min(100.0, float(percent)))
    return ts, {
        "media_id": canonical_media_id(kind, raw_media_id),
        "kind": kind,
        "title": clean_title,
        "season": s_num,
        "episode": e_num,
        "position_secs": float(position_secs),
        "duration_secs": None,
        "percent": clamped_pct,
        "watched": bool(watched),
        "last_played": format_rfc3339(ts),
    }


def open_sqlite_readonly(path: pathlib.Path) -> sqlite3.Connection:
    resolved = path.resolve()
    if not resolved.is_file():
        raise FileNotFoundError(f"Red Light database does not exist: {path}")
    uri = resolved.as_uri() + "?mode=ro"
    try:
        return sqlite3.connect(uri, uri=True)
    except sqlite3.OperationalError:
        return sqlite3.connect(resolved.as_uri() + "?mode=ro&immutable=1", uri=True)


def load_redlight(path: pathlib.Path) -> tuple[dict[str, int], list[dict[str, Any]]]:
    stats = {"watched_rows": 0, "progress_rows": 0, "merged_rows": 0, "skipped_rows": 0}
    merged: dict[tuple[str, int | None, int | None], tuple[dt.datetime, dict[str, Any]]] = {}

    conn = open_sqlite_readonly(path)
    try:
        cur = conn.cursor()
        for row in cur.execute(
            "SELECT db_type, media_id, season, episode, last_played, title FROM watched"
        ):
            stats["watched_rows"] += 1
            try:
                ts, item = build_redlight_item(*row, percent=100.0, position_secs=0.0, watched=True)
                merge_progress(merged, ts, item)
            except ValueError as err:
                stats["skipped_rows"] += 1
                print(f"warning: skipping watched row: {err}", file=sys.stderr)

        for row in cur.execute(
            "SELECT db_type, media_id, season, episode, resume_point, curr_time, last_played, title FROM progress"
        ):
            stats["progress_rows"] += 1
            db_type, media_id, season, episode, resume_point, curr_time, last_played, title = row
            raw_pct = sqlite_number(resume_point)
            percent = normalize_percent(raw_pct) if raw_pct is not None else 0.0
            position = sqlite_number(curr_time) or 0.0
            try:
                ts, item = build_redlight_item(
                    db_type,
                    media_id,
                    season,
                    episode,
                    last_played,
                    title,
                    percent=percent,
                    position_secs=position,
                    watched=percent >= 95.0,
                )
                merge_progress(merged, ts, item)
            except ValueError as err:
                stats["skipped_rows"] += 1
                print(f"warning: skipping progress row: {err}", file=sys.stderr)
    finally:
        conn.close()

    items = [entry[1] for entry in sorted(merged.values(), key=lambda pair: pair[0])]
    stats["merged_rows"] = len(items)
    return stats, items


def load_json(path_str: str) -> tuple[dict[str, int], list[dict[str, Any]]]:
    if path_str == "-":
        raw = json.load(sys.stdin)
    else:
        with open(path_str, "r", encoding="utf-8") as fh:
            raw = json.load(fh)

    if isinstance(raw, dict) and isinstance(raw.get("items"), list):
        records = raw["items"]
    elif isinstance(raw, list):
        records = raw
    else:
        raise ValueError("JSON input must be an array of WatchProgress objects or {'items': [...]}")

    stats = {"input_rows": len(records), "merged_rows": 0, "skipped_rows": 0}
    merged: dict[tuple[str, int | None, int | None], tuple[dt.datetime, dict[str, Any]]] = {}

    for idx, rec in enumerate(records):
        if not isinstance(rec, dict):
            stats["skipped_rows"] += 1
            print(f"warning: skipping non-object entry at index {idx}", file=sys.stderr)
            continue
        media_id = str(rec.get("media_id", "")).strip()
        kind = str(rec.get("kind", "")).strip().lower()
        if not media_id or kind not in VALID_KINDS:
            stats["skipped_rows"] += 1
            print(
                f"warning: skipping entry {idx} (media_id={media_id!r}, kind={kind!r})",
                file=sys.stderr,
            )
            continue
        title = str(rec.get("title") or media_id).strip() or media_id
        season = None if kind == "movie" else sqlite_nonneg_int(rec.get("season"))
        episode = None if kind == "movie" else sqlite_nonneg_int(rec.get("episode"))
        watched = bool(rec.get("watched", False))
        raw_pct = sqlite_number(rec.get("percent"))
        if raw_pct is None:
            percent = 100.0 if watched else 0.0
        else:
            percent = max(0.0, min(100.0, raw_pct))
        watched = watched or percent >= 95.0
        position = sqlite_number(rec.get("position_secs")) or 0.0
        duration = sqlite_number(rec.get("duration_secs"))
        ts = parse_timestamp(rec.get("last_played"))
        item = {
            "media_id": canonical_media_id(kind, media_id),
            "kind": kind,
            "title": title,
            "season": season,
            "episode": episode,
            "position_secs": position,
            "duration_secs": duration,
            "percent": percent,
            "watched": watched,
            "last_played": format_rfc3339(ts),
        }
        merge_progress(merged, ts, item)

    items = [entry[1] for entry in sorted(merged.values(), key=lambda pair: pair[0])]
    stats["merged_rows"] = len(items)
    return stats, items


def upload_batches(
    brain_url: str,
    token: str | None,
    items: list[dict[str, Any]],
    batch_size: int,
) -> tuple[int, int]:
    endpoint = brain_url.rstrip("/") + "/api/v1/progress/batch"
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token.strip()}"

    total_sent = 0
    total_upserted = 0
    for start in range(0, len(items), batch_size):
        chunk = items[start : start + batch_size]
        payload = json.dumps({"items": chunk}).encode("utf-8")
        req = urllib.request.Request(endpoint, data=payload, headers=headers, method="POST")
        try:
            with urllib.request.urlopen(req, timeout=30) as resp:
                body = json.loads(resp.read().decode("utf-8"))
        except urllib.error.HTTPError as err:
            detail = err.read().decode("utf-8", errors="replace").strip()
            raise RuntimeError(f"POST {endpoint} failed with HTTP {err.code}: {detail}") from err
        except urllib.error.URLError as err:
            raise RuntimeError(f"POST {endpoint} failed: {err.reason}") from err

        total_sent += int(body.get("received", len(chunk)))
        total_upserted += int(body.get("upserted", 0))
    return total_sent, total_upserted


def build_parser() -> argparse.ArgumentParser:
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument(
        "--brain",
        default=os.environ.get("VELVET_BRAIN_URL", "http://127.0.0.1:7420"),
        help="Velvet Brain base URL (default: $VELVET_BRAIN_URL or http://127.0.0.1:7420)",
    )
    common.add_argument(
        "--token",
        default=os.environ.get("VELVET_TOKEN"),
        help="Optional Bearer token from pairing (default: $VELVET_TOKEN)",
    )
    common.add_argument(
        "--batch-size",
        type=int,
        default=500,
        help=f"Items per POST /api/v1/progress/batch request (1..{MAX_BATCH_SIZE}, default: 500)",
    )
    common.add_argument(
        "--dry-run",
        action="store_true",
        help="Parse and validate input without sending requests to the brain",
    )
    common.add_argument(
        "--dump-json",
        metavar="PATH",
        help="Write normalized canonical WatchProgress JSON to PATH (or '-' for stdout)",
    )

    parser = argparse.ArgumentParser(
        prog="import_history.py",
        description="Import watch history into Velvet Brain via POST /api/v1/progress/batch.",
    )
    sub = parser.add_subparsers(dest="source", required=True)

    p_redlight = sub.add_parser(
        "redlight",
        parents=[common],
        help="Import from a Kodi Red Light watched.db SQLite file",
    )
    p_redlight.add_argument("db_path", type=pathlib.Path, help="Path to watched.db")

    p_json = sub.add_parser(
        "json",
        parents=[common],
        help="Import from a canonical Velvet WatchProgress JSON file (or '-' for stdin)",
    )
    p_json.add_argument("json_path", help="Path to JSON file or '-' for stdin")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if not (1 <= args.batch_size <= MAX_BATCH_SIZE):
        print(f"error: --batch-size must be between 1 and {MAX_BATCH_SIZE}", file=sys.stderr)
        return 2

    try:
        if args.source == "redlight":
            stats, items = load_redlight(args.db_path)
        else:
            stats, items = load_json(args.json_path)
    except Exception as err:
        print(f"error: {err}", file=sys.stderr)
        return 1

    if args.dump_json:
        encoded = json.dumps({"items": items}, indent=2) + "\n"
        if args.dump_json == "-":
            sys.stdout.write(encoded)
        else:
            pathlib.Path(args.dump_json).write_text(encoded, encoding="utf-8")

    summary: dict[str, Any] = dict(stats)
    if args.dry_run:
        summary["dry_run"] = True
    else:
        try:
            sent, upserted = upload_batches(args.brain, args.token, items, args.batch_size)
        except Exception as err:
            print(f"error: {err}", file=sys.stderr)
            return 1
        summary["sent_rows"] = sent
        summary["upserted_rows"] = upserted

    if args.dump_json != "-":
        print(json.dumps(summary, indent=2))
    else:
        print(json.dumps(summary), file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
