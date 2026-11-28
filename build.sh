#!/usr/bin/env bash
# Build hullr (CLI, TUI and GUI are one binary) into dist/<os>-<arch>-<profile>/.
#
#   ./build.sh [debug|release] [osx|linux] [--arch aarch64|x86_64] [--dry-run]
#
#   debug|release  build profile (default: release)
#   osx|linux      target system (default: this machine's)
#   --arch         target CPU (default: this machine's, but x86_64 for linux
#                  built from a Mac)
#   --dry-run      print the commands without running them
#
# This machine's own system and CPU use a plain cargo build. Other targets use
# cargo-zigbuild and zig, except the other Mac CPU, which plain cargo handles.
# osx also builds the VM (a static Linux guest binary via zig, kernel, initrd)
# and signs hullr. osx on Linux needs SDKROOT (a macOS SDK) and rcodesign.
set -euo pipefail

cd "$(dirname "$0")"

PROFILE=release
DRY=
# Oldest glibc that cross-built Linux binaries support.
GLIBC=2.28

# Print an error and exit.
die() { echo "build.sh: $*" >&2; exit 1; }

# Print a command, and run it unless this is a dry run.
run() {
    echo "+ $*"
    [ -n "$DRY" ] || "$@"
}

# Fail when a required command is missing.
need() { [ -n "$DRY" ] || command -v "$1" >/dev/null || die "$1 is required ($2)"; }

# Install a Rust target if rustup does not have it yet.
add_target() {
    need rustup "https://rustup.rs"
    [ -z "$DRY" ] && rustup target list --installed | grep -qx "$1" && return 0
    run rustup target add "$1"
}

# Build hullr with cargo-zigbuild: zig_build <triple> [glibc suffix]
zig_build() {
    need zig "brew install zig"
    need cargo-zigbuild "cargo install cargo-zigbuild --locked"
    if [ -z "$DRY" ]; then
        # 0.20 passes linker flags zig rejects on arm64; 0.24.1 is known to work.
        cargo-zigbuild --version | awk '{ split($2, v, "."); exit !(v[1] > 0 || v[2] >= 24) }' \
            || die "cargo-zigbuild 0.24 or newer is required (cargo install cargo-zigbuild --locked)"
    fi
    add_target "$1"
    run cargo zigbuild --locked "${CARGO_PROFILE[@]}" -p hullr-cli --target "$1${2:-}"
}

case "$(uname -s)" in
    Darwin) HOST_OS=osx ;;
    Linux) HOST_OS=linux ;;
    *) die "unsupported host $(uname -s)" ;;
esac
case "$(uname -m)" in
    arm64|aarch64) HOST_ARCH=aarch64 ;;
    x86_64|amd64) HOST_ARCH=x86_64 ;;
    *) die "unsupported host arch $(uname -m)" ;;
esac
OS=$HOST_OS
ARCH=

while [ $# -gt 0 ]; do
    case "$1" in
        debug|release) PROFILE=$1 ;;
        osx|linux) OS=$1 ;;
        --arch) [ $# -gt 1 ] || die "--arch needs a value"; ARCH=$2; shift ;;
        --dry-run) DRY=1 ;;
        -h|--help) sed -n '2,15p' "$0"; exit 0 ;;
        *) die "unknown argument $1 (see --help)" ;;
    esac
    shift
done
if [ -z "$ARCH" ]; then
    # Linux servers are mostly x86_64, so a cross build from a Mac targets that.
    if [ "$OS" = linux ] && [ "$HOST_OS" = osx ]; then ARCH=x86_64; else ARCH=$HOST_ARCH; fi
fi
case "$ARCH" in aarch64|x86_64) ;; *) die "--arch must be aarch64 or x86_64" ;; esac

# An explicit target dir keeps the output paths below valid.
export CARGO_TARGET_DIR="$PWD/target"
CARGO_PROFILE=(--profile dev)
[ "$PROFILE" = debug ] || CARGO_PROFILE=(--release)
DIST="dist/$OS-$ARCH-$PROFILE"

need cargo "https://rustup.rs"

if [ "$OS" = osx ]; then
    TRIPLE="$ARCH-apple-darwin"
else
    # glibc, not static musl: the GUI loads OpenGL and X11/Wayland at run time.
    TRIPLE="$ARCH-unknown-linux-gnu"
fi
OUT="target/$TRIPLE/$PROFILE"

echo "==> hullr ($TRIPLE, $PROFILE)"
if [ "$OS" = "$HOST_OS" ] && [ "$ARCH" = "$HOST_ARCH" ]; then
    # A preset target would move the output out of target/<profile>.
    unset CARGO_BUILD_TARGET
    run cargo build --locked "${CARGO_PROFILE[@]}" -p hullr-cli
    OUT="target/$PROFILE"
elif [ "$OS" = osx ] && [ "$HOST_OS" = osx ]; then
    # Apple's toolchain covers both Mac CPUs without zig.
    add_target "$TRIPLE"
    run cargo build --locked "${CARGO_PROFILE[@]}" -p hullr-cli --target "$TRIPLE"
elif [ "$OS" = osx ]; then
    [ -n "$DRY" ] || [ -d "${SDKROOT:-}" ] || die "set SDKROOT to a macOS SDK to build osx on Linux"
    need rcodesign "cargo install apple-codesign"
    zig_build "$TRIPLE"
else
    zig_build "$TRIPLE" ".$GLIBC"
fi

if [ "$OS" = osx ]; then
    # The VM runs Linux, so its guest is always a static Linux build.
    GUEST="$ARCH-unknown-linux-musl"
    VM_OUT="vm/out/$ARCH"
    echo "==> VM guest binary ($GUEST, $PROFILE)"
    # The initrd is unpacked into guest RAM, so debug info is left out.
    (
        export CARGO_PROFILE_DEV_STRIP=debuginfo CARGO_PROFILE_RELEASE_STRIP=debuginfo
        zig_build "$GUEST"
    )

    echo "==> VM kernel and initrd"
    run vm/build.sh --arch "$ARCH" --hullr "target/$GUEST/$PROFILE/hullr"
fi

echo "==> package"
run mkdir -p "$DIST/bin"
run install -m 0755 "$OUT/hullr" "$DIST/bin/hullr"
if [ "$OS" = osx ]; then
    # hullr looks for these at <exe dir>/../share/hullr/vm.
    run mkdir -p "$DIST/share/hullr/vm"
    run install -m 0644 "$VM_OUT/kernel" "$VM_OUT/initrd" "$VM_OUT/versions.txt" "$DIST/share/hullr/vm/"
    if [ "$HOST_OS" = osx ]; then
        run vm/sign.sh "$DIST/bin/hullr"
    else
        run rcodesign sign --entitlements-xml-path vm/hullr.entitlements "$DIST/bin/hullr"
    fi
fi
echo "==> built"
echo "$DIST/bin/hullr"
[ "$OS" != osx ] || echo "target/$GUEST/$PROFILE/hullr (VM guest, packed in the initrd)"
