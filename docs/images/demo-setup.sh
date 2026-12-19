# Source from the project root after: cargo build
# Only runs --help, so it never starts a container or touches ~/.hullr.
ROOT="$(pwd)"
hullr() { "$ROOT/target/debug/hullr" "$@"; }
