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

    let start_minimized = args.iter().any(|a| a == "--minimized");
    let stop_only = args.iter().any(|a| a == "--stop");
    let quit_only = args.iter().any(|a| a == "--quit");
    let mut cast_target: Option<String> = None;
    let mut idx = 0;
    while idx < args.len() {
        if args[idx] == "--cast" {
            if let Some(next) = args.get(idx + 1) {
                cast_target = Some(next.clone());
                idx += 2;
                continue;
            }
        } else if let Some(rest) = args[idx].strip_prefix("--cast=") {
            if !rest.trim().is_empty() {
                cast_target = Some(rest.trim().to_string());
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
        log::info!("Forwarded command {:?} to existing LocalCast instance", ipc_cmd);
        return Ok(());
    }

    // Recover from any orphaned virtual audio null-sinks left behind by a prior crash/SIGKILL
    audio::cleanup_orphaned_null_sinks();
    install_signal_handlers();

    let instance_guard = SingleInstanceGuard::bind();
    gstreamer::init()?;

    gui::run_gui(GuiLaunchOptions {
        start_minimized,
        initial_cast_target: cast_target,
        instance_guard,
    });
    Ok(())
}
