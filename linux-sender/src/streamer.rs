use crate::audio::get_default_audio_monitor;
use crate::i18n::{StreamError, StreamState};
use crate::portal::request_screen_cast;
use crate::protocol::{
    read_bounded_line, write_frame, HandshakeReply, StartHandshake, FRAME_TYPE_AUDIO,
    FRAME_TYPE_PING, FRAME_TYPE_STOP, FRAME_TYPE_VIDEO, MAX_HANDSHAKE_LINE_SIZE, PROTOCOL_VERSION,
};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use serde::{Deserialize, Serialize};
use std::io::{BufReader, BufWriter, Write};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, IntoRawFd};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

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
    H265,
    H264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamMode {
    Game,
    Smooth,
}

#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub target_ip: String,
    pub target_port: u16,
    pub target_name: String,
    pub target_supports_h265: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub audio_enabled: bool,
    pub encoder: EncoderChoice,
    pub codec: CodecChoice,
    pub mode: StreamMode,
    pub adaptive_bitrate: bool,
}

#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    pub state: StreamState,
    pub active_encoder: String,
    pub active_codec: String,
    pub gpu_zero_copy: bool,
    pub bytes_sent: u64,
    pub video_frames: u64,
    pub audio_chunks: u64,
    pub current_mbps: f64,
    pub current_fps: f64,
    pub effective_bitrate_kbps: u32,
    pub abr_throttled: bool,
    pub last_error: Option<StreamError>,
}

pub struct ActiveStream {
    stop_flag: Arc<AtomicBool>,
    finished_flag: Arc<AtomicBool>,
    live_bitrate_kbps: Arc<AtomicU32>,
    live_audio_enabled: Arc<AtomicBool>,
    live_abr_enabled: Arc<AtomicBool>,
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

    pub fn set_bitrate_kbps(&self, kbps: u32) {
        self.live_bitrate_kbps.store(kbps, Ordering::SeqCst);
    }

    pub fn set_audio_enabled(&self, enabled: bool) {
        self.live_audio_enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn set_adaptive_bitrate(&self, enabled: bool) {
        self.live_abr_enabled.store(enabled, Ordering::SeqCst);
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

/// Resolves the best (encoder_element, wire_codec) pair for the user's preferences
/// and target receiver capabilities. Only selects H.265 when a hardware HEVC encoder
/// (`nvh265enc` or `vah265enc`) is available to avoid CPU-bound software HEVC.
pub fn resolve_encoder_and_codec(
    choice: EncoderChoice,
    codec: CodecChoice,
    target_supports_h265: bool,
) -> (&'static str, &'static str) {
    let want_h265 = match codec {
        CodecChoice::H265 => true,
        CodecChoice::H264 => false,
        CodecChoice::Auto => target_supports_h265,
    };

    let pick_nvenc = || -> Option<(&'static str, &'static str)> {
        if want_h265 && has_gst_element("nvh265enc") && has_gst_element("h265parse") {
            Some(("nvh265enc", "h265"))
        } else if has_gst_element("nvh264enc") {
            Some(("nvh264enc", "h264"))
        } else {
            None
        }
    };

    let pick_vaapi = || -> Option<(&'static str, &'static str)> {
        if want_h265 && has_gst_element("vah265enc") && has_gst_element("h265parse") {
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

fn compute_vbv_kbps(encoder: &str, bitrate_kbps: u32, mode: StreamMode) -> u32 {
    match (encoder, mode) {
        ("nvh264enc" | "nvh265enc", StreamMode::Game) => (bitrate_kbps / 6).max(600),
        ("nvh264enc" | "nvh265enc", StreamMode::Smooth) => (bitrate_kbps / 3).max(1000),
        ("vah264enc" | "vah265enc", StreamMode::Game) => (bitrate_kbps / 4).max(1000),
        ("vah264enc" | "vah265enc", StreamMode::Smooth) => (bitrate_kbps / 2).max(1500),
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
    // 3-second GOP over reliable TCP eliminates 1-second keyframe quality pumping and Wi-Fi spikes
    let gop = (fps.max(1) * 3).min(300);
    let vbv_kbps = compute_vbv_kbps(encoder, bitrate_kbps, mode);
    let high_res = width * height > 1920 * 1080;

    match encoder {
        "nvh264enc" | "nvh265enc" => {
            // Game mode: disable spatial-aq so 0% of GPU 3D/CUDA shader cores compete with games,
            // use fast p1/p2 presets, and enforce strict-gop + tight VBV to stop keyframe spikes.
            let (preset, spatial_aq, strict_gop) = match mode {
                StreamMode::Game => (if high_res { "p1" } else { "p2" }, "false", "true"),
                StreamMode::Smooth => (if high_res { "p3" } else { "p4" }, "true", "false"),
            };
            format!(
                "{} name=vid_enc preset={} tune=ultra-low-latency rc-mode=cbr zerolatency=true bframes=0 bitrate={} vbv-buffer-size={} gop-size={} strict-gop={} repeat-sequence-header=true spatial-aq={}",
                encoder, preset, bitrate_kbps, vbv_kbps, gop, strict_gop, spatial_aq
            )
        }
        "vah264enc" => {
            let usage = if mode == StreamMode::Game { 6 } else { 4 };
            format!(
                "vah264enc name=vid_enc rate-control=cbr bitrate={} cpb-size={} key-int-max={} b-frames=0 ref-frames=1 target-usage={} cabac=true",
                bitrate_kbps, vbv_kbps, gop, usage
            )
        }
        "vah265enc" => {
            let usage = if mode == StreamMode::Game { 6 } else { 4 };
            format!(
                "vah265enc name=vid_enc rate-control=cbr bitrate={} cpb-size={} key-int-max={} b-frames=0 ref-frames=1 target-usage={}",
                bitrate_kbps, vbv_kbps, gop, usage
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
        "nvh264enc" | "nvh265enc" => has_gl_preprocess(),
        "vah264enc" | "vah265enc" => has_gst_element("vapostproc"),
        _ => false,
    }
}

fn build_video_preprocess_snippet(
    encoder: &str,
    width: u32,
    height: u32,
    fps: u32,
    use_gpu_preprocess: bool,
) -> String {
    if use_gpu_preprocess {
        if matches!(encoder, "vah264enc" | "vah265enc") && has_gst_element("vapostproc") {
            return format!(
                "videorate drop-only=true max-rate={} ! \
                 vapostproc ! \
                 video/x-raw(memory:VAMemory),format=NV12,width={},height={},framerate={}/1",
                fps, width, height, fps
            );
        }
        if matches!(encoder, "nvh264enc" | "nvh265enc") && has_gl_preprocess() {
            // Zero-copy GPU path: PipeWire DMA-BUF -> OpenGL texture -> GPU scale -> CUDA-GL NVENC.
            // Completely avoids VRAM->RAM readback and CPU scaling during 1440p/4K gaming!
            return format!(
                "videorate drop-only=true max-rate={} ! \
                 glupload ! glcolorconvert ! glcolorscale ! \
                 video/x-raw(memory:GLMemory),format=RGBA,width={},height={},framerate={}/1",
                fps, width, height, fps
            );
        }
    }

    if matches!(encoder, "nvh264enc" | "nvh265enc") {
        // Fallback system-memory NVENC path: passthrough RGB formats directly to NVENC
        format!(
            "videorate drop-only=true max-rate={} ! \
             videoconvert n-threads=4 ! videoscale n-threads=4 method=1 ! \
             video/x-raw,format={{BGRx,BGRA,RGBA,RGBx,NV12}},width={},height={},framerate={}/1",
            fps, width, height, fps
        )
    } else {
        // Multithreaded CPU conversion/scaling (4 threads avoids starving game threads)
        format!(
            "videorate drop-only=true max-rate={} ! \
             videoconvert n-threads=4 ! videoscale n-threads=4 method=1 ! \
             video/x-raw,format=NV12,width={},height={},framerate={}/1",
            fps, width, height, fps
        )
    }
}

fn build_parser_snippet(wire_codec: &str) -> &'static str {
    if wire_codec == "h265" {
        "h265parse config-interval=-1 ! video/x-h265,profile=main,stream-format=byte-stream,alignment=au"
    } else {
        "h264parse config-interval=-1 ! video/x-h264,profile=high,stream-format=byte-stream,alignment=au"
    }
}

fn build_pipeline_description(
    node_id: u32,
    encoder_name: &str,
    wire_codec: &str,
    config: &StreamConfig,
    use_gpu_preprocess: bool,
    with_audio: bool,
) -> String {
    let preprocess_snippet = build_video_preprocess_snippet(
        encoder_name,
        config.width,
        config.height,
        config.fps,
        use_gpu_preprocess,
    );
    let enc_snippet = build_encoder_pipeline_snippet(
        encoder_name,
        config.bitrate_kbps,
        config.width,
        config.height,
        config.fps,
        config.mode,
    );
    let parser_snippet = build_parser_snippet(wire_codec);

    // IMPORTANT: `max-size-bytes=0 max-size-time=0` disables GStreamer's 10MB default queue byte cap!
    // Without it, 1440p (14.7MB) and 4K (33MB) raw RGBA frames exceed the 10MB byte cap on every frame.
    // Raw frame dropping happens BEFORE the encoder (`leaky=downstream`); post-encoder `video_sink`
    // MUST keep `drop=false` so encoded P-frames are never dropped (which would corrupt decoding).
    let (q1_bufs, q2_bufs) = match config.mode {
        StreamMode::Game => (2, 1),
        StreamMode::Smooth => (3, 2),
    };

    let video_branch = format!(
        "pipewiresrc name=pw_src path=\"{}\" do-timestamp=true keepalive-time=1000 ! \
         queue max-size-buffers={} max-size-bytes=0 max-size-time=0 leaky=downstream ! \
         {} ! \
         queue max-size-buffers={} max-size-bytes=0 max-size-time=0 leaky=downstream ! \
         {} ! \
         {} ! \
         appsink name=video_sink sync=false drop=false max-buffers=4 emit-signals=false",
        node_id, q1_bufs, preprocess_snippet, q2_bufs, enc_snippet, parser_snippet
    );

    if with_audio {
        format!(
            "{}  pulsesrc name=audio_src buffer-time=20000 latency-time=10000 ! \
             queue max-size-buffers=6 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
             audioconvert ! audioresample ! \
             audio/x-raw,format=S16LE,rate=48000,channels=2 ! \
             appsink name=audio_sink sync=false drop=true max-buffers=6 emit-signals=false",
            video_branch
        )
    } else {
        video_branch
    }
}

/// Applies low-latency gaming socket options:
/// - `TCP_NODELAY`: send frames immediately without Nagle coalescing delay
/// - `IP_TOS = 0xB8` (DSCP EF): prioritizes stream packets in Wi-Fi WMM Video/Voice queues
/// - Bounded `SO_SNDBUF` (256 KiB) + `TCP_NOTSENT_LOWAT` (64 KiB): prevents kernel bufferbloat
fn tune_tcp_socket_for_gaming(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));

    #[cfg(target_os = "linux")]
    unsafe {
        let fd = stream.as_raw_fd();

        // DSCP EF (46 << 2 = 0xB8) for Wi-Fi 802.11e WMM low-latency priority
        let tos: libc::c_int = 0xB8;
        let _ = libc::setsockopt(
            fd,
            libc::IPPROTO_IP,
            libc::IP_TOS,
            &tos as *const _ as *const libc::c_void,
            std::mem::size_of_val(&tos) as libc::socklen_t,
        );

        // Cap kernel send buffer to prevent multi-second stale frame accumulation on Wi-Fi dips
        let sndbuf: libc::c_int = 256 * 1024;
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            &sndbuf as *const _ as *const libc::c_void,
            std::mem::size_of_val(&sndbuf) as libc::socklen_t,
        );

        // Keep unsent bytes in the kernel TCP queue low (~64 KiB) for immediate congestion visibility
        const TCP_NOTSENT_LOWAT: libc::c_int = 25;
        let lowat: libc::c_int = 64 * 1024;
        let _ = libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            TCP_NOTSENT_LOWAT,
            &lowat as *const _ as *const libc::c_void,
            std::mem::size_of_val(&lowat) as libc::socklen_t,
        );
    }
}

/// Queries the number of unsent/unacked bytes currently queued in the Linux kernel TCP send buffer.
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

fn apply_encoder_bitrate(enc: &gst::Element, encoder_name: &str, bitrate_kbps: u32, mode: StreamMode) {
    enc.set_property("bitrate", bitrate_kbps);
    let vbv_kbps = compute_vbv_kbps(encoder_name, bitrate_kbps, mode);
    if matches!(encoder_name, "nvh264enc" | "nvh265enc") {
        enc.set_property("vbv-buffer-size", vbv_kbps);
    } else if matches!(encoder_name, "vah264enc" | "vah265enc") {
        enc.set_property("cpb-size", vbv_kbps);
    }
}

pub fn start_streaming(config: StreamConfig) -> ActiveStream {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let finished_flag = Arc::new(AtomicBool::new(false));
    let live_bitrate_kbps = Arc::new(AtomicU32::new(config.bitrate_kbps));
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

    thread::spawn(move || {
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
        // Mark finished ONLY after pipeline & portal session are completely closed
        finished_clone.store(true, Ordering::SeqCst);
    });

    ActiveStream {
        stop_flag,
        finished_flag,
        live_bitrate_kbps,
        live_audio_enabled,
        live_abr_enabled,
        stats,
    }
}

fn set_state(stats: &Arc<Mutex<StreamStats>>, state: StreamState) {
    if let Ok(mut s) = stats.lock() {
        s.state = state;
    }
}

/// Extracts the exact GStreamer error message from the pipeline bus if available.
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

fn connect_and_handshake(
    config: &StreamConfig,
    wire_codec: &str,
    actual_audio_enabled: bool,
    sender_name: &str,
) -> Result<TcpStream, StreamError> {
    let addr = format!("{}:{}", config.target_ip, config.target_port);
    let sock_addr = addr
        .parse()
        .map_err(|e: std::net::AddrParseError| StreamError::InvalidAddress(e.to_string()))?;
    let stream = TcpStream::connect_timeout(&sock_addr, Duration::from_secs(5)).map_err(|e| {
        StreamError::ConnectFailed {
            addr: addr.clone(),
            detail: e.to_string(),
        }
    })?;
    tune_tcp_socket_for_gaming(&stream);

    let handshake = StartHandshake {
        msg_type: "start".to_string(),
        version: PROTOCOL_VERSION,
        width: config.width,
        height: config.height,
        fps: config.fps,
        video_codec: wire_codec.to_string(),
        low_latency: config.mode == StreamMode::Game,
        audio_enabled: actual_audio_enabled,
        audio_sample_rate: 48000,
        audio_channels: 2,
        audio_format: "pcm_s16le".to_string(),
        sender_name: sender_name.to_string(),
    };

    let mut writer_stream = stream
        .try_clone()
        .map_err(|e| StreamError::Internal(e.to_string()))?;
    let handshake_json = serde_json::to_string(&handshake)
        .map_err(|e| StreamError::Internal(e.to_string()))?;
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
    let reply: HandshakeReply = serde_json::from_str(reply_line.trim())
        .map_err(|e| StreamError::TvInvalidResponse(e.to_string()))?;
    if reply.msg_type != "ok" {
        return Err(StreamError::TvRejected(reply.reason));
    }

    Ok(writer_stream)
}

struct LaunchedPipeline {
    pipeline: gst::Pipeline,
    video_sink: gst_app::AppSink,
    audio_sink: Option<gst_app::AppSink>,
    first_sample: Option<gst::Sample>,
    gpu_zero_copy: bool,
}

fn launch_and_probe_pipeline(
    portal_cast: &crate::portal::PortalScreenCast,
    audio_monitor: &Option<String>,
    encoder_name: &str,
    wire_codec: &str,
    config: &StreamConfig,
    use_gpu_preprocess: bool,
    stop_flag: &Arc<AtomicBool>,
) -> Result<LaunchedPipeline, StreamError> {
    let desc = build_pipeline_description(
        portal_cast.node_id,
        encoder_name,
        wire_codec,
        config,
        use_gpu_preprocess,
        audio_monitor.is_some(),
    );
    log::info!(
        "Starting GStreamer pipeline (gpu_zero_copy={}): {}",
        use_gpu_preprocess,
        desc
    );

    let pipeline = gst::parse::launch(&desc)
        .map_err(|e| StreamError::PipelineCreateFailed(e.to_string()))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| StreamError::Internal("Pipeline downcast failed".to_string()))?;

    let pw_src = pipeline
        .by_name("pw_src")
        .ok_or_else(|| StreamError::Internal("pw_src element not found".to_string()))?;
    let pw_fd_for_gst = portal_cast
        .pipewire_fd
        .try_clone()
        .map_err(|e| StreamError::PipeWireFdCloneFailed(e.to_string()))?
        .into_raw_fd();
    pw_src.set_property("fd", pw_fd_for_gst);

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

    // For live PipeWire sources, caps negotiation (especially DMA-BUF -> GLMemory -> CUDA)
    // occurs asynchronously on the first pushed frame. Probe briefly for the first encoded sample
    // or an immediate bus error so we can transparently fall back to system memory if needed.
    if use_gpu_preprocess {
        let bus = pipeline.bus();
        let probe_deadline = Instant::now() + Duration::from_millis(2500);
        while !stop_flag.load(Ordering::SeqCst) && Instant::now() < probe_deadline {
            if let Some(sample) = video_sink.try_pull_sample(gst::ClockTime::from_mseconds(50)) {
                return Ok(LaunchedPipeline {
                    pipeline,
                    video_sink,
                    audio_sink,
                    first_sample: Some(sample),
                    gpu_zero_copy: true,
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
    }

    Ok(LaunchedPipeline {
        pipeline,
        video_sink,
        audio_sink,
        first_sample: None,
        gpu_zero_copy: use_gpu_preprocess,
    })
}

enum OutboundPacket {
    Video { pts_us: u64, data: Vec<u8> },
    Audio { pts_us: u64, data: Vec<u8> },
    Ping,
    Stop,
}

fn run_stream_session(
    config: StreamConfig,
    stop_flag: Arc<AtomicBool>,
    live_bitrate_kbps: Arc<AtomicU32>,
    live_audio_enabled: Arc<AtomicBool>,
    live_abr_enabled: Arc<AtomicBool>,
    stats: Arc<Mutex<StreamStats>>,
) -> Result<(), StreamError> {
    let rt = shared_tokio_rt();

    let portal_cast = rt.block_on(request_screen_cast())?;
    let session_result = run_with_portal_cast(
        config,
        stop_flag,
        live_bitrate_kbps,
        live_audio_enabled,
        live_abr_enabled,
        stats,
        &portal_cast,
    );
    // Explicitly close the XDG Desktop Portal session so the next cast opens a fresh picker!
    rt.block_on(portal_cast.close());
    session_result
}

fn run_with_portal_cast(
    config: StreamConfig,
    stop_flag: Arc<AtomicBool>,
    live_bitrate_kbps: Arc<AtomicU32>,
    live_audio_enabled: Arc<AtomicBool>,
    live_abr_enabled: Arc<AtomicBool>,
    stats: Arc<Mutex<StreamStats>>,
    portal_cast: &crate::portal::PortalScreenCast,
) -> Result<(), StreamError> {
    if stop_flag.load(Ordering::SeqCst) {
        return Ok(());
    }

    // 1. Resolve best encoder & codec
    let (mut encoder_name, mut wire_codec) =
        resolve_encoder_and_codec(config.encoder, config.codec, config.target_supports_h265);

    // 2. Connect to Android TV Receiver over TCP (with automatic H.264 fallback if TV rejects H.265)
    let addr = format!("{}:{}", config.target_ip, config.target_port);
    set_state(&stats, StreamState::Connecting { addr });

    let sender_name = hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "Linux".to_string());

    let audio_monitor = get_default_audio_monitor();
    let actual_audio_enabled = audio_monitor.is_some();

    let mut writer_stream = match connect_and_handshake(
        &config,
        wire_codec,
        actual_audio_enabled,
        &sender_name,
    ) {
        Ok(s) => s,
        Err(StreamError::TvRejected(ref reason)) if wire_codec == "h265" => {
            log::warn!(
                "TV rejected H.265 ({:?}); automatically falling back to H.264",
                reason
            );
            let (fallback_enc, fallback_codec) =
                resolve_encoder_and_codec(config.encoder, CodecChoice::H264, false);
            encoder_name = fallback_enc;
            wire_codec = fallback_codec;
            connect_and_handshake(&config, wire_codec, actual_audio_enabled, &sender_name)?
        }
        Err(e) => return Err(e),
    };

    // 3. Build & start GStreamer Pipeline (try zero-copy GPU preprocess first, fallback cleanly)
    let try_gpu = supports_gpu_preprocess(encoder_name);
    let launched = if try_gpu {
        match launch_and_probe_pipeline(
            portal_cast,
            &audio_monitor,
            encoder_name,
            wire_codec,
            &config,
            true,
            &stop_flag,
        ) {
            Ok(lp) => lp,
            Err(gpu_err) => {
                log::warn!(
                    "Zero-copy GPU preprocess failed ({}); falling back to system-memory preprocess",
                    gpu_err
                );
                match launch_and_probe_pipeline(
                    portal_cast,
                    &audio_monitor,
                    encoder_name,
                    wire_codec,
                    &config,
                    false,
                    &stop_flag,
                ) {
                    Ok(lp) => lp,
                    Err(e) => {
                        let _ = write_frame(&mut writer_stream, FRAME_TYPE_STOP, 0, &[]);
                        let _ = writer_stream.flush();
                        return Err(e);
                    }
                }
            }
        }
    } else {
        match launch_and_probe_pipeline(
            portal_cast,
            &audio_monitor,
            encoder_name,
            wire_codec,
            &config,
            false,
            &stop_flag,
        ) {
            Ok(lp) => lp,
            Err(e) => {
                let _ = write_frame(&mut writer_stream, FRAME_TYPE_STOP, 0, &[]);
                let _ = writer_stream.flush();
                return Err(e);
            }
        }
    };

    let LaunchedPipeline {
        pipeline,
        video_sink,
        audio_sink,
        mut first_sample,
        gpu_zero_copy,
    } = launched;

    if let Ok(mut s) = stats.lock() {
        s.active_encoder = encoder_name.to_string();
        s.active_codec = wire_codec.to_uppercase();
        s.gpu_zero_copy = gpu_zero_copy;
        s.effective_bitrate_kbps = config.bitrate_kbps;
        s.abr_throttled = false;
        s.state = StreamState::Streaming {
            target_name: config.target_name.clone(),
            encoder: encoder_name.to_string(),
        };
    }

    // 4. Dedicated TCP Writer Thread (eliminates video/audio mutex stalls and measures network congestion)
    let raw_tcp_fd = writer_stream.as_raw_fd();
    let (tx, rx) = mpsc::sync_channel::<OutboundPacket>(12);
    let bytes_counter = Arc::new(AtomicU64::new(0));
    let video_counter = Arc::new(AtomicU64::new(0));
    let audio_counter = Arc::new(AtomicU64::new(0));
    let pending_video = Arc::new(AtomicU32::new(0));
    let max_write_ms_window = Arc::new(AtomicU32::new(0));
    let last_outq_bytes = Arc::new(AtomicU32::new(0));
    let start_instant = Instant::now();

    let w_stop = stop_flag.clone();
    let w_bytes = bytes_counter.clone();
    let w_video = video_counter.clone();
    let w_audio = audio_counter.clone();
    let w_pending_video = pending_video.clone();
    let w_max_write_ms = max_write_ms_window.clone();
    let w_outq = last_outq_bytes.clone();
    let w_handle = thread::spawn(move || {
        let mut writer = BufWriter::with_capacity(256 * 1024, writer_stream);
        while let Ok(pkt) = rx.recv() {
            match pkt {
                OutboundPacket::Video { pts_us, data } => {
                    w_pending_video.fetch_sub(1, Ordering::Relaxed);
                    let t0 = Instant::now();
                    let res = write_frame(&mut writer, FRAME_TYPE_VIDEO, pts_us, &data)
                        .and_then(|_| writer.flush());
                    let write_ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
                    w_max_write_ms.fetch_max(write_ms, Ordering::Relaxed);
                    w_outq.store(query_tcp_outq_bytes(raw_tcp_fd), Ordering::Relaxed);

                    if let Err(e) = res {
                        log::warn!("Video TCP write failed: {}", e);
                        w_stop.store(true, Ordering::SeqCst);
                        break;
                    }
                    w_bytes.fetch_add(data.len() as u64 + 13, Ordering::Relaxed);
                    w_video.fetch_add(1, Ordering::Relaxed);
                }
                OutboundPacket::Audio { pts_us, data } => {
                    let res = write_frame(&mut writer, FRAME_TYPE_AUDIO, pts_us, &data)
                        .and_then(|_| writer.flush());
                    if let Err(e) = res {
                        log::warn!("Audio TCP write failed: {}", e);
                        w_stop.store(true, Ordering::SeqCst);
                        break;
                    }
                    w_bytes.fetch_add(data.len() as u64 + 13, Ordering::Relaxed);
                    w_audio.fetch_add(1, Ordering::Relaxed);
                }
                OutboundPacket::Ping => {
                    let res = write_frame(&mut writer, FRAME_TYPE_PING, 0, &[])
                        .and_then(|_| writer.flush());
                    if let Err(e) = res {
                        log::warn!("Keepalive ping write failed: {}", e);
                        w_stop.store(true, Ordering::SeqCst);
                        break;
                    }
                }
                OutboundPacket::Stop => {
                    let _ = write_frame(&mut writer, FRAME_TYPE_STOP, 0, &[]);
                    let _ = writer.flush();
                    break;
                }
            }
        }
    });

    // Video pulling thread (never drops encoded frames; applies clean backpressure via bounded channel)
    let v_tx = tx.clone();
    let v_stop = stop_flag.clone();
    let v_pending = pending_video.clone();
    let v_handle = thread::spawn(move || {
        while !v_stop.load(Ordering::SeqCst) {
            let sample_opt = if let Some(s) = first_sample.take() {
                Some(s)
            } else {
                video_sink.try_pull_sample(gst::ClockTime::from_mseconds(200))
            };
            match sample_opt {
                Some(sample) => {
                    if let Some(buffer) = sample.buffer() {
                        if let Ok(map) = buffer.map_readable() {
                            let pts_us = buffer
                                .pts()
                                .map(|t| t.useconds())
                                .unwrap_or_else(|| start_instant.elapsed().as_micros() as u64);
                            let data = map.as_slice().to_vec();
                            v_pending.fetch_add(1, Ordering::Relaxed);
                            if v_tx.send(OutboundPacket::Video { pts_us, data }).is_err() {
                                v_pending.fetch_sub(1, Ordering::Relaxed);
                                v_stop.store(true, Ordering::SeqCst);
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

    // Audio pulling thread (uses non-blocking try_send so audio never stalls video during bursts)
    let a_handle = audio_sink.map(|a_sink| {
        let a_tx = tx.clone();
        let a_stop = stop_flag.clone();
        let a_enabled = live_audio_enabled.clone();
        thread::spawn(move || {
            while !a_stop.load(Ordering::SeqCst) {
                match a_sink.try_pull_sample(gst::ClockTime::from_mseconds(200)) {
                    Some(sample) => {
                        if !a_enabled.load(Ordering::Relaxed) {
                            continue;
                        }
                        if let Some(buffer) = sample.buffer() {
                            if let Ok(map) = buffer.map_readable() {
                                let pts_us = buffer
                                    .pts()
                                    .map(|t| t.useconds())
                                    .unwrap_or_else(|| start_instant.elapsed().as_micros() as u64);
                                let data = map.as_slice().to_vec();
                                match a_tx.try_send(OutboundPacket::Audio { pts_us, data }) {
                                    Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
                                    Err(mpsc::TrySendError::Disconnected(_)) => {
                                        a_stop.store(true, Ordering::SeqCst);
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

    // 5. Monitor bus, run Adaptive Bitrate (ABR) congestion controller, and update telemetry
    let vid_enc = pipeline.by_name("vid_enc");
    let mut user_target_kbps = config.bitrate_kbps;
    let mut applied_bitrate_kbps = config.bitrate_kbps;
    let bus = pipeline.bus().expect("Pipeline bus");
    let mut last_tick = Instant::now();
    let mut last_ping = Instant::now();
    let mut last_abr_decrease = Instant::now() - Duration::from_secs(5);
    let mut last_congestion_seen = Instant::now();
    let mut last_abr_increase = Instant::now();
    let mut last_bytes = 0u64;
    let mut last_frames = 0u64;
    let mut pipeline_err: Option<String> = None;

    while !stop_flag.load(Ordering::SeqCst) {
        // Send periodic keepalive ping so the receiver's read timeout stays alive on static screens
        if last_ping.elapsed() >= Duration::from_secs(4) {
            last_ping = Instant::now();
            if tx.try_send(OutboundPacket::Ping).is_err()
                && stop_flag.load(Ordering::SeqCst)
            {
                break;
            }
        }

        // Check manual user target bitrate changes
        let desired_user_kbps = live_bitrate_kbps.load(Ordering::Relaxed);
        if desired_user_kbps != user_target_kbps {
            user_target_kbps = desired_user_kbps;
            applied_bitrate_kbps = desired_user_kbps;
            if let Some(ref enc) = vid_enc {
                apply_encoder_bitrate(enc, encoder_name, applied_bitrate_kbps, config.mode);
                log::info!("Live bitrate updated by user to {} kbps", applied_bitrate_kbps);
            }
        }

        // Adaptive Bitrate (ABR) controller: prevents Wi-Fi congestion freezes without dropping frames
        let abr_on = live_abr_enabled.load(Ordering::Relaxed);
        let outq = last_outq_bytes.load(Ordering::Relaxed);
        let write_ms = max_write_ms_window.swap(0, Ordering::Relaxed);
        let queued_v = pending_video.load(Ordering::Relaxed);

        if abr_on {
            let congested = outq > 160 * 1024 || write_ms >= 35 || queued_v >= 3;
            if congested {
                last_congestion_seen = Instant::now();
                if last_abr_decrease.elapsed() >= Duration::from_millis(800) {
                    let floor_kbps = 3000u32.min(user_target_kbps);
                    let next_kbps = (applied_bitrate_kbps * 3 / 4).max(floor_kbps);
                    if next_kbps < applied_bitrate_kbps {
                        applied_bitrate_kbps = next_kbps;
                        last_abr_decrease = Instant::now();
                        if let Some(ref enc) = vid_enc {
                            apply_encoder_bitrate(
                                enc,
                                encoder_name,
                                applied_bitrate_kbps,
                                config.mode,
                            );
                        }
                        log::info!(
                            "ABR congestion detected (outq={}KB, write={}ms, q={}): stepped bitrate down to {} kbps",
                            outq / 1024,
                            write_ms,
                            queued_v,
                            applied_bitrate_kbps
                        );
                    }
                }
            } else if applied_bitrate_kbps < user_target_kbps
                && outq < 48 * 1024
                && write_ms < 12
                && queued_v <= 1
                && last_congestion_seen.elapsed() >= Duration::from_secs(3)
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
                    log::info!("ABR network clear: ramped bitrate up to {} kbps", applied_bitrate_kbps);
                }
            }
        } else if applied_bitrate_kbps != user_target_kbps {
            applied_bitrate_kbps = user_target_kbps;
            if let Some(ref enc) = vid_enc {
                apply_encoder_bitrate(enc, encoder_name, applied_bitrate_kbps, config.mode);
            }
        }

        if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(100)) {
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
                    stop_flag.store(true, Ordering::SeqCst);
                    break;
                }
                MessageView::Eos(_) => {
                    log::info!("Pipeline EOS");
                    break;
                }
                _ => {}
            }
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

            if let Ok(mut s) = stats.lock() {
                s.bytes_sent = cur_bytes;
                s.video_frames = cur_frames;
                s.audio_chunks = audio_counter.load(Ordering::Relaxed);
                s.current_mbps = mbps;
                s.current_fps = fps_measured;
                s.effective_bitrate_kbps = applied_bitrate_kbps;
                s.abr_throttled = abr_on && applied_bitrate_kbps < user_target_kbps;
            }
        }
    }

    // Graceful teardown (always runs!)
    stop_flag.store(true, Ordering::SeqCst);
    let _ = pipeline.set_state(gst::State::Null);
    let _ = tx.try_send(OutboundPacket::Stop);
    drop(tx);

    let _ = v_handle.join();
    if let Some(h) = a_handle {
        let _ = h.join();
    }
    let _ = w_handle.join();

    if let Some(err_str) = pipeline_err {
        return Err(StreamError::GStreamerError(err_str));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vbv_sizing_is_tighter_in_game_mode() {
        let game_vbv = compute_vbv_kbps("nvh265enc", 18_000, StreamMode::Game);
        let smooth_vbv = compute_vbv_kbps("nvh265enc", 18_000, StreamMode::Smooth);
        assert!(game_vbv < smooth_vbv);
        assert_eq!(game_vbv, 3000);
        assert_eq!(smooth_vbv, 6000);
    }

    #[test]
    fn pipeline_queues_disable_default_10mb_byte_cap() {
        let cfg = StreamConfig {
            target_ip: "127.0.0.1".into(),
            target_port: 53320,
            target_name: "TV".into(),
            target_supports_h265: true,
            width: 3840,
            height: 2160,
            fps: 60,
            bitrate_kbps: 25_000,
            audio_enabled: true,
            encoder: EncoderChoice::Nvenc,
            codec: CodecChoice::H265,
            mode: StreamMode::Game,
            adaptive_bitrate: true,
        };
        let desc = build_pipeline_description(42, "nvh265enc", "h265", &cfg, false, true);
        assert!(desc.contains("max-size-bytes=0 max-size-time=0"));
        assert!(desc.contains("spatial-aq=false"));
        assert!(desc.contains("strict-gop=true"));
        assert!(desc.contains("h265parse config-interval=-1"));
        assert!(desc.contains("preset=p1"));
    }
}
