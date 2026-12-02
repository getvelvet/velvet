#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "${VELVET_PLUGIN_DIST:-$ROOT/dist}"

# The distribution archive contains the eight shipping components. Frozen
# ABI test builds under v1/ are only for exercising host compatibility.
plugins=(comet nyaa premiumize realdebrid seadex torbox torrentio torz)
files=()
for plugin in "${plugins[@]}"; do
  file="$plugin.component.wasm"
  [[ -f "$file" && ! -L "$file" && -s "$file" ]] || {
    echo "error: missing $file; run ./provider-pack/build.sh first" >&2
    exit 1
  }
  files+=("$file")
done

archive=velvet-provider-pack.tar.gz
stage="$(mktemp -d .pack.XXXXXXXX)"
trap 'rm -r -- "$stage"' EXIT
COPYFILE_DISABLE=1 tar --format=ustar -czf "$stage/$archive" -- "${files[@]}"
if command -v sha256sum >/dev/null 2>&1; then
  sha256sum "${files[@]}" >"$stage/SHA256SUMS.txt"
  (cd "$stage" && sha256sum "$archive" >>SHA256SUMS.txt)
else
  shasum -a 256 "${files[@]}" >"$stage/SHA256SUMS.txt"
  (cd "$stage" && shasum -a 256 "$archive" >>SHA256SUMS.txt)
fi
mv "$stage/$archive" "$stage/SHA256SUMS.txt" .
echo "Packaged $(pwd)/$archive"
