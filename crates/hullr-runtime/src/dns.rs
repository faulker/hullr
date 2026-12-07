//! Embedded DNS server of a sandbox network.
//!
//! Every sandbox holder serves UDP DNS on its bridge address
//! (`10.<n>.0.1:53`). Members' resolv.conf points there. Names come from
//! `dns.json` in the sandbox dir (a [`DnsTable`], written by the engine
//! whenever a member changes) and are answered per client: the table maps
//! each member address to the names that member may resolve, so the
//! engine's clash rules (own compose project first) hold. Anything else is
//! relayed to an upstream server through a pool of sockets opened in the
//! host network namespace before the holder left it. Each relayed query
//! gets a random transaction id and a randomly picked pool socket (source
//! port), and a reply is only passed on when it comes from the server
//! asked, on the socket used, with the same question.
//!
//! Files in the sandbox dir: `dns` (marker with the server address, written
//! once it listens), `dns.json` (table, read on change), `dns.stats`
//! (counters as [`hullr_core::DnsStats`], rewritten when they change).
//!
//! Plain std only, so the protocol code is tested on every platform.

use hullr_core::DnsStats;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Marker a holder writes (with its address) once its DNS server listens.
pub const MARKER: &str = "dns";
/// The engine-written name table.
pub const TABLE: &str = "dns.json";
/// Counters the server writes.
pub const STATS: &str = "dns.stats";

/// Everything the server needs to answer, written by the engine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsTable {
    /// Never forward (internal network).
    #[serde(default)]
    pub internal: bool,
    /// Upstream servers for clients without their own; empty means the
    /// host's resolv.conf nameservers.
    #[serde(default)]
    pub upstreams: Vec<String>,
    /// Search domains members use: `web.<domain>` also resolves `web`.
    #[serde(default)]
    pub search: Vec<String>,
    /// Member address -> what it may resolve.
    #[serde(default)]
    pub clients: BTreeMap<String, DnsClient>,
}

/// What one member resolves.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsClient {
    /// (name, address), earlier entries win.
    #[serde(default)]
    pub names: Vec<(String, String)>,
    /// Its own upstream servers (`--dns`), overriding the table's.
    #[serde(default)]
    pub upstreams: Vec<String>,
}

impl DnsTable {
    /// The address `name` resolves to for a query from `client`. A client
    /// missing from the table sees every member's names.
    pub fn lookup(&self, client: &str, name: &str) -> Option<Ipv4Addr> {
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        let find = |n: &str| -> Option<Ipv4Addr> {
            let hit = |c: &DnsClient| {
                c.names.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).and_then(|(_, ip)| ip.parse().ok())
            };
            match self.clients.get(client) {
                Some(c) => hit(c),
                None => self.clients.values().find_map(hit),
            }
        };
        find(&name).or_else(|| {
            self.search.iter().find_map(|d| {
                let suffix = format!(".{}", d.trim_matches('.').to_ascii_lowercase());
                name.strip_suffix(&suffix).filter(|n| !n.is_empty()).and_then(find)
            })
        })
    }

    /// Upstream servers for `client`, with `host` (the host's resolvers)
    /// as the last resort. Empty on an internal network.
    pub fn upstreams_for(&self, client: &str, host: &[String]) -> Vec<SocketAddr> {
        if self.internal {
            return vec![];
        }
        let own = self.clients.get(client).map(|c| &c.upstreams).filter(|u| !u.is_empty());
        let list = own.or(Some(&self.upstreams).filter(|u| !u.is_empty())).unwrap_or(&host.to_vec()).clone();
        list.iter().filter_map(|s| parse_server(s)).collect()
    }
}

/// `1.1.1.1`, `1.1.1.1:5353`, `::1` or `[::1]:5353` as a socket address
/// (port 53 unless given).
pub fn parse_server(s: &str) -> Option<SocketAddr> {
    let s = s.trim();
    s.parse::<SocketAddr>().ok().or_else(|| s.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, 53)))
}

/// `nameserver` entries of a resolv.conf.
pub fn nameservers(resolv: &str) -> Vec<String> {
    resolv
        .lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// The question of a DNS query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub id: u16,
    /// Lowercase, without the trailing dot.
    pub name: String,
    pub qtype: u16,
    pub qclass: u16,
    /// End of the question section in the packet.
    end: usize,
}

const TYPE_A: u16 = 1;
const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
pub const RCODE_SERVFAIL: u8 = 2;
pub const RCODE_REFUSED: u8 = 5;

/// Parse a standard query with exactly one question. None for anything
/// else (responses, other opcodes, compressed or truncated questions).
pub fn parse_query(p: &[u8]) -> Option<Query> {
    if p.len() < 12 {
        return None;
    }
    let qr = p[2] & 0x80 != 0;
    let opcode = (p[2] >> 3) & 0x0f;
    let qdcount = u16::from_be_bytes([p[4], p[5]]);
    if qr || opcode != 0 || qdcount != 1 {
        return None;
    }
    let mut i = 12;
    let mut labels: Vec<String> = Vec::new();
    loop {
        let len = *p.get(i)? as usize;
        i += 1;
        if len == 0 {
            break;
        }
        if len & 0xc0 != 0 {
            return None;
        }
        let l = p.get(i..i + len)?;
        labels.push(String::from_utf8_lossy(l).to_ascii_lowercase());
        i += len;
    }
    let t = p.get(i..i + 4)?;
    Some(Query {
        id: u16::from_be_bytes([p[0], p[1]]),
        name: labels.join("."),
        qtype: u16::from_be_bytes([t[0], t[1]]),
        qclass: u16::from_be_bytes([t[2], t[3]]),
        end: i + 4,
    })
}

/// A response to `q` (whose packet is `p`): an A record for `ip` when
/// given, else an empty answer with `rcode`.
pub fn reply(p: &[u8], q: &Query, ip: Option<Ipv4Addr>, rcode: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(q.end + 16);
    out.extend_from_slice(&p[0..2]);
    // QR, opcode 0, AA, copy RD; RA; rcode.
    out.push(0x80 | 0x04 | (p[2] & 0x01));
    out.push(0x80 | (rcode & 0x0f));
    out.extend_from_slice(&[0, 1, 0, ip.is_some() as u8, 0, 0, 0, 0]);
    out.extend_from_slice(&p[12..q.end]);
    if let Some(ip) = ip {
        // Name pointer to the question, A, IN, TTL 0, 4 bytes.
        out.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 0, 0, 4]);
        out.extend_from_slice(&ip.octets());
    }
    out
}

/// What to do with one packet.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Send this back.
    Reply(Vec<u8>, Outcome),
    /// Relay to these upstream servers, in order.
    Forward(Vec<SocketAddr>),
    /// Not a query: drop it.
    Drop,
}

/// Which counter an answer bumps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Answered,
    Failed,
}

/// Decide how to answer packet `p` from `client`.
pub fn decide(table: &DnsTable, client: &str, p: &[u8], host: &[String]) -> Action {
    let Some(q) = parse_query(p) else { return Action::Drop };
    if q.qclass == CLASS_IN {
        if let Some(ip) = table.lookup(client, &q.name) {
            // Known name: only an A answer exists (AAAA and others are empty,
            // so clients do not go looking elsewhere).
            let a = matches!(q.qtype, TYPE_A | TYPE_ANY).then_some(ip);
            return Action::Reply(reply(p, &q, a, 0), Outcome::Answered);
        }
    }
    let ups = table.upstreams_for(client, host);
    if ups.is_empty() {
        let rcode = if table.internal { RCODE_REFUSED } else { RCODE_SERVFAIL };
        return Action::Reply(reply(p, &q, None, rcode), Outcome::Failed);
    }
    Action::Forward(ups)
}

/// How many upstream sockets (source ports) per address family the
/// holder opens.
pub const UPSTREAM_POOL: usize = 8;

/// A query relayed upstream and not answered yet.
struct Pending {
    client: SocketAddr,
    id: u16,
    packet: Vec<u8>,
    /// Its question, which the reply must repeat.
    question: Query,
    upstreams: Vec<SocketAddr>,
    /// Index of the server asked last.
    tried: usize,
    /// Pool socket it was sent on.
    sock: usize,
    deadline: Instant,
}

/// Random bytes from the kernel.
struct Random(std::fs::File);

impl Random {
    fn open() -> std::io::Result<Self> {
        std::fs::File::open("/dev/urandom").map(Self)
    }

    fn u16(&mut self) -> u16 {
        use std::io::Read;
        let mut b = [0u8; 2];
        if self.0.read_exact(&mut b).is_err() {
            // Never expected; still not a fixed sequence.
            let t = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
            return (t.subsec_nanos() ^ (t.as_secs() as u32)) as u16;
        }
        u16::from_ne_bytes(b)
    }
}

/// How long one upstream server gets before the next is asked.
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(2);

/// Shared state of the serving and the relaying threads.
struct Server {
    dir: PathBuf,
    listen: UdpSocket,
    /// IPv4 pool sockets, then IPv6 ones.
    socks: Vec<UdpSocket>,
    v4: usize,
    pending: Mutex<HashMap<u16, Pending>>,
    stats: Mutex<DnsStats>,
    rng: Mutex<Random>,
}

impl Server {
    fn count(&self, o: Outcome) {
        let mut s = self.stats.lock().unwrap_or_else(|e| e.into_inner());
        match o {
            Outcome::Answered => s.answered += 1,
            Outcome::Failed => s.failed += 1,
        }
    }

    /// Send `p` to `to` through a random pool socket of its address
    /// family; returns the socket's index.
    fn send_up(&self, p: &[u8], to: SocketAddr) -> Option<usize> {
        let range = if to.is_ipv4() { 0..self.v4 } else { self.v4..self.socks.len() };
        if range.is_empty() {
            return None;
        }
        let pick = self.rng.lock().unwrap_or_else(|e| e.into_inner()).u16() as usize;
        let i = range.start + pick % range.len();
        self.socks[i].send_to(p, to).ok().map(|_| i)
    }

    /// Relay a query, under a random unused id, to its first reachable
    /// upstream.
    fn forward(&self, p: &[u8], client: SocketAddr, upstreams: Vec<SocketAddr>) {
        let Some(question) = parse_query(p) else { return };
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let id = loop {
            let id = self.rng.lock().unwrap_or_else(|e| e.into_inner()).u16();
            if !pending.contains_key(&id) {
                break id;
            }
        };
        let mut packet = p.to_vec();
        packet[0..2].copy_from_slice(&id.to_be_bytes());
        let orig = u16::from_be_bytes([p[0], p[1]]);
        let mut entry =
            Pending { client, id: orig, packet, question, upstreams, tried: 0, sock: 0, deadline: Instant::now() };
        if self.try_next(&mut entry, 0) {
            pending.insert(id, entry);
            drop(pending);
            self.stats.lock().unwrap_or_else(|e| e.into_inner()).forwarded += 1;
        } else {
            drop(pending);
            self.fail(&entry);
        }
    }

    /// Ask upstream `from` or the next one that can be sent to.
    fn try_next(&self, e: &mut Pending, from: usize) -> bool {
        for i in from..e.upstreams.len() {
            if let Some(sock) = self.send_up(&e.packet, e.upstreams[i]) {
                e.tried = i;
                e.sock = sock;
                e.deadline = Instant::now() + UPSTREAM_TIMEOUT;
                return true;
            }
        }
        false
    }

    /// Answer SERVFAIL for a query no upstream answered.
    fn fail(&self, e: &Pending) {
        let mut p = e.packet.clone();
        p[0..2].copy_from_slice(&e.id.to_be_bytes());
        if let Some(q) = parse_query(&p) {
            let _ = self.listen.send_to(&reply(&p, &q, None, RCODE_SERVFAIL), e.client);
        }
        self.count(Outcome::Failed);
    }

    /// Move expired queries on to their next upstream, or fail them.
    fn expire(&self) {
        let now = Instant::now();
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let late: Vec<u16> = pending.iter().filter(|(_, e)| e.deadline <= now).map(|(k, _)| *k).collect();
        for k in late {
            let Some(mut e) = pending.remove(&k) else { continue };
            let next = e.tried + 1;
            if self.try_next(&mut e, next) {
                pending.insert(k, e);
            } else {
                self.fail(&e);
            }
        }
    }

    /// Relay upstream replies on pool socket `idx` back to their clients.
    fn relay(&self, idx: usize, sock: &UdpSocket) {
        let mut buf = [0u8; 4096];
        loop {
            let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
            if n < 12 || buf[2] & 0x80 == 0 {
                continue;
            }
            let id = u16::from_be_bytes([buf[0], buf[1]]);
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            // Only accept the reply from the server asked, on the socket
            // used, repeating the question.
            match pending.get(&id) {
                Some(e) if e.upstreams.get(e.tried) == Some(&from) && e.sock == idx && same_question(&buf[..n], &e.question) => {}
                _ => continue,
            }
            let Some(e) = pending.remove(&id) else { continue };
            drop(pending);
            buf[0..2].copy_from_slice(&e.id.to_be_bytes());
            let _ = self.listen.send_to(&buf[..n], e.client);
        }
    }
}

/// Whether response `r` carries the question `q` (one question, same
/// name, type and class).
fn same_question(r: &[u8], q: &Query) -> bool {
    let mut as_query = r.to_vec();
    as_query[2] &= 0x7f;
    parse_query(&as_query).is_some_and(|got| got.name == q.name && got.qtype == q.qtype && got.qclass == q.qclass)
}

/// The table at `path` with its mtime, cached until the file changes.
struct Cached {
    path: PathBuf,
    mtime: Option<SystemTime>,
    table: DnsTable,
    host: Vec<String>,
}

impl Cached {
    fn refresh(&mut self) {
        let m = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if m == self.mtime && self.mtime.is_some() {
            return;
        }
        self.mtime = m;
        self.table = std::fs::read(&self.path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        self.host = nameservers(&std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default());
    }
}

/// Open the upstream socket pool: [`UPSTREAM_POOL`] IPv4 sockets on
/// random ports, then IPv6 ones when the host has IPv6. Call in the
/// network namespace queries should leave from.
pub fn upstream_pool() -> std::io::Result<(Vec<UdpSocket>, Vec<UdpSocket>)> {
    let v4 = (0..UPSTREAM_POOL).map(|_| UdpSocket::bind("0.0.0.0:0")).collect::<std::io::Result<Vec<_>>>()?;
    let v6 = (0..UPSTREAM_POOL).map_while(|_| UdpSocket::bind("[::]:0").ok()).collect();
    Ok((v4, v6))
}

/// Serve DNS on `listen` forever, from the table in `dir`. `up4` and `up6`
/// (see [`upstream_pool`]) relay to upstream servers; they should live in
/// the host's network namespace.
pub fn serve(dir: &Path, listen: UdpSocket, up4: Vec<UdpSocket>, up6: Vec<UdpSocket>) -> std::io::Result<()> {
    listen.set_read_timeout(Some(Duration::from_millis(250)))?;
    let v4 = up4.len();
    let srv = Arc::new(Server {
        dir: dir.to_path_buf(),
        listen,
        socks: up4.into_iter().chain(up6).collect(),
        v4,
        pending: Mutex::new(HashMap::new()),
        stats: Mutex::new(load_stats(dir)),
        rng: Mutex::new(Random::open()?),
    });
    for (i, sock) in srv.socks.iter().enumerate() {
        let (s, sock) = (srv.clone(), sock.try_clone()?);
        std::thread::spawn(move || s.relay(i, &sock));
    }
    let mut cache = Cached { path: dir.join(TABLE), mtime: None, table: DnsTable::default(), host: vec![] };
    let mut written = *srv.stats.lock().unwrap_or_else(|e| e.into_inner());
    let mut last_write = Instant::now();
    let mut buf = [0u8; 4096];
    loop {
        if let Ok((n, from)) = srv.listen.recv_from(&mut buf) {
            cache.refresh();
            let client = from.ip().to_string();
            match decide(&cache.table, &client, &buf[..n], &cache.host) {
                Action::Reply(r, o) => {
                    let _ = srv.listen.send_to(&r, from);
                    srv.count(o);
                }
                Action::Forward(ups) => srv.forward(&buf[..n], from, ups),
                Action::Drop => {}
            }
        }
        srv.expire();
        if last_write.elapsed() >= Duration::from_secs(5) {
            let now = *srv.stats.lock().unwrap_or_else(|e| e.into_inner());
            if now != written && write_stats(&srv.dir, &now).is_ok() {
                written = now;
            }
            last_write = Instant::now();
        }
    }
}

/// Counters saved by an earlier server for this sandbox, else zero.
pub fn load_stats(dir: &Path) -> DnsStats {
    std::fs::read(dir.join(STATS)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_stats(dir: &Path, s: &DnsStats) -> std::io::Result<()> {
    hullr_core::paths::write_atomic(&dir.join(STATS), &serde_json::to_vec(s).unwrap_or_default())
}

/// Write the name table of the sandbox at `dir` (atomically, so the server
/// never reads half a file).
pub fn write_table(dir: &Path, t: &DnsTable) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    hullr_core::paths::write_atomic(&dir.join(TABLE), &serde_json::to_vec_pretty(t).unwrap_or_default())
}

/// The table of the sandbox at `dir` (empty when there is none).
pub fn read_table(dir: &Path) -> DnsTable {
    std::fs::read(dir.join(TABLE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A standard query for `name` of type `qtype`, with RD and an EDNS
    /// OPT record like real resolvers send.
    fn query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
        let mut p = id.to_be_bytes().to_vec();
        p.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 1]);
        for l in name.split('.').filter(|l| !l.is_empty()) {
            p.push(l.len() as u8);
            p.extend_from_slice(l.as_bytes());
        }
        p.push(0);
        p.extend_from_slice(&qtype.to_be_bytes());
        p.extend_from_slice(&[0, 1]);
        p.extend_from_slice(&[0, 0, 41, 0x10, 0, 0, 0, 0, 0, 0, 0]);
        p
    }

    fn table() -> DnsTable {
        let mut t = DnsTable { search: vec!["lan".into()], upstreams: vec!["9.9.9.9".into()], ..Default::default() };
        t.clients.insert(
            "10.89.0.2".into(),
            DnsClient { names: vec![("web".into(), "10.89.0.2".into()), ("db".into(), "10.89.0.3".into())], upstreams: vec![] },
        );
        t.clients.insert(
            "10.89.0.3".into(),
            DnsClient { names: vec![("db".into(), "10.89.0.3".into())], upstreams: vec!["1.1.1.1:5353".into()] },
        );
        t
    }

    #[test]
    fn parses_a_query() {
        let p = query(0xbeef, "Web.Example.", TYPE_A);
        let q = parse_query(&p).unwrap();
        assert_eq!((q.id, q.name.as_str(), q.qtype, q.qclass), (0xbeef, "web.example", TYPE_A, CLASS_IN));
        let mut resp = p.clone();
        resp[2] |= 0x80;
        assert_eq!(parse_query(&resp), None, "responses are not queries");
        assert_eq!(parse_query(&p[..15]), None, "truncated");
    }

    #[test]
    fn known_name_gets_an_a_record() {
        let p = query(7, "DB.", TYPE_A);
        let Action::Reply(r, Outcome::Answered) = decide(&table(), "10.89.0.2", &p, &[]) else { panic!() };
        assert_eq!(&r[0..2], &[0, 7]);
        assert_eq!(r[3] & 0x0f, 0, "NOERROR");
        assert_eq!(u16::from_be_bytes([r[6], r[7]]), 1, "one answer");
        assert_eq!(&r[r.len() - 4..], &[10, 89, 0, 3]);
        assert_eq!(u16::from_be_bytes([r[10], r[11]]), 0, "EDNS record dropped");
    }

    #[test]
    fn known_name_aaaa_is_empty_noerror() {
        let p = query(8, "web", 28);
        let Action::Reply(r, _) = decide(&table(), "10.89.0.2", &p, &[]) else { panic!() };
        assert_eq!((r[3] & 0x0f, u16::from_be_bytes([r[6], r[7]])), (0, 0));
    }

    #[test]
    fn names_are_per_client_and_search_suffix_is_stripped() {
        let t = table();
        assert_eq!(t.lookup("10.89.0.3", "web"), None, "db does not see web");
        assert_eq!(t.lookup("10.89.0.2", "web.lan."), Some(Ipv4Addr::new(10, 89, 0, 2)));
        assert_eq!(t.lookup("10.1.1.1", "web"), Some(Ipv4Addr::new(10, 89, 0, 2)), "unknown client sees all");
        assert_eq!(t.lookup("10.89.0.2", "lan"), None);
    }

    #[test]
    fn unknown_names_go_upstream_by_precedence() {
        let t = table();
        let p = query(9, "example.com", TYPE_A);
        let host = vec!["127.0.0.53".to_string()];
        assert_eq!(decide(&t, "10.89.0.2", &p, &host), Action::Forward(vec!["9.9.9.9:53".parse().unwrap()]));
        assert_eq!(decide(&t, "10.89.0.3", &p, &host), Action::Forward(vec!["1.1.1.1:5353".parse().unwrap()]));
        let bare = DnsTable::default();
        assert_eq!(decide(&bare, "x", &p, &host), Action::Forward(vec!["127.0.0.53:53".parse().unwrap()]));
        let Action::Reply(r, Outcome::Failed) = decide(&bare, "x", &p, &[]) else { panic!() };
        assert_eq!(r[3] & 0x0f, RCODE_SERVFAIL);
        let internal = DnsTable { internal: true, ..t };
        let Action::Reply(r, Outcome::Failed) = decide(&internal, "10.89.0.2", &p, &host) else { panic!() };
        assert_eq!(r[3] & 0x0f, RCODE_REFUSED);
        assert_eq!(decide(&internal, "10.89.0.2", &[1, 2, 3], &host), Action::Drop);
    }

    #[test]
    fn server_strings_and_resolv_conf() {
        assert_eq!(parse_server("::1"), Some("[::1]:53".parse().unwrap()));
        assert_eq!(parse_server("[::1]:54"), Some("[::1]:54".parse().unwrap()));
        assert_eq!(parse_server("nope"), None);
        assert_eq!(nameservers("search lan\nnameserver 1.1.1.1\n nameserver ::1\n"), ["1.1.1.1", "::1"]);
    }

    #[test]
    fn reply_must_repeat_the_question() {
        let q = parse_query(&query(1, "example.com", TYPE_A)).unwrap();
        let p = query(1, "example.com", TYPE_A);
        let good = reply(&p, &q, Some(Ipv4Addr::LOCALHOST), 0);
        assert!(same_question(&good, &q));
        let other = query(1, "evil.test", TYPE_A);
        let bad = reply(&other, &parse_query(&other).unwrap(), Some(Ipv4Addr::LOCALHOST), 0);
        assert!(!same_question(&bad, &q));
        let aaaa = query(1, "example.com", 28);
        assert!(!same_question(&reply(&aaaa, &parse_query(&aaaa).unwrap(), None, 0), &q));
    }

    #[test]
    fn table_round_trips_on_disk() {
        let td = tempfile::tempdir().unwrap();
        assert_eq!(read_table(td.path()), DnsTable::default());
        write_table(td.path(), &table()).unwrap();
        assert_eq!(read_table(td.path()), table());
    }

    /// The whole server on loopback: a local answer, a relayed one (with
    /// the client's id restored) and counters written to disk.
    #[test]
    fn serves_and_relays_over_udp() {
        let td = tempfile::tempdir().unwrap();
        let upstream = UdpSocket::bind("127.0.0.1:0").unwrap();
        let up_addr = upstream.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut b = [0u8; 512];
            loop {
                let (n, from) = upstream.recv_from(&mut b).unwrap();
                let q = parse_query(&b[..n]).unwrap();
                let r = reply(&b[..n], &q, Some(Ipv4Addr::new(93, 184, 215, 14)), 0);
                upstream.send_to(&r, from).unwrap();
            }
        });
        let mut t = table();
        t.upstreams = vec![up_addr.to_string()];
        t.clients.clear();
        t.clients.insert("127.0.0.1".into(), DnsClient { names: vec![("web".into(), "10.89.0.2".into())], upstreams: vec![] });
        write_table(td.path(), &t).unwrap();
        let listen = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = listen.local_addr().unwrap();
        let dir = td.path().to_path_buf();
        let pool = (0..3).map(|_| UdpSocket::bind("127.0.0.1:0").unwrap()).collect();
        std::thread::spawn(move || serve(&dir, listen, pool, vec![]));

        let c = UdpSocket::bind("127.0.0.1:0").unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut b = [0u8; 512];
        c.send_to(&query(0x1111, "web", TYPE_A), addr).unwrap();
        let n = c.recv(&mut b).unwrap();
        assert_eq!((&b[0..2], &b[n - 4..n]), (&[0x11, 0x11][..], &[10, 89, 0, 2][..]));
        c.send_to(&query(0x2222, "example.com", TYPE_A), addr).unwrap();
        let n = c.recv(&mut b).unwrap();
        assert_eq!((&b[0..2], &b[n - 4..n]), (&[0x22, 0x22][..], &[93, 184, 215, 14][..]));
        let deadline = Instant::now() + Duration::from_secs(8);
        while load_stats(td.path()) == DnsStats::default() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(load_stats(td.path()), DnsStats { answered: 1, forwarded: 1, failed: 0 });
    }
}
