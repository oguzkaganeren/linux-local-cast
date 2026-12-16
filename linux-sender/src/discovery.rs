use crate::protocol::{DiscoveryProbe, ReceiverBeacon, DISCOVERY_PORT, MULTICAST_ADDR};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::process::Command;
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
    let clean = s.trim().trim_start_matches('v');
    let mut parts = clean.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch_raw = parts.next().unwrap_or("0");
    let patch = patch_raw
        .split('-')
        .next()
        .unwrap_or("0")
        .parse()
        .ok()?;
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

fn spawn_receiver_loop(
    sock: Arc<UdpSocket>,
    devices: Arc<Mutex<HashMap<String, DiscoveredDevice>>>,
    label: &'static str,
) {
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match sock.recv_from(&mut buf) {
                Ok((len, src_addr)) => {
                    if let Ok(text) = std::str::from_utf8(&buf[..len]) {
                        if let Ok(beacon) = serde_json::from_str::<ReceiverBeacon>(text) {
                            if beacon.msg_type == "localcast_receiver" {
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
                                    map.insert(beacon.id, dev);
                                }
                            }
                        }
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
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

/// Discovers IPv4 subnet broadcast addresses (e.g., 192.168.1.255) from `ip -4 -o addr show`.
fn get_interface_broadcast_addrs() -> Vec<Ipv4Addr> {
    let mut addrs = Vec::new();
    let Ok(output) = Command::new("ip").args(["-4", "-o", "addr", "show"]).output() else {
        return addrs;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if let Some(ifname) = tokens.get(1) {
            if is_virtual_interface(ifname) {
                continue;
            }
        }
        for w in tokens.windows(2) {
            if w[0] == "brd" {
                if let Ok(ip) = w[1].parse::<Ipv4Addr>() {
                    if !addrs.contains(&ip) {
                        addrs.push(ip);
                    }
                }
            }
        }
    }
    addrs
}

pub(crate) fn get_local_ipv4_addrs() -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    let Ok(output) = Command::new("ip").args(["-4", "-o", "addr", "show"]).output() else {
        return ips;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if let Some(ifname) = tokens.get(1) {
            if is_virtual_interface(ifname) {
                continue;
            }
        }
        for w in tokens.windows(2) {
            if w[0] == "inet" {
                if let Some(ip_str) = w[1].split('/').next() {
                    if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                        if !ip.is_loopback() && !ip.is_link_local() && !ips.contains(&ip) {
                            ips.push(ip);
                        }
                    }
                }
            }
        }
    }
    ips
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
                codecs: vec!["h264".to_string(), "h265".to_string(), "h265_10bit".to_string(), "av1".to_string()],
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
}
