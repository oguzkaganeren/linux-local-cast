use crate::adb_install::{
    find_default_apk_path, install_apk_over_adb, scan_adb_tvs, AdbInstallState,
};
use crate::discovery::{DiscoveredDevice, DiscoveryManager};
use crate::i18n::{strings, Language};
use crate::protocol::STREAM_PORT;
use crate::settings::{self, AppSettings, ResolutionPreset};
use crate::streamer::{start_streaming, ActiveStream, EncoderChoice, StreamConfig};
use gpui::{
    div, prelude::*, px, rgb, size, App, Application, Bounds, Context, FocusHandle, FontWeight,
    KeyDownEvent, MouseButton, PathPromptOptions, SharedString, TitlebarOptions, Window,
    WindowBounds, WindowOptions,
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
    AdbIp,
    AdbApkPath,
}

pub struct LocalCastView {
    focus_handle: FocusHandle,
    lang: Language,
    discovery: DiscoveryManager,
    last_probe: Instant,
    active_stream: Option<ActiveStream>,

    // Loading / spinner feedback
    spinner_tick: usize,
    tv_scan_until: Option<Instant>,
    adb_scan_until: Option<Instant>,

    // Stream settings
    resolution: ResolutionPreset,
    fps: u32,
    bitrate_mbps: u32,
    audio_enabled: bool,
    encoder: EncoderChoice,

    // Text inputs
    active_field: ActiveField,
    manual_ip: String,
    adb_tv_ip: String,
    adb_apk_path: String,
    adb_state: Arc<Mutex<AdbInstallState>>,
}

impl LocalCastView {
    fn new(cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let adb_state = Arc::new(Mutex::new(AdbInstallState::default()));

        // Periodic UI refresh timer (120ms) for smooth spinners, live telemetry, discovery, and ADB scan results
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let ok = this
                .update(cx, |view, cx| {
                    view.spinner_tick = view.spinner_tick.wrapping_add(1);
                    if let Some(until) = view.tv_scan_until {
                        if Instant::now() >= until {
                            view.tv_scan_until = None;
                        }
                    }
                    if let Some(until) = view.adb_scan_until {
                        if Instant::now() >= until {
                            view.adb_scan_until = None;
                        }
                    }
                    if !view.is_streaming() && view.last_probe.elapsed() >= Duration::from_secs(2) {
                        view.discovery.send_light_probe();
                        view.last_probe = Instant::now();
                    }
                    cx.notify();
                })
                .is_ok();
            if !ok {
                break;
            }
        })
        .detach();

        let saved = settings::load();
        let adb_apk_path = if saved.adb_apk_path.trim().is_empty() {
            find_default_apk_path()
        } else {
            saved.adb_apk_path
        };

        Self {
            focus_handle,
            lang: saved.lang,
            discovery: DiscoveryManager::start(),
            last_probe: Instant::now(),
            active_stream: None,
            spinner_tick: 0,
            tv_scan_until: Some(Instant::now() + Duration::from_millis(1200)),
            adb_scan_until: None,
            resolution: saved.resolution,
            fps: saved.fps,
            bitrate_mbps: saved.bitrate_mbps,
            audio_enabled: saved.audio_enabled,
            encoder: saved.encoder,
            active_field: ActiveField::None,
            manual_ip: saved.manual_ip,
            adb_tv_ip: saved.adb_tv_ip,
            adb_apk_path,
            adb_state,
        }
    }

    fn save_settings(&self) {
        settings::save(&AppSettings {
            lang: self.lang,
            resolution: self.resolution,
            fps: self.fps,
            bitrate_mbps: self.bitrate_mbps,
            audio_enabled: self.audio_enabled,
            encoder: self.encoder,
            manual_ip: self.manual_ip.clone(),
            adb_tv_ip: self.adb_tv_ip.clone(),
            adb_apk_path: self.adb_apk_path.clone(),
        });
    }

    fn spinner_frame(&self) -> &'static str {
        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[self.spinner_tick % FRAMES.len()]
    }

    fn is_streaming(&self) -> bool {
        self.active_stream
            .as_ref()
            .map(|s| s.is_running())
            .unwrap_or(false)
    }

    fn start_cast_to(&mut self, ip: String, port: u16, name: String) {
        if self.is_streaming() {
            return;
        }
        let (width, height) = self.resolution.dims();
        let cfg = StreamConfig {
            target_ip: ip,
            target_port: port,
            target_name: name,
            width,
            height,
            fps: self.fps,
            bitrate_kbps: self.bitrate_mbps * 1000,
            audio_enabled: self.audio_enabled,
            encoder: self.encoder,
        };
        self.active_stream = Some(start_streaming(cfg));
    }

    fn active_input_mut(&mut self) -> Option<&mut String> {
        match self.active_field {
            ActiveField::ManualIp => Some(&mut self.manual_ip),
            ActiveField::AdbIp => Some(&mut self.adb_tv_ip),
            ActiveField::AdbApkPath => Some(&mut self.adb_apk_path),
            ActiveField::None => None,
        }
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.active_field == ActiveField::None {
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;

        if ctrl && (key == "v" || key == "V") {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let clean = text.trim().replace('\n', "");
                    if let Some(buf) = self.active_input_mut() {
                        buf.push_str(&clean);
                        self.save_settings();
                        cx.notify();
                    }
                }
            }
            return;
        }

        if ctrl && (key == "a" || key == "u") {
            if let Some(buf) = self.active_input_mut() {
                buf.clear();
                self.save_settings();
                cx.notify();
            }
            return;
        }

        match key {
            "backspace" => {
                if let Some(buf) = self.active_input_mut() {
                    buf.pop();
                    self.save_settings();
                    cx.notify();
                }
            }
            "escape" => {
                self.active_field = ActiveField::None;
                cx.notify();
            }
            "enter" => {
                if self.active_field == ActiveField::ManualIp && !self.manual_ip.trim().is_empty() {
                    let ip = self.manual_ip.trim().to_string();
                    self.start_cast_to(ip.clone(), STREAM_PORT, format!("TV ({})", ip));
                    cx.notify();
                }
            }
            _ => {
                if !ctrl && !event.keystroke.modifiers.alt {
                    if let Some(ch) = &event.keystroke.key_char {
                        if !ch.chars().any(|c| c.is_control()) {
                            if let Some(buf) = self.active_input_mut() {
                                buf.push_str(ch);
                                self.save_settings();
                                cx.notify();
                            }
                        }
                    } else if key.len() == 1 {
                        if let Some(buf) = self.active_input_mut() {
                            buf.push_str(key);
                            self.save_settings();
                            cx.notify();
                        }
                    }
                }
            }
        }
    }

    fn render_pill(
        label: &'static str,
        selected: bool,
        disabled: bool,
    ) -> gpui::Div {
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
        let t = strings(self.lang);
        let is_streaming = self.is_streaming();
        let is_wide = window.viewport_size().width >= px(820.0);
        let spinner = self.spinner_frame();
        let tv_scanning = self.tv_scan_until.is_some();
        let devices: Vec<DiscoveredDevice> = self.discovery.list_devices();
        let adb_snap = self
            .adb_state
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        let adb_scanning = adb_snap.scanning || self.adb_scan_until.is_some();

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
                                let active = self.lang == l;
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
                                            this.lang = l;
                                            this.save_settings();
                                            cx.notify();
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
                                    this.discovery.send_probe();
                                    this.last_probe = Instant::now();
                                    this.tv_scan_until =
                                        Some(Instant::now() + Duration::from_millis(1400));
                                    cx.notify();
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
        let status_banner = self.active_stream.as_ref().map(|active| {
            let stats = active.snapshot();
            let running = active.is_running();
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
                                .child(stats.state.localize(self.lang)),
                        )
                        .when(running && stats.video_frames > 0, |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0xCBD5E1))
                                    .child(format!(
                                        "{}: {:.1} Mbps   •   {}: {}   •   {}: {}   •   {}: {}",
                                        t.stats_speed,
                                        stats.current_mbps,
                                        t.stats_frames,
                                        stats.video_frames,
                                        t.stats_audio,
                                        stats.audio_chunks,
                                        t.stats_encoder,
                                        stats.active_encoder
                                    )),
                            )
                        })
                        .when_some(stats.last_error.as_ref(), |el, err| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0xFCA5A5))
                                    .child(err.localize(self.lang)),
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
                                if let Some(ref s) = this.active_stream {
                                    s.stop();
                                }
                                cx.notify();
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
                                this.active_stream = None;
                                cx.notify();
                            }),
                        )
                        .child(t.dismiss)
                })
        });

        // LEFT COLUMN: Discovered TVs + Manual IP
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
                                            "{}  •  {}:{}  •  {}x{}",
                                            dev.model, dev.ip, dev.stream_port, dev.width, dev.height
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
                                            this.start_cast_to(ip.clone(), port, name.clone());
                                            cx.notify();
                                        }),
                                    )
                                })
                                .child(t.cast),
                        ),
                );
            }
        }

        let can_manual_cast = !is_streaming && !self.manual_ip.trim().is_empty();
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
                        &self.manual_ip,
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
                                        let ip = this.manual_ip.trim().to_string();
                                        if !ip.is_empty() {
                                            this.start_cast_to(
                                                ip.clone(),
                                                STREAM_PORT,
                                                format!("TV ({})", ip),
                                            );
                                            cx.notify();
                                        }
                                    }),
                                )
                            })
                            .child(t.connect_and_cast),
                    ),
            );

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
            // Resolution
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.resolution))
                    .child(div().flex().gap_2().children(
                        [
                            ResolutionPreset::Hd720,
                            ResolutionPreset::Fhd1080,
                            ResolutionPreset::Qhd1440,
                            ResolutionPreset::Uhd4k,
                        ]
                        .into_iter()
                        .map(|preset| {
                            Self::render_pill(
                                preset.short_label(),
                                self.resolution == preset,
                                is_streaming,
                            )
                            .when(!is_streaming, |el| {
                                el.on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.resolution = preset;
                                        this.save_settings();
                                        cx.notify();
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
                            .child(div().flex().gap_2().children([30u32, 60u32].into_iter().map(
                                |fps_val| {
                                    let lbl = if fps_val == 30 { "30 FPS" } else { "60 FPS" };
                                    Self::render_pill(lbl, self.fps == fps_val, is_streaming)
                                        .when(!is_streaming, |el| {
                                            el.on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.fps = fps_val;
                                                    this.save_settings();
                                                    cx.notify();
                                                }),
                                            )
                                        })
                                },
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(t.bitrate))
                            .child(div().flex().gap_1().children(
                                [(6u32, "6M"), (12, "12M"), (18, "18M"), (25, "25M")]
                                    .into_iter()
                                    .map(|(mbps, lbl)| {
                                        // Bitrate can be changed live even while streaming!
                                        Self::render_pill(lbl, self.bitrate_mbps == mbps, false)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.bitrate_mbps = mbps;
                                                    if let Some(ref active) = this.active_stream {
                                                        active.set_bitrate_kbps(mbps * 1000);
                                                    }
                                                    this.save_settings();
                                                    cx.notify();
                                                }),
                                            )
                                    }),
                            )),
                    ),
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
                            Self::render_pill(lbl, self.encoder == enc, is_streaming).when(
                                !is_streaming,
                                |el| {
                                    el.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.encoder = enc;
                                            this.save_settings();
                                            cx.notify();
                                        }),
                                    )
                                },
                            )
                        }),
                    )),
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
                            if self.audio_enabled {
                                t.audio_on
                            } else {
                                t.audio_off
                            },
                            self.audio_enabled,
                            false,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.audio_enabled = !this.audio_enabled;
                                if let Some(ref active) = this.active_stream {
                                    active.set_audio_enabled(this.audio_enabled);
                                }
                                this.save_settings();
                                cx.notify();
                            }),
                        ),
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
                let is_selected = self.adb_tv_ip.trim() == dev.ip;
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
                                        this.adb_tv_ip = ip_click.clone();
                                        this.save_settings();
                                        cx.notify();
                                    }),
                                )
                                .child(t.adb_select),
                        ),
                );
            }
        }

        let can_adb_install = !adb_snap.in_progress
            && !self.adb_tv_ip.trim().is_empty()
            && !self.adb_apk_path.trim().is_empty();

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
                                    this.adb_scan_until =
                                        Some(Instant::now() + Duration::from_millis(900));
                                    scan_adb_tvs(this.adb_state.clone());
                                    cx.notify();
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
                        &self.adb_tv_ip,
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
                                &self.adb_apk_path,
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
                                        cx.listener(|_this, _, _, cx| {
                                            let receiver = cx.prompt_for_paths(PathPromptOptions {
                                                files: true,
                                                directories: false,
                                                multiple: false,
                                                prompt: Some("LocalCast TV APK".into()),
                                            });
                                            cx.spawn(async move |this, cx| {
                                                if let Ok(Ok(Some(paths))) = receiver.await {
                                                    if let Some(path) = paths.into_iter().next() {
                                                        let _ = this.update(cx, |view, cx| {
                                                            view.adb_apk_path =
                                                                path.to_string_lossy().to_string();
                                                            view.save_settings();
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
                                install_apk_over_adb(
                                    this.adb_tv_ip.trim().to_string(),
                                    this.adb_apk_path.trim().to_string(),
                                    this.adb_state.clone(),
                                );
                                cx.notify();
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
                        .child(status.localize(self.lang)),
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

pub fn run_gui() {
    Application::new().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(960.0), px(720.0)), cx);

        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        cx.open_window(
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
                    let view = LocalCastView::new(cx);
                    view.focus_handle.focus(window);
                    view
                })
            },
        )
        .expect("Failed to open LocalCast GPUI window");

        cx.activate(true);
    });
}
