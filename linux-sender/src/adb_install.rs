use crate::discovery::get_local_ipv4_addrs;
use crate::i18n::AdbStatus;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const REPO_URL: &str = env!("CARGO_PKG_REPOSITORY");

/// Returns the expected GitHub Release APK filename for the given semver string.
pub fn apk_filename_for_version(version: &str) -> String {
    let ver = version.trim().trim_start_matches(['v', 'V']);
    format!("localcast-tv-v{}.apk", ver)
}

/// Builds the direct GitHub Release APK download URL for the given semver string.
pub fn apk_download_url_for_version(version: &str) -> String {
    let ver = version.trim().trim_start_matches(['v', 'V']);
    let repo = REPO_URL.trim_end_matches('/');
    format!(
        "{}/releases/download/v{}/localcast-tv-v{}.apk",
        repo, ver, ver
    )
}

/// Returns the APK filename matching this compiled LocalCast version.
pub fn current_apk_filename() -> String {
    apk_filename_for_version(env!("CARGO_PKG_VERSION"))
}

/// Returns the direct GitHub Release APK download URL matching this compiled LocalCast version.
pub fn current_apk_download_url() -> String {
    apk_download_url_for_version(env!("CARGO_PKG_VERSION"))
}

/// Returns the GitHub Releases page URL pointing to the latest release.
pub fn latest_releases_url() -> String {
    format!("{}/releases/latest", REPO_URL.trim_end_matches('/'))
}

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
                candidates.push(
                    ancestor.join("android-tv/app/build/outputs/apk/release/app-release.apk"),
                );
                candidates
                    .push(ancestor.join("android-tv/app/build/outputs/apk/debug/app-debug.apk"));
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

/// Scans local IPv4 /24 subnets synchronously for Android TVs listening on ADB TCP port 5555.
pub fn scan_adb_tvs_blocking() -> Vec<AdbDevice> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    match rt {
        Ok(rt) => rt.block_on(scan_subnets_async()),
        Err(_) => Vec::new(),
    }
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
        let found = scan_adb_tvs_blocking();

        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.discovered = found;
        s.scanning = false;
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

    let sem = Arc::new(tokio::sync::Semaphore::new(64));
    let mut handles = Vec::with_capacity(targets.len());
    for ip in targets {
        let sem = sem.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire_owned().await.ok()?;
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

pub fn install_apk_over_adb(tv_ip: String, apk_path: String, state: Arc<Mutex<AdbInstallState>>) {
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

pub fn find_adb_binary() -> Option<String> {
    if Command::new("adb")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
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
    let addr = if let Ok(addr) = trimmed.parse::<SocketAddrV4>() {
        addr
    } else if let Ok(ip) = trimmed.parse::<Ipv4Addr>() {
        SocketAddrV4::new(ip, 5555)
    } else {
        return Err(format!("Invalid IPv4 address: '{}'", trimmed));
    };
    if addr.port() == 0 {
        return Err(format!("Invalid ADB port 0 in '{}'", trimmed));
    }
    if addr.ip().is_unspecified() || addr.ip().is_broadcast() || addr.ip().is_multicast() {
        return Err(format!("Invalid target IPv4 address: '{}'", addr.ip()));
    }
    Ok(addr.to_string())
}

fn run_command_with_timeout(
    bin: &str,
    args: &[&str],
    timeout: Duration,
) -> std::io::Result<Output> {
    use std::io::Read;
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    // Drain stdout/stderr concurrently so >64 KiB output cannot deadlock the child on a full pipe.
    let stdout_handle = child.stdout.take().map(|mut out| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut err| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf);
            buf
        })
    });

    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = stdout_handle {
                let _ = h.join();
            }
            if let Some(h) = stderr_handle {
                let _ = h.join();
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("Command timed out after {}s", timeout.as_secs()),
            ));
        }
        thread::sleep(Duration::from_millis(50));
    };

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdbTargetState {
    Online,
    Offline,
    Unauthorized,
    NotListed,
}

fn parse_adb_device_state(devices_output: &str, target: &str) -> AdbTargetState {
    for line in devices_output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of devices") {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };
        if serial == target {
            return match state {
                "device" => AdbTargetState::Online,
                "offline" => AdbTargetState::Offline,
                "unauthorized" => AdbTargetState::Unauthorized,
                _ => AdbTargetState::Offline,
            };
        }
    }
    AdbTargetState::NotListed
}

fn is_transient_offline_error(output: &str) -> bool {
    let lower = output.to_lowercase();
    lower.contains("device offline")
        || lower.contains("device '") && lower.contains("not found")
        || lower.contains("error: closed")
        || lower.contains("protocol fault")
}

fn query_adb_target_state(adb_bin: &str, target: &str) -> AdbTargetState {
    match run_command_with_timeout(adb_bin, &["devices"], Duration::from_secs(5)) {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout);
            parse_adb_device_state(&text, target)
        }
        Err(_) => AdbTargetState::NotListed,
    }
}

fn adb_connect_once(adb_bin: &str, target: &str) -> Result<String, AdbStatus> {
    let conn = run_command_with_timeout(adb_bin, &["connect", target], Duration::from_secs(12))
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
            target: target.to_string(),
            detail: conn_out.trim().to_string(),
        });
    }
    Ok(conn_out)
}

/// Ensures the ADB target is cleanly connected and in the `device` (online) state.
/// Automatically flushes stale `offline` transports (a common ADB TCP/IP quirk where
/// `adb connect` says "already connected" while the transport is stuck offline) and
/// waits for the TV's USB/Network debugging authorization prompt if `unauthorized`.
fn ensure_adb_online(adb_bin: &str, target: &str, force_reconnect: bool) -> Result<(), AdbStatus> {
    let initial_state = query_adb_target_state(adb_bin, target);
    if !force_reconnect && initial_state == AdbTargetState::Online {
        return Ok(());
    }

    if force_reconnect || initial_state == AdbTargetState::Offline {
        let _ = run_command_with_timeout(adb_bin, &["disconnect", target], Duration::from_secs(4));
        thread::sleep(Duration::from_millis(250));
    }

    // Attempt connection (with one retry after flushing stale state if needed)
    let mut last_err: Option<AdbStatus> = None;
    for attempt in 0..2 {
        match adb_connect_once(adb_bin, target) {
            Ok(out) => {
                // If adb claimed "already connected" but transport is actually offline, force a clean cycle
                if out.contains("already connected")
                    && query_adb_target_state(adb_bin, target) == AdbTargetState::Offline
                {
                    let _ = run_command_with_timeout(
                        adb_bin,
                        &["disconnect", target],
                        Duration::from_secs(4),
                    );
                    thread::sleep(Duration::from_millis(300));
                    continue;
                }
                last_err = None;
                break;
            }
            Err(err) => {
                last_err = Some(err);
                if attempt == 0 {
                    let _ = run_command_with_timeout(
                        adb_bin,
                        &["disconnect", target],
                        Duration::from_secs(4),
                    );
                    thread::sleep(Duration::from_millis(350));
                }
            }
        }
    }
    if let Some(err) = last_err {
        return Err(err);
    }

    // Wait for target to transition from offline/unauthorized -> online (`device`)
    let wait_start = Instant::now();
    let mut offline_since: Option<Instant> = None;
    let mut reconnect_attempts = 0u32;

    loop {
        match query_adb_target_state(adb_bin, target) {
            AdbTargetState::Online => return Ok(()),
            AdbTargetState::Unauthorized => {
                offline_since = None;
                if wait_start.elapsed() >= Duration::from_secs(20) {
                    return Err(AdbStatus::ConnectFailed {
                        target: target.to_string(),
                        detail: "Device unauthorized — accept the ADB debugging prompt on your TV"
                            .to_string(),
                    });
                }
            }
            AdbTargetState::Offline | AdbTargetState::NotListed => {
                let since = *offline_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(1500) && reconnect_attempts < 2 {
                    reconnect_attempts += 1;
                    let _ = run_command_with_timeout(
                        adb_bin,
                        &["disconnect", target],
                        Duration::from_secs(4),
                    );
                    thread::sleep(Duration::from_millis(300));
                    let _ = adb_connect_once(adb_bin, target);
                    offline_since = Some(Instant::now());
                } else if wait_start.elapsed() >= Duration::from_secs(10) {
                    return Err(AdbStatus::ConnectFailed {
                        target: target.to_string(),
                        detail: "Device remained offline after reconnect".to_string(),
                    });
                }
            }
        }
        thread::sleep(Duration::from_millis(250));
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

    ensure_adb_online(&adb_bin, &target, false)?;

    update_status(
        state,
        AdbStatus::InstallingApk {
            apk_path: safe_apk_path.clone(),
        },
    );

    let mut install_out = String::new();
    let mut installed = false;
    for attempt in 0..2 {
        let install = run_command_with_timeout(
            &adb_bin,
            &["-s", &target, "install", "-r", &safe_apk_path],
            Duration::from_secs(60),
        )
        .map_err(|e| AdbStatus::InstallError {
            detail: e.to_string(),
        })?;
        install_out = format!(
            "{}{}",
            String::from_utf8_lossy(&install.stdout),
            String::from_utf8_lossy(&install.stderr)
        );
        if install.status.success() && install_out.contains("Success") {
            installed = true;
            break;
        }
        if attempt == 0 && is_transient_offline_error(&install_out) {
            log::warn!(
                "ADB install hit transient offline state on {}; reconnecting and retrying once",
                target
            );
            update_status(
                state,
                AdbStatus::WaitingForTvApproval {
                    target: target.clone(),
                },
            );
            ensure_adb_online(&adb_bin, &target, true)?;
            update_status(
                state,
                AdbStatus::InstallingApk {
                    apk_path: safe_apk_path.clone(),
                },
            );
            continue;
        }
        break;
    }

    if !installed {
        return Err(AdbStatus::InstallFailed {
            detail: install_out.trim().to_string(),
        });
    }

    let launch_res = run_command_with_timeout(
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
    if !matches!(launch_res, Ok(ref o) if o.status.success()) {
        log::warn!(
            "APK installed on {}, but auto-launch returned: {:?}",
            target,
            launch_res
        );
    }

    Ok(AdbStatus::InstalledAndLaunched {
        tv_ip: tv_ip.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adb_target_validation_blocks_flags_and_accepts_ipv4() {
        assert_eq!(
            parse_adb_target("192.168.1.50").unwrap(),
            "192.168.1.50:5555"
        );
        assert_eq!(
            parse_adb_target("192.168.1.50:5556").unwrap(),
            "192.168.1.50:5556"
        );
        assert!(parse_adb_target("-H 1.2.3.4").is_err());
        assert!(parse_adb_target("--help").is_err());
        assert!(parse_adb_target("192.168.1.50;id").is_err());
        assert!(parse_adb_target("192.168.1.50:0").is_err());
        assert!(parse_adb_target("0.0.0.0").is_err());
        assert!(parse_adb_target("255.255.255.255:5555").is_err());
        assert!(parse_adb_target("224.0.0.167:5555").is_err());
    }

    #[test]
    fn parses_adb_device_states_and_offline_errors() {
        let sample = "\
List of devices attached
192.168.1.50:5555\toffline
192.168.1.51:5555\tdevice
192.168.1.52:5555\tunauthorized
";
        assert_eq!(
            parse_adb_device_state(sample, "192.168.1.50:5555"),
            AdbTargetState::Offline
        );
        assert_eq!(
            parse_adb_device_state(sample, "192.168.1.51:5555"),
            AdbTargetState::Online
        );
        assert_eq!(
            parse_adb_device_state(sample, "192.168.1.52:5555"),
            AdbTargetState::Unauthorized
        );
        assert_eq!(
            parse_adb_device_state(sample, "192.168.1.99:5555"),
            AdbTargetState::NotListed
        );

        assert!(is_transient_offline_error("adb: device offline"));
        assert!(is_transient_offline_error(
            "error: device '192.168.1.50:5555' not found"
        ));
        assert!(is_transient_offline_error("adb: error: closed"));
        assert!(!is_transient_offline_error(
            "Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE]"
        ));
    }

    #[test]
    fn builds_dynamic_versioned_apk_download_urls() {
        assert_eq!(apk_filename_for_version("2.1.1"), "localcast-tv-v2.1.1.apk");
        assert_eq!(
            apk_filename_for_version("v3.0.0"),
            "localcast-tv-v3.0.0.apk"
        );
        assert_eq!(
            apk_download_url_for_version("2.1.1"),
            "https://github.com/oguzkaganeren/linux-local-cast/releases/download/v2.1.1/localcast-tv-v2.1.1.apk"
        );
        assert_eq!(
            apk_download_url_for_version("V2.2.0"),
            "https://github.com/oguzkaganeren/linux-local-cast/releases/download/v2.2.0/localcast-tv-v2.2.0.apk"
        );
        let ver = env!("CARGO_PKG_VERSION");
        assert_eq!(current_apk_filename(), format!("localcast-tv-v{}.apk", ver));
        assert!(current_apk_download_url().ends_with(&format!(
            "/releases/download/v{}/localcast-tv-v{}.apk",
            ver, ver
        )));
        assert_eq!(
            latest_releases_url(),
            "https://github.com/oguzkaganeren/linux-local-cast/releases/latest"
        );
    }
}
