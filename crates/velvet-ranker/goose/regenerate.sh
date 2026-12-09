#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
"${GOOSE:-goose}" --offline -o "$scratch/ranker.c" --header "$scratch/ranker.h" goose/ranker.goose

# Retain the compiler's C through its generated function bodies. Standard
# exports add shared runtime state, which this stack-only kernel never needs.
# Fail if the compiler changes that boundary or emits global initialization.
awk '
    /^static void gs_init_globals\(void\) \{$/ {
        if (getline != 1 || $0 != "}") exit 1
        found = 1
        exit
    }
    { print }
    END { if (!found) exit 1 }
' "$scratch/ranker.c" > "$scratch/kernel.c"
mv "$scratch/kernel.c" generated/ranker_goose.c
sha256sum goose/ranker.goose generated/ranker_goose.c > generated/ranker.goose.sha256
