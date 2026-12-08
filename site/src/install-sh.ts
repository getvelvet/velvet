// The script served at /install.sh. It mirrors skills/velvet-setup/SKILL.md section 1a and
// adds nothing to it beyond stricter checksum handling and clearer failures.

import type { Repo } from "./env.ts";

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
# To install from a mirror of the release assets, set VELVET_RELEASE_BASE to its URL.
set -euo pipefail

main() {
  local base platform os arch target tarball sums_line verified tool mac_major shell_name
  base="\${VELVET_RELEASE_BASE:-https://github.com/${repo.owner}/${repo.name}/releases/latest/download}"
  while [ "\${base%/}" != "$base" ]; do base="\${base%/}"; done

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
  curl -fsSL --proto '=https,file' --proto-redir '=https' --globoff -o "$tarball" -- "$base/$tarball"
  curl -fsSL --proto '=https,file' --proto-redir '=https' --globoff -o SHA256SUMS.txt -- "$base/SHA256SUMS.txt"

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
  mkdir -p "$HOME/.local/bin" "$HOME/.local/share/velvet/plugins" "$HOME/.config/velvet"
  # Use install (unlink + create) rather than cp so overwriting a running signed arm64 binary
  # on macOS never triggers a code-signature kill on the replacement inode.
  install -m 0755 "velvet-brain-$target/velvet-brain" "$HOME/.local/bin/velvet-brain"
  ln -sf velvet-brain "$HOME/.local/bin/velvet"
  cp "velvet-brain-$target"/plugins/*.component.wasm "$HOME/.local/share/velvet/plugins/"
  cp "velvet-brain-$target/velvet.example.toml" "$HOME/.local/share/velvet/"

  if [ "$os" = "Darwin" ] && command -v xattr >/dev/null 2>&1; then
    xattr -d com.apple.quarantine "$HOME/.local/bin/velvet-brain" 2>/dev/null || true
    xattr -dr com.apple.quarantine "$HOME/.local/share/velvet/plugins" 2>/dev/null || true
  fi

  if ! "$HOME/.local/bin/velvet-brain" --version >/dev/null 2>&1; then
    echo "velvet: installed binary at ~/.local/bin/velvet-brain failed its --version check." >&2
    if [ "$os" = "Linux" ]; then
      echo "velvet: the Linux build needs glibc 2.28 or newer. On Alpine or an older distro, use Docker." >&2
    fi
    exit 1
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

  if [ "$os" = "Darwin" ] && command -v launchctl >/dev/null 2>&1 && launchctl print "gui/$(id -u)/dev.bread.velvet.brain" >/dev/null 2>&1; then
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

  velvet-brain init --config ~/.config/velvet/velvet.toml
  velvet-brain config set brain.plugins_dir "$HOME/.local/share/velvet/plugins" --config ~/.config/velvet/velvet.toml
  velvet-brain config set brain.data_dir "$HOME/.local/share/velvet/data" --config ~/.config/velvet/velvet.toml
  velvet-brain service install --config ~/.config/velvet/velvet.toml
  velvet-brain setup-url --config ~/.config/velvet/velvet.toml

init writes the config, service install keeps the brain running across reboots, and
setup-url prints a private link for adding your provider keys from a phone or laptop.
Full guide: https://github.com/${repo.owner}/${repo.name}/blob/master/docs/AGENT-SETUP.md
NEXT
}

main "$@"
`;
}
