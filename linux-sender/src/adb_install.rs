use crate::discovery::get_local_ipv4_addrs;
use crate::i18n::AdbStatus;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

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

/// Attempts to locate a prebuilt LocalCast TV APK from trusted system or executable-relative paths
/// (never from untrusted arbitrary current working directories).
pub fn find_default_apk_path() -> String {
    let mut candidates: Vec<PathBuf> = vec![PathBuf::from("/usr/share/localcast/localcast-tv.apk")];

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // Dev build: linux-sender/target/{debug,release}/localcast -> repo root
            for ancestor in dir.ancestors().take(4) {
                candidates.push(ancestor.join("android-tv/app/build/outputs/apk/release/app-release.apk"));
                candidates.push(ancestor.join("android-tv/app/build/outputs/apk/debug/app-debug.apk"));
            }
        }
    }

    for c in candidates {
        if c.is_file() {
            if let Ok(canon) = std::fs::canonicalize(&c) {
                return canon.to_string_lossy().to_string();
            }
        }
    }
    String::new()
}

/// Scans local IPv4 /24 subnets in parallel for Android TVs listening on ADB TCP port 5555.
/// Completes in ~300ms using non-blocking async TCP connect probes.
pub fn scan_adb_tvs(state: Arc<Mutex<AdbInstallState>>) {
    {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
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

pub fn install_apk_over_adb(
    tv_ip: String,
    apk_path: String,
    state: Arc<Mutex<AdbInstallState>>,
) {
    {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        if s.in_progress {
            return;
        }
        s.in_progress = true;
        s.is_error = false;
        s.status = Some(AdbStatus::Connecting {
            tv_ip: tv_ip.clone(),
        });
    }

    thread::spawn(move || {
        let result = run_adb_flow(&tv_ip, &apk_path, &state);
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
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

fn parse_adb_target(tv_ip: &str) -> Result<String, String> {
    let trimmed = tv_ip.trim();
    if let Ok(addr) = trimmed.parse::<SocketAddrV4>() {
        return Ok(addr.to_string());
    }
    if let Ok(ip) = trimmed.parse::<Ipv4Addr>() {
        return Ok(SocketAddrV4::new(ip, 5555).to_string());
    }
    Err(format!("Invalid IPv4 address: '{}'", trimmed))
}

fn run_command_with_timeout(
    bin: &str,
    args: &[&str],
    timeout: Duration,
) -> std::io::Result<Output> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let start = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            return child.wait_with_output();
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("Command timed out after {}s", timeout.as_secs()),
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn run_adb_flow(
    tv_ip: &str,
    apk_path: &str,
    state: &Arc<Mutex<AdbInstallState>>,
) -> Result<AdbStatus, AdbStatus> {
    let target = parse_adb_target(tv_ip).map_err(|detail| AdbStatus::ConnectFailed {
        target: tv_ip.to_string(),
        detail,
    })?;

    let canon_apk = std::fs::canonicalize(apk_path).map_err(|_| AdbStatus::ApkNotFound {
        apk_path: apk_path.to_string(),
    })?;
    let is_apk = canon_apk
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("apk"))
        .unwrap_or(false);
    if !canon_apk.is_file() || !is_apk {
        return Err(AdbStatus::ApkNotFound {
            apk_path: apk_path.to_string(),
        });
    }
    let safe_apk_path = canon_apk.to_string_lossy().to_string();

    let adb_bin = find_adb_binary().ok_or(AdbStatus::AdbNotFound)?;

    update_status(
        state,
        AdbStatus::WaitingForTvApproval {
            target: target.clone(),
        },
    );

    let conn = run_command_with_timeout(&adb_bin, &["connect", &target], Duration::from_secs(15))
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
            apk_path: safe_apk_path.clone(),
        },
    );

    let install = run_command_with_timeout(
        &adb_bin,
        &["-s", &target, "install", "-r", &safe_apk_path],
        Duration::from_secs(60),
    )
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

    let _ = run_command_with_timeout(
        &adb_bin,
        &[
            "-s",
            &target,
            "shell",
            "am",
            "start",
            "-n",
            "com.localcast.tv/.MainActivity",
        ],
        Duration::from_secs(10),
    );

    Ok(AdbStatus::InstalledAndLaunched {
        tv_ip: tv_ip.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adb_target_validation_blocks_flags_and_accepts_ipv4() {
        assert_eq!(parse_adb_target("192.168.1.50").unwrap(), "192.168.1.50:5555");
        assert_eq!(
            parse_adb_target("192.168.1.50:5556").unwrap(),
            "192.168.1.50:5556"
        );
        assert!(parse_adb_target("-H 1.2.3.4").is_err());
        assert!(parse_adb_target("--help").is_err());
        assert!(parse_adb_target("192.168.1.50;id").is_err());
    }
}
