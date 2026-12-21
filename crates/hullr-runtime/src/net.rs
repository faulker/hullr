//! Container networking helpers: `/etc/hosts` and `/etc/resolv.conf`
//! generation, bringing up `lo`, and user-mode networking through `pasta`
//! (preferred) or `slirp4netns`, both run from the host side against the
//! pid of a process inside the new network namespace.

use hullr_core::{NetworkMode, PortMapping, Protocol};
use std::path::{Path, PathBuf};

/// `/etc/hosts` for a container.
pub fn hosts_file(hostname: &str, mode: &NetworkMode, extra: &[(String, String)], host_hosts: &str) -> String {
    let mut s = String::new();
    if matches!(mode, NetworkMode::Host) {
        s.push_str(host_hosts);
        if !s.ends_with('\n') && !s.is_empty() {
            s.push('\n');
        }
    } else {
        s.push_str("127.0.0.1\tlocalhost localhost.localdomain\n");
        s.push_str("::1\tlocalhost ip6-localhost ip6-loopback\n");
        s.push_str("fe00::0\tip6-localnet\nff00::0\tip6-mcastprefix\nff02::1\tip6-allnodes\nff02::2\tip6-allrouters\n");
    }
    if !hostname.is_empty() {
        s.push_str(&format!("127.0.1.1\t{hostname}\n"));
    }
    for (name, ip) in extra {
        // Docker's special value for the host gateway.
        let ip = if ip == "host-gateway" { "10.0.2.2" } else { ip.as_str() };
        s.push_str(&format!("{ip}\t{name}\n"));
    }
    s
}

/// `/etc/resolv.conf` for a container, from the host's. Loopback resolvers
/// (systemd-resolved's 127.0.0.53, dnsmasq on 127.0.0.1) are unreachable
/// from a private netns, so they are replaced by `upstream` (systemd's real
/// upstream list) or public resolvers.
pub fn resolv_conf(host: &str, upstream: Option<&str>, host_net: bool) -> String {
    let servers = |t: &str| -> Vec<String> {
        t.lines()
            .filter_map(|l| l.trim().strip_prefix("nameserver"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    let is_loop = |s: &String| s.starts_with("127.") || s == "::1";
    let mut out = String::new();
    for l in host.lines() {
        let t = l.trim();
        if t.starts_with("search") || t.starts_with("options") {
            out.push_str(t);
            out.push('\n');
        }
    }
    let mut ns = servers(host);
    if !host_net && ns.iter().any(is_loop) {
        ns.retain(|s| !is_loop(s));
        if ns.is_empty() {
            ns = upstream.map(servers).unwrap_or_default();
            ns.retain(|s| !is_loop(s));
        }
    }
    if ns.is_empty() {
        ns = vec!["8.8.8.8".into(), "1.1.1.1".into()];
    }
    for s in ns {
        out.push_str(&format!("nameserver {s}\n"));
    }
    out
}

pub fn host_resolv_conf(host_net: bool) -> String {
    let host = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    let upstream = std::fs::read_to_string("/run/systemd/resolve/resolv.conf").ok();
    resolv_conf(&host, upstream.as_deref(), host_net)
}

/// A container's resolv.conf: `base` (derived from the host's) with the
/// spec's nameservers, search domains and options put in place of the
/// host's where it sets them.
pub fn with_overrides(base: &str, dns: &[String], search: &[String], options: &[String]) -> String {
    let mut out = String::new();
    let keep = |l: &str, key: &str, own: &[String]| l.trim_start().starts_with(key) && own.is_empty();
    for l in base.lines() {
        if keep(l, "search", search) || keep(l, "options", options) || keep(l, "nameserver", dns) {
            out.push_str(l.trim());
            out.push('\n');
        }
    }
    if !search.is_empty() {
        out.push_str(&format!("search {}\n", search.join(" ")));
    }
    if !options.is_empty() {
        out.push_str(&format!("options {}\n", options.join(" ")));
    }
    for s in dns {
        out.push_str(&format!("nameserver {s}\n"));
    }
    out
}

/// resolv.conf for the container `spec` describes.
pub fn container_resolv_conf(spec: &crate::RunSpec, host_net: bool) -> String {
    with_overrides(&host_resolv_conf(host_net), &spec.dns, &spec.dns_search, &spec.dns_options)
}

pub fn find_on_path(bin: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".into());
    std::env::split_paths(&path)
        .chain(["/usr/bin".into(), "/usr/sbin".into(), "/usr/local/bin".into()])
        .map(|d| d.join(bin))
        .find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

/// Which user-mode network tool is available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserNet {
    Pasta(PathBuf),
    Slirp(PathBuf),
}

pub fn detect_user_net() -> Option<UserNet> {
    // Both tools need a tap device; without access to /dev/net/tun (mode
    // 0600 on some hosts) they cannot work for this user.
    if std::fs::OpenOptions::new().read(true).write(true).open("/dev/net/tun").is_err() {
        return None;
    }
    if std::env::var_os("HULLR_NO_PASTA").is_none() {
        if let Some(p) = find_on_path("pasta") {
            return Some(UserNet::Pasta(p));
        }
    }
    find_on_path("slirp4netns").map(UserNet::Slirp)
}

/// pasta `-t`/`-u` arguments for the given mappings (explicit `none` when
/// empty, since pasta's default is to forward every bound port).
pub fn pasta_port_args(ports: &[PortMapping]) -> Vec<String> {
    let mut args = vec![];
    for (flag, proto) in [("-t", Protocol::Tcp), ("-u", Protocol::Udp)] {
        let specs: Vec<String> = ports
            .iter()
            .filter(|p| p.protocol == proto)
            .map(|p| match p.host_ip.as_deref() {
                Some(ip) if !ip.is_empty() && ip != "0.0.0.0" => {
                    format!("{ip}/{}:{}", p.host_port, p.container_port)
                }
                _ => format!("{}:{}", p.host_port, p.container_port),
            })
            .collect();
        args.push(flag.to_string());
        args.push(if specs.is_empty() { "none".into() } else { specs.join(",") });
    }
    // No forwarding from the namespace back to host ports.
    args.extend(["-T".into(), "none".into(), "-U".into(), "none".into()]);
    args
}

/// A running user-mode network helper; killed on drop.
#[cfg(target_os = "linux")]
pub struct NetHelper {
    child: std::process::Child,
    /// Bind-mounted netns file (root mode) to unmount afterwards.
    ns_file: Option<PathBuf>,
}

/// How long drop waits after SIGTERM, then again after SIGKILL.
#[cfg(target_os = "linux")]
const HELPER_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Wait up to `limit` for `child` to exit. True if it has exited.
#[cfg(target_os = "linux")]
fn wait_child(child: &mut std::process::Child, limit: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => return false,
        }
    }
}

/// Stop a user-mode network helper without blocking teardown forever:
/// SIGTERM, short wait, SIGKILL, short wait, then log and continue.
#[cfg(target_os = "linux")]
fn stop_helper(child: &mut std::process::Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let pid = child.id();
    // SAFETY: signalling the helper we spawned.
    unsafe {
        libc::kill(pid as i32, libc::SIGTERM);
    }
    if wait_child(child, HELPER_STOP_WAIT) {
        return;
    }
    let _ = child.kill();
    if wait_child(child, HELPER_STOP_WAIT) {
        return;
    }
    eprintln!("hullr: network helper pid {pid} did not exit");
}

#[cfg(target_os = "linux")]
impl Drop for NetHelper {
    fn drop(&mut self) {
        stop_helper(&mut self.child);
        if let Some(f) = &self.ns_file {
            let _ = nix::mount::umount2(f, nix::mount::MntFlags::MNT_DETACH);
            let _ = std::fs::remove_file(f);
        }
    }
}

/// Where the root-mode pasta netns bind mount goes for the container whose
/// dir is `container_dir`. Distro AppArmor profiles for pasta (e.g.
/// Debian's) only allow netns files under `/proc/<pid>/ns`, `/run/user/<uid>`
/// and `/tmp`, so it cannot live in the data root.
pub fn pasta_netns_file(container_dir: &Path) -> PathBuf {
    let id = container_dir.file_name().unwrap_or_default();
    Path::new("/tmp/hullr-netns").join(id)
}

/// Refuse a netns dir that another user could have planted in `/tmp`: it
/// must be a real directory (not a symlink), owned by root and closed to
/// everyone else, so nothing inside it can be swapped for a symlink.
pub fn check_private_dir(meta: &std::fs::Metadata) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    if !meta.file_type().is_dir() {
        return Err("not a directory (remove it and retry)".into());
    }
    if meta.uid() != 0 || meta.mode() & 0o077 != 0 {
        return Err(format!("must be owned by root with mode 0700, is uid {} mode {:o} (remove it and retry)", meta.uid(), meta.mode() & 0o7777));
    }
    Ok(())
}

/// Attach user-mode networking to the netns of `pid`. `api_dir` is a
/// directory for slirp4netns's API socket. Returns once ports are set up.
#[cfg(target_os = "linux")]
pub fn attach(tool: &UserNet, pid: u32, ports: &[PortMapping], api_dir: &Path) -> Result<NetHelper, String> {
    use std::process::{Command, Stdio};
    match tool {
        UserNet::Pasta(bin) => {
            let mut cmd = Command::new(bin);
            cmd.args(["--config-net", "--quiet", "--foreground"]).args(pasta_port_args(ports));
            // As root, pasta drops to "nobody" and sandboxes itself before
            // joining, so it cannot open /proc/<pid>/ns/*. Hand it a
            // bind-mounted netns file and keep it at uid 0 instead.
            let mut ns_file = None;
            if crate::util::euid() == 0 {
                // Older versions kept the file in the container dir.
                let old = api_dir.join("netns");
                let _ = nix::mount::umount2(&old, nix::mount::MntFlags::MNT_DETACH);
                let _ = std::fs::remove_file(&old);
                let f = pasta_netns_file(api_dir);
                if let Some(dir) = f.parent() {
                    use std::os::unix::fs::DirBuilderExt;
                    std::fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(dir)
                        .map_err(|e| format!("netns dir {}: {e}", dir.display()))?;
                    let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("netns dir {}: {e}", dir.display()))?;
                    check_private_dir(&meta).map_err(|e| format!("netns dir {}: {e}", dir.display()))?;
                }
                let _ = nix::mount::umount2(&f, nix::mount::MntFlags::MNT_DETACH);
                std::fs::write(&f, "").map_err(|e| format!("netns file: {e}"))?;
                nix::mount::mount(
                    Some(Path::new(&format!("/proc/{pid}/ns/net"))),
                    &f,
                    None::<&str>,
                    nix::mount::MsFlags::MS_BIND,
                    None::<&str>,
                )
                .map_err(|e| format!("bind netns: {e}"))?;
                cmd.args(["--runas", "0", "--netns"]).arg(&f);
                ns_file = Some(f);
            } else {
                cmd.arg(pid.to_string());
            }
            cmd
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            let mut helper = NetHelper { child: cmd.spawn().map_err(|e| format!("spawn pasta: {e}"))?, ns_file };
            let child = &mut helper.child;
            // pasta configures the namespace before it starts forwarding;
            // wait until the tap device has a default route (or pasta dies).
            let mut configured = false;
            for _ in 0..500 {
                if let Ok(Some(st)) = child.try_wait() {
                    let mut err = String::new();
                    if let Some(mut e) = child.stderr.take() {
                        use std::io::Read;
                        let _ = e.read_to_string(&mut err);
                    }
                    let err: Vec<&str> = err.lines().filter(|l| !l.contains("syslog")).collect();
                    return Err(format!("pasta exited ({st}): {}", err.join("; ")));
                }
                if netns_configured(pid) {
                    configured = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if !configured {
                let _ = child.kill();
                let _ = child.wait();
                return Err("pasta did not configure the container network".into());
            }
            // Keep stderr drained so pasta never blocks on a full pipe.
            if let Some(mut e) = child.stderr.take() {
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut e, &mut std::io::sink());
                });
            }
            Ok(helper)
        }
        UserNet::Slirp(bin) => {
            let sock = api_dir.join("slirp.sock");
            let _ = std::fs::remove_file(&sock);
            let mut child = Command::new(bin)
                .args(["--configure", "--mtu=65520", "--disable-host-loopback", "--api-socket"])
                .arg(&sock)
                .arg(pid.to_string())
                .arg("tap0")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("spawn slirp4netns: {e}"))?;
            let mut ok = false;
            for _ in 0..300 {
                if let Ok(Some(st)) = child.try_wait() {
                    return Err(format!("slirp4netns exited ({st})"));
                }
                if sock.exists() && netns_configured(pid) {
                    ok = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if !ok {
                let _ = child.kill();
                return Err("slirp4netns did not become ready".into());
            }
            let helper = NetHelper { child, ns_file: None };
            for p in ports {
                slirp_hostfwd(&sock, p)?;
            }
            Ok(helper)
        }
    }
}

#[cfg(target_os = "linux")]
fn slirp_hostfwd(sock: &Path, p: &PortMapping) -> Result<(), String> {
    use std::io::{Read, Write};
    let req = serde_json::json!({
        "execute": "add_hostfwd",
        "arguments": {
            "proto": if p.protocol == Protocol::Udp { "udp" } else { "tcp" },
            "host_addr": p.host_ip.clone().unwrap_or_else(|| "0.0.0.0".into()),
            "host_port": p.host_port,
            "guest_port": p.container_port,
        }
    });
    let mut s = std::os::unix::net::UnixStream::connect(sock).map_err(|e| format!("slirp api: {e}"))?;
    s.write_all(req.to_string().as_bytes()).map_err(|e| e.to_string())?;
    let _ = s.shutdown(std::net::Shutdown::Write);
    let mut resp = String::new();
    let _ = s.read_to_string(&mut resp);
    if resp.contains("error") {
        return Err(format!("slirp4netns port {p}: {resp}"));
    }
    Ok(())
}

/// True once the netns of `pid` has a non-loopback interface with a route.
#[cfg(target_os = "linux")]
/// True once the netns of `pid` has an IPv4 default route (pasta and
/// slirp4netns add one when done; a sandbox bridge link alone does not).
fn netns_configured(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/net/route"))
        .map(|r| has_default_route(&r))
        .unwrap_or(false)
}

fn has_default_route(route: &str) -> bool {
    route.lines().skip(1).any(|l| l.split_whitespace().nth(1) == Some("00000000"))
}

/// Set IFF_UP on `lo` in the current network namespace.
#[cfg(target_os = "linux")]
pub fn loopback_up() -> std::io::Result<()> {
    // SAFETY: plain socket/ioctl calls on a zeroed, correctly sized ifreq;
    // the fd is closed before returning.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut ifr: libc::ifreq = std::mem::zeroed();
        for (i, b) in b"lo\0".iter().enumerate() {
            ifr.ifr_name[i] = *b as libc::c_char;
        }
        let mut res = libc::ioctl(fd, libc::SIOCGIFFLAGS as _, &mut ifr);
        if res == 0 {
            ifr.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
            res = libc::ioctl(fd, libc::SIOCSIFFLAGS as _, &ifr);
        }
        let err = std::io::Error::last_os_error();
        libc::close(fd);
        if res != 0 {
            return Err(err);
        }
    }
    Ok(())
}

/// Ethernet + ARP payload announcing `ip` is at `mac` (gratuitous ARP).
fn garp_frame(mac: [u8; 6], ip: std::net::Ipv4Addr) -> [u8; 42] {
    let mut f = [0u8; 42];
    f[0..6].copy_from_slice(&[0xff; 6]);
    f[6..12].copy_from_slice(&mac);
    f[12..14].copy_from_slice(&0x0806u16.to_be_bytes());
    f[14..16].copy_from_slice(&1u16.to_be_bytes()); // Ethernet
    f[16..18].copy_from_slice(&0x0800u16.to_be_bytes()); // IPv4
    f[18] = 6;
    f[19] = 4;
    f[20..22].copy_from_slice(&1u16.to_be_bytes()); // request
    f[22..28].copy_from_slice(&mac);
    f[28..32].copy_from_slice(&ip.octets());
    f[38..42].copy_from_slice(&ip.octets());
    f
}

/// Broadcast a gratuitous ARP so peers replace a stale MAC for `ip`.
#[cfg(target_os = "linux")]
pub fn announce_ipv4(ifname: &str, ip: std::net::Ipv4Addr) -> std::io::Result<()> {
    let mac_s = std::fs::read_to_string(format!("/sys/class/net/{ifname}/address"))?;
    let parts: Vec<&str> = mac_s.trim().split(':').collect();
    if parts.len() != 6 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("bad mac for {ifname}")));
    }
    let mut mac = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        mac[i] = u8::from_str_radix(p, 16).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    }
    let frame = garp_frame(mac, ip);
    let ifindex = std::ffi::CString::new(ifname).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    // SAFETY: socket/bind/sendto on a newly created packet socket; closed below.
    unsafe {
        let fd = libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC, (libc::ETH_P_ARP as u16).to_be() as i32);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let idx = libc::if_nametoindex(ifindex.as_ptr());
        if idx == 0 {
            let err = std::io::Error::last_os_error();
            libc::close(fd);
            return Err(err);
        }
        let mut addr: libc::sockaddr_ll = std::mem::zeroed();
        addr.sll_family = libc::AF_PACKET as u16;
        addr.sll_protocol = (libc::ETH_P_ARP as u16).to_be();
        addr.sll_ifindex = idx as i32;
        addr.sll_halen = 6;
        addr.sll_addr[..6].copy_from_slice(&[0xff; 6]);
        let bind = libc::bind(fd, &addr as *const _ as *const libc::sockaddr, std::mem::size_of_val(&addr) as u32);
        let sent = if bind == 0 {
            libc::sendto(
                fd,
                frame.as_ptr() as *const libc::c_void,
                frame.len(),
                0,
                &addr as *const _ as *const libc::sockaddr,
                std::mem::size_of_val(&addr) as u32,
            )
        } else {
            -1
        };
        let err = std::io::Error::last_os_error();
        libc::close(fd);
        if sent < 0 {
            return Err(err);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        let h = hosts_file("web", &NetworkMode::Private, &[("db".into(), "127.0.0.1".into())], "");
        assert!(h.starts_with("127.0.0.1\tlocalhost"));
        assert!(h.contains("127.0.1.1\tweb\n"));
        assert!(h.ends_with("127.0.0.1\tdb\n"));
        let h = hosts_file("web", &NetworkMode::Host, &[], "10.0.0.1 myhost");
        assert!(h.starts_with("10.0.0.1 myhost\n127.0.1.1\tweb"));
    }

    #[test]
    fn default_route_detection() {
        let head = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n";
        let bridge = format!("{head}hnet0\t0000590A\t00000000\t0001\t0\t0\t0\t0000FFFF\n");
        assert!(!has_default_route(&bridge));
        let pasta = format!("{bridge}tap0\t00000000\t0202000A\t0003\t0\t0\t0\t00000000\n");
        assert!(has_default_route(&pasta));
    }

    #[test]
    fn garp_frame_announces_own_ip() {
        let mac = [0x02, 0x42, 10, 90, 70, 220];
        let ip = std::net::Ipv4Addr::new(10, 90, 70, 220);
        let f = garp_frame(mac, ip);
        assert_eq!(&f[0..6], &[0xff; 6]);
        assert_eq!(&f[6..12], &mac);
        assert_eq!(&f[12..14], &[0x08, 0x06]);
        assert_eq!(&f[22..28], &mac);
        assert_eq!(&f[28..32], &ip.octets());
        assert_eq!(&f[38..42], &ip.octets());
    }

    #[test]
    fn resolv() {
        let stub = "nameserver 127.0.0.53\noptions edns0 trust-ad\nsearch lan\n";
        let up = "nameserver 192.168.1.1\nnameserver 127.0.0.1\n";
        let r = resolv_conf(stub, Some(up), false);
        assert_eq!(r, "options edns0 trust-ad\nsearch lan\nnameserver 192.168.1.1\n");
        assert_eq!(resolv_conf(stub, None, false), "options edns0 trust-ad\nsearch lan\nnameserver 8.8.8.8\nnameserver 1.1.1.1\n");
        // Host networking can use the stub directly.
        assert!(resolv_conf(stub, None, true).contains("127.0.0.53"));
        assert_eq!(resolv_conf("nameserver 9.9.9.9\n", None, false), "nameserver 9.9.9.9\n");
    }

    #[test]
    fn resolv_overrides() {
        let base = "options edns0\nsearch lan\nnameserver 192.168.1.1\n";
        assert_eq!(with_overrides(base, &[], &[], &[]), base);
        let embedded = with_overrides(base, &["10.89.0.1".into()], &[], &[]);
        assert_eq!(embedded, "options edns0\nsearch lan\nnameserver 10.89.0.1\n");
        let all = with_overrides(base, &["9.9.9.9".into()], &["a.test".into(), "b".into()], &["ndots:2".into()]);
        assert_eq!(all, "search a.test b\noptions ndots:2\nnameserver 9.9.9.9\n");
    }

    #[test]
    fn pasta_netns_file_is_apparmor_readable() {
        let f = pasta_netns_file(Path::new("/var/lib/hullr/containers/abc"));
        assert_eq!(f, Path::new("/tmp/hullr-netns/abc"));
    }

    #[test]
    fn private_dir_check_rejects_unsafe_dirs() {
        use std::os::unix::fs::PermissionsExt;
        let td = tempfile::tempdir().unwrap();
        let dir = td.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let root = unsafe { libc::geteuid() } == 0;
        assert_eq!(check_private_dir(&std::fs::symlink_metadata(&dir).unwrap()).is_ok(), root);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(check_private_dir(&std::fs::symlink_metadata(&dir).unwrap()).is_err());
        let link = td.path().join("l");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(check_private_dir(&std::fs::symlink_metadata(&link).unwrap()).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn helper_drop_does_not_wait_forever_when_sigterm_is_ignored() {
        let child = std::process::Command::new("sh")
            .args(["-c", "trap '' TERM; while :; do sleep 60; done"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let t = std::time::Instant::now();
        drop(NetHelper { child, ns_file: None });
        assert!(t.elapsed() < std::time::Duration::from_secs(4), "drop blocked on the helper");
        assert!(!crate::state::is_pid_alive(pid), "helper pid {pid} still alive");
    }

    #[test]
    fn pasta_ports() {
        let ports = vec![
            PortMapping::parse("8080:80").unwrap(),
            PortMapping::parse("127.0.0.1:5353:53/udp").unwrap(),
            PortMapping::parse("9000:9000").unwrap(),
        ];
        assert_eq!(
            pasta_port_args(&ports),
            ["-t", "8080:80,9000:9000", "-u", "127.0.0.1/5353:53", "-T", "none", "-U", "none"]
        );
        assert_eq!(pasta_port_args(&[])[..4], ["-t", "none", "-u", "none"]);
    }
}
