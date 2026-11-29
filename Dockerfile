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
# Known-good toolchain for plugins/build.sh. Bump together and rebuild.
ARG MOONBIT_VERSION=1.0.0-rc1+3c0520448
ARG WASM_TOOLS_VERSION=1.263.0
ARG WIT_BINDGEN_VERSION=0.63.0
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
WORKDIR /src
COPY wit/ wit/
COPY plugins/ plugins/
RUN <<'EOF'
set -euo pipefail
mkdir -p /out
shopt -s nullglob
prebuilt=(plugins/dist/*.component.wasm)

case "$VELVET_PLUGINS" in
  none)
    echo "VELVET_PLUGINS=none: shipping without provider plugins"
    exit 0 ;;
  prebuilt)
    if (( ${#prebuilt[@]} == 0 )); then
      echo "error: VELVET_PLUGINS=prebuilt but plugins/dist/*.component.wasm is empty." >&2
      echo "       Run ./plugins/build.sh first, or use --build-arg VELVET_PLUGINS=auto." >&2
      exit 1
    fi ;;
  auto|build) ;;
  *)
    echo "error: VELVET_PLUGINS must be auto|prebuilt|build|none (got '$VELVET_PLUGINS')" >&2
    exit 1 ;;
esac

if [[ "$VELVET_PLUGINS" != build && ${#prebuilt[@]} -gt 0 ]]; then
  echo "Using ${#prebuilt[@]} prebuilt plugin component(s) from plugins/dist/"
  cp "${prebuilt[@]}" /out/
  exit 0
fi

echo "Compiling MoonBit provider plugins (moonbit $MOONBIT_VERSION)"
apt-get update
apt-get install -y --no-install-recommends ca-certificates curl git
rm -rf /var/lib/apt/lists/*

case "$(uname -m)" in
  x86_64) arch=x86_64 ;;
  aarch64|arm64) arch=aarch64 ;;
  *) echo "error: no prebuilt wasm-tools/wit-bindgen for $(uname -m)" >&2; exit 1 ;;
esac
mkdir -p /root/.local/bin
gh=https://github.com/bytecodealliance
curl -fsSL "$gh/wasm-tools/releases/download/v$WASM_TOOLS_VERSION/wasm-tools-$WASM_TOOLS_VERSION-$arch-linux.tar.gz" \
  | tar xz --strip-components=1 -C /root/.local/bin "wasm-tools-$WASM_TOOLS_VERSION-$arch-linux/wasm-tools"
curl -fsSL "$gh/wit-bindgen/releases/download/v$WIT_BINDGEN_VERSION/wit-bindgen-$WIT_BINDGEN_VERSION-$arch-linux.tar.gz" \
  | tar xz --strip-components=1 -C /root/.local/bin "wit-bindgen-$WIT_BINDGEN_VERSION-$arch-linux/wit-bindgen"
curl -fsSL https://cli.moonbitlang.com/install/unix.sh | MOONBIT_INSTALL_VERSION="$MOONBIT_VERSION" bash

export PATH="/root/.local/bin:/root/.moon/bin:$PATH"
moon version
wasm-tools --version
wit-bindgen --version

# Shipping plugins only; the sandbox test fixtures stay out of the image.
VELVET_PLUGIN_DIST=/out ./plugins/build.sh tmdb trakt torrentio comet torz premiumize realdebrid
EOF

# -----------------------------------------------------------------------------
# velvet-brain from source
# -----------------------------------------------------------------------------
FROM rust:${RUST_VERSION}-${DEBIAN_RELEASE} AS brain-build
ARG TARGETARCH
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
# web-remote/ + assets/ are present for builds that embed the web remote at compile time.
COPY web-remote/ web-remote/
COPY wit/ wit/
COPY assets/ assets/
ENV CARGO_TERM_COLOR=always \
    CARGO_PROFILE_RELEASE_STRIP=symbols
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
      org.opencontainers.image.source="https://github.com/0xBreadguy/velvet" \
      org.opencontainers.image.documentation="https://github.com/0xBreadguy/velvet/blob/master/docs/AGENT-SETUP.md" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.version="${VERSION}"

# ca-certificates: HTTPS to catalogs/debrid CDNs. curl: HEALTHCHECK + debugging.
# tini: PID 1 that forwards SIGTERM so `docker stop` is clean and fast.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl tini \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --gid "${VELVET_GID}" velvet \
 && useradd --uid "${VELVET_UID}" --gid velvet --home-dir /config --no-create-home \
      --shell /usr/sbin/nologin velvet \
 && mkdir -p /config /data /usr/share/velvet/plugins \
 && chown velvet:velvet /config /data

COPY --from=brain /out/velvet-brain /usr/local/bin/velvet-brain
COPY --from=plugins /out/ /usr/share/velvet/plugins/
COPY web-remote/ /usr/share/velvet/web-remote/
COPY velvet.example.toml /usr/share/velvet/velvet.example.toml
RUN ln -s velvet-brain /usr/local/bin/velvet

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
    VELVET_PLUGINS_DIR=/usr/share/velvet/plugins \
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
