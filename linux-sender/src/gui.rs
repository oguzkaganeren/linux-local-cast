use crate::adb_install::{
    find_default_apk_path, install_apk_over_adb, scan_adb_tvs, AdbInstallState,
};
use crate::audio::list_audio_apps;
use crate::discovery::DiscoveryManager;
use crate::i18n::{strings, Language, StreamError};
use crate::protocol::STREAM_PORT;
use crate::settings::{self, AppSettings, ResolutionPreset};
use crate::streamer::{
    start_streaming, ActiveStream, AudioCodecChoice, CodecChoice, EncoderChoice, StreamConfig,
    StreamMode, TransportChoice,
};
use crate::tray::{CastTarget, TrayCommand, TrayController, TraySnapshot};
use gpui::{
    div, prelude::*, px, rgb, size, App, Application, Bounds, Context, Entity, FocusHandle,
    FontWeight, KeyDownEvent, MouseButton, PathPromptOptions, SharedString, TitlebarOptions,
    Window, WindowBounds, WindowOptions,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// Palette (Zed / LocalSend inspired sleek dark slate + teal)
const BG_APP: u32 = 0x0B0F17;
const BG_CARD: u32 = 0x131A26;
const BG_ELEVATED: u32 = 0x1B2434;
const BG_INPUT: u32 = 0x0E1420;
const BORDER_SUBTLE: u32 = 0x243044;
const BORDER_FOCUS: u32 = 0x2DD4BF;
const ACCENT_TEAL: u32 = 0x14B8A6;
const ACCENT_TEAL_LIGHT: u32 = 0x2DD4BF;
const ACCENT_RED: u32 = 0xDC2626;
const TEXT_PRIMARY: u32 = 0xF1F5F9;
const TEXT_MUTED: u32 = 0x94A3B8;
const TEXT_DIM: u32 = 0x64748B;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveField {
    None,
    ManualIp,
    PinCode,
    AdbIp,
    AdbApkPath,
}

/// Persistent application state that outlives individual GPUI windows so casting
/// and settings continue seamlessly when minimized to the system tray.
struct AppState {
    lang: Language,
    discovery: DiscoveryManager,
    last_probe: Instant,
    active_stream: Option<ActiveStream>,
    last_target: Option<CastTarget>,
    tv_scan_until: Option<Instant>,
    adb_scan_until: Option<Instant>,

    // Stream settings
    resolution: ResolutionPreset,
    fps: u32,
    bitrate_mbps: u32,
    audio_enabled: bool,
    encoder: EncoderChoice,
    codec: CodecChoice,
    mode: StreamMode,
    transport: TransportChoice,
    audio_codec: AudioCodecChoice,
    color_10bit: bool,
    adaptive_bitrate: bool,
    remember_screen: bool,
    portal_restore_token: Option<String>,
    auto_reconnect: bool,
    mute_pc_while_casting: bool,
    audio_app_filter: String,
    available_audio_apps: Vec<String>,
    gamepad_enabled: bool,
    diag_log: bool,
    client_id: String,
    pin_code: String,

    // Text inputs & ADB state
    manual_ip: String,
    adb_tv_ip: String,
    adb_apk_path: String,
    adb_state: Arc<Mutex<AdbInstallState>>,

    // System tray handle (None if D-Bus StatusNotifierItem is unavailable)
    tray: Option<TrayController>,
}

impl AppState {
    fn new() -> Self {
        let saved = settings::load();
        let adb_apk_path = if saved.adb_apk_path.trim().is_empty() {
            find_default_apk_path()
        } else {
            saved.adb_apk_path
        };
        let (client_id, should_save_id) = if saved.client_id.trim().is_empty() {
            (settings::generate_client_id(), true)
        } else {
            (saved.client_id, false)
        };

        let app_state = Self {
            lang: saved.lang,
            discovery: DiscoveryManager::start(),
            last_probe: Instant::now(),
            active_stream: None,
            last_target: None,
            tv_scan_until: Some(Instant::now() + Duration::from_millis(1200)),
            adb_scan_until: None,
            resolution: saved.resolution,
            fps: saved.fps,
            bitrate_mbps: saved.bitrate_mbps,
            audio_enabled: saved.audio_enabled,
            encoder: saved.encoder,
            codec: saved.codec,
            mode: saved.mode,
            transport: saved.transport,
            audio_codec: saved.audio_codec,
            color_10bit: saved.color_10bit,
            adaptive_bitrate: saved.adaptive_bitrate,
            remember_screen: saved.remember_screen,
            portal_restore_token: saved.portal_restore_token,
            auto_reconnect: saved.auto_reconnect,
            mute_pc_while_casting: saved.mute_pc_while_casting,
            audio_app_filter: saved.audio_app_filter,
            available_audio_apps: list_audio_apps(),
            gamepad_enabled: saved.gamepad_enabled,
            diag_log: saved.diag_log,
            client_id,
            pin_code: String::new(),
            manual_ip: saved.manual_ip,
            adb_tv_ip: saved.adb_tv_ip,
            adb_apk_path,
            adb_state: Arc::new(Mutex::new(AdbInstallState::default())),
            tray: None,
        };
        if should_save_id {
            app_state.save_settings();
        }
        app_state
    }

    fn save_settings(&self) {
        settings::save(&AppSettings {
            lang: self.lang,
            resolution: self.resolution,
            fps: self.fps,
            bitrate_mbps: self.bitrate_mbps,
            audio_enabled: self.audio_enabled,
            encoder: self.encoder,
            codec: self.codec,
            mode: self.mode,
            transport: self.transport,
            audio_codec: self.audio_codec,
            color_10bit: self.color_10bit,
            adaptive_bitrate: self.adaptive_bitrate,
            remember_screen: self.remember_screen,
            portal_restore_token: self.portal_restore_token.clone(),
            auto_reconnect: self.auto_reconnect,
            mute_pc_while_casting: self.mute_pc_while_casting,
            audio_app_filter: self.audio_app_filter.clone(),
            gamepad_enabled: self.gamepad_enabled,
            diag_log: self.diag_log,
            client_id: self.client_id.clone(),
            manual_ip: self.manual_ip.clone(),
            adb_tv_ip: self.adb_tv_ip.clone(),
            adb_apk_path: self.adb_apk_path.clone(),
        });
    }

    fn is_streaming(&self) -> bool {
        self.active_stream
            .as_ref()
            .map(|s| s.is_running())
            .unwrap_or(false)
    }

    fn start_cast_to(
        &mut self,
        ip: String,
        port: u16,
        name: String,
        supports_h265: bool,
        supports_h265_10bit: bool,
        supports_opus: bool,
    ) {
        if self.is_streaming() {
            return;
        }
        self.last_target = Some(CastTarget {
            ip: ip.clone(),
            port,
            name: name.clone(),
            supports_h265,
            supports_h265_10bit,
            supports_opus,
        });
        let cfg = StreamConfig {
            target_ip: ip,
            target_port: port,
            target_name: name,
            target_supports_h265: supports_h265,
            target_supports_h265_10bit: supports_h265_10bit,
            target_supports_opus: supports_opus,
            target_dims: self.resolution.dims(),
            fps: self.fps,
            bitrate_kbps: self.bitrate_mbps * 1000,
            audio_enabled: self.audio_enabled,
            encoder: self.encoder,
            codec: self.codec,
            mode: self.mode,
            transport: self.transport,
            audio_codec: self.audio_codec,
            color_10bit: self.color_10bit,
            adaptive_bitrate: self.adaptive_bitrate,
            remember_screen: self.remember_screen,
            portal_restore_token: self.portal_restore_token.clone(),
            auto_reconnect: self.auto_reconnect,
            mute_pc_while_casting: self.mute_pc_while_casting,
            audio_app_filter: if self.audio_app_filter.trim().is_empty() {
                None
            } else {
                Some(self.audio_app_filter.clone())
            },
            gamepad_enabled: self.gamepad_enabled,
            sender_id: self.client_id.clone(),
            pin: if self.pin_code.trim().is_empty() {
                None
            } else {
                Some(self.pin_code.trim().to_string())
            },
            diag_log: self.diag_log,
        };
        self.active_stream = Some(start_streaming(cfg));
    }

    fn stop_cast(&mut self) {
        if let Some(ref s) = self.active_stream {
            s.stop();
        }
    }

    fn set_resolution(&mut self, preset: ResolutionPreset) {
        if self.is_streaming() {
            return;
        }
        self.resolution = preset;
        self.save_settings();
    }

    fn set_fps(&mut self, fps: u32) {
        if self.is_streaming() {
            return;
        }
        self.fps = fps;
        self.save_settings();
    }

    fn set_bitrate_mbps(&mut self, mbps: u32) {
        self.bitrate_mbps = mbps;
        if let Some(ref active) = self.active_stream {
            active.set_bitrate_kbps(mbps * 1000);
        }
        self.save_settings();
    }

    fn set_encoder(&mut self, enc: EncoderChoice) {
        if self.is_streaming() {
            return;
        }
        self.encoder = enc;
        self.save_settings();
    }

    fn set_codec(&mut self, codec: CodecChoice) {
        if self.is_streaming() {
            return;
        }
        self.codec = codec;
        self.save_settings();
    }

    fn set_mode(&mut self, mode: StreamMode) {
        if self.is_streaming() {
            return;
        }
        self.mode = mode;
        self.save_settings();
    }

    fn set_transport(&mut self, transport: TransportChoice) {
        if self.is_streaming() {
            return;
        }
        self.transport = transport;
        self.save_settings();
    }

    fn set_audio_codec(&mut self, audio_codec: AudioCodecChoice) {
        if self.is_streaming() {
            return;
        }
        self.audio_codec = audio_codec;
        self.save_settings();
    }

    fn toggle_color_10bit(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.color_10bit = !self.color_10bit;
        self.save_settings();
    }

    fn toggle_remember_screen(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.remember_screen = !self.remember_screen;
        if !self.remember_screen {
            self.portal_restore_token = None;
        }
        self.save_settings();
    }

    fn reset_saved_screen(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.portal_restore_token = None;
        self.save_settings();
    }

    fn toggle_auto_reconnect(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.auto_reconnect = !self.auto_reconnect;
        self.save_settings();
    }

    fn toggle_mute_pc_speakers(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.mute_pc_while_casting = !self.mute_pc_while_casting;
        self.save_settings();
    }

    fn set_audio_app_filter(&mut self, app: String) {
        if self.is_streaming() {
            return;
        }
        self.audio_app_filter = app;
        self.save_settings();
    }

    fn refresh_audio_apps(&mut self) {
        self.available_audio_apps = list_audio_apps();
    }

    fn toggle_gamepad(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.gamepad_enabled = !self.gamepad_enabled;
        self.save_settings();
    }

    fn toggle_diag_log(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.diag_log = !self.diag_log;
        self.save_settings();
    }

    fn toggle_adaptive_bitrate(&mut self) {
        self.adaptive_bitrate = !self.adaptive_bitrate;
        if let Some(ref active) = self.active_stream {
            active.set_adaptive_bitrate(self.adaptive_bitrate);
        }
        self.save_settings();
    }

    fn toggle_audio(&mut self) {
        self.audio_enabled = !self.audio_enabled;
        if let Some(ref active) = self.active_stream {
            active.set_audio_enabled(self.audio_enabled);
        }
        self.save_settings();
    }

    fn trigger_tv_scan(&mut self) {
        self.discovery.send_probe();
        self.last_probe = Instant::now();
        self.tv_scan_until = Some(Instant::now() + Duration::from_millis(1400));
    }

    fn tray_snapshot(&self, window_open: bool) -> TraySnapshot {
        let is_streaming = self.is_streaming();
        let status_label = if is_streaming {
            self.active_stream
                .as_ref()
                .map(|s| s.snapshot().state.localize(self.lang))
                .unwrap_or_default()
        } else {
            String::new()
        };

        let mut discovered: Vec<CastTarget> = self
            .discovery
            .list_devices()
            .into_iter()
            .map(|d| CastTarget {
                supports_h265: d.supports_h265(),
                supports_h265_10bit: d.supports_h265_10bit(),
                supports_opus: d.supports_opus(),
                ip: d.ip,
                port: d.stream_port,
                name: d.name,
            })
            .collect();

        let manual = self.manual_ip.trim();
        if !manual.is_empty() && !discovered.iter().any(|d| d.ip == manual) {
            discovered.push(CastTarget {
                ip: manual.to_string(),
                port: STREAM_PORT,
                name: format!("TV ({})", manual),
                supports_h265: false,
                supports_h265_10bit: false,
                supports_opus: false,
            });
        }

        TraySnapshot {
            lang: self.lang,
            window_open,
            is_streaming,
            status_label,
            last_target: self.last_target.clone(),
            discovered,
            resolution: self.resolution,
            fps: self.fps,
            bitrate_mbps: self.bitrate_mbps,
            encoder: self.encoder,
            codec: self.codec,
            mode: self.mode,
            transport: self.transport,
            audio_codec: self.audio_codec,
            color_10bit: self.color_10bit,
            adaptive_bitrate: self.adaptive_bitrate,
            audio_enabled: self.audio_enabled,
            remember_screen: self.remember_screen,
            mute_pc_while_casting: self.mute_pc_while_casting,
            auto_reconnect: self.auto_reconnect,
            gamepad_enabled: self.gamepad_enabled,
            diag_log: self.diag_log,
        }
    }

    fn sync_tray(&mut self, window_open: bool) {
        if self.tray.is_none() {
            return;
        }
        let snapshot = self.tray_snapshot(window_open);
        if let Some(ref mut tray) = self.tray {
            tray.sync(snapshot);
        }
    }

    fn active_input_mut(&mut self, field: ActiveField) -> Option<&mut String> {
        match field {
            ActiveField::ManualIp => Some(&mut self.manual_ip),
            ActiveField::PinCode => Some(&mut self.pin_code),
            ActiveField::AdbIp => Some(&mut self.adb_tv_ip),
            ActiveField::AdbApkPath => Some(&mut self.adb_apk_path),
            ActiveField::None => None,
        }
    }
}

pub struct LocalCastView {
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    spinner_tick: usize,
    active_field: ActiveField,
}

impl LocalCastView {
    fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();

        // Re-render whenever shared AppState is updated (e.g., from the system tray)
        cx.observe(&state, |_, _, cx| cx.notify()).detach();

        // Periodic UI refresh timer (120ms) for smooth spinners and live stream telemetry
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let ok = this
                .update(cx, |view, cx| {
                    view.spinner_tick = view.spinner_tick.wrapping_add(1);
                    cx.notify();
                })
                .is_ok();
            if !ok {
                break;
            }
        })
        .detach();

        Self {
            state,
            focus_handle,
            spinner_tick: 0,
            active_field: ActiveField::None,
        }
    }

    fn spinner_frame(&self) -> &'static str {
        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[self.spinner_tick % FRAMES.len()]
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.active_field == ActiveField::None {
            return;
        }
        let field = self.active_field;
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;

        if ctrl && (key == "v" || key == "V") {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let clean = text.trim().replace('\n', "");
                    self.state.update(cx, |s, cx| {
                        if let Some(buf) = s.active_input_mut(field) {
                            buf.push_str(&clean);
                            s.save_settings();
                            cx.notify();
                        }
                    });
                }
            }
            return;
        }

        if ctrl && (key == "a" || key == "u") {
            self.state.update(cx, |s, cx| {
                if let Some(buf) = s.active_input_mut(field) {
                    buf.clear();
                    s.save_settings();
                    cx.notify();
                }
            });
            return;
        }

        match key {
            "backspace" => {
                self.state.update(cx, |s, cx| {
                    if let Some(buf) = s.active_input_mut(field) {
                        buf.pop();
                        s.save_settings();
                        cx.notify();
                    }
                });
            }
            "escape" => {
                self.active_field = ActiveField::None;
                cx.notify();
            }
            "enter" => {
                if field == ActiveField::ManualIp {
                    self.state.update(cx, |s, cx| {
                        let ip = s.manual_ip.trim().to_string();
                        if !ip.is_empty() {
                            s.start_cast_to(
                                ip.clone(),
                                STREAM_PORT,
                                format!("TV ({})", ip),
                                false,
                                false,
                                false,
                            );
                            cx.notify();
                        }
                    });
                }
            }
            _ => {
                if !ctrl && !event.keystroke.modifiers.alt {
                    if let Some(ch) = &event.keystroke.key_char {
                        if !ch.chars().any(|c| c.is_control()) {
                            let ch = ch.clone();
                            self.state.update(cx, |s, cx| {
                                if let Some(buf) = s.active_input_mut(field) {
                                    buf.push_str(&ch);
                                    s.save_settings();
                                    cx.notify();
                                }
                            });
                        }
                    } else if key.len() == 1 {
                        let key_str = key.to_string();
                        self.state.update(cx, |s, cx| {
                            if let Some(buf) = s.active_input_mut(field) {
                                buf.push_str(&key_str);
                                s.save_settings();
                                cx.notify();
                            }
                        });
                    }
                }
            }
        }
    }

    fn render_pill(label: &'static str, selected: bool, disabled: bool) -> gpui::Div {
        let mut el = div()
            .px_3()
            .py_1()
            .rounded_md()
            .text_xs()
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .border_1();

        if selected {
            el = el
                .bg(rgb(ACCENT_TEAL))
                .border_color(rgb(ACCENT_TEAL_LIGHT))
                .text_color(rgb(0x041210));
        } else {
            el = el
                .bg(rgb(BG_ELEVATED))
                .border_color(rgb(BORDER_SUBTLE))
                .text_color(rgb(if disabled { TEXT_DIM } else { TEXT_MUTED }));
        }

        if !disabled {
            el = el.cursor_pointer();
        }

        el.child(label)
    }

    fn render_text_input(
        &self,
        field: ActiveField,
        value: &str,
        placeholder: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let is_focused = self.active_field == field;
        let display: SharedString = if value.is_empty() {
            placeholder.into()
        } else if is_focused {
            format!("{}|", value).into()
        } else {
            value.to_string().into()
        };

        div()
            .flex_1()
            .min_w_0()
            .overflow_x_hidden()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(BG_INPUT))
            .border_1()
            .border_color(rgb(if is_focused {
                BORDER_FOCUS
            } else {
                BORDER_SUBTLE
            }))
            .text_sm()
            .text_color(rgb(if value.is_empty() {
                TEXT_DIM
            } else {
                TEXT_PRIMARY
            }))
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.active_field = field;
                    this.focus_handle.focus(window);
                    cx.notify();
                }),
            )
            .child(display)
    }
}

impl Render for LocalCastView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            lang,
            is_streaming,
            tv_scanning,
            devices,
            adb_snap,
            adb_scanning,
            resolution,
            fps,
            bitrate_mbps,
            audio_enabled,
            encoder,
            codec,
            mode,
            transport,
            audio_codec,
            color_10bit,
            adaptive_bitrate,
            remember_screen,
            has_saved_screen,
            auto_reconnect,
            mute_pc_while_casting,
            audio_app_filter,
            available_audio_apps,
            gamepad_enabled,
            diag_log,
            pin_code,
            manual_ip,
            adb_tv_ip,
            adb_apk_path,
            active_stream_snap,
        ) = {
            let s = self.state.read(cx);
            let adb_snap = s
                .adb_state
                .lock()
                .map(|st| st.clone())
                .unwrap_or_default();
            let adb_scanning = adb_snap.scanning || s.adb_scan_until.is_some();
            let active_stream_snap = s
                .active_stream
                .as_ref()
                .map(|active| (active.snapshot(), active.is_running()));
            (
                s.lang,
                s.is_streaming(),
                s.tv_scan_until.is_some(),
                s.discovery.list_devices(),
                adb_snap,
                adb_scanning,
                s.resolution,
                s.fps,
                s.bitrate_mbps,
                s.audio_enabled,
                s.encoder,
                s.codec,
                s.mode,
                s.transport,
                s.audio_codec,
                s.color_10bit,
                s.adaptive_bitrate,
                s.remember_screen,
                s.portal_restore_token.is_some(),
                s.auto_reconnect,
                s.mute_pc_while_casting,
                s.audio_app_filter.clone(),
                s.available_audio_apps.clone(),
                s.gamepad_enabled,
                s.diag_log,
                s.pin_code.clone(),
                s.manual_ip.clone(),
                s.adb_tv_ip.clone(),
                s.adb_apk_path.clone(),
                active_stream_snap,
            )
        };

        let t = strings(lang);
        let is_wide = window.viewport_size().width >= px(820.0);
        let spinner = self.spinner_frame();

        // Top Bar (responsive wrapping, never clips controls)
        let top_bar = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .px_5()
            .py_4()
            .bg(rgb(BG_CARD))
            .border_b_1()
            .border_color(rgb(BORDER_SUBTLE))
            .child(
                div()
                    .flex_1()
                    .min_w(px(220.0))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .size(px(10.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(rgb(if is_streaming {
                                        0x22C55E
                                    } else {
                                        ACCENT_TEAL_LIGHT
                                    })),
                            )
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .child("LocalCast"),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.subtitle),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    // Language selector pills (EN | TR | DE)
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .p_1()
                            .rounded_md()
                            .bg(rgb(BG_APP))
                            .border_1()
                            .border_color(rgb(BORDER_SUBTLE))
                            .children(Language::all().into_iter().map(|l| {
                                let active = lang == l;
                                div()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .cursor_pointer()
                                    .bg(rgb(if active { ACCENT_TEAL } else { BG_APP }))
                                    .text_color(rgb(if active { 0x041210 } else { TEXT_MUTED }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.lang = l;
                                                s.save_settings();
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .child(l.code())
                            })),
                    )
                    // Scan TVs button with live loading spinner
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(if tv_scanning { 0x0E2F2C } else { BG_ELEVATED }))
                            .border_1()
                            .border_color(rgb(if tv_scanning {
                                ACCENT_TEAL
                            } else {
                                BORDER_SUBTLE
                            }))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if tv_scanning {
                                ACCENT_TEAL_LIGHT
                            } else {
                                TEXT_PRIMARY
                            }))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.trigger_tv_scan();
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(if tv_scanning {
                                format!("{} {}", spinner, t.scanning_tvs)
                            } else {
                                t.scan_tvs.to_string()
                            }),
                    ),
            );

        // Active Stream Status Banner
        let last_error_is_pin = matches!(
            active_stream_snap
                .as_ref()
                .and_then(|(st, _)| st.last_error.as_ref()),
            Some(StreamError::PinRequired(_))
        );
        let status_banner = active_stream_snap.map(|(stats, running)| {
            let has_err = stats.last_error.is_some();

            let (bg_col, border_col) = if has_err {
                (0x331618, 0x991B1B)
            } else if running {
                (0x0E2F2C, ACCENT_TEAL)
            } else {
                (BG_ELEVATED, BORDER_SUBTLE)
            };

            div()
                .flex()
                .items_center()
                .justify_between()
                .p_4()
                .rounded_lg()
                .bg(rgb(bg_col))
                .border_1()
                .border_color(rgb(border_col))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(stats.state.localize(lang)),
                        )
                        .when(running && stats.video_frames > 0, |el| {
                            let abr_suffix = if stats.abr_throttled {
                                format!(" (ABR {:.1}M)", stats.effective_bitrate_kbps as f64 / 1000.0)
                            } else {
                                String::new()
                            };
                            let gpu_tag = if stats.gpu_zero_copy { " • GPU" } else { "" };
                            let codec_tag = if stats.active_codec.is_empty() {
                                String::new()
                            } else {
                                format!(" {}", stats.active_codec)
                            };
                            let res_tag = if stats.active_width > 0 && stats.active_height > 0 {
                                format!(" • {}x{}", stats.active_width, stats.active_height)
                            } else {
                                String::new()
                            };
                            let transport_tag = if stats.active_transport.is_empty() {
                                String::new()
                            } else {
                                format!(" • {}", stats.active_transport)
                            };
                            let audio_tag = if stats.active_audio_codec.is_empty() {
                                String::new()
                            } else {
                                format!(" • {}", stats.active_audio_codec)
                            };

                            let mut fb_parts: Vec<String> = Vec::new();
                            if let Some(tv_fps) = stats.tv_render_fps {
                                fb_parts.push(format!("TV: {:.1} FPS", tv_fps));
                            }
                            if let Some(dec_ms) = stats.tv_decode_ms {
                                fb_parts.push(format!("Decode: {:.1} ms", dec_ms));
                            }
                            if let Some(rtt_ms) = stats.lan_rtt_ms {
                                fb_parts.push(format!("RTT: {:.1} ms", rtt_ms));
                            }
                            if stats.tv_render_fps.is_some() {
                                fb_parts.push(format!("Drop: {}", stats.tv_dropped_frames));
                            }
                            if stats.gamepad_active {
                                fb_parts.push("Gamepad".to_string());
                            }
                            let feedback_line = if fb_parts.is_empty() {
                                None
                            } else {
                                Some(fb_parts.join("   •   "))
                            };

                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0xCBD5E1))
                                    .child(format!(
                                        "{}: {:.1} Mbps{}   •   {:.0} FPS{}   •   {}{}{}{}{}",
                                        t.stats_speed,
                                        stats.current_mbps,
                                        abr_suffix,
                                        stats.current_fps,
                                        res_tag,
                                        stats.active_encoder,
                                        codec_tag,
                                        transport_tag,
                                        audio_tag,
                                        gpu_tag
                                    )),
                            )
                            .when_some(feedback_line, |el2, line| {
                                el2.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(ACCENT_TEAL_LIGHT))
                                        .child(line),
                                )
                            })
                        })
                        .when_some(stats.diag_log_path.as_ref(), |el, path| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child(format!("Log: {}", path)),
                            )
                        })
                        .when_some(stats.last_error.as_ref(), |el, err| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0xFCA5A5))
                                    .child(err.localize(lang)),
                            )
                        }),
                )
                .child(if running {
                    div()
                        .px_4()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(ACCENT_RED))
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.stop_cast();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(t.stop_cast)
                } else {
                    div()
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(BG_CARD))
                        .border_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.active_stream = None;
                                    cx.notify();
                                });
                            }),
                        )
                        .child(t.dismiss)
                })
        });

        // LEFT COLUMN: Discovered TVs + Optional PIN Card + Manual IP
        let any_tv_needs_pin = devices.iter().any(|d| d.pin_required)
            || !pin_code.trim().is_empty()
            || last_error_is_pin;
        let mut tv_list_container = div().flex().flex_col().gap_2();
        if devices.is_empty() {
            tv_list_container = tv_list_container.child(
                div()
                    .p_4()
                    .rounded_lg()
                    .bg(rgb(BG_CARD))
                    .border_1()
                    .border_color(rgb(BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT_PRIMARY))
                            .child(t.no_tv_found),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.no_tv_hint),
                    ),
            );
        } else {
            for dev in devices {
                let ip = dev.ip.clone();
                let port = dev.stream_port;
                let name = dev.name.clone();
                let supports_h265 = dev.supports_h265();
                let supports_h265_10bit = dev.supports_h265_10bit();
                let supports_opus = dev.supports_opus();
                let mut caps = Vec::new();
                if supports_h265_10bit {
                    caps.push("H.265 10b");
                } else if supports_h265 {
                    caps.push("H.265");
                }
                if supports_opus {
                    caps.push("Opus");
                }
                if dev.pin_required {
                    caps.push("PIN");
                }
                let codec_badge = if caps.is_empty() {
                    String::new()
                } else {
                    format!("  •  {}", caps.join(" / "))
                };
                tv_list_container = tv_list_container.child(
                    div()
                        .p_4()
                        .rounded_lg()
                        .bg(rgb(BG_CARD))
                        .border_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .child(dev.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child(format!(
                                            "{}  •  {}:{}  •  {}x{}{}",
                                            dev.model,
                                            dev.ip,
                                            dev.stream_port,
                                            dev.width,
                                            dev.height,
                                            codec_badge
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .px_4()
                                .py_2()
                                .rounded_md()
                                .bg(rgb(if is_streaming {
                                    BG_ELEVATED
                                } else {
                                    ACCENT_TEAL
                                }))
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(if is_streaming { TEXT_DIM } else { 0x041210 }))
                                .when(!is_streaming, |el| {
                                    el.cursor_pointer().on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let ip = ip.clone();
                                            let name = name.clone();
                                            this.state.update(cx, |s, cx| {
                                                s.start_cast_to(
                                                    ip,
                                                    port,
                                                    name,
                                                    supports_h265,
                                                    supports_h265_10bit,
                                                    supports_opus,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                    )
                                })
                                .child(t.cast),
                        ),
                );
            }
        }

        let can_manual_cast = !is_streaming && !manual_ip.trim().is_empty();
        let manual_card = div()
            .w_full()
            .min_w_0()
            .p_4()
            .rounded_lg()
            .bg(rgb(BG_CARD))
            .border_1()
            .border_color(rgb(BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(TEXT_PRIMARY))
                    .child(t.manual_connect),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.render_text_input(
                        ActiveField::ManualIp,
                        &manual_ip,
                        t.ip_placeholder,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(if can_manual_cast {
                                ACCENT_TEAL
                            } else {
                                BG_ELEVATED
                            }))
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(if can_manual_cast { 0x041210 } else { TEXT_DIM }))
                            .when(can_manual_cast, |el| {
                                el.cursor_pointer().on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.state.update(cx, |s, cx| {
                                            let ip = s.manual_ip.trim().to_string();
                                            if !ip.is_empty() {
                                                s.start_cast_to(
                                                    ip.clone(),
                                                    STREAM_PORT,
                                                    format!("TV ({})", ip),
                                                    false,
                                                    false,
                                                    false,
                                                );
                                                cx.notify();
                                            }
                                        });
                                    }),
                                )
                            })
                            .child(t.connect_and_cast),
                    ),
            );

        let pin_card = if any_tv_needs_pin {
            Some(
                div()
                    .w_full()
                    .min_w_0()
                    .p_4()
                    .rounded_lg()
                    .bg(rgb(BG_CARD))
                    .border_1()
                    .border_color(rgb(0xCA8A04))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFACC15))
                            .child(t.pin_label),
                    )
                    .child(self.render_text_input(
                        ActiveField::PinCode,
                        &pin_code,
                        t.pin_placeholder,
                        cx,
                    )),
            )
        } else {
            None
        };

        let left_col = div()
            .w_full()
            .min_w_0()
            .when(is_wide, |el| el.flex_1())
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.discovered_tvs),
                    )
                    .when(tv_scanning, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(rgb(ACCENT_TEAL_LIGHT))
                                .child(format!("{} {}", spinner, t.scanning_tvs)),
                        )
                    }),
            )
            .child(tv_list_container)
            .when_some(pin_card, |el, card| el.child(card))
            .child(manual_card);

        // RIGHT COLUMN: Stream Settings + ADB Network TV Installer
        let settings_card = div()
            .p_4()
            .rounded_lg()
            .bg(rgb(BG_CARD))
            .border_1()
            .border_color(rgb(BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(TEXT_PRIMARY))
                    .child(t.stream_settings),
            )
            // Stream Mode (Game vs Smooth)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.stream_mode))
                    .child(div().flex().flex_wrap().gap_2().children(
                        [
                            (StreamMode::Game, t.mode_game),
                            (StreamMode::Smooth, t.mode_smooth),
                        ]
                        .into_iter()
                        .map(|(m, lbl)| {
                            Self::render_pill(lbl, mode == m, is_streaming).when(
                                !is_streaming,
                                |el| {
                                    el.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.set_mode(m);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                },
                            )
                        }),
                    )),
            )
            // Resolution (includes Native 1:1 monitor resolution)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.resolution))
                    .child(div().flex().flex_wrap().gap_1().children(
                        [
                            ResolutionPreset::Native,
                            ResolutionPreset::Hd720,
                            ResolutionPreset::Fhd1080,
                            ResolutionPreset::Qhd1440,
                            ResolutionPreset::Uhd4k,
                        ]
                        .into_iter()
                        .map(|preset| {
                            Self::render_pill(
                                preset.short_label(),
                                resolution == preset,
                                is_streaming,
                            )
                            .when(!is_streaming, |el| {
                                el.on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.state.update(cx, |s, cx| {
                                            s.set_resolution(preset);
                                            cx.notify();
                                        });
                                    }),
                                )
                            })
                        }),
                    )),
            )
            // FPS + Bitrate row
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.framerate))
                            .child(div().flex().gap_1().children([30u32, 60u32, 120u32].into_iter().map(
                                |fps_val| {
                                    let lbl = match fps_val {
                                        30 => "30",
                                        120 => "120",
                                        _ => "60",
                                    };
                                    Self::render_pill(lbl, fps == fps_val, is_streaming).when(
                                        !is_streaming,
                                        |el| {
                                            el.on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.state.update(cx, |s, cx| {
                                                        s.set_fps(fps_val);
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                        },
                                    )
                                },
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.bitrate))
                            .child(div().flex().flex_wrap().gap_1().children(
                                [(6u32, "6M"), (12, "12M"), (18, "18M"), (25, "25M"), (40, "40M")]
                                    .into_iter()
                                    .map(|(mbps, lbl)| {
                                        // Bitrate can be changed live even while streaming!
                                        Self::render_pill(lbl, bitrate_mbps == mbps, false)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.state.update(cx, |s, cx| {
                                                        s.set_bitrate_mbps(mbps);
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                    }),
                            )),
                    ),
            )
            // Codec + Encoder
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.codec))
                    .child(div().flex().gap_2().children(
                        [
                            (CodecChoice::Auto, t.codec_auto),
                            (CodecChoice::H265, "H.265"),
                            (CodecChoice::H264, "H.264"),
                        ]
                        .into_iter()
                        .map(|(c, lbl)| {
                            Self::render_pill(lbl, codec == c, is_streaming).when(
                                !is_streaming,
                                |el| {
                                    el.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.set_codec(c);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                },
                            )
                        }),
                    )),
            )
            // Encoder
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.encoder))
                    .child(div().flex().gap_2().children(
                        [
                            (EncoderChoice::Auto, t.enc_auto),
                            (EncoderChoice::Nvenc, t.enc_nvenc),
                            (EncoderChoice::Vaapi, t.enc_vaapi),
                            (EncoderChoice::X264, t.enc_x264),
                        ]
                        .into_iter()
                        .map(|(enc, lbl)| {
                            Self::render_pill(lbl, encoder == enc, is_streaming).when(
                                !is_streaming,
                                |el| {
                                    el.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.set_encoder(enc);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                },
                            )
                        }),
                    )),
            )
            // Transport (UDP+FEC vs TCP) + Audio Codec (Auto / Opus / PCM)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.transport))
                            .child(div().flex().gap_1().children(
                                [
                                    (TransportChoice::Udp, t.transport_udp),
                                    (TransportChoice::Tcp, t.transport_tcp),
                                ]
                                .into_iter()
                                .map(|(tr, lbl)| {
                                    Self::render_pill(lbl, transport == tr, is_streaming).when(
                                        !is_streaming,
                                        |el| {
                                            el.on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.state.update(cx, |s, cx| {
                                                        s.set_transport(tr);
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                        },
                                    )
                                }),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.audio_codec))
                            .child(div().flex().gap_1().children(
                                [
                                    (AudioCodecChoice::Auto, t.codec_auto),
                                    (AudioCodecChoice::Opus, "Opus"),
                                    (AudioCodecChoice::Pcm, "PCM"),
                                ]
                                .into_iter()
                                .map(|(ac, lbl)| {
                                    Self::render_pill(lbl, audio_codec == ac, is_streaming).when(
                                        !is_streaming,
                                        |el| {
                                            el.on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.state.update(cx, |s, cx| {
                                                        s.set_audio_codec(ac);
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                        },
                                    )
                                }),
                            )),
                    ),
            )
            // 10-bit Color (HEVC Main10) toggle
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.color_10bit),
                    )
                    .child(
                        Self::render_pill(
                            if color_10bit { t.abr_on } else { t.abr_off },
                            color_10bit,
                            is_streaming,
                        )
                        .when(!is_streaming, |el| {
                            el.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.toggle_color_10bit();
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                    ),
            )
            // Adaptive Bitrate toggle (live-toggleable!)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.adaptive_bitrate),
                    )
                    .child(
                        Self::render_pill(
                            if adaptive_bitrate { t.abr_on } else { t.abr_off },
                            adaptive_bitrate,
                            false,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.toggle_adaptive_bitrate();
                                    cx.notify();
                                });
                            }),
                        ),
                    ),
            )
            // System Audio toggle (live mute/unmute even while streaming!)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.system_audio),
                    )
                    .child(
                        Self::render_pill(
                            if audio_enabled {
                                t.audio_on
                            } else {
                                t.audio_off
                            },
                            audio_enabled,
                            false,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.toggle_audio();
                                    cx.notify();
                                });
                            }),
                        ),
                    ),
            )
            // Audio Source (All System vs specific running application)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pt_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.audio_source))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(ACCENT_TEAL_LIGHT))
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.refresh_audio_apps();
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .child(t.audio_refresh),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .child(
                                Self::render_pill(
                                    t.audio_all_system,
                                    audio_app_filter.is_empty(),
                                    is_streaming,
                                )
                                .when(!is_streaming, |el| {
                                    el.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.set_audio_app_filter(String::new());
                                                cx.notify();
                                            });
                                        }),
                                    )
                                }),
                            )
                            .children(available_audio_apps.into_iter().take(6).map(|app_name| {
                                let selected = audio_app_filter.eq_ignore_ascii_case(&app_name);
                                let app_click = app_name.clone();
                                let mut pill = div()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .text_xs()
                                    .font_weight(if selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .border_1();
                                pill = if selected {
                                    pill.bg(rgb(ACCENT_TEAL))
                                        .border_color(rgb(ACCENT_TEAL_LIGHT))
                                        .text_color(rgb(0x041210))
                                } else {
                                    pill.bg(rgb(BG_ELEVATED))
                                        .border_color(rgb(BORDER_SUBTLE))
                                        .text_color(rgb(if is_streaming {
                                            TEXT_DIM
                                        } else {
                                            TEXT_MUTED
                                        }))
                                };
                                if !is_streaming {
                                    pill = pill.cursor_pointer().on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let app_click = app_click.clone();
                                            this.state.update(cx, |s, cx| {
                                                s.set_audio_app_filter(app_click);
                                                cx.notify();
                                            });
                                        }),
                                    );
                                }
                                pill.child(app_name)
                            })),
                    ),
            )
            // Mute PC Speakers While Casting
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.mute_pc_audio),
                    )
                    .child(
                        Self::render_pill(
                            if mute_pc_while_casting { t.abr_on } else { t.abr_off },
                            mute_pc_while_casting,
                            is_streaming,
                        )
                        .when(!is_streaming, |el| {
                            el.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.toggle_mute_pc_speakers();
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                    ),
            )
            // Remember Screen (1-Click Cast via Wayland restore_token)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.remember_screen),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(has_saved_screen && !is_streaming, |el| {
                                el.child(
                                    Self::render_pill(t.reset_screen, false, false).on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.reset_saved_screen();
                                                cx.notify();
                                            });
                                        }),
                                    ),
                                )
                            })
                            .child(
                                Self::render_pill(
                                    if remember_screen { t.abr_on } else { t.abr_off },
                                    remember_screen,
                                    is_streaming,
                                )
                                .when(!is_streaming, |el| {
                                    el.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.toggle_remember_screen();
                                                cx.notify();
                                            });
                                        }),
                                    )
                                }),
                            ),
                    ),
            )
            // Auto-Reconnect toggle
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.auto_reconnect),
                    )
                    .child(
                        Self::render_pill(
                            if auto_reconnect { t.abr_on } else { t.abr_off },
                            auto_reconnect,
                            is_streaming,
                        )
                        .when(!is_streaming, |el| {
                            el.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.toggle_auto_reconnect();
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                    ),
            )
            // TV Bluetooth Gamepad -> PC virtual Xbox 360 controller toggle
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.gamepad_forward),
                    )
                    .child(
                        Self::render_pill(
                            if gamepad_enabled { t.abr_on } else { t.abr_off },
                            gamepad_enabled,
                            is_streaming,
                        )
                        .when(!is_streaming, |el| {
                            el.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.toggle_gamepad();
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                    ),
            )
            // Optional Diagnostic Log toggle (writes PC + TV drop/timing metrics to logs/)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.diag_log),
                    )
                    .child(
                        Self::render_pill(
                            if diag_log { t.abr_on } else { t.abr_off },
                            diag_log,
                            is_streaming,
                        )
                        .when(!is_streaming, |el| {
                            el.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.toggle_diag_log();
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                    ),
            );

        // ADB TV Installer Card with automatic LAN discovery + manual IP fallback
        let mut adb_devices_el = div().flex().flex_col().gap_1();
        if adb_scanning {
            adb_devices_el = adb_devices_el.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0x0E2F2C))
                    .border_1()
                    .border_color(rgb(ACCENT_TEAL))
                    .text_xs()
                    .text_color(rgb(ACCENT_TEAL_LIGHT))
                    .child(format!("{} {}", spinner, t.adb_scanning)),
            );
        } else if adb_snap.discovered.is_empty() {
            if adb_snap.has_scanned {
                adb_devices_el = adb_devices_el.child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_DIM))
                        .child(t.adb_no_devices),
                );
            }
        } else {
            for dev in &adb_snap.discovered {
                let ip_click = dev.ip.clone();
                let is_selected = adb_tv_ip.trim() == dev.ip;
                adb_devices_el = adb_devices_el.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(BG_ELEVATED))
                        .border_1()
                        .border_color(rgb(if is_selected {
                            BORDER_FOCUS
                        } else {
                            BORDER_SUBTLE
                        }))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(format!("{}  ({}:{})", dev.label, dev.ip, dev.port)),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .bg(rgb(ACCENT_TEAL))
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0x041210))
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        let ip_click = ip_click.clone();
                                        this.state.update(cx, |s, cx| {
                                            s.adb_tv_ip = ip_click;
                                            s.save_settings();
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(t.adb_select),
                        ),
                );
            }
        }

        let can_adb_install = !adb_snap.in_progress
            && !adb_tv_ip.trim().is_empty()
            && !adb_apk_path.trim().is_empty();

        let adb_card = div()
            .p_4()
            .rounded_lg()
            .bg(rgb(BG_CARD))
            .border_1()
            .border_color(rgb(BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT_PRIMARY))
                            .child(t.adb_section_title),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(if adb_scanning { 0x0E2F2C } else { BG_ELEVATED }))
                            .border_1()
                            .border_color(rgb(if adb_scanning {
                                ACCENT_TEAL
                            } else {
                                BORDER_SUBTLE
                            }))
                            .text_xs()
                            .text_color(rgb(if adb_scanning {
                                ACCENT_TEAL_LIGHT
                            } else {
                                TEXT_PRIMARY
                            }))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.adb_scan_until =
                                            Some(Instant::now() + Duration::from_millis(900));
                                        scan_adb_tvs(s.adb_state.clone());
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(if adb_scanning {
                                format!("{} {}", spinner, t.scanning_tvs)
                            } else {
                                t.adb_scan_btn.to_string()
                            }),
                    ),
            )
            .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.adb_hint))
            .child(adb_devices_el)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.adb_tv_ip))
                    .child(self.render_text_input(
                        ActiveField::AdbIp,
                        &adb_tv_ip,
                        t.ip_placeholder,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.adb_apk_path))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(self.render_text_input(
                                ActiveField::AdbApkPath,
                                &adb_apk_path,
                                "../android-tv/app/build/outputs/apk/debug/app-debug.apk",
                                cx,
                            ))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgb(BG_ELEVATED))
                                    .border_1()
                                    .border_color(rgb(BORDER_SUBTLE))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            let state = this.state.clone();
                                            let receiver = cx.prompt_for_paths(PathPromptOptions {
                                                files: true,
                                                directories: false,
                                                multiple: false,
                                                prompt: Some("LocalCast TV APK".into()),
                                            });
                                            cx.spawn(async move |_this, cx| {
                                                if let Ok(Ok(Some(paths))) = receiver.await {
                                                    if let Some(path) = paths.into_iter().next() {
                                                        let _ = state.update(cx, |s, cx| {
                                                            s.adb_apk_path =
                                                                path.to_string_lossy().to_string();
                                                            s.save_settings();
                                                            cx.notify();
                                                        });
                                                    }
                                                }
                                            })
                                            .detach();
                                        }),
                                    )
                                    .child(t.adb_browse),
                            ),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .py_2()
                    .rounded_md()
                    .flex()
                    .justify_center()
                    .bg(rgb(if can_adb_install {
                        ACCENT_TEAL
                    } else {
                        BG_ELEVATED
                    }))
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(if can_adb_install { 0x041210 } else { TEXT_DIM }))
                    .when(can_adb_install, |el| {
                        el.cursor_pointer().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    install_apk_over_adb(
                                        s.adb_tv_ip.trim().to_string(),
                                        s.adb_apk_path.trim().to_string(),
                                        s.adb_state.clone(),
                                    );
                                    cx.notify();
                                });
                            }),
                        )
                    })
                    .child(if adb_snap.in_progress {
                        t.adb_installing
                    } else {
                        t.adb_install_btn
                    }),
            )
            .when_some(adb_snap.status.as_ref(), |el, status| {
                el.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(if adb_snap.is_error { 0x331618 } else { 0x0E2F2C }))
                        .text_xs()
                        .text_color(rgb(if adb_snap.is_error {
                            0xFCA5A5
                        } else {
                            0x5EEAD4
                        }))
                        .child(status.localize(lang)),
                )
            });

        let right_col = div()
            .w_full()
            .min_w_0()
            .when(is_wide, |el| el.w(px(390.0)).flex_shrink_0())
            .flex()
            .flex_col()
            .gap_4()
            .child(settings_card)
            .child(adb_card);

        let columns = if is_wide {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .items_start()
                .gap_5()
                .child(left_col)
                .child(right_col)
        } else {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_4()
                .child(left_col)
                .child(right_col)
        };

        div()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .overflow_hidden()
            .bg(rgb(BG_APP))
            .text_color(rgb(TEXT_PRIMARY))
            .flex()
            .flex_col()
            .child(top_bar)
            .child(
                div()
                    .id("main_scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .when_some(status_banner, |el, banner| el.child(banner))
                    .child(columns),
            )
    }
}

fn open_main_window(state: Entity<AppState>, cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(960.0), px(720.0)), cx);
    let result = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(460.0), px(500.0))),
            titlebar: Some(TitlebarOptions {
                title: Some("LocalCast".into()),
                ..Default::default()
            }),
            app_id: Some("localcast".into()),
            ..Default::default()
        },
        |window, cx| {
            cx.new(|cx| {
                let view = LocalCastView::new(state.clone(), cx);
                view.focus_handle.focus(window);
                view
            })
        },
    );

    if let Err(err) = result {
        log::error!("Failed to open LocalCast GPUI window: {}", err);
    } else {
        cx.activate(true);
        state.update(cx, |s, _| s.sync_tray(true));
    }
}

fn close_all_windows(cx: &mut App) {
    for handle in cx.windows() {
        let _ = handle.update(cx, |_, window, _| {
            window.remove_window();
        });
    }
}

pub fn run_gui() {
    Application::new().run(|cx: &mut App| {
        let state = cx.new(|_cx| AppState::new());

        let initial_snapshot = state.read(cx).tray_snapshot(true);
        let tray_rx = if let Some((controller, rx)) = TrayController::spawn(initial_snapshot) {
            state.update(cx, |s, _| s.tray = Some(controller));
            Some(rx)
        } else {
            None
        };

        // Keep running in the system tray when the window is closed; quit if no tray is active.
        cx.on_window_closed({
            let state = state.clone();
            move |cx| {
                if cx.windows().is_empty() {
                    let has_tray = state.read(cx).tray.is_some();
                    if has_tray {
                        state.update(cx, |s, _| s.sync_tray(false));
                    } else {
                        cx.quit();
                    }
                }
            }
        })
        .detach();

        open_main_window(state.clone(), cx);

        // App-level background loop: handles tray commands, periodic discovery probes, and tray state sync.
        cx.spawn({
            let state = state.clone();
            async move |cx| loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;

                let mut should_quit = false;

                if let Some(ref rx) = tray_rx {
                    while let Ok(cmd) = rx.try_recv() {
                        let res = cx.update(|cx| match cmd {
                            TrayCommand::ToggleWindow => {
                                if cx.windows().is_empty() {
                                    open_main_window(state.clone(), cx);
                                } else {
                                    close_all_windows(cx);
                                }
                            }
                            TrayCommand::ShowWindow => {
                                if cx.windows().is_empty() {
                                    open_main_window(state.clone(), cx);
                                } else {
                                    cx.activate(true);
                                    if let Some(w) = cx.windows().into_iter().next() {
                                        let _ = w.update(cx, |_, window, _| {
                                            window.activate_window();
                                        });
                                    }
                                }
                            }
                            TrayCommand::HideWindow => {
                                close_all_windows(cx);
                            }
                            TrayCommand::StartCast(target) => {
                                state.update(cx, |s, cx| {
                                    s.start_cast_to(
                                        target.ip,
                                        target.port,
                                        target.name,
                                        target.supports_h265,
                                        target.supports_h265_10bit,
                                        target.supports_opus,
                                    );
                                    cx.notify();
                                });
                            }
                            TrayCommand::StopCast => {
                                state.update(cx, |s, cx| {
                                    s.stop_cast();
                                    cx.notify();
                                });
                            }
                            TrayCommand::ScanTvs => {
                                state.update(cx, |s, cx| {
                                    s.trigger_tv_scan();
                                    cx.notify();
                                });
                            }
                            TrayCommand::SetResolution(preset) => {
                                state.update(cx, |s, cx| {
                                    s.set_resolution(preset);
                                    cx.notify();
                                });
                            }
                            TrayCommand::SetFps(fps) => {
                                state.update(cx, |s, cx| {
                                    s.set_fps(fps);
                                    cx.notify();
                                });
                            }
                            TrayCommand::SetBitrateMbps(mbps) => {
                                state.update(cx, |s, cx| {
                                    s.set_bitrate_mbps(mbps);
                                    cx.notify();
                                });
                            }
                            TrayCommand::SetEncoder(enc) => {
                                state.update(cx, |s, cx| {
                                    s.set_encoder(enc);
                                    cx.notify();
                                });
                            }
                            TrayCommand::SetCodec(codec) => {
                                state.update(cx, |s, cx| {
                                    s.set_codec(codec);
                                    cx.notify();
                                });
                            }
                            TrayCommand::SetMode(mode) => {
                                state.update(cx, |s, cx| {
                                    s.set_mode(mode);
                                    cx.notify();
                                });
                            }
                            TrayCommand::SetTransport(tr) => {
                                state.update(cx, |s, cx| {
                                    s.set_transport(tr);
                                    cx.notify();
                                });
                            }
                            TrayCommand::SetAudioCodec(ac) => {
                                state.update(cx, |s, cx| {
                                    s.set_audio_codec(ac);
                                    cx.notify();
                                });
                            }
                            TrayCommand::ToggleColor10Bit => {
                                state.update(cx, |s, cx| {
                                    s.toggle_color_10bit();
                                    cx.notify();
                                });
                            }
                            TrayCommand::ToggleRememberScreen => {
                                state.update(cx, |s, cx| {
                                    s.toggle_remember_screen();
                                    cx.notify();
                                });
                            }
                            TrayCommand::ToggleMutePcSpeakers => {
                                state.update(cx, |s, cx| {
                                    s.toggle_mute_pc_speakers();
                                    cx.notify();
                                });
                            }
                            TrayCommand::ToggleAutoReconnect => {
                                state.update(cx, |s, cx| {
                                    s.toggle_auto_reconnect();
                                    cx.notify();
                                });
                            }
                            TrayCommand::ToggleGamepad => {
                                state.update(cx, |s, cx| {
                                    s.toggle_gamepad();
                                    cx.notify();
                                });
                            }
                            TrayCommand::ToggleDiagLog => {
                                state.update(cx, |s, cx| {
                                    s.toggle_diag_log();
                                    cx.notify();
                                });
                            }
                            TrayCommand::ToggleAdaptiveBitrate => {
                                state.update(cx, |s, cx| {
                                    s.toggle_adaptive_bitrate();
                                    cx.notify();
                                });
                            }
                            TrayCommand::ToggleAudio => {
                                state.update(cx, |s, cx| {
                                    s.toggle_audio();
                                    cx.notify();
                                });
                            }
                            TrayCommand::Quit => {
                                state.update(cx, |s, _| {
                                    s.stop_cast();
                                    if let Some(ref tray) = s.tray {
                                        tray.shutdown();
                                    }
                                });
                                cx.quit();
                                should_quit = true;
                            }
                        });
                        if res.is_err() || should_quit {
                            break;
                        }
                    }
                }

                if should_quit {
                    break;
                }

                let ok = cx
                    .update(|cx| {
                        let window_open = !cx.windows().is_empty();
                        state.update(cx, |s, _| {
                            if let Some(until) = s.tv_scan_until {
                                if Instant::now() >= until {
                                    s.tv_scan_until = None;
                                }
                            }
                            if let Some(until) = s.adb_scan_until {
                                if Instant::now() >= until {
                                    s.adb_scan_until = None;
                                }
                            }
                            if let Some(ref active) = s.active_stream {
                                if let Some(new_tok) = active.take_new_restore_token() {
                                    if s.remember_screen
                                        && s.portal_restore_token.as_deref() != Some(new_tok.as_str())
                                    {
                                        s.portal_restore_token = Some(new_tok);
                                        s.save_settings();
                                    }
                                }
                            }
                            if !s.is_streaming() && s.last_probe.elapsed() >= Duration::from_secs(2)
                            {
                                s.discovery.send_light_probe();
                                s.last_probe = Instant::now();
                            }
                            s.sync_tray(window_open);
                        });
                    })
                    .is_ok();

                if !ok {
                    break;
                }
            }
        })
        .detach();
    });
}
