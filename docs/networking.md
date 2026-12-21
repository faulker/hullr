# Networking

Containers on a named network (a compose project's networks, or one made with `hullr network create`) each get their own network namespace with a veth link onto that network's bridge. Every network has its own `10.<n>.0.0/16` subnet. The bridge itself holds `10.<n>.0.1`, which is the network's gateway and also its DNS server. Each container address keeps a stable MAC (`02:42:` plus the IPv4 bytes) across restarts, and the container announces that address when the link comes up, so peers can reach it again straight away.

## Embedded DNS

Each network runs a small DNS server inside its bridge holder (`__sandbox`), on `10.<n>.0.1:53`. A member's `/etc/resolv.conf` points there, and `/etc/hosts` only holds localhost, the container's own hostname and its `--add-host` / `extra_hosts` entries.

- **Names.** The server answers A queries for every container on the network: its name, its aliases (compose service name, `aliases:`, `--network-alias`) and containers that share its namespace (`network_mode: service:x`). AAAA queries for those names get an empty answer.
- **Who sees what.** Answers depend on who is asking. When two compose projects on a shared network both have a `db`, each project sees its own. Search domains are stripped, so `web.lan` also finds `web`.
- **Everything else** is forwarded upstream. The servers used are, in order: the container's `--dns`, then the network's, then the defaults, then the host's resolv.conf. Forwarding uses sockets opened in the host's network namespace, so a host resolver on `127.0.0.53` works. Internal networks never forward.
- **Changes apply at once.** The engine rewrites `sandboxes/<net>/dns.json` whenever a member is created, started, removed, connected or disconnected. No container restart is needed for a name to appear.
- **Counters.** The server records answered, forwarded and failed queries in `sandboxes/<net>/dns.stats`.
- **Fallback.** Containers made by an older hullr, or made with embedded DNS turned off, still get their peers written into `/etc/hosts`. The same happens on a network whose holder predates DNS: it is replaced automatically once no container uses it.

## Configuring

Settings resolve most specific first: container, then network, then defaults, then the host.

| Level | CLI | Compose |
|---|---|---|
| Container | `run/create --network NET` (repeatable), `--network-alias`, `--ip`, `--dns`, `--dns-search`, `--dns-option`, `--hostname`, `--add-host` | `networks.<n>.aliases`, `networks.<n>.ipv4_address`, `dns`, `dns_search`, `dns_opt`, `hostname`, `extra_hosts` |
| Network | `network create NAME [--subnet 10.N.0.0/16] [--dns IP] [--dns-search D] [--internal] [--label k=v]`, `network rm`, `network prune`, `network connect/disconnect` | top-level `networks.<n>`: `ipam.config[0].subnet`, `internal`, `labels`, `x-hullr-dns: {upstreams, search}` |
| Defaults | `network defaults [--dns] [--dns-search] [--dns-option] [--embedded-dns true\|false] [--subnet-start N] [--reset]` | none |

Network settings live in `<root>/networks/<name>.json` and defaults in `<root>/network.json`.

- **Subnets** must have the form `10.N.0.0/16`.
- **Internal networks** get no outbound traffic and no upstream DNS.
- **`connect` and `disconnect`** update names straight away. The container's links change at its next start.
- **Changing the defaults** updates every network's DNS server at once. New resolv.conf settings apply to containers created afterwards.

## Inspecting

| Command | Shows |
|---|---|
| `hullr network ls` | Subnet, gateway, DNS state and member count |
| `hullr network leases NET` | Every member: address, hostname, aliases and its own DNS servers |
| `hullr network dns NET` | DNS server status, upstreams, search domains and query counters, then every record it answers |
| `hullr network inspect NET` | All of the above as JSON |

The TUI has a **Networks** tab and the GUI a **Networks** page with the same leases and DNS views.
