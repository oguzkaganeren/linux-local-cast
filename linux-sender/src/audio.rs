use std::process::Command;

/// Returns the default PipeWire/PulseAudio monitor source name (e.g. "alsa_output...monitor")
/// so GStreamer's `pulsesrc` captures desktop/system audio cleanly.
pub fn get_default_audio_monitor() -> Option<String> {
    let output = Command::new("pactl")
        .arg("get-default-sink")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sink = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if sink.is_empty() {
        None
    } else {
        Some(format!("{}.monitor", sink))
    }
}
