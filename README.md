# hullr

A lean, friendly container tool for macOS and Linux. It pulls images from Docker Hub, GHCR or any OCI registry, builds Dockerfiles, runs compose files, and runs foreign CPU architectures under emulation. You get a CLI, a terminal dashboard (`hullr tui`) and a desktop app (`hullr gui`), all talking to the same engine.

It works with or without a daemon. Every container is owned by a small shim process, so containers keep running after the command that started them exits. The daemon is optional and adds a shared API socket, healthchecks and restart-at-boot.

## Requirements

- **macOS:** nothing extra. Containers run in a bundled Linux VM that already includes `pasta`.
- **Linux:** [passt](https://passt.top) (provides `pasta`) for container internet access and published ports, e.g. `sudo apt install passt` or `sudo dnf install passt`. [slirp4netns](https://github.com/rootless-containers/slirp4netns) also works as a fallback. The `tun` kernel module must be loaded and `/dev/net/tun` readable and writable by the user running hullr (usually mode `0666`). Without these, containers still start but only reach each other, and hullr prints `warning: no usable pasta/slirp4netns`.

## Install

Grab the latest release from [GitHub](https://github.com/faulker/hullr/releases) and install it:

```sh
curl -fsSL https://raw.githubusercontent.com/faulker/hullr/main/install.sh | sh
```

It installs to `~/.local/bin/hullr` (plus the macOS VM files in `~/.local/share/hullr/vm`) after checking the release checksum. Set `HULLR_PREFIX` to install elsewhere (for example `curl -fsSL ... | sudo HULLR_PREFIX=/usr/local sh`) or `HULLR_VERSION=v0.0.6` to pick a release. Later updates use `hullr update`.

## Quick start

```sh
./build.sh                       # release build for this machine
export PATH="$PWD/dist/<os>-<arch>-release/bin:$PATH"
hullr run --rm -it alpine sh
hullr run -d -p 8080:80 --name web nginx
hullr ps
hullr logs -f web
hullr compose up -d        # in a folder with compose.yaml
hullr tui
```

Commands and flags mirror Docker's (`run -d -it --rm -p -v -e --name --platform --restart`, `ps -a`, `logs -f`, `exec -it`, `build -t -f --build-arg --target`, `compose up/down/ps/logs/build/pull/run/config`, `compose up -d --build --force-recreate --no-deps`, `compose pull --ignore-buildable`, `compose run --rm -T -e --no-deps --service-ports`, `compose config --format -q --services --volumes -o`), so existing habits carry over. Listings take `--filter` and `--format` (Go templates), `inspect` prints Docker-shaped JSON, and the `container`, `image`, `volume`, `builder` and `system` groups work too. What is still missing compared to Docker, and why, is listed in `crates/hullr-cli/tests/docker-cli-missing.txt`; a test keeps that list accurate.

### The TUI

`hullr tui` is a lazydocker-style dashboard. On the Containers tab the right pane has its own tabs: **Logs**, **Stats**, **Config** (full container config, limits, security, mounts, labels), **Env**, **Network** (mode, networks with IP and subnet, published ports with their URLs) and **Top** (`ps` inside the container, refreshed every 2s).

| Key | Does |
| --- | --- |
| `[` / `]` | previous / next detail tab |
| `PgUp` / `PgDn`, `ctrl-u` / `ctrl-d`, mouse wheel | scroll the detail pane (the last 1000 log lines are loaded) |
| `l`, `Enter` | fullscreen detail; there `j`/`k` scroll, `g`/`G` jump, `/` searches logs, `n`/`N` step through matches |
| `w` / `t` | wrap long log lines / show timestamps |
| `<` / `>` | pan long log lines left / right (also Left / Right fullscreen, shift+wheel) |
| `e` | shell into the container (bash if the image has it, else `/bin/sh`) |
| `o` | open the first published port at `http://localhost:<port>` |
| `m` | mouse capture on/off (turn it off to select text with the mouse) |
| `?` | every key binding |

## How it works

```
hullr CLI ─┐
hullr TUI ─┼─> Api trait ─┬─> in-process engine (Linux, no daemon)
hullr GUI ─┘              └─> unix socket ─> hullr daemon ─> engine
```

- **Linux:** containers run natively with namespaces, overlayfs and a per-container shim. Rootless by default. Private networking and port publishing use `pasta` (or `slirp4netns`) when installed.
- **macOS:** a tiny Linux VM runs on Apple's Virtualization.framework, started on demand. Your home folder is shared into it at the same path, so bind mounts and build contexts just work. Published ports are forwarded to the Mac.
- **Emulation:** `--platform linux/arm64` (or amd64) selects the right image variant. On Linux, foreign binaries run through qemu-user via binfmt (`sudo hullr system emulation enable`). On Apple Silicon, amd64 uses Rosetta inside the VM. Without `--platform`, an image published for only one other architecture (say an amd64-only image on Apple Silicon) is still pulled and runs emulated, as with Docker.
- **Compose:** each service gets its own network namespace with a link onto each network it joins (the project's `default` bridge unless it lists `networks:`), so services can use the same internal port. Every network has its own subnet (`10.89.0.0/16`, `10.90.0.0/16`, ...). Names (service, container name and `aliases:`) resolve through each network's embedded DNS server at its gateway (`10.<n>.0.1`), which picks up containers as they come and go, so `db:5432` works from `web` (but `localhost` reaches only the service itself). Networks marked `external: true` are shared across projects: two compose files that both declare `shared_net: {external: true, name: shared-net}` reach each other's services on it. hullr creates an external network on first use and `down` never removes it. `hullr network ls` lists every network with its subnet, gateway, DNS state and container count, `hullr network leases <name>` and `hullr network dns <name>` show its addresses and DNS records, and `hullr network create/rm/connect/disconnect/defaults` configure networks (see [docs/networking.md](docs/networking.md)). `network_mode: service:X` shares X's namespace, like Docker. Outbound traffic and published ports go through each container's own pasta/slirp4netns.
- **Dockerfiles:** heredocs, `ONBUILD`, `COPY --exclude/--parents/--chmod/--link`, `ADD` from URLs, git and tar archives (gzip, bzip2, xz, zstd) with `--checksum`, `--unpack` and `--keep-git-dir`, and `RUN --mount=type=cache|bind|tmpfs|secret|ssh`, `--network` and `--security=insecure` (with `build --allow security.insecure`). Pass inputs with `build --secret id=x,src=file` and `build --ssh default`.
- **Compose files:** `extends`, `include`, `!reset` / `!override`, profiles, build secrets and ssh, `dockerfile_inline`. `security_opt` supports `no-new-privileges` and `systempaths=unconfined`; hullr applies no seccomp, AppArmor or SELinux policy, so `*=unconfined` and `label=disable` are no-ops and custom profiles are ignored with a warning. Runtime `secrets` and `configs` on services are not supported.
- **Healthchecks:** from the image, compose or `run --health-*`; unset fields inherit from the image. Durations round up to whole seconds.

## Daemon (optional)

```sh
hullr daemon start              # background, until reboot
hullr daemon install            # systemd user service (Linux) or launchd agent (macOS)
hullr daemon print              # show the unit/plist install would write
hullr daemon status | stop | uninstall
```

On Linux, `sudo hullr daemon install --system` runs it as root (data in `/var/lib/hullr`, socket and pid file in `/run/hullr`, or `/var/run/hullr` without `/run`). Add `--run-as <USER>` (implies `--system`) to run it rootless as that user instead, with their own `~/.hullr`; the install prints the socket path for other accounts to pass via `--socket`. `--group <GROUP>` (implies `--system`) makes that group own the API socket (mode `0660`), so its members can use the daemon without sudo, like the `docker` group; e.g. `sudo groupadd hullr && sudo usermod -aG hullr $USER && sudo hullr daemon install --system --group hullr`. Members are root-equivalent on the host. `--name` sets the unit name (default `hullr`), so you can install one per user. `--force` replaces an existing unit and restarts the service. Logs: `journalctl -u hullr -f` (add `--user` for a user service). Uninstall with the same `--system`/`--name` you installed with.

The socket also speaks the Docker Engine API, so Docker tools work with `DOCKER_HOST=unix://$HOME/.hullr/hullr.sock`. See [docs/docker-compat.md](docs/docker-compat.md) for what is supported.

## Updating

```sh
hullr update            # check GitHub, ask, then install
hullr update --check    # only say whether a newer release is out
hullr update --yes      # install without asking (scripts)
```

Releases come from [github.com/faulker/hullr](https://github.com/faulker/hullr/releases). The archive for your platform is checked against the release's `checksums-sha256.txt`, then the `hullr` binary (and on macOS the VM kernel and initrd in `../share/hullr/vm`) is replaced in place. If hullr lives somewhere you can't write, run it with `sudo`.

Running services are handled for you. Before asking, `hullr update` says what it will restart, then stops it, installs, and starts it again (even if the install failed, so you're never left without it):

- **Linux:** a daemon from `hullr daemon start`, or a systemd unit from `hullr daemon install` that runs this binary. Containers keep running. A system unit needs `sudo hullr update`.
- **macOS:** the VM (through its launchd agent if installed). Stopping it stops the containers inside, so the running ones are listed first; ones with a restart policy start again with the VM.

The TUI and GUI check once when you open the System tab. In the TUI press `u` there to install (or check again); the GUI has an **Update** button in the Updates card. Both run `hullr update --yes` and show its output, and reconnect once the service is back. They pass on `HULLR_SOCKET` but not a `--socket` flag. Reopen them afterwards to use the new version yourself.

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

- **osx** builds and signs `hullr`, plus the Linux guest binary, kernel and initrd for the VM. hullr finds the VM files in this order: `~/.hullr/vm/{kernel,initrd}` (dev override), `../share/hullr/vm` next to the real binary (symlinks are followed), then `~/.hullr/vm/boot/<version>/`. If none exist, the first VM start downloads that version's kernel and initrd (about 60 MB, checksum verified) from the GitHub release into the last folder, so the `hullr` binary can live anywhere on its own. `hullr vm install [--force]` does the same up front, and `hullr daemon install` runs it before setting up launchd.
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

## Data

Everything lives under `$HULLR_HOME` (default `~/.hullr`, or `/var/lib/hullr` as root).
