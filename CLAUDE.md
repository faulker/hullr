# CLAUDE.md (hullr)

Lean Docker replacement in Rust for macOS and Linux. Cargo workspace under `crates/`.

## Commands
- `./build.sh [debug|release] [osx|linux]` builds everything into `dist/` (test: `tests/build_sh_test.sh`)
- `install.sh` is the README's one-line installer (test: `tests/install_sh_test.sh`, no network)
- `cargo test --workspace` (unit tests; no root or network needed)
- `cargo test -p hullr-cli --test e2e_files -- --ignored` (live engine; set `HULLR_BIN` to a signed build on macOS). Compose/Dockerfile fixtures live in `tests/fixtures`, used by each `load_files` test
- `cargo test -p hullr-image -- --ignored` (real registry pulls); `cargo test -p hullr-update -- --ignored` installs the latest GitHub release into a temp dir
- `cargo test -p hullr-runtime -- --ignored --test-threads=1` (needs Linux, namespaces, network)
- `cargo build --release -p hullr-cli` builds the `hullr` binary
- `vm/build.sh` builds the macOS guest kernel + initramfs; `vm/sign.sh` adds the virtualization entitlement

## Architecture rules
- Front ends (CLI, TUI, GUI) only talk to `hullr_core::Api`. Never reach into the engine from them.
- `Api` has two impls: `hullr_engine::Engine` (in-process) and `hullr_api::Client` (socket). Any new operation needs: core trait method, engine impl, server dispatch arm, client method.
- The socket also serves the Docker Engine API (`hullr-api/src/docker/`, first byte not `{` means HTTP). It only translates onto `Api`. Details: `docs/docker-compat.md`.
- No in-memory state that matters: container records, runtime state (owned by each shim), events and images are all files under the data root, written atomically, so several hullr processes can share it.
- `hullr_runtime::hidden_entry()` must run first in `main` (re-exec helpers: `__shim`, `__init`, `__exec`, `__sandbox`). The CLI also dispatches `__vm` and `__guest-agent` to `hullr-vm`.
- macOS never runs the engine locally; it always goes through the VM's socket.
- Name resolution: each sandbox holder runs an embedded DNS server fed by engine-written files. Details: `docs/networking.md`.
- Self-update (`hullr-update`) is host-local and the one thing front ends call outside `Api`. Its archive names must match `.github/workflows/release.yml`.
- Keep it lean: no heavy runtime deps (no youki, no oci-client). Prefer small hand-written modules.
- UI follows shadcn/ui (neutral). Colors live only in each front end's `theme.rs`; build views from `widgets.rs` (button variants, card, table, dialog) rather than raw styles.
