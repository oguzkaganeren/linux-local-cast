use crate::i18n::AdbStatus;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct AdbDevice {
    pub ip: String,
    pub port: u16,
    pub label: String,
}

#[derive(Debug, Clone, Default)]
pub struct AdbInstallState {
    pub in_progress: bool,
    pub scanning: bool,
    pub discovered: Vec<AdbDevice>,
    pub has_scanned: bool,
    pub status: Option<AdbStatus>,
    pub is_error: bool,
}

/// Attempts to locate a prebuilt LocalCast TV APK relative to the executable or working directory.
pub fn find_default_apk_path() -> String {
    let candidates = [
        "android-tv/app/build/outputs/apk/release/app-release.apk",
        "android-tv/app/build/outputs/apk/debug/app-debug.apk",
        "../android-tv/app/build/outputs/apk/release/app-release.apk",
        "../android-tv/app/build/outputs/apk/debug/app-debug.apk",
        "/usr/share/localcast/localcast-tv.apk",
    ];
    for c in candidates {
        if Path::new(c).exists() {
            return c.to_string();
        }
    }
    "../android-tv/app/build/outputs/apk/debug/app-debug.apk".to_string()
}

/// Scans local IPv4 /24 subnets in parallel for Android TVs listening on ADB TCP port 5555.
/// Completes in ~300ms using non-blocking async TCP connect probes.
pub fn scan_adb_tvs(state: Arc<Mutex<AdbInstallState>>) {
    {
        let mut s = state.lock().unwrap();
        if s.scanning {
            return;
        }
        s.scanning = true;
        s.has_scanned = true;
    }

    thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();

        let found = match rt {
            Ok(rt) => rt.block_on(scan_subnets_async()),
            Err(_) => Vec::new(),
        };

        if let Ok(mut s) = state.lock() {
            s.discovered = found;
            s.scanning = false;
        }
    });
}

async fn scan_subnets_async() -> Vec<AdbDevice> {
    let local_ips = get_local_ipv4_addrs();
    let mut targets: Vec<Ipv4Addr> = Vec::new();
    let mut seen_prefixes = std::collections::HashSet::new();

    for ip in &local_ips {
        let octets = ip.octets();
        let prefix = (octets[0], octets[1], octets[2]);
        if seen_prefixes.insert(prefix) {
            for host in 1u8..=254u8 {
                let candidate = Ipv4Addr::new(octets[0], octets[1], octets[2], host);
                if !local_ips.contains(&candidate) {
                    targets.push(candidate);
                }
            }
        }
    }

    let mut handles = Vec::with_capacity(targets.len());
    for ip in targets {
        handles.push(tokio::spawn(async move {
            let addr = SocketAddrV4::new(ip, 5555);
            let res = tokio::time::timeout(
                Duration::from_millis(280),
                tokio::net::TcpStream::connect(addr),
            )
            .await;
            if matches!(res, Ok(Ok(_))) {
                Some(AdbDevice {
                    ip: ip.to_string(),
                    port: 5555,
                    label: format!("Android TV (ADB {})", ip),
                })
            } else {
                None
            }
        }));
    }

    let mut devices = Vec::new();
    for h in handles {
        if let Ok(Some(dev)) = h.await {
            devices.push(dev);
        }
    }
    devices.sort_by(|a, b| a.ip.cmp(&b.ip));
    devices
}

fn get_local_ipv4_addrs() -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    let Ok(output) = Command::new("ip").args(["-4", "-o", "addr", "show"]).output() else {
        return ips;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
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

pub fn install_apk_over_adb(
    tv_ip: String,
    apk_path: String,
    state: Arc<Mutex<AdbInstallState>>,
) {
    {
        let mut s = state.lock().unwrap();
        s.in_progress = true;
        s.is_error = false;
        s.status = Some(AdbStatus::Connecting {
            tv_ip: tv_ip.clone(),
        });
    }

    thread::spawn(move || {
        let result = run_adb_flow(&tv_ip, &apk_path, &state);
        let mut s = state.lock().unwrap();
        s.in_progress = false;
        match result {
            Ok(status) => {
                s.is_error = false;
                s.status = Some(status);
            }
            Err(err) => {
                s.is_error = true;
                s.status = Some(err);
            }
        }
    });
}

fn update_status(state: &Arc<Mutex<AdbInstallState>>, status: AdbStatus) {
    if let Ok(mut s) = state.lock() {
        s.status = Some(status);
    }
}

fn find_adb_binary() -> Option<String> {
    if Command::new("adb").arg("version").output().is_ok() {
        return Some("adb".to_string());
    }
    if let Ok(home) = std::env::var("HOME") {
        let sdk_adb = format!("{}/Android/Sdk/platform-tools/adb", home);
        if Path::new(&sdk_adb).exists() {
            return Some(sdk_adb);
        }
    }
    None
}

fn run_adb_flow(
    tv_ip: &str,
    apk_path: &str,
    state: &Arc<Mutex<AdbInstallState>>,
) -> Result<AdbStatus, AdbStatus> {
    if !Path::new(apk_path).exists() {
        return Err(AdbStatus::ApkNotFound {
            apk_path: apk_path.to_string(),
        });
    }

    let adb_bin = find_adb_binary().ok_or(AdbStatus::AdbNotFound)?;

    let target = if tv_ip.contains(':') {
        tv_ip.to_string()
    } else {
        format!("{}:5555", tv_ip)
    };

    update_status(
        state,
        AdbStatus::WaitingForTvApproval {
            target: target.clone(),
        },
    );

    let conn = Command::new(&adb_bin)
        .args(["connect", &target])
        .output()
        .map_err(|e| AdbStatus::ConnectError {
            detail: e.to_string(),
        })?;
    let conn_out = format!(
        "{}{}",
        String::from_utf8_lossy(&conn.stdout),
        String::from_utf8_lossy(&conn.stderr)
    );
    if !conn.status.success()
        || (!conn_out.contains("connected to") && !conn_out.contains("already connected"))
    {
        return Err(AdbStatus::ConnectFailed {
            target,
            detail: conn_out.trim().to_string(),
        });
    }

    update_status(
        state,
        AdbStatus::InstallingApk {
            apk_path: apk_path.to_string(),
        },
    );

    let install = Command::new(&adb_bin)
        .args(["-s", &target, "install", "-r", apk_path])
        .output()
        .map_err(|e| AdbStatus::InstallError {
            detail: e.to_string(),
        })?;
    let inst_out = format!(
        "{}{}",
        String::from_utf8_lossy(&install.stdout),
        String::from_utf8_lossy(&install.stderr)
    );
    if !install.status.success() || !inst_out.contains("Success") {
        return Err(AdbStatus::InstallFailed {
            detail: inst_out.trim().to_string(),
        });
    }

    let _ = Command::new(&adb_bin)
        .args([
            "-s",
            &target,
            "shell",
            "am",
            "start",
            "-n",
            "com.localcast.tv/.MainActivity",
        ])
        .output();

    Ok(AdbStatus::InstalledAndLaunched {
        tv_ip: tv_ip.to_string(),
    })
}
