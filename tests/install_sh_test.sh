#!/usr/bin/env bash
# Checks install.sh against a fake local release (file:// URLs). No network.
set -euo pipefail
cd "$(dirname "$0")/.."

case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) target=aarch64-apple-darwin ;;
    Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
    Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-gnu ;;
    *) echo "skip: no release target for this machine"; exit 0 ;;
esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tag=v9.9.9
name="hullr-$tag-$target"

# Build a release folder shaped like GitHub's download URLs.
mkdir -p "$work/pkg/$name/bin" "$work/pkg/$name/share/hullr/vm" "$work/releases/download/$tag"
printf '#!/bin/sh\necho fake\n' > "$work/pkg/$name/bin/hullr"
echo kernel > "$work/pkg/$name/share/hullr/vm/kernel"
tar -czf "$work/releases/download/$tag/$name.tar.gz" -C "$work/pkg" "$name"
(cd "$work/releases/download/$tag" && shasum -a 256 "$name.tar.gz" > checksums-sha256.txt)

run() { HULLR_RELEASES_URL="file://$work/releases" HULLR_VERSION=$tag HULLR_PREFIX="$work/prefix" sh ./install.sh; }

out=$(run 2>&1) || { echo "FAIL: install: $out"; exit 1; }
[ -x "$work/prefix/bin/hullr" ] || { echo "FAIL: binary not installed"; exit 1; }
[ "$(cat "$work/prefix/share/hullr/vm/kernel")" = kernel ] || { echo "FAIL: VM files not installed"; exit 1; }
[ ! -e "$work/prefix/bin/.hullr.new" ] || { echo "FAIL: temp file left behind"; exit 1; }

# A bad checksum installs nothing.
rm -rf "$work/prefix"
echo "0000  $name.tar.gz" > "$work/releases/download/$tag/checksums-sha256.txt"
if out=$(run 2>&1); then echo "FAIL: accepted a bad checksum"; exit 1; fi
case "$out" in *"checksum mismatch"*) ;; *) echo "FAIL: $out"; exit 1 ;; esac
[ ! -e "$work/prefix/bin/hullr" ] || { echo "FAIL: installed despite bad checksum"; exit 1; }

echo "install.sh tests passed"
