# Development

Requirements, workspace layout, building, releases, and tests.

[Back to README](../README.md)

## Requirements

- **macOS:** nothing extra. Containers run in a bundled Linux VM that already includes `pasta`.
- **Linux:** [passt](https://passt.top) (provides `pasta`) for container internet access and published ports, e.g. `sudo apt install passt` or `sudo dnf install passt`. [slirp4netns](https://github.com/rootless-containers/slirp4netns) also works as a fallback. The `tun` kernel module must be loaded and `/dev/net/tun` readable and writable by the user running hullr (usually mode `0666`). Without these, containers still start but only reach each other, and hullr prints `warning: no usable pasta/slirp4netns`.

## Workspace layout

| Crate | What it does |
|---|---|
| `hullr-core` | Shared types and the `Api` trait every front end uses |
| `hullr-image` | Registry client (Docker Hub, GHCR, any v2 registry) and local image store |
| `hullr-runtime` | Linux runtime: namespaces, overlay, shim, networking, emulation |
| `hullr-build` | Dockerfile parser and builder with layer cache |
| `hullr-compose` | Compose file loading, interpolation and ordering |
| `hullr-engine` | Ties it all together behind `Api` |
| `hullr-api` | Daemon protocol (JSON lines over unix socket or vsock), client, and the Docker Engine API on the same socket |
| `hullr-vm` | macOS VM host and the in-VM guest agent |
| `hullr-tui` | ratatui dashboard (dark shadcn/ui palette, needs a 256-color terminal) |
| `hullr-gui` | egui desktop app (shadcn/ui-styled theme, bundled Geist font under the OFL) |
| `hullr-update` | Self-update from GitHub releases (used by the CLI, TUI and GUI) |
| `hullr-cli` | The `hullr` binary |

`vm/` holds the scripts that build the macOS guest kernel and initramfs.

## Building

```sh
./build.sh [debug|release] [osx|linux] [--arch aarch64|x86_64] [--dry-run]
```

The defaults are release and the current machine, which is a plain `cargo build`. Building for the other system is a special cross build. Output goes to `dist/<os>-<arch>-<profile>/`, and the script ends by printing the relative path of each binary.

- **osx** builds and signs `hullr`, plus the Linux guest binary, kernel and initrd for the VM. hullr finds the VM files in this order: `~/.hullr/vm/{kernel,initrd}` (dev override), `../share/hullr/vm` next to the real binary (symlinks are followed), then `~/.hullr/vm/boot/<version>/`. If none exist, the first VM start downloads that version's kernel and initrd (about 60 MB, checksum verified) from the GitHub release into the last folder, so the `hullr` binary can live anywhere on its own. `hullr vm install [--force]` does the same up front, and `hullr daemon install` runs it before setting up launchd. A running VM keeps its old engine until restarted; `hullr vm restart` reloads it (running containers stop, ones with a restart policy come back). `hullr version` shows the client and engine versions, the hullr binary path, and on macOS the VM's host binary plus which kernel and initrd it boots and where they came from.
- **linux** builds just `hullr`, since containers run natively. From a Mac it defaults to x86_64 (use `--arch aarch64` for ARM servers). The CLI, TUI and GUI are all in that one binary.

Needs [rustup](https://rustup.rs). Cross builds, and the Linux VM guest in osx builds, also need [zig](https://ziglang.org) and [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) 0.24 or newer; the VM also needs `python3`. Missing Rust targets are added through rustup, and VM packages are downloaded from Alpine. Building osx on Linux also needs `SDKROOT` pointing at a macOS SDK, plus `rcodesign` (`cargo install apple-codesign`) for signing.

### Releases

`.github/workflows/release.yml` builds macOS ARM64, Linux x86_64 and Linux ARM64 with `build.sh`, runs the unit tests, and publishes `hullr-<tag>-<target>.tar.gz` archives plus `checksums-sha256.txt` to a GitHub Release. Trigger it by pushing a `v*` tag, or run it manually with a patch/minor/major bump (it then commits the new version and pushes the tag once every build succeeds; set `RELEASE_PAT` if the branch is protected). macOS builds are ad-hoc signed unless the `APPLE_CERTIFICATE_P12`, `APPLE_CERTIFICATE_PASSWORD` and `APPLE_SIGNING_IDENTITY` secrets are set; add `APPLE_NOTARY_KEY`, `APPLE_NOTARY_KEY_ID` and `APPLE_NOTARY_ISSUER_ID` to notarize.

## Development

```sh
cargo test --workspace
tests/build_sh_test.sh                     # build script checks, compiles nothing
cargo test -p hullr-image -- --ignored     # network tests (real registry pulls)
cargo test --test load_files               # docker-compose.yml and Dockerfile loading (also part of --workspace)

# Build and run tests/fixtures/app on a live engine. On macOS, run ./build.sh first.
HULLR_BIN=dist/osx-aarch64-debug/bin/hullr cargo test -p hullr-cli --test e2e_files -- --ignored
```

