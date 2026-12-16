use std::process::Command;

/// Returns the default PipeWire/PulseAudio sink name (e.g. "alsa_output...").
pub fn get_default_sink() -> Option<String> {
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
        Some(sink)
    }
}

#[derive(Debug, Clone)]
struct SinkInputInfo {
    id: String,
    app_name: String,
}

fn parse_sink_inputs(text: &str) -> Vec<SinkInputInfo> {
    let mut results = Vec::new();
    let mut current_id: Option<String> = None;
    let mut current_app: Option<String> = None;

    let flush = |id: &mut Option<String>,
                 app: &mut Option<String>,
                 out: &mut Vec<SinkInputInfo>| {
        if let (Some(i), Some(a)) = (id.take(), app.take()) {
            if !a.is_empty() {
                out.push(SinkInputInfo { id: i, app_name: a });
            }
        } else {
            *id = None;
            *app = None;
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Sink Input #") {
            flush(&mut current_id, &mut current_app, &mut results);
            current_id = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("application.name = ") {
            let clean = rest.trim().trim_matches('"').to_string();
            if !clean.is_empty() {
                current_app = Some(clean);
            }
        } else if current_app.is_none() {
            if let Some(rest) = trimmed.strip_prefix("media.name = ") {
                let clean = rest.trim().trim_matches('"').to_string();
                if !clean.is_empty() {
                    current_app = Some(clean);
                }
            }
        }
    }
    flush(&mut current_id, &mut current_app, &mut results);
    results
}

fn list_sink_inputs() -> Vec<SinkInputInfo> {
    let Ok(output) = Command::new("pactl").args(["list", "sink-inputs"]).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_sink_inputs(&String::from_utf8_lossy(&output.stdout))
}

/// Lists unique application names currently playing audio on PipeWire/PulseAudio.
pub fn list_audio_apps() -> Vec<String> {
    let mut apps: Vec<String> = Vec::new();
    for input in list_sink_inputs() {
        if !apps.iter().any(|a| a.eq_ignore_ascii_case(&input.app_name)) {
            apps.push(input.app_name);
        }
    }
    apps.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
    apps
}

/// RAII guard for PipeWire/PulseAudio audio capture routing.
/// Supports:
/// - Default system audio (`<default-sink>.monitor`)
/// - Auto-muting PC speakers while streaming (routes audio through a temporary virtual null-sink)
/// - Capturing a single specific application's audio stream (moves only that app's sink-inputs)
/// Automatically restores the original sink & unloads any temporary virtual sink on Drop.
pub struct AudioCaptureGuard {
    pub monitor_source: Option<String>,
    null_module_id: Option<String>,
    original_default_sink: Option<String>,
    switched_default_sink: bool,
    moved_input_ids: Vec<String>,
}

impl AudioCaptureGuard {
    pub fn prepare(mute_pc_speakers: bool, app_filter: Option<&str>) -> Self {
        let app_filter = app_filter.map(str::trim).filter(|s| !s.is_empty());
        let original_sink = get_default_sink();

        // Standard capture when neither PC auto-mute nor per-app isolation is requested
        if !mute_pc_speakers && app_filter.is_none() {
            return Self {
                monitor_source: original_sink.map(|s| format!("{}.monitor", s)),
                null_module_id: None,
                original_default_sink: None,
                switched_default_sink: false,
                moved_input_ids: Vec::new(),
            };
        }

        // Create a temporary PipeWire/PulseAudio virtual null-sink so we can capture clean audio
        // without muting the monitor or leaking sound to PC speakers.
        let sink_name = if app_filter.is_some() {
            "localcast_app_tv"
        } else {
            "localcast_silent_tv"
        };
        let load_out = Command::new("pactl")
            .args([
                "load-module",
                "module-null-sink",
                &format!("sink_name={}", sink_name),
                "sink_properties=device.description=LocalCast_TV",
            ])
            .output();

        let module_id = match load_out {
            Ok(out) if out.status.success() => {
                let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if id.is_empty() {
                    None
                } else {
                    Some(id)
                }
            }
            _ => None,
        };

        let Some(module_id) = module_id else {
            log::warn!("Could not load module-null-sink; falling back to default audio monitor");
            return Self {
                monitor_source: original_sink.map(|s| format!("{}.monitor", s)),
                null_module_id: None,
                original_default_sink: None,
                switched_default_sink: false,
                moved_input_ids: Vec::new(),
            };
        };

        let mut switched_default = false;
        let mut moved_ids = Vec::new();
        let inputs = list_sink_inputs();

        if let Some(target_app) = app_filter {
            // Move only the selected application's audio streams to the virtual sink
            for inp in inputs {
                if inp.app_name.eq_ignore_ascii_case(target_app) {
                    if Command::new("pactl")
                        .args(["move-sink-input", &inp.id, sink_name])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false)
                    {
                        moved_ids.push(inp.id);
                    }
                }
            }
            log::info!(
                "Isolated app audio '{}' ({} stream(s)) to {}",
                target_app,
                moved_ids.len(),
                sink_name
            );
        } else if mute_pc_speakers {
            // Switch default sink to virtual null-sink and move all active playback streams to it
            if Command::new("pactl")
                .args(["set-default-sink", sink_name])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
            {
                switched_default = true;
            }
            for inp in inputs {
                if Command::new("pactl")
                    .args(["move-sink-input", &inp.id, sink_name])
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
                {
                    moved_ids.push(inp.id);
                }
            }
            log::info!(
                "Auto-muted PC speakers via virtual sink {} (moved {} stream(s))",
                sink_name,
                moved_ids.len()
            );
        }

        Self {
            monitor_source: Some(format!("{}.monitor", sink_name)),
            null_module_id: Some(module_id),
            original_default_sink: original_sink,
            switched_default_sink: switched_default,
            moved_input_ids: moved_ids,
        }
    }
}

impl Drop for AudioCaptureGuard {
    fn drop(&mut self) {
        if let Some(ref orig_sink) = self.original_default_sink {
            if self.switched_default_sink {
                let _ = Command::new("pactl")
                    .args(["set-default-sink", orig_sink])
                    .status();
            }
            for id in &self.moved_input_ids {
                let _ = Command::new("pactl")
                    .args(["move-sink-input", id, orig_sink])
                    .status();
            }
            // Also move any newly spawned streams on the virtual sink back before unloading it
            if self.switched_default_sink {
                for inp in list_sink_inputs() {
                    if !self.moved_input_ids.contains(&inp.id) {
                        let _ = Command::new("pactl")
                            .args(["move-sink-input", &inp.id, orig_sink])
                            .status();
                    }
                }
            }
        }
        if let Some(ref mod_id) = self.null_module_id {
            let _ = Command::new("pactl")
                .args(["unload-module", mod_id])
                .status();
            log::info!("Restored PC audio sink and unloaded temporary virtual sink");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pactl_sink_inputs_cleanly() {
        let sample = r#"
Sink Input #42
	Driver: PipeWire
	Properties:
		application.name = "Counter-Strike 2"
		media.name = "Audio Stream"

Sink Input #55
	Driver: PipeWire
	Properties:
		application.name = "Firefox"
"#;
        let parsed = parse_sink_inputs(sample);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "42");
        assert_eq!(parsed[0].app_name, "Counter-Strike 2");
        assert_eq!(parsed[1].id, "55");
        assert_eq!(parsed[1].app_name, "Firefox");
    }
}
