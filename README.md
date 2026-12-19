<div align="center">

# hullr

**A lean, Docker-style container tool for macOS and Linux, with a CLI, a terminal dashboard, and a desktop app.**

[![Release](https://img.shields.io/github/v/release/faulker/hullr?style=flat-square)](https://github.com/faulker/hullr/releases)
![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey?style=flat-square)
![Built with](https://img.shields.io/badge/built%20with-Rust-orange?style=flat-square)
![License](https://img.shields.io/badge/license-MIT-blue?style=flat-square)

<!-- SCREENSHOT NEEDED: `hullr tui` dashboard on the Containers tab with a few running containers and the Logs pane open -->

</div>

## What it does

hullr pulls images from Docker Hub, GHCR, or any OCI registry. It builds Dockerfiles, runs compose files, and can run other CPU architectures under emulation. The commands look like Docker's, so your habits carry over.

## Why use it

- ⌨️ **Docker-like CLI.** `run`, `ps`, `logs`, `build`, and `compose up` work the way you expect.
- 🖥️ **Three front ends.** A CLI, a terminal dashboard (`hullr tui`), and a desktop app (`hullr gui`).
- 🪶 **No daemon needed.** Containers keep running after the command exits. A daemon is optional.
- 🔄 **Runs anywhere.** Native on Linux, and in a small bundled VM on macOS.
- 🧩 **Docker tools work too.** The optional daemon speaks the Docker Engine API.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/faulker/hullr/main/install.sh | sh
```

This installs to `~/.local/bin/hullr` after checking the release checksum. Update later with `hullr update`.

<details>
<summary>Other install options</summary>

- Set `HULLR_PREFIX` to install elsewhere, for example `curl -fsSL ... | sudo HULLR_PREFIX=/usr/local sh`.
- Set `HULLR_VERSION=v0.0.8` to pick a release.
- Or download an archive from the [releases page](https://github.com/faulker/hullr/releases).
- **macOS:** nothing extra needed.
- **Linux:** install [passt](https://passt.top) (for example `sudo apt install passt`) so containers can reach the internet. See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) for the full requirements.

</details>

## Quick start

```bash
hullr run --rm -it alpine sh
hullr run -d -p 8080:80 --name web nginx
hullr ps
hullr logs -f web
hullr compose up -d        # in a folder with compose.yaml
hullr tui
```

<img src="docs/images/demo.gif" alt="hullr demo" width="720">

More: [User guide](docs/GUIDE.md) · [Docker compatibility](docs/docker-compat.md) · [Networking](docs/networking.md)

## Development

```bash
./build.sh               # release build for this machine, output in dist/
cargo test --workspace
```

See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) for requirements, releases, and project layout.

---

<div align="center">
<sub>MIT License · Made by <a href="https://github.com/faulker">Winter Faulk</a> · <a href="https://github.com/faulker?tab=repositories">More projects</a></sub>
</div>
