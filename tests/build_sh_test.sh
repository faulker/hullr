#!/usr/bin/env bash
# Checks build.sh argument handling and its build plan. Compiles nothing.
set -euo pipefail
cd "$(dirname "$0")/.."

# Fail unless build.sh's dry run contains the text: has "<args>" "<text>"
has() {
    # shellcheck disable=SC2086
    out=$(./build.sh $1 --dry-run 2>&1) || { echo "FAIL: build.sh $1: $out"; exit 1; }
    case "$out" in *"$2"*) ;; *) echo "FAIL: build.sh $1: missing '$2'"; exit 1 ;; esac
}

# Fail unless build.sh rejects the arguments with the message.
rejects() {
    # shellcheck disable=SC2086
    if out=$(./build.sh $1 --dry-run 2>&1); then echo "FAIL: accepted $1"; exit 1; fi
    case "$out" in *"$2"*) ;; *) echo "FAIL: build.sh $1: $out"; exit 1 ;; esac
}

# Fail if build.sh's dry run contains the text: lacks "<args>" "<text>"
lacks() {
    # shellcheck disable=SC2086
    out=$(./build.sh $1 --dry-run 2>&1) || { echo "FAIL: build.sh $1: $out"; exit 1; }
    case "$out" in *"$2"*) echo "FAIL: build.sh $1: unexpected '$2'"; exit 1 ;; esac
}

case "$(uname -s)" in Darwin) host=osx; other=linux ;; *) host=linux; other=osx ;; esac
case "$(uname -m)" in arm64|aarch64) cpu=aarch64; other_cpu=x86_64 ;; *) cpu=x86_64; other_cpu=aarch64 ;; esac

for arch in aarch64 x86_64; do
    for profile in debug release; do
        has "$profile linux --arch $arch" "$profile/hullr dist/linux-$arch-$profile/bin/hullr"
        has "$profile osx --arch $arch" "vm/build.sh --arch $arch --hullr target/$arch-unknown-linux-musl/$profile/hullr"
        has "$profile osx --arch $arch" "install -m 0755"
    done
done

# This machine's own system is a plain cargo build.
has "" "+ cargo build --locked --release -p hullr-cli
"
has "" "0755 target/release/hullr dist/$host-$cpu-release/bin/hullr"
has "debug" "0755 target/debug/hullr dist/$host-$cpu-debug/bin/hullr"
has "$host --arch $cpu" "+ cargo build --locked --release -p hullr-cli
"
[ "$host" = osx ] || lacks "" "zigbuild"

# The output ends with the relative paths of the built binaries.
has "debug linux --arch $cpu" "==> built
dist/linux-$cpu-debug/bin/hullr"
lacks "linux" "VM guest"
has "osx --arch $cpu" "==> built
dist/osx-$cpu-release/bin/hullr
target/$cpu-unknown-linux-musl/release/hullr (VM guest"

# Other targets are special builds.
if [ "$host" = osx ]; then
    has "$other" "zigbuild --locked --release -p hullr-cli --target x86_64-unknown-linux-gnu.2.28"
    has "$other" "dist/linux-x86_64-release/bin/hullr"
    has "linux --arch aarch64" "--target aarch64-unknown-linux-gnu.2.28"
    lacks "$other" "cargo build"
    has "osx --arch $other_cpu" "cargo build --locked --release -p hullr-cli --target $other_cpu-apple-darwin"
    has "osx" "vm/sign.sh dist/osx-$cpu-release/bin/hullr"
else
    has "$other" "zigbuild --locked --release -p hullr-cli --target $cpu-apple-darwin"
    lacks "$other" "cargo build"
    has "linux --arch $other_cpu" "zigbuild --locked --release -p hullr-cli --target $other_cpu-unknown-linux-gnu.2.28"
    has "$other" "rcodesign sign --entitlements-xml-path vm/hullr.entitlements dist/osx-$cpu-release/bin/hullr"
fi

out=$(./build.sh linux --dry-run)
case "$out" in *vm/build.sh*) echo "FAIL: linux must not build the VM"; exit 1 ;; esac
has "linux" "--release"
has "debug linux" "--profile dev"
rejects "bogus" "unknown argument"
rejects "--arch riscv64" "--arch must be"

# The VM guest must use the daemon's real subcommand and load crc32c for ext4.
grep -q 'hullr daemon run --listen vsock:1024' vm/initramfs/inittab || { echo "FAIL: inittab daemon command"; exit 1; }
grep -q 'crc32c_generic ext4' vm/build.sh || { echo "FAIL: crc32c_generic must load before ext4"; exit 1; }
grep -q 'switch_root /newroot /init' vm/initramfs/init || { echo "FAIL: init must leave the initramfs so pivot_root works"; exit 1; }
echo "build.sh tests passed"
