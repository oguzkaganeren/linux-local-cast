use std::process::Command;
use std::time::Duration;

const HYPR_VIRTUAL_NAME: &str = "LocalCast-TV";

/// Removes an orphaned Hyprland headless output left behind by a prior crash/SIGKILL.
pub fn cleanup_orphaned_virtual_display() {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return;
    }
    let _ = Command::new("hyprctl")
        .args(["output", "remove", HYPR_VIRTUAL_NAME])
        .status();
}

/// RAII guard for Wayland virtual displays.
/// - On Hyprland: creates a headless output at the target 16:9 resolution/FPS via `hyprctl`
///   and automatically removes it when casting stops.
/// - On KDE Plasma / GNOME: delegates to XDG Desktop Portal `SourceType::Virtual`.
pub struct VirtualDisplayGuard {
    hypr_output_created: bool,
}

impl VirtualDisplayGuard {
    pub fn prepare(enabled: bool, target_dims: Option<(u32, u32)>, fps: u32) -> Self {
        if !enabled {
            return Self {
                hypr_output_created: false,
            };
        }

        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            // Remove any stale output left over from a prior crash before creating a fresh one.
            let _ = Command::new("hyprctl")
                .args(["output", "remove", HYPR_VIRTUAL_NAME])
                .status();
            let create_ok = Command::new("hyprctl")
                .args(["output", "create", "headless", HYPR_VIRTUAL_NAME])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if create_ok {
                let (w, h) = target_dims.unwrap_or((1920, 1080));
                let mode_rule = format!("{},{}x{}@{},auto,1", HYPR_VIRTUAL_NAME, w, h, fps.max(30));
                let _ = Command::new("hyprctl")
                    .args(["keyword", "monitor", &mode_rule])
                    .status();
                // Give xdg-desktop-portal-hyprland a brief moment to register the new output.
                std::thread::sleep(Duration::from_millis(200));
                log::info!("Created Hyprland headless virtual display: {}", mode_rule);
                return Self {
                    hypr_output_created: true,
                };
            }
        }

        Self {
            hypr_output_created: false,
        }
    }
}

impl Drop for VirtualDisplayGuard {
    fn drop(&mut self) {
        if self.hypr_output_created {
            let _ = Command::new("hyprctl")
                .args(["output", "remove", HYPR_VIRTUAL_NAME])
                .status();
            log::info!(
                "Removed Hyprland headless virtual display {}",
                HYPR_VIRTUAL_NAME
            );
        }
    }
}
