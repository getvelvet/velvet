#!/usr/bin/env bash
# Keeps the site's bundled assets in step with the repository masters.
#
#   scripts/sync-assets.sh           copy masters into public/assets and regenerate src/cla/text.ts
#   scripts/sync-assets.sh --check   verify every bundled copy still matches its master (exit 1 on drift)
#
# Byte copies: brand SVGs (assets/brand), fonts (web-remote/fonts), captures (docs/images).
# Derived: fonts/newsreader-display.woff2, a Latin subset of the engine's display cut (needs
# pyftsubset: fonttools + brotli), and brand/og-titlecard.png, a 1200x675 render of the title
# card for link previews (needs rsvg-convert). --check verifies the master each was made from.
set -euo pipefail

SITE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROOT="$(cd "$SITE/.." && pwd)"
OUT="$SITE/public/assets"
MODE="sync"
[[ "${1:-}" == "--check" ]] && MODE="check"

# master (repo-relative) : bundled copy (relative to public/assets)
COPIES=(
  "assets/brand/velvet-wordmark-dark.svg:brand/velvet-wordmark-dark.svg"
  "assets/brand/velvet-mark-color.svg:brand/velvet-mark-color.svg"
  "assets/brand/velvet-favicon-32.svg:brand/velvet-favicon-32.svg"
  "web-remote/fonts/inter-variable.woff2:fonts/inter-variable.woff2"
  "web-remote/fonts/Inter-OFL.txt:fonts/Inter-OFL.txt"
  "web-remote/fonts/newsreader-regular.woff2:fonts/newsreader-regular.woff2"
  "docs/images/browse.webp:screens/browse.webp"
  "docs/images/detail-trailer.webp:screens/detail-trailer.webp"
  "docs/images/playback-osd.webp:screens/playback-osd.webp"
  "docs/images/source-picker.webp:screens/source-picker.webp"
  "docs/images/settings-subtitles.webp:screens/settings-subtitles.webp"
  "docs/images/web-remote-compact.webp:screens/web-remote-compact.webp"
)

DISPLAY_MASTER="client-tv/engine/assets/Newsreader-Display.ttf"
DISPLAY_OUT="fonts/newsreader-display.woff2"
DISPLAY_STAMP="$SITE/scripts/newsreader-display.master.sha256"
DISPLAY_UNICODES="U+0020-007E,U+00A0-00FF,U+0100-017F,U+2000-206F,U+2212"

OG_MASTER="assets/brand/velvet-titlecard-16x9.svg"
OG_OUT="brand/og-titlecard.png"
OG_STAMP="$SITE/scripts/og-titlecard.master.sha256"

sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }

status=0
for pair in "${COPIES[@]}"; do
  src="$ROOT/${pair%%:*}"
  dst="$OUT/${pair##*:}"
  if [[ ! -f "$src" ]]; then
    echo "missing master: ${pair%%:*}" >&2
    status=1
    continue
  fi
  if [[ "$MODE" == "check" ]]; then
    if ! cmp -s "$src" "$dst"; then
      echo "drift: public/assets/${pair##*:} differs from ${pair%%:*}" >&2
      status=1
    fi
  else
    mkdir -p "$(dirname "$dst")"
    cp "$src" "$dst"
  fi
done

master_sum="$(sha256 "$ROOT/$DISPLAY_MASTER")"
if [[ "$MODE" == "check" ]]; then
  if [[ ! -f "$OUT/$DISPLAY_OUT" ]]; then
    echo "missing: public/assets/$DISPLAY_OUT" >&2
    status=1
  elif [[ "$(cat "$DISPLAY_STAMP" 2>/dev/null)" != "$master_sum" ]]; then
    echo "drift: $DISPLAY_MASTER changed since public/assets/$DISPLAY_OUT was cut; run scripts/sync-assets.sh" >&2
    status=1
  fi
elif command -v pyftsubset >/dev/null 2>&1; then
  pyftsubset "$ROOT/$DISPLAY_MASTER" --unicodes="$DISPLAY_UNICODES" \
    --layout-features='kern,liga,calt,ccmp,locl,mark,mkmk,lnum,onum,pnum,tnum' \
    --flavor=woff2 --no-hinting --desubroutinize --output-file="$OUT/$DISPLAY_OUT"
  printf '%s\n' "$master_sum" > "$DISPLAY_STAMP"
elif [[ ! -f "$OUT/$DISPLAY_OUT" || "$(cat "$DISPLAY_STAMP" 2>/dev/null)" != "$master_sum" ]]; then
  echo "public/assets/$DISPLAY_OUT is missing or stale and pyftsubset is not installed (pip install fonttools brotli)" >&2
  status=1
fi

og_sum="$(sha256 "$ROOT/$OG_MASTER")"
if [[ "$MODE" == "check" ]]; then
  if [[ ! -f "$OUT/$OG_OUT" ]]; then
    echo "missing: public/assets/$OG_OUT" >&2
    status=1
  elif [[ "$(cat "$OG_STAMP" 2>/dev/null)" != "$og_sum" ]]; then
    echo "drift: $OG_MASTER changed since public/assets/$OG_OUT was rendered; run scripts/sync-assets.sh" >&2
    status=1
  fi
elif command -v rsvg-convert >/dev/null 2>&1; then
  rsvg-convert -w 1200 -h 675 "$ROOT/$OG_MASTER" -o "$OUT/$OG_OUT"
  printf '%s\n' "$og_sum" > "$OG_STAMP"
elif [[ ! -f "$OUT/$OG_OUT" || "$(cat "$OG_STAMP" 2>/dev/null)" != "$og_sum" ]]; then
  echo "public/assets/$OG_OUT is missing or stale and rsvg-convert is not installed (librsvg)" >&2
  status=1
fi

if [[ "$MODE" == "check" ]]; then
  node "$SITE/scripts/gen-cla-text.mjs" --check || status=1
else
  node "$SITE/scripts/gen-cla-text.mjs"
fi

if [[ "$status" -ne 0 ]]; then
  exit 1
fi
if [[ "$MODE" == "check" ]]; then
  echo "  [ok] site assets match their masters"
else
  echo "  [ok] site assets synced"
fi
