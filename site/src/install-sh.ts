// The script served at /install.sh. It mirrors skills/velvet-setup/SKILL.md section 1a and
// adds nothing to it beyond stricter download and checksum handling and clearer failures.

import { PROVIDER_PACK_URL, type Repo } from "./env.ts";

export function installScript(repo: Repo): string {
  return `#!/usr/bin/env bash
# Velvet brain installer.
#
#   curl -fsSL https://getvelvet.tv/install.sh | bash
#
# What it does, and nothing else:
#   1. Picks the prebuilt velvet-brain for this machine (Linux x86_64/arm64 with glibc 2.28+,
#      macOS 11+ on Apple silicon/Intel).
#   2. Downloads that tarball and SHA256SUMS.txt from the latest GitHub release.
#   3. Verifies the tarball's SHA-256 against SHA256SUMS.txt and stops if it does not match.
#   4. Installs velvet-brain and the velvet symlink into ~/.local/bin, and the bundled core
#      plugins (TMDb, Trakt, AniList) into ~/.local/share/velvet/plugins.
# It never uses sudo, never starts a service, and never asks for a key.
# To install from a mirror of the release assets, set VELVET_RELEASE_BASE to its https:// URL.
set -euo pipefail

usage() {
  cat <<'USAGE'
Velvet brain installer for Linux and macOS.

Usage:
  curl -fsSL https://getvelvet.tv/install.sh | bash
  curl -fsSL https://getvelvet.tv/install.sh | bash -s -- --help

It takes no options besides -h / --help. Downloads come from the latest GitHub release and are
checked against its SHA-256 sums before anything is installed.

Environment:
  VELVET_RELEASE_BASE   https:// URL of a mirror of the release assets
USAGE
}

# Every download is HTTPS, redirects included, with bounded time and retries. The one exception
# is a file:// mirror that main() has already checked was opted into.
fetch() {
  if [ "$velvet_file_mirror" = "1" ]; then
    curl -fsSL --proto '=file' --globoff -o "$1" -- "$2"
  else
    curl -fsSL --proto '=https' --proto-redir '=https' --connect-timeout 15 --max-time 300 --retry 3 --globoff -o "$1" -- "$2"
  fi
}

main() {
  local base platform os arch target tarball sums_line verified tool mac_major shell_name
  local pkg plugin plugin_count staged_bin stage_suffix backup_dir swapped_manifest staged_manifest swap_idx
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -h|--help)
        usage
        exit 0
        ;;
      *)
        printf 'velvet: unknown argument: %s (try --help). Nothing was installed.\\n' "$1" >&2
        exit 2
        ;;
    esac
  done

  case "\${HOME:-}" in
    /*) ;;
    *)
      echo "velvet: HOME must be set to your home directory. Nothing was installed." >&2
      exit 1
      ;;
  esac

  base="\${VELVET_RELEASE_BASE:-https://github.com/${repo.owner}/${repo.name}/releases/latest/download}"
  while [ "\${base%/}" != "$base" ]; do base="\${base%/}"; done
  velvet_file_mirror=0
  case "$base" in
    https://*) ;;
    file://*)
      # Local files skip TLS, so a test run has to ask for them by name.
      if [ "\${VELVET_UNSAFE_ALLOW_FILE_MIRROR:-}" != "1" ]; then
        echo "velvet: refusing a file:// VELVET_RELEASE_BASE; use an https:// URL. Nothing was installed." >&2
        exit 1
      fi
      echo "velvet: warning: installing from a local file mirror (VELVET_UNSAFE_ALLOW_FILE_MIRROR=1)." >&2
      velvet_file_mirror=1
      ;;
    *)
      echo "velvet: refusing a VELVET_RELEASE_BASE that is not https://. Nothing was installed." >&2
      exit 1
      ;;
  esac

  platform="$(uname -sm)"
  os="\${platform%% *}"
  arch="\${platform#* }"
  if [ "$os" = "Darwin" ]; then
    mac_major="$(sw_vers -productVersion 2>/dev/null | cut -d. -f1 || echo 0)"
    if [ "$mac_major" -gt 0 ] && [ "$mac_major" -lt 11 ]; then
      echo "velvet: macOS 11 (Big Sur) or newer is required (detected $(sw_vers -productVersion))." >&2
      exit 1
    fi
    # A Rosetta-translated shell reports x86_64 on Apple silicon; install the native arm64 build.
    if [ "$arch" = "x86_64" ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = "1" ]; then
      arch="arm64"
    fi
  fi

  case "$os $arch" in
    "Linux x86_64")            target=x86_64-unknown-linux-gnu ;;
    "Linux aarch64"|"Linux arm64") target=aarch64-unknown-linux-gnu ;;
    "Darwin arm64")            target=aarch64-apple-darwin ;;
    "Darwin x86_64")           target=x86_64-apple-darwin ;;
    *)
      echo "velvet: no prebuilt binary for $os $arch." >&2
      echo "velvet: use Docker or build from source: https://github.com/${repo.owner}/${repo.name}" >&2
      exit 1
      ;;
  esac

  for tool in curl tar install; do
    command -v "$tool" >/dev/null 2>&1 || { echo "velvet: '$tool' is required but was not found." >&2; exit 1; }
  done

  tarball="velvet-brain-$target.tar.gz"
  # Not a local: the EXIT trap runs after main returns and still needs it.
  velvet_tmp="$(mktemp -d)"
  trap 'rm -rf "$velvet_tmp"' EXIT
  cd "$velvet_tmp"

  echo "velvet: downloading $tarball"
  fetch "$tarball" "$base/$tarball"
  fetch SHA256SUMS.txt "$base/SHA256SUMS.txt"

  # Exactly one checksum line must name this tarball. Anything else is treated as tampering.
  sums_line="$(grep -E "^[0-9a-fA-F]{64}[[:space:]]+[*]?$tarball\\$" SHA256SUMS.txt || true)"
  if [ -z "$sums_line" ] || [ "$(printf '%s\\n' "$sums_line" | wc -l | tr -d ' ')" != "1" ]; then
    echo "velvet: SHA256SUMS.txt has no single entry for $tarball. Nothing was installed." >&2
    exit 1
  fi

  echo "velvet: verifying SHA-256"
  if command -v sha256sum >/dev/null 2>&1; then
    verified="$(printf '%s\\n' "$sums_line" | sha256sum -c - >/dev/null 2>&1 && echo yes || echo no)"
  elif command -v shasum >/dev/null 2>&1; then
    verified="$(printf '%s\\n' "$sums_line" | shasum -a 256 -c - >/dev/null 2>&1 && echo yes || echo no)"
  else
    echo "velvet: neither sha256sum nor shasum is available, so the download cannot be verified. Nothing was installed." >&2
    exit 1
  fi
  if [ "$verified" != "yes" ]; then
    echo "velvet: SHA-256 mismatch for $tarball. The download is corrupt or was altered. Nothing was installed." >&2
    exit 1
  fi

  tar xzf "$tarball"
  pkg="$velvet_tmp/velvet-brain-$target"
  if [ ! -f "$pkg/velvet-brain" ] || [ ! -f "$pkg/velvet.example.toml" ]; then
    echo "velvet: downloaded archive is missing required files. Nothing was installed." >&2
    exit 1
  fi
  plugin_count=0
  for plugin in "$pkg"/plugins/*.component.wasm; do
    [ -f "$plugin" ] || continue
    plugin_count=$((plugin_count + 1))
  done
  if [ "$plugin_count" -eq 0 ]; then
    echo "velvet: downloaded archive is missing bundled plugins. Nothing was installed." >&2
    exit 1
  fi

  # Stage and preflight-verify the replacement binary before touching any live files.
  staged_bin="$velvet_tmp/staged-velvet-brain"
  install -m 0755 "$pkg/velvet-brain" "$staged_bin"
  if [ "$os" = "Darwin" ] && command -v xattr >/dev/null 2>&1; then
    xattr -d com.apple.quarantine "$staged_bin" 2>/dev/null || true
    xattr -dr com.apple.quarantine "$pkg/plugins" 2>/dev/null || true
  fi
  if ! "$staged_bin" --version >/dev/null 2>&1; then
    echo "velvet: downloaded binary failed its --version check. Nothing was installed." >&2
    if [ "$os" = "Linux" ]; then
      echo "velvet: the Linux build needs glibc 2.28 or newer. On Alpine or an older distro, use Docker." >&2
    fi
    exit 1
  fi

  mkdir -p "$HOME/.local/bin" "$HOME/.local/share/velvet/plugins" "$HOME/.config/velvet"

  stage_suffix=".velvet-new.$$"
  backup_dir="$velvet_tmp/backup"
  mkdir -p "$backup_dir"
  swapped_manifest="$velvet_tmp/swapped"
  staged_manifest="$velvet_tmp/staged"
  : > "$swapped_manifest"
  : > "$staged_manifest"
  swap_idx=0

  cleanup_staged() {
    local p failed=0
    if [ -f "$staged_manifest" ]; then
      while IFS= read -r p; do
        rm -f "$p" || failed=1
      done < "$staged_manifest" || failed=1
    fi
    return "$failed"
  }

  backup_target() {
    local target="$1" idx=$((swap_idx + 1))
    if [ -L "$target" ]; then
      readlink "$target" > "$backup_dir/$idx" || return 1
      printf '%s\\tsymlink\\t%s\\n' "$idx" "$target" >> "$swapped_manifest" || return 1
    elif [ -f "$target" ]; then
      cp -p "$target" "$backup_dir/$idx" || return 1
      printf '%s\\tfile\\t%s\\n' "$idx" "$target" >> "$swapped_manifest" || return 1
    else
      printf '%s\\tabsent\\t%s\\n' "$idx" "$target" >> "$swapped_manifest" || return 1
    fi
    swap_idx=$idx
  }

  restore_target() {
    local i="$1" line idx kind target backup_file link_target stage
    line="$(grep "^$i	" "$swapped_manifest")" || return 1
    IFS='	' read -r idx kind target <<< "$line" || return 1
    backup_file="$backup_dir/$idx"
    stage="$target$stage_suffix"
    # Restore through a fresh inode too. Keep the backup intact if rename fails.
    rm -f "$stage" || return 1
    case "$kind" in
      absent) rm -f "$target"; return $? ;;
      file) cp -p "$backup_file" "$stage" || return 1 ;;
      symlink)
        link_target="$(cat "$backup_file")" || return 1
        ln -s "$link_target" "$stage" || return 1
        ;;
      *) return 1 ;;
    esac
    mv -f "$stage" "$target"
  }

  abort_swap() {
    # One reverse pass, even if another signal arrives or a restore fails.
    trap '' HUP INT TERM
    local status="$1" i failed=0
    echo "velvet: installation failed while replacing files; restoring previous installation." >&2
    for ((i=swap_idx; i>0; i--)); do
      restore_target "$i" || failed=1
    done
    cleanup_staged || failed=1
    if [ "$failed" -ne 0 ]; then
      trap - EXIT
      echo "velvet: rollback incomplete. Recovery files and manifest retained in $velvet_tmp" >&2
    fi
    exit "$status"
  }

  perform_swap() {
    local bin_target link_target example_target bin_stage link_stage example_stage plugin_name plugin_target plugin_stage
    bin_target="$HOME/.local/bin/velvet-brain"
    link_target="$HOME/.local/bin/velvet"
    example_target="$HOME/.local/share/velvet/velvet.example.toml"

    bin_stage="$bin_target$stage_suffix"
    link_stage="$link_target$stage_suffix"
    example_stage="$example_target$stage_suffix"

    # 1. Stage all replacement files onto the destination filesystem first.
    #    Using install (new inode) + atomic mv avoids modifying a running signed
    #    arm64 binary inode in place on macOS.
    printf '%s\\n' "$bin_stage" >> "$staged_manifest" || return 1
    install -m 0755 "$staged_bin" "$bin_stage" || return 1

    printf '%s\\n' "$link_stage" >> "$staged_manifest" || return 1
    rm -f "$link_stage" || return 1
    ln -s velvet-brain "$link_stage" || return 1

    for plugin in "$pkg"/plugins/*.component.wasm; do
      [ -f "$plugin" ] || continue
      plugin_name="\${plugin##*/}"
      plugin_stage="$HOME/.local/share/velvet/plugins/$plugin_name$stage_suffix"
      printf '%s\\n' "$plugin_stage" >> "$staged_manifest" || return 1
      cp "$plugin" "$plugin_stage" || return 1
    done

    printf '%s\\n' "$example_stage" >> "$staged_manifest" || return 1
    cp "$pkg/velvet.example.toml" "$example_stage" || return 1

    # 2. Back up existing live files and atomically rename staged replacements into place.
    backup_target "$bin_target" || return 1
    mv -f "$bin_stage" "$bin_target" || return 1

    backup_target "$link_target" || return 1
    mv -f "$link_stage" "$link_target" || return 1

    for plugin in "$pkg"/plugins/*.component.wasm; do
      [ -f "$plugin" ] || continue
      plugin_name="\${plugin##*/}"
      plugin_target="$HOME/.local/share/velvet/plugins/$plugin_name"
      plugin_stage="$plugin_target$stage_suffix"
      backup_target "$plugin_target" || return 1
      mv -f "$plugin_stage" "$plugin_target" || return 1
    done

    backup_target "$example_target" || return 1
    mv -f "$example_stage" "$example_target" || return 1
  }

  trap 'abort_swap 129' HUP
  trap 'abort_swap 130' INT
  trap 'abort_swap 143' TERM
  perform_swap || abort_swap 1
  trap - HUP INT TERM
  cleanup_staged

  if [ "$os" = "Darwin" ] && command -v xattr >/dev/null 2>&1; then
    xattr -d com.apple.quarantine "$HOME/.local/bin/velvet-brain" 2>/dev/null || true
    xattr -dr com.apple.quarantine "$HOME/.local/share/velvet/plugins" 2>/dev/null || true
  fi

  echo
  echo "velvet: installed velvet-brain to ~/.local/bin (checksum verified)."
  case ":$PATH:" in
    *":$HOME/.local/bin:"*) ;;
    *)
      shell_name="$(basename "\${SHELL:-}")"
      echo "velvet: ~/.local/bin is not on your PATH."
      case "$shell_name" in
        zsh)
          cat <<'PATH_HINT'
velvet: add it with:  echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc && source ~/.zshrc
PATH_HINT
          ;;
        fish)
          echo 'velvet: add it with:  fish_add_path ~/.local/bin'
          ;;
        bash)
          if [ "$os" = "Darwin" ]; then
            cat <<'PATH_HINT'
velvet: add it with:  echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bash_profile && source ~/.bash_profile
PATH_HINT
          else
            cat <<'PATH_HINT'
velvet: add it with:  echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc && source ~/.bashrc
PATH_HINT
          fi
          ;;
        *)
          echo 'velvet: add "$HOME/.local/bin" to your shell profile PATH.'
          ;;
      esac
      ;;
  esac

  if [ "$os" = "Darwin" ] && command -v launchctl >/dev/null 2>&1 && launchctl print "gui/$(id -u)/tv.getvelvet.brain" >/dev/null 2>&1; then
    echo
    echo "velvet: existing launchd service detected. Restart it to load the new binary:"
    echo "  velvet-brain service restart"
  elif [ "$os" = "Linux" ] && command -v systemctl >/dev/null 2>&1 && systemctl --user is-active --quiet velvet-brain.service 2>/dev/null; then
    echo
    echo "velvet: existing systemd service detected. Restart it to load the new binary:"
    echo "  velvet-brain service restart"
  fi

  if ! command -v ffmpeg >/dev/null 2>&1 && [ ! -x /opt/homebrew/bin/ffmpeg ] && [ ! -x /usr/local/bin/ffmpeg ]; then
    echo
    echo "velvet: ffmpeg was not found (optional: only needed for Watch Here on a phone or browser; TV direct-play works without it)."
    if [ "$os" = "Darwin" ]; then
      echo "  brew install ffmpeg"
    else
      echo "  Install with your package manager (for example: apt install ffmpeg or pacman -S ffmpeg)."
    fi
  fi

  cat <<'NEXT'

Next steps:

  "$HOME/.local/bin/velvet-brain" setup

That one command writes the config, keeps the brain running across reboots, and prints a private
link (and QR code) for adding your provider keys from a phone or laptop.
AI agents: run it with --non-interactive --json.

Optional companion stream and debrid plugins, once setup is done:

  ~/.local/bin/velvet-brain plugin install ${PROVIDER_PACK_URL}

Full guide: https://getvelvet.tv/llms.txt
CLI reference: https://github.com/${repo.owner}/${repo.name}/blob/master/docs/AGENT-SETUP.md
NEXT
}

main "$@"
`;
}
