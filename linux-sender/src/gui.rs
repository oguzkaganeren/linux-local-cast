use crate::adb_install::{
    find_default_apk_path, install_apk_over_adb, scan_adb_tvs, AdbInstallState,
};
use crate::audio::list_audio_apps;
use crate::autostart::{is_autostart_enabled, set_autostart_enabled};
use crate::benchmark::{
    start_lan_benchmark, BenchmarkState, NetworkQuality, RecommendedSettings, TargetCapabilities,
};
use crate::discovery::DiscoveryManager;
use crate::gamepad::check_uinput_access;
use crate::i18n::{strings, Language, StreamError};
use crate::protocol::STREAM_PORT;
use crate::settings::{self, AppSettings, ResolutionPreset};
use crate::single_instance::{termination_requested, InstanceCommand, SingleInstanceGuard};
use crate::streamer::{
    start_streaming, ActiveStream, AudioCodecChoice, CodecChoice, EncoderChoice, StreamConfig,
    StreamMode, TransportChoice,
};
use crate::tray::{CastTarget, TrayCommand, TrayController, TraySnapshot};
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    switch::Switch,
    tab::{Tab, TabBar},
    v_flex, Disableable as _, Sizable as _, Theme, ThemeMode,
};
use gpui_kit::{
    div, prelude::*, px, rgb, size, App, Bounds, Context, ElementId, Entity, FocusHandle,
    FontWeight, MouseButton, PathPromptOptions, QuitMode, SharedString, Subscription,
    TitlebarOptions, Window, WindowBounds, WindowOptions,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// Palette (Zed / LocalSend inspired sleek dark slate + teal)
const BG_APP: u32 = 0x0B0F17;
const BG_CARD: u32 = 0x131A26;
const BG_ELEVATED: u32 = 0x1B2434;
const BORDER_SUBTLE: u32 = 0x243044;
const BORDER_FOCUS: u32 = 0x2DD4BF;
const ACCENT_TEAL: u32 = 0x14B8A6;
const ACCENT_TEAL_LIGHT: u32 = 0x2DD4BF;
const TEXT_PRIMARY: u32 = 0xF1F5F9;
const TEXT_MUTED: u32 = 0x94A3B8;
const TEXT_DIM: u32 = 0x64748B;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MainTab {
    Cast,
    AdbInstall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Video,
    Audio,
    System,
}

pub struct GuiLaunchOptions {
    pub start_minimized: bool,
    pub initial_cast_target: Option<String>,
    pub instance_guard: Option<SingleInstanceGuard>,
}

/// Persistent application state that outlives individual GPUI windows so casting
/// and settings continue seamlessly when minimized to the system tray.
struct AppState {
    lang: Language,
    discovery: DiscoveryManager,
    last_probe: Instant,
    active_stream: Option<ActiveStream>,
    last_target: Option<CastTarget>,
    pending_cli_cast: Option<(String, Instant)>,
    tv_scan_until: Option<Instant>,
    adb_scan_until: Option<Instant>,
    bench_state: Arc<Mutex<BenchmarkState>>,
    uinput_available: bool,
    autostart_enabled: bool,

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
    hdr10: bool,
    encrypt: bool,
    virtual_display: bool,
    adaptive_bitrate: bool,
    remember_screen: bool,
    portal_restore_token: Option<String>,
    auto_reconnect: bool,
    mute_pc_while_casting: bool,
    audio_app_filter: String,
    available_audio_apps: Vec<String>,
    gamepad_enabled: bool,
    remote_input_enabled: bool,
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
    settings_dirty_at: Option<Instant>,
    window_opening: bool,
    pending_audio_apps: Arc<Mutex<Option<Vec<String>>>>,
}

impl AppState {
    fn new(initial_cast_target: Option<String>) -> Self {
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

        let mut app_state = Self {
            lang: saved.lang,
            discovery: DiscoveryManager::start(),
            last_probe: Instant::now(),
            active_stream: None,
            last_target: None,
            pending_cli_cast: initial_cast_target.map(|t| (t, Instant::now())),
            tv_scan_until: Some(Instant::now() + Duration::from_millis(1200)),
            adb_scan_until: None,
            bench_state: Arc::new(Mutex::new(BenchmarkState::default())),
            uinput_available: check_uinput_access().is_ok(),
            autostart_enabled: is_autostart_enabled(),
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
            hdr10: saved.hdr10,
            encrypt: saved.encrypt,
            virtual_display: saved.virtual_display,
            adaptive_bitrate: saved.adaptive_bitrate,
            remember_screen: saved.remember_screen,
            portal_restore_token: saved.portal_restore_token,
            auto_reconnect: saved.auto_reconnect,
            mute_pc_while_casting: saved.mute_pc_while_casting,
            audio_app_filter: saved.audio_app_filter,
            available_audio_apps: Vec::new(),
            gamepad_enabled: saved.gamepad_enabled,
            remote_input_enabled: saved.remote_input_enabled,
            diag_log: saved.diag_log,
            client_id,
            pin_code: String::new(),
            manual_ip: saved.manual_ip,
            adb_tv_ip: saved.adb_tv_ip,
            adb_apk_path,
            adb_state: Arc::new(Mutex::new(AdbInstallState::default())),
            tray: None,
            settings_dirty_at: None,
            window_opening: false,
            pending_audio_apps: Arc::new(Mutex::new(None)),
        };
        if should_save_id {
            app_state.save_settings();
        }
        app_state.refresh_audio_apps();
        app_state
    }

    fn mark_settings_dirty(&mut self) {
        self.settings_dirty_at = Some(Instant::now());
        if let Ok(mut b) = self.bench_state.lock() {
            b.applied = false;
        }
    }

    fn flush_dirty_settings(&mut self, force: bool) {
        let should_flush = match self.settings_dirty_at {
            Some(at) => force || at.elapsed() >= Duration::from_millis(400),
            None => false,
        };
        if should_flush {
            self.settings_dirty_at = None;
            self.save_settings();
        }
    }

    fn save_settings(&self) {
        if let Ok(mut b) = self.bench_state.lock() {
            b.applied = false;
        }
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
            hdr10: self.hdr10,
            encrypt: self.encrypt,
            virtual_display: self.virtual_display,
            adaptive_bitrate: self.adaptive_bitrate,
            remember_screen: self.remember_screen,
            portal_restore_token: self.portal_restore_token.clone(),
            auto_reconnect: self.auto_reconnect,
            mute_pc_while_casting: self.mute_pc_while_casting,
            audio_app_filter: self.audio_app_filter.clone(),
            gamepad_enabled: self.gamepad_enabled,
            remote_input_enabled: self.remote_input_enabled,
            diag_log: self.diag_log,
            client_id: self.client_id.clone(),
            manual_ip: self.manual_ip.clone(),
            adb_tv_ip: self.adb_tv_ip.clone(),
            adb_apk_path: self.adb_apk_path.clone(),
            pair_tokens: crate::settings::load().pair_tokens,
        });
    }

    fn is_streaming(&self) -> bool {
        self.active_stream
            .as_ref()
            .map(|s| s.is_running())
            .unwrap_or(false)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_cast_to(
        &mut self,
        ip: String,
        port: u16,
        name: String,
        supports_av1: bool,
        supports_hdr10: bool,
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
            supports_av1,
            supports_hdr10,
            supports_h265,
            supports_h265_10bit,
            supports_opus,
        });
        let cfg = StreamConfig {
            target_ip: ip,
            target_port: port,
            target_name: name,
            target_supports_av1: supports_av1,
            target_supports_hdr10: supports_hdr10,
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
            hdr10: self.hdr10,
            encrypt: self.encrypt,
            virtual_display: self.virtual_display,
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
            remote_input_enabled: self.remote_input_enabled,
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

    fn start_cast_manual(&mut self) -> bool {
        let raw = self.manual_ip.trim();
        if self.is_streaming() || raw.is_empty() {
            return false;
        }
        let (ip, port) = if let Ok(sa) = raw.parse::<std::net::SocketAddr>() {
            (sa.ip().to_string(), sa.port())
        } else if let Ok(addr) = raw.parse::<std::net::IpAddr>() {
            (addr.to_string(), STREAM_PORT)
        } else {
            return false;
        };
        let devices = self.discovery.list_devices();
        if let Some(dev) = devices.iter().find(|d| d.ip == ip) {
            self.start_cast_to(
                dev.ip.clone(),
                dev.stream_port,
                dev.name.clone(),
                dev.supports_av1(),
                dev.supports_hdr10(),
                dev.supports_h265(),
                dev.supports_h265_10bit(),
                dev.supports_opus(),
            );
        } else {
            self.start_cast_to(
                ip.clone(),
                port,
                format!("TV ({})", ip),
                false,
                false,
                false,
                false,
                false,
            );
        }
        true
    }

    fn try_cast_by_query(&mut self, query: &str) -> bool {
        let q = query.trim();
        if q.is_empty() || self.is_streaming() {
            return false;
        }
        let devices = self.discovery.list_devices();
        let q_lower = q.to_lowercase();
        let matched = devices
            .iter()
            .find(|d| d.ip == q || d.name.eq_ignore_ascii_case(q))
            .or_else(|| {
                devices
                    .iter()
                    .find(|d| d.name.to_lowercase().contains(&q_lower))
            });
        if let Some(dev) = matched {
            self.start_cast_to(
                dev.ip.clone(),
                dev.stream_port,
                dev.name.clone(),
                dev.supports_av1(),
                dev.supports_hdr10(),
                dev.supports_h265(),
                dev.supports_h265_10bit(),
                dev.supports_opus(),
            );
            return true;
        }
        if let Ok(sa) = q.parse::<std::net::SocketAddr>() {
            let ip = sa.ip().to_string();
            self.start_cast_to(
                ip.clone(),
                sa.port(),
                format!("TV ({})", ip),
                false,
                false,
                false,
                false,
                false,
            );
            return true;
        }
        if let Ok(addr) = q.parse::<std::net::IpAddr>() {
            let ip = addr.to_string();
            self.start_cast_to(
                ip.clone(),
                STREAM_PORT,
                format!("TV ({})", ip),
                false,
                false,
                false,
                false,
                false,
            );
            return true;
        }
        false
    }

    fn apply_preset_game(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.mode = StreamMode::Game;
        self.resolution = ResolutionPreset::Fhd1080;
        self.fps = 60;
        self.bitrate_mbps = 18;
        self.transport = TransportChoice::Udp;
        self.codec = CodecChoice::Auto;
        self.color_10bit = false;
        self.hdr10 = false;
        self.adaptive_bitrate = true;
        self.save_settings();
    }

    fn apply_preset_cinema(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.mode = StreamMode::Smooth;
        self.resolution = ResolutionPreset::Uhd4k;
        self.fps = 60;
        self.bitrate_mbps = 25;
        self.transport = TransportChoice::Tcp;
        self.codec = CodecChoice::Auto;
        self.color_10bit = true;
        self.hdr10 = false;
        self.adaptive_bitrate = true;
        self.save_settings();
    }

    fn apply_preset_low_bw(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.mode = StreamMode::Smooth;
        self.resolution = ResolutionPreset::Hd720;
        self.fps = 60;
        self.bitrate_mbps = 6;
        self.transport = TransportChoice::Tcp;
        self.codec = CodecChoice::Auto;
        self.color_10bit = false;
        self.hdr10 = false;
        self.adaptive_bitrate = true;
        self.save_settings();
    }

    fn start_network_test_for(
        &mut self,
        ip: String,
        port: u16,
        name: String,
        caps: TargetCapabilities,
    ) {
        if self.is_streaming() {
            return;
        }
        let pin_opt = if self.pin_code.trim().is_empty() {
            None
        } else {
            Some(self.pin_code.trim().to_string())
        };
        start_lan_benchmark(
            ip,
            port,
            name,
            caps,
            self.client_id.clone(),
            pin_opt,
            self.bench_state.clone(),
        );
    }

    fn start_network_test_manual(&mut self) {
        if self.is_streaming() {
            return;
        }
        let ip = self.manual_ip.trim().to_string();
        if ip.is_empty() {
            return;
        }
        let devices = self.discovery.list_devices();
        if let Some(dev) = devices.into_iter().find(|d| d.ip == ip) {
            let caps = TargetCapabilities {
                width: dev.width,
                height: dev.height,
                supports_av1: dev.supports_av1(),
                supports_h265: dev.supports_h265(),
                supports_h265_10bit: dev.supports_h265_10bit(),
                supports_opus: dev.supports_opus(),
            };
            self.start_network_test_for(dev.ip, dev.stream_port, dev.name, caps);
        } else {
            self.start_network_test_for(
                ip.clone(),
                STREAM_PORT,
                format!("TV ({})", ip),
                TargetCapabilities::default(),
            );
        }
    }

    fn start_network_test_auto(&mut self) {
        if self.is_streaming() {
            return;
        }
        let devices = self.discovery.list_devices();
        if let Some(dev) = devices.into_iter().next() {
            let caps = TargetCapabilities {
                width: dev.width,
                height: dev.height,
                supports_av1: dev.supports_av1(),
                supports_h265: dev.supports_h265(),
                supports_h265_10bit: dev.supports_h265_10bit(),
                supports_opus: dev.supports_opus(),
            };
            self.start_network_test_for(dev.ip, dev.stream_port, dev.name, caps);
            return;
        }
        if !self.manual_ip.trim().is_empty() {
            self.start_network_test_manual();
            return;
        }
        let msg = strings(self.lang).network_test_no_target.to_string();
        if let Ok(mut s) = self.bench_state.lock() {
            if !s.running {
                s.result = None;
                s.applied = false;
                s.error = Some(msg);
            }
        }
    }

    fn apply_benchmark_recommendation(&mut self, rec: RecommendedSettings) {
        if self.is_streaming() {
            return;
        }
        self.resolution = rec.resolution;
        self.fps = rec.fps;
        self.bitrate_mbps = rec.bitrate_mbps;
        self.mode = rec.mode;
        self.transport = rec.transport;
        self.codec = rec.codec;
        self.audio_codec = rec.audio_codec;
        self.adaptive_bitrate = rec.adaptive_bitrate;
        self.color_10bit = rec.color_10bit;
        if !rec.color_10bit {
            self.hdr10 = false;
        }
        self.save_settings();
        if let Ok(mut s) = self.bench_state.lock() {
            s.applied = true;
        }
    }

    fn clear_benchmark_state(&mut self) {
        if let Ok(mut s) = self.bench_state.lock() {
            if !s.running {
                s.result = None;
                s.error = None;
                s.applied = false;
                s.target_label = None;
            }
        }
    }

    fn stop_cast(&mut self) {
        if let Some(ref s) = self.active_stream {
            s.stop();
        }
    }

    fn shutdown_and_cleanup(&mut self) {
        self.flush_dirty_settings(true);
        if let Some(ref s) = self.active_stream {
            s.stop_and_wait(Duration::from_secs(2));
        }
        if let Some(ref tray) = self.tray {
            tray.shutdown();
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
        if !self.color_10bit {
            self.hdr10 = false;
        }
        self.save_settings();
    }

    fn toggle_hdr10(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.hdr10 = !self.hdr10;
        if self.hdr10 {
            self.color_10bit = true;
        }
        self.save_settings();
    }

    fn toggle_encrypt(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.encrypt = !self.encrypt;
        self.save_settings();
    }

    fn toggle_virtual_display(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.virtual_display = !self.virtual_display;
        self.save_settings();
    }

    fn toggle_remote_input(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.remote_input_enabled = !self.remote_input_enabled;
        self.save_settings();
    }

    fn toggle_autostart(&mut self) {
        let next = !self.autostart_enabled;
        match set_autostart_enabled(next) {
            Ok(()) => self.autostart_enabled = next,
            Err(e) => log::warn!("Failed to update autostart setting ({}): {}", next, e),
        }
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
        let slot = self.pending_audio_apps.clone();
        std::thread::spawn(move || {
            let apps = list_audio_apps();
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(apps);
            }
        });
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
                supports_av1: d.supports_av1(),
                supports_hdr10: d.supports_hdr10(),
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
                supports_av1: false,
                supports_hdr10: false,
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
            hdr10: self.hdr10,
            encrypt: self.encrypt,
            virtual_display: self.virtual_display,
            adaptive_bitrate: self.adaptive_bitrate,
            audio_enabled: self.audio_enabled,
            remember_screen: self.remember_screen,
            mute_pc_while_casting: self.mute_pc_while_casting,
            auto_reconnect: self.auto_reconnect,
            gamepad_enabled: self.gamepad_enabled,
            remote_input_enabled: self.remote_input_enabled,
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
}

pub struct LocalCastView {
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    spinner_tick: usize,
    main_tab: MainTab,
    settings_tab: SettingsTab,
    manual_ip_input: Entity<InputState>,
    pin_input: Entity<InputState>,
    adb_ip_input: Entity<InputState>,
    adb_apk_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl LocalCastView {
    fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let (lang, manual_ip, pin_code, adb_tv_ip, adb_apk_path) = {
            let s = state.read(cx);
            (
                s.lang,
                s.manual_ip.clone(),
                s.pin_code.clone(),
                s.adb_tv_ip.clone(),
                s.adb_apk_path.clone(),
            )
        };
        let t = strings(lang);

        let manual_ip_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t.ip_placeholder)
                .default_value(manual_ip)
        });
        let pin_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t.pin_placeholder)
                .default_value(pin_code)
        });
        let adb_ip_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t.ip_placeholder)
                .default_value(adb_tv_ip)
        });
        let adb_apk_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("/usr/share/localcast/localcast-tv.apk")
                .default_value(adb_apk_path)
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe(&state, |_, _, cx| cx.notify()));
        subscriptions.push(cx.subscribe_in(
            &manual_ip_input,
            window,
            |this, input, event, _window, cx| match event {
                InputEvent::Change => {
                    let val = input.read(cx).value().to_string();
                    this.state.update(cx, |s, cx| {
                        if s.manual_ip != val {
                            s.manual_ip = val;
                            s.mark_settings_dirty();
                            cx.notify();
                        }
                    });
                }
                InputEvent::PressEnter { .. } => {
                    this.state.update(cx, |s, cx| {
                        if s.start_cast_manual() {
                            cx.notify();
                        }
                    });
                }
                _ => {}
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &pin_input,
            window,
            |this, input, event, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    this.state.update(cx, |s, cx| {
                        if s.pin_code != val {
                            s.pin_code = val;
                            cx.notify();
                        }
                    });
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &adb_ip_input,
            window,
            |this, input, event, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    this.state.update(cx, |s, cx| {
                        if s.adb_tv_ip != val {
                            s.adb_tv_ip = val;
                            s.mark_settings_dirty();
                            cx.notify();
                        }
                    });
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &adb_apk_input,
            window,
            |this, input, event, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    this.state.update(cx, |s, cx| {
                        if s.adb_apk_path != val {
                            s.adb_apk_path = val;
                            s.mark_settings_dirty();
                            cx.notify();
                        }
                    });
                }
            },
        ));

        // Periodic UI refresh timer while the window is open: only notifies during active
        // streaming/scanning/benchmarking or when the discovered TV list changes (idle uses cx.observe).
        cx.spawn(async move |this, cx| {
            let mut last_dev_sig: usize = usize::MAX;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(160))
                    .await;
                let ok = this
                    .update(cx, |view, cx| {
                        let s = view.state.read(cx);
                        let is_streaming = s.is_streaming();
                        let tv_scan = s.tv_scan_until.is_some_and(|u| Instant::now() < u);
                        let adb_busy = s
                            .adb_state
                            .lock()
                            .map(|a| a.scanning || a.in_progress)
                            .unwrap_or(false)
                            || s.adb_scan_until.is_some_and(|u| Instant::now() < u);
                        let bench_busy = s.bench_state.lock().map(|b| b.running).unwrap_or(false);
                        let devs = s.discovery.list_devices();
                        let dev_sig = devs.len().wrapping_mul(31)
                            ^ devs
                                .iter()
                                .map(|d| d.ip.len() + d.name.len())
                                .sum::<usize>();
                        let has_pending_audio = s
                            .pending_audio_apps
                            .lock()
                            .map(|g| g.is_some())
                            .unwrap_or(false);
                        if is_streaming
                            || tv_scan
                            || adb_busy
                            || bench_busy
                            || has_pending_audio
                            || dev_sig != last_dev_sig
                        {
                            last_dev_sig = dev_sig;
                            view.spinner_tick = view.spinner_tick.wrapping_add(1);
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        })
        .detach();

        Self {
            state,
            focus_handle,
            spinner_tick: 0,
            main_tab: MainTab::Cast,
            settings_tab: SettingsTab::Video,
            manual_ip_input,
            pin_input,
            adb_ip_input,
            adb_apk_input,
            _subscriptions: subscriptions,
        }
    }

    fn update_input_placeholders(&self, lang: Language, window: &mut Window, cx: &mut App) {
        let t = strings(lang);
        self.manual_ip_input
            .update(cx, |i, cx| i.set_placeholder(t.ip_placeholder, window, cx));
        self.pin_input
            .update(cx, |i, cx| i.set_placeholder(t.pin_placeholder, window, cx));
        self.adb_ip_input
            .update(cx, |i, cx| i.set_placeholder(t.ip_placeholder, window, cx));
    }

    fn spinner_frame(&self) -> &'static str {
        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[self.spinner_tick % FRAMES.len()]
    }

    fn pill_button(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        selected: bool,
        disabled: bool,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Button {
        let mut btn = Button::new(id)
            .small()
            .label(label)
            .disabled(disabled)
            .on_click(on_click);
        if selected {
            btn = btn.primary();
        } else {
            btn = btn.outline();
        }
        btn
    }

    fn toggle_tile(
        id: impl Into<ElementId>,
        label: &'static str,
        checked: bool,
        disabled: bool,
        on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> gpui_kit::Div {
        h_flex()
            .w_full()
            .min_w_0()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(BG_ELEVATED))
            .border_1()
            .border_color(rgb(if checked { ACCENT_TEAL } else { BORDER_SUBTLE }))
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if disabled { TEXT_DIM } else { TEXT_PRIMARY }))
                    .child(label),
            )
            .child(
                Switch::new(id)
                    .small()
                    .checked(checked)
                    .disabled(disabled)
                    .on_change(on_change),
            )
    }

    fn two_col_row(left: gpui_kit::Div, right: gpui_kit::Div, two_cols: bool) -> gpui_kit::Div {
        if two_cols {
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(div().flex_1().min_w_0().child(left))
                .child(div().flex_1().min_w_0().child(right))
        } else {
            v_flex().w_full().min_w_0().gap_2().child(left).child(right)
        }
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
            bench_snap,
            uinput_available,
            autostart_enabled,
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
            hdr10,
            encrypt,
            virtual_display,
            adaptive_bitrate,
            remember_screen,
            has_saved_screen,
            auto_reconnect,
            mute_pc_while_casting,
            audio_app_filter,
            available_audio_apps,
            gamepad_enabled,
            remote_input_enabled,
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
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let bench_snap = s
                .bench_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let tv_scanning = s.tv_scan_until.map(|u| Instant::now() < u).unwrap_or(false);
            let adb_scanning = adb_snap.scanning
                || s.adb_scan_until
                    .map(|u| Instant::now() < u)
                    .unwrap_or(false);
            let active_stream_snap = s
                .active_stream
                .as_ref()
                .map(|a| (a.snapshot(), a.is_running()));
            (
                s.lang,
                s.is_streaming(),
                tv_scanning,
                s.discovery.list_devices(),
                adb_snap,
                adb_scanning,
                bench_snap,
                s.uinput_available,
                s.autostart_enabled,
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
                s.hdr10,
                s.encrypt,
                s.virtual_display,
                s.adaptive_bitrate,
                s.remember_screen,
                s.portal_restore_token.is_some(),
                s.auto_reconnect,
                s.mute_pc_while_casting,
                s.audio_app_filter.clone(),
                s.available_audio_apps.clone(),
                s.gamepad_enabled,
                s.remote_input_enabled,
                s.diag_log,
                s.pin_code.clone(),
                s.manual_ip.clone(),
                s.adb_tv_ip.clone(),
                s.adb_apk_path.clone(),
                active_stream_snap,
            )
        };

        let t = strings(lang);
        let vw = window.viewport_size().width;
        let is_wide = vw >= px(820.0);
        let two_col_toggles = vw >= px(980.0);
        let spinner = self.spinner_frame();
        let active_main_tab = self.main_tab;
        let active_settings_tab = self.settings_tab;
        let lang_idx = match lang {
            Language::En => 0,
            Language::Tr => 1,
            Language::De => 2,
        };

        // Top Bar
        let top_bar = h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .px_5()
            .py_3()
            .bg(rgb(BG_CARD))
            .border_b_1()
            .border_color(rgb(BORDER_SUBTLE))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(div().size(px(10.0)).flex_shrink_0().rounded_full().bg(rgb(
                        if is_streaming {
                            0x22C55E
                        } else {
                            ACCENT_TEAL_LIGHT
                        },
                    )))
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT_PRIMARY))
                            .child("LocalCast"),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(rgb(BG_APP))
                            .text_xs()
                            .text_color(rgb(TEXT_DIM))
                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
            .child(
                div()
                    .p(px(3.0))
                    .rounded_md()
                    .bg(rgb(BG_APP))
                    .border_1()
                    .border_color(rgb(BORDER_SUBTLE))
                    .child(
                        TabBar::new("main-tabs")
                            .pill()
                            .small()
                            .selected_index(match active_main_tab {
                                MainTab::Cast => 0,
                                MainTab::AdbInstall => 1,
                            })
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.main_tab = if *ix == 1 {
                                    MainTab::AdbInstall
                                } else {
                                    MainTab::Cast
                                };
                                cx.notify();
                            }))
                            .child(Tab::new().label(t.tab_cast))
                            .child(Tab::new().label(t.tab_adb)),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .p(px(3.0))
                            .rounded_md()
                            .bg(rgb(BG_APP))
                            .border_1()
                            .border_color(rgb(BORDER_SUBTLE))
                            .child(
                                TabBar::new("lang-tabs")
                                    .pill()
                                    .xsmall()
                                    .selected_index(lang_idx)
                                    .on_click(cx.listener(|this, ix: &usize, window, cx| {
                                        let new_lang = match *ix {
                                            1 => Language::Tr,
                                            2 => Language::De,
                                            _ => Language::En,
                                        };
                                        this.state.update(cx, |s, cx| {
                                            s.lang = new_lang;
                                            s.save_settings();
                                            cx.notify();
                                        });
                                        apply_locale(new_lang);
                                        this.update_input_placeholders(new_lang, window, cx);
                                    }))
                                    .children(
                                        Language::all()
                                            .into_iter()
                                            .map(|l| Tab::new().label(l.code())),
                                    ),
                            ),
                    )
                    .child(
                        Button::new("scan-tvs")
                            .small()
                            .outline()
                            .loading(tv_scanning)
                            .label(if tv_scanning {
                                t.scanning_tvs
                            } else {
                                t.scan_tvs
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.trigger_tv_scan();
                                    cx.notify();
                                });
                            })),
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

            let mut info = v_flex().flex_1().min_w_0().gap_1().child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(TEXT_PRIMARY))
                    .child(stats.state.localize(lang)),
            );
            if running && stats.video_frames > 0 {
                let abr_suffix = if stats.abr_throttled {
                    format!(
                        " (ABR {:.1}M)",
                        stats.effective_bitrate_kbps as f64 / 1000.0
                    )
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
                info = info.child(div().text_xs().text_color(rgb(0xCBD5E1)).child(format!(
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
                )));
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
                if stats.active_gamepads > 1 {
                    fb_parts.push(format!("{}x Gamepad", stats.active_gamepads));
                } else if stats.gamepad_active {
                    fb_parts.push("Gamepad".to_string());
                }
                if stats.remote_input_active {
                    fb_parts.push("Mouse/KB".to_string());
                }
                if stats.encrypted {
                    fb_parts.push("ENC".to_string());
                }
                if !fb_parts.is_empty() {
                    info = info.child(
                        div()
                            .text_xs()
                            .text_color(rgb(ACCENT_TEAL_LIGHT))
                            .child(fb_parts.join("   •   ")),
                    );
                }
            }
            if let Some(ref path) = stats.diag_log_path {
                info = info.child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child(format!("Log: {}", path)),
                );
            }
            if let Some(ref warn) = stats.uinput_warning {
                info = info.child(
                    div()
                        .text_xs()
                        .text_color(rgb(0xFACC15))
                        .child(warn.clone()),
                );
            }
            if let Some(ref err) = stats.last_error {
                info = info.child(
                    div()
                        .text_xs()
                        .text_color(rgb(0xFCA5A5))
                        .child(err.localize(lang)),
                );
            }

            let action_btn = if running {
                Button::new("stop-cast")
                    .small()
                    .danger()
                    .label(t.stop_cast)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.stop_cast();
                            cx.notify();
                        });
                    }))
            } else {
                Button::new("dismiss-banner")
                    .small()
                    .outline()
                    .label(t.dismiss)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.active_stream = None;
                            cx.notify();
                        });
                    }))
            };

            h_flex()
                .items_center()
                .justify_between()
                .gap_3()
                .p_4()
                .rounded_lg()
                .bg(rgb(bg_col))
                .border_1()
                .border_color(rgb(border_col))
                .child(info)
                .child(action_btn)
        });

        // Discovered TVs
        let any_tv_needs_pin = devices.iter().any(|d| d.pin_required)
            || encrypt
            || !pin_code.trim().is_empty()
            || last_error_is_pin
            || bench_snap
                .error
                .as_deref()
                .is_some_and(|e| e.to_lowercase().contains("pin"));
        let local_ver = env!("CARGO_PKG_VERSION");
        let mut tv_list_container = v_flex().gap_2();
        if devices.is_empty() {
            tv_list_container = tv_list_container.child(
                v_flex()
                    .p_4()
                    .rounded_lg()
                    .bg(rgb(BG_CARD))
                    .border_1()
                    .border_color(rgb(BORDER_SUBTLE))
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
            for (idx, dev) in devices.into_iter().enumerate() {
                let ip = dev.ip.clone();
                let ip_bench = dev.ip.clone();
                let ip_upd = dev.ip.clone();
                let port = dev.stream_port;
                let name = dev.name.clone();
                let name_bench = dev.name.clone();
                let supports_av1 = dev.supports_av1();
                let supports_hdr10 = dev.supports_hdr10();
                let supports_h265 = dev.supports_h265();
                let supports_h265_10bit = dev.supports_h265_10bit();
                let supports_opus = dev.supports_opus();
                let dev_caps = TargetCapabilities {
                    width: dev.width,
                    height: dev.height,
                    supports_av1,
                    supports_h265,
                    supports_h265_10bit,
                    supports_opus,
                };
                let needs_update = dev.needs_update(local_ver);
                let mut caps = Vec::new();
                if supports_av1 {
                    caps.push("AV1");
                }
                if supports_hdr10 {
                    caps.push("HDR10");
                } else if supports_h265_10bit {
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
                let ver_badge = if dev.app_version.is_empty() {
                    String::new()
                } else {
                    format!("  •  v{}", dev.app_version)
                };

                let mut actions = h_flex().flex_wrap().items_center().gap_2();
                if needs_update {
                    actions = actions.child(
                        Button::new(("tv-upd", idx))
                            .small()
                            .warning()
                            .disabled(adb_snap.in_progress)
                            .label(t.update_tv)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let ip_upd = ip_upd.clone();
                                this.main_tab = MainTab::AdbInstall;
                                this.adb_ip_input.update(cx, |i, cx| {
                                    i.set_value(ip_upd.clone(), window, cx);
                                });
                                this.state.update(cx, |s, cx| {
                                    s.adb_tv_ip = ip_upd.clone();
                                    s.save_settings();
                                    if !s.adb_apk_path.trim().is_empty() {
                                        install_apk_over_adb(
                                            ip_upd,
                                            s.adb_apk_path.trim().to_string(),
                                            s.adb_state.clone(),
                                        );
                                    }
                                    cx.notify();
                                });
                            })),
                    );
                }
                actions = actions
                    .child(
                        Button::new(("tv-test", idx))
                            .small()
                            .outline()
                            .disabled(is_streaming || bench_snap.running)
                            .label(
                                if bench_snap.running
                                    && bench_snap.target_label.as_deref() == Some(dev.name.as_str())
                                {
                                    t.lan_testing
                                } else {
                                    t.lan_test
                                },
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let ip_b = ip_bench.clone();
                                let name_b = name_bench.clone();
                                this.state.update(cx, |s, cx| {
                                    s.start_network_test_for(ip_b, port, name_b, dev_caps);
                                    cx.notify();
                                });
                            })),
                    )
                    .child(
                        Button::new(("tv-cast", idx))
                            .small()
                            .primary()
                            .disabled(is_streaming)
                            .label(t.cast)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let ip = ip.clone();
                                let name = name.clone();
                                this.state.update(cx, |s, cx| {
                                    s.start_cast_to(
                                        ip,
                                        port,
                                        name,
                                        supports_av1,
                                        supports_hdr10,
                                        supports_h265,
                                        supports_h265_10bit,
                                        supports_opus,
                                    );
                                    cx.notify();
                                });
                            })),
                    );

                tv_list_container = tv_list_container.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p_4()
                        .rounded_lg()
                        .bg(rgb(BG_CARD))
                        .border_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .gap_3()
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .child(dev.name.clone()),
                                )
                                .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                                    "{}  •  {}:{}  •  {}x{}{}{}",
                                    dev.model,
                                    dev.ip,
                                    dev.stream_port,
                                    dev.width,
                                    dev.height,
                                    codec_badge,
                                    ver_badge
                                ))),
                        )
                        .child(actions),
                );
            }
        }

        // LAN Benchmark Card
        let bench_card =
            if bench_snap.running || bench_snap.result.is_some() || bench_snap.error.is_some() {
                let border_col = if bench_snap.error.is_some() {
                    0x991B1B
                } else if let Some(ref res) = bench_snap.result {
                    match res.quality {
                        NetworkQuality::Excellent => 0x10B981,
                        NetworkQuality::Good => ACCENT_TEAL,
                        NetworkQuality::Fair => 0xCA8A04,
                        NetworkQuality::Weak => 0xDC2626,
                    }
                } else {
                    ACCENT_TEAL
                };

                let mut card = v_flex()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .p_4()
                    .rounded_lg()
                    .bg(rgb(BG_CARD))
                    .border_1()
                    .border_color(rgb(border_col))
                    .gap_3();

                if bench_snap.running {
                    let phase_lbl = bench_snap
                        .phase
                        .map(|p| p.localize(lang))
                        .unwrap_or(t.lan_testing);
                    let target_hdr = bench_snap
                        .target_label
                        .clone()
                        .unwrap_or_else(|| t.lan_test.to_string());
                    card = card
                        .child(
                            div()
                                .w_full()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(format!("{} — {}", t.lan_test, target_hdr)),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_xs()
                                .text_color(rgb(ACCENT_TEAL_LIGHT))
                                .child(format!("{} {}", spinner, phase_lbl)),
                        );
                } else if let Some(ref res) = bench_snap.result {
                    let rec = res.recommendation;
                    let applied = bench_snap.applied;
                    let retest_ip = res.target_ip.clone();
                    let retest_port = res.target_port;
                    let retest_name = res.target_name.clone();
                    let retest_caps = res.target_caps;
                    let (q_bg, q_border, q_text) = match res.quality {
                        NetworkQuality::Excellent => (0x064E3B, 0x10B981, 0x6EE7B7),
                        NetworkQuality::Good => (0x0E2F2C, ACCENT_TEAL, ACCENT_TEAL_LIGHT),
                        NetworkQuality::Fair => (0x422006, 0xCA8A04, 0xFDE047),
                        NetworkQuality::Weak => (0x331618, 0x991B1B, 0xFCA5A5),
                    };
                    let tr_lbl = match rec.transport {
                        TransportChoice::Udp => "UDP+FEC",
                        TransportChoice::Tcp => "TCP",
                    };
                    let mode_lbl = match rec.mode {
                        StreamMode::Game => t.mode_game,
                        StreamMode::Smooth => t.mode_smooth,
                    };
                    let codec_lbl = match rec.codec {
                        CodecChoice::Auto => t.codec_auto,
                        CodecChoice::Av1 => "AV1",
                        CodecChoice::H265 => "H.265",
                        CodecChoice::H264 => "H.264",
                    };
                    let audio_lbl = match rec.audio_codec {
                        AudioCodecChoice::Auto => t.codec_auto,
                        AudioCodecChoice::Opus => "Opus",
                        AudioCodecChoice::Pcm => "PCM",
                    };
                    let mut rec_chips: Vec<String> = vec![
                        format!("{} @ {} FPS", rec.resolution.short_label(), rec.fps),
                        format!("{} Mbps", rec.bitrate_mbps),
                        tr_lbl.to_string(),
                        mode_lbl.to_string(),
                        format!("{}: {}", t.codec, codec_lbl),
                        format!("{}: {}", t.tab_audio, audio_lbl),
                    ];
                    if rec.adaptive_bitrate {
                        rec_chips.push("ABR".to_string());
                    }
                    if rec.color_10bit {
                        rec_chips.push("10-bit".to_string());
                    }

                    let mut apply_btn = Button::new("bench-apply")
                        .small()
                        .disabled(is_streaming)
                        .label(if applied {
                            t.recommendation_applied
                        } else {
                            t.apply_recommendation
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.apply_benchmark_recommendation(rec);
                                cx.notify();
                            });
                        }));
                    apply_btn = if applied {
                        apply_btn.success()
                    } else {
                        apply_btn.primary()
                    };

                    card = card
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(rgb(q_bg))
                                        .border_1()
                                        .border_color(rgb(q_border))
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(q_text))
                                        .child(res.quality.localize(lang)),
                                )
                                .child(
                                    Button::new("bench-dismiss")
                                        .xsmall()
                                        .outline()
                                        .label(t.dismiss)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.clear_benchmark_state();
                                                cx.notify();
                                            });
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(format!("{}  •  {}", res.target_name, res.target_ip)),
                        )
                        .child(
                            h_flex().w_full().flex_wrap().gap_2().children(
                                [
                                    (
                                        t.metric_bandwidth,
                                        format!("{:.0} Mbps", res.throughput_mbps),
                                    ),
                                    (
                                        t.metric_latency,
                                        format!("{:.1} / {:.1} ms", res.rtt_ms, res.rtt_p95_ms),
                                    ),
                                    (t.metric_jitter, format!("{:.1} ms", res.jitter_ms)),
                                ]
                                .into_iter()
                                .map(|(lbl, val)| {
                                    v_flex()
                                        .flex_1()
                                        .min_w(px(95.0))
                                        .p_2()
                                        .rounded_md()
                                        .bg(rgb(BG_ELEVATED))
                                        .border_1()
                                        .border_color(rgb(BORDER_SUBTLE))
                                        .gap_1()
                                        .child(div().text_xs().text_color(rgb(TEXT_DIM)).child(lbl))
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(TEXT_PRIMARY))
                                                .child(val),
                                        )
                                }),
                            ),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_xs()
                                .text_color(rgb(TEXT_MUTED))
                                .child(res.reason.localize(lang)),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(BG_APP))
                                .border_1()
                                .border_color(rgb(BORDER_SUBTLE))
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(ACCENT_TEAL_LIGHT))
                                        .child(t.recommended_settings),
                                )
                                .child(h_flex().w_full().flex_wrap().gap_1().children(
                                    rec_chips.into_iter().map(|chip| {
                                        div()
                                            .flex_shrink_0()
                                            .px_2()
                                            .py_1()
                                            .rounded_sm()
                                            .bg(rgb(BG_ELEVATED))
                                            .border_1()
                                            .border_color(rgb(BORDER_SUBTLE))
                                            .text_xs()
                                            .text_color(rgb(TEXT_PRIMARY))
                                            .child(chip)
                                    }),
                                )),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(apply_btn)
                                .child(
                                    Button::new("bench-retest")
                                        .small()
                                        .outline()
                                        .disabled(is_streaming)
                                        .label(t.retest)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let ip = retest_ip.clone();
                                            let name = retest_name.clone();
                                            this.state.update(cx, |s, cx| {
                                                s.start_network_test_for(
                                                    ip,
                                                    retest_port,
                                                    name,
                                                    retest_caps,
                                                );
                                                cx.notify();
                                            });
                                        })),
                                ),
                        );
                } else if let Some(ref err) = bench_snap.error {
                    card = card
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(0xFCA5A5))
                                        .child(t.lan_test),
                                )
                                .child(
                                    Button::new("bench-err-dismiss")
                                        .xsmall()
                                        .outline()
                                        .label(t.dismiss)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.clear_benchmark_state();
                                                cx.notify();
                                            });
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_xs()
                                .text_color(rgb(0xFCA5A5))
                                .child(err.clone()),
                        );
                }
                Some(card)
            } else {
                None
            };

        // Manual IP Card
        let manual_valid = {
            let trimmed = manual_ip.trim();
            !trimmed.is_empty()
                && (trimmed.parse::<std::net::IpAddr>().is_ok()
                    || trimmed.parse::<std::net::SocketAddr>().is_ok())
        };
        let can_manual_cast = !is_streaming && manual_valid;
        let can_manual_test = !is_streaming && !bench_snap.running && manual_valid;
        let manual_card = v_flex()
            .w_full()
            .min_w_0()
            .p_4()
            .rounded_lg()
            .bg(rgb(BG_CARD))
            .border_1()
            .border_color(rgb(BORDER_SUBTLE))
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(TEXT_PRIMARY))
                    .child(t.manual_connect),
            )
            .child(Input::new(&self.manual_ip_input).small())
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("manual-test")
                            .small()
                            .outline()
                            .disabled(!can_manual_test)
                            .label(if bench_snap.running {
                                t.lan_testing
                            } else {
                                t.lan_test
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.start_network_test_manual();
                                    cx.notify();
                                });
                            })),
                    )
                    .child(
                        Button::new("manual-cast")
                            .small()
                            .primary()
                            .disabled(!can_manual_cast)
                            .label(t.connect_and_cast)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    if s.start_cast_manual() {
                                        cx.notify();
                                    }
                                });
                            })),
                    ),
            );

        // Optional PIN Card
        let pin_card = any_tv_needs_pin.then(|| {
            v_flex()
                .w_full()
                .min_w_0()
                .p_4()
                .rounded_lg()
                .bg(rgb(BG_CARD))
                .border_1()
                .border_color(rgb(0xCA8A04))
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFACC15))
                        .child(t.pin_label),
                )
                .child(Input::new(&self.pin_input).small())
        });

        // Quick Presets Card
        let make_preset =
            |title: &'static str,
             sub: &'static str,
             on_press: Box<dyn Fn(&mut AppState) + 'static>| {
                v_flex()
                    .flex_1()
                    .min_w(px(120.0))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(BG_ELEVATED))
                    .border_1()
                    .border_color(rgb(BORDER_SUBTLE))
                    .gap_1()
                    .when(!is_streaming, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.border_color(rgb(ACCENT_TEAL)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        on_press(s);
                                        cx.notify();
                                    });
                                }),
                            )
                    })
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(if is_streaming {
                                TEXT_DIM
                            } else {
                                ACCENT_TEAL_LIGHT
                            }))
                            .child(title),
                    )
                    .child(div().text_xs().text_color(rgb(TEXT_DIM)).child(sub))
            };

        let presets_card = v_flex()
            .w_full()
            .min_w_0()
            .p_4()
            .rounded_lg()
            .bg(rgb(BG_CARD))
            .border_1()
            .border_color(rgb(BORDER_SUBTLE))
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT_PRIMARY))
                            .child(t.presets_label),
                    )
                    .child(
                        Button::new("auto-lan-test")
                            .xsmall()
                            .outline()
                            .disabled(is_streaming || bench_snap.running)
                            .loading(bench_snap.running)
                            .label(if bench_snap.running {
                                t.lan_testing
                            } else {
                                t.lan_test
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.start_network_test_auto();
                                    cx.notify();
                                });
                            })),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(make_preset(
                        t.preset_game,
                        "1080p60 • 18M • UDP",
                        Box::new(|s| s.apply_preset_game()),
                    ))
                    .child(make_preset(
                        t.preset_cinema,
                        "4K60 • 10b • 25M",
                        Box::new(|s| s.apply_preset_cinema()),
                    ))
                    .child(make_preset(
                        t.preset_low_bw,
                        "720p60 • 6M • ABR",
                        Box::new(|s| s.apply_preset_low_bw()),
                    )),
            );

        let left_col = v_flex()
            .w_full()
            .min_w_0()
            .when(is_wide, |el| el.w(px(400.0)).flex_shrink_0())
            .gap_3()
            .child(
                h_flex()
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
            .when_some(bench_card, |el, card| el.child(card))
            .when_some(pin_card, |el, card| el.child(card))
            .child(manual_card)
            .child(presets_card);

        // Stream Settings Card (Video | Audio | Input & System)
        let settings_tab_content: gpui_kit::Div = match active_settings_tab {
            SettingsTab::Video => v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_4()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(210.0))
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child(t.stream_mode),
                                )
                                .child(
                                    h_flex().flex_wrap().gap_1().children(
                                        [
                                            ("mode-game", StreamMode::Game, t.mode_game),
                                            ("mode-smooth", StreamMode::Smooth, t.mode_smooth),
                                        ]
                                        .into_iter()
                                        .map(
                                            |(id, m, lbl)| {
                                                Self::pill_button(
                                                    id,
                                                    lbl,
                                                    mode == m,
                                                    is_streaming,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.state.update(cx, |s, cx| {
                                                            s.set_mode(m);
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                            },
                                        ),
                                    ),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(180.0))
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child(t.transport),
                                )
                                .child(
                                    h_flex().flex_wrap().gap_1().children(
                                        [
                                            ("tr-udp", TransportChoice::Udp, t.transport_udp),
                                            ("tr-tcp", TransportChoice::Tcp, t.transport_tcp),
                                        ]
                                        .into_iter()
                                        .map(
                                            |(id, tr, lbl)| {
                                                Self::pill_button(
                                                    id,
                                                    lbl,
                                                    transport == tr,
                                                    is_streaming,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.state.update(cx, |s, cx| {
                                                            s.set_transport(tr);
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                            },
                                        ),
                                    ),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_4()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(230.0))
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child(t.resolution),
                                )
                                .child(
                                    h_flex().flex_wrap().gap_1().children(
                                        [
                                            ("res-native", ResolutionPreset::Native),
                                            ("res-720", ResolutionPreset::Hd720),
                                            ("res-1080", ResolutionPreset::Fhd1080),
                                            ("res-1440", ResolutionPreset::Qhd1440),
                                            ("res-4k", ResolutionPreset::Uhd4k),
                                        ]
                                        .into_iter()
                                        .map(
                                            |(id, preset)| {
                                                Self::pill_button(
                                                    id,
                                                    preset.short_label(),
                                                    resolution == preset,
                                                    is_streaming,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.state.update(cx, |s, cx| {
                                                            s.set_resolution(preset);
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                            },
                                        ),
                                    ),
                                ),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child(t.framerate),
                                )
                                .child(
                                    h_flex().gap_1().children(
                                        [
                                            ("fps-30", 30u32, "30"),
                                            ("fps-60", 60, "60"),
                                            ("fps-120", 120, "120"),
                                        ]
                                        .into_iter()
                                        .map(
                                            |(id, fps_val, lbl)| {
                                                Self::pill_button(
                                                    id,
                                                    lbl,
                                                    fps == fps_val,
                                                    is_streaming,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.state.update(cx, |s, cx| {
                                                            s.set_fps(fps_val);
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                            },
                                        ),
                                    ),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_4()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(210.0))
                                .gap_1()
                                .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.bitrate))
                                .child(
                                    h_flex().flex_wrap().gap_1().children(
                                        [
                                            ("br-6", 6u32, "6M"),
                                            ("br-12", 12, "12M"),
                                            ("br-18", 18, "18M"),
                                            ("br-25", 25, "25M"),
                                            ("br-40", 40, "40M"),
                                        ]
                                        .into_iter()
                                        .map(
                                            |(id, mbps, lbl)| {
                                                Self::pill_button(
                                                    id,
                                                    lbl,
                                                    bitrate_mbps == mbps,
                                                    false,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.state.update(cx, |s, cx| {
                                                            s.set_bitrate_mbps(mbps);
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                            },
                                        ),
                                    ),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(200.0))
                                .gap_1()
                                .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.codec))
                                .child(
                                    h_flex().flex_wrap().gap_1().children(
                                        [
                                            ("c-auto", CodecChoice::Auto, t.codec_auto),
                                            ("c-av1", CodecChoice::Av1, "AV1"),
                                            ("c-h265", CodecChoice::H265, "H.265"),
                                            ("c-h264", CodecChoice::H264, "H.264"),
                                        ]
                                        .into_iter()
                                        .map(
                                            |(id, c, lbl)| {
                                                Self::pill_button(
                                                    id,
                                                    lbl,
                                                    codec == c,
                                                    is_streaming,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.state.update(cx, |s, cx| {
                                                            s.set_codec(c);
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                            },
                                        ),
                                    ),
                                ),
                        ),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.encoder))
                        .child(
                            h_flex().flex_wrap().gap_1().children(
                                [
                                    ("e-auto", EncoderChoice::Auto, t.enc_auto),
                                    ("e-nvenc", EncoderChoice::Nvenc, t.enc_nvenc),
                                    ("e-vaapi", EncoderChoice::Vaapi, t.enc_vaapi),
                                    ("e-x264", EncoderChoice::X264, t.enc_x264),
                                ]
                                .into_iter()
                                .map(|(id, enc, lbl)| {
                                    Self::pill_button(
                                        id,
                                        lbl,
                                        encoder == enc,
                                        is_streaming,
                                        cx.listener(move |this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.set_encoder(enc);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                }),
                            ),
                        ),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .pt_1()
                        .child(Self::two_col_row(
                            Self::toggle_tile(
                                "sw-abr",
                                t.adaptive_bitrate,
                                adaptive_bitrate,
                                false,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.toggle_adaptive_bitrate();
                                        cx.notify();
                                    });
                                }),
                            ),
                            Self::toggle_tile(
                                "sw-10bit",
                                t.color_10bit,
                                color_10bit,
                                is_streaming,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.toggle_color_10bit();
                                        cx.notify();
                                    });
                                }),
                            ),
                            two_col_toggles,
                        ))
                        .child(Self::two_col_row(
                            Self::toggle_tile(
                                "sw-hdr10",
                                t.hdr10,
                                hdr10,
                                is_streaming,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.toggle_hdr10();
                                        cx.notify();
                                    });
                                }),
                            ),
                            Self::toggle_tile(
                                "sw-vdisp",
                                t.virtual_display,
                                virtual_display,
                                is_streaming,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.toggle_virtual_display();
                                        cx.notify();
                                    });
                                }),
                            ),
                            two_col_toggles,
                        )),
                ),

            SettingsTab::Audio => v_flex()
                .gap_3()
                .child(Self::two_col_row(
                    Self::toggle_tile(
                        "sw-audio",
                        t.system_audio,
                        audio_enabled,
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.toggle_audio();
                                cx.notify();
                            });
                        }),
                    ),
                    Self::toggle_tile(
                        "sw-mute-pc",
                        t.mute_pc_audio,
                        mute_pc_while_casting,
                        is_streaming,
                        cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.toggle_mute_pc_speakers();
                                cx.notify();
                            });
                        }),
                    ),
                    two_col_toggles,
                ))
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_MUTED))
                                .child(t.audio_codec),
                        )
                        .child(
                            h_flex().flex_wrap().gap_1().children(
                                [
                                    ("ac-auto", AudioCodecChoice::Auto, t.codec_auto),
                                    ("ac-opus", AudioCodecChoice::Opus, "Opus"),
                                    ("ac-pcm", AudioCodecChoice::Pcm, "PCM"),
                                ]
                                .into_iter()
                                .map(|(id, ac, lbl)| {
                                    Self::pill_button(
                                        id,
                                        lbl,
                                        audio_codec == ac,
                                        is_streaming,
                                        cx.listener(move |this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.set_audio_codec(ac);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                }),
                            ),
                        ),
                )
                .child(
                    v_flex()
                        .p_3()
                        .rounded_md()
                        .bg(rgb(BG_ELEVATED))
                        .border_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .gap_2()
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .child(t.audio_source),
                                )
                                .child(
                                    Button::new("audio-refresh")
                                        .xsmall()
                                        .ghost()
                                        .label(t.audio_refresh)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.refresh_audio_apps();
                                                cx.notify();
                                            });
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_1()
                                .child(Self::pill_button(
                                    "audio-all",
                                    t.audio_all_system,
                                    audio_app_filter.is_empty(),
                                    is_streaming,
                                    cx.listener(|this, _, _, cx| {
                                        this.state.update(cx, |s, cx| {
                                            s.set_audio_app_filter(String::new());
                                            cx.notify();
                                        });
                                    }),
                                ))
                                .children(
                                    available_audio_apps.into_iter().take(10).enumerate().map(
                                        |(i, app_name)| {
                                            let selected =
                                                audio_app_filter.eq_ignore_ascii_case(&app_name);
                                            let app_click = app_name.clone();
                                            Self::pill_button(
                                                ("audio-app", i),
                                                app_name,
                                                selected,
                                                is_streaming,
                                                cx.listener(move |this, _, _, cx| {
                                                    let app_click = app_click.clone();
                                                    this.state.update(cx, |s, cx| {
                                                        s.set_audio_app_filter(app_click);
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                        },
                                    ),
                                ),
                        ),
                ),

            SettingsTab::System => v_flex()
                .gap_2()
                .child(Self::two_col_row(
                    Self::toggle_tile(
                        "sw-gamepad",
                        t.gamepad_forward,
                        gamepad_enabled,
                        is_streaming,
                        cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.toggle_gamepad();
                                cx.notify();
                            });
                        }),
                    ),
                    Self::toggle_tile(
                        "sw-remote",
                        t.remote_input,
                        remote_input_enabled,
                        is_streaming,
                        cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.toggle_remote_input();
                                cx.notify();
                            });
                        }),
                    ),
                    two_col_toggles,
                ))
                .child(Self::two_col_row(
                    Self::toggle_tile(
                        "sw-encrypt",
                        t.encrypt_stream,
                        encrypt,
                        is_streaming,
                        cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.toggle_encrypt();
                                cx.notify();
                            });
                        }),
                    ),
                    Self::toggle_tile(
                        "sw-reconn",
                        t.auto_reconnect,
                        auto_reconnect,
                        is_streaming,
                        cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.toggle_auto_reconnect();
                                cx.notify();
                            });
                        }),
                    ),
                    two_col_toggles,
                ))
                .child(Self::two_col_row(
                    Self::toggle_tile(
                        "sw-autostart",
                        t.autostart,
                        autostart_enabled,
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.toggle_autostart();
                                cx.notify();
                            });
                        }),
                    ),
                    Self::toggle_tile(
                        "sw-diag",
                        t.diag_log,
                        diag_log,
                        is_streaming,
                        cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.toggle_diag_log();
                                cx.notify();
                            });
                        }),
                    ),
                    two_col_toggles,
                ))
                .child(
                    h_flex()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(BG_ELEVATED))
                        .border_1()
                        .border_color(rgb(if remember_screen {
                            ACCENT_TEAL
                        } else {
                            BORDER_SUBTLE
                        }))
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(if is_streaming { TEXT_DIM } else { TEXT_PRIMARY }))
                                .child(t.remember_screen),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .when(has_saved_screen && !is_streaming, |el| {
                                    el.child(
                                        Button::new("reset-screen")
                                            .xsmall()
                                            .outline()
                                            .label(t.reset_screen)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.state.update(cx, |s, cx| {
                                                    s.reset_saved_screen();
                                                    cx.notify();
                                                });
                                            })),
                                    )
                                })
                                .child(
                                    Switch::new("sw-remember")
                                        .small()
                                        .checked(remember_screen)
                                        .disabled(is_streaming)
                                        .on_change(cx.listener(|this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.toggle_remember_screen();
                                                cx.notify();
                                            });
                                        })),
                                ),
                        ),
                )
                .when(
                    (gamepad_enabled || remote_input_enabled) && !uinput_available,
                    |el| {
                        el.child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(0x422006))
                                .border_1()
                                .border_color(rgb(0xCA8A04))
                                .text_xs()
                                .text_color(rgb(0xFDE047))
                                .child(t.uinput_missing_hint),
                        )
                    },
                ),
        };

        let codec_summary = match codec {
            CodecChoice::Auto => "Auto",
            CodecChoice::Av1 => "AV1",
            CodecChoice::H265 => "H.265",
            CodecChoice::H264 => "H.264",
        };
        let tr_summary = match transport {
            TransportChoice::Udp => "UDP+FEC",
            TransportChoice::Tcp => "TCP",
        };
        let audio_summary = if !audio_enabled {
            t.audio_off
        } else if !audio_app_filter.is_empty() {
            audio_app_filter.as_str()
        } else {
            match audio_codec {
                AudioCodecChoice::Auto => "Opus/Auto",
                AudioCodecChoice::Opus => "Opus",
                AudioCodecChoice::Pcm => "PCM",
            }
        };
        let mut extra_tags: Vec<&str> = Vec::new();
        if hdr10 {
            extra_tags.push("HDR10");
        } else if color_10bit {
            extra_tags.push("10-bit");
        }
        if encrypt {
            extra_tags.push("ENC");
        }
        if virtual_display {
            extra_tags.push("Virtual");
        }
        if gamepad_enabled {
            extra_tags.push("Gamepad");
        }
        let extra_str = if extra_tags.is_empty() {
            String::new()
        } else {
            format!("  •  {}", extra_tags.join(" • "))
        };
        let summary_line = format!(
            "{} @ {} FPS  •  {} Mbps  •  {}  •  {}  •  {}: {}{}",
            resolution.short_label(),
            fps,
            bitrate_mbps,
            codec_summary,
            tr_summary,
            t.tab_audio,
            audio_summary,
            extra_str
        );

        let settings_card = v_flex()
            .w_full()
            .min_w_0()
            .p_4()
            .rounded_lg()
            .bg(rgb(BG_CARD))
            .border_1()
            .border_color(rgb(BORDER_SUBTLE))
            .gap_3()
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT_PRIMARY))
                            .child(t.stream_settings),
                    )
                    .child(
                        div()
                            .p(px(3.0))
                            .rounded_md()
                            .bg(rgb(BG_APP))
                            .border_1()
                            .border_color(rgb(BORDER_SUBTLE))
                            .child(
                                TabBar::new("settings-tabs")
                                    .pill()
                                    .small()
                                    .selected_index(match active_settings_tab {
                                        SettingsTab::Video => 0,
                                        SettingsTab::Audio => 1,
                                        SettingsTab::System => 2,
                                    })
                                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                        this.settings_tab = match *ix {
                                            1 => SettingsTab::Audio,
                                            2 => SettingsTab::System,
                                            _ => SettingsTab::Video,
                                        };
                                        cx.notify();
                                    }))
                                    .child(Tab::new().label(t.tab_video))
                                    .child(Tab::new().label(t.tab_audio))
                                    .child(Tab::new().label(t.tab_system)),
                            ),
                    ),
            )
            .child(settings_tab_content)
            .child(
                div()
                    .pt_2()
                    .border_t_1()
                    .border_color(rgb(BORDER_SUBTLE))
                    .text_xs()
                    .text_color(rgb(TEXT_DIM))
                    .child(summary_line),
            );

        // ADB TV Installer Card
        let mut adb_devices_el = v_flex().gap_1();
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
            for (i, dev) in adb_snap.discovered.iter().enumerate() {
                let ip_click = dev.ip.clone();
                let is_selected = adb_tv_ip.trim() == dev.ip;
                adb_devices_el = adb_devices_el.child(
                    h_flex()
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
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(format!("{}  ({}:{})", dev.label, dev.ip, dev.port)),
                        )
                        .child(
                            Button::new(("adb-sel", i))
                                .xsmall()
                                .primary()
                                .label(t.adb_select)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let ip_click = ip_click.clone();
                                    this.adb_ip_input.update(cx, |inp, cx| {
                                        inp.set_value(ip_click.clone(), window, cx);
                                    });
                                    this.state.update(cx, |s, cx| {
                                        s.adb_tv_ip = ip_click;
                                        s.save_settings();
                                        cx.notify();
                                    });
                                })),
                        ),
                );
            }
        }

        let can_adb_install = !adb_snap.in_progress
            && !adb_tv_ip.trim().is_empty()
            && !adb_apk_path.trim().is_empty();

        let adb_card = v_flex()
            .p_4()
            .rounded_lg()
            .bg(rgb(BG_CARD))
            .border_1()
            .border_color(rgb(BORDER_SUBTLE))
            .gap_3()
            .child(
                h_flex()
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
                        Button::new("adb-scan")
                            .small()
                            .outline()
                            .loading(adb_scanning)
                            .label(if adb_scanning {
                                t.scanning_tvs
                            } else {
                                t.adb_scan_btn
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.adb_scan_until =
                                        Some(Instant::now() + Duration::from_millis(900));
                                    scan_adb_tvs(s.adb_state.clone());
                                    cx.notify();
                                });
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child(t.adb_hint),
            )
            .child(adb_devices_el)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.adb_tv_ip),
                    )
                    .child(Input::new(&self.adb_ip_input).small()),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(t.adb_apk_path),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.adb_apk_input).small()),
                            )
                            .child(
                                Button::new("adb-browse")
                                    .small()
                                    .outline()
                                    .label(t.adb_browse)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let state = this.state.clone();
                                        let adb_apk_input = this.adb_apk_input.clone();
                                        let receiver = cx.prompt_for_paths(PathPromptOptions {
                                            files: true,
                                            directories: false,
                                            multiple: false,
                                            prompt: Some("LocalCast TV APK".into()),
                                        });
                                        cx.spawn_in(window, async move |_this, cx| {
                                            if let Ok(Ok(Some(paths))) = receiver.await {
                                                if let Some(path) = paths.into_iter().next() {
                                                    let path_str =
                                                        path.to_string_lossy().to_string();
                                                    let _ = cx.update(|window, cx| {
                                                        adb_apk_input.update(cx, |inp, cx| {
                                                            inp.set_value(
                                                                path_str.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                        state.update(cx, |s, cx| {
                                                            s.adb_apk_path = path_str;
                                                            s.save_settings();
                                                            cx.notify();
                                                        });
                                                    });
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                            ),
                    ),
            )
            .child(
                Button::new("adb-install")
                    .w_full()
                    .small()
                    .primary()
                    .disabled(!can_adb_install)
                    .loading(adb_snap.in_progress)
                    .label(if adb_snap.in_progress {
                        t.adb_installing
                    } else {
                        t.adb_install_btn
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            install_apk_over_adb(
                                s.adb_tv_ip.trim().to_string(),
                                s.adb_apk_path.trim().to_string(),
                                s.adb_state.clone(),
                            );
                            cx.notify();
                        });
                    })),
            )
            .when_some(adb_snap.status.as_ref(), |el, status| {
                el.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(if adb_snap.is_error {
                            0x331618
                        } else {
                            0x0E2F2C
                        }))
                        .text_xs()
                        .text_color(rgb(if adb_snap.is_error {
                            0xFCA5A5
                        } else {
                            0x5EEAD4
                        }))
                        .child(status.localize(lang)),
                )
            });

        let right_col = v_flex()
            .w_full()
            .min_w_0()
            .when(is_wide, |el| el.flex_1())
            .gap_3()
            .child(settings_card);

        let main_body = match active_main_tab {
            MainTab::Cast => {
                if is_wide {
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .gap_4()
                        .child(left_col)
                        .child(right_col)
                } else {
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_4()
                        .child(left_col)
                        .child(right_col)
                }
            }
            MainTab::AdbInstall => h_flex()
                .w_full()
                .justify_center()
                .child(div().w_full().max_w(px(680.0)).child(adb_card)),
        };

        v_flex()
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .bg(rgb(BG_APP))
            .text_color(rgb(TEXT_PRIMARY))
            .child(top_bar)
            .child(
                v_flex()
                    .id("main_scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .p_4()
                    .gap_3()
                    .when_some(status_banner, |el, banner| el.child(banner))
                    .child(main_body),
            )
    }
}

fn apply_locale(lang: Language) {
    let code = match lang {
        Language::En => "en",
        Language::Tr => "tr",
        Language::De => "de",
    };
    gpui_kit::component::set_locale(code);
}

fn configure_theme(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        theme.colors.background = rgb(BG_APP).into();
        theme.colors.foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.secondary = rgb(BG_ELEVATED).into();
        theme.colors.secondary_hover = rgb(0x243044).into();
        theme.colors.secondary_foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.primary = rgb(ACCENT_TEAL).into();
        theme.colors.primary_hover = rgb(ACCENT_TEAL_LIGHT).into();
        theme.colors.primary_active = rgb(0x0D9488).into();
        theme.colors.primary_foreground = rgb(0x041210).into();
        theme.colors.button = rgb(BG_ELEVATED).into();
        theme.colors.button_hover = rgb(0x243044).into();
        theme.colors.button_active = rgb(0x1E293B).into();
        theme.colors.button_foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.button_primary = rgb(ACCENT_TEAL).into();
        theme.colors.button_primary_hover = rgb(ACCENT_TEAL_LIGHT).into();
        theme.colors.button_primary_active = rgb(0x0D9488).into();
        theme.colors.button_primary_foreground = rgb(0x041210).into();
        theme.colors.button_secondary = rgb(BG_ELEVATED).into();
        theme.colors.button_secondary_hover = rgb(0x243044).into();
        theme.colors.button_secondary_foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.border = rgb(BORDER_SUBTLE).into();
        theme.colors.input = rgb(BORDER_SUBTLE).into();
        theme.colors.ring = rgb(BORDER_FOCUS).into();
        theme.colors.muted = rgb(BG_ELEVATED).into();
        theme.colors.muted_foreground = rgb(TEXT_MUTED).into();
        theme.colors.tab_bar = rgb(BG_APP).into();
        theme.colors.tab = rgb(BG_APP).into();
        theme.colors.tab_active = rgb(ACCENT_TEAL).into();
        theme.colors.tab_active_foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.tab_foreground = rgb(TEXT_MUTED).into();
    });
}

fn open_main_window(state: Entity<AppState>, cx: &mut App) {
    if state.read(cx).window_opening {
        return;
    }
    state.update(cx, |s, _| s.window_opening = true);
    let bounds = Bounds::centered(None, size(px(1060.0), px(640.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(520.0), px(500.0))),
        titlebar: Some(TitlebarOptions {
            title: Some("LocalCast".into()),
            ..Default::default()
        }),
        app_id: Some("localcast".into()),
        ..Default::default()
    };
    let opening = gpui_kit::open_window(options, cx, {
        let state = state.clone();
        move |window, cx| {
            cx.new(|cx| {
                let view = LocalCastView::new(state.clone(), window, cx);
                view.focus_handle.focus(window, cx);
                view
            })
        }
    });

    cx.spawn(async move |cx| {
        let res = opening.await;
        cx.update(|cx| {
            state.update(cx, |s, _| s.window_opening = false);
            match res {
                Err(err) => log::error!("Failed to open LocalCast GPUI window: {}", err),
                Ok(_) => {
                    cx.activate(true);
                    state.update(cx, |s, _| s.sync_tray(true));
                }
            }
        });
    })
    .detach();
}

fn close_all_windows(cx: &mut App) {
    for handle in cx.windows() {
        let _ = handle.update(cx, |_, window, _| {
            window.remove_window();
        });
    }
}

pub fn run_gui(opts: GuiLaunchOptions) {
    let start_minimized = opts.start_minimized;
    let initial_cast_target = opts.initial_cast_target;
    let instance_guard = opts.instance_guard;

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            configure_theme(cx);

            let state = cx.new(|_cx| AppState::new(initial_cast_target));
            apply_locale(state.read(cx).lang);

            let initial_window_open = !start_minimized;
            let initial_snapshot = state.read(cx).tray_snapshot(initial_window_open);
            let tray_rx = if let Some((controller, rx)) = TrayController::spawn(initial_snapshot) {
                state.update(cx, |s, _| s.tray = Some(controller));
                Some(rx)
            } else {
                None
            };

            cx.on_window_closed({
                let state = state.clone();
                move |cx, _window_id| {
                    if cx.windows().is_empty() {
                        let has_tray = state.read(cx).tray.is_some();
                        if has_tray {
                            state.update(cx, |s, _| s.sync_tray(false));
                        } else {
                            state.update(cx, |s, _| s.shutdown_and_cleanup());
                            cx.quit();
                        }
                    }
                }
            })
            .detach();

            if !start_minimized || tray_rx.is_none() {
                open_main_window(state.clone(), cx);
            }

            cx.spawn({
                let state = state.clone();
                async move |cx| {
                    let _instance_guard = instance_guard;
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(80))
                            .await;

                        if termination_requested() {
                            cx.update(|cx| {
                                state.update(cx, |s, _| {
                                    s.shutdown_and_cleanup();
                                });
                                cx.quit();
                            });
                            break;
                        }

                        let mut should_quit = false;

                        if let Some(ref guard) = _instance_guard {
                            while let Ok(icmd) = guard.rx.try_recv() {
                                cx.update(|cx| match icmd {
                                    InstanceCommand::ShowWindow => {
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
                                    InstanceCommand::CastTo(target) => {
                                        state.update(cx, |s, cx| {
                                            if !s.try_cast_by_query(&target) {
                                                s.trigger_tv_scan();
                                                s.pending_cli_cast = Some((target, Instant::now()));
                                            }
                                            cx.notify();
                                        });
                                    }
                                    InstanceCommand::StopCast => {
                                        state.update(cx, |s, cx| {
                                            s.stop_cast();
                                            cx.notify();
                                        });
                                    }
                                    InstanceCommand::Quit => {
                                        state.update(cx, |s, _| {
                                            s.shutdown_and_cleanup();
                                        });
                                        cx.quit();
                                        should_quit = true;
                                    }
                                });
                                if should_quit {
                                    break;
                                }
                            }
                        }

                        if should_quit {
                            break;
                        }

                        if let Some(ref rx) = tray_rx {
                            while let Ok(cmd) = rx.try_recv() {
                                cx.update(|cx| match cmd {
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
                                    TrayCommand::HideWindow => close_all_windows(cx),
                                    TrayCommand::StartCast(target) => {
                                        state.update(cx, |s, cx| {
                                            s.start_cast_to(
                                                target.ip,
                                                target.port,
                                                target.name,
                                                target.supports_av1,
                                                target.supports_hdr10,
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
                                    TrayCommand::SetResolution(p) => {
                                        state.update(cx, |s, cx| {
                                            s.set_resolution(p);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetFps(f) => {
                                        state.update(cx, |s, cx| {
                                            s.set_fps(f);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetBitrateMbps(m) => {
                                        state.update(cx, |s, cx| {
                                            s.set_bitrate_mbps(m);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetEncoder(e) => {
                                        state.update(cx, |s, cx| {
                                            s.set_encoder(e);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetCodec(c) => {
                                        state.update(cx, |s, cx| {
                                            s.set_codec(c);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetMode(m) => {
                                        state.update(cx, |s, cx| {
                                            s.set_mode(m);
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
                                    TrayCommand::ToggleHdr10 => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_hdr10();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleEncrypt => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_encrypt();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleVirtualDisplay => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_virtual_display();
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
                                    TrayCommand::ToggleRemoteInput => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_remote_input();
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
                                            s.shutdown_and_cleanup();
                                        });
                                        cx.quit();
                                        should_quit = true;
                                    }
                                });
                                if should_quit {
                                    break;
                                }
                            }
                        }

                        if should_quit {
                            break;
                        }

                        cx.update(|cx| {
                            let window_open = !cx.windows().is_empty();
                            state.update(cx, |s, cx| {
                                if let Some((target, started_at)) = s.pending_cli_cast.clone() {
                                    if s.try_cast_by_query(&target) {
                                        s.pending_cli_cast = None;
                                        cx.notify();
                                    } else if started_at.elapsed() >= Duration::from_secs(4) {
                                        log::warn!(
                                            "CLI --cast target '{}' not found within 4s",
                                            target
                                        );
                                        s.pending_cli_cast = None;
                                    }
                                }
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
                                            && s.portal_restore_token.as_deref()
                                                != Some(new_tok.as_str())
                                        {
                                            s.portal_restore_token = Some(new_tok);
                                            s.save_settings();
                                        }
                                    }
                                }
                                s.flush_dirty_settings(false);
                                if let Ok(mut pending) = s.pending_audio_apps.lock() {
                                    if let Some(apps) = pending.take() {
                                        drop(pending);
                                        s.available_audio_apps = apps;
                                        cx.notify();
                                    }
                                }
                                if !s.is_streaming()
                                    && s.last_probe.elapsed() >= Duration::from_secs(2)
                                {
                                    s.discovery.send_light_probe();
                                    s.last_probe = Instant::now();
                                }
                                s.sync_tray(window_open);
                            });
                        });
                    }
                }
            })
            .detach();
        });
}
