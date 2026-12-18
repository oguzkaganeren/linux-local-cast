use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

const SINK_SILENT: &str = "localcast_silent_tv";
const SINK_APP: &str = "localcast_app_tv";

fn pactl() -> Command {
    let mut cmd = Command::new("pactl");
    cmd.env("LC_ALL", "C");
    cmd
}

/// Returns the default PipeWire/PulseAudio sink name (e.g. "alsa_output...").
pub fn get_default_sink() -> Option<String> {
    let output = pactl().arg("get-default-sink").output().ok()?;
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

/// Lists non-LocalCast sinks so crash recovery can restore a real hardware output.
fn find_first_real_sink() -> Option<String> {
    let output = pactl().args(["list", "short", "sinks"]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let mut cols = line.split_whitespace();
        let _id = cols.next();
        if let Some(name) = cols.next() {
            if name != SINK_SILENT && name != SINK_APP {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn orig_sink_state_path() -> Option<std::path::PathBuf> {
    if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
        let t = rt.trim();
        if !t.is_empty() {
            let p = std::path::PathBuf::from(t);
            if p.is_dir() {
                return Some(p.join("localcast-orig-sink"));
            }
        }
    }
    crate::settings::config_path().and_then(|p| p.parent().map(|d| d.join("orig-sink")))
}

fn persist_original_sink(sink: &str) {
    if let Some(path) = orig_sink_state_path() {
        let _ = std::fs::write(path, sink);
    }
}

fn take_persisted_original_sink() -> Option<String> {
    let path = orig_sink_state_path()?;
    let raw = std::fs::read_to_string(&path).ok();
    let _ = std::fs::remove_file(&path);
    raw.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != SINK_SILENT && s != SINK_APP)
}

fn clear_persisted_original_sink() {
    if let Some(path) = orig_sink_state_path() {
        let _ = std::fs::remove_file(path);
    }
}

fn list_short_sinks() -> Vec<(String, String)> {
    let Ok(output) = pactl().args(["list", "short", "sinks"]).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let id = cols.next()?.to_string();
            let name = cols.next()?.to_string();
            Some((id, name))
        })
        .collect()
}

/// Cleans up orphaned LocalCast virtual null-sinks left behind after a crash or SIGKILL,
/// ensuring PC speakers are never stuck muted on a dead virtual sink.
pub fn cleanup_orphaned_null_sinks() {
    let Ok(output) = pactl().args(["list", "short", "modules"]).output() else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut orphan_ids: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.contains("module-null-sink")
            && (line.contains(SINK_SILENT) || line.contains(SINK_APP))
        {
            if let Some(id) = line.split_whitespace().next() {
                orphan_ids.push(id.to_string());
            }
        }
    }
    if orphan_ids.is_empty() {
        clear_persisted_original_sink();
        return;
    }

    let sinks = list_short_sinks();
    let lc_sink_ids: Vec<String> = sinks
        .iter()
        .filter(|(_, name)| name == SINK_SILENT || name == SINK_APP)
        .map(|(id, _)| id.clone())
        .collect();
    let persisted =
        take_persisted_original_sink().filter(|orig| sinks.iter().any(|(_, name)| name == orig));
    let fallback_sink = persisted.or_else(find_first_real_sink);
    if let Some(ref real_sink) = fallback_sink {
        if let Some(cur_default) = get_default_sink() {
            if cur_default == SINK_SILENT || cur_default == SINK_APP {
                let _ = pactl().args(["set-default-sink", real_sink]).status();
            }
        }
        // Only move streams currently attached to a LocalCast virtual sink (leave other devices untouched).
        for inp in list_sink_inputs() {
            let on_lc = inp
                .sink_id
                .as_ref()
                .is_some_and(|sid| lc_sink_ids.contains(sid));
            if on_lc || lc_sink_ids.is_empty() {
                let _ = pactl()
                    .args(["move-sink-input", &inp.id, real_sink])
                    .status();
            }
        }
    }
    for mod_id in &orphan_ids {
        let _ = pactl().args(["unload-module", mod_id]).status();
    }
    log::info!(
        "Cleaned up {} orphaned LocalCast virtual audio sink(s)",
        orphan_ids.len()
    );
}

#[derive(Debug, Clone)]
struct SinkInputInfo {
    id: String,
    app_name: String,
    sink_id: Option<String>,
}

fn parse_sink_inputs(text: &str) -> Vec<SinkInputInfo> {
    let mut results = Vec::new();
    let mut current_id: Option<String> = None;
    let mut current_app: Option<String> = None;
    let mut current_sink: Option<String> = None;

    let flush = |id: &mut Option<String>,
                 app: &mut Option<String>,
                 sink: &mut Option<String>,
                 out: &mut Vec<SinkInputInfo>| {
        let s = sink.take();
        if let (Some(i), Some(a)) = (id.take(), app.take()) {
            if !a.is_empty() {
                out.push(SinkInputInfo {
                    id: i,
                    app_name: a,
                    sink_id: s,
                });
            }
        } else {
            *id = None;
            *app = None;
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Sink Input #") {
            flush(
                &mut current_id,
                &mut current_app,
                &mut current_sink,
                &mut results,
            );
            current_id = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("Sink:") {
            let sid = rest.trim().to_string();
            if !sid.is_empty() {
                current_sink = Some(sid);
            }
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
    flush(
        &mut current_id,
        &mut current_app,
        &mut current_sink,
        &mut results,
    );
    results
}

fn list_sink_inputs() -> Vec<SinkInputInfo> {
    let Ok(output) = pactl().args(["list", "sink-inputs"]).output() else {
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
    apps.sort_by_key(|a| a.to_lowercase());
    apps
}

/// RAII guard for PipeWire/PulseAudio audio capture routing.
/// Supports:
/// - Disabled audio (no-op: never touches PC sinks or spawns null-sinks)
/// - Default system audio (`<default-sink>.monitor`)
/// - Auto-muting PC speakers while streaming (routes audio through a temporary virtual null-sink)
/// - Capturing a single specific application's audio stream (moves existing AND newly spawned
///   sink-inputs matching that application in real time via `pactl subscribe`)
///
/// Automatically restores the original sink & unloads any temporary virtual sink on Drop.
pub struct AudioCaptureGuard {
    pub monitor_source: Option<String>,
    null_module_id: Option<String>,
    original_default_sink: Option<String>,
    switched_default_sink: bool,
    moved_input_ids: Arc<Mutex<Vec<String>>>,
    watcher_stop: Arc<AtomicBool>,
    watcher_child: Arc<Mutex<Option<Child>>>,
    watcher_handle: Option<JoinHandle<()>>,
}

impl AudioCaptureGuard {
    /// Creates an inactive guard when audio streaming is disabled.
    pub fn disabled() -> Self {
        Self {
            monitor_source: None,
            null_module_id: None,
            original_default_sink: None,
            switched_default_sink: false,
            moved_input_ids: Arc::new(Mutex::new(Vec::new())),
            watcher_stop: Arc::new(AtomicBool::new(true)),
            watcher_child: Arc::new(Mutex::new(None)),
            watcher_handle: None,
        }
    }

    pub fn prepare(mute_pc_speakers: bool, app_filter: Option<&str>) -> Self {
        let app_filter = app_filter.map(str::trim).filter(|s| !s.is_empty());
        let original_sink = get_default_sink()
            .filter(|s| s != SINK_SILENT && s != SINK_APP)
            .or_else(find_first_real_sink);

        // Standard capture when neither PC auto-mute nor per-app isolation is requested
        if !mute_pc_speakers && app_filter.is_none() {
            return Self {
                monitor_source: original_sink.map(|s| format!("{}.monitor", s)),
                null_module_id: None,
                original_default_sink: None,
                switched_default_sink: false,
                moved_input_ids: Arc::new(Mutex::new(Vec::new())),
                watcher_stop: Arc::new(AtomicBool::new(true)),
                watcher_child: Arc::new(Mutex::new(None)),
                watcher_handle: None,
            };
        }

        let sink_name = if app_filter.is_some() {
            SINK_APP
        } else {
            SINK_SILENT
        };
        let load_out = pactl()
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
                moved_input_ids: Arc::new(Mutex::new(Vec::new())),
                watcher_stop: Arc::new(AtomicBool::new(true)),
                watcher_child: Arc::new(Mutex::new(None)),
                watcher_handle: None,
            };
        };

        let mut switched_default = false;
        let moved_ids = Arc::new(Mutex::new(Vec::new()));
        let inputs = list_sink_inputs();
        let watcher_stop = Arc::new(AtomicBool::new(false));
        let watcher_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let mut watcher_handle = None;

        if let Some(target_app) = app_filter {
            let mut moved_count = 0usize;
            for inp in inputs {
                if inp.app_name.eq_ignore_ascii_case(target_app)
                    && pactl()
                        .args(["move-sink-input", &inp.id, sink_name])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false)
                {
                    if let Ok(mut list) = moved_ids.lock() {
                        list.push(inp.id);
                    }
                    moved_count += 1;
                }
            }
            log::info!(
                "Isolated app audio '{}' ({} stream(s)) to {}",
                target_app,
                moved_count,
                sink_name
            );

            // Spawn live `pactl subscribe` watcher so newly opened tabs/games matching `target_app`
            // are moved to the isolated TV sink automatically during the cast session!
            let target_owned = target_app.to_string();
            let sink_owned = sink_name.to_string();
            let moved_ref = moved_ids.clone();
            let stop_ref = watcher_stop.clone();
            let child_ref = watcher_child.clone();
            watcher_handle = Some(thread::spawn(move || {
                let Ok(mut child) = pactl()
                    .arg("subscribe")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                else {
                    return;
                };
                let Some(stdout) = child.stdout.take() else {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                };
                {
                    let mut slot = child_ref.lock().unwrap_or_else(|e| e.into_inner());
                    if stop_ref.load(Ordering::SeqCst) {
                        let _ = child.kill();
                        let _ = child.wait();
                        return;
                    }
                    *slot = Some(child);
                }

                let reader = BufReader::new(stdout);
                for line_res in reader.lines() {
                    if stop_ref.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(line) = line_res else {
                        break;
                    };
                    if line.contains("on sink-input") && line.contains("'remove'") {
                        if let Some(removed_id) = line.rsplit('#').next().map(str::trim) {
                            if let Ok(mut list) = moved_ref.lock() {
                                list.retain(|id| id != removed_id);
                            }
                        }
                    } else if line.contains("on sink-input")
                        && (line.contains("'new'") || line.contains("'change'"))
                    {
                        for inp in list_sink_inputs() {
                            if inp.app_name.eq_ignore_ascii_case(&target_owned) {
                                let already = moved_ref
                                    .lock()
                                    .map(|l| l.contains(&inp.id))
                                    .unwrap_or(false);
                                if !already
                                    && pactl()
                                        .args(["move-sink-input", &inp.id, &sink_owned])
                                        .status()
                                        .map(|s| s.success())
                                        .unwrap_or(false)
                                {
                                    if let Ok(mut list) = moved_ref.lock() {
                                        list.push(inp.id);
                                    }
                                }
                            }
                        }
                    }
                }
            }));
        } else if mute_pc_speakers {
            if let Some(ref orig) = original_sink {
                persist_original_sink(orig);
            }
            if pactl()
                .args(["set-default-sink", sink_name])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
            {
                switched_default = true;
            }
            let mut moved_count = 0usize;
            for inp in inputs {
                if pactl()
                    .args(["move-sink-input", &inp.id, sink_name])
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
                {
                    if let Ok(mut list) = moved_ids.lock() {
                        list.push(inp.id);
                    }
                    moved_count += 1;
                }
            }
            log::info!(
                "Auto-muted PC speakers via virtual sink {} (moved {} stream(s))",
                sink_name,
                moved_count
            );
        }

        Self {
            monitor_source: Some(format!("{}.monitor", sink_name)),
            null_module_id: Some(module_id),
            original_default_sink: original_sink,
            switched_default_sink: switched_default,
            moved_input_ids: moved_ids,
            watcher_stop,
            watcher_child,
            watcher_handle,
        }
    }
}

impl Drop for AudioCaptureGuard {
    fn drop(&mut self) {
        {
            let mut slot = self.watcher_child.lock().unwrap_or_else(|e| e.into_inner());
            self.watcher_stop.store(true, Ordering::SeqCst);
            if let Some(mut child) = slot.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        if let Some(handle) = self.watcher_handle.take() {
            let _ = handle.join();
        }

        let moved_ids = self
            .moved_input_ids
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default();

        if let Some(ref orig_sink) = self.original_default_sink {
            if self.switched_default_sink {
                let _ = pactl().args(["set-default-sink", orig_sink]).status();
            }
            for id in &moved_ids {
                let _ = pactl().args(["move-sink-input", id, orig_sink]).status();
            }
            if self.switched_default_sink {
                let lc_sink_ids: Vec<String> = list_short_sinks()
                    .into_iter()
                    .filter(|(_, name)| name == SINK_SILENT || name == SINK_APP)
                    .map(|(id, _)| id)
                    .collect();
                for inp in list_sink_inputs() {
                    let on_lc = inp
                        .sink_id
                        .as_ref()
                        .is_some_and(|sid| lc_sink_ids.contains(sid));
                    if !moved_ids.contains(&inp.id) && (on_lc || lc_sink_ids.is_empty()) {
                        let _ = pactl()
                            .args(["move-sink-input", &inp.id, orig_sink])
                            .status();
                    }
                }
            }
        }
        clear_persisted_original_sink();
        if let Some(ref mod_id) = self.null_module_id {
            let _ = pactl().args(["unload-module", mod_id]).status();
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

    #[test]
    fn disabled_guard_does_not_enable_monitor() {
        let guard = AudioCaptureGuard::disabled();
        assert!(guard.monitor_source.is_none());
        assert!(guard.null_module_id.is_none());
    }
}
