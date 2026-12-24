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
           --network-test <IP>    Run a LAN network test against a TV IP and print recommended settings\n\
           --test-receiver        Run local PC receiver simulator (add --no-play for counters only)\n\
           -v, --version          Print version\n\
           -h, --help             Print this help message",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return Ok(());
    }
    if args.iter().any(|a| a == "-v" || a == "--version") {
        println!("localcast {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--test-receiver") {
        let play_media = !args.iter().any(|a| a == "--no-play");
        return test_receiver::run_test_receiver(play_media);
    }

    let mut network_test_ip: Option<String> = None;
    {
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--network-test" {
                match args.get(i + 1) {
                    Some(next) if !next.starts_with('-') => {
                        network_test_ip = Some(next.clone());
                        break;
                    }
                    _ => anyhow::bail!("--network-test requires a TV IP address"),
                }
            } else if let Some(rest) = args[i].strip_prefix("--network-test=") {
                if !rest.trim().is_empty() {
                    network_test_ip = Some(rest.trim().to_string());
                    break;
                }
                anyhow::bail!("--network-test requires a TV IP address");
            }
            i += 1;
        }
    }
    if let Some(ip) = network_test_ip {
        return run_cli_network_test(&ip);
    }

    let start_minimized = args.iter().any(|a| a == "--minimized");
    let stop_only = args.iter().any(|a| a == "--stop");
    let quit_only = args.iter().any(|a| a == "--quit");
    let mut cast_target: Option<String> = None;
    let mut idx = 0;
    while idx < args.len() {
        if args[idx] == "--cast" {
            match args.get(idx + 1) {
                Some(next) if !next.starts_with('-') => {
                    cast_target = Some(next.clone());
                    idx += 2;
                    continue;
                }
                _ => anyhow::bail!("--cast requires a TV IP address or name"),
            }
        } else if let Some(rest) = args[idx].strip_prefix("--cast=") {
            if !rest.trim().is_empty() {
                cast_target = Some(rest.trim().to_string());
            } else {
                anyhow::bail!("--cast requires a TV IP address or name");
            }
        }
        idx += 1;
    }

    if stop_only {
        if try_send_to_running(&InstanceCommand::StopCast) {
            return Ok(());
        }
        eprintln!("No running LocalCast instance found.");
        return Ok(());
    }
    if quit_only {
        if try_send_to_running(&InstanceCommand::Quit) {
            return Ok(());
        }
        return Ok(());
    }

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

fn parse_host_port(input: &str, default_port: u16) -> (String, u16) {
    let trimmed = input.trim();
    if let Ok(sa) = trimmed.parse::<std::net::SocketAddr>() {
        (sa.ip().to_string(), sa.port())
    } else if let Ok(addr) = trimmed.parse::<std::net::IpAddr>() {
        (addr.to_string(), default_port)
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        if let Ok(port_num) = p.parse::<u16>() {
            (
                h.trim_start_matches('[').trim_end_matches(']').to_string(),
                port_num,
            )
        } else {
            (trimmed.to_string(), default_port)
        }
    } else {
        (trimmed.to_string(), default_port)
    }
}

fn run_cli_network_test(ip: &str) -> Result<()> {
    let saved = settings::load();
    let lang = saved.lang;
    let t = i18n::strings(lang);
    let sender_id = if saved.client_id.trim().is_empty() {
        settings::generate_client_id()
    } else {
        saved.client_id
    };

    let (host, port) = parse_host_port(ip, protocol::STREAM_PORT);
    let host = host.as_str();

    println!("{} -> {}:{}", t.lan_test, host, port);
    let res = benchmark::run_benchmark_blocking(
        host,
        port,
        &format!("TV ({})", host),
        benchmark::TargetCapabilities::default(),
        &sender_id,
        None,
        |phase| println!("  ... {}", phase.localize(lang)),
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

    #[test]
    fn parse_host_port_handles_ipv4_ipv6_and_hostnames() {
        assert_eq!(
            parse_host_port("192.168.1.50", 53320),
            ("192.168.1.50".to_string(), 53320)
        );
        assert_eq!(
            parse_host_port("192.168.1.50:60000", 53320),
            ("192.168.1.50".to_string(), 60000)
        );
        assert_eq!(
            parse_host_port("[::1]:54000", 53320),
            ("::1".to_string(), 54000)
        );
        assert_eq!(
            parse_host_port("livingroom-tv.local:55555", 53320),
            ("livingroom-tv.local".to_string(), 55555)
        );
        assert_eq!(
            parse_host_port("  livingroom-tv.local  ", 53320),
            ("livingroom-tv.local".to_string(), 53320)
        );
    }
}
