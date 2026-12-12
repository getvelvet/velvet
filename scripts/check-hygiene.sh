#!/usr/bin/env bash
# Repository hygiene verifier: ensures secrets, databases, signing material,
# and hardcoded personal home-directory paths are never tracked in git.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if git ls-files | grep -iE '(^|/)(secrets\.toml|admin\.token|tv-pairing-code|first-run-setup\.url|brain-identity\.pk8|brain-trust\.json|\.env(\..*)?|.*\.local\.toml|.*\.db|.*\.(jks|keystore|p12|p8|pfx|pem|key|pk8|mobileprovision)(\.(b64|base64))?)$'; then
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
