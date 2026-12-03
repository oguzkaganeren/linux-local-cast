use crate::i18n::StreamError;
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
pub async fn request_screen_cast() -> Result<PortalScreenCast, StreamError> {
    let proxy = Screencast::new()
        .await
        .map_err(|e| StreamError::PortalUnavailable(e.to_string()))?;

    let session = proxy
        .create_session()
        .await
        .map_err(|e| StreamError::PortalSessionFailed(e.to_string()))?;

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
        .map_err(|e| StreamError::PortalSelectSourcesFailed(e.to_string()))?;

    let response = proxy
        .start(&session, &WindowIdentifier::default())
        .await
        .map_err(|e| StreamError::PortalCancelled(e.to_string()))?
        .response()
        .map_err(|e| StreamError::PortalDenied(e.to_string()))?;

    let stream = response
        .streams()
        .first()
        .ok_or(StreamError::PortalNoStream)?;

    let node_id = stream.pipe_wire_node_id();
    let (width, height) = match stream.size() {
        Some((w, h)) => (Some(w), Some(h)),
        None => (None, None),
    };

    let pipewire_fd = proxy
        .open_pipe_wire_remote(&session)
        .await
        .map_err(|e| StreamError::PipeWireFdOpenFailed(e.to_string()))?;

    Ok(PortalScreenCast {
        pipewire_fd,
        node_id,
        width,
        height,
        session,
    })
}
