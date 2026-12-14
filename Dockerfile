# syntax=docker/dockerfile:1.7
# hadolint global ignore=DL3008
# (DL3008: Debian stable security updates are wanted; apt packages stay unpinned.)
#
# Velvet Brain container image.
#
#   docker build -t velvet-brain .                      # build everything from source
#   docker compose up -d                                 # or use docker-compose.yml
#
# Stages
#   plugins         MoonBit WIT provider components (.component.wasm). Architecture-
#                   independent, so it always runs on the build host's platform.
#   brain-build     `cargo build --release -p velvet-brain` with cached registry/target.
#   brain-prebuilt  Reuses a binary from dist/docker/<arch>/velvet-brain (release CI).
#   runtime         debian:bookworm-slim, non-root `velvet` user, /config + /data.
#
# Build arguments
#   BRAIN_SOURCE    build (default) | prebuilt
#   VELVET_PLUGINS  auto (default)  use plugins/dist/*.component.wasm from the build
#                                   context when present, otherwise compile them
#                   prebuilt        require plugins/dist/*.component.wasm
#                   build           always compile from MoonBit source
#                   none            ship no plugins (bring your own via a volume)
#   VELVET_UID / VELVET_GID   uid/gid of the runtime user (default 1000:1000)
#
# Rust: wasmtime 51 needs rustc >= 1.97 (the workspace is edition 2024), so the
# builder tracks a current stable image rather than the edition minimum.

ARG RUST_VERSION=1.99
ARG DEBIAN_RELEASE=bookworm
ARG BRAIN_SOURCE=build

# -----------------------------------------------------------------------------
# MoonBit provider plugins
# -----------------------------------------------------------------------------
FROM --platform=$BUILDPLATFORM debian:${DEBIAN_RELEASE}-slim AS plugins
ARG VELVET_PLUGINS=auto
# Known-good toolchain for plugins/build.sh. Bump together and rebuild; keep in sync
# with .github/workflows/release.yml. Every archive is downloaded to a file and its
# SHA-256 checked before extraction, so a version bump must also bump its digests:
#   wasm-tools / wit-bindgen  GitHub release asset digests (gh api .../releases/tags/vX)
#   moonbit                   https://cli.moonbitlang.com/binaries/<ver>/moonbit-<target>.tar.gz.sha256
#   moonbit core              no published digest; sha256sum of cores/core-<ver>.tar.gz
ARG MOONBIT_VERSION=1.0.0-rc1+3c0520448
ARG MOONBIT_SHA256_X86_64=113527a9037fe12e463e6ac1e7698116bf703730243096328e4ac7e2774307c0
ARG MOONBIT_SHA256_AARCH64=258cbac118ab59c45fc3b419b6984d2b25cdeab43dd821f3d4cb1d2f671c16d2
ARG MOONBIT_CORE_SHA256=a3f7d82f1195e28ad9aad7b9b8b4cbca490cbf8146b306a376ea3beba4173751
ARG WASM_TOOLS_VERSION=1.263.0
ARG WASM_TOOLS_SHA256_X86_64=21c036c1740a0552124c79c6e2170cb61c5b016005671a6d5bc06cf642165431
ARG WASM_TOOLS_SHA256_AARCH64=773b5e6bf957f0d93a9a337c9c5fc4c35509706301a80799f57a76fa367fd1ca
ARG WIT_BINDGEN_VERSION=0.63.0
ARG WIT_BINDGEN_SHA256_X86_64=bf4efe883ab70d34a4740253911dda20caf895d58a003af58369506b04684cbe
ARG WIT_BINDGEN_SHA256_AARCH64=1f9b4fb9f3af15374e2a2d026f6a1fcd8b48f37655f59f48a32cb421e169cbe4
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
WORKDIR /src
COPY wit/ wit/
COPY plugins/ plugins/
RUN <<'EOF'
set -euo pipefail
mkdir -p /out
shopt -s nullglob
SHIPPED_PLUGINS=(tmdb trakt anilist)
prebuilt=(plugins/dist/*.component.wasm)

all_shipped_present() {
  local p f magic
  for p in "${SHIPPED_PLUGINS[@]}"; do
    f="plugins/dist/$p.component.wasm"
    [[ -s "$f" ]] || return 1
    magic="$(od -An -tx1 -N4 "$f" | tr -d ' \n')"
    [[ "$magic" == "0061736d" ]] || return 1
    if command -v wasm-tools >/dev/null 2>&1; then
      wasm-tools validate "$f" >/dev/null 2>&1 || return 1
    fi
  done
}

case "$VELVET_PLUGINS" in
  none)
    echo "VELVET_PLUGINS=none: shipping without provider plugins"
    exit 0 ;;
  prebuilt)
    if ! all_shipped_present; then
      echo "error: VELVET_PLUGINS=prebuilt but plugins/dist/ is missing one or more shipped plugins (${SHIPPED_PLUGINS[*]})." >&2
      echo "       Run ./plugins/build.sh first, or use --build-arg VELVET_PLUGINS=auto." >&2
      exit 1
    fi ;;
  auto|build) ;;
  *)
    echo "error: VELVET_PLUGINS must be auto|prebuilt|build|none (got '$VELVET_PLUGINS')" >&2
    exit 1 ;;
esac

if [[ "$VELVET_PLUGINS" != build ]] && all_shipped_present; then
  echo "Using ${#SHIPPED_PLUGINS[@]} prebuilt plugin component(s) from plugins/dist/"
  for p in "${SHIPPED_PLUGINS[@]}"; do
    cp "plugins/dist/$p.component.wasm" /out/
  done
  exit 0
fi

echo "Compiling MoonBit provider plugins (moonbit $MOONBIT_VERSION)"
apt-get update
apt-get install -y --no-install-recommends ca-certificates curl git
rm -rf /var/lib/apt/lists/*

# BEGIN plugin-toolchain (mirrored in .github/workflows/release.yml)
case "$(uname -m)" in
  x86_64)
    arch=x86_64 moon_target=linux-x86_64
    wasm_tools_sha256="$WASM_TOOLS_SHA256_X86_64"
    wit_bindgen_sha256="$WIT_BINDGEN_SHA256_X86_64"
    moonbit_sha256="$MOONBIT_SHA256_X86_64" ;;
  aarch64|arm64)
    arch=aarch64 moon_target=linux-aarch64
    wasm_tools_sha256="$WASM_TOOLS_SHA256_AARCH64"
    wit_bindgen_sha256="$WIT_BINDGEN_SHA256_AARCH64"
    moonbit_sha256="$MOONBIT_SHA256_AARCH64" ;;
  *) echo "error: no prebuilt plugin toolchain for $(uname -m)" >&2; exit 1 ;;
esac

# fetch <url> <sha256> <file>: download to a file and verify before anything reads it.
fetch() {
  curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$3" "$1"
  if ! printf '%s  %s\n' "$2" "$3" | sha256sum --check --strict --status -; then
    echo "error: SHA-256 mismatch for $1" >&2
    echo "       expected $2" >&2
    echo "       got      $(sha256sum "$3" | cut -d' ' -f1)" >&2
    exit 1
  fi
}

dl="$(mktemp -d)"
bin="$HOME/.local/bin"
moon_home="$HOME/.moon"
moon_ver="${MOONBIT_VERSION//+/%2B}"
gh=https://github.com/bytecodealliance
moon_cdn=https://cli.moonbitlang.com
mkdir -p "$bin"

fetch "$gh/wasm-tools/releases/download/v$WASM_TOOLS_VERSION/wasm-tools-$WASM_TOOLS_VERSION-$arch-linux.tar.gz" \
  "$wasm_tools_sha256" "$dl/wasm-tools.tar.gz"
tar -xzf "$dl/wasm-tools.tar.gz" --no-same-owner --strip-components=1 -C "$bin" \
  "wasm-tools-$WASM_TOOLS_VERSION-$arch-linux/wasm-tools"

fetch "$gh/wit-bindgen/releases/download/v$WIT_BINDGEN_VERSION/wit-bindgen-$WIT_BINDGEN_VERSION-$arch-linux.tar.gz" \
  "$wit_bindgen_sha256" "$dl/wit-bindgen.tar.gz"
tar -xzf "$dl/wit-bindgen.tar.gz" --no-same-owner --strip-components=1 -C "$bin" \
  "wit-bindgen-$WIT_BINDGEN_VERSION-$arch-linux/wit-bindgen"

# Same layout cli.moonbitlang.com/install/unix.sh produces, without piping a moving
# script into bash: pinned toolchain + core archives, verified, then `moon bundle`.
fetch "$moon_cdn/binaries/$moon_ver/moonbit-$moon_target.tar.gz" "$moonbit_sha256" "$dl/moonbit.tar.gz"
fetch "$moon_cdn/cores/core-$moon_ver.tar.gz" "$MOONBIT_CORE_SHA256" "$dl/core.tar.gz"
rm -rf "$moon_home"
mkdir -p "$moon_home/lib"
tar -xzf "$dl/moonbit.tar.gz" --no-same-owner -C "$moon_home"
tar -xzf "$dl/core.tar.gz" --no-same-owner -C "$moon_home/lib"
ln -sfn moon "$moon_home/bin/moonx"
find "$moon_home/bin" -maxdepth 1 -type f -exec chmod +x {} +
chmod +x "$moon_home/bin/internal/tcc"
PATH="$moon_home/bin:$PATH" moon -C "$moon_home/lib/core" bundle --warn-list -a --all
PATH="$moon_home/bin:$PATH" moon -C "$moon_home/lib/core" bundle --warn-list -a --target wasm-gc --quiet
rm -rf "$dl"
# END plugin-toolchain

export PATH="$HOME/.local/bin:$HOME/.moon/bin:$PATH"
moon version
wasm-tools --version
wit-bindgen --version

# Shipping plugins only; the sandbox test fixtures stay out of the image.
VELVET_PLUGIN_DIST=/out ./plugins/build.sh "${SHIPPED_PLUGINS[@]}"
EOF

# -----------------------------------------------------------------------------
# velvet-brain from source
# -----------------------------------------------------------------------------
FROM rust:${RUST_VERSION}-${DEBIAN_RELEASE} AS brain-build
ARG TARGETARCH
ARG VELVET_BUILD_VERSION=""
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
# web-remote/ + assets/ are present for builds that embed the web remote at compile time.
COPY web-remote/ web-remote/
COPY wit/ wit/
COPY assets/ assets/
ENV CARGO_TERM_COLOR=always \
    CARGO_PROFILE_RELEASE_STRIP=symbols \
    VELVET_BUILD_VERSION="${VELVET_BUILD_VERSION}"
RUN --mount=type=cache,id=velvet-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=velvet-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=velvet-target-${TARGETARCH},target=/src/target,sharing=locked \
    cargo build --release --locked -p velvet-brain \
 && mkdir -p /out \
 && cp target/release/velvet-brain /out/velvet-brain

# -----------------------------------------------------------------------------
# velvet-brain from a release binary (used by .github/workflows/release.yml)
# -----------------------------------------------------------------------------
FROM debian:${DEBIAN_RELEASE}-slim AS brain-prebuilt
ARG TARGETARCH
COPY dist/docker/${TARGETARCH}/velvet-brain /out/velvet-brain
RUN chmod 0755 /out/velvet-brain

# hadolint ignore=DL3006
FROM brain-${BRAIN_SOURCE} AS brain

# -----------------------------------------------------------------------------
# Runtime
# -----------------------------------------------------------------------------
FROM debian:${DEBIAN_RELEASE}-slim AS runtime
ARG VERSION=dev
ARG VELVET_UID=1000
ARG VELVET_GID=1000

LABEL org.opencontainers.image.title="velvet-brain" \
      org.opencontainers.image.description="Velvet headless streaming brain: catalogs, sandboxed Wasm providers, optical-aware stream ranking, TV + phone remote control plane." \
      org.opencontainers.image.source="https://github.com/getvelvet/velvet" \
      org.opencontainers.image.documentation="https://github.com/getvelvet/velvet/blob/master/docs/AGENT-SETUP.md" \
      org.opencontainers.image.licenses="AGPL-3.0-only AND MIT" \
      org.opencontainers.image.version="${VERSION}"

# ca-certificates: HTTPS to catalogs/debrid CDNs. curl: HEALTHCHECK + debugging.
# ffmpeg: Watch Here MKV/audio remuxing into fMP4 HLS for browser/phone playback.
# tini: PID 1 that forwards SIGTERM so `docker stop` is clean and fast.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl ffmpeg tini \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --gid "${VELVET_GID}" velvet \
 && useradd --uid "${VELVET_UID}" --gid velvet --home-dir /config --no-create-home \
      --shell /usr/sbin/nologin velvet \
 && mkdir -p /config /data /usr/share/velvet/plugins \
 && chown velvet:velvet /config /data \
 && chmod 0755 /usr/share/velvet/plugins

COPY --from=brain /out/velvet-brain /usr/local/bin/velvet-brain
COPY --chmod=0644 --from=plugins /out/ /usr/share/velvet/plugins/
COPY web-remote/ /usr/share/velvet/web-remote/
COPY docs/velvet.example.toml /usr/share/velvet/velvet.example.toml
COPY LICENSE docs/legal/LICENSE-MIT docs/legal/THIRD_PARTY_NOTICES.md crates/velvet-ranker/generated/GOOSE-LICENSE /usr/share/velvet/
RUN ln -s velvet-brain /usr/local/bin/velvet \
 && find /usr/share/velvet/web-remote -type f -name '*.test.*' -delete

COPY --chmod=0755 <<'EOF' /usr/local/bin/velvet-entrypoint
#!/bin/sh
# velvet-brain container entrypoint.
#   (no args) | serve [flags]       run the brain (first run scaffolds /config via `init`)
#   <subcommand> [args]             doctor, auth, setup-url, config, import, mcp, ...
set -eu

# Accept `docker compose run velvet velvet doctor` as well as `... doctor`.
case "${1:-}" in velvet|velvet-brain) shift ;; esac
[ "$#" -eq 0 ] && set -- serve

needs_write=0
case "$1" in serve|init|-*) needs_write=1 ;; esac

if [ "$needs_write" = 1 ]; then
  for dir in /config "${VELVET_DATA_DIR:-/data}"; do
    if [ ! -w "$dir" ]; then
      cat >&2 <<MSG
velvet: $dir is not writable by uid $(id -u):$(id -g).
  Bind-mounted directories must be owned by the container user. On the host:
    mkdir -p config data && sudo chown -R $(id -u):$(id -g) config data
  or run the container as your own user (docker-compose.yml reads VELVET_UID/VELVET_GID):
    VELVET_UID=\$(id -u) VELVET_GID=\$(id -g) docker compose up -d
MSG
      exit 73
    fi
  done
fi

# Keep bundled core plugins refreshed in the persistent plugins dir (/data/plugins by default)
# so user-installed companion plugins survive container upgrades and work under any VELVET_UID.
plugins_dir="${VELVET_PLUGINS_DIR:-/data/plugins}"
if [ "$plugins_dir" != /usr/share/velvet/plugins ]; then
  if [ "$needs_write" = 1 ] || [ -w "$plugins_dir" ] || [ -w "$(dirname "$plugins_dir")" ]; then
    mkdir -p "$plugins_dir"
    for wasm in /usr/share/velvet/plugins/*.component.wasm; do
      [ -f "$wasm" ] || continue
      cp -f "$wasm" "$plugins_dir/$(basename "$wasm")"
    done
  fi
fi

# First run: scaffold velvet.toml + secrets.toml (0600) and detect LAN/Tailscale URLs.
# Container paths always come from VELVET_* env, so scaffolded relative paths are harmless.
case "$1" in serve|-*) first_run_cmd=1 ;; *) first_run_cmd=0 ;; esac
if [ "$first_run_cmd" = 1 ] && [ ! -f /config/velvet.toml ] && [ "${VELVET_AUTO_INIT:-1}" = 1 ]; then
  velvet-brain init --config /config/velvet.toml \
    || echo "velvet: init did not complete; continuing with built-in defaults" >&2
fi

# `serve` is also the default with no subcommand; dropping the word keeps flags-only
# invocations working on every velvet-brain release.
[ "$1" = serve ] && shift
exec velvet-brain "$@"
EOF

# hadolint ignore=DL3064
ENV HOME=/config \
    VELVET_BIND_ADDR=0.0.0.0:7420 \
    VELVET_DATA_DIR=/data \
    VELVET_PLUGINS_DIR=/data/plugins \
    VELVET_SECRETS_PATH=/config/secrets.toml \
    VELVET_WEB_REMOTE_DIR=/usr/share/velvet/web-remote \
    VELVET_HEALTH_URL=http://127.0.0.1:7420/health \
    RUST_LOG=velvet_brain=info,tower_http=info

# `velvet.toml` resolves relative to the working directory, so every subcommand
# (`docker compose exec velvet velvet doctor --json`) finds /config/velvet.toml.
WORKDIR /config
VOLUME ["/config", "/data"]
# 7420/tcp: HTTP + WebSocket API, /remote. mDNS (_velvet._tcp, 5353/udp) needs host networking.
EXPOSE 7420/tcp
USER ${VELVET_UID}:${VELVET_GID}

# Shell form so $VELVET_HEALTH_URL expands.
# hadolint ignore=DL3025
HEALTHCHECK --interval=30s --timeout=5s --start-period=40s --retries=3 \
  CMD curl -fsS --max-time 4 "$VELVET_HEALTH_URL" >/dev/null || exit 1

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/velvet-entrypoint"]
CMD ["serve"]
