mod adb_install;
mod audio;
mod autostart;
mod benchmark;
mod crypto;
mod diag_log;
mod discovery;
mod gamepad;
mod gui;
mod i18n;
mod portal;
mod protocol;
mod remote_input;
mod settings;
mod single_instance;
mod streamer;
mod test_receiver;
mod tray;
mod udp_transport;
mod virtual_display;

use crate::gui::GuiLaunchOptions;
use crate::single_instance::{
    install_signal_handlers, try_send_to_running, InstanceCommand, SingleInstanceGuard,
};
use anyhow::Result;

fn print_help() {
    println!(
        "LocalCast v{} — Zero-Internet Local Network Screen Mirroring (Linux → Android TV/Tablet)\n\
         \n\
         Usage: localcast [OPTIONS]\n\
         \n\
         Options:\n\
           --minimized            Start hidden in the system tray\n\
           --cast <IP_OR_NAME>    Automatically cast to the given TV IP or name\n\
           --stop                 Stop active cast on a running LocalCast instance\n\
           --quit                 Quit a running LocalCast instance\n\
           --discover [--json] [--timeout <SEC>]\n\
                                  Scan the LAN for LocalCast TV receivers and print them\n\
           --adb-scan [--json]\n\
                                  Scan the LAN for Android TVs listening on ADB TCP port 5555\n\
           --encoders [--json]\n\
                                  List detected GStreamer hardware/software video & audio encoders\n\
           --doctor [--json]\n\
                                  Check runtime environment readiness (Wayland, GStreamer, uinput, audio, ADB)\n\
           --network-test <IP> [--pin <PIN>] [--json]\n\
                                  Run a LAN network test against a TV IP and print recommended settings\n\
           --test-receiver        Run local PC receiver simulator (add --no-play for counters only)\n\
           -v, --version          Print version\n\
           -h, --help             Print this help message",
        env!("CARGO_PKG_VERSION")
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    Help,
    Version,
    TestReceiver {
        play_media: bool,
    },
    Discover {
        as_json: bool,
        timeout_secs: u64,
    },
    AdbScan {
        as_json: bool,
    },
    Encoders {
        as_json: bool,
    },
    Doctor {
        as_json: bool,
    },
    NetworkTest {
        ip: String,
        pin: Option<String>,
        as_json: bool,
    },
    Stop,
    Quit,
    LaunchGui {
        start_minimized: bool,
        cast_target: Option<String>,
    },
}

fn parse_cli_args(args: &[String]) -> Result<CliAction> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(CliAction::Help);
    }
    if args.iter().any(|a| a == "-v" || a == "--version") {
        return Ok(CliAction::Version);
    }

    let mut test_receiver = false;
    let mut no_play = false;
    let mut discover = false;
    let mut adb_scan = false;
    let mut encoders = false;
    let mut doctor = false;
    let mut as_json = false;
    let mut has_timeout = false;
    let mut timeout_secs: u64 = 2;
    let mut network_test_ip: Option<String> = None;
    let mut pin: Option<String> = None;
    let mut start_minimized = false;
    let mut stop_only = false;
    let mut quit_only = false;
    let mut cast_target: Option<String> = None;

    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        match arg {
            "--test-receiver" => {
                test_receiver = true;
                idx += 1;
            }
            "--no-play" => {
                no_play = true;
                idx += 1;
            }
            "--discover" => {
                discover = true;
                idx += 1;
            }
            "--adb-scan" => {
                adb_scan = true;
                idx += 1;
            }
            "--encoders" => {
                encoders = true;
                idx += 1;
            }
            "--doctor" => {
                doctor = true;
                idx += 1;
            }
            "--json" => {
                as_json = true;
                idx += 1;
            }
            "--timeout" => {
                if has_timeout {
                    anyhow::bail!("Duplicate --timeout option specified");
                }
                let next = args
                    .get(idx + 1)
                    .ok_or_else(|| anyhow::anyhow!("--timeout requires a number of seconds"))?;
                timeout_secs = next
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| anyhow::anyhow!("Invalid --timeout value '{}'", next))?
                    .clamp(1, 15);
                has_timeout = true;
                idx += 2;
            }
            "--network-test" => {
                if network_test_ip.is_some() {
                    anyhow::bail!("Duplicate --network-test option specified");
                }
                match args.get(idx + 1).map(|s| s.trim()) {
                    Some(next) if !next.is_empty() && !next.starts_with('-') => {
                        network_test_ip = Some(next.to_string());
                        idx += 2;
                    }
                    _ => anyhow::bail!("--network-test requires a TV IP address"),
                }
            }
            "--pin" => {
                if pin.is_some() {
                    anyhow::bail!("Duplicate --pin option specified");
                }
                match args.get(idx + 1).map(|s| s.trim()) {
                    Some(next) if !next.is_empty() && !next.starts_with('-') => {
                        pin = Some(next.to_string());
                        idx += 2;
                    }
                    _ => anyhow::bail!("--pin requires a non-empty PIN"),
                }
            }
            "--minimized" => {
                start_minimized = true;
                idx += 1;
            }
            "--stop" => {
                stop_only = true;
                idx += 1;
            }
            "--quit" => {
                quit_only = true;
                idx += 1;
            }
            "--cast" => {
                if cast_target.is_some() {
                    anyhow::bail!("Duplicate --cast option specified");
                }
                match args.get(idx + 1).map(|s| s.trim()) {
                    Some(next) if !next.is_empty() && !next.starts_with('-') => {
                        cast_target = Some(next.to_string());
                        idx += 2;
                    }
                    _ => anyhow::bail!("--cast requires a TV IP address or name"),
                }
            }
            _ if arg.starts_with("--network-test=") => {
                if network_test_ip.is_some() {
                    anyhow::bail!("Duplicate --network-test option specified");
                }
                let rest = arg.strip_prefix("--network-test=").unwrap_or("").trim();
                if rest.is_empty() {
                    anyhow::bail!("--network-test requires a TV IP address");
                }
                network_test_ip = Some(rest.to_string());
                idx += 1;
            }
            _ if arg.starts_with("--pin=") => {
                if pin.is_some() {
                    anyhow::bail!("Duplicate --pin option specified");
                }
                let rest = arg.strip_prefix("--pin=").unwrap_or("").trim();
                if rest.is_empty() {
                    anyhow::bail!("--pin requires a non-empty PIN");
                }
                pin = Some(rest.to_string());
                idx += 1;
            }
            _ if arg.starts_with("--cast=") => {
                if cast_target.is_some() {
                    anyhow::bail!("Duplicate --cast option specified");
                }
                let rest = arg.strip_prefix("--cast=").unwrap_or("").trim();
                if rest.is_empty() {
                    anyhow::bail!("--cast requires a TV IP address or name");
                }
                cast_target = Some(rest.to_string());
                idx += 1;
            }
            _ if arg.starts_with("--timeout=") => {
                if has_timeout {
                    anyhow::bail!("Duplicate --timeout option specified");
                }
                let rest = arg.strip_prefix("--timeout=").unwrap_or("").trim();
                timeout_secs = rest
                    .parse::<u64>()
                    .map_err(|_| anyhow::anyhow!("Invalid --timeout value '{}'", rest))?
                    .clamp(1, 15);
                has_timeout = true;
                idx += 1;
            }
            other => {
                anyhow::bail!("Unknown option '{}'. Run with --help for usage.", other);
            }
        }
    }

    let gui_flags = start_minimized || cast_target.is_some();
    let mode_count = usize::from(test_receiver)
        + usize::from(discover)
        + usize::from(adb_scan)
        + usize::from(encoders)
        + usize::from(doctor)
        + usize::from(network_test_ip.is_some())
        + usize::from(stop_only)
        + usize::from(quit_only)
        + usize::from(gui_flags);
    if mode_count > 1 {
        anyhow::bail!(
            "Conflicting CLI options specified. Run with --help for valid option combinations."
        );
    }
    if no_play && !test_receiver {
        anyhow::bail!("--no-play can only be used with --test-receiver");
    }
    if has_timeout && !discover {
        anyhow::bail!("--timeout can only be used with --discover");
    }
    if as_json && !discover && !adb_scan && !encoders && !doctor && network_test_ip.is_none() {
        anyhow::bail!(
            "--json can only be used with --discover, --adb-scan, --encoders, --doctor, or --network-test"
        );
    }
    if pin.is_some() && network_test_ip.is_none() {
        anyhow::bail!("--pin can only be used with --network-test");
    }

    if test_receiver {
        return Ok(CliAction::TestReceiver {
            play_media: !no_play,
        });
    }
    if discover {
        return Ok(CliAction::Discover {
            as_json,
            timeout_secs,
        });
    }
    if adb_scan {
        return Ok(CliAction::AdbScan { as_json });
    }
    if encoders {
        return Ok(CliAction::Encoders { as_json });
    }
    if doctor {
        return Ok(CliAction::Doctor { as_json });
    }
    if let Some(ip) = network_test_ip {
        return Ok(CliAction::NetworkTest { ip, pin, as_json });
    }
    if stop_only {
        return Ok(CliAction::Stop);
    }
    if quit_only {
        return Ok(CliAction::Quit);
    }
    Ok(CliAction::LaunchGui {
        start_minimized,
        cast_target,
    })
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let (start_minimized, cast_target) = match parse_cli_args(&args)? {
        CliAction::Help => {
            print_help();
            return Ok(());
        }
        CliAction::Version => {
            println!("localcast {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        CliAction::TestReceiver { play_media } => {
            return test_receiver::run_test_receiver(play_media);
        }
        CliAction::Discover {
            as_json,
            timeout_secs,
        } => {
            return run_cli_discover(as_json, timeout_secs);
        }
        CliAction::AdbScan { as_json } => {
            return run_cli_adb_scan(as_json);
        }
        CliAction::Encoders { as_json } => {
            return run_cli_encoders(as_json);
        }
        CliAction::Doctor { as_json } => {
            return run_cli_doctor(as_json);
        }
        CliAction::NetworkTest { ip, pin, as_json } => {
            return run_cli_network_test(&ip, pin, as_json);
        }
        CliAction::Stop => {
            if !try_send_to_running(&InstanceCommand::StopCast) {
                eprintln!("No running LocalCast instance found.");
            }
            return Ok(());
        }
        CliAction::Quit => {
            let _ = try_send_to_running(&InstanceCommand::Quit);
            return Ok(());
        }
        CliAction::LaunchGui {
            start_minimized,
            cast_target,
        } => (start_minimized, cast_target),
    };

    // Forward CLI command or ShowWindow to an already-running instance instead of spawning a duplicate
    let ipc_cmd = if let Some(ref target) = cast_target {
        InstanceCommand::CastTo(target.clone())
    } else {
        InstanceCommand::ShowWindow
    };
    if try_send_to_running(&ipc_cmd) {
        log::info!(
            "Forwarded command {:?} to existing LocalCast instance",
            ipc_cmd
        );
        return Ok(());
    }

    install_signal_handlers();

    let instance_guard = SingleInstanceGuard::bind();
    // Recover from orphaned virtual audio null-sinks & Hyprland headless outputs after binding
    // the single-instance socket so two racing launches cannot both run cleanup concurrently.
    audio::cleanup_orphaned_null_sinks();
    virtual_display::cleanup_orphaned_virtual_display();
    gstreamer::init()?;

    gui::run_gui(GuiLaunchOptions {
        start_minimized,
        initial_cast_target: cast_target,
        instance_guard,
    });
    Ok(())
}

fn run_cli_discover(as_json: bool, timeout_secs: u64) -> Result<()> {
    let mgr = discovery::DiscoveryManager::start();
    let total_ms = timeout_secs.clamp(1, 15) * 1000;
    let half = std::time::Duration::from_millis(total_ms / 2);
    std::thread::sleep(half);
    mgr.send_light_probe();
    std::thread::sleep(std::time::Duration::from_millis(total_ms - total_ms / 2));

    let devices = mgr.list_devices();
    if as_json {
        let items: Vec<_> = devices
            .iter()
            .map(|d| {
                serde_json::json!({
                    "id": d.id,
                    "name": d.name,
                    "model": d.model,
                    "ip": d.ip,
                    "stream_port": d.stream_port,
                    "width": d.width,
                    "height": d.height,
                    "codecs": d.codecs,
                    "audio_codecs": d.audio_codecs,
                    "pin_required": d.pin_required,
                    "app_version": d.app_version,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }

    if devices.is_empty() {
        println!("No LocalCast receivers found on the local network.");
        return Ok(());
    }

    for d in devices {
        let res = if d.width > 0 && d.height > 0 {
            format!("{}x{}", d.width, d.height)
        } else {
            "unknown".to_string()
        };
        let pin = if d.pin_required { " [PIN]" } else { "" };
        println!(
            "{:<24} {}:{}  {}  v{}{}",
            d.name, d.ip, d.stream_port, res, d.app_version, pin
        );
    }
    Ok(())
}

fn run_cli_adb_scan(as_json: bool) -> Result<()> {
    let devices = adb_install::scan_adb_tvs_blocking();
    if as_json {
        let items: Vec<_> = devices
            .iter()
            .map(|d| {
                serde_json::json!({
                    "ip": d.ip,
                    "port": d.port,
                    "label": d.label,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }

    if devices.is_empty() {
        println!("No Android TVs listening on ADB port 5555 found on the local network.");
        return Ok(());
    }

    for d in devices {
        println!("{:<20} {}:{}", d.label, d.ip, d.port);
    }
    Ok(())
}

fn format_encoder_capabilities(
    caps: &streamer::EncoderCapabilities,
    as_json: bool,
) -> Result<String> {
    if as_json {
        return Ok(serde_json::to_string_pretty(caps)?);
    }
    let yn = |v: bool| if v { "yes" } else { "no" };
    Ok(format!(
        "Auto selection : {} ({})\n\
         NVENC          : AV1={}, H.265={}, H.264={}\n\
         VA-API         : AV1={}, H.265={}, H.264={}\n\
         Software       : x264enc={}\n\
         Audio          : opusenc={}\n\
         Zero-copy GPU  : GL={}, VA-API postproc={}",
        caps.auto_encoder,
        caps.auto_codec,
        yn(caps.nvenc_av1),
        yn(caps.nvenc_h265),
        yn(caps.nvenc_h264),
        yn(caps.vaapi_av1),
        yn(caps.vaapi_h265),
        yn(caps.vaapi_h264),
        yn(caps.x264),
        yn(caps.opus),
        yn(caps.gl_preprocess),
        yn(caps.vaapi_postproc),
    ))
}

fn run_cli_encoders(as_json: bool) -> Result<()> {
    gstreamer::init()?;
    let caps = streamer::detect_encoder_capabilities();
    println!("{}", format_encoder_capabilities(&caps, as_json)?);
    Ok(())
}

#[derive(Debug, Clone, serde::Serialize)]
struct DoctorReport {
    version: String,
    session_type: String,
    wayland_display: Option<String>,
    desktop: Option<String>,
    gstreamer_ok: bool,
    encoders: Option<streamer::EncoderCapabilities>,
    uinput_writable: bool,
    pactl_available: bool,
    adb_binary: Option<String>,
    config_path: Option<String>,
    autostart_enabled: bool,
    lan_ips: Vec<String>,
}

fn format_doctor_report(report: &DoctorReport, as_json: bool) -> Result<String> {
    if as_json {
        return Ok(serde_json::to_string_pretty(report)?);
    }
    let ok_no = |v: bool, yes: &'static str, no: &'static str| if v { yes } else { no };
    let enc_summary = match &report.encoders {
        Some(c) => format!(
            "{} ({}) [opus={}]",
            c.auto_encoder,
            c.auto_codec,
            if c.opus { "yes" } else { "no" }
        ),
        None => "unavailable".to_string(),
    };
    let adb_summary = report
        .adb_binary
        .as_deref()
        .unwrap_or("not found (optional: install android-tools for TV APK installer)");
    let lan_summary = if report.lan_ips.is_empty() {
        "none detected".to_string()
    } else {
        report.lan_ips.join(", ")
    };
    let cfg_summary = report.config_path.as_deref().unwrap_or("unavailable");
    let desktop_summary = report.desktop.as_deref().unwrap_or("unknown");

    Ok(format!(
        "LocalCast Doctor v{}\n\
         Session        : {} (desktop: {})\n\
         GStreamer      : {} — {}\n\
         /dev/uinput    : {}\n\
         Audio (pactl)  : {}\n\
         ADB binary     : {}\n\
         LAN IPv4       : {}\n\
         Config file    : {}\n\
         Autostart      : {}",
        report.version,
        report.session_type,
        desktop_summary,
        ok_no(report.gstreamer_ok, "ok", "failed"),
        enc_summary,
        ok_no(
            report.uinput_writable,
            "writable (gamepad & remote input ready)",
            "not writable (add user to 'input' group for gamepad/remote input)"
        ),
        ok_no(
            report.pactl_available,
            "available",
            "missing (per-app audio & auto-mute unavailable)"
        ),
        adb_summary,
        lan_summary,
        cfg_summary,
        ok_no(report.autostart_enabled, "enabled", "disabled"),
    ))
}

fn run_cli_doctor(as_json: bool) -> Result<()> {
    let wayland_display = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let session_type = if wayland_display.is_some() {
        "wayland".to_string()
    } else {
        std::env::var("XDG_SESSION_TYPE")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "unknown".to_string())
    };
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let (gstreamer_ok, encoders) = match gstreamer::init() {
        Ok(()) => (true, Some(streamer::detect_encoder_capabilities())),
        Err(_) => (false, None),
    };
    let uinput_writable = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/uinput")
        .is_ok();
    let pactl_available = std::process::Command::new("pactl")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let adb_binary = adb_install::find_adb_binary();
    let config_path = settings::config_path().map(|p| p.display().to_string());
    let autostart_enabled = autostart::is_autostart_enabled();
    let lan_ips = discovery::get_local_ipv4_addrs()
        .into_iter()
        .map(|ip| ip.to_string())
        .collect();

    let report = DoctorReport {
        version: env!("CARGO_PKG_VERSION").to_string(),
        session_type,
        wayland_display,
        desktop,
        gstreamer_ok,
        encoders,
        uinput_writable,
        pactl_available,
        adb_binary,
        config_path,
        autostart_enabled,
        lan_ips,
    };
    println!("{}", format_doctor_report(&report, as_json)?);
    Ok(())
}

fn validate_target_ip(ip: std::net::IpAddr) -> Result<()> {
    let is_broadcast = matches!(ip, std::net::IpAddr::V4(v4) if v4.is_broadcast());
    if ip.is_unspecified() || ip.is_multicast() || is_broadcast {
        anyhow::bail!("Target IP '{}' must be a unicast address", ip);
    }
    Ok(())
}

fn parse_host_port(input: &str, default_port: u16) -> Result<(String, u16)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        anyhow::bail!("Target host cannot be empty");
    }
    if trimmed.chars().any(char::is_whitespace) {
        anyhow::bail!("Invalid target host '{}'", trimmed);
    }
    if let Ok(sa) = trimmed.parse::<std::net::SocketAddr>() {
        validate_target_ip(sa.ip())?;
        let port = if sa.port() == 0 {
            default_port
        } else {
            sa.port()
        };
        return Ok((sa.ip().to_string(), port));
    }
    if let Ok(addr) = trimmed.parse::<std::net::IpAddr>() {
        validate_target_ip(addr)?;
        return Ok((addr.to_string(), default_port));
    }
    if let Some(after_open) = trimmed.strip_prefix('[') {
        let Some((inside, rest)) = after_open.split_once(']') else {
            anyhow::bail!("Unclosed IPv6 bracket in '{}'", trimmed);
        };
        if inside.is_empty() {
            anyhow::bail!("Empty bracketed host in '{}'", trimmed);
        }
        let host = if let Ok(addr) = inside.parse::<std::net::IpAddr>() {
            validate_target_ip(addr)?;
            addr.to_string()
        } else {
            anyhow::bail!("Invalid bracketed IP address '{}'", trimmed);
        };
        if rest.is_empty() {
            return Ok((host, default_port));
        }
        let Some(port_str) = rest.strip_prefix(':') else {
            anyhow::bail!("Invalid target address '{}'", trimmed);
        };
        let port_num = port_str
            .parse::<u16>()
            .map_err(|_| anyhow::anyhow!("Invalid port '{}' in '{}'", port_str, trimmed))?;
        let port = if port_num == 0 {
            default_port
        } else {
            port_num
        };
        return Ok((host, port));
    }
    if trimmed.contains('[') || trimmed.contains(']') {
        anyhow::bail!("Invalid brackets in target '{}'", trimmed);
    }
    if let Some((h, p)) = trimmed.rsplit_once(':') {
        if h.is_empty() || h.contains(':') {
            anyhow::bail!("Invalid target host '{}'", trimmed);
        }
        let port_num = p
            .parse::<u16>()
            .map_err(|_| anyhow::anyhow!("Invalid port '{}' in '{}'", p, trimmed))?;
        let port = if port_num == 0 {
            default_port
        } else {
            port_num
        };
        return Ok((h.to_string(), port));
    }
    Ok((trimmed.to_string(), default_port))
}

fn run_cli_network_test(ip: &str, pin: Option<String>, as_json: bool) -> Result<()> {
    let saved = settings::load();
    let lang = saved.lang;
    let t = i18n::strings(lang);
    let sender_id = if saved.client_id.trim().is_empty() {
        settings::generate_client_id()
    } else {
        saved.client_id
    };

    let (host, port) = parse_host_port(ip, protocol::STREAM_PORT)?;
    let host = host.as_str();

    if !as_json {
        println!("{} -> {}:{}", t.lan_test, host, port);
    }
    let res = benchmark::run_benchmark_blocking(
        host,
        port,
        &format!("TV ({})", host),
        benchmark::TargetCapabilities::default(),
        &sender_id,
        pin,
        |phase| {
            if !as_json {
                println!("  ... {}", phase.localize(lang));
            }
        },
    )
    .map_err(|e| anyhow::anyhow!(e))?;

    let rec = res.recommendation;
    let tr = match rec.transport {
        streamer::TransportChoice::Udp => "UDP+FEC",
        streamer::TransportChoice::Tcp => "TCP",
    };
    let mode = match rec.mode {
        streamer::StreamMode::Game => t.mode_game,
        streamer::StreamMode::Smooth => t.mode_smooth,
    };
    let codec = match rec.codec {
        streamer::CodecChoice::Auto => t.codec_auto,
        streamer::CodecChoice::Av1 => "AV1",
        streamer::CodecChoice::H265 => "H.265",
        streamer::CodecChoice::H264 => "H.264",
    };
    let audio = match rec.audio_codec {
        streamer::AudioCodecChoice::Auto => t.codec_auto,
        streamer::AudioCodecChoice::Opus => "Opus",
        streamer::AudioCodecChoice::Pcm => "PCM",
    };

    if as_json {
        let payload = serde_json::json!({
            "host": host,
            "port": port,
            "quality": format!("{:?}", res.quality).to_ascii_lowercase(),
            "throughput_mbps": res.throughput_mbps,
            "rtt_ms": {
                "avg": res.rtt_ms,
                "min": res.rtt_min_ms,
                "p95": res.rtt_p95_ms,
                "max": res.rtt_max_ms,
            },
            "jitter_ms": res.jitter_ms,
            "spike_count": res.spike_count,
            "note": res.reason.localize(i18n::Language::En),
            "recommended": {
                "resolution": rec.resolution.short_label(),
                "fps": rec.fps,
                "bitrate_mbps": rec.bitrate_mbps,
                "transport": tr,
                "mode": match rec.mode {
                    streamer::StreamMode::Game => "game",
                    streamer::StreamMode::Smooth => "smooth",
                },
                "codec": match rec.codec {
                    streamer::CodecChoice::Auto => "auto",
                    streamer::CodecChoice::Av1 => "av1",
                    streamer::CodecChoice::H265 => "h265",
                    streamer::CodecChoice::H264 => "h264",
                },
                "audio_codec": match rec.audio_codec {
                    streamer::AudioCodecChoice::Auto => "auto",
                    streamer::AudioCodecChoice::Opus => "opus",
                    streamer::AudioCodecChoice::Pcm => "pcm",
                },
                "adaptive_bitrate": rec.adaptive_bitrate,
                "color_10bit": rec.color_10bit,
            },
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!();
    println!("{:<20}: {}", "Quality", res.quality.localize(lang));
    println!(
        "{:<20}: {:.1} Mbps",
        t.metric_bandwidth, res.throughput_mbps
    );
    println!(
        "{:<20}: avg {:.1} ms (min {:.1} ms / p95 {:.1} ms / max {:.1} ms)",
        t.metric_latency, res.rtt_ms, res.rtt_min_ms, res.rtt_p95_ms, res.rtt_max_ms
    );
    println!(
        "{:<20}: {:.1} ms (spikes: {})",
        t.metric_jitter, res.jitter_ms, res.spike_count
    );
    println!("{:<20}: {}", "Note", res.reason.localize(lang));
    println!();
    println!("{}:", t.recommended_settings);
    println!(
        "  {:<14}: {} @ {} FPS",
        t.resolution,
        rec.resolution.short_label(),
        rec.fps
    );
    println!("  {:<14}: {} Mbps", t.bitrate, rec.bitrate_mbps);
    println!("  {:<14}: {}", t.transport, tr);
    println!("  {:<14}: {}", t.stream_mode, mode);
    println!("  {:<14}: {}", t.codec, codec);
    println!("  {:<14}: {}", t.tab_audio, audio);
    println!(
        "  {:<14}: {}",
        "ABR",
        if rec.adaptive_bitrate {
            t.abr_on
        } else {
            t.abr_off
        }
    );
    println!(
        "  {:<14}: {}",
        "10-bit",
        if rec.color_10bit { t.abr_on } else { t.abr_off }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn parse_cli_args_handles_discover_cast_and_errors() {
        assert_eq!(
            parse_cli_args(&s(&[])).unwrap(),
            CliAction::LaunchGui {
                start_minimized: false,
                cast_target: None,
            }
        );
        assert_eq!(
            parse_cli_args(&s(&["--discover", "--json", "--timeout", "5"])).unwrap(),
            CliAction::Discover {
                as_json: true,
                timeout_secs: 5,
            }
        );
        assert_eq!(
            parse_cli_args(&s(&["--discover", "--timeout=99"])).unwrap(),
            CliAction::Discover {
                as_json: false,
                timeout_secs: 15,
            }
        );
        assert_eq!(
            parse_cli_args(&s(&["--adb-scan"])).unwrap(),
            CliAction::AdbScan { as_json: false }
        );
        assert_eq!(
            parse_cli_args(&s(&["--adb-scan", "--json"])).unwrap(),
            CliAction::AdbScan { as_json: true }
        );
        assert_eq!(
            parse_cli_args(&s(&["--encoders"])).unwrap(),
            CliAction::Encoders { as_json: false }
        );
        assert_eq!(
            parse_cli_args(&s(&["--encoders", "--json"])).unwrap(),
            CliAction::Encoders { as_json: true }
        );
        assert_eq!(
            parse_cli_args(&s(&["--doctor"])).unwrap(),
            CliAction::Doctor { as_json: false }
        );
        assert_eq!(
            parse_cli_args(&s(&["--doctor", "--json"])).unwrap(),
            CliAction::Doctor { as_json: true }
        );
        assert!(parse_cli_args(&s(&["--doctor", "--discover"])).is_err());
        assert!(parse_cli_args(&s(&["--doctor", "--timeout", "3"])).is_err());
        assert!(parse_cli_args(&s(&["--encoders", "--discover"])).is_err());
        assert!(parse_cli_args(&s(&["--encoders", "--timeout", "3"])).is_err());
        assert!(parse_cli_args(&s(&["--adb-scan", "--discover"])).is_err());
        assert!(parse_cli_args(&s(&["--adb-scan", "--timeout", "3"])).is_err());
        assert_eq!(
            parse_cli_args(&s(&["--minimized", "--cast", "192.168.1.50"])).unwrap(),
            CliAction::LaunchGui {
                start_minimized: true,
                cast_target: Some("192.168.1.50".to_string()),
            }
        );
        assert_eq!(
            parse_cli_args(&s(&["--test-receiver", "--no-play"])).unwrap(),
            CliAction::TestReceiver { play_media: false }
        );
        assert_eq!(
            parse_cli_args(&s(&["--network-test", "192.168.1.50", "--json"])).unwrap(),
            CliAction::NetworkTest {
                ip: "192.168.1.50".to_string(),
                pin: None,
                as_json: true,
            }
        );
        assert_eq!(
            parse_cli_args(&s(&[
                "--network-test",
                "192.168.1.50",
                "--pin",
                "4821",
                "--json"
            ]))
            .unwrap(),
            CliAction::NetworkTest {
                ip: "192.168.1.50".to_string(),
                pin: Some("4821".to_string()),
                as_json: true,
            }
        );
        assert_eq!(
            parse_cli_args(&s(&["--network-test=192.168.1.50", "--pin=9001"])).unwrap(),
            CliAction::NetworkTest {
                ip: "192.168.1.50".to_string(),
                pin: Some("9001".to_string()),
                as_json: false,
            }
        );
        assert!(parse_cli_args(&s(&["--cast", "   "])).is_err());
        assert!(parse_cli_args(&s(&["--cast="])).is_err());
        assert!(parse_cli_args(&s(&["--network-test", "   "])).is_err());
        assert!(parse_cli_args(&s(&["--network-test", "192.168.1.50", "--pin", "   "])).is_err());
        assert!(parse_cli_args(&s(&["--network-test", "192.168.1.50", "--pin="])).is_err());
        assert!(parse_cli_args(&s(&["--pin", "1234"])).is_err());
        assert!(parse_cli_args(&s(&["--unknown-flag"])).is_err());
        assert!(parse_cli_args(&s(&["--discover", "--stop"])).is_err());
        assert!(parse_cli_args(&s(&["--stop", "--quit"])).is_err());
        assert!(parse_cli_args(&s(&["--no-play"])).is_err());
        assert!(parse_cli_args(&s(&["--timeout", "5"])).is_err());
        assert!(parse_cli_args(&s(&["--json"])).is_err());
        assert!(parse_cli_args(&s(&["--cast", "a", "--cast", "b"])).is_err());
        assert!(parse_cli_args(&s(&["--discover", "--timeout", "2", "--timeout=4"])).is_err());
        assert!(parse_cli_args(&s(&[
            "--network-test",
            "192.168.1.50",
            "--network-test=192.168.1.51"
        ]))
        .is_err());
        assert!(parse_cli_args(&s(&[
            "--network-test",
            "192.168.1.50",
            "--pin",
            "1234",
            "--pin=5678"
        ]))
        .is_err());
    }

    #[test]
    fn parse_host_port_handles_ipv4_ipv6_and_hostnames() {
        assert_eq!(
            parse_host_port("192.168.1.50", 53320).unwrap(),
            ("192.168.1.50".to_string(), 53320)
        );
        assert_eq!(
            parse_host_port("192.168.1.50:60000", 53320).unwrap(),
            ("192.168.1.50".to_string(), 60000)
        );
        assert_eq!(
            parse_host_port("192.168.1.50:0", 53320).unwrap(),
            ("192.168.1.50".to_string(), 53320)
        );
        assert_eq!(
            parse_host_port("[::1]:54000", 53320).unwrap(),
            ("::1".to_string(), 54000)
        );
        assert_eq!(
            parse_host_port("[::1]", 53320).unwrap(),
            ("::1".to_string(), 53320)
        );
        assert_eq!(
            parse_host_port("livingroom-tv.local:55555", 53320).unwrap(),
            ("livingroom-tv.local".to_string(), 55555)
        );
        assert_eq!(
            parse_host_port("  livingroom-tv.local  ", 53320).unwrap(),
            ("livingroom-tv.local".to_string(), 53320)
        );
        assert!(parse_host_port("", 53320).is_err());
        assert!(parse_host_port(":53320", 53320).is_err());
        assert!(parse_host_port("192.168.1.50:99999", 53320).is_err());
        assert!(parse_host_port("livingroom-tv.local:abc", 53320).is_err());
        assert!(parse_host_port("[::1", 53320).is_err());
        assert!(parse_host_port("[]", 53320).is_err());
        assert!(parse_host_port("192.168.1.50 extra", 53320).is_err());
        assert!(parse_host_port("0.0.0.0", 53320).is_err());
        assert!(parse_host_port("0.0.0.0:53320", 53320).is_err());
        assert!(parse_host_port("255.255.255.255", 53320).is_err());
        assert!(parse_host_port("224.0.0.1:53320", 53320).is_err());
        assert!(parse_host_port("::", 53320).is_err());
        assert!(parse_host_port("[ff02::1]:53320", 53320).is_err());
    }

    #[test]
    fn format_encoder_capabilities_renders_text_and_json() {
        let caps = streamer::EncoderCapabilities {
            nvenc_av1: true,
            nvenc_h265: true,
            nvenc_h264: true,
            vaapi_av1: false,
            vaapi_h265: true,
            vaapi_h264: true,
            x264: true,
            opus: true,
            gl_preprocess: true,
            vaapi_postproc: false,
            auto_encoder: "nvav1enc".to_string(),
            auto_codec: "av1".to_string(),
        };

        let text = format_encoder_capabilities(&caps, false).unwrap();
        assert!(text.contains("nvav1enc (av1)"));
        assert!(text.contains("NVENC          : AV1=yes, H.265=yes, H.264=yes"));
        assert!(text.contains("VA-API         : AV1=no, H.265=yes, H.264=yes"));
        assert!(text.contains("opusenc=yes"));

        let json_str = format_encoder_capabilities(&caps, true).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(val["auto_encoder"], "nvav1enc");
        assert_eq!(val["auto_codec"], "av1");
        assert_eq!(val["nvenc_av1"], true);
        assert_eq!(val["vaapi_postproc"], false);
    }

    #[test]
    fn format_doctor_report_renders_text_and_json() {
        let report = DoctorReport {
            version: "2.1.2".to_string(),
            session_type: "wayland".to_string(),
            wayland_display: Some("wayland-0".to_string()),
            desktop: Some("KDE".to_string()),
            gstreamer_ok: true,
            encoders: Some(streamer::EncoderCapabilities {
                nvenc_av1: false,
                nvenc_h265: true,
                nvenc_h264: true,
                vaapi_av1: false,
                vaapi_h265: false,
                vaapi_h264: false,
                x264: true,
                opus: true,
                gl_preprocess: true,
                vaapi_postproc: false,
                auto_encoder: "nvh265enc".to_string(),
                auto_codec: "h265".to_string(),
            }),
            uinput_writable: false,
            pactl_available: true,
            adb_binary: Some("adb".to_string()),
            config_path: Some("/home/user/.config/localcast/settings.json".to_string()),
            autostart_enabled: true,
            lan_ips: vec!["192.168.1.10".to_string()],
        };

        let text = format_doctor_report(&report, false).unwrap();
        assert!(text.contains("LocalCast Doctor v2.1.2"));
        assert!(text.contains("wayland (desktop: KDE)"));
        assert!(text.contains("nvh265enc (h265) [opus=yes]"));
        assert!(text.contains("add user to 'input' group"));
        assert!(text.contains("192.168.1.10"));

        let json_str = format_doctor_report(&report, true).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(val["session_type"], "wayland");
        assert_eq!(val["uinput_writable"], false);
        assert_eq!(val["pactl_available"], true);
        assert_eq!(val["adb_binary"], "adb");
        assert_eq!(val["encoders"]["auto_encoder"], "nvh265enc");
    }
}
