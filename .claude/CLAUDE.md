@../AGENTS.md

Read and follow [AGENTS.md](../AGENTS.md) and [.github/CONTRIBUTING.md](../.github/CONTRIBUTING.md) before making changes in this repository.

Key runtime reminder: `velvet.db` uses embedded Turso with an exclusive whole-file lock while `velvet-brain` is running — don't query the live file directly with `sqlite3` (even `?mode=ro` + `.timeout` fails, and `?immutable=1` skips `-wal`); use the brain HTTP/MCP API, or copy `velvet.db` and `velvet.db-wal` to a temp dir for ad-hoc inspection.
