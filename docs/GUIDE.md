# User guide

The TUI, how it works, the optional daemon, and updating.

[Back to README](../README.md)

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
- **Compose:** each service gets its own network namespace with a link onto each network it joins (the project's `default` bridge unless it lists `networks:`), so services can use the same internal port. Every network has its own subnet (`10.89.0.0/16`, `10.90.0.0/16`, ...). Names (service, container name and `aliases:`) resolve through each network's embedded DNS server at its gateway (`10.<n>.0.1`), which picks up containers as they come and go, so `db:5432` works from `web` (but `localhost` reaches only the service itself). Networks marked `external: true` are shared across projects: two compose files that both declare `shared_net: {external: true, name: shared-net}` reach each other's services on it. hullr creates an external network on first use and `down` never removes it. `hullr network ls` lists every network with its subnet, gateway, DNS state and container count, `hullr network leases <name>` and `hullr network dns <name>` show its addresses and DNS records, and `hullr network create/rm/connect/disconnect/defaults` configure networks (see [docs/networking.md](networking.md)). `network_mode: service:X` shares X's namespace, like Docker. Outbound traffic and published ports go through each container's own pasta/slirp4netns.
- **Dockerfiles:** heredocs, `ONBUILD`, `COPY --exclude/--parents/--chmod/--link`, `ADD` from URLs, git and tar archives (gzip, bzip2, xz, zstd) with `--checksum`, `--unpack` and `--keep-git-dir`, and `RUN --mount=type=cache|bind|tmpfs|secret|ssh`, `--network` and `--security=insecure` (with `build --allow security.insecure`). Pass inputs with `build --secret id=x,src=file` and `build --ssh default`.
- **Compose files:** `extends`, `include`, `!reset` / `!override`, profiles, build secrets and ssh, `dockerfile_inline`. `security_opt` supports `no-new-privileges` and `systempaths=unconfined`; hullr applies no seccomp, AppArmor or SELinux policy, so `*=unconfined` and `label=disable` are no-ops and custom profiles are ignored with a warning. Runtime `secrets` and `configs` on services are not supported.
- **Healthchecks:** from the image, compose or `run --health-*`; unset fields inherit from the image. Durations round up to whole seconds.
- **Newer images:** `pull_policy: always` on a service makes every `compose up` check the registry and pull a newer image if there is one; the container is then recreated, as it is whenever its image changes. `compose up --pull always|missing|never` overrides it for one run, and `missing` (only pull what is not on disk) is the default. For build services, `always`, `build.pull: true` and `compose build --pull` re-fetch the `FROM` images when they build, and `pull_policy: build` rebuilds on every `up`. Docker's `daily`, `weekly` and `every_<duration>` are read as `always`, with a warning. A digest-pinned image (`name@sha256:...`) is never re-pulled.

## Daemon (optional)

```sh
hullr daemon start              # background, until reboot
hullr daemon install            # systemd user service (Linux) or launchd agent (macOS)
hullr daemon print              # show the unit/plist install would write
hullr daemon status | stop | uninstall
```

On Linux, `sudo hullr daemon install --system` runs it as root (data in `/var/lib/hullr`, socket and pid file in `/run/hullr`, or `/var/run/hullr` without `/run`). Add `--run-as <USER>` (implies `--system`) to run it rootless as that user instead, with their own `~/.hullr`; the install prints the socket path for other accounts to pass via `--socket`. `--group <GROUP>` (implies `--system`) makes that group own the API socket (mode `0660`), so its members can use the daemon without sudo, like the `docker` group; e.g. `sudo groupadd hullr && sudo usermod -aG hullr $USER && sudo hullr daemon install --system --group hullr`. Members are root-equivalent on the host. `--name` sets the unit name (default `hullr`), so you can install one per user. `--force` replaces an existing unit and restarts the service. Logs: `journalctl -u hullr -f` (add `--user` for a user service). Uninstall with the same `--system`/`--name` you installed with.

The socket also speaks the Docker Engine API, so Docker tools work with `DOCKER_HOST=unix://$HOME/.hullr/hullr.sock`. See [docs/docker-compat.md](docker-compat.md) for what is supported.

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

## Data

Everything lives under `$HULLR_HOME` (default `~/.hullr`, or `/var/lib/hullr` as root).

## Overview and commands

A lean, friendly container tool for macOS and Linux. It pulls images from Docker Hub, GHCR or any OCI registry, builds Dockerfiles, runs compose files, and runs foreign CPU architectures under emulation. You get a CLI, a terminal dashboard (`hullr tui`) and a desktop app (`hullr gui`), all talking to the same engine.

It works with or without a daemon. Every container is owned by a small shim process, so containers keep running after the command that started them exits. The daemon is optional and adds a shared API socket, healthchecks and restart-at-boot.


Commands and flags mirror Docker's (`run -d -it --rm -p -v -e --name --platform --restart`, `ps -a`, `logs -f`, `exec -it`, `build -t -f --build-arg --target`, `compose up/down/ps/logs/build/pull/run/config`, `compose up -d --build --force-recreate --no-deps --pull`, `compose build --pull`, `compose pull --ignore-buildable`, `compose run --rm -T -e --no-deps --service-ports --pull`, `compose config --format -q --services --volumes -o`), so existing habits carry over. Listings take `--filter` and `--format` (Go templates), `inspect` prints Docker-shaped JSON, and the `container`, `image`, `volume`, `builder` and `system` groups work too. What is still missing compared to Docker, and why, is listed in `crates/hullr-cli/tests/docker-cli-missing.txt`; a test keeps that list accurate.
