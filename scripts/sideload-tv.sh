#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APK="${1:-$ROOT/client-tv/android/app/build/outputs/apk/debug/app-debug.apk}"
BRAIN_URL="${BRAIN_URL:-}"
TARGETS=("${@:2}")

if [ ! -f "$APK" ]; then
  echo "APK not found at $APK — run ./scripts/build-all.sh first" >&2
  exit 1
fi

if [ ${#TARGETS[@]} -eq 0 ]; then
  mapfile -t TARGETS < <(adb devices | awk 'NR>1 && $2=="device" {print $1}')
fi

if [ ${#TARGETS[@]} -eq 0 ]; then
  echo "No ADB devices connected. Example: ./scripts/sideload-tv.sh <apk> 192.168.1.51:5555" >&2
  exit 1
fi

for serial in "${TARGETS[@]}"; do
  echo "==> Installing Velvet onto $serial ..."
  adb -s "$serial" install -r -d "$APK"
  if [ -n "$BRAIN_URL" ]; then
    echo "==> Launching Velvet on $serial pointed at $BRAIN_URL ..."
    adb -s "$serial" shell am start -n dev.bread.velvet/.MainActivity --es brain_url "$BRAIN_URL"
  else
    echo "==> Launching Velvet on $serial ..."
    adb -s "$serial" shell am start -n dev.bread.velvet/.MainActivity
  fi
done
