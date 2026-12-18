use crate::i18n::StreamError;
use ashpd::desktop::screencast::{CursorMode, Screencast, SourceType};
use ashpd::desktop::PersistMode;
use ashpd::WindowIdentifier;
use std::os::fd::OwnedFd;

pub struct PortalScreenCast {
    pub pipewire_fd: OwnedFd,
    pub node_id: u32,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub restore_token: Option<String>,
    session: ashpd::desktop::Session<'static, Screencast<'static>>,
}

impl PortalScreenCast {
    /// Explicitly closes the XDG Desktop Portal ScreenCast session so subsequent
    /// screen share requests start cleanly on KDE/GNOME/Hyprland.
    pub async fn close(self) {
        let _ = self.session.close().await;
    }
}

/// Opens the native Wayland XDG Desktop Portal ScreenCast picker (KDE Plasma / GNOME / Hyprland)
/// or silently restores the previously chosen screen when `remember_screen` and `restore_token`
/// are provided. When `virtual_display` is true, requests a virtual Wayland output if supported
/// by the compositor (KDE Plasma 6 / GNOME Mutter) and gracefully falls back to Monitor|Window.
pub async fn request_screen_cast(
    restore_token: Option<&str>,
    remember_screen: bool,
    virtual_display: bool,
) -> Result<PortalScreenCast, StreamError> {
    let proxy = Screencast::new()
        .await
        .map_err(|e| StreamError::PortalUnavailable(e.to_string()))?;

    let mut session = proxy
        .create_session()
        .await
        .map_err(|e| StreamError::PortalSessionFailed(e.to_string()))?;

    let persist_mode = if remember_screen {
        PersistMode::ExplicitlyRevoked
    } else {
        PersistMode::DoNot
    };
    let token_to_pass = if remember_screen { restore_token } else { None };

    let sources = if virtual_display {
        SourceType::Virtual | SourceType::Monitor | SourceType::Window
    } else {
        SourceType::Monitor | SourceType::Window
    };

    if let Err(first_err) = proxy
        .select_sources(
            &session,
            CursorMode::Embedded,
            sources,
            false,
            token_to_pass,
            persist_mode,
        )
        .await
    {
        let _ = session.close().await;
        if virtual_display {
            // Some portals reject SourceType::Virtual; open a fresh session per spec and retry
            log::warn!(
                "Portal rejected SourceType::Virtual ({}); retrying with Monitor | Window",
                first_err
            );
            session = proxy
                .create_session()
                .await
                .map_err(|e| StreamError::PortalSessionFailed(e.to_string()))?;
            if let Err(e) = proxy
                .select_sources(
                    &session,
                    CursorMode::Embedded,
                    SourceType::Monitor | SourceType::Window,
                    false,
                    token_to_pass,
                    persist_mode,
                )
                .await
            {
                let _ = session.close().await;
                return Err(StreamError::PortalSelectSourcesFailed(e.to_string()));
            }
        } else {
            return Err(StreamError::PortalSelectSourcesFailed(
                first_err.to_string(),
            ));
        }
    }

    let start_req = match proxy.start(&session, &WindowIdentifier::default()).await {
        Ok(r) => r,
        Err(e) => {
            let _ = session.close().await;
            return Err(StreamError::PortalCancelled(e.to_string()));
        }
    };
    let response = match start_req.response() {
        Ok(r) => r,
        Err(e) => {
            let _ = session.close().await;
            return Err(StreamError::PortalDenied(e.to_string()));
        }
    };

    let new_restore_token = response.restore_token().map(ToOwned::to_owned);

    let Some(stream) = response.streams().first() else {
        let _ = session.close().await;
        return Err(StreamError::PortalNoStream);
    };

    let node_id = stream.pipe_wire_node_id();
    let (width, height) = match stream.size() {
        Some((w, h)) => (Some(w), Some(h)),
        None => (None, None),
    };

    let pipewire_fd = match proxy.open_pipe_wire_remote(&session).await {
        Ok(fd) => fd,
        Err(e) => {
            let _ = session.close().await;
            return Err(StreamError::PipeWireFdOpenFailed(e.to_string()));
        }
    };

    Ok(PortalScreenCast {
        pipewire_fd,
        node_id,
        width,
        height,
        restore_token: new_restore_token,
        session,
    })
}
