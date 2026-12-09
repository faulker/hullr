#!/bin/sh
# Install the latest hullr release from GitHub.
#
#   curl -fsSL https://raw.githubusercontent.com/faulker/hullr/main/install.sh | sh
#
# Puts the binary in $HULLR_PREFIX/bin (default ~/.local) and, on macOS, the
# VM kernel and initrd in $HULLR_PREFIX/share/hullr/vm. The archive is checked
# against the release's checksums-sha256.txt before anything is installed.
#
# Environment:
#   HULLR_PREFIX        install prefix (default ~/.local; use sudo for /usr/local)
#   HULLR_VERSION       tag to install, e.g. v0.0.6 (default: latest release)
#   HULLR_RELEASES_URL  releases base URL (default https://github.com/faulker/hullr/releases)
set -eu

prefix="${HULLR_PREFIX:-$HOME/.local}"
base="${HULLR_RELEASES_URL:-https://github.com/faulker/hullr/releases}"

die() { echo "hullr install: $*" >&2; exit 1; }

# The release target triple for this machine (matches .github/workflows/release.yml).
case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) target=aarch64-apple-darwin ;;
    Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
    Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-gnu ;;
    *) die "no prebuilt hullr for $(uname -s) $(uname -m); build from source" ;;
esac

command -v curl >/dev/null || die "curl is required"
command -v tar >/dev/null || die "tar is required"

# GitHub redirects /releases/latest to /releases/tag/<tag>.
tag="${HULLR_VERSION:-}"
if [ -z "$tag" ]; then
    url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$base/latest") || die "cannot reach $base"
    tag="${url##*/}"
    case "$tag" in v*) ;; *) die "no published release found at $base" ;; esac
fi

name="hullr-$tag-$target"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "Downloading $name.tar.gz"
curl -fsSL -o "$tmp/$name.tar.gz" "$base/download/$tag/$name.tar.gz" || die "cannot download $name.tar.gz"
curl -fsSL -o "$tmp/sums.txt" "$base/download/$tag/checksums-sha256.txt" || die "cannot download checksums"

want=$(awk -v f="$name.tar.gz" '{ n = $2; sub(/^\*/, "", n); if (n == f) print $1 }' "$tmp/sums.txt")
[ -n "$want" ] || die "checksums-sha256.txt does not list $name.tar.gz"
if command -v sha256sum >/dev/null; then
    got=$(sha256sum "$tmp/$name.tar.gz" | awk '{print $1}')
else
    got=$(shasum -a 256 "$tmp/$name.tar.gz" | awk '{print $1}')
fi
[ "$got" = "$want" ] || die "checksum mismatch for $name.tar.gz; nothing was installed"

tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
[ -f "$tmp/$name/bin/hullr" ] || die "the archive has no bin/hullr"

mkdir -p "$prefix/bin" || die "cannot create $prefix/bin (try sudo, or set HULLR_PREFIX)"
if [ -d "$tmp/$name/share/hullr" ]; then
    mkdir -p "$prefix/share"
    rm -rf "$prefix/share/hullr"
    cp -R "$tmp/$name/share/hullr" "$prefix/share/hullr"
fi
# Copy then rename so a running hullr is never overwritten in place.
cp "$tmp/$name/bin/hullr" "$prefix/bin/.hullr.new"
chmod 755 "$prefix/bin/.hullr.new"
mv -f "$prefix/bin/.hullr.new" "$prefix/bin/hullr"

echo "Installed hullr $tag to $prefix/bin/hullr"
case ":$PATH:" in
    *":$prefix/bin:"*) ;;
    *) echo "Add $prefix/bin to your PATH, e.g. export PATH=\"$prefix/bin:\$PATH\"" ;;
esac
