#!/usr/bin/env bash
set -euo pipefail

USAGE="Usage: $0 [--prod-only] [--force] [plugin ...]"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STAGE="$ROOT/_build"
DIST="${VELVET_PLUGIN_DIST:-$ROOT/dist}"
if [[ -f "$ROOT/../wit/velvet-provider.wit" && -f "$ROOT/../plugins/common/moon.pkg" ]]; then
  WIT_DIR="$ROOT/../wit"
  COMMON_DIR="$ROOT/../plugins/common"
else
  WIT_DIR="$ROOT/wit"
  COMMON_DIR="$ROOT/common"
fi

# name : source path : WIT world : output dir : kind : ABI
PLUGINS=(
  "torrentio:plugins/torrentio:scraper-plugin:$DIST:prod:v1"
  "comet:plugins/comet:scraper-plugin:$DIST:prod:v1"
  "torz:plugins/torz:scraper-plugin:$DIST:prod:v1"
  "premiumize:plugins/premiumize:debrid-plugin:$DIST:prod:v2"
  "realdebrid:plugins/realdebrid:debrid-plugin:$DIST:prod:v2"
  "torbox:plugins/torbox:debrid-plugin:$DIST:prod:v2"
  "seadex:plugins/seadex:scraper-plugin:$DIST:prod:v2"
  "nyaa:plugins/nyaa:scraper-plugin:$DIST:prod:v2"
  "realdebrid-v1:plugins/realdebrid/v1:debrid-plugin:$DIST/v1:fixture:v1"
  "premiumize-v1:plugins/premiumize/v1:debrid-plugin:$DIST/v1:fixture:v1"
)

source "$ROOT/build-component.sh"
