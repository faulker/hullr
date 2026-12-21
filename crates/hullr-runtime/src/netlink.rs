//! Minimal rtnetlink client: just enough to build a compose network (a
//! bridge in the sandbox, one veth pair per container, an IPv4 address).
//! Every call acts on the caller's current network namespace.

use hullr_core::Result;
use std::net::Ipv4Addr;

const RTM_NEWLINK: u16 = 16;
const RTM_DELLINK: u16 = 17;
const RTM_NEWADDR: u16 = 20;
const NLMSG_ERROR: u16 = 2;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_ACK: u16 = 0x4;
const NLM_F_REPLACE: u16 = 0x100;
const NLM_F_EXCL: u16 = 0x200;
const NLM_F_CREATE: u16 = 0x400;
const IFLA_ADDRESS: u16 = 1;
const IFLA_IFNAME: u16 = 3;
const IFLA_MASTER: u16 = 10;
const IFLA_LINKINFO: u16 = 18;
const IFLA_NET_NS_FD: u16 = 28;
const IFLA_INFO_KIND: u16 = 1;
const IFLA_INFO_DATA: u16 = 2;
const VETH_INFO_PEER: u16 = 1;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const AF_INET: u8 = 2;
const IFF_UP: u32 = 1;

/// One netlink request being assembled.
struct Msg {
    buf: Vec<u8>,
}

impl Msg {
    /// Header for a request of `ty` with `flags` (REQUEST|ACK always set).
    fn new(ty: u16, flags: u16) -> Self {
        let mut buf = vec![0u8; 16];
        buf[4..6].copy_from_slice(&ty.to_ne_bytes());
        buf[6..8].copy_from_slice(&(flags | NLM_F_REQUEST | NLM_F_ACK).to_ne_bytes());
        buf[8..12].copy_from_slice(&1u32.to_ne_bytes());
        Self { buf }
    }

    fn align(&mut self) {
        while self.buf.len() % 4 != 0 {
            self.buf.push(0);
        }
    }

    fn raw(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
        self.align();
    }

    fn attr(&mut self, ty: u16, data: &[u8]) {
        self.buf.extend_from_slice(&((4 + data.len()) as u16).to_ne_bytes());
        self.buf.extend_from_slice(&ty.to_ne_bytes());
        self.raw(data);
    }

    fn attr_str(&mut self, ty: u16, s: &str) {
        let mut d = s.as_bytes().to_vec();
        d.push(0);
        self.attr(ty, &d);
    }

    /// Open a nested attribute; close it with `end`.
    fn nest(&mut self, ty: u16) -> usize {
        let at = self.buf.len();
        self.buf.extend_from_slice(&[0, 0]);
        self.buf.extend_from_slice(&ty.to_ne_bytes());
        at
    }

    fn end(&mut self, at: usize) {
        let len = (self.buf.len() - at) as u16;
        self.buf[at..at + 2].copy_from_slice(&len.to_ne_bytes());
    }

    fn finish(mut self) -> Vec<u8> {
        let len = self.buf.len() as u32;
        self.buf[0..4].copy_from_slice(&len.to_ne_bytes());
        self.buf
    }
}

/// `struct ifinfomsg` (family unspec).
fn ifinfo(index: i32, flags: u32, change: u32) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[4..8].copy_from_slice(&index.to_ne_bytes());
    b[8..12].copy_from_slice(&flags.to_ne_bytes());
    b[12..16].copy_from_slice(&change.to_ne_bytes());
    b
}

fn bridge_msg(name: &str) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWLINK, NLM_F_CREATE | NLM_F_EXCL);
    m.raw(&ifinfo(0, 0, 0));
    m.attr_str(IFLA_IFNAME, name);
    let li = m.nest(IFLA_LINKINFO);
    m.attr_str(IFLA_INFO_KIND, "bridge");
    m.end(li);
    m.finish()
}

fn veth_msg(host: &str, peer: &str, peer_netns_fd: i32) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWLINK, NLM_F_CREATE | NLM_F_EXCL);
    m.raw(&ifinfo(0, 0, 0));
    m.attr_str(IFLA_IFNAME, host);
    let li = m.nest(IFLA_LINKINFO);
    m.attr_str(IFLA_INFO_KIND, "veth");
    let data = m.nest(IFLA_INFO_DATA);
    let p = m.nest(VETH_INFO_PEER);
    m.raw(&ifinfo(0, 0, 0));
    m.attr_str(IFLA_IFNAME, peer);
    m.attr(IFLA_NET_NS_FD, &(peer_netns_fd as u32).to_ne_bytes());
    m.end(p);
    m.end(data);
    m.end(li);
    m.finish()
}

fn link_set_msg(index: i32, master: Option<i32>, up: bool) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWLINK, 0);
    m.raw(&ifinfo(index, if up { IFF_UP } else { 0 }, IFF_UP));
    if let Some(mi) = master {
        m.attr(IFLA_MASTER, &(mi as u32).to_ne_bytes());
    }
    m.finish()
}

fn link_del_msg(index: i32) -> Vec<u8> {
    let mut m = Msg::new(RTM_DELLINK, 0);
    m.raw(&ifinfo(index, 0, 0));
    m.finish()
}

fn addr_msg(index: i32, ip: Ipv4Addr, prefix: u8) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWADDR, NLM_F_CREATE | NLM_F_REPLACE);
    // struct ifaddrmsg: family, prefixlen, flags, scope, index.
    let mut ifa = [0u8; 8];
    ifa[0] = AF_INET;
    ifa[1] = prefix;
    ifa[4..8].copy_from_slice(&(index as u32).to_ne_bytes());
    m.raw(&ifa);
    m.attr(IFA_LOCAL, &ip.octets());
    m.attr(IFA_ADDRESS, &ip.octets());
    m.finish()
}

fn nl_err(what: &str, e: std::io::Error) -> hullr_core::Error {
    let hint = match e.raw_os_error() {
        Some(libc::EOPNOTSUPP) => " (is the kernel's veth/bridge support loaded? try `modprobe veth bridge`)",
        Some(libc::EPERM) => " (needs CAP_NET_ADMIN)",
        _ => "",
    };
    hullr_core::Error::Runtime(format!("{what}: {e}{hint}"))
}

/// Interface index of `name` in the current netns, if it exists.
fn index(name: &str) -> Option<i32> {
    let c = std::ffi::CString::new(name).ok()?;
    // SAFETY: valid NUL-terminated string.
    let i = unsafe { libc::if_nametoindex(c.as_ptr()) };
    (i != 0).then_some(i as i32)
}

fn index_or_err(name: &str) -> Result<i32> {
    index(name).ok_or_else(|| hullr_core::Error::Runtime(format!("no network interface '{name}'")))
}

/// Send one request and wait for its ack.
#[cfg(target_os = "linux")]
fn request(msg: &[u8]) -> std::io::Result<()> {
    use std::io::Error;
    // SAFETY: plain socket calls on a fd we own and close; buffers are valid
    // for the lengths passed.
    unsafe {
        let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE);
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        let mut sa: libc::sockaddr_nl = std::mem::zeroed();
        sa.nl_family = libc::AF_NETLINK as u16;
        let sent = libc::sendto(
            fd,
            msg.as_ptr().cast(),
            msg.len(),
            0,
            (&sa as *const libc::sockaddr_nl).cast(),
            std::mem::size_of::<libc::sockaddr_nl>() as u32,
        );
        if sent < 0 {
            let e = Error::last_os_error();
            libc::close(fd);
            return Err(e);
        }
        let mut buf = [0u8; 4096];
        let n = libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0);
        let e = Error::last_os_error();
        libc::close(fd);
        if n < 0 {
            return Err(e);
        }
        parse_ack(&buf[..n as usize])
    }
}

#[cfg(not(target_os = "linux"))]
fn request(_msg: &[u8]) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

/// The errno in a netlink ack (0 means success).
fn parse_ack(b: &[u8]) -> std::io::Result<()> {
    if b.len() < 20 || u16::from_ne_bytes([b[4], b[5]]) != NLMSG_ERROR {
        return Err(std::io::Error::other("unexpected netlink reply"));
    }
    match i32::from_ne_bytes([b[16], b[17], b[18], b[19]]) {
        0 => Ok(()),
        e => Err(std::io::Error::from_raw_os_error(-e)),
    }
}

/// Create bridge `name` (no error if it already exists).
pub fn bridge_add(name: &str) -> Result<()> {
    match request(&bridge_msg(name)) {
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
        r => r.map_err(|e| nl_err(&format!("create bridge {name}"), e)),
    }
}

/// Create a veth pair: `host` here, `peer` directly in the netns `peer_netns_fd`.
pub fn veth_add(host: &str, peer: &str, peer_netns_fd: i32) -> Result<()> {
    request(&veth_msg(host, peer, peer_netns_fd)).map_err(|e| nl_err(&format!("create veth {host}"), e))
}

/// Set `name` up or down, optionally enslaving it to bridge `master`.
pub fn link_set(name: &str, master: Option<&str>, up: bool) -> Result<()> {
    let i = index_or_err(name)?;
    let m = master.map(index_or_err).transpose()?;
    request(&link_set_msg(i, m, up)).map_err(|e| nl_err(&format!("configure {name}"), e))
}

/// Delete link `name` if it exists.
pub fn link_del(name: &str) -> Result<()> {
    let Some(i) = index(name) else { return Ok(()) };
    match request(&link_del_msg(i)) {
        Err(e) if e.raw_os_error() == Some(libc::ENODEV) => Ok(()),
        r => r.map_err(|e| nl_err(&format!("delete {name}"), e)),
    }
}

/// Assign `ip/prefix` to `name`.
pub fn addr_add_v4(name: &str, ip: Ipv4Addr, prefix: u8) -> Result<()> {
    let i = index_or_err(name)?;
    request(&addr_msg(i, ip, prefix)).map_err(|e| nl_err(&format!("add {ip}/{prefix} to {name}"), e))
}

/// Set the Ethernet address of `name`. The link should be down.
pub fn link_set_mac(name: &str, mac: [u8; 6]) -> Result<()> {
    let i = index_or_err(name)?;
    request(&link_set_mac_msg(i, mac)).map_err(|e| nl_err(&format!("set mac on {name}"), e))
}

fn link_set_mac_msg(index: i32, mac: [u8; 6]) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWLINK, 0);
    m.raw(&ifinfo(index, 0, 0));
    m.attr(IFLA_ADDRESS, &mac);
    m.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16_at(b: &[u8], i: usize) -> u16 {
        u16::from_ne_bytes([b[i], b[i + 1]])
    }

    #[test]
    fn header_and_alignment() {
        let b = bridge_msg("hullr0");
        assert_eq!(b.len() % 4, 0);
        assert_eq!(u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as usize, b.len());
        assert_eq!(u16_at(&b, 4), RTM_NEWLINK);
        assert_eq!(u16_at(&b, 6), NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL);
        // IFLA_IFNAME right after the 16-byte header and 16-byte ifinfomsg.
        assert_eq!((u16_at(&b, 32), u16_at(&b, 34)), (4 + 7, IFLA_IFNAME));
        assert_eq!(&b[36..43], b"hullr0\0");
        // IFLA_LINKINFO { IFLA_INFO_KIND "bridge\0" }.
        assert_eq!((u16_at(&b, 44), u16_at(&b, 46)), (4 + 4 + 7 + 1, IFLA_LINKINFO));
        assert_eq!((u16_at(&b, 48), u16_at(&b, 50)), (4 + 7, IFLA_INFO_KIND));
        assert_eq!(&b[52..59], b"bridge\0");
    }

    #[test]
    fn veth_nests_peer_with_netns_fd() {
        let b = veth_msg("vh12345678", "hnet0", 7);
        assert_eq!(u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as usize, b.len());
        let fd = 7u32.to_ne_bytes();
        let pos = b.windows(4).rposition(|w| w == fd).unwrap();
        assert_eq!(u16_at(&b, pos - 2), IFLA_NET_NS_FD);
        assert!(b.windows(6).any(|w| w == b"hnet0\0"));
        // Nested lengths cover through the end of the message.
        let li = b.windows(2).position(|w| u16::from_ne_bytes([w[0], w[1]]) == IFLA_LINKINFO).unwrap() - 2;
        assert_eq!(li + u16_at(&b, li) as usize, b.len());
    }

    #[test]
    fn addr_and_ack() {
        let b = addr_msg(3, Ipv4Addr::new(10, 89, 1, 2), 16);
        assert_eq!(u16_at(&b, 4), RTM_NEWADDR);
        assert_eq!((b[16], b[17]), (AF_INET, 16));
        assert_eq!(u32::from_ne_bytes([b[20], b[21], b[22], b[23]]), 3);
        assert_eq!(&b[28..32], &[10, 89, 1, 2]);
        let mut ack = vec![0u8; 36];
        ack[4..6].copy_from_slice(&NLMSG_ERROR.to_ne_bytes());
        assert!(parse_ack(&ack).is_ok());
        ack[16..20].copy_from_slice(&(-libc::EEXIST).to_ne_bytes());
        assert_eq!(parse_ack(&ack).unwrap_err().raw_os_error(), Some(libc::EEXIST));
    }

    #[test]
    fn link_set_mac_carries_address() {
        let mac = [0x02, 0x42, 10, 90, 70, 220];
        let b = link_set_mac_msg(5, mac);
        assert_eq!(u16_at(&b, 4), RTM_NEWLINK);
        assert_eq!(u32::from_ne_bytes([b[20], b[21], b[22], b[23]]), 5);
        assert_eq!((u16_at(&b, 32), u16_at(&b, 34)), (4 + 6, IFLA_ADDRESS));
        assert_eq!(&b[36..42], &mac);
    }
}
