use crate::adb_install::{find_default_apk_path, AdbInstallState};
use crate::audio::list_audio_apps;
use crate::autostart::{is_autostart_enabled, set_autostart_enabled};
use crate::benchmark::{
    start_lan_benchmark, BenchmarkState, RecommendedSettings, TargetCapabilities,
};
use crate::discovery::DiscoveryManager;
use crate::gamepad::check_uinput_access;
use crate::i18n::{strings, Language};
use crate::protocol::STREAM_PORT;
use crate::settings::{self, AppSettings, ResolutionPreset};
use crate::single_instance::SingleInstanceGuard;
use crate::streamer::{
    start_streaming, ActiveStream, AudioCodecChoice, CodecChoice, EncoderChoice, StreamConfig,
    StreamMode, TransportChoice,
};
use crate::tray::{CastTarget, TrayController, TraySnapshot};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MainTab {
    Cast,
    AdbInstall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsTab {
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
pub(super) struct AppState {
    pub(super) lang: Language,
    pub(super) discovery: DiscoveryManager,
    pub(super) last_probe: Instant,
    pub(super) active_stream: Option<ActiveStream>,
    pub(super) last_target: Option<CastTarget>,
    pub(super) pending_cli_cast: Option<(String, Instant)>,
    pub(super) tv_scan_until: Option<Instant>,
    pub(super) adb_scan_until: Option<Instant>,
    pub(super) bench_state: Arc<Mutex<BenchmarkState>>,
    pub(super) uinput_available: bool,
    pub(super) autostart_enabled: bool,

    // Stream settings
    pub(super) resolution: ResolutionPreset,
    pub(super) fps: u32,
    pub(super) bitrate_mbps: u32,
    pub(super) audio_enabled: bool,
    pub(super) encoder: EncoderChoice,
    pub(super) codec: CodecChoice,
    pub(super) mode: StreamMode,
    pub(super) transport: TransportChoice,
    pub(super) audio_codec: AudioCodecChoice,
    pub(super) color_10bit: bool,
    pub(super) hdr10: bool,
    pub(super) encrypt: bool,
    pub(super) virtual_display: bool,
    pub(super) adaptive_bitrate: bool,
    pub(super) remember_screen: bool,
    pub(super) portal_restore_token: Option<String>,
    pub(super) auto_reconnect: bool,
    pub(super) mute_pc_while_casting: bool,
    pub(super) audio_app_filter: String,
    pub(super) available_audio_apps: Vec<String>,
    pub(super) gamepad_enabled: bool,
    pub(super) remote_input_enabled: bool,
    pub(super) diag_log: bool,
    pub(super) client_id: String,
    pub(super) pin_code: String,

    // Text inputs & ADB state
    pub(super) manual_ip: String,
    pub(super) adb_tv_ip: String,
    pub(super) adb_apk_path: String,
    pub(super) adb_state: Arc<Mutex<AdbInstallState>>,

    // System tray handle (None if D-Bus StatusNotifierItem is unavailable)
    pub(super) tray: Option<TrayController>,
    pub(super) settings_dirty_at: Option<Instant>,
    pub(super) window_opening: bool,
    pub(super) pending_audio_apps: Arc<Mutex<Option<Vec<String>>>>,
}

impl AppState {
    pub(super) fn new(initial_cast_target: Option<String>) -> Self {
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

    pub(super) fn mark_settings_dirty(&mut self) {
        self.settings_dirty_at = Some(Instant::now());
        if let Ok(mut b) = self.bench_state.lock() {
            b.applied = false;
        }
    }

    pub(super) fn flush_dirty_settings(&mut self, force: bool) {
        let should_flush = match self.settings_dirty_at {
            Some(at) => force || at.elapsed() >= Duration::from_millis(400),
            None => false,
        };
        if should_flush {
            self.settings_dirty_at = None;
            self.save_settings();
        }
    }

    pub(super) fn save_settings(&self) {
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

    pub(super) fn is_streaming(&self) -> bool {
        self.active_stream
            .as_ref()
            .map(|s| s.is_running())
            .unwrap_or(false)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_cast_to(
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

    pub(super) fn start_cast_manual(&mut self) -> bool {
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

    pub(super) fn try_cast_by_query(&mut self, query: &str) -> bool {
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

    pub(super) fn apply_preset_game(&mut self) {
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

    pub(super) fn apply_preset_cinema(&mut self) {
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

    pub(super) fn apply_preset_low_bw(&mut self) {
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

    pub(super) fn start_network_test_for(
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

    pub(super) fn start_network_test_manual(&mut self) {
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

    pub(super) fn start_network_test_auto(&mut self) {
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

    pub(super) fn apply_benchmark_recommendation(&mut self, rec: RecommendedSettings) {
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

    pub(super) fn clear_benchmark_state(&mut self) {
        if let Ok(mut s) = self.bench_state.lock() {
            if !s.running {
                s.result = None;
                s.error = None;
                s.applied = false;
                s.target_label = None;
            }
        }
    }

    pub(super) fn stop_cast(&mut self) {
        if let Some(ref s) = self.active_stream {
            s.stop();
        }
    }

    pub(super) fn shutdown_and_cleanup(&mut self) {
        self.flush_dirty_settings(true);
        if let Some(ref s) = self.active_stream {
            s.stop_and_wait(Duration::from_secs(2));
        }
        if let Some(ref tray) = self.tray {
            tray.shutdown();
        }
    }

    pub(super) fn set_resolution(&mut self, preset: ResolutionPreset) {
        if self.is_streaming() {
            return;
        }
        self.resolution = preset;
        self.save_settings();
    }

    pub(super) fn set_fps(&mut self, fps: u32) {
        if self.is_streaming() {
            return;
        }
        self.fps = fps;
        self.save_settings();
    }

    pub(super) fn set_bitrate_mbps(&mut self, mbps: u32) {
        self.bitrate_mbps = mbps;
        if let Some(ref active) = self.active_stream {
            active.set_bitrate_kbps(mbps * 1000);
        }
        self.save_settings();
    }

    pub(super) fn set_encoder(&mut self, enc: EncoderChoice) {
        if self.is_streaming() {
            return;
        }
        self.encoder = enc;
        self.save_settings();
    }

    pub(super) fn set_codec(&mut self, codec: CodecChoice) {
        if self.is_streaming() {
            return;
        }
        self.codec = codec;
        self.save_settings();
    }

    pub(super) fn set_mode(&mut self, mode: StreamMode) {
        if self.is_streaming() {
            return;
        }
        self.mode = mode;
        self.save_settings();
    }

    pub(super) fn set_transport(&mut self, transport: TransportChoice) {
        if self.is_streaming() {
            return;
        }
        self.transport = transport;
        self.save_settings();
    }

    pub(super) fn set_audio_codec(&mut self, audio_codec: AudioCodecChoice) {
        if self.is_streaming() {
            return;
        }
        self.audio_codec = audio_codec;
        self.save_settings();
    }

    pub(super) fn toggle_color_10bit(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.color_10bit = !self.color_10bit;
        if !self.color_10bit {
            self.hdr10 = false;
        }
        self.save_settings();
    }

    pub(super) fn toggle_hdr10(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.hdr10 = !self.hdr10;
        if self.hdr10 {
            self.color_10bit = true;
        }
        self.save_settings();
    }

    pub(super) fn toggle_encrypt(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.encrypt = !self.encrypt;
        self.save_settings();
    }

    pub(super) fn toggle_virtual_display(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.virtual_display = !self.virtual_display;
        self.save_settings();
    }

    pub(super) fn toggle_remote_input(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.remote_input_enabled = !self.remote_input_enabled;
        self.save_settings();
    }

    pub(super) fn toggle_autostart(&mut self) {
        let next = !self.autostart_enabled;
        match set_autostart_enabled(next) {
            Ok(()) => self.autostart_enabled = next,
            Err(e) => log::warn!("Failed to update autostart setting ({}): {}", next, e),
        }
    }

    pub(super) fn toggle_remember_screen(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.remember_screen = !self.remember_screen;
        if !self.remember_screen {
            self.portal_restore_token = None;
        }
        self.save_settings();
    }

    pub(super) fn reset_saved_screen(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.portal_restore_token = None;
        self.save_settings();
    }

    pub(super) fn toggle_auto_reconnect(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.auto_reconnect = !self.auto_reconnect;
        self.save_settings();
    }

    pub(super) fn toggle_mute_pc_speakers(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.mute_pc_while_casting = !self.mute_pc_while_casting;
        self.save_settings();
    }

    pub(super) fn set_audio_app_filter(&mut self, app: String) {
        if self.is_streaming() {
            return;
        }
        self.audio_app_filter = app;
        self.save_settings();
    }

    pub(super) fn refresh_audio_apps(&mut self) {
        let slot = self.pending_audio_apps.clone();
        std::thread::spawn(move || {
            let apps = list_audio_apps();
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(apps);
            }
        });
    }

    pub(super) fn toggle_gamepad(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.gamepad_enabled = !self.gamepad_enabled;
        self.save_settings();
    }

    pub(super) fn toggle_diag_log(&mut self) {
        if self.is_streaming() {
            return;
        }
        self.diag_log = !self.diag_log;
        self.save_settings();
    }

    pub(super) fn toggle_adaptive_bitrate(&mut self) {
        self.adaptive_bitrate = !self.adaptive_bitrate;
        if let Some(ref active) = self.active_stream {
            active.set_adaptive_bitrate(self.adaptive_bitrate);
        }
        self.save_settings();
    }

    pub(super) fn toggle_audio(&mut self) {
        self.audio_enabled = !self.audio_enabled;
        if let Some(ref active) = self.active_stream {
            active.set_audio_enabled(self.audio_enabled);
        }
        self.save_settings();
    }

    pub(super) fn trigger_tv_scan(&mut self) {
        self.discovery.send_probe();
        self.last_probe = Instant::now();
        self.tv_scan_until = Some(Instant::now() + Duration::from_millis(1400));
    }

    pub(super) fn tray_snapshot(&self, window_open: bool) -> TraySnapshot {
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
            audio_live_toggleable: self
                .active_stream
                .as_ref()
                .map(|s| s.has_audio_pipeline())
                .unwrap_or(true),
            remember_screen: self.remember_screen,
            mute_pc_while_casting: self.mute_pc_while_casting,
            auto_reconnect: self.auto_reconnect,
            gamepad_enabled: self.gamepad_enabled,
            remote_input_enabled: self.remote_input_enabled,
            diag_log: self.diag_log,
        }
    }

    pub(super) fn sync_tray(&mut self, window_open: bool) {
        if self.tray.is_none() {
            return;
        }
        let snapshot = self.tray_snapshot(window_open);
        if let Some(ref mut tray) = self.tray {
            tray.sync(snapshot);
        }
    }
}
