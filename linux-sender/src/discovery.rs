use crate::protocol::{DiscoveryProbe, ReceiverBeacon, DISCOVERY_PORT, MULTICAST_ADDR};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct DiscoveredDevice {
    #[allow(dead_code)]
    pub id: String,
    pub name: String,
    pub model: String,
    pub ip: String,
    pub stream_port: u16,
    pub width: u32,
    pub height: u32,
    pub codecs: Vec<String>,
    pub audio_codecs: Vec<String>,
    pub pin_required: bool,
    pub app_version: String,
    pub last_seen: Instant,
}

impl DiscoveredDevice {
    pub fn supports_av1(&self) -> bool {
        self.codecs
            .iter()
            .any(|c| c.eq_ignore_ascii_case("av1") || c.eq_ignore_ascii_case("av01"))
    }

    pub fn supports_hdr10(&self) -> bool {
        self.codecs.iter().any(|c| c.eq_ignore_ascii_case("hdr10"))
    }

    pub fn supports_h265(&self) -> bool {
        self.codecs
            .iter()
            .any(|c| c.eq_ignore_ascii_case("h265") || c.eq_ignore_ascii_case("hevc"))
    }

    pub fn supports_h265_10bit(&self) -> bool {
        self.codecs
            .iter()
            .any(|c| c.eq_ignore_ascii_case("h265_10bit"))
    }

    pub fn supports_opus(&self) -> bool {
        self.audio_codecs
            .iter()
            .any(|c| c.eq_ignore_ascii_case("opus"))
    }

    pub fn needs_update(&self, local_version: &str) -> bool {
        let remote = self.app_version.trim();
        if remote.is_empty() {
            return false;
        }
        parse_semver(remote)
            .zip(parse_semver(local_version))
            .map(|(r, l)| r < l)
            .unwrap_or(false)
    }
}

fn parse_semver(s: &str) -> Option<(u32, u32, u32)> {
    let trimmed = s.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let core = without_v.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = match parts.next() {
        Some(p) => p.parse().ok()?,
        None => 0,
    };
    let patch = match parts.next() {
        Some(p) => p.parse().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub struct DiscoveryManager {
    devices: Arc<Mutex<HashMap<String, DiscoveredDevice>>>,
    probe_socket: Option<Arc<UdpSocket>>,
}

impl DiscoveryManager {
    pub fn start() -> Self {
        let devices = Arc::new(Mutex::new(HashMap::new()));

        // 1. Dedicated ephemeral-port probe socket (receives direct unicast replies
        //    without SO_REUSEPORT conflicts or stateful firewall drops)
        let probe_socket = match create_probe_socket() {
            Ok(s) => Some(Arc::new(s)),
            Err(e) => {
                log::error!("Failed to create UDP probe socket: {}", e);
                None
            }
        };

        if let Some(sock) = probe_socket.clone() {
            spawn_receiver_loop(sock, devices.clone(), "probe");
        }

        // 2. Optional passive beacon listener on UDP 53318 + multicast group so periodic
        //    1.5s TV beacons are received immediately without waiting for active probes.
        match create_passive_beacon_socket() {
            Ok(sock) => spawn_receiver_loop(Arc::new(sock), devices.clone(), "beacon"),
            Err(e) => log::debug!(
                "Passive discovery listener on UDP {} unavailable: {}",
                DISCOVERY_PORT,
                e
            ),
        }

        let mgr = Self {
            devices,
            probe_socket,
        };
        mgr.send_probe();
        mgr
    }

    /// Sends broadcast/multicast/localhost probes without doing a 254-host unicast sweep.
    pub fn send_light_probe(&self) {
        let Some(sock) = &self.probe_socket else {
            return;
        };
        let Ok(payload) = serde_json::to_vec(&DiscoveryProbe::new()) else {
            return;
        };

        // 1. Localhost (for --test-receiver on the same PC)
        let _ = sock.send_to(
            &payload,
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, DISCOVERY_PORT),
        );

        // 2. Global broadcast
        let _ = sock.send_to(
            &payload,
            SocketAddrV4::new(Ipv4Addr::BROADCAST, DISCOVERY_PORT),
        );

        // 3. Multicast group
        if let Ok(mcast_ip) = MULTICAST_ADDR.parse::<Ipv4Addr>() {
            let _ = sock.send_to(&payload, SocketAddrV4::new(mcast_ip, DISCOVERY_PORT));
        }

        // 4. Interface-specific subnet broadcasts (e.g., 192.168.1.255)
        for bcast_ip in get_interface_broadcast_addrs() {
            let _ = sock.send_to(&payload, SocketAddrV4::new(bcast_ip, DISCOVERY_PORT));
        }
    }

    /// Sends light probes plus a one-shot direct unicast UDP sweep across local physical /24 subnets.
    /// Intended for startup and explicit user "Scan TVs" clicks.
    pub fn send_probe(&self) {
        self.send_light_probe();
        let Some(sock) = &self.probe_socket else {
            return;
        };
        let Ok(payload) = serde_json::to_vec(&DiscoveryProbe::new()) else {
            return;
        };

        // 5. Direct unicast UDP sweep across local /24 subnets.
        //    Many Wi-Fi routers & Android TV chipsets drop UDP broadcast/multicast packets,
        //    but always deliver direct unicast UDP probes (~10 KB total, <5ms).
        let sock_clone = sock.clone();
        thread::spawn(move || {
            let local_ips = get_local_ipv4_addrs();
            let mut seen_prefixes = std::collections::HashSet::new();
            for ip in &local_ips {
                let o = ip.octets();
                if seen_prefixes.insert((o[0], o[1], o[2])) {
                    for host in 1u8..=254u8 {
                        let target = Ipv4Addr::new(o[0], o[1], o[2], host);
                        if !local_ips.contains(&target) {
                            let _ = sock_clone
                                .send_to(&payload, SocketAddrV4::new(target, DISCOVERY_PORT));
                        }
                    }
                }
            }
        });
    }

    pub fn list_devices(&self) -> Vec<DiscoveredDevice> {
        let mut list: Vec<DiscoveredDevice> = self
            .devices
            .lock()
            .map(|map| {
                map.values()
                    .filter(|d| d.last_seen.elapsed() < Duration::from_secs(10))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }
}

const MAX_DISCOVERED_DEVICES: usize = 64;

fn spawn_receiver_loop(
    sock: Arc<UdpSocket>,
    devices: Arc<Mutex<HashMap<String, DiscoveredDevice>>>,
    label: &'static str,
) {
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut last_prune = Instant::now();
        loop {
            match sock.recv_from(&mut buf) {
                Ok((len, src_addr)) => {
                    if let Ok(text) = std::str::from_utf8(&buf[..len]) {
                        if let Ok(beacon) = serde_json::from_str::<ReceiverBeacon>(text) {
                            if beacon.msg_type == "localcast_receiver"
                                && !beacon.id.trim().is_empty()
                                && beacon.stream_port > 0
                            {
                                let ip = src_addr.ip().to_string();
                                let dev = DiscoveredDevice {
                                    id: beacon.id.clone(),
                                    name: beacon.name,
                                    model: beacon.model,
                                    ip,
                                    stream_port: beacon.stream_port,
                                    width: beacon.width,
                                    height: beacon.height,
                                    codecs: beacon.codecs,
                                    audio_codecs: beacon.audio_codecs,
                                    pin_required: beacon.pin_required,
                                    app_version: beacon.app_version,
                                    last_seen: Instant::now(),
                                };
                                if let Ok(mut map) = devices.lock() {
                                    if map.contains_key(&beacon.id)
                                        || map.len() < MAX_DISCOVERED_DEVICES
                                    {
                                        map.insert(beacon.id, dev);
                                    }
                                }
                            }
                        }
                    }
                    if last_prune.elapsed() >= Duration::from_secs(2) {
                        last_prune = Instant::now();
                        if let Ok(mut map) = devices.lock() {
                            map.retain(|_, d| d.last_seen.elapsed() < Duration::from_secs(10));
                        }
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    last_prune = Instant::now();
                    if let Ok(mut map) = devices.lock() {
                        map.retain(|_, d| d.last_seen.elapsed() < Duration::from_secs(10));
                    }
                }
                Err(e) => {
                    log::warn!("Discovery ({}) recv error: {}", label, e);
                    thread::sleep(Duration::from_millis(200));
                }
            }
        }
    });
}

fn create_passive_beacon_socket() -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    let _ = socket.set_reuse_port(true);
    let _ = socket.set_broadcast(true);
    let addr = SocketAddr::from(([0, 0, 0, 0], DISCOVERY_PORT));
    socket.bind(&addr.into())?;

    let std_sock: UdpSocket = socket.into();
    if let Ok(mcast) = MULTICAST_ADDR.parse::<Ipv4Addr>() {
        let _ = std_sock.join_multicast_v4(&mcast, &Ipv4Addr::UNSPECIFIED);
    }
    std_sock.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(std_sock)
}

fn create_probe_socket() -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_broadcast(true)?;
    let _ = socket.set_multicast_loop_v4(true);
    let addr = SocketAddr::from(([0, 0, 0, 0], 0));
    socket.bind(&addr.into())?;

    let std_sock: UdpSocket = socket.into();
    std_sock.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(std_sock)
}

/// Returns true for virtual, container, or VPN interfaces that should not be LAN-swept.
fn is_virtual_interface(ifname: &str) -> bool {
    const IGNORED_PREFIXES: &[&str] = &[
        "lo",
        "docker",
        "br-",
        "veth",
        "virbr",
        "wg",
        "tailscale",
        "tun",
        "tap",
        "cni",
        "flannel",
        "podman",
        "zt",
    ];
    IGNORED_PREFIXES.iter().any(|p| ifname.starts_with(p))
}

/// Enumerates active non-virtual IPv4 addresses and their subnet broadcast addresses via `getifaddrs`.
fn enumerate_ipv4_interfaces() -> (Vec<Ipv4Addr>, Vec<Ipv4Addr>) {
    let mut ips = Vec::new();
    let mut brds = Vec::new();
    #[cfg(unix)]
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 || ifap.is_null() {
            return (ips, brds);
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = &*cur;
            let flags = ifa.ifa_flags as i32;
            let is_up = (flags & libc::IFF_UP) != 0 && (flags & libc::IFF_RUNNING) != 0;
            if is_up && !ifa.ifa_name.is_null() && !ifa.ifa_addr.is_null() {
                if let Ok(ifname) = std::ffi::CStr::from_ptr(ifa.ifa_name).to_str() {
                    if !is_virtual_interface(ifname)
                        && (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET
                    {
                        let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                        let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                        if !ip.is_loopback() && !ip.is_link_local() && !ips.contains(&ip) {
                            ips.push(ip);
                        }
                        if (flags & libc::IFF_BROADCAST) != 0 && !ifa.ifa_ifu.is_null() {
                            let bsin = &*(ifa.ifa_ifu as *const libc::sockaddr_in);
                            let brd = Ipv4Addr::from(u32::from_be(bsin.sin_addr.s_addr));
                            if !brd.is_unspecified() && !brds.contains(&brd) {
                                brds.push(brd);
                            }
                        } else if !ifa.ifa_netmask.is_null() {
                            let msin = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                            let mask = u32::from_be(msin.sin_addr.s_addr);
                            let brd = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr) | !mask);
                            if !brd.is_unspecified() && !brds.contains(&brd) {
                                brds.push(brd);
                            }
                        }
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(ifap);
    }
    (ips, brds)
}

/// Discovers IPv4 subnet broadcast addresses (e.g., 192.168.1.255) without spawning subprocesses.
fn get_interface_broadcast_addrs() -> Vec<Ipv4Addr> {
    enumerate_ipv4_interfaces().1
}

pub(crate) fn get_local_ipv4_addrs() -> Vec<Ipv4Addr> {
    enumerate_ipv4_interfaces().0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{PROTOCOL_VERSION, STREAM_PORT};

    #[test]
    fn discovers_local_receiver_via_probe() {
        // Simulate --test-receiver bound to DISCOVERY_PORT
        let rx_sock = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)).expect("bind test receiver");
        rx_sock
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();

        let responder = thread::spawn(move || {
            let mut buf = [0u8; 2048];
            let beacon = ReceiverBeacon {
                msg_type: "localcast_receiver".to_string(),
                version: PROTOCOL_VERSION,
                id: "test-tv-id".to_string(),
                name: "Test TV".to_string(),
                model: "Sim".to_string(),
                stream_port: STREAM_PORT,
                width: 1920,
                height: 1080,
                codecs: vec![
                    "h264".to_string(),
                    "h265".to_string(),
                    "h265_10bit".to_string(),
                    "av1".to_string(),
                ],
                audio_codecs: vec!["pcm_s16le".to_string(), "opus".to_string()],
                pin_required: false,
                app_version: "1.0.3".to_string(),
            };
            let reply = serde_json::to_vec(&beacon).unwrap();
            if let Ok((len, src)) = rx_sock.recv_from(&mut buf) {
                let text = std::str::from_utf8(&buf[..len]).unwrap_or("");
                if text.contains("localcast_discover") {
                    let _ = rx_sock.send_to(&reply, src);
                }
            }
        });

        let mgr = DiscoveryManager::start();
        let mut found = Vec::new();
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(50));
            found = mgr.list_devices();
            if !found.is_empty() {
                break;
            }
            mgr.send_probe();
        }
        let _ = responder.join();

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Test TV");
    }

    #[test]
    fn parse_semver_handles_prefixes_prerelease_and_build_metadata() {
        assert_eq!(parse_semver("2.1.1"), Some((2, 1, 1)));
        assert_eq!(parse_semver("v2.1.1"), Some((2, 1, 1)));
        assert_eq!(parse_semver("V2.1.1+build42"), Some((2, 1, 1)));
        assert_eq!(parse_semver("2.1.0-rc1+99"), Some((2, 1, 0)));
        assert_eq!(parse_semver("2.1-rc1"), Some((2, 1, 0)));
        assert_eq!(parse_semver("2.1"), Some((2, 1, 0)));
        assert_eq!(parse_semver("vv2.1.1"), None);
        assert_eq!(parse_semver("2.1.1.4"), None);
        assert_eq!(parse_semver("invalid"), None);
    }

    #[test]
    fn virtual_interface_filter_distinguishes_lan_and_virtual_nics() {
        assert!(is_virtual_interface("lo"));
        assert!(is_virtual_interface("docker0"));
        assert!(is_virtual_interface("tailscale0"));
        assert!(is_virtual_interface("wg0"));
        assert!(!is_virtual_interface("eth0"));
        assert!(!is_virtual_interface("wlan0"));
        assert!(!is_virtual_interface("enp4s0"));
    }
}
