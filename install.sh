#!/bin/sh
# Installs the latest agy-accounts release binary into ~/.local/bin (or $AGY_ACCOUNTS_INSTALL_DIR).
set -eu

repo="saumiktewari/antigravity-multi-account"
dir="${AGY_ACCOUNTS_INSTALL_DIR:-$HOME/.local/bin}"

case "$(uname -s)" in
  Darwin) os="apple-darwin" ;;
  Linux) os="unknown-linux-gnu" ;;
  *) echo "agy-accounts supports macOS and Linux only" >&2; exit 1 ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) arch="aarch64" ;;
  x86_64 | amd64) arch="x86_64" ;;
  *) echo "unsupported CPU: $(uname -m)" >&2; exit 1 ;;
esac

name="agy-accounts-$arch-$os"
url="https://github.com/$repo/releases/latest/download/$name.tar.gz"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading $name..."
curl -fsSL "$url" -o "$tmp/$name.tar.gz"
curl -fsSL "$url.sha256" -o "$tmp/$name.tar.gz.sha256"
(cd "$tmp" && shasum -a 256 -c "$name.tar.gz.sha256" >/dev/null 2>&1) || (cd "$tmp" && sha256sum -c "$name.tar.gz.sha256" >/dev/null) || {
  echo "checksum mismatch, aborting" >&2
  exit 1
}
tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
mkdir -p "$dir"
install -m 755 "$tmp/$name/agy-accounts" "$dir/agy-accounts"
echo "Installed $dir/agy-accounts"
case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "Add $dir to your PATH to run it." ;;
esac
