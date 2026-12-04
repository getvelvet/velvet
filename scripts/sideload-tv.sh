#!/usr/bin/env bash
# Install (and launch) the Velvet TV APK over ADB.
#
# Usage: ./scripts/sideload-tv.sh [apk] [adb-serial ...]
# Env:   VELVET_TV_HOST  TV address (host or host:port) to `adb connect` when no
#                        serial is given, e.g. VELVET_TV_HOST=<tv-ip>:5555
#        BRAIN_URL       optional brain URL (or "auto") provisioned before launch through
#                        the ADB-only ProvisioningReceiver; release builds ignore launch
#                        extras, so this is the one path that works for every build type
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APK="${1:-$ROOT/client-tv/android/app/build/outputs/apk/release/app-release.apk}"
BRAIN_URL="${BRAIN_URL:-}"
TV_HOST="${VELVET_TV_HOST:-}"
TARGETS=("${@:2}")

if [ ! -f "$APK" ]; then
  echo "APK not found at $APK — run ./scripts/build-all.sh first" >&2
  exit 1
fi

if [ ${#TARGETS[@]} -eq 0 ] && [ -n "$TV_HOST" ]; then
  case "$TV_HOST" in
    *:*) ;;
    *) TV_HOST="$TV_HOST:5555" ;;
  esac
  echo "==> Connecting to $TV_HOST ..."
  adb connect "$TV_HOST" >/dev/null
  TARGETS=("$TV_HOST")
fi

if [ ${#TARGETS[@]} -eq 0 ]; then
  mapfile -t TARGETS < <(adb devices | awk 'NR>1 && $2=="device" {print $1}')
fi

if [ ${#TARGETS[@]} -eq 0 ]; then
  echo "No ADB devices connected. Example: VELVET_TV_HOST=<tv-ip>:5555 ./scripts/sideload-tv.sh" >&2
  echo "   or: ./scripts/sideload-tv.sh <apk> <tv-ip>:5555" >&2
  exit 1
fi

for serial in "${TARGETS[@]}"; do
  echo "==> Installing Velvet onto $serial ..."
  adb -s "$serial" install -r -d "$APK"
  echo "==> AOT-compiling Velvet (speed profile) on $serial ..."
  adb -s "$serial" shell cmd package compile -m speed -f dev.bread.velvet || true
  if [ -n "$BRAIN_URL" ]; then
    echo "==> Provisioning Velvet on $serial with brain_url=$BRAIN_URL ..."
    # -f 0x20 (FLAG_INCLUDE_STOPPED_PACKAGES) reaches a freshly installed, never-launched app.
    receipt="$(adb -s "$serial" shell am broadcast -a dev.bread.velvet.ACTION_PROVISION \
      -n dev.bread.velvet/.ProvisioningReceiver -f 0x20 --es brain_url "'$BRAIN_URL'")"
    echo "$receipt"
    case "$receipt" in
      *"result=-1"*) ;; # RESULT_OK; the data line is the JSON receipt
      *) echo "Provisioning failed on $serial (see the receipt above)" >&2; exit 1 ;;
    esac
  fi
  echo "==> Launching Velvet on $serial ..."
  adb -s "$serial" shell am start -n dev.bread.velvet/.MainActivity
done
