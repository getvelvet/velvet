#!/usr/bin/env bash
# Repository hygiene verifier: ensures secrets, databases, signing material,
# and hardcoded personal home-directory paths are never tracked in git.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# Share basename globs with the Claude Read deny contract.
sensitive=(
  secrets.toml admin.token mcp.token tv-pairing-code first-run-setup.url brain-trust.json
  .env '.env.*' '*.local.toml' '*.db' '*.db-wal' '*.db-shm' '*.db-journal'
  '*.'{jks,keystore,p12,p8,pfx,pem,key,pk8,mobileprovision}{,.b64,.base64}
)
if [[ "${1:-}" == --print-globs ]]; then
  printf '%s\n' "${sensitive[@]}"
  exit 0
fi

paths=()
for glob in "${sensitive[@]}"; do
  paths+=(":(icase,glob)**/$glob")
done
tracked="$(git ls-files -- "${paths[@]}")"
if [[ -n "$tracked" ]]; then
  printf '%s\n' "$tracked"
  echo "::error::Secret, database, or signing material must not be tracked in git" >&2
  exit 1
fi

status=0
matches="$(git grep -I -n -E '(/home/[^/[:space:]]+/|/Users/[^/[:space:]]+/)' -- ':!scripts/check-hygiene.sh')" || status=$?
if [[ "$status" -eq 0 ]]; then
  filtered="$(printf '%s\n' "$matches" | sed -E 's#(/home/(me|user)/|/Users/user/)##g' | grep -E '(/home/[^/[:space:]]+/|/Users/[^/[:space:]]+/)' || true)"
  if [[ -n "$filtered" ]]; then
    printf '%s\n' "$filtered" >&2
    echo "::error::Found hardcoded personal home-directory path in tracked files" >&2
    exit 1
  fi
elif [[ "$status" -ne 1 ]]; then
  echo "::error::git grep failed with exit status $status" >&2
  exit "$status"
fi

echo "  [ok] Repository hygiene passed"
