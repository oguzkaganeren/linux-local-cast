use anyhow::{anyhow, Context, Result};
use ashpd::desktop::screencast::{CursorMode, Screencast, SourceType};
use ashpd::desktop::PersistMode;
use ashpd::WindowIdentifier;
use std::os::fd::OwnedFd;

pub struct PortalScreenCast {
    pub pipewire_fd: OwnedFd,
    pub node_id: u32,
    #[allow(dead_code)]
    pub width: Option<i32>,
    #[allow(dead_code)]
    pub height: Option<i32>,
    session: ashpd::desktop::Session<'static, Screencast<'static>>,
}

impl PortalScreenCast {
    /// Explicitly closes the XDG Desktop Portal ScreenCast session so subsequent
    /// screen share requests open a fresh picker cleanly on KDE/GNOME/Hyprland.
    pub async fn close(self) {
        let _ = self.session.close().await;
    }
}

/// Opens the native Wayland XDG Desktop Portal ScreenCast picker (KDE Plasma / GNOME / Hyprland)
/// and returns the PipeWire file descriptor + stream node_id.
pub async fn request_screen_cast() -> Result<PortalScreenCast> {
    let proxy = Screencast::new()
        .await
        .context("XDG Desktop Portal ScreenCast servisine bağlanılamadı (xdg-desktop-portal kurulu mu?)")?;

    let session = proxy
        .create_session()
        .await
        .context("ScreenCast oturumu oluşturulamadı")?;

    proxy
        .select_sources(
            &session,
            CursorMode::Embedded,
            SourceType::Monitor | SourceType::Window,
            false,
            None,
            PersistMode::DoNot,
        )
        .await
        .context("Ekran kaynağı seçimi başlatılamadı")?;

    let response = proxy
        .start(&session, &WindowIdentifier::default())
        .await
        .context("Ekran paylaşımı kullanıcı tarafından iptal edildi veya başlatılamadı")?
        .response()
        .context("Ekran paylaşımı onaylanmadı")?;

    let stream = response
        .streams()
        .first()
        .ok_or_else(|| anyhow!("Hiçbir ekran akışı seçilmedi"))?;

    let node_id = stream.pipe_wire_node_id();
    let (width, height) = match stream.size() {
        Some((w, h)) => (Some(w), Some(h)),
        None => (None, None),
    };

    let pipewire_fd = proxy
        .open_pipe_wire_remote(&session)
        .await
        .context("PipeWire remote fd açılamadı")?;

    Ok(PortalScreenCast {
        pipewire_fd,
        node_id,
        width,
        height,
        session,
    })
}
