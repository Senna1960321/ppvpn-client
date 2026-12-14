#!/usr/bin/env bash
# Fetches the native app of release $1 (e.g. v0.6.4) for macOS or Windows
# into $2, checks it against the release's SHA256SUMS and unpacks
# it without running an installer: no service is installed. Writes
# `installer`, `root` (the unpacked app) and `exe` to $GITHUB_OUTPUT.
set -euo pipefail

tag=$1
dir=$(mkdir -p "$2" && cd "$2" && pwd)
version=${tag#v}

case "$(uname -s)" in
  Darwin) asset=PPVPN-$version-macos-arm64.pkg ;;
  MINGW* | MSYS*) asset=PPVPN-$version-windows-x64-setup.exe ;;
  *) echo "native.sh: unsupported desktop GUI platform $(uname -s)" >&2; exit 1 ;;
esac

gh release download "$tag" --repo "$GITHUB_REPOSITORY" -p "$asset" -p SHA256SUMS -D "$dir" --clobber
(cd "$dir" && grep " $asset\$" SHA256SUMS | { sha256sum -c - 2>/dev/null || shasum -a 256 -c -; })

case "$(uname -s)" in
  Darwin)
    pkgutil --expand-full "$dir/$asset" "$dir/expanded"
    app=$(find "$dir/expanded" -maxdepth 4 -name 'PPVPN.app' -type d | head -1)
    root=$app
    exe=$app/Contents/MacOS/PPVPN ;;
  *)
    7z x -y -o"$dir/unpacked" "$dir/$asset" >/dev/null
    exe=$(find "$dir/unpacked" -maxdepth 3 -iname ppvpn.exe | head -1)
    root=$(dirname "$exe") ;;
esac
test -x "$exe" || test -f "$exe"
{
  echo "installer=$dir/$asset"
  echo "root=$root"
  echo "exe=$exe"
} >> "${GITHUB_OUTPUT:-/dev/stdout}"
