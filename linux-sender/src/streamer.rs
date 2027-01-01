use crate::audio::AudioCaptureGuard;
use crate::crypto::{
    chacha20_poly1305_decrypt, compute_auth_proof, decode_hex, derive_session_key_v2, encode_hex,
    generate_random_nonce_hex, x25519, x25519_keypair, zeroize, StreamCipher, TAG_LEN,
};
use crate::diag_log::DiagLogger;
use crate::gamepad::GamepadManager;
use crate::i18n::{StreamError, StreamState};
use crate::portal::request_screen_cast;
use crate::protocol::{
    read_bounded_line, write_frame_maybe_encrypted, AuthResponse, GamepadStatePacket,
    HandshakeReply, IncrementalFrameReader, ReceiverTelemetry, RemoteInputEvent, RumblePacket,
    StartHandshake, FRAME_TYPE_AUDIO, FRAME_TYPE_DIAG, FRAME_TYPE_GAMEPAD, FRAME_TYPE_INPUT,
    FRAME_TYPE_KEYFRAME_REQ, FRAME_TYPE_PING, FRAME_TYPE_PONG, FRAME_TYPE_RUMBLE, FRAME_TYPE_STATS,
    FRAME_TYPE_STOP, FRAME_TYPE_VIDEO, MAX_HANDSHAKE_LINE_SIZE, PROTOCOL_VERSION,
};
use crate::remote_input::VirtualRemoteInput;
use crate::udp_transport::UdpFecSender;
use crate::virtual_display::VirtualDisplayGuard;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use serde::{Deserialize, Serialize};
use std::io::{BufReader, BufWriter, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const MAX_RECONNECT_ATTEMPTS: u32 = 5;

/// Single shared Tokio runtime for the entire process lifetime.
/// `ashpd` caches its `zbus::Connection` in a process-wide `OnceLock`; if a per-session
/// Tokio runtime were dropped after the first cast, `zbus`'s background D-Bus task would die
/// and subsequent screen-cast requests would hang forever.
fn shared_tokio_rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("Failed to initialize shared Tokio runtime")
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EncoderChoice {
    Auto,
    Nvenc,
    Vaapi,
    X264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodecChoice {
    Auto,
    Av1,
    H265,
    H264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamMode {
    Game,
    Smooth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportChoice {
    Udp,
    Tcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioCodecChoice {
    Auto,
    Opus,
    Pcm,
}

#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub target_ip: String,
    pub target_port: u16,
    pub target_name: String,
    pub target_supports_av1: bool,
    pub target_supports_hdr10: bool,
    pub target_supports_h265: bool,
    pub target_supports_h265_10bit: bool,
    pub target_supports_opus: bool,
    /// `None` means Native monitor resolution reported by Wayland portal.
    pub target_dims: Option<(u32, u32)>,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub audio_enabled: bool,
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
    pub remember_screen: bool,
    pub portal_restore_token: Option<String>,
    pub auto_reconnect: bool,
    pub mute_pc_while_casting: bool,
    pub audio_app_filter: Option<String>,
    pub gamepad_enabled: bool,
    pub remote_input_enabled: bool,
    pub sender_id: String,
    pub pin: Option<String>,
    pub diag_log: bool,
}

#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    pub state: StreamState,
    pub active_encoder: String,
    pub active_codec: String,
    pub active_transport: String,
    pub active_audio_codec: String,
    pub active_width: u32,
    pub active_height: u32,
    pub color_10bit: bool,
    pub hdr10: bool,
    pub encrypted: bool,
    pub gpu_zero_copy: bool,
    pub gamepad_active: bool,
    pub active_gamepads: u8,
    pub remote_input_active: bool,
    pub uinput_warning: Option<String>,
    pub diag_log_path: Option<String>,
    pub new_restore_token: Option<String>,
    pub bytes_sent: u64,
    pub video_frames: u64,
    pub audio_chunks: u64,
    pub current_mbps: f64,
    pub current_fps: f64,
    pub lan_rtt_ms: Option<f64>,
    pub tv_render_fps: Option<f64>,
    pub tv_decode_ms: Option<f64>,
    pub tv_dropped_frames: u32,
    pub effective_bitrate_kbps: u32,
    pub abr_throttled: bool,
    pub last_error: Option<StreamError>,
}

pub struct ActiveStream {
    stop_flag: Arc<AtomicBool>,
    finished_flag: Arc<AtomicBool>,
    live_bitrate_kbps: Arc<AtomicU32>,
    live_audio_enabled: Arc<AtomicBool>,
    audio_pipeline_enabled: bool,
    live_abr_enabled: Arc<AtomicBool>,
    worker_handle: Mutex<Option<thread::JoinHandle<()>>>,
    pub stats: Arc<Mutex<StreamStats>>,
}

impl ActiveStream {
    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Ok(mut s) = self.stats.lock() {
            if !self.finished_flag.load(Ordering::SeqCst) {
                s.state = StreamState::Stopping;
            }
        }
    }

    /// Signals stop and waits briefly for the streaming thread to release PipeWire/audio/virtual display.
    pub fn stop_and_wait(&self, timeout: Duration) {
        self.stop();
        let deadline = Instant::now() + timeout;
        while !self.finished_flag.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }
        if self.finished_flag.load(Ordering::SeqCst) {
            if let Ok(mut slot) = self.worker_handle.lock() {
                if let Some(h) = slot.take() {
                    let _ = h.join();
                }
            }
        }
    }

    pub fn set_bitrate_kbps(&self, kbps: u32) {
        self.live_bitrate_kbps.store(kbps, Ordering::SeqCst);
    }

    pub fn set_audio_enabled(&self, enabled: bool) {
        self.live_audio_enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn set_adaptive_bitrate(&self, enabled: bool) {
        self.live_abr_enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn take_new_restore_token(&self) -> Option<String> {
        self.stats
            .lock()
            .ok()
            .and_then(|mut s| s.new_restore_token.take())
    }

    pub fn has_audio_pipeline(&self) -> bool {
        self.audio_pipeline_enabled
    }

    pub fn is_running(&self) -> bool {
        !self.finished_flag.load(Ordering::SeqCst)
    }

    pub fn snapshot(&self) -> StreamStats {
        self.stats.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

fn has_gst_element(name: &str) -> bool {
    gst::ElementFactory::find(name).is_some()
}

fn has_gl_preprocess() -> bool {
    has_gst_element("glupload")
        && has_gst_element("glcolorconvert")
        && has_gst_element("glcolorscale")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EncoderCapabilities {
    pub nvenc_av1: bool,
    pub nvenc_h265: bool,
    pub nvenc_h264: bool,
    pub vaapi_av1: bool,
    pub vaapi_h265: bool,
    pub vaapi_h264: bool,
    pub x264: bool,
    pub opus: bool,
    pub gl_preprocess: bool,
    pub vaapi_postproc: bool,
    pub auto_encoder: String,
    pub auto_codec: String,
}

/// Probes GStreamer plugin factories for available hardware/software video & audio encoders.
pub fn detect_encoder_capabilities() -> EncoderCapabilities {
    let has_av1parse = has_gst_element("av1parse");
    let has_h265parse = has_gst_element("h265parse");
    let (auto_encoder, auto_codec) =
        resolve_encoder_and_codec(EncoderChoice::Auto, CodecChoice::Auto, true, true);
    EncoderCapabilities {
        nvenc_av1: has_gst_element("nvav1enc") && has_av1parse,
        nvenc_h265: has_gst_element("nvh265enc") && has_h265parse,
        nvenc_h264: has_gst_element("nvh264enc"),
        vaapi_av1: has_gst_element("vaav1enc") && has_av1parse,
        vaapi_h265: has_gst_element("vah265enc") && has_h265parse,
        vaapi_h264: has_gst_element("vah264enc"),
        x264: has_gst_element("x264enc"),
        opus: has_gst_element("opusenc"),
        gl_preprocess: has_gl_preprocess(),
        vaapi_postproc: has_gst_element("vapostproc"),
        auto_encoder: auto_encoder.to_string(),
        auto_codec: auto_codec.to_string(),
    }
}

/// Resolves the best (encoder_element, wire_codec) pair for the user's preferences
/// and target receiver capabilities. Only selects AV1/H.265 when a hardware encoder
/// (`nvav1enc`/`vaav1enc`, `nvh265enc`/`vah265enc`) is available to avoid CPU-bound software encode.
pub fn resolve_encoder_and_codec(
    choice: EncoderChoice,
    codec: CodecChoice,
    target_supports_h265: bool,
    target_supports_av1: bool,
) -> (&'static str, &'static str) {
    let want_av1 = match codec {
        CodecChoice::Av1 => true,
        CodecChoice::Auto => target_supports_av1,
        _ => false,
    };
    let want_h265 = match codec {
        CodecChoice::H265 => true,
        CodecChoice::H264 => false,
        CodecChoice::Auto | CodecChoice::Av1 => target_supports_h265,
    };

    let pick_nvenc = || -> Option<(&'static str, &'static str)> {
        if want_av1 && has_gst_element("nvav1enc") && has_gst_element("av1parse") {
            Some(("nvav1enc", "av1"))
        } else if want_h265 && has_gst_element("nvh265enc") && has_gst_element("h265parse") {
            Some(("nvh265enc", "h265"))
        } else if has_gst_element("nvh264enc") {
            Some(("nvh264enc", "h264"))
        } else {
            None
        }
    };

    let pick_vaapi = || -> Option<(&'static str, &'static str)> {
        if want_av1 && has_gst_element("vaav1enc") && has_gst_element("av1parse") {
            Some(("vaav1enc", "av1"))
        } else if want_h265 && has_gst_element("vah265enc") && has_gst_element("h265parse") {
            Some(("vah265enc", "h265"))
        } else if has_gst_element("vah264enc") {
            Some(("vah264enc", "h264"))
        } else {
            None
        }
    };

    match choice {
        EncoderChoice::Nvenc => pick_nvenc()
            .or_else(pick_vaapi)
            .unwrap_or(("x264enc", "h264")),
        EncoderChoice::Vaapi => pick_vaapi()
            .or_else(pick_nvenc)
            .unwrap_or(("x264enc", "h264")),
        EncoderChoice::X264 => ("x264enc", "h264"),
        EncoderChoice::Auto => pick_nvenc()
            .or_else(pick_vaapi)
            .unwrap_or(("x264enc", "h264")),
    }
}

pub fn resolve_audio_format(choice: AudioCodecChoice, target_supports_opus: bool) -> &'static str {
    let has_opus = has_gst_element("opusenc");
    match choice {
        AudioCodecChoice::Opus if has_opus => "opus",
        AudioCodecChoice::Auto if has_opus && target_supports_opus => "opus",
        _ => "pcm_s16le",
    }
}

/// Resolves target video dimensions: uses portal native size when `target_dims` is `None`,
/// rounded down to even dimensions and clamped to hardware decoder safe bounds (max 3840x2160).
pub fn resolve_stream_dimensions(
    target_dims: Option<(u32, u32)>,
    portal_size: (Option<i32>, Option<i32>),
) -> (u32, u32) {
    if let Some((w, h)) = target_dims {
        return ((w & !1).max(320), (h & !1).max(240));
    }
    if let (Some(pw), Some(ph)) = portal_size {
        if pw >= 320 && ph >= 240 {
            let mut w = (pw as u32) & !1;
            let mut h = (ph as u32) & !1;
            if w > 3840 || h > 2160 {
                let scale = (3840.0 / w as f64).min(2160.0 / h as f64);
                w = (((w as f64 * scale) as u32) & !1).max(320);
                h = (((h as f64 * scale) as u32) & !1).max(240);
            }
            return (w, h);
        }
    }
    (1920, 1080)
}

fn compute_vbv_kbps(encoder: &str, bitrate_kbps: u32, mode: StreamMode) -> u32 {
    match (encoder, mode) {
        ("nvh264enc" | "nvh265enc" | "nvav1enc", StreamMode::Game) => (bitrate_kbps / 5).max(1000),
        ("nvh264enc" | "nvh265enc" | "nvav1enc", StreamMode::Smooth) => {
            (bitrate_kbps / 2).max(1500)
        }
        ("vah264enc" | "vah265enc" | "vaav1enc", StreamMode::Game) => (bitrate_kbps / 4).max(1000),
        ("vah264enc" | "vah265enc" | "vaav1enc", StreamMode::Smooth) => {
            (bitrate_kbps / 2).max(1500)
        }
        _ => bitrate_kbps,
    }
}

fn build_encoder_pipeline_snippet(
    encoder: &str,
    bitrate_kbps: u32,
    width: u32,
    height: u32,
    fps: u32,
    mode: StreamMode,
) -> String {
    // 5-second GOP eliminates periodic keyframe hitches; TV can request instant IDR via KEYFRAME_REQ!
    let gop = (fps.max(1) * 5).min(300);
    let vbv_kbps = compute_vbv_kbps(encoder, bitrate_kbps, mode);
    let high_res = width * height > 1920 * 1080;

    match encoder {
        "nvh264enc" | "nvh265enc" => {
            let (preset, spatial_aq, strict_gop) = match mode {
                StreamMode::Game => (if high_res { "p1" } else { "p2" }, "false", "true"),
                StreamMode::Smooth => (if high_res { "p3" } else { "p4" }, "true", "false"),
            };
            format!(
                "{} name=vid_enc preset={} tune=ultra-low-latency multi-pass=disabled rc-mode=cbr zerolatency=true bframes=0 bitrate={} vbv-buffer-size={} gop-size={} strict-gop={} repeat-sequence-header=true spatial-aq={}",
                encoder, preset, bitrate_kbps, vbv_kbps, gop, strict_gop, spatial_aq
            )
        }
        "nvav1enc" => {
            let (preset, spatial_aq) = match mode {
                StreamMode::Game => (if high_res { "p1" } else { "p2" }, "false"),
                StreamMode::Smooth => (if high_res { "p3" } else { "p4" }, "true"),
            };
            format!(
                "nvav1enc name=vid_enc preset={} tune=ultra-low-latency multi-pass=disabled rc-mode=cbr zerolatency=true bframes=0 bitrate={} vbv-buffer-size={} gop-size={} repeat-sequence-header=true spatial-aq={}",
                preset, bitrate_kbps, vbv_kbps, gop, spatial_aq
            )
        }
        "vah264enc" => {
            let usage = if mode == StreamMode::Game { 6 } else { 4 };
            format!(
                "vah264enc name=vid_enc rate-control=cbr bitrate={} cpb-size={} key-int-max={} b-frames=0 ref-frames=1 target-usage={} cabac=true",
                bitrate_kbps, vbv_kbps, gop, usage
            )
        }
        "vah265enc" | "vaav1enc" => {
            let usage = if mode == StreamMode::Game { 6 } else { 4 };
            format!(
                "{} name=vid_enc rate-control=cbr bitrate={} cpb-size={} key-int-max={} b-frames=0 ref-frames=1 target-usage={}",
                encoder, bitrate_kbps, vbv_kbps, gop, usage
            )
        }
        _ => {
            let (preset, vbv_ms) = match mode {
                StreamMode::Game => ("ultrafast", 200),
                StreamMode::Smooth => ("superfast", 300),
            };
            format!(
                "x264enc name=vid_enc tune=zerolatency speed-preset={} threads=4 bitrate={} vbv-buf-capacity={} key-int-max={} bframes=0 byte-stream=true",
                preset, bitrate_kbps, vbv_ms, gop
            )
        }
    }
}

fn supports_gpu_preprocess(encoder: &str) -> bool {
    match encoder {
        "nvh264enc" | "nvh265enc" | "nvav1enc" => has_gl_preprocess(),
        "vah264enc" | "vah265enc" | "vaav1enc" => has_gst_element("vapostproc"),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_video_preprocess_snippet(
    encoder: &str,
    width: u32,
    height: u32,
    fps: u32,
    use_gpu_preprocess: bool,
    use_10bit: bool,
    use_hdr10: bool,
    source_dims: Option<(u32, u32)>,
) -> String {
    let needs_scale = source_dims != Some((width, height));
    let hdr_caps = if use_hdr10 && use_10bit {
        ",colorimetry=bt2100-pq"
    } else {
        ""
    };
    let rate_and_queue = format!(
        "videorate drop-only=true max-rate={} skip-to-first=true ! \
         queue max-size-buffers=2 max-size-bytes=0 max-size-time=0 leaky=downstream",
        fps
    );

    if use_gpu_preprocess {
        if matches!(encoder, "vah264enc" | "vah265enc" | "vaav1enc")
            && has_gst_element("vapostproc")
        {
            let va_fmt = if use_10bit && matches!(encoder, "vah265enc" | "vaav1enc") {
                "P010_10LE"
            } else {
                "NV12"
            };
            return format!(
                "{} ! \
                 vapostproc ! \
                 video/x-raw(memory:VAMemory),format={},width={},height={},framerate={}/1{}",
                rate_and_queue, va_fmt, width, height, fps, hdr_caps
            );
        }
        if matches!(encoder, "nvh264enc" | "nvh265enc" | "nvav1enc") && has_gl_preprocess() {
            let src_gl_caps = match source_dims {
                Some((sw, sh)) if needs_scale => {
                    format!(" ! video/x-raw(memory:GLMemory),width={},height={}", sw, sh)
                }
                _ => String::new(),
            };

            if use_10bit && matches!(encoder, "nvh265enc" | "nvav1enc") {
                if needs_scale {
                    return format!(
                        "{} ! \
                         glupload{} ! glcolorconvert ! glcolorscale ! \
                         video/x-raw(memory:GLMemory),format=RGBA,width={},height={},framerate={}/1 ! \
                         glcolorconvert ! \
                         video/x-raw(memory:GLMemory),format=RGB10A2_LE{}",
                        rate_and_queue, src_gl_caps, width, height, fps, hdr_caps
                    );
                }
                return format!(
                    "{} ! \
                     glupload ! glcolorconvert ! \
                     video/x-raw(memory:GLMemory),format=RGB10A2_LE,width={},height={},framerate={}/1{}",
                    rate_and_queue, width, height, fps, hdr_caps
                );
            }
            if !needs_scale {
                return format!(
                    "{} ! \
                     glupload ! glcolorconvert ! \
                     video/x-raw(memory:GLMemory),format=NV12,width={},height={},framerate={}/1",
                    rate_and_queue, width, height, fps
                );
            }
            return format!(
                "{} ! \
                 glupload{} ! glcolorconvert ! glcolorscale ! \
                 video/x-raw(memory:GLMemory),format=RGBA,width={},height={},framerate={}/1 ! \
                 glcolorconvert ! \
                 video/x-raw(memory:GLMemory),format=NV12",
                rate_and_queue, src_gl_caps, width, height, fps
            );
        }
    }

    let scale_stage = if needs_scale {
        " ! videoscale n-threads=4 method=1"
    } else {
        ""
    };
    format!(
        "{} ! \
         videoconvert n-threads=4{} ! \
         video/x-raw,format=NV12,width={},height={},framerate={}/1",
        rate_and_queue, scale_stage, width, height, fps
    )
}

fn build_parser_snippet(wire_codec: &str, use_10bit: bool) -> &'static str {
    if wire_codec == "av1" {
        "av1parse ! video/x-av1,stream-format=obu-stream,alignment=tu"
    } else if wire_codec == "h265" {
        if use_10bit {
            "h265parse config-interval=-1 ! video/x-h265,profile=main-10,stream-format=byte-stream,alignment=au"
        } else {
            "h265parse config-interval=-1 ! video/x-h265,profile=main,stream-format=byte-stream,alignment=au"
        }
    } else {
        "h264parse config-interval=-1 ! video/x-h264,profile=high,stream-format=byte-stream,alignment=au"
    }
}

#[allow(clippy::too_many_arguments)]
fn build_pipeline_description(
    node_id: u32,
    encoder_name: &str,
    wire_codec: &str,
    wire_audio_format: &str,
    width: u32,
    height: u32,
    source_dims: Option<(u32, u32)>,
    config: &StreamConfig,
    use_gpu_preprocess: bool,
    use_10bit: bool,
    use_hdr10: bool,
    with_audio: bool,
) -> String {
    let actual_10bit = use_10bit
        && use_gpu_preprocess
        && matches!(wire_codec, "h265" | "av1")
        && matches!(
            encoder_name,
            "nvh265enc" | "vah265enc" | "nvav1enc" | "vaav1enc"
        );

    let preprocess_snippet = build_video_preprocess_snippet(
        encoder_name,
        width,
        height,
        config.fps,
        use_gpu_preprocess,
        actual_10bit,
        use_hdr10 && actual_10bit,
        source_dims,
    );
    let enc_snippet = build_encoder_pipeline_snippet(
        encoder_name,
        config.bitrate_kbps,
        width,
        height,
        config.fps,
        config.mode,
    );
    let parser_snippet = build_parser_snippet(wire_codec, actual_10bit);

    // Leave pipewiresrc buffer pool negotiation at PipeWire defaults (forcing `min-buffers=4`
    // triggers ENOSPC on KWin/Wayland DMA-BUF streams and forces CPU fallback!).
    let (q1_bufs, q2_bufs) = match config.mode {
        StreamMode::Game => (2, 2),
        StreamMode::Smooth => (3, 2),
    };

    let video_branch = format!(
        "pipewiresrc name=pw_src path=\"{}\" do-timestamp=true keepalive-time=1000 ! \
         {} ! \
         queue max-size-buffers={} max-size-bytes=0 max-size-time=0 leaky=downstream ! \
         {} ! \
         {} ! \
         queue max-size-buffers={} max-size-bytes=0 max-size-time=0 ! \
         appsink name=video_sink sync=false drop=false max-buffers=4 emit-signals=false",
        node_id, preprocess_snippet, q1_bufs, enc_snippet, parser_snippet, q2_bufs
    );

    if with_audio {
        if wire_audio_format == "opus" {
            format!(
                "{}  pulsesrc name=audio_src buffer-time=20000 latency-time=10000 ! \
                 queue max-size-buffers=6 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
                 audioconvert ! audioresample ! \
                 audio/x-raw,format=S16LE,rate=48000,channels=2 ! \
                 opusenc audio-type=restricted-lowdelay frame-size=10 bitrate=160000 complexity=5 ! \
                 appsink name=audio_sink sync=false drop=true max-buffers=6 emit-signals=false",
                video_branch
            )
        } else {
            format!(
                "{}  pulsesrc name=audio_src buffer-time=20000 latency-time=10000 ! \
                 queue max-size-buffers=6 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
                 audioconvert ! audioresample ! \
                 audio/x-raw,format=S16LE,rate=48000,channels=2 ! \
                 appsink name=audio_sink sync=false drop=true max-buffers=6 emit-signals=false",
                video_branch
            )
        }
    } else {
        video_branch
    }
}

fn tune_tcp_socket_for_gaming(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));

    #[cfg(target_os = "linux")]
    unsafe {
        let fd = stream.as_raw_fd();

        let tos: libc::c_int = 0xB8;
        let _ = libc::setsockopt(
            fd,
            libc::IPPROTO_IP,
            libc::IP_TOS,
            &tos as *const _ as *const libc::c_void,
            std::mem::size_of_val(&tos) as libc::socklen_t,
        );

        // 1 MiB kernel send buffer fits large 1440p/4K IDR keyframes in a single send without extra-RTT
        // stalls, while still preventing Linux's multi-megabyte bufferbloat.
        let sndbuf: libc::c_int = 1024 * 1024;
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            &sndbuf as *const _ as *const libc::c_void,
            std::mem::size_of_val(&sndbuf) as libc::socklen_t,
        );

        const TCP_NOTSENT_LOWAT: libc::c_int = 25;
        let lowat: libc::c_int = 256 * 1024;
        let _ = libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            TCP_NOTSENT_LOWAT,
            &lowat as *const _ as *const libc::c_void,
            std::mem::size_of_val(&lowat) as libc::socklen_t,
        );
    }
}

fn query_tcp_outq_bytes(fd: i32) -> u32 {
    #[cfg(target_os = "linux")]
    unsafe {
        let mut outq: libc::c_int = 0;
        if libc::ioctl(fd, libc::TIOCOUTQ, &mut outq) == 0 && outq > 0 {
            return outq as u32;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = fd;
    0
}

fn apply_encoder_bitrate(
    enc: &gst::Element,
    encoder_name: &str,
    bitrate_kbps: u32,
    mode: StreamMode,
) {
    let bitrate_kbps = bitrate_kbps.max(1);
    if enc.find_property("bitrate").is_some() {
        enc.set_property("bitrate", bitrate_kbps);
    }
    let vbv_kbps = compute_vbv_kbps(encoder_name, bitrate_kbps, mode);
    if matches!(encoder_name, "nvh264enc" | "nvh265enc" | "nvav1enc") {
        if enc.find_property("vbv-buffer-size").is_some() {
            enc.set_property("vbv-buffer-size", vbv_kbps);
        }
    } else if matches!(encoder_name, "vah264enc" | "vah265enc" | "vaav1enc")
        && enc.find_property("cpb-size").is_some()
    {
        enc.set_property("cpb-size", vbv_kbps);
    }
}

fn send_force_key_unit(enc: &gst::Element) {
    let structure = gst::Structure::builder("GstForceKeyUnit")
        .field("all-headers", true)
        .build();
    let event = gst::event::CustomDownstream::new(structure);
    if let Some(sink_pad) = enc.static_pad("sink") {
        let ok = sink_pad.send_event(event);
        log::info!("Sent GstForceKeyUnit to encoder (accepted={})", ok);
    }
}

pub fn start_streaming(config: StreamConfig) -> ActiveStream {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let finished_flag = Arc::new(AtomicBool::new(false));
    let live_bitrate_kbps = Arc::new(AtomicU32::new(config.bitrate_kbps));
    let audio_pipeline_enabled = config.audio_enabled;
    let live_audio_enabled = Arc::new(AtomicBool::new(config.audio_enabled));
    let live_abr_enabled = Arc::new(AtomicBool::new(config.adaptive_bitrate));
    let stats = Arc::new(Mutex::new(StreamStats {
        state: StreamState::WaitingForScreenSelection,
        effective_bitrate_kbps: config.bitrate_kbps,
        ..Default::default()
    }));

    let stop_clone = stop_flag.clone();
    let finished_clone = finished_flag.clone();
    let bitrate_clone = live_bitrate_kbps.clone();
    let audio_clone = live_audio_enabled.clone();
    let abr_clone = live_abr_enabled.clone();
    let stats_clone = stats.clone();

    let worker_handle = thread::spawn(move || {
        let res = run_stream_session(
            config,
            stop_clone.clone(),
            bitrate_clone,
            audio_clone,
            abr_clone,
            stats_clone.clone(),
        );
        stop_clone.store(true, Ordering::SeqCst);
        if let Err(e) = res {
            log::error!("Streaming error: {}", e);
            if let Ok(mut s) = stats_clone.lock() {
                s.state = StreamState::Error;
                s.last_error = Some(e);
            }
        } else if let Ok(mut s) = stats_clone.lock() {
            s.state = StreamState::Stopped;
        }
        finished_clone.store(true, Ordering::SeqCst);
    });

    ActiveStream {
        stop_flag,
        finished_flag,
        live_bitrate_kbps,
        live_audio_enabled,
        audio_pipeline_enabled,
        live_abr_enabled,
        worker_handle: Mutex::new(Some(worker_handle)),
        stats,
    }
}

impl Drop for ActiveStream {
    fn drop(&mut self) {
        self.stop();
    }
}

fn set_state(stats: &Arc<Mutex<StreamStats>>, state: StreamState) {
    if let Ok(mut s) = stats.lock() {
        s.state = state;
    }
}

fn drain_bus_error(pipeline: &gst::Pipeline) -> Option<String> {
    let bus = pipeline.bus()?;
    while let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(50)) {
        if let gst::MessageView::Error(err) = msg.view() {
            let src = err
                .src()
                .map(|s| s.path_string().to_string())
                .unwrap_or_else(|| "unknown".to_string());
            return Some(format!(
                "[{}] {} ({})",
                src,
                err.error(),
                err.debug().unwrap_or_default()
            ));
        }
    }
    None
}

struct ConnectedSession {
    writer_stream: TcpStream,
    reader: BufReader<TcpStream>,
    udp_port: Option<u16>,
    session_key: Option<[u8; 32]>,
}

#[allow(clippy::too_many_arguments)]
fn connect_and_handshake(
    config: &StreamConfig,
    width: u32,
    height: u32,
    wire_codec: &str,
    wire_audio_format: &str,
    actual_audio_enabled: bool,
    want_hdr: bool,
    sender_name: &str,
) -> Result<ConnectedSession, StreamError> {
    let raw_ip = config
        .target_ip
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    let ip: IpAddr = raw_ip
        .parse()
        .map_err(|e: std::net::AddrParseError| StreamError::InvalidAddress(e.to_string()))?;
    let sock_addr = SocketAddr::new(ip, config.target_port);
    let addr = sock_addr.to_string();
    let stream = TcpStream::connect_timeout(&sock_addr, Duration::from_secs(5)).map_err(|e| {
        StreamError::ConnectFailed {
            addr: addr.clone(),
            detail: e.to_string(),
        }
    })?;
    tune_tcp_socket_for_gaming(&stream);

    let transport_str = match config.transport {
        TransportChoice::Udp => "udp",
        TransportChoice::Tcp => "tcp",
    };

    let pin_opt = config
        .pin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    // Always send an ephemeral X25519 pubkey + nonce so PIN authentication never sends the PIN in plaintext.
    let (mut client_sk, client_pk) =
        x25519_keypair().map_err(|e| StreamError::Internal(format!("CSPRNG failed: {}", e)))?;
    let client_nonce_hex = generate_random_nonce_hex()
        .map_err(|e| StreamError::Internal(format!("CSPRNG failed: {}", e)))?;
    let client_nonce = decode_hex(&client_nonce_hex)
        .ok_or_else(|| StreamError::Internal("Invalid client nonce".to_string()))?;

    let handshake = StartHandshake {
        msg_type: "start".to_string(),
        version: PROTOCOL_VERSION,
        width,
        height,
        fps: config.fps,
        video_codec: wire_codec.to_string(),
        low_latency: config.mode == StreamMode::Game,
        transport: transport_str.to_string(),
        feedback: true,
        diag_log: config.diag_log,
        hdr: want_hdr,
        encrypt: config.encrypt,
        enc_nonce: Some(client_nonce_hex),
        enc_pubkey: Some(encode_hex(&client_pk)),
        benchmark: false,
        audio_enabled: actual_audio_enabled,
        audio_sample_rate: 48000,
        audio_channels: 2,
        audio_format: wire_audio_format.to_string(),
        sender_name: sender_name.to_string(),
        sender_id: config.sender_id.clone(),
        pin: None,
    };

    let mut writer_stream = stream
        .try_clone()
        .map_err(|e| StreamError::Internal(e.to_string()))?;
    let handshake_json =
        serde_json::to_string(&handshake).map_err(|e| StreamError::Internal(e.to_string()))?;
    let handshake_line = format!("{}\n", handshake_json);
    writer_stream
        .write_all(handshake_line.as_bytes())
        .map_err(|e| StreamError::Internal(e.to_string()))?;
    writer_stream
        .flush()
        .map_err(|e| StreamError::Internal(e.to_string()))?;

    let mut reader = BufReader::new(stream);
    let reply_line = read_bounded_line(&mut reader, MAX_HANDSHAKE_LINE_SIZE)
        .map_err(|e| StreamError::TvNoResponse(e.to_string()))?;
    let mut reply: HandshakeReply = serde_json::from_str(reply_line.trim())
        .map_err(|e| StreamError::TvInvalidResponse(e.to_string()))?;

    let mut auth_secret_used: Vec<u8> = Vec::new();
    let mut cached_shared: Option<[u8; 32]> = None;
    let mut cached_s_nonce: Option<Vec<u8>> = None;

    if reply.msg_type == "auth_challenge" {
        let s_pk: [u8; 32] = reply
            .enc_pubkey
            .as_deref()
            .and_then(decode_hex)
            .and_then(|v| v.try_into().ok())
            .ok_or_else(|| {
                StreamError::TvInvalidResponse("Missing/invalid server enc_pubkey".to_string())
            })?;
        let s_nonce = reply
            .enc_nonce
            .as_deref()
            .and_then(decode_hex)
            .filter(|v| v.len() >= 8)
            .ok_or_else(|| {
                StreamError::TvInvalidResponse("Missing/invalid server enc_nonce".to_string())
            })?;
        let shared = x25519(&client_sk, &s_pk).ok_or_else(|| {
            StreamError::TvInvalidResponse("Invalid X25519 server key".to_string())
        })?;

        let peer_device_id = reply.device_id.clone();
        // Prefer a user-entered PIN (explicit re-pair) if provided, else stored per-TV pair_token.
        let secret = if let Some(ref p) = pin_opt {
            p.clone()
        } else if let Some(tok) =
            crate::settings::get_pair_token_for(peer_device_id.as_deref(), &config.target_ip)
        {
            tok
        } else {
            zeroize(&mut client_sk);
            return Err(StreamError::PinRequired(reply.reason));
        };
        let proof = compute_auth_proof(
            &shared,
            &client_pk,
            &s_pk,
            &client_nonce,
            &s_nonce,
            secret.as_bytes(),
        );
        auth_secret_used = secret.into_bytes();
        cached_shared = Some(shared);
        cached_s_nonce = Some(s_nonce);

        let auth_resp = AuthResponse {
            msg_type: "auth_response".to_string(),
            auth_proof: encode_hex(&proof),
            sender_id: config.sender_id.clone(),
        };
        let resp_line = format!(
            "{}\n",
            serde_json::to_string(&auth_resp).map_err(|e| StreamError::Internal(e.to_string()))?
        );
        writer_stream
            .write_all(resp_line.as_bytes())
            .and_then(|_| writer_stream.flush())
            .map_err(|e| StreamError::Internal(e.to_string()))?;

        let reply2 = read_bounded_line(&mut reader, MAX_HANDSHAKE_LINE_SIZE)
            .map_err(|e| StreamError::TvNoResponse(e.to_string()))?;
        reply = serde_json::from_str(reply2.trim())
            .map_err(|e| StreamError::TvInvalidResponse(e.to_string()))?;
    }

    if reply.msg_type == "pin_required" {
        zeroize(&mut client_sk);
        zeroize(&mut auth_secret_used);
        if let Some(ref mut sh) = cached_shared {
            zeroize(sh);
        }
        return Err(StreamError::PinRequired(reply.reason));
    }
    if reply.msg_type != "ok" {
        zeroize(&mut client_sk);
        zeroize(&mut auth_secret_used);
        if let Some(ref mut sh) = cached_shared {
            zeroize(sh);
        }
        return Err(StreamError::TvRejected(reply.reason));
    }

    let session_key = if config.encrypt {
        if !reply.encrypted {
            zeroize(&mut client_sk);
            zeroize(&mut auth_secret_used);
            return Err(StreamError::TvRejected(Some(
                "TV receiver does not support encrypted streaming (update LocalCast TV)"
                    .to_string(),
            )));
        }
        let s_nonce = match cached_s_nonce {
            Some(n) => n,
            None => reply
                .enc_nonce
                .as_deref()
                .and_then(decode_hex)
                .filter(|v| v.len() >= 8)
                .ok_or_else(|| {
                    StreamError::TvInvalidResponse("Missing/invalid server enc_nonce".to_string())
                })?,
        };
        let mut shared = match cached_shared {
            Some(sh) => sh,
            None => {
                let s_pk: [u8; 32] = reply
                    .enc_pubkey
                    .as_deref()
                    .and_then(decode_hex)
                    .and_then(|v| v.try_into().ok())
                    .ok_or_else(|| {
                        StreamError::TvInvalidResponse(
                            "Missing/invalid server enc_pubkey".to_string(),
                        )
                    })?;
                x25519(&client_sk, &s_pk).ok_or_else(|| {
                    StreamError::TvInvalidResponse("Invalid X25519 server key".to_string())
                })?
            }
        };
        let key = derive_session_key_v2(&shared, &auth_secret_used, &client_nonce, &s_nonce);
        zeroize(&mut shared);

        // Decrypt & store any newly issued pairing token encrypted under the fresh session key.
        if let Some(ref tok_enc_hex) = reply.pair_token_enc {
            if let Some(tok_enc) = decode_hex(tok_enc_hex) {
                let mut pt_nonce = [0u8; 12];
                pt_nonce[0] = 0x04;
                if let Some(tok_bytes) =
                    chacha20_poly1305_decrypt(&key, &pt_nonce, b"LocalCast-PairToken-v2", &tok_enc)
                {
                    if let Ok(tok_str) = String::from_utf8(tok_bytes) {
                        crate::settings::save_pair_token_for(
                            reply.device_id.as_deref(),
                            &config.target_ip,
                            &tok_str,
                        );
                    }
                }
            }
        }
        Some(key)
    } else {
        None
    };
    zeroize(&mut client_sk);
    zeroize(&mut auth_secret_used);

    Ok(ConnectedSession {
        writer_stream,
        reader,
        udp_port: reply.udp_port,
        session_key,
    })
}

struct LaunchedPipeline {
    pipeline: gst::Pipeline,
    video_sink: gst_app::AppSink,
    audio_sink: Option<gst_app::AppSink>,
    first_sample: Option<gst::Sample>,
    gpu_zero_copy: bool,
    color_10bit: bool,
    hdr10: bool,
}

#[allow(clippy::too_many_arguments)]
fn launch_and_probe_pipeline(
    portal_cast: &crate::portal::PortalScreenCast,
    audio_monitor: &Option<String>,
    encoder_name: &str,
    wire_codec: &str,
    wire_audio_format: &str,
    width: u32,
    height: u32,
    config: &StreamConfig,
    use_gpu_preprocess: bool,
    use_10bit: bool,
    use_hdr10: bool,
    conn_stop: &Arc<AtomicBool>,
) -> Result<LaunchedPipeline, StreamError> {
    let actual_10bit = use_10bit
        && use_gpu_preprocess
        && matches!(wire_codec, "h265" | "av1")
        && matches!(
            encoder_name,
            "nvh265enc" | "vah265enc" | "nvav1enc" | "vaav1enc"
        );
    let actual_hdr10 = use_hdr10 && actual_10bit;

    let source_dims = match (portal_cast.width, portal_cast.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
        _ => None,
    };
    let desc = build_pipeline_description(
        portal_cast.node_id,
        encoder_name,
        wire_codec,
        wire_audio_format,
        width,
        height,
        source_dims,
        config,
        use_gpu_preprocess,
        actual_10bit,
        actual_hdr10,
        audio_monitor.is_some(),
    );
    log::info!(
        "Starting GStreamer pipeline (gpu_zero_copy={}, 10bit={}, hdr10={}, audio={}): {}",
        use_gpu_preprocess,
        actual_10bit,
        actual_hdr10,
        wire_audio_format,
        desc
    );

    let pipeline = gst::parse::launch(&desc)
        .map_err(|e| StreamError::PipelineCreateFailed(e.to_string()))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| StreamError::Internal("Pipeline downcast failed".to_string()))?;

    let pw_src = pipeline
        .by_name("pw_src")
        .ok_or_else(|| StreamError::Internal("pw_src element not found".to_string()))?;
    // `pipewiresrc` duplicates the FD internally without taking ownership; `portal_cast.pipewire_fd`
    // outlives this pipeline (we always transition to `Null` before `portal_cast` closes).
    pw_src.set_property("fd", portal_cast.pipewire_fd.as_raw_fd());

    if let Some(ref mon) = audio_monitor {
        if let Some(audio_src) = pipeline.by_name("audio_src") {
            audio_src.set_property("device", mon.as_str());
        }
    }

    let video_sink = pipeline
        .by_name("video_sink")
        .ok_or_else(|| StreamError::Internal("video_sink element not found".to_string()))?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| StreamError::Internal("video_sink is not an AppSink".to_string()))?;

    let audio_sink = pipeline
        .by_name("audio_sink")
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok());

    if let Err(err) = pipeline.set_state(gst::State::Playing) {
        let detail = drain_bus_error(&pipeline).unwrap_or_else(|| format!("{}", err));
        let _ = pipeline.set_state(gst::State::Null);
        return Err(StreamError::PipelineStartFailed(detail));
    }

    if use_gpu_preprocess {
        let bus = pipeline.bus();
        let probe_deadline = Instant::now() + Duration::from_millis(2500);
        while !conn_stop.load(Ordering::SeqCst) && Instant::now() < probe_deadline {
            if let Some(sample) = video_sink.try_pull_sample(gst::ClockTime::from_mseconds(50)) {
                return Ok(LaunchedPipeline {
                    pipeline,
                    video_sink,
                    audio_sink,
                    first_sample: Some(sample),
                    gpu_zero_copy: true,
                    color_10bit: actual_10bit,
                    hdr10: actual_hdr10,
                });
            }
            if let Some(ref b) = bus {
                while let Some(msg) = b.pop() {
                    if let gst::MessageView::Error(err) = msg.view() {
                        let detail = format!(
                            "[{}] {} ({})",
                            err.src()
                                .map(|s| s.path_string().to_string())
                                .unwrap_or_else(|| "unknown".into()),
                            err.error(),
                            err.debug().unwrap_or_default()
                        );
                        let _ = pipeline.set_state(gst::State::Null);
                        return Err(StreamError::PipelineStartFailed(detail));
                    }
                }
            }
        }
        if !conn_stop.load(Ordering::SeqCst) {
            let _ = pipeline.set_state(gst::State::Null);
            return Err(StreamError::PipelineStartFailed(
                "GPU pipeline probe timed out waiting for first frame".to_string(),
            ));
        }
    }

    Ok(LaunchedPipeline {
        pipeline,
        video_sink,
        audio_sink,
        first_sample: None,
        gpu_zero_copy: use_gpu_preprocess,
        color_10bit: actual_10bit,
        hdr10: actual_hdr10,
    })
}

enum OutboundPacket {
    Video {
        pts_us: u64,
        data: gst::buffer::MappedBuffer<gst::buffer::Readable>,
    },
    Audio {
        pts_us: u64,
        data: gst::buffer::MappedBuffer<gst::buffer::Readable>,
    },
    Rumble(RumblePacket),
    Ping {
        sent_us: u64,
    },
    Stop,
}

#[derive(Default)]
struct FeedbackState {
    keyframe_requested: AtomicBool,
    tv_stopped_cleanly: AtomicBool,
    connection_lost: AtomicBool,
    active_gamepads: AtomicU32,
    remote_input_active: AtomicBool,
    uinput_warning: Mutex<Option<String>>,
    tv_render_fps_x10: AtomicU32,
    tv_decode_us_avg: AtomicU32,
    tv_dropped_frames: AtomicU32,
    tv_queue_depth: AtomicU32,
    has_tv_stats: AtomicBool,
    rtt_us_ema: AtomicU64,
    has_rtt: AtomicBool,
    last_pong_us: AtomicU64,
}

enum ConnectionExit {
    CleanStop,
    Disconnected(StreamError),
    FallbackToX264(StreamError),
    Fatal(StreamError),
}

fn sleep_interruptible(duration: Duration, stop_flag: &Arc<AtomicBool>) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if stop_flag.load(Ordering::SeqCst) {
            return true;
        }
        thread::sleep(Duration::from_millis(80));
    }
    stop_flag.load(Ordering::SeqCst)
}

fn run_stream_session(
    mut config: StreamConfig,
    stop_flag: Arc<AtomicBool>,
    live_bitrate_kbps: Arc<AtomicU32>,
    live_audio_enabled: Arc<AtomicBool>,
    live_abr_enabled: Arc<AtomicBool>,
    stats: Arc<Mutex<StreamStats>>,
) -> Result<(), StreamError> {
    let rt = shared_tokio_rt();

    let diag = DiagLogger::create_if_enabled(config.diag_log);
    if let Some(ref d) = diag {
        if let Ok(mut s) = stats.lock() {
            s.diag_log_path = Some(d.path_str());
        }
        d.log_line(
            "SESSION_INIT",
            &format!(
                "target={}:{} ({}) mode={:?} transport={:?} codec={:?} enc={:?} audio={:?} fps={} bitrate={}kbps abr={} 10bit={}",
                config.target_ip,
                config.target_port,
                config.target_name,
                config.mode,
                config.transport,
                config.codec,
                config.encoder,
                config.audio_codec,
                config.fps,
                config.bitrate_kbps,
                config.adaptive_bitrate,
                config.color_10bit
            ),
        );
    }

    let virtual_display_guard =
        VirtualDisplayGuard::prepare(config.virtual_display, config.target_dims, config.fps);

    let portal_cast = rt.block_on(request_screen_cast(
        config.portal_restore_token.as_deref(),
        config.remember_screen,
        config.virtual_display,
    ))?;
    if let Some(ref d) = diag {
        d.log_line(
            "PORTAL",
            &format!(
                "node_id={} native_size={:?}x{:?} restored_token={} virtual={}",
                portal_cast.node_id,
                portal_cast.width,
                portal_cast.height,
                portal_cast.restore_token.is_some(),
                config.virtual_display
            ),
        );
    }

    // Publish Wayland restore_token so the GUI can persist it for 1-click future casts
    if config.remember_screen {
        if let Some(ref tok) = portal_cast.restore_token {
            if let Ok(mut s) = stats.lock() {
                s.new_restore_token = Some(tok.clone());
            }
        }
    }

    // Only touch PipeWire/PulseAudio sinks when audio is actually enabled!
    // (Prevents muting PC speakers or spawning pulsesrc/opusenc when audio is OFF.)
    let audio_guard = if config.audio_enabled {
        AudioCaptureGuard::prepare(
            config.mute_pc_while_casting,
            config.audio_app_filter.as_deref(),
        )
    } else {
        AudioCaptureGuard::disabled()
    };

    let mut attempt = 0u32;
    let session_result = loop {
        if stop_flag.load(Ordering::SeqCst) {
            break Ok(());
        }
        let conn_started = Instant::now();
        match run_single_connection(
            &config,
            &stop_flag,
            &live_bitrate_kbps,
            &live_audio_enabled,
            &live_abr_enabled,
            &stats,
            &portal_cast,
            &audio_guard.monitor_source,
            &diag,
            attempt > 0,
        ) {
            ConnectionExit::CleanStop => break Ok(()),
            ConnectionExit::Fatal(err) => break Err(err),
            ConnectionExit::FallbackToX264(err) => {
                if config.encoder == EncoderChoice::X264 || stop_flag.load(Ordering::SeqCst) {
                    break Err(err);
                }
                log::warn!(
                    "Hardware encoder failed ({}); falling back to CPU x264enc (H.264 8-bit)",
                    err
                );
                config.encoder = EncoderChoice::X264;
                config.codec = CodecChoice::H264;
                config.color_10bit = false;
                config.hdr10 = false;
                continue;
            }
            ConnectionExit::Disconnected(err) => {
                if !config.auto_reconnect || stop_flag.load(Ordering::SeqCst) {
                    break Err(err);
                }
                if conn_started.elapsed() >= Duration::from_secs(15) {
                    attempt = 0;
                }
                attempt += 1;
                if attempt > MAX_RECONNECT_ATTEMPTS {
                    break Err(err);
                }
                let backoff_secs = 2u64
                    .saturating_mul(1u64 << attempt.saturating_sub(1).min(3))
                    .min(16);
                let addr = format!("{}:{}", config.target_ip, config.target_port);
                log::warn!(
                    "Connection dropped ({}); auto-reconnecting ({}/{}) in {}s",
                    err,
                    attempt,
                    MAX_RECONNECT_ATTEMPTS,
                    backoff_secs
                );
                set_state(
                    &stats,
                    StreamState::Reconnecting {
                        addr,
                        attempt,
                        max_attempts: MAX_RECONNECT_ATTEMPTS,
                    },
                );
                if sleep_interruptible(Duration::from_secs(backoff_secs), &stop_flag) {
                    break Ok(());
                }
            }
        }
    };

    drop(audio_guard);
    rt.block_on(portal_cast.close());
    drop(virtual_display_guard);
    session_result
}

#[allow(clippy::too_many_arguments)]
fn run_single_connection(
    config: &StreamConfig,
    session_stop: &Arc<AtomicBool>,
    live_bitrate_kbps: &Arc<AtomicU32>,
    live_audio_enabled: &Arc<AtomicBool>,
    live_abr_enabled: &Arc<AtomicBool>,
    stats: &Arc<Mutex<StreamStats>>,
    portal_cast: &crate::portal::PortalScreenCast,
    audio_monitor: &Option<String>,
    diag: &Option<Arc<DiagLogger>>,
    is_reconnect: bool,
) -> ConnectionExit {
    if session_stop.load(Ordering::SeqCst) {
        return ConnectionExit::CleanStop;
    }

    let (width, height) =
        resolve_stream_dimensions(config.target_dims, (portal_cast.width, portal_cast.height));
    let (mut encoder_name, mut wire_codec) = resolve_encoder_and_codec(
        config.encoder,
        config.codec,
        config.target_supports_h265,
        config.target_supports_av1,
    );
    let mut wire_audio_format =
        resolve_audio_format(config.audio_codec, config.target_supports_opus);
    let mut want_hdr = config.hdr10
        && matches!(wire_codec, "h265" | "av1")
        && (config.target_supports_hdr10 || config.target_supports_h265_10bit);

    let addr = format!("{}:{}", config.target_ip, config.target_port);
    if !is_reconnect {
        set_state(stats, StreamState::Connecting { addr });
    }

    let sender_name = hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "Linux".to_string());

    let actual_audio_enabled = config.audio_enabled && audio_monitor.is_some();

    let mut session = None;
    for _attempt in 0..4 {
        if session_stop.load(Ordering::SeqCst) {
            return ConnectionExit::CleanStop;
        }
        match connect_and_handshake(
            config,
            width,
            height,
            wire_codec,
            wire_audio_format,
            actual_audio_enabled,
            want_hdr,
            &sender_name,
        ) {
            Ok(s) => {
                session = Some(s);
                break;
            }
            Err(StreamError::PinRequired(reason)) => {
                return ConnectionExit::Fatal(StreamError::PinRequired(reason));
            }
            Err(StreamError::InvalidAddress(e)) => {
                return ConnectionExit::Fatal(StreamError::InvalidAddress(e));
            }
            Err(StreamError::TvRejected(ref reason)) => {
                let reason_lower = reason.as_deref().unwrap_or("").to_lowercase();
                if reason_lower.contains("encrypt")
                    || reason_lower.contains("pin")
                    || reason_lower.contains("busy")
                    || reason_lower.contains("already")
                    || reason_lower.contains("declined")
                    || reason_lower.contains("denied")
                {
                    return ConnectionExit::Fatal(StreamError::TvRejected(reason.clone()));
                }
                if wire_audio_format == "opus" && reason_lower.contains("audio") {
                    log::warn!("TV rejected Opus audio ({:?}); falling back to PCM", reason);
                    wire_audio_format = "pcm_s16le";
                    continue;
                }
                if wire_codec == "av1" {
                    log::warn!(
                        "TV rejected AV1 ({:?}); falling back to H.265/H.264",
                        reason
                    );
                    let (fb_enc, fb_codec) = resolve_encoder_and_codec(
                        config.encoder,
                        if config.target_supports_h265 {
                            CodecChoice::H265
                        } else {
                            CodecChoice::H264
                        },
                        config.target_supports_h265,
                        false,
                    );
                    encoder_name = fb_enc;
                    wire_codec = fb_codec;
                    if wire_codec == "h264" {
                        want_hdr = false;
                    }
                    continue;
                }
                if wire_codec == "h265" {
                    log::warn!("TV rejected H.265 ({:?}); falling back to H.264", reason);
                    let (fb_enc, fb_codec) =
                        resolve_encoder_and_codec(config.encoder, CodecChoice::H264, false, false);
                    encoder_name = fb_enc;
                    wire_codec = fb_codec;
                    want_hdr = false;
                    continue;
                }
                if wire_audio_format == "opus" {
                    log::warn!(
                        "TV rejected handshake ({:?}); retrying with PCM audio",
                        reason
                    );
                    wire_audio_format = "pcm_s16le";
                    continue;
                }
                return ConnectionExit::Fatal(StreamError::TvRejected(reason.clone()));
            }
            Err(e) => return ConnectionExit::Disconnected(e),
        }
    }
    let ConnectedSession {
        mut writer_stream,
        reader,
        udp_port,
        session_key,
    } = match session {
        Some(s) => s,
        None => {
            return ConnectionExit::Disconnected(StreamError::Internal(
                "Handshake failed".to_string(),
            ))
        }
    };

    let is_encrypted = session_key.is_some();
    let mut tx_cipher = session_key.map(StreamCipher::for_sender);
    let mut rx_cipher = session_key.map(StreamCipher::for_sender);

    // Per-connection stop flag (distinct from session_stop so auto-reconnect can restart cleanly!)
    let conn_stop = Arc::new(AtomicBool::new(false));

    let mut udp_sender: Option<UdpFecSender> = None;
    if let Some(port) = udp_port {
        if let Ok(ip) = config.target_ip.parse::<IpAddr>() {
            match UdpFecSender::connect(SocketAddr::new(ip, port), session_key) {
                Ok(s) => {
                    log::info!(
                        "Hybrid UDP+FEC video transport active -> {}:{} (encrypted={})",
                        ip,
                        port,
                        is_encrypted
                    );
                    udp_sender = Some(s);
                }
                Err(e) => {
                    log::warn!("Failed to open UDP video socket ({}); using TCP", e);
                }
            }
        }
    }
    let active_transport = if udp_sender.is_some() {
        "UDP+FEC"
    } else {
        "TCP"
    };

    // Build & start GStreamer Pipeline with progressive fallbacks
    let want_10bit = (config.color_10bit || want_hdr)
        && matches!(wire_codec, "h265" | "av1")
        && matches!(
            encoder_name,
            "nvh265enc" | "vah265enc" | "nvav1enc" | "vaav1enc"
        )
        && (config.target_supports_h265_10bit
            || config.target_supports_hdr10
            || config.codec == CodecChoice::H265
            || config.codec == CodecChoice::Av1);
    let try_gpu = supports_gpu_preprocess(encoder_name);

    let mut attempts: Vec<(bool, bool, bool)> = Vec::new();
    if try_gpu {
        if want_hdr && want_10bit {
            attempts.push((true, true, true));
        }
        if want_10bit {
            attempts.push((true, true, false));
        }
        attempts.push((true, false, false));
    }
    attempts.push((false, false, false));

    let mut launched_opt: Option<LaunchedPipeline> = None;
    let mut last_err: Option<StreamError> = None;
    for (use_gpu, use_10bit, use_hdr) in attempts {
        if session_stop.load(Ordering::SeqCst) {
            return ConnectionExit::CleanStop;
        }
        match launch_and_probe_pipeline(
            portal_cast,
            audio_monitor,
            encoder_name,
            wire_codec,
            wire_audio_format,
            width,
            height,
            config,
            use_gpu,
            use_10bit,
            use_hdr,
            session_stop,
        ) {
            Ok(lp) => {
                launched_opt = Some(lp);
                break;
            }
            Err(e) => {
                if let Some(ref d) = diag {
                    d.log_line(
                        "PC_PIPELINE_FALLBACK",
                        &format!(
                            "gpu={} 10bit={} hdr={} err={}",
                            use_gpu, use_10bit, use_hdr, e
                        ),
                    );
                }
                log::warn!(
                    "Pipeline attempt (gpu={}, 10bit={}, hdr={}) failed: {}",
                    use_gpu,
                    use_10bit,
                    use_hdr,
                    e
                );
                last_err = Some(e);
            }
        }
    }

    let LaunchedPipeline {
        pipeline,
        video_sink,
        audio_sink,
        mut first_sample,
        gpu_zero_copy,
        color_10bit,
        hdr10,
    } = match launched_opt {
        Some(lp) => lp,
        None => {
            let _ = write_frame_maybe_encrypted(
                &mut writer_stream,
                FRAME_TYPE_STOP,
                0,
                &[],
                tx_cipher.as_mut(),
            );
            let _ = writer_stream.flush();
            let err = last_err.unwrap_or_else(|| {
                StreamError::Internal("Failed to start GStreamer pipeline".to_string())
            });
            if encoder_name != "x264enc" && config.encoder != EncoderChoice::X264 {
                return ConnectionExit::FallbackToX264(err);
            }
            return ConnectionExit::Fatal(err);
        }
    };

    if let Ok(mut s) = stats.lock() {
        s.active_encoder = encoder_name.to_string();
        s.active_codec = if hdr10 {
            format!("{} HDR10", wire_codec.to_uppercase())
        } else if color_10bit {
            format!("{} 10b", wire_codec.to_uppercase())
        } else {
            wire_codec.to_uppercase()
        };
        s.active_transport = active_transport.to_string();
        s.active_audio_codec = if actual_audio_enabled {
            if wire_audio_format == "opus" {
                "Opus".to_string()
            } else {
                "PCM".to_string()
            }
        } else {
            "Off".to_string()
        };
        s.active_width = width;
        s.active_height = height;
        s.color_10bit = color_10bit;
        s.hdr10 = hdr10;
        s.encrypted = is_encrypted;
        s.gpu_zero_copy = gpu_zero_copy;
        s.effective_bitrate_kbps = live_bitrate_kbps.load(Ordering::Relaxed);
        s.abr_throttled = false;
        s.state = StreamState::Streaming {
            target_name: config.target_name.clone(),
            encoder: encoder_name.to_string(),
        };
    }

    if let Some(ref d) = diag {
        let source_dims = match (portal_cast.width, portal_cast.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
            _ => None,
        };
        let desc = build_pipeline_description(
            portal_cast.node_id,
            encoder_name,
            wire_codec,
            wire_audio_format,
            width,
            height,
            source_dims,
            config,
            gpu_zero_copy,
            color_10bit,
            hdr10,
            audio_monitor.is_some(),
        );
        d.log_line(
            "PC_STARTED",
            &format!(
                "dims={}x{}@{} enc={} codec={} 10bit={} hdr10={} enc_aead={} gpu_zero_copy={} transport={} audio={} udp_port={:?}",
                width, height, config.fps, encoder_name, wire_codec, color_10bit, hdr10, is_encrypted, gpu_zero_copy,
                active_transport, wire_audio_format, udp_port
            ),
        );
        d.log_line("PC_PIPELINE", &desc);
        d.flush();
    }

    // Dedicated Network Writer Thread (created before feedback thread so feedback can send rumble!)
    let raw_tcp_fd = writer_stream.as_raw_fd();
    let (tx, rx) = mpsc::sync_channel::<OutboundPacket>(16);
    let bytes_counter = Arc::new(AtomicU64::new(0));
    let video_counter = Arc::new(AtomicU64::new(0));
    let audio_counter = Arc::new(AtomicU64::new(0));
    let pending_video = Arc::new(AtomicU32::new(0));
    let max_write_ms_window = Arc::new(AtomicU32::new(0));
    let last_outq_bytes = Arc::new(AtomicU32::new(0));

    // Reverse Feedback, Multi-Gamepad (+ Rumble), & Remote Mouse/Keyboard Reader Thread (TV -> PC)
    let start_instant = Instant::now();
    let feedback = Arc::new(FeedbackState::default());
    let fb_conn_stop = conn_stop.clone();
    let fb_sess_stop = session_stop.clone();
    let fb_state = feedback.clone();
    let fb_diag = diag.clone();
    let fb_tx = tx.clone();
    let gamepad_enabled = config.gamepad_enabled;
    let remote_input_enabled = config.remote_input_enabled;
    let fb_handle = thread::spawn(move || {
        let _ = reader
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(25)));
        let mut reader = reader;
        let mut frame_reader = IncrementalFrameReader::new();
        let mut gamepad_mgr = GamepadManager::new();
        let mut remote_input: Option<VirtualRemoteInput> = None;
        let mut remote_input_failed = false;

        while !fb_conn_stop.load(Ordering::SeqCst) && !fb_sess_stop.load(Ordering::SeqCst) {
            // Poll Linux game force-feedback (rumble) events and forward to Android TV controllers
            if gamepad_enabled && gamepad_mgr.active_count() > 0 {
                for rumble in gamepad_mgr.poll_all_rumble() {
                    let _ = fb_tx.try_send(OutboundPacket::Rumble(rumble));
                }
            }

            match frame_reader.read_next(&mut reader, rx_cipher.as_mut()) {
                Ok((ftype, pts_us, payload)) => match ftype {
                    FRAME_TYPE_KEYFRAME_REQ => {
                        if let Some(ref d) = fb_diag {
                            d.log_line("PC_EVENT", "TV_KEYFRAME_REQ_RECEIVED");
                        }
                        fb_state.keyframe_requested.store(true, Ordering::SeqCst);
                    }
                    FRAME_TYPE_DIAG => {
                        if let Some(ref d) = fb_diag {
                            if let Ok(line) = std::str::from_utf8(&payload) {
                                d.log_line("TV", line);
                            }
                        }
                    }
                    FRAME_TYPE_STATS => {
                        if let Some(tel) = ReceiverTelemetry::decode(&payload) {
                            fb_state
                                .tv_render_fps_x10
                                .store(tel.render_fps_x10 as u32, Ordering::Relaxed);
                            fb_state
                                .tv_decode_us_avg
                                .store(tel.decode_us_avg, Ordering::Relaxed);
                            fb_state
                                .tv_dropped_frames
                                .store(tel.dropped_frames, Ordering::Relaxed);
                            fb_state
                                .tv_queue_depth
                                .store(tel.queue_depth as u32, Ordering::Relaxed);
                            fb_state.has_tv_stats.store(true, Ordering::Relaxed);
                        }
                    }
                    FRAME_TYPE_PONG => {
                        let now_us = start_instant.elapsed().as_micros() as u64;
                        fb_state.last_pong_us.store(now_us, Ordering::Relaxed);
                        if now_us >= pts_us {
                            let sample_rtt = now_us - pts_us;
                            if sample_rtt < 2_000_000 {
                                let prev = fb_state.rtt_us_ema.load(Ordering::Relaxed);
                                let next = if prev == 0 {
                                    sample_rtt
                                } else {
                                    (prev * 3 + sample_rtt) / 4
                                };
                                fb_state.rtt_us_ema.store(next, Ordering::Relaxed);
                                fb_state.has_rtt.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                    FRAME_TYPE_GAMEPAD => {
                        if gamepad_enabled {
                            if let Some(gp) = GamepadStatePacket::decode(&payload) {
                                match gamepad_mgr.apply_state(gp) {
                                    Ok(count) => {
                                        fb_state
                                            .active_gamepads
                                            .store(count as u32, Ordering::Relaxed);
                                    }
                                    Err(err_msg) => {
                                        log::warn!("{}", err_msg);
                                        if let Ok(mut warn_slot) = fb_state.uinput_warning.lock() {
                                            if warn_slot.is_none() {
                                                *warn_slot = Some(err_msg);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    FRAME_TYPE_INPUT => {
                        if remote_input_enabled {
                            if let Some(ev) = RemoteInputEvent::decode(&payload) {
                                if remote_input.is_none() && !remote_input_failed {
                                    match VirtualRemoteInput::create() {
                                        Ok(dev) => {
                                            remote_input = Some(dev);
                                            fb_state
                                                .remote_input_active
                                                .store(true, Ordering::Relaxed);
                                        }
                                        Err(e) => {
                                            remote_input_failed = true;
                                            let msg = format!(
                                                "Remote input (/dev/uinput) unavailable: {} (try: sudo usermod -aG input $USER)",
                                                e
                                            );
                                            log::warn!("{}", msg);
                                            if let Ok(mut warn_slot) =
                                                fb_state.uinput_warning.lock()
                                            {
                                                if warn_slot.is_none() {
                                                    *warn_slot = Some(msg);
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some(ref mut dev) = remote_input {
                                    let _ = dev.apply_event(ev);
                                }
                            }
                        }
                    }
                    FRAME_TYPE_STOP => {
                        fb_state.tv_stopped_cleanly.store(true, Ordering::SeqCst);
                        fb_conn_stop.store(true, Ordering::SeqCst);
                        break;
                    }
                    _ => {}
                },
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(_) => {
                    fb_state.connection_lost.store(true, Ordering::SeqCst);
                    fb_conn_stop.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }
        // Dropping `gamepad_mgr` & `remote_input` cleanly destroys all `/dev/uinput` devices
    });

    let w_stop = conn_stop.clone();
    let w_fb = feedback.clone();
    let w_diag = diag.clone();
    let w_bytes = bytes_counter.clone();
    let w_video = video_counter.clone();
    let w_audio = audio_counter.clone();
    let w_pending_video = pending_video.clone();
    let w_max_write_ms = max_write_ms_window.clone();
    let w_outq = last_outq_bytes.clone();
    let w_outq_max_window = Arc::new(AtomicU32::new(0));
    let w_outq_max = w_outq_max_window.clone();
    let w_pending_max_window = Arc::new(AtomicU32::new(0));
    let w_pending_max = w_pending_max_window.clone();
    let w_handle = thread::spawn(move || {
        let mut writer = BufWriter::with_capacity(256 * 1024, writer_stream);
        let mut sent_stop = false;
        let frame_overhead = 13
            + if tx_cipher.is_some() {
                TAG_LEN as u64
            } else {
                0
            };
        while let Ok(pkt) = rx.recv() {
            if w_stop.load(Ordering::SeqCst) && !matches!(pkt, OutboundPacket::Stop) {
                break;
            }
            match pkt {
                OutboundPacket::Video { pts_us, data } => {
                    let q_before = w_pending_video.fetch_sub(1, Ordering::Relaxed);
                    w_pending_max.fetch_max(q_before, Ordering::Relaxed);
                    let t0 = Instant::now();
                    if let Some(ref mut udp) = udp_sender {
                        match udp.send_frame(pts_us, &data) {
                            Ok(sent) => {
                                let write_ms =
                                    t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
                                w_max_write_ms.fetch_max(write_ms, Ordering::Relaxed);
                                if write_ms >= 15 {
                                    if let Some(ref d) = w_diag {
                                        d.log_line(
                                            "PC_EVENT",
                                            &format!(
                                                "SLOW_UDP_WRITE write_ms={} size_kb={} sent_kb={} pending_v={}",
                                                write_ms,
                                                data.len() / 1024,
                                                sent / 1024,
                                                q_before
                                            ),
                                        );
                                    }
                                }
                                w_bytes.fetch_add(sent as u64, Ordering::Relaxed);
                                w_video.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(e) => {
                                log::warn!("Video UDP write failed: {}", e);
                                w_fb.connection_lost.store(true, Ordering::SeqCst);
                                w_stop.store(true, Ordering::SeqCst);
                                break;
                            }
                        }
                    } else {
                        let res = write_frame_maybe_encrypted(
                            &mut writer,
                            FRAME_TYPE_VIDEO,
                            pts_us,
                            &data,
                            tx_cipher.as_mut(),
                        )
                        .and_then(|_| writer.flush());
                        let write_ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
                        let outq_now = query_tcp_outq_bytes(raw_tcp_fd);
                        w_max_write_ms.fetch_max(write_ms, Ordering::Relaxed);
                        w_outq.store(outq_now, Ordering::Relaxed);
                        w_outq_max.fetch_max(outq_now, Ordering::Relaxed);

                        if write_ms >= 15 {
                            if let Some(ref d) = w_diag {
                                d.log_line(
                                    "PC_EVENT",
                                    &format!(
                                        "SLOW_TCP_WRITE write_ms={} size_kb={} outq_kb={} pending_v={}",
                                        write_ms,
                                        data.len() / 1024,
                                        outq_now / 1024,
                                        q_before
                                    ),
                                );
                            }
                        }

                        if let Err(e) = res {
                            log::warn!("Video TCP write failed: {}", e);
                            w_fb.connection_lost.store(true, Ordering::SeqCst);
                            w_stop.store(true, Ordering::SeqCst);
                            break;
                        }
                        w_bytes.fetch_add(data.len() as u64 + frame_overhead, Ordering::Relaxed);
                        w_video.fetch_add(1, Ordering::Relaxed);
                    }
                }
                OutboundPacket::Audio { pts_us, data } => {
                    let res = write_frame_maybe_encrypted(
                        &mut writer,
                        FRAME_TYPE_AUDIO,
                        pts_us,
                        &data,
                        tx_cipher.as_mut(),
                    )
                    .and_then(|_| writer.flush());
                    if let Err(e) = res {
                        log::warn!("Audio TCP write failed: {}", e);
                        w_fb.connection_lost.store(true, Ordering::SeqCst);
                        w_stop.store(true, Ordering::SeqCst);
                        break;
                    }
                    w_bytes.fetch_add(data.len() as u64 + frame_overhead, Ordering::Relaxed);
                    w_audio.fetch_add(1, Ordering::Relaxed);
                }
                OutboundPacket::Rumble(rumble) => {
                    let payload = rumble.encode();
                    let _ = write_frame_maybe_encrypted(
                        &mut writer,
                        FRAME_TYPE_RUMBLE,
                        0,
                        &payload,
                        tx_cipher.as_mut(),
                    )
                    .and_then(|_| writer.flush());
                }
                OutboundPacket::Ping { sent_us } => {
                    let res = write_frame_maybe_encrypted(
                        &mut writer,
                        FRAME_TYPE_PING,
                        sent_us,
                        &[],
                        tx_cipher.as_mut(),
                    )
                    .and_then(|_| writer.flush());
                    if let Err(e) = res {
                        log::warn!("Keepalive ping write failed: {}", e);
                        w_fb.connection_lost.store(true, Ordering::SeqCst);
                        w_stop.store(true, Ordering::SeqCst);
                        break;
                    }
                }
                OutboundPacket::Stop => {
                    let _ = write_frame_maybe_encrypted(
                        &mut writer,
                        FRAME_TYPE_STOP,
                        0,
                        &[],
                        tx_cipher.as_mut(),
                    );
                    let _ = writer.flush();
                    sent_stop = true;
                    break;
                }
            }
        }
        if !sent_stop
            && !w_fb.connection_lost.load(Ordering::SeqCst)
            && !w_fb.tv_stopped_cleanly.load(Ordering::SeqCst)
        {
            let _ = write_frame_maybe_encrypted(
                &mut writer,
                FRAME_TYPE_STOP,
                0,
                &[],
                tx_cipher.as_mut(),
            );
            let _ = writer.flush();
        }
    });

    // Video pulling thread (tracks inter-frame capture/encode intervals for diagnostics)
    let v_tx = tx.clone();
    let v_conn_stop = conn_stop.clone();
    let v_sess_stop = session_stop.clone();
    let v_pending = pending_video.clone();
    let v_diag = diag.clone();
    let v_target_fps = config.fps.max(1);
    let v_gap_max_us = Arc::new(AtomicU32::new(0));
    let v_gap_max_w = v_gap_max_us.clone();
    let v_gaps_over_thresh = Arc::new(AtomicU32::new(0));
    let v_gaps_over_w = v_gaps_over_thresh.clone();
    let v_size_max_bytes = Arc::new(AtomicU32::new(0));
    let v_size_max_w = v_size_max_bytes.clone();
    let v_handle = thread::spawn(move || {
        let mut prev_wall: Option<Instant> = None;
        let mut prev_pts_us: Option<u64> = None;
        let gap_alert_us: u64 = (1_000_000 / v_target_fps as u64) * 165 / 100; // >27.5ms at 60fps

        while !v_conn_stop.load(Ordering::SeqCst) && !v_sess_stop.load(Ordering::SeqCst) {
            let sample_opt = if let Some(s) = first_sample.take() {
                Some(s)
            } else {
                video_sink.try_pull_sample(gst::ClockTime::from_mseconds(200))
            };
            match sample_opt {
                Some(sample) => {
                    if let Some(buffer) = sample.buffer_owned() {
                        let pts_us = buffer
                            .pts()
                            .map(|t| t.useconds())
                            .unwrap_or_else(|| start_instant.elapsed().as_micros() as u64);
                        if let Ok(data) = buffer.into_mapped_buffer_readable() {
                            let now_wall = Instant::now();
                            let size_bytes = data.len() as u32;
                            v_size_max_w.fetch_max(size_bytes, Ordering::Relaxed);

                            if let Some(pw) = prev_wall {
                                let wall_gap_us = now_wall.duration_since(pw).as_micros() as u64;
                                v_gap_max_w.fetch_max(
                                    wall_gap_us.min(u32::MAX as u64) as u32,
                                    Ordering::Relaxed,
                                );
                                if wall_gap_us > gap_alert_us {
                                    v_gaps_over_w.fetch_add(1, Ordering::Relaxed);
                                    if let Some(ref d) = v_diag {
                                        let pts_gap_us = prev_pts_us
                                            .map(|pp| pts_us.saturating_sub(pp))
                                            .unwrap_or(0);
                                        d.log_line(
                                            "PC_EVENT",
                                            &format!(
                                                "LONG_FRAME_GAP wall_ms={:.1} pts_ms={:.1} size_kb={}",
                                                wall_gap_us as f64 / 1000.0,
                                                pts_gap_us as f64 / 1000.0,
                                                size_bytes / 1024
                                            ),
                                        );
                                    }
                                }
                            }
                            prev_wall = Some(now_wall);
                            prev_pts_us = Some(pts_us);

                            v_pending.fetch_add(1, Ordering::Relaxed);
                            let mut pkt = Some(OutboundPacket::Video { pts_us, data });
                            let mut disconnected = false;
                            while let Some(p) = pkt.take() {
                                if v_conn_stop.load(Ordering::SeqCst)
                                    || v_sess_stop.load(Ordering::SeqCst)
                                {
                                    v_pending.fetch_sub(1, Ordering::Relaxed);
                                    disconnected = true;
                                    break;
                                }
                                match v_tx.try_send(p) {
                                    Ok(()) => break,
                                    Err(mpsc::TrySendError::Full(returned)) => {
                                        pkt = Some(returned);
                                        thread::sleep(Duration::from_millis(2));
                                    }
                                    Err(mpsc::TrySendError::Disconnected(_)) => {
                                        v_pending.fetch_sub(1, Ordering::Relaxed);
                                        v_conn_stop.store(true, Ordering::SeqCst);
                                        disconnected = true;
                                        break;
                                    }
                                }
                            }
                            if disconnected {
                                break;
                            }
                        }
                    }
                }
                None => {
                    if video_sink.is_eos() {
                        break;
                    }
                }
            }
        }
    });

    // Audio pulling thread
    let a_handle = audio_sink.map(|a_sink| {
        let a_tx = tx.clone();
        let a_conn_stop = conn_stop.clone();
        let a_sess_stop = session_stop.clone();
        let a_enabled = live_audio_enabled.clone();
        thread::spawn(move || {
            while !a_conn_stop.load(Ordering::SeqCst) && !a_sess_stop.load(Ordering::SeqCst) {
                match a_sink.try_pull_sample(gst::ClockTime::from_mseconds(200)) {
                    Some(sample) => {
                        if !a_enabled.load(Ordering::Relaxed) {
                            continue;
                        }
                        if let Some(buffer) = sample.buffer_owned() {
                            let pts_us = buffer
                                .pts()
                                .map(|t| t.useconds())
                                .unwrap_or_else(|| start_instant.elapsed().as_micros() as u64);
                            if let Ok(data) = buffer.into_mapped_buffer_readable() {
                                match a_tx.try_send(OutboundPacket::Audio { pts_us, data }) {
                                    Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
                                    Err(mpsc::TrySendError::Disconnected(_)) => {
                                        a_conn_stop.store(true, Ordering::SeqCst);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        if a_sink.is_eos() {
                            break;
                        }
                    }
                }
            }
        })
    });

    // Monitor bus, handle TV KEYFRAME_REQ, run ABR, and update telemetry
    let vid_enc = pipeline.by_name("vid_enc");
    let mut user_target_kbps = live_bitrate_kbps.load(Ordering::Relaxed);
    let mut applied_bitrate_kbps = user_target_kbps;
    let Some(bus) = pipeline.bus() else {
        conn_stop.store(true, Ordering::SeqCst);
        let _ = pipeline.set_state(gst::State::Null);
        let _ = tx.try_send(OutboundPacket::Stop);
        drop(tx);
        let _ = v_handle.join();
        if let Some(h) = a_handle {
            let _ = h.join();
        }
        let _ = w_handle.join();
        let _ = fb_handle.join();
        return ConnectionExit::Fatal(StreamError::GStreamerError(
            "Pipeline bus unavailable".to_string(),
        ));
    };
    let mut last_tick = Instant::now();
    let mut last_abr_tick = Instant::now();
    let mut last_diag_tick = Instant::now();
    let mut first_ping_at: Option<Instant> = None;
    let mut last_ping: Option<Instant> = None;
    let mut last_force_kf: Option<Instant> = None;
    let mut last_abr_decrease: Option<Instant> = None;
    let mut last_congestion_seen = Instant::now();
    let mut last_abr_increase = Instant::now();
    let mut consecutive_congested_ticks = 0u32;
    let mut last_bytes = 0u64;
    let mut last_frames = 0u64;
    let mut prev_tv_dropped = 0u32;
    let mut pipeline_err: Option<String> = None;

    while !conn_stop.load(Ordering::SeqCst) && !session_stop.load(Ordering::SeqCst) {
        if last_ping.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            let now = Instant::now();
            last_ping = Some(now);
            if first_ping_at.is_none() {
                first_ping_at = Some(now);
            }
            let sent_us = start_instant.elapsed().as_micros() as u64;
            if tx.try_send(OutboundPacket::Ping { sent_us }).is_err()
                && conn_stop.load(Ordering::SeqCst)
            {
                break;
            }
        }

        // Detect dead peer if no keepalive Pong arrives for 12s after first ping.
        if first_ping_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(12)) {
            let now_us = start_instant.elapsed().as_micros() as u64;
            let last_pong = feedback.last_pong_us.load(Ordering::Relaxed);
            if now_us.saturating_sub(last_pong) >= 12_000_000 {
                log::warn!("Keepalive Pong timeout (>12s); marking connection lost");
                feedback.connection_lost.store(true, Ordering::SeqCst);
                conn_stop.store(true, Ordering::SeqCst);
                break;
            }
        }

        if feedback.keyframe_requested.load(Ordering::SeqCst)
            && last_force_kf.is_none_or(|t| t.elapsed() >= Duration::from_millis(150))
            && feedback.keyframe_requested.swap(false, Ordering::SeqCst)
        {
            last_force_kf = Some(Instant::now());
            if let Some(ref enc) = vid_enc {
                send_force_key_unit(enc);
                if let Some(ref d) = diag {
                    d.log_line("PC_EVENT", "FORCE_KEY_UNIT_SENT");
                }
            }
        }

        let desired_user_kbps = live_bitrate_kbps.load(Ordering::Relaxed);
        if desired_user_kbps != user_target_kbps {
            user_target_kbps = desired_user_kbps;
            applied_bitrate_kbps = desired_user_kbps;
            if let Some(ref enc) = vid_enc {
                apply_encoder_bitrate(enc, encoder_name, applied_bitrate_kbps, config.mode);
            }
        }

        let abr_on = live_abr_enabled.load(Ordering::Relaxed);
        let tv_dropped = feedback.tv_dropped_frames.load(Ordering::Relaxed);
        if last_abr_tick.elapsed() >= Duration::from_millis(50) {
            last_abr_tick = Instant::now();
            let outq = last_outq_bytes.load(Ordering::Relaxed);
            let write_ms = max_write_ms_window.swap(0, Ordering::Relaxed);
            let queued_v = pending_video.load(Ordering::Relaxed);
            let tv_queue = feedback.tv_queue_depth.load(Ordering::Relaxed);
            let tv_drop_burst = tv_dropped.saturating_sub(prev_tv_dropped);
            prev_tv_dropped = tv_dropped;

            if abr_on {
                // Scale congestion threshold with active bitrate and require 3 consecutive congested ticks
                // (~150-300ms) so normal IDR keyframes never falsely trigger bitrate pumping.
                // A single STATS burst of >= 4 dropped frames counts immediately (STATS arrives ~0.5-1s).
                let bitrate_bytes_per_sec = applied_bitrate_kbps.saturating_mul(125);
                let outq_limit = (bitrate_bytes_per_sec / 3).max(384 * 1024);
                let raw_congested =
                    outq > outq_limit || write_ms >= 55 || queued_v >= 4 || tv_queue >= 5;
                if tv_drop_burst >= 4 {
                    consecutive_congested_ticks = 3;
                } else if raw_congested {
                    consecutive_congested_ticks = consecutive_congested_ticks.saturating_add(1);
                } else {
                    consecutive_congested_ticks = 0;
                }
                if consecutive_congested_ticks >= 3 {
                    last_congestion_seen = Instant::now();
                    if last_abr_decrease.is_none_or(|t| t.elapsed() >= Duration::from_millis(1200))
                    {
                        let floor_kbps = 4000u32.min(user_target_kbps);
                        let next_kbps = applied_bitrate_kbps.saturating_mul(4) / 5;
                        let next_kbps = next_kbps.max(floor_kbps);
                        if next_kbps < applied_bitrate_kbps {
                            let old_kbps = applied_bitrate_kbps;
                            applied_bitrate_kbps = next_kbps;
                            last_abr_decrease = Some(Instant::now());
                            consecutive_congested_ticks = 0;
                            if let Some(ref enc) = vid_enc {
                                apply_encoder_bitrate(
                                    enc,
                                    encoder_name,
                                    applied_bitrate_kbps,
                                    config.mode,
                                );
                            }
                            if let Some(ref d) = diag {
                                d.log_line(
                                    "PC_EVENT",
                                    &format!(
                                        "ABR_DOWN {}->{}kbps outq_kb={} write_ms={} q={} tv_q={} tv_drop_burst={}",
                                        old_kbps,
                                        applied_bitrate_kbps,
                                        outq / 1024,
                                        write_ms,
                                        queued_v,
                                        tv_queue,
                                        tv_drop_burst
                                    ),
                                );
                            }
                        }
                    }
                } else if applied_bitrate_kbps < user_target_kbps
                    && outq < outq_limit / 4
                    && write_ms < 15
                    && queued_v <= 1
                    && tv_queue <= 2
                    && last_congestion_seen.elapsed() >= Duration::from_secs(4)
                    && last_abr_increase.elapsed() >= Duration::from_secs(2)
                {
                    let step = (user_target_kbps / 10).max(1000);
                    let next_kbps = (applied_bitrate_kbps + step).min(user_target_kbps);
                    if next_kbps > applied_bitrate_kbps {
                        applied_bitrate_kbps = next_kbps;
                        last_abr_increase = Instant::now();
                        if let Some(ref enc) = vid_enc {
                            apply_encoder_bitrate(
                                enc,
                                encoder_name,
                                applied_bitrate_kbps,
                                config.mode,
                            );
                        }
                    }
                }
            } else if applied_bitrate_kbps != user_target_kbps {
                applied_bitrate_kbps = user_target_kbps;
                if let Some(ref enc) = vid_enc {
                    apply_encoder_bitrate(enc, encoder_name, applied_bitrate_kbps, config.mode);
                }
            }
        }

        let mut next_msg = bus.timed_pop(gst::ClockTime::from_mseconds(50));
        let mut bus_terminated = false;
        while let Some(msg) = next_msg {
            use gst::MessageView;
            match msg.view() {
                MessageView::Error(err) => {
                    pipeline_err = Some(format!(
                        "[{}] {} ({})",
                        err.src()
                            .map(|s| s.path_string().to_string())
                            .unwrap_or_else(|| "unknown".into()),
                        err.error(),
                        err.debug().unwrap_or_default()
                    ));
                    conn_stop.store(true, Ordering::SeqCst);
                    bus_terminated = true;
                    break;
                }
                MessageView::Eos(_) => {
                    log::info!("Pipeline EOS");
                    bus_terminated = true;
                    break;
                }
                _ => {}
            }
            next_msg = bus.pop();
        }
        if bus_terminated {
            break;
        }

        let elapsed = last_tick.elapsed().as_secs_f64();
        if elapsed >= 0.5 {
            let cur_bytes = bytes_counter.load(Ordering::Relaxed);
            let cur_frames = video_counter.load(Ordering::Relaxed);
            let delta_bytes = cur_bytes.saturating_sub(last_bytes);
            let delta_frames = cur_frames.saturating_sub(last_frames);
            let mbps = (delta_bytes as f64 * 8.0) / (elapsed * 1_000_000.0);
            let fps_measured = (delta_frames as f64) / elapsed;
            last_bytes = cur_bytes;
            last_frames = cur_frames;
            last_tick = Instant::now();

            let rtt_ms = if feedback.has_rtt.load(Ordering::Relaxed) {
                Some(feedback.rtt_us_ema.load(Ordering::Relaxed) as f64 / 1000.0)
            } else {
                None
            };
            let (tv_fps, tv_dec_ms) = if feedback.has_tv_stats.load(Ordering::Relaxed) {
                (
                    Some(feedback.tv_render_fps_x10.load(Ordering::Relaxed) as f64 / 10.0),
                    Some(feedback.tv_decode_us_avg.load(Ordering::Relaxed) as f64 / 1000.0),
                )
            } else {
                (None, None)
            };

            if let Ok(mut s) = stats.lock() {
                let pad_count = feedback.active_gamepads.load(Ordering::Relaxed) as u8;
                s.bytes_sent = cur_bytes;
                s.video_frames = cur_frames;
                s.audio_chunks = audio_counter.load(Ordering::Relaxed);
                s.current_mbps = mbps;
                s.current_fps = fps_measured;
                s.lan_rtt_ms = rtt_ms;
                s.tv_render_fps = tv_fps;
                s.tv_decode_ms = tv_dec_ms;
                s.tv_dropped_frames = tv_dropped;
                s.gamepad_active = pad_count > 0;
                s.active_gamepads = pad_count;
                s.remote_input_active = feedback.remote_input_active.load(Ordering::Relaxed);
                if let Ok(w) = feedback.uinput_warning.lock() {
                    s.uinput_warning = w.clone();
                }
                s.effective_bitrate_kbps = applied_bitrate_kbps;
                s.abr_throttled = abr_on && applied_bitrate_kbps < user_target_kbps;
            }

            if let Some(ref d) = diag {
                if last_diag_tick.elapsed() >= Duration::from_secs(1) {
                    last_diag_tick = Instant::now();
                    let gap_max_ms = v_gap_max_us.swap(0, Ordering::Relaxed) as f64 / 1000.0;
                    let gaps_over = v_gaps_over_thresh.swap(0, Ordering::Relaxed);
                    let size_max_kb = v_size_max_bytes.swap(0, Ordering::Relaxed) / 1024;
                    let outq_max_kb = w_outq_max_window.swap(0, Ordering::Relaxed) / 1024;
                    let pend_max = w_pending_max_window.swap(0, Ordering::Relaxed);
                    d.log_line(
                        "PC_TICK",
                        &format!(
                            "tx_fps={:.1} mbps={:.1} target_kbps={} gap_max_ms={:.1} long_gaps={} frame_max_kb={} outq_max_kb={} pend_max={} rtt_ms={:.1} tv_fps={:.1} tv_dec_ms={:.1} tv_drops={}",
                            fps_measured,
                            mbps,
                            applied_bitrate_kbps,
                            gap_max_ms,
                            gaps_over,
                            size_max_kb,
                            outq_max_kb,
                            pend_max,
                            rtt_ms.unwrap_or(-1.0),
                            tv_fps.unwrap_or(-1.0),
                            tv_dec_ms.unwrap_or(-1.0),
                            tv_dropped
                        ),
                    );
                    d.flush();
                }
            }
        }
    }

    // Teardown this connection cleanly
    conn_stop.store(true, Ordering::SeqCst);
    let _ = pipeline.set_state(gst::State::Null);
    let _ = tx.try_send(OutboundPacket::Stop);
    drop(tx);

    let _ = v_handle.join();
    if let Some(h) = a_handle {
        let _ = h.join();
    }
    let _ = w_handle.join();
    let _ = fb_handle.join();

    if session_stop.load(Ordering::SeqCst) || feedback.tv_stopped_cleanly.load(Ordering::SeqCst) {
        return ConnectionExit::CleanStop;
    }
    if let Some(err_str) = pipeline_err {
        return ConnectionExit::Fatal(StreamError::GStreamerError(err_str));
    }
    if feedback.connection_lost.load(Ordering::SeqCst) {
        return ConnectionExit::Disconnected(StreamError::TvNoResponse(
            "Connection lost".to_string(),
        ));
    }
    ConnectionExit::CleanStop
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vbv_sizing_is_tighter_in_game_mode() {
        let game_vbv = compute_vbv_kbps("nvh265enc", 18_000, StreamMode::Game);
        let smooth_vbv = compute_vbv_kbps("nvh265enc", 18_000, StreamMode::Smooth);
        assert!(game_vbv < smooth_vbv);
        assert_eq!(game_vbv, 3600);
        assert_eq!(smooth_vbv, 9000);
    }

    #[test]
    fn native_dimensions_use_portal_size_and_clamp_safely() {
        assert_eq!(
            resolve_stream_dimensions(None, (Some(2560), Some(1440))),
            (2560, 1440)
        );
        assert_eq!(
            resolve_stream_dimensions(None, (Some(3440), Some(1440))),
            (3440, 1440)
        );
        assert_eq!(
            resolve_stream_dimensions(None, (Some(5120), Some(2880))),
            (3840, 2160)
        );
        assert_eq!(resolve_stream_dimensions(None, (None, None)), (1920, 1080));
        assert_eq!(
            resolve_stream_dimensions(Some((1920, 1080)), (Some(2560), Some(1440))),
            (1920, 1080)
        );
    }

    #[test]
    fn pipeline_queues_disable_default_10mb_byte_cap_and_support_opus() {
        let cfg = StreamConfig {
            target_ip: "127.0.0.1".into(),
            target_port: 53320,
            target_name: "TV".into(),
            target_supports_av1: true,
            target_supports_hdr10: true,
            target_supports_h265: true,
            target_supports_h265_10bit: true,
            target_supports_opus: true,
            target_dims: Some((3840, 2160)),
            fps: 60,
            bitrate_kbps: 25_000,
            audio_enabled: true,
            encoder: EncoderChoice::Nvenc,
            codec: CodecChoice::H265,
            mode: StreamMode::Game,
            transport: TransportChoice::Udp,
            audio_codec: AudioCodecChoice::Opus,
            color_10bit: true,
            hdr10: false,
            encrypt: false,
            virtual_display: false,
            adaptive_bitrate: true,
            remember_screen: true,
            portal_restore_token: None,
            auto_reconnect: true,
            mute_pc_while_casting: false,
            audio_app_filter: None,
            gamepad_enabled: true,
            remote_input_enabled: true,
            sender_id: "test-pc".into(),
            pin: None,
            diag_log: false,
        };
        let desc = build_pipeline_description(
            42,
            "nvh265enc",
            "h265",
            "opus",
            3840,
            2160,
            Some((1920, 1080)),
            &cfg,
            false,
            false,
            false,
            true,
        );
        assert!(desc.contains("max-size-bytes=0 max-size-time=0"));
        assert!(desc.contains("spatial-aq=false"));
        assert!(desc.contains("strict-gop=true"));
        assert!(desc.contains("h265parse config-interval=-1"));
        assert!(desc.contains("preset=p1"));
        assert!(desc.contains("opusenc audio-type=restricted-lowdelay frame-size=10"));

        let av1_desc = build_pipeline_description(
            42,
            "nvav1enc",
            "av1",
            "opus",
            1920,
            1080,
            Some((1920, 1080)),
            &cfg,
            false,
            false,
            false,
            false,
        );
        assert!(av1_desc.contains("nvav1enc name=vid_enc"));
        assert!(av1_desc.contains("av1parse ! video/x-av1"));
    }
}
