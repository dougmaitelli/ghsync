#!/usr/bin/env bash
set -euo pipefail

fail() { printf 'ghsync installer: %s\n' "$*" >&2; exit 1; }

main() {
  local releases=https://github.com/dougmaitelli/ghsync/releases
  local os arch target version latest asset dest
  os=$(uname -s)
  arch=$(uname -m)
  case "$arch" in
    arm64|aarch64) arch=aarch64 ;;
    x86_64|amd64) arch=x86_64 ;;
    *) fail "unsupported architecture: $arch" ;;
  esac
  case "$os" in
    Darwin) target="$arch-darwin" ;;
    Linux)  target="$arch-linux" ;;
    *) fail "unsupported OS: $os; see $releases for manual downloads" ;;
  esac

  version=${VERSION:-}
  if [[ -z $version ]]; then
    latest=$(curl --proto '=https' -fsSI -o /dev/null -w '%{redirect_url}' "$releases/latest")
    [[ $latest == "$releases/tag/"* ]] || fail 'no latest stable release; specify VERSION to install a published tag'
    version=${latest##*/}
  fi
  [[ $version =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || fail "invalid release tag: $version"
  asset="ghsync-$target"
  dest=${INSTALL_DIR:-$HOME/.local/bin}
  payload=$(mktemp)
  trap 'rm -f -- "$payload"' EXIT
  printf 'Downloading %s...\n' "$asset"
  curl --proto '=https' --proto-redir '=https' -fsSL "$releases/download/$version/$asset" -o "$payload"
  mkdir -p "$dest"
  install -m 755 "$payload" "$dest/ghsync"
  printf 'Installed ghsync %s to %s/ghsync\n' "$version" "$dest"
  case ":$PATH:" in *":$dest:"*) ;; *) printf 'Add %s to PATH to run ghsync.\n' "$dest" ;; esac
}

main "$@"
