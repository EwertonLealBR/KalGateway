#!/usr/bin/env bash
# Package a native build. Run from the repository root on the target platform.
set -euo pipefail
binary=${1:-target/release/kalgateway}
version=$("$binary" --version | awk '{print $2}')
platform=${2:-$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)}
case "$platform" in
  linux-x86_64|linux-aarch64|darwin-arm64) ;;
  *) echo "Unsupported platform $platform" >&2; exit 1 ;;
esac
[[ -z ${GITHUB_REF_NAME:-} || $GITHUB_REF_NAME == "v$version" ]] || exit 1
name=kalgateway-v$version-$platform
out=target/packages
mkdir -p "$out/$name"
cp "$binary" "$out/$name/kalgateway"
cp LICENSE docs/binaries.md "$out/$name/"
sed 's/0\.0\.0\.0:8000/127.0.0.1:8000/' kalgateway.yaml > "$out/$name/kalgateway.yaml"
(
  cd "$out"
  COPYFILE_DISABLE=1 tar -czf "$name.tar.gz" "$name"
  if command -v sha256sum >/dev/null; then
    sha256sum "$name.tar.gz" > "$name.tar.gz.sha256"
  else
    shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256"
  fi
)
