mod adb_install;
mod audio;
mod diag_log;
mod discovery;
mod gamepad;
mod gui;
mod i18n;
mod portal;
mod protocol;
mod settings;
mod streamer;
mod test_receiver;
mod tray;
mod udp_transport;

use anyhow::Result;

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--test-receiver") {
        let play_media = !args.iter().any(|a| a == "--no-play");
        return test_receiver::run_test_receiver(play_media);
    }

    gstreamer::init()?;
    gui::run_gui();
    Ok(())
}
