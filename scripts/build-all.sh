#!/usr/bin/env bash
# Build shipping Velvet artifacts (core plugins, release velvet-brain, multi-ABI TV APK).
# Pass --with-sim to also compile the host Linux headless EGL simulator (`velvet-sim`).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.local/bin:$HOME/.moon/bin:$PATH"

HOST_OS="$(uname -s)"
if [ -z "${ANDROID_HOME:-}" ]; then
  if [ -n "${ANDROID_SDK_ROOT:-}" ]; then
    ANDROID_HOME="$ANDROID_SDK_ROOT"
  elif [ "$HOST_OS" = "Darwin" ]; then
    ANDROID_HOME="$HOME/Library/Android/sdk"
  else
    ANDROID_HOME="$HOME/Android/Sdk"
  fi
fi
export ANDROID_HOME

if [ -z "${JAVA_HOME:-}" ]; then
  if [ "$HOST_OS" = "Darwin" ] && [ -x /usr/libexec/java_home ]; then
    JAVA_HOME="$(/usr/libexec/java_home -v 17 2>/dev/null || true)"
  fi
  if [ -z "${JAVA_HOME:-}" ] && ! java -version 2>&1 | grep -Eq 'version "17(\.|")'; then
    if command -v mise >/dev/null 2>&1; then
      JAVA_HOME="$(mise where java@temurin-17 2>/dev/null || mise where java@17 2>/dev/null || mise where java 2>/dev/null || true)"
    fi
  fi
fi
if [ -n "${JAVA_HOME:-}" ]; then
  export JAVA_HOME
  export PATH="$JAVA_HOME/bin:$PATH"
fi

WITH_SIM=0
for arg in "$@"; do
  case "$arg" in
    --with-sim) WITH_SIM=1 ;;
    *) echo "Unknown flag: $arg" >&2; exit 2 ;;
  esac
done

echo "==> [1/4] Building core catalog and metadata components..."
if [ -x "$ROOT/plugins/build.sh" ]; then
  (cd "$ROOT" && ./plugins/build.sh --prod-only)
fi

echo "==> [2/4] Building release velvet-brain (Goose ranker + Turso DB + Wasmtime)..."
(cd "$ROOT" && cargo build --release --locked -p velvet-brain)

echo "==> [3/4] Cross-compiling Zig + Clay + GLES 3.2 TV engine (armv7 + arm64)..."
(
  cd "$ROOT/client-tv/engine"
  if [ "$WITH_SIM" -eq 1 ]; then
    if [ "$HOST_OS" = "Linux" ]; then
      zig build android-armv7 android-arm64 install
    else
      echo "    (skipping Linux headless EGL desktop sim on $HOST_OS)"
      zig build android-armv7 android-arm64
    fi
  else
    zig build android-armv7 android-arm64
  fi
)

mkdir -p "$ROOT/client-tv/android/app/src/main/jniLibs/armeabi-v7a"
mkdir -p "$ROOT/client-tv/android/app/src/main/jniLibs/arm64-v8a"
cp "$ROOT/client-tv/engine/zig-out/android-armv7/libvelvet_engine.so" \
   "$ROOT/client-tv/android/app/src/main/jniLibs/armeabi-v7a/libvelvet_engine.so"
cp "$ROOT/client-tv/engine/zig-out/android-arm64/libvelvet_engine.so" \
   "$ROOT/client-tv/android/app/src/main/jniLibs/arm64-v8a/libvelvet_engine.so"
python3 "$ROOT/scripts/check-contracts.py" --so-only \
  --so "$ROOT/client-tv/android/app/src/main/jniLibs/armeabi-v7a/libvelvet_engine.so" \
  --so "$ROOT/client-tv/android/app/src/main/jniLibs/arm64-v8a/libvelvet_engine.so"

echo "==> [4/4] Building multi-ABI zero-GMS Android TV / Fire TV release APK (R8 + resource shrink)..."
APP_VERSION_NAME="${VELVET_BUILD_VERSION:-}"
if [ -z "$APP_VERSION_NAME" ] && command -v git >/dev/null 2>&1; then
  git_desc="$(git -C "$ROOT" describe --tags --match 'v[0-9]*' --long --abbrev=7 2>/dev/null || true)"
  if [[ "$git_desc" =~ ^v([0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?)-([0-9]+)-g([0-9a-f]+)$ ]]; then
    if [ "${BASH_REMATCH[3]}" = "0" ]; then
      APP_VERSION_NAME="${BASH_REMATCH[1]}"
    else
      APP_VERSION_NAME="${BASH_REMATCH[1]}+dev.${BASH_REMATCH[3]}.g${BASH_REMATCH[4]}"
    fi
  fi
fi
GRADLE_ARGS=(assembleRelease)
if [ -n "$APP_VERSION_NAME" ]; then
  GRADLE_ARGS+=("-PvelvetVersionName=$APP_VERSION_NAME")
fi
(cd "$ROOT/client-tv/android" && ./gradlew "${GRADLE_ARGS[@]}")

echo "==> Build complete:"
ls -lh "$ROOT/target/release/velvet-brain" \
       "$ROOT/client-tv/android/app/build/outputs/apk/release/app-release.apk"
