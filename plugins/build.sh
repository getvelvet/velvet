#!/usr/bin/env bash
set -euo pipefail

USAGE="Usage: $0 [--prod-only] [--force] [plugin ...]"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STAGE="$ROOT/_build"
DIST="${VELVET_PLUGIN_DIST:-$ROOT/dist}"
WIT_DIR="$ROOT/../wit"
COMMON_DIR="$ROOT/common"
TEST_DIST="$ROOT/dist-test"

# name : source path : WIT world : output dir : kind : ABI
PLUGINS=(
  "tmdb:tmdb:catalog-plugin:$DIST:prod:v1"
  "trakt:trakt:catalog-plugin:$DIST:prod:v1"
  "anilist:anilist:evidence-plugin:$DIST:prod:v2"
  "sandbox-probe:fixtures/sandbox-probe:scraper-plugin:$TEST_DIST:fixture:v1"
  "spin:fixtures/spin:scraper-plugin:$TEST_DIST:fixture:v1"
  "evidence-v2:fixtures/evidence-v2:evidence-plugin:$TEST_DIST:fixture:v2"
  "scraper-v2:fixtures/scraper-v2:scraper-plugin:$TEST_DIST:fixture:v2"
  "debrid-v2-probe:fixtures/debrid-v2-probe:debrid-plugin:$TEST_DIST:fixture:v2"
  "scraper-v1-fixture:fixtures/scraper-v1-fixture:scraper-plugin:$TEST_DIST:fixture:v1"
  "debrid-v1-fixture:fixtures/debrid-v1-fixture:debrid-plugin:$TEST_DIST:fixture:v1"
  "debrid-v1-legacy:fixtures/debrid-v1-legacy:debrid-plugin:$TEST_DIST:fixture:v1"
  "debrid-v2-fixture:fixtures/debrid-v2-fixture:debrid-plugin:$TEST_DIST:fixture:v2"
  "debrid-v2-pin:fixtures/debrid-v2-pin:debrid-plugin:$TEST_DIST:fixture:v2"
)

source "$ROOT/build-component.sh"
