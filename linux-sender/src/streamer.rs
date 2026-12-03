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
use std::os::fd::IntoRawFd;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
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

#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub target_ip: String,
    pub target_port: u16,
    pub target_name: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub audio_enabled: bool,
    pub encoder: EncoderChoice,
}

#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    pub state: StreamState,
    pub active_encoder: String,
    pub bytes_sent: u64,
    pub video_frames: u64,
    pub audio_chunks: u64,
    pub current_mbps: f64,
    pub last_error: Option<StreamError>,
}

pub struct ActiveStream {
    stop_flag: Arc<AtomicBool>,
    finished_flag: Arc<AtomicBool>,
    live_bitrate_kbps: Arc<AtomicU32>,
    live_audio_enabled: Arc<AtomicBool>,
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

    pub fn is_running(&self) -> bool {
        !self.finished_flag.load(Ordering::SeqCst)
    }

    pub fn snapshot(&self) -> StreamStats {
        self.stats.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

pub fn detect_best_encoder(choice: EncoderChoice) -> &'static str {
    let has = |name: &str| gst::ElementFactory::find(name).is_some();
    match choice {
        EncoderChoice::Nvenc if has("nvh264enc") => "nvh264enc",
        EncoderChoice::Vaapi if has("vah264enc") => "vah264enc",
        EncoderChoice::X264 => "x264enc",
        _ => {
            if has("nvh264enc") {
                "nvh264enc"
            } else if has("vah264enc") {
                "vah264enc"
            } else {
                "x264enc"
            }
        }
    }
}

fn build_encoder_pipeline_snippet(
    encoder: &str,
    bitrate_kbps: u32,
    width: u32,
    height: u32,
    fps: u32,
) -> String {
    // 3-second GOP over reliable TCP eliminates 1-second keyframe quality pumping and Wi-Fi spikes
    let gop = (fps.max(1) * 3).min(300);
    match encoder {
        "nvh264enc" => {
            let vbv_kbps = (bitrate_kbps / 2).max(1000);
            // Use faster p3 preset above 1080p so 1440p/4K60 encoding never competes with GPU games
            let preset = if width * height > 1920 * 1080 {
                "p3"
            } else {
                "p4"
            };
            format!(
                "nvh264enc name=vid_enc preset={} tune=ultra-low-latency rc-mode=cbr zerolatency=true bframes=0 bitrate={} vbv-buffer-size={} gop-size={} repeat-sequence-header=true spatial-aq=true",
                preset, bitrate_kbps, vbv_kbps, gop
            )
        }
        "vah264enc" => format!(
            "vah264enc name=vid_enc rate-control=cbr bitrate={} cpb-size={} key-int-max={} b-frames=0 ref-frames=1 target-usage=4 cabac=true",
            bitrate_kbps, bitrate_kbps, gop
        ),
        _ => format!(
            "x264enc name=vid_enc tune=zerolatency speed-preset=superfast bitrate={} vbv-buf-capacity=300 key-int-max={} bframes=0 byte-stream=true",
            bitrate_kbps, gop
        ),
    }
}

fn build_video_preprocess_snippet(encoder: &str, width: u32, height: u32, fps: u32) -> String {
    // On Intel/AMD VA-API, use GPU-accelerated vapostproc + VAMemory for zero-copy scaling & NV12 conversion.
    if encoder == "vah264enc" && gst::ElementFactory::find("vapostproc").is_some() {
        format!(
            "videorate drop-only=true max-rate={} ! \
             vapostproc ! \
             video/x-raw(memory:VAMemory),format=NV12,width={},height={},framerate={}/1",
            fps, width, height, fps
        )
    } else if encoder == "nvh264enc" {
        // NVENC natively accepts BGRx/BGRA/RGBA/RGBx and converts to 4:2:0 on GPU,
        // allowing videoconvert to run in 0% CPU passthrough mode (huge win for 4K60 games!).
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

pub fn start_streaming(config: StreamConfig) -> ActiveStream {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let finished_flag = Arc::new(AtomicBool::new(false));
    let live_bitrate_kbps = Arc::new(AtomicU32::new(config.bitrate_kbps));
    let live_audio_enabled = Arc::new(AtomicBool::new(config.audio_enabled));
    let stats = Arc::new(Mutex::new(StreamStats {
        state: StreamState::WaitingForScreenSelection,
        ..Default::default()
    }));

    let stop_clone = stop_flag.clone();
    let finished_clone = finished_flag.clone();
    let bitrate_clone = live_bitrate_kbps.clone();
    let audio_clone = live_audio_enabled.clone();
    let stats_clone = stats.clone();

    thread::spawn(move || {
        let res = run_stream_session(
            config,
            stop_clone.clone(),
            bitrate_clone,
            audio_clone,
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

fn run_stream_session(
    config: StreamConfig,
    stop_flag: Arc<AtomicBool>,
    live_bitrate_kbps: Arc<AtomicU32>,
    live_audio_enabled: Arc<AtomicBool>,
    stats: Arc<Mutex<StreamStats>>,
) -> Result<(), StreamError> {
    // 1. Request Wayland ScreenCast via XDG Desktop Portal using the shared process-wide runtime.
    let rt = shared_tokio_rt();

    let portal_cast = rt.block_on(request_screen_cast())?;
    let session_result = run_with_portal_cast(
        config,
        stop_flag,
        live_bitrate_kbps,
        live_audio_enabled,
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
    stats: Arc<Mutex<StreamStats>>,
    portal_cast: &crate::portal::PortalScreenCast,
) -> Result<(), StreamError> {
    if stop_flag.load(Ordering::SeqCst) {
        return Ok(());
    }

    // 2. Connect to Android TV Receiver over TCP
    let addr = format!("{}:{}", config.target_ip, config.target_port);
    set_state(&stats, StreamState::Connecting { addr: addr.clone() });

    let sock_addr = addr
        .parse()
        .map_err(|e: std::net::AddrParseError| StreamError::InvalidAddress(e.to_string()))?;
    let stream = TcpStream::connect_timeout(&sock_addr, Duration::from_secs(5)).map_err(|e| {
        StreamError::ConnectFailed {
            addr: addr.clone(),
            detail: e.to_string(),
        }
    })?;
    stream
        .set_nodelay(true)
        .map_err(|e| StreamError::Internal(e.to_string()))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| StreamError::Internal(e.to_string()))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| StreamError::Internal(e.to_string()))?;

    let sender_name = hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "Linux".to_string());

    // Always attach audio monitor if available so user can mute/unmute live during streaming
    let audio_monitor = get_default_audio_monitor();
    let actual_audio_enabled = audio_monitor.is_some();

    let handshake = StartHandshake {
        msg_type: "start".to_string(),
        version: PROTOCOL_VERSION,
        width: config.width,
        height: config.height,
        fps: config.fps,
        video_codec: "h264".to_string(),
        audio_enabled: actual_audio_enabled,
        audio_sample_rate: 48000,
        audio_channels: 2,
        audio_format: "pcm_s16le".to_string(),
        sender_name,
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

    // Read JSON reply line (bounded to prevent unbounded allocation from a misbehaving peer)
    let mut reader = BufReader::new(stream);
    let reply_line = read_bounded_line(&mut reader, MAX_HANDSHAKE_LINE_SIZE)
        .map_err(|e| StreamError::TvNoResponse(e.to_string()))?;
    let reply: HandshakeReply = serde_json::from_str(reply_line.trim())
        .map_err(|e| StreamError::TvInvalidResponse(e.to_string()))?;
    if reply.msg_type != "ok" {
        return Err(StreamError::TvRejected(reply.reason));
    }

    // 3. Build GStreamer Pipeline
    let encoder_name = detect_best_encoder(config.encoder);
    let preprocess_snippet =
        build_video_preprocess_snippet(encoder_name, config.width, config.height, config.fps);
    let enc_snippet = build_encoder_pipeline_snippet(
        encoder_name,
        config.bitrate_kbps,
        config.width,
        config.height,
        config.fps,
    );

    // Note: Raw frame dropping happens BEFORE the encoder (`leaky=downstream`).
    // Post-encoder `video_sink` MUST use `drop=false` so encoded H.264 P-frames are never
    // dropped (which would corrupt the stream until the next IDR keyframe).
    // `profile=high` guarantees standard 4:2:0 output decodable by all Android TV hardware decoders.
    // `fd` on `pipewiresrc` and `device` on `pulsesrc` are assigned programmatically after launch
    // to prevent FD leaks on parse failure and avoid GStreamer pipeline string injection.
    let video_branch = format!(
        "pipewiresrc name=pw_src path=\"{}\" do-timestamp=true keepalive-time=1000 ! \
         queue max-size-buffers=3 leaky=downstream ! \
         {} ! \
         queue max-size-buffers=2 leaky=downstream ! \
         {} ! \
         h264parse config-interval=-1 ! \
         video/x-h264,profile=high,stream-format=byte-stream,alignment=au ! \
         appsink name=video_sink sync=false drop=false max-buffers=8 emit-signals=false",
        portal_cast.node_id, preprocess_snippet, enc_snippet
    );

    let full_pipeline_desc = if audio_monitor.is_some() {
        format!(
            "{}  pulsesrc name=audio_src buffer-time=20000 latency-time=10000 ! \
             queue max-size-buffers=8 leaky=downstream ! \
             audioconvert ! audioresample ! \
             audio/x-raw,format=S16LE,rate=48000,channels=2 ! \
             appsink name=audio_sink sync=false drop=true max-buffers=8 emit-signals=false",
            video_branch
        )
    } else {
        video_branch
    };

    log::info!("Starting GStreamer pipeline: {}", full_pipeline_desc);

    let pipeline = gst::parse::launch(&full_pipeline_desc)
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

    // Start pipeline BEFORE spawning reader threads so any error cleans up immediately!
    if let Err(err) = pipeline.set_state(gst::State::Playing) {
        let detail = drain_bus_error(&pipeline).unwrap_or_else(|| format!("{}", err));
        let _ = pipeline.set_state(gst::State::Null);
        let _ = write_frame(&mut writer_stream, FRAME_TYPE_STOP, 0, &[]);
        let _ = writer_stream.flush();
        return Err(StreamError::PipelineStartFailed(detail));
    }

    if let Ok(mut s) = stats.lock() {
        s.active_encoder = encoder_name.to_string();
        s.state = StreamState::Streaming {
            target_name: config.target_name.clone(),
            encoder: encoder_name.to_string(),
        };
    }

    // Coalesce 13-byte frame header + payload into a single TCP send per frame (with TCP_NODELAY)
    let shared_writer = Arc::new(Mutex::new(BufWriter::with_capacity(
        256 * 1024,
        writer_stream,
    )));
    let bytes_counter = Arc::new(AtomicU64::new(0));
    let video_counter = Arc::new(AtomicU64::new(0));
    let audio_counter = Arc::new(AtomicU64::new(0));
    let start_instant = Instant::now();

    // Video pulling thread
    let v_writer = shared_writer.clone();
    let v_stop = stop_flag.clone();
    let v_bytes = bytes_counter.clone();
    let v_frames = video_counter.clone();
    let v_handle = thread::spawn(move || {
        while !v_stop.load(Ordering::SeqCst) {
            match video_sink.try_pull_sample(gst::ClockTime::from_mseconds(200)) {
                Some(sample) => {
                    if let Some(buffer) = sample.buffer() {
                        if let Ok(map) = buffer.map_readable() {
                            let pts_us = buffer
                                .pts()
                                .map(|t| t.useconds())
                                .unwrap_or_else(|| start_instant.elapsed().as_micros() as u64);
                            let data = map.as_slice();
                            let write_res = match v_writer.lock() {
                                Ok(mut w) => write_frame(&mut *w, FRAME_TYPE_VIDEO, pts_us, data)
                                    .and_then(|_| w.flush()),
                                Err(_) => Err(std::io::Error::new(
                                    std::io::ErrorKind::Other,
                                    "writer lock poisoned",
                                )),
                            };
                            if let Err(e) = write_res {
                                log::warn!("Video TCP write failed: {}", e);
                                v_stop.store(true, Ordering::SeqCst);
                                break;
                            }
                            v_bytes.fetch_add(data.len() as u64 + 13, Ordering::Relaxed);
                            v_frames.fetch_add(1, Ordering::Relaxed);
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

    // Audio pulling thread (if audio monitor is attached; gated by live_audio_enabled)
    let a_handle = audio_sink.map(|a_sink| {
        let a_writer = shared_writer.clone();
        let a_stop = stop_flag.clone();
        let a_enabled = live_audio_enabled.clone();
        let a_bytes = bytes_counter.clone();
        let a_chunks = audio_counter.clone();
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
                                let data = map.as_slice();
                                let write_res = match a_writer.lock() {
                                    Ok(mut w) => {
                                        write_frame(&mut *w, FRAME_TYPE_AUDIO, pts_us, data)
                                            .and_then(|_| w.flush())
                                    }
                                    Err(_) => Err(std::io::Error::new(
                                        std::io::ErrorKind::Other,
                                        "writer lock poisoned",
                                    )),
                                };
                                if let Err(e) = write_res {
                                    log::warn!("Audio TCP write failed: {}", e);
                                    a_stop.store(true, Ordering::SeqCst);
                                    break;
                                }
                                a_bytes.fetch_add(data.len() as u64 + 13, Ordering::Relaxed);
                                a_chunks.fetch_add(1, Ordering::Relaxed);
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

    // Monitor bus, apply live bitrate updates, & update telemetry stats
    let vid_enc = pipeline.by_name("vid_enc");
    let mut applied_bitrate = config.bitrate_kbps;
    let bus = pipeline.bus().expect("Pipeline bus");
    let mut last_tick = Instant::now();
    let mut last_ping = Instant::now();
    let mut last_bytes = 0u64;
    let mut pipeline_err: Option<String> = None;

    while !stop_flag.load(Ordering::SeqCst) {
        // Send periodic keepalive ping so the receiver's read timeout stays alive on static screens
        if last_ping.elapsed() >= Duration::from_secs(4) {
            last_ping = Instant::now();
            if let Ok(mut w) = shared_writer.lock() {
                if let Err(e) = write_frame(&mut *w, FRAME_TYPE_PING, 0, &[]).and_then(|_| w.flush()) {
                    log::warn!("Keepalive ping write failed: {}", e);
                    stop_flag.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }
        let desired_bitrate = live_bitrate_kbps.load(Ordering::Relaxed);
        if desired_bitrate != applied_bitrate {
            if let Some(ref enc) = vid_enc {
                enc.set_property("bitrate", desired_bitrate);
                if encoder_name == "nvh264enc" {
                    let vbv_kbps = (desired_bitrate / 2).max(1000);
                    enc.set_property("vbv-buffer-size", vbv_kbps);
                } else if encoder_name == "vah264enc" {
                    enc.set_property("cpb-size", desired_bitrate);
                }
                log::info!("Live bitrate updated to {} kbps", desired_bitrate);
            }
            applied_bitrate = desired_bitrate;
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
            let delta = cur_bytes.saturating_sub(last_bytes);
            let mbps = (delta as f64 * 8.0) / (elapsed * 1_000_000.0);
            last_bytes = cur_bytes;
            last_tick = Instant::now();

            if let Ok(mut s) = stats.lock() {
                s.bytes_sent = cur_bytes;
                s.video_frames = video_counter.load(Ordering::Relaxed);
                s.audio_chunks = audio_counter.load(Ordering::Relaxed);
                s.current_mbps = mbps;
            }
        }
    }

    // Graceful teardown (always runs!)
    stop_flag.store(true, Ordering::SeqCst);
    let _ = pipeline.set_state(gst::State::Null);
    if let Ok(mut w) = shared_writer.lock() {
        let _ = write_frame(&mut *w, FRAME_TYPE_STOP, 0, &[]);
        let _ = w.flush();
    }

    let _ = v_handle.join();
    if let Some(h) = a_handle {
        let _ = h.join();
    }

    if let Some(err_str) = pipeline_err {
        return Err(StreamError::GStreamerError(err_str));
    }
    Ok(())
}
