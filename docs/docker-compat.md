# Docker API compatibility

The daemon socket (`~/.hullr/hullr.sock`, or `/run/hullr/hullr.sock` for a root daemon) also speaks the Docker Engine API, so tools built for `docker.sock` can use hullr. The server looks at the first byte of each connection: `{` is hullr's own JSON-lines protocol, anything else is HTTP. On macOS the VM bridge forwards raw bytes, so the same socket works there too.

Code: `crates/hullr-api/src/docker/` (`http.rs` wire format, `mux.rs` stream framing, `convert.rs` JSON mapping, `mod.rs` routes). Every route translates onto `hullr_core::Api`.

## Using it

```sh
export DOCKER_HOST=unix://$HOME/.hullr/hullr.sock
docker ps
curl --unix-socket ~/.hullr/hullr.sock http://d/_ping
```

Or point a tool's "Docker socket" setting at the same path. `docker context create hullr --docker host=unix://$HOME/.hullr/hullr.sock` makes it switchable.

hullr reports API version 1.43 (minimum 1.24). Versioned paths like `/v1.41/...` are accepted.

## Supported endpoints

| Area | Endpoints |
|---|---|
| System | `GET/HEAD /_ping`, `GET /version`, `GET /info`, `GET /events`, `GET /system/df`, `POST /auth` |
| Containers | `GET /containers/json`, `POST /containers/create`, `GET /containers/{id}/json`, `POST /containers/{id}/start\|stop\|restart\|kill\|rename\|wait\|attach\|resize`, `GET /containers/{id}/logs\|stats`, `DELETE /containers/{id}`, `POST /containers/prune` |
| Exec | `POST /containers/{id}/exec`, `POST /exec/{id}/start\|resize`, `GET /exec/{id}/json` |
| Images | `GET /images/json`, `GET /images/{name}/json\|history`, `POST /images/create` (pull), `POST /images/{name}/tag\|push`, `DELETE /images/{name}`, `GET /images/search`, `POST /images/prune` |
| Volumes | `GET /volumes`, `POST /volumes/create`, `GET /volumes/{name}`, `DELETE /volumes/{name}`, `POST /volumes/prune` |
| Networks | `GET /networks`, `GET /networks/{bridge\|host\|none}` (read only) |
| Build | `POST /build` (tar or gzipped tar context; `t`, `dockerfile`, `buildargs`, `labels`, `target`, `platform`, `nocache`, `pull`), `POST /build/prune` |

Filters supported: containers by `label`, `name`, `id`, `status`, `ancestor`; images by `reference`, `label`, `dangling`; volumes by `label`, `name`; events by `type`, `event`, `container`; prune by `until` (unix seconds), `label`, `label!`.

Anything else returns `404 {"message": "page not found"}`; known but unsupported operations (pause, image import) return `501`.

## Known gaps

- **BuildKit**: `/_ping` advertises the classic builder (`Builder-Version: 1`), but a docker CLI with buildx as the default builder still tries BuildKit's `/session` and `/grpc`. Use `DOCKER_BUILDKIT=0 docker build ...` or `docker builder build`, or build with `hullr build`.
- **Networks**: no user-defined networks. `NetworkMode` of `bridge`, `default` or a custom name all get hullr's private network; `host`, `none` and `container:<id>` map directly. `docker compose` through the Docker API (which creates networks) is not supported; use `hullr compose`.
- **Ports**: an empty `HostPort` publishes on the same port as the container port rather than a random one.
- **Not implemented**: `docker cp` (`/archive`), `export`, `commit`, `top`, `diff`, pause/unpause, swarm, plugins, secrets/configs.
- `create` pulls a missing image itself (hullr's `missing` pull policy) instead of returning 404.
- Exec ids and resize targets are kept in the daemon's memory while they are in use; they don't survive a daemon restart.
