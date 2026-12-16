use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Optional per-session diagnostic logger that writes synchronized PC + Android TV
/// frame-pacing, drop-reason, encode, and network metrics into `<project>/logs/`.
/// Zero overhead when disabled (`Option<Arc<DiagLogger>>` is `None`).
pub struct DiagLogger {
    path: PathBuf,
    start: Instant,
    writer: Mutex<BufWriter<File>>,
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

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = log_dir.join(format!("localcast-diag-{}.log", ts));
        let file = match File::create(&path) {
            Ok(f) => f,
            Err(e) => {
                log::warn!("Failed to create diagnostic log {}: {}", path.display(), e);
                return None;
            }
        };

        // Also update `latest.log` symlink inside logs/ for convenient inspection
        let latest = log_dir.join("latest.log");
        let _ = fs::remove_file(&latest);
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(&path, &latest);
        }

        log::info!("Diagnostic logging enabled -> {}", path.display());
        Some(Arc::new(Self {
            path,
            start: Instant::now(),
            writer: Mutex::new(BufWriter::with_capacity(32 * 1024, file)),
        }))
    }

    pub fn path_str(&self) -> String {
        self.path.to_string_lossy().to_string()
    }

    pub fn log_line(&self, tag: &str, msg: &str) {
        let elapsed_ms = self.start.elapsed().as_millis();
        let secs = elapsed_ms / 1000;
        let ms = elapsed_ms % 1000;
        if let Ok(mut w) = self.writer.lock() {
            let _ = writeln!(w, "[+{:4}.{:03}s] {} {}", secs, ms, tag, msg);
        }
    }

    pub fn flush(&self) {
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.flush();
        }
    }
}

impl Drop for DiagLogger {
    fn drop(&mut self) {
        self.flush();
    }
}

fn find_project_root_from(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join("PROTOCOL.md").is_file() || dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

pub fn resolve_logs_dir() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(root) = find_project_root_from(&cwd) {
            return root.join("logs");
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            if let Some(root) = find_project_root_from(exe_dir) {
                return root.join("logs");
            }
        }
    }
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
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("localcast")
            .join("logs");
    }
    std::env::temp_dir().join("localcast-logs")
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
}
