use std::fs;
use std::path::PathBuf;

fn autostart_desktop_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() {
                return Some(p.join("autostart").join("localcast.desktop"));
            }
        }
    }
    std::env::var_os("HOME").map(|h| {
        PathBuf::from(h)
            .join(".config")
            .join("autostart")
            .join("localcast.desktop")
    })
}

pub fn is_autostart_enabled() -> bool {
    autostart_desktop_path()
        .map(|p| p.is_file())
        .unwrap_or(false)
}

pub fn set_autostart_enabled(enabled: bool) -> std::io::Result<()> {
    let Some(path) = autostart_desktop_path() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Could not resolve autostart directory",
        ));
    };

    if !enabled {
        if path.exists() {
            fs::remove_file(&path)?;
        }
        return Ok(());
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let exec = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "localcast".to_string());

    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=LocalCast\n\
         Comment=Zero-internet Linux to Android TV screen mirroring\n\
         Exec=\"{}\" --minimized\n\
         Icon=video-display\n\
         Terminal=false\n\
         Categories=AudioVideo;Network;\n\
         X-GNOME-Autostart-enabled=true\n",
        exec
    );
    fs::write(&path, content)
}
