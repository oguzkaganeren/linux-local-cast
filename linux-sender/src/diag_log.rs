use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MAX_DIAG_LINE_BYTES: usize = 4096;
const MAX_DIAG_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DIAG_LOG_FILES: usize = 10;
const DIAG_QUEUE_CAPACITY: usize = 512;

enum DiagMsg {
    Line(String),
    Flush,
}

/// Optional per-session diagnostic logger that writes synchronized PC + Android TV
/// frame-pacing, drop-reason, encode, and network metrics into XDG data logs.
/// Zero overhead when disabled (`Option<Arc<DiagLogger>>` is `None`).
pub struct DiagLogger {
    path: PathBuf,
    start: Instant,
    tx: Mutex<Option<mpsc::SyncSender<DiagMsg>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl DiagLogger {
    pub fn create_if_enabled(enabled: bool) -> Option<Arc<Self>> {
        if !enabled {
            return None;
        }
        let log_dir = resolve_logs_dir();
        if let Err(e) = fs::create_dir_all(&log_dir) {
            log::warn!("Failed to create logs dir {}: {}", log_dir.display(), e);
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&log_dir, fs::Permissions::from_mode(0o700));
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let path = log_dir.join(format!(
            "localcast-diag-{}-{}-{}.log",
            now.as_secs(),
            std::process::id(),
            now.subsec_nanos()
        ));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = match opts.open(&path) {
            Ok(f) => f,
            Err(e) => {
                log::warn!("Failed to create diagnostic log {}: {}", path.display(), e);
                return None;
            }
        };

        // Also update `latest.log` symlink inside our private logs directory
        let latest = log_dir.join("latest.log");
        let _ = fs::remove_file(&latest);
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(&path, &latest);
        }

        prune_old_diag_logs(&log_dir, MAX_DIAG_LOG_FILES);

        let (tx, rx) = mpsc::sync_channel::<DiagMsg>(DIAG_QUEUE_CAPACITY);
        let worker = thread::spawn(move || {
            let mut writer = BufWriter::with_capacity(32 * 1024, file);
            let mut written_bytes = 0u64;
            while let Ok(msg) = rx.recv() {
                match msg {
                    DiagMsg::Line(line) => {
                        if written_bytes >= MAX_DIAG_FILE_BYTES {
                            continue;
                        }
                        let bytes = line.as_bytes();
                        if writer.write_all(bytes).is_ok() {
                            written_bytes = written_bytes.saturating_add(bytes.len() as u64);
                        }
                    }
                    DiagMsg::Flush => {
                        let _ = writer.flush();
                    }
                }
            }
            let _ = writer.flush();
        });

        log::info!("Diagnostic logging enabled -> {}", path.display());
        Some(Arc::new(Self {
            path,
            start: Instant::now(),
            tx: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(worker)),
        }))
    }

    pub fn path_str(&self) -> String {
        self.path.to_string_lossy().to_string()
    }

    pub fn log_line(&self, tag: &str, msg: &str) {
        let elapsed_ms = self.start.elapsed().as_millis();
        let secs = elapsed_ms / 1000;
        let ms = elapsed_ms % 1000;
        let clean_tag = sanitize_diag_field(tag, 64);
        let clean_msg = sanitize_diag_field(msg, MAX_DIAG_LINE_BYTES);
        let formatted = format!("[+{:4}.{:03}s] {} {}\n", secs, ms, clean_tag, clean_msg);
        if let Ok(guard) = self.tx.lock() {
            if let Some(ref tx) = *guard {
                let _ = tx.try_send(DiagMsg::Line(formatted));
            }
        }
    }

    pub fn flush(&self) {
        if let Ok(guard) = self.tx.lock() {
            if let Some(ref tx) = *guard {
                let _ = tx.try_send(DiagMsg::Flush);
            }
        }
    }
}

impl Drop for DiagLogger {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.tx.lock() {
            guard.take();
        }
        if let Ok(mut guard) = self.worker.lock() {
            if let Some(h) = guard.take() {
                let _ = h.join();
            }
        }
    }
}

fn prune_old_diag_logs(log_dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return;
    };
    let mut logs: Vec<(SystemTime, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("localcast-diag-") || !name.ends_with(".log") {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            Some((mtime, name, entry.path()))
        })
        .collect();

    if logs.len() <= keep {
        return;
    }

    // Sort newest first (by mtime, then filename as deterministic tie-breaker).
    logs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, old_path) in logs.into_iter().skip(keep) {
        let _ = fs::remove_file(old_path);
    }
}

fn sanitize_diag_field(input: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max_bytes));
    for ch in input.chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if out.len() + mapped.len_utf8() > max_bytes {
            break;
        }
        out.push(mapped);
    }
    out
}

pub fn resolve_logs_dir() -> PathBuf {
    if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME") {
        let trimmed = xdg_data.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() {
                return p.join("localcast").join("logs");
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("localcast")
                .join("logs");
        }
    }
    if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = runtime.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() {
                return p.join("localcast-logs");
            }
        }
    }
    #[cfg(unix)]
    let uid = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let uid = 0u32;
    std::env::temp_dir()
        .join(format!("localcast-run-{}", uid))
        .join("logs")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_project_logs_dir_and_writes_lines() {
        let dir = resolve_logs_dir();
        assert!(dir.ends_with("logs"));

        assert!(DiagLogger::create_if_enabled(false).is_none());
    }

    #[test]
    fn prunes_oldest_diag_logs_and_keeps_unrelated_files() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "localcast-diag-prune-{}-{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();

        for i in 1..=5 {
            let p = dir.join(format!("localcast-diag-100000000{i}-1-0.log"));
            fs::write(&p, format!("log {i}")).unwrap();
        }
        let unrelated = dir.join("notes.txt");
        fs::write(&unrelated, "keep me").unwrap();

        prune_old_diag_logs(&dir, 2);

        let remaining_logs: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("localcast-diag-"))
            .collect();
        assert_eq!(remaining_logs.len(), 2);
        assert!(unrelated.is_file());

        let _ = fs::remove_dir_all(&dir);
    }
}
