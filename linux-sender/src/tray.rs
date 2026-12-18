use crate::i18n::{strings, Language};
use crate::settings::ResolutionPreset;
use crate::streamer::{AudioCodecChoice, CodecChoice, EncoderChoice, StreamMode, TransportChoice};
use ksni::blocking::TrayMethods;
use ksni::{Icon, MenuItem, ToolTip, Tray};
use std::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastTarget {
    pub ip: String,
    pub port: u16,
    pub name: String,
    pub supports_av1: bool,
    pub supports_hdr10: bool,
    pub supports_h265: bool,
    pub supports_h265_10bit: bool,
    pub supports_opus: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraySnapshot {
    pub lang: Language,
    pub window_open: bool,
    pub is_streaming: bool,
    pub status_label: String,
    pub last_target: Option<CastTarget>,
    pub discovered: Vec<CastTarget>,
    pub resolution: ResolutionPreset,
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub encoder: EncoderChoice,
    pub codec: CodecChoice,
    pub mode: StreamMode,
    pub transport: TransportChoice,
    pub audio_codec: AudioCodecChoice,
    pub color_10bit: bool,
    pub hdr10: bool,
    pub encrypt: bool,
    pub virtual_display: bool,
    pub adaptive_bitrate: bool,
    pub audio_enabled: bool,
    pub audio_live_toggleable: bool,
    pub remember_screen: bool,
    pub mute_pc_while_casting: bool,
    pub auto_reconnect: bool,
    pub gamepad_enabled: bool,
    pub remote_input_enabled: bool,
    pub diag_log: bool,
}

#[derive(Debug, Clone)]
pub enum TrayCommand {
    ToggleWindow,
    ShowWindow,
    HideWindow,
    StartCast(CastTarget),
    StopCast,
    ScanTvs,
    SetResolution(ResolutionPreset),
    SetFps(u32),
    SetBitrateMbps(u32),
    SetEncoder(EncoderChoice),
    SetCodec(CodecChoice),
    SetMode(StreamMode),
    SetTransport(TransportChoice),
    SetAudioCodec(AudioCodecChoice),
    ToggleColor10Bit,
    ToggleHdr10,
    ToggleEncrypt,
    ToggleVirtualDisplay,
    ToggleRememberScreen,
    ToggleMutePcSpeakers,
    ToggleAutoReconnect,
    ToggleGamepad,
    ToggleRemoteInput,
    ToggleDiagLog,
    ToggleAdaptiveBitrate,
    ToggleAudio,
    Quit,
}

struct LocalCastTray {
    state: TraySnapshot,
    tx: mpsc::Sender<TrayCommand>,
    idle_icon: Vec<Icon>,
    active_icon: Vec<Icon>,
}

impl LocalCastTray {
    fn send(&self, cmd: TrayCommand) {
        let _ = self.tx.send(cmd);
    }
}

impl Tray for LocalCastTray {
    fn id(&self) -> String {
        "localcast".into()
    }

    fn title(&self) -> String {
        if self.state.is_streaming {
            format!("LocalCast — {}", self.state.status_label)
        } else {
            "LocalCast".into()
        }
    }

    fn icon_name(&self) -> String {
        "video-display".into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        if self.state.is_streaming {
            self.active_icon.clone()
        } else {
            self.idle_icon.clone()
        }
    }

    fn tool_tip(&self) -> ToolTip {
        let t = strings(self.state.lang);
        let desc = if self.state.is_streaming {
            self.state.status_label.clone()
        } else {
            t.tray_ready.to_string()
        };
        ToolTip {
            title: "LocalCast".into(),
            description: desc,
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayCommand::ToggleWindow);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        use ksni::menu::*;

        let t = strings(self.state.lang);
        let is_streaming = self.state.is_streaming;

        let status_header = if is_streaming && !self.state.status_label.is_empty() {
            self.state.status_label.clone()
        } else {
            format!("LocalCast — {}", t.tray_ready)
        };

        let mut items: Vec<MenuItem<Self>> = vec![
            StandardItem {
                label: status_header,
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
        ];

        // Start / Stop Cast controls
        if is_streaming {
            items.push(
                StandardItem {
                    label: t.stop_cast.into(),
                    activate: Box::new(|this: &mut Self| {
                        this.send(TrayCommand::StopCast);
                    }),
                    ..Default::default()
                }
                .into(),
            );
        } else {
            if let Some(ref target) = self.state.last_target {
                let target_clone = target.clone();
                items.push(
                    StandardItem {
                        label: format!("{} → {}", t.tray_start_cast, target.name),
                        activate: Box::new(move |this: &mut Self| {
                            this.send(TrayCommand::StartCast(target_clone.clone()));
                        }),
                        ..Default::default()
                    }
                    .into(),
                );
            }

            let mut cast_submenu: Vec<MenuItem<Self>> = Vec::new();
            if self.state.discovered.is_empty() {
                cast_submenu.push(
                    StandardItem {
                        label: t.tray_no_tv.into(),
                        enabled: false,
                        ..Default::default()
                    }
                    .into(),
                );
            } else {
                for dev in &self.state.discovered {
                    let target_clone = dev.clone();
                    cast_submenu.push(
                        StandardItem {
                            label: format!("{} ({})", dev.name, dev.ip),
                            activate: Box::new(move |this: &mut Self| {
                                this.send(TrayCommand::StartCast(target_clone.clone()));
                            }),
                            ..Default::default()
                        }
                        .into(),
                    );
                }
            }
            cast_submenu.push(MenuItem::Separator);
            cast_submenu.push(
                StandardItem {
                    label: t.scan_tvs.into(),
                    activate: Box::new(|this: &mut Self| {
                        this.send(TrayCommand::ScanTvs);
                    }),
                    ..Default::default()
                }
                .into(),
            );

            items.push(
                SubMenu {
                    label: t.tray_cast_to.into(),
                    submenu: cast_submenu,
                    ..Default::default()
                }
                .into(),
            );
        }

        items.push(MenuItem::Separator);

        // Live-editable settings: System Audio, Adaptive Bitrate & Bitrate
        items.push(
            CheckmarkItem {
                label: t.system_audio.into(),
                checked: self.state.audio_enabled,
                enabled: !self.state.is_streaming || self.state.audio_live_toggleable,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleAudio);
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(
            CheckmarkItem {
                label: t.adaptive_bitrate.into(),
                checked: self.state.adaptive_bitrate,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleAdaptiveBitrate);
                }),
                ..Default::default()
            }
            .into(),
        );

        let bitrates = crate::settings::BITRATE_OPTIONS;
        let bitrate_selected = bitrates
            .iter()
            .position(|&b| b == self.state.bitrate_mbps)
            .unwrap_or(1);
        items.push(
            SubMenu {
                label: format!("{} ({} Mbps)", t.bitrate, self.state.bitrate_mbps),
                submenu: vec![RadioGroup {
                    selected: bitrate_selected,
                    select: Box::new(move |this: &mut Self, idx| {
                        if let Some(&mbps) = bitrates.get(idx) {
                            this.send(TrayCommand::SetBitrateMbps(mbps));
                        }
                    }),
                    options: bitrates
                        .iter()
                        .map(|mbps| RadioItem {
                            label: format!("{} Mbps", mbps),
                            ..Default::default()
                        })
                        .collect(),
                }
                .into()],
                ..Default::default()
            }
            .into(),
        );

        // Pre-cast settings (disabled while streaming, matching GUI behavior)
        let resolutions = [
            ResolutionPreset::Native,
            ResolutionPreset::Hd720,
            ResolutionPreset::Fhd1080,
            ResolutionPreset::Qhd1440,
            ResolutionPreset::Uhd4k,
        ];
        let res_selected = resolutions
            .iter()
            .position(|&r| r == self.state.resolution)
            .unwrap_or(2);
        items.push(
            SubMenu {
                label: format!("{} ({})", t.resolution, self.state.resolution.short_label()),
                enabled: !is_streaming,
                submenu: vec![RadioGroup {
                    selected: res_selected,
                    select: Box::new(move |this: &mut Self, idx| {
                        if let Some(&preset) = resolutions.get(idx) {
                            this.send(TrayCommand::SetResolution(preset));
                        }
                    }),
                    options: resolutions
                        .iter()
                        .map(|preset| RadioItem {
                            label: preset.short_label().into(),
                            enabled: !is_streaming,
                            ..Default::default()
                        })
                        .collect(),
                }
                .into()],
                ..Default::default()
            }
            .into(),
        );

        let fps_values = crate::settings::FPS_OPTIONS;
        let fps_selected = fps_values
            .iter()
            .position(|&f| f == self.state.fps)
            .unwrap_or(1);
        items.push(
            SubMenu {
                label: format!("{} ({} FPS)", t.framerate, self.state.fps),
                enabled: !is_streaming,
                submenu: vec![RadioGroup {
                    selected: fps_selected,
                    select: Box::new(move |this: &mut Self, idx| {
                        if let Some(&fps) = fps_values.get(idx) {
                            this.send(TrayCommand::SetFps(fps));
                        }
                    }),
                    options: fps_values
                        .iter()
                        .map(|fps| RadioItem {
                            label: format!("{} FPS", fps),
                            enabled: !is_streaming,
                            ..Default::default()
                        })
                        .collect(),
                }
                .into()],
                ..Default::default()
            }
            .into(),
        );

        let encoders = [
            (EncoderChoice::Auto, t.enc_auto),
            (EncoderChoice::Nvenc, t.enc_nvenc),
            (EncoderChoice::Vaapi, t.enc_vaapi),
            (EncoderChoice::X264, t.enc_x264),
        ];
        let enc_selected = encoders
            .iter()
            .position(|&(e, _)| e == self.state.encoder)
            .unwrap_or(0);
        let enc_label = encoders
            .get(enc_selected)
            .map(|(_, l)| *l)
            .unwrap_or(t.enc_auto);
        items.push(
            SubMenu {
                label: format!("{} ({})", t.encoder, enc_label),
                enabled: !is_streaming,
                submenu: vec![RadioGroup {
                    selected: enc_selected,
                    select: Box::new(move |this: &mut Self, idx| {
                        if let Some(&(enc, _)) = encoders.get(idx) {
                            this.send(TrayCommand::SetEncoder(enc));
                        }
                    }),
                    options: encoders
                        .iter()
                        .map(|(_, lbl)| RadioItem {
                            label: (*lbl).into(),
                            enabled: !is_streaming,
                            ..Default::default()
                        })
                        .collect(),
                }
                .into()],
                ..Default::default()
            }
            .into(),
        );

        let modes = [
            (StreamMode::Game, t.mode_game),
            (StreamMode::Smooth, t.mode_smooth),
        ];
        let mode_selected = modes
            .iter()
            .position(|&(m, _)| m == self.state.mode)
            .unwrap_or(0);
        let mode_label = modes
            .get(mode_selected)
            .map(|(_, l)| *l)
            .unwrap_or(t.mode_game);
        items.push(
            SubMenu {
                label: format!("{} ({})", t.stream_mode, mode_label),
                enabled: !is_streaming,
                submenu: vec![RadioGroup {
                    selected: mode_selected,
                    select: Box::new(move |this: &mut Self, idx| {
                        if let Some(&(mode, _)) = modes.get(idx) {
                            this.send(TrayCommand::SetMode(mode));
                        }
                    }),
                    options: modes
                        .iter()
                        .map(|(_, lbl)| RadioItem {
                            label: (*lbl).into(),
                            enabled: !is_streaming,
                            ..Default::default()
                        })
                        .collect(),
                }
                .into()],
                ..Default::default()
            }
            .into(),
        );

        let codecs = [
            (CodecChoice::Auto, t.codec_auto),
            (CodecChoice::Av1, "AV1"),
            (CodecChoice::H265, "H.265"),
            (CodecChoice::H264, "H.264"),
        ];
        let codec_selected = codecs
            .iter()
            .position(|&(c, _)| c == self.state.codec)
            .unwrap_or(0);
        let codec_label = codecs
            .get(codec_selected)
            .map(|(_, l)| *l)
            .unwrap_or(t.codec_auto);
        items.push(
            SubMenu {
                label: format!("{} ({})", t.codec, codec_label),
                enabled: !is_streaming,
                submenu: vec![RadioGroup {
                    selected: codec_selected,
                    select: Box::new(move |this: &mut Self, idx| {
                        if let Some(&(codec, _)) = codecs.get(idx) {
                            this.send(TrayCommand::SetCodec(codec));
                        }
                    }),
                    options: codecs
                        .iter()
                        .map(|(_, lbl)| RadioItem {
                            label: (*lbl).into(),
                            enabled: !is_streaming,
                            ..Default::default()
                        })
                        .collect(),
                }
                .into()],
                ..Default::default()
            }
            .into(),
        );

        let transports = [
            (TransportChoice::Udp, t.transport_udp),
            (TransportChoice::Tcp, t.transport_tcp),
        ];
        let tr_selected = transports
            .iter()
            .position(|&(tr, _)| tr == self.state.transport)
            .unwrap_or(0);
        let tr_label = transports
            .get(tr_selected)
            .map(|(_, l)| *l)
            .unwrap_or(t.transport_udp);
        items.push(
            SubMenu {
                label: format!("{} ({})", t.transport, tr_label),
                enabled: !is_streaming,
                submenu: vec![RadioGroup {
                    selected: tr_selected,
                    select: Box::new(move |this: &mut Self, idx| {
                        if let Some(&(tr, _)) = transports.get(idx) {
                            this.send(TrayCommand::SetTransport(tr));
                        }
                    }),
                    options: transports
                        .iter()
                        .map(|(_, lbl)| RadioItem {
                            label: (*lbl).into(),
                            enabled: !is_streaming,
                            ..Default::default()
                        })
                        .collect(),
                }
                .into()],
                ..Default::default()
            }
            .into(),
        );

        let audio_codecs = [
            (AudioCodecChoice::Auto, t.codec_auto),
            (AudioCodecChoice::Opus, "Opus"),
            (AudioCodecChoice::Pcm, "PCM"),
        ];
        let ac_selected = audio_codecs
            .iter()
            .position(|&(ac, _)| ac == self.state.audio_codec)
            .unwrap_or(0);
        let ac_label = audio_codecs
            .get(ac_selected)
            .map(|(_, l)| *l)
            .unwrap_or(t.codec_auto);
        items.push(
            SubMenu {
                label: format!("{} ({})", t.audio_codec, ac_label),
                enabled: !is_streaming,
                submenu: vec![RadioGroup {
                    selected: ac_selected,
                    select: Box::new(move |this: &mut Self, idx| {
                        if let Some(&(ac, _)) = audio_codecs.get(idx) {
                            this.send(TrayCommand::SetAudioCodec(ac));
                        }
                    }),
                    options: audio_codecs
                        .iter()
                        .map(|(_, lbl)| RadioItem {
                            label: (*lbl).into(),
                            enabled: !is_streaming,
                            ..Default::default()
                        })
                        .collect(),
                }
                .into()],
                ..Default::default()
            }
            .into(),
        );

        items.push(
            CheckmarkItem {
                label: t.color_10bit.into(),
                checked: self.state.color_10bit,
                enabled: !is_streaming,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleColor10Bit);
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(
            CheckmarkItem {
                label: t.hdr10.into(),
                checked: self.state.hdr10,
                enabled: !is_streaming,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleHdr10);
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(
            CheckmarkItem {
                label: t.encrypt_stream.into(),
                checked: self.state.encrypt,
                enabled: !is_streaming,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleEncrypt);
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(
            CheckmarkItem {
                label: t.virtual_display.into(),
                checked: self.state.virtual_display,
                enabled: !is_streaming,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleVirtualDisplay);
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(
            CheckmarkItem {
                label: t.remember_screen.into(),
                checked: self.state.remember_screen,
                enabled: !is_streaming,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleRememberScreen);
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(
            CheckmarkItem {
                label: t.mute_pc_audio.into(),
                checked: self.state.mute_pc_while_casting,
                enabled: !is_streaming,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleMutePcSpeakers);
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(
            CheckmarkItem {
                label: t.auto_reconnect.into(),
                checked: self.state.auto_reconnect,
                enabled: !is_streaming,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleAutoReconnect);
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(
            CheckmarkItem {
                label: t.gamepad_forward.into(),
                checked: self.state.gamepad_enabled,
                enabled: !is_streaming,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleGamepad);
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(
            CheckmarkItem {
                label: t.remote_input.into(),
                checked: self.state.remote_input_enabled,
                enabled: !is_streaming,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleRemoteInput);
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(
            CheckmarkItem {
                label: t.diag_log.into(),
                checked: self.state.diag_log,
                enabled: !is_streaming,
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::ToggleDiagLog);
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(MenuItem::Separator);

        // Window visibility & Quit
        if self.state.window_open {
            items.push(
                StandardItem {
                    label: t.tray_hide_window.into(),
                    activate: Box::new(|this: &mut Self| {
                        this.send(TrayCommand::HideWindow);
                    }),
                    ..Default::default()
                }
                .into(),
            );
        } else {
            items.push(
                StandardItem {
                    label: t.tray_show_window.into(),
                    activate: Box::new(|this: &mut Self| {
                        this.send(TrayCommand::ShowWindow);
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

        items.push(
            StandardItem {
                label: t.tray_quit.into(),
                activate: Box::new(|this: &mut Self| {
                    this.send(TrayCommand::Quit);
                }),
                ..Default::default()
            }
            .into(),
        );

        items
    }
}

pub struct TrayController {
    handle: ksni::blocking::Handle<LocalCastTray>,
    last_snapshot: TraySnapshot,
}

impl TrayController {
    pub fn spawn(initial: TraySnapshot) -> Option<(Self, mpsc::Receiver<TrayCommand>)> {
        let (tx, rx) = mpsc::channel();
        let tray = LocalCastTray {
            state: initial.clone(),
            tx,
            idle_icon: vec![render_tray_icon(32, false)],
            active_icon: vec![render_tray_icon(32, true)],
        };

        match tray.spawn() {
            Ok(handle) => {
                log::info!("System tray icon initialized");
                Some((
                    Self {
                        handle,
                        last_snapshot: initial,
                    },
                    rx,
                ))
            }
            Err(err) => {
                log::warn!("Failed to initialize system tray icon: {}", err);
                None
            }
        }
    }

    pub fn sync(&mut self, snapshot: TraySnapshot) {
        if snapshot == self.last_snapshot {
            return;
        }
        self.last_snapshot = snapshot.clone();
        self.handle.update(move |tray| {
            tray.state = snapshot;
        });
    }

    pub fn shutdown(&self) {
        self.handle.shutdown();
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

/// Renders a crisp ARGB32 tray icon (network byte order: [A, R, G, B]).
/// Idle: dark slate badge with teal monitor glyph.
/// Active: green-accented monitor glyph with a bright live dot in the top-right corner.
fn render_tray_icon(size: i32, active: bool) -> Icon {
    let mut data = vec![0u8; (size * size * 4) as usize];

    let set_px = |buf: &mut [u8], x: i32, y: i32, argb: [u8; 4]| {
        if x < 0 || y < 0 || x >= size || y >= size {
            return;
        }
        let idx = ((y * size + x) * 4) as usize;
        buf[idx..idx + 4].copy_from_slice(&argb);
    };

    let bg = [0xFF, 0x0E, 0x14, 0x20];
    let border = if active {
        [0xFF, 0x22, 0xC5, 0x5E]
    } else {
        [0xFF, 0x14, 0xB8, 0xA6]
    };
    let fg = if active {
        [0xFF, 0x4A, 0xDE, 0x80]
    } else {
        [0xFF, 0x2D, 0xD4, 0xBF]
    };
    let live_dot = [0xFF, 0x22, 0xC5, 0x5E];

    // Rounded badge background (2..size-2)
    let r = 6;
    for y in 1..(size - 1) {
        for x in 1..(size - 1) {
            let dx = if x < 1 + r {
                (1 + r) - x
            } else if x >= size - 1 - r {
                x - (size - 2 - r)
            } else {
                0
            };
            let dy = if y < 1 + r {
                (1 + r) - y
            } else if y >= size - 1 - r {
                y - (size - 2 - r)
            } else {
                0
            };
            let dist2 = dx * dx + dy * dy;
            if dist2 <= r * r {
                let is_edge = dist2 >= (r - 1) * (r - 1)
                    || x == 1
                    || x == size - 2
                    || y == 1
                    || y == size - 2;
                set_px(&mut data, x, y, if is_edge { border } else { bg });
            }
        }
    }

    // Monitor frame (scaled to 32x32 coordinates)
    let left = size * 6 / 32;
    let right = size * 26 / 32;
    let top = size * 8 / 32;
    let bottom = size * 21 / 32;
    let stroke = (size / 16).max(2);

    for y in top..bottom {
        for x in left..right {
            let on_frame = x < left + stroke
                || x >= right - stroke
                || y < top + stroke
                || y >= bottom - stroke;
            if on_frame {
                set_px(&mut data, x, y, fg);
            }
        }
    }

    // Monitor stand stem + base
    let mid = size / 2;
    let stem_half = (size / 16).max(1);
    for y in bottom..(size * 24 / 32) {
        for x in (mid - stem_half)..(mid + stem_half) {
            set_px(&mut data, x, y, fg);
        }
    }
    let base_l = size * 10 / 32;
    let base_r = size * 22 / 32;
    for y in (size * 24 / 32)..(size * 26 / 32) {
        for x in base_l..base_r {
            set_px(&mut data, x, y, fg);
        }
    }

    // Cast / live dot inside monitor
    if active {
        let cx = size * 20 / 32;
        let cy = size * 14 / 32;
        let dot_r = (size * 3 / 32).max(2);
        for y in (cy - dot_r)..=(cy + dot_r) {
            for x in (cx - dot_r)..=(cx + dot_r) {
                let dx = x - cx;
                let dy = y - cy;
                if dx * dx + dy * dy <= dot_r * dot_r {
                    set_px(&mut data, x, y, live_dot);
                }
            }
        }
    }

    Icon {
        width: size,
        height: size,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_icon_dimensions_and_pixels_are_valid() {
        let idle = render_tray_icon(32, false);
        let active = render_tray_icon(32, true);
        assert_eq!(idle.width, 32);
        assert_eq!(idle.height, 32);
        assert_eq!(idle.data.len(), 32 * 32 * 4);
        assert_eq!(active.data.len(), 32 * 32 * 4);
        assert_ne!(idle.data, active.data);
        assert!(idle.data.as_chunks::<4>().0.iter().any(|px| px[0] == 0xFF));
    }
}
