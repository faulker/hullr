//! Fixtures shared by unit tests.

use hullr_core::*;

pub fn platform() -> Platform {
    Platform::new("linux", "arm64", Some("v8"))
}

pub fn container(name: &str, state: ContainerState) -> ContainerInfo {
    ContainerInfo {
        id: format!("{:0<64}", format!("{:x}", name.bytes().map(u64::from).sum::<u64>() * 7919)),
        name: name.into(),
        image: "nginx:latest".into(),
        image_id: "sha256:abc".into(),
        command: vec!["nginx".into()],
        created: 1_700_000_000,
        state,
        exit_code: if state == ContainerState::Exited { Some(0) } else { None },
        pid: None,
        started_at: Some(1_700_000_000),
        finished_at: Some(1_700_000_100),
        health: None,
        platform: platform(),
        spec: ContainerSpec {
            image: "nginx:latest".into(),
            ports: vec![PortMapping::parse("8080:80").unwrap()],
            ..Default::default()
        },
    }
}

pub fn image(tag: &str) -> ImageInfo {
    ImageInfo {
        id: format!("sha256:{:0<64}", tag.len()),
        repo_tags: vec![tag.into()],
        size: 142_000_000,
        created: 1_700_000_000,
        platform: platform(),
        config: ImageConfig::default(),
    }
}

pub fn volume(name: &str) -> VolumeInfo {
    VolumeInfo { name: name.into(), path: format!("/data/{name}").into(), created: 1_700_000_000, labels: Default::default() }
}

/// A running network with DNS (leases, aliases, every record kind, stats) and a stopped internal one.
pub fn sample_networks() -> Vec<NetworkInfo> {
    let member = |name: &str, ip: &str, running: bool, aliases: &[&str]| NetworkMember {
        id: format!("{name:0<64}"),
        name: name.into(),
        ip: Some(ip.into()),
        running,
        hostname: name.into(),
        aliases: aliases.iter().map(|s| s.to_string()).collect(),
        dns: vec![],
    };
    let rec = |name: &str, ip: &str, container: &str, kind| DnsRecord { name: name.into(), ip: ip.into(), container: container.into(), kind };
    let mut web = member("shop-web-1", "10.89.0.2", true, &["web"]);
    web.dns = vec!["9.9.9.9".into()];
    vec![
        NetworkInfo {
            name: "shop_default".into(),
            subnet: "10.89.0.0/16".into(),
            running: true,
            containers: vec![web, member("shop-db-1", "10.89.0.3", true, &["db", "postgres"])],
            gateway: "10.89.0.1".into(),
            dns: true,
            internal: false,
            configured: true,
            upstreams: vec!["1.1.1.1".into()],
            search: vec!["shop.local".into()],
            labels: [("com.docker.compose.project".to_string(), "shop".to_string())].into(),
            records: vec![
                rec("shop-web-1", "10.89.0.2", "shop-web-1", DnsRecordKind::Name),
                rec("web", "10.89.0.2", "shop-web-1", DnsRecordKind::Alias),
                rec("sidecar", "10.89.0.3", "shop-db-1", DnsRecordKind::Joined),
            ],
            stats: Some(DnsStats { answered: 12, forwarded: 5, failed: 1 }),
        },
        NetworkInfo {
            name: "backend".into(),
            subnet: "10.90.0.0/16".into(),
            running: false,
            gateway: "10.90.0.1".into(),
            internal: true,
            configured: true,
            ..Default::default()
        },
    ]
}
