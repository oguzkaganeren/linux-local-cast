use crate::protocol::{
    read_bounded_line, read_frame, write_frame, DiscoveryProbe, HandshakeReply, ReceiverBeacon,
    ReceiverTelemetry, StartHandshake, DISCOVERY_PORT, FRAME_TYPE_AUDIO, FRAME_TYPE_PING,
    FRAME_TYPE_PONG, FRAME_TYPE_STATS, FRAME_TYPE_STOP, FRAME_TYPE_VIDEO, MAX_HANDSHAKE_LINE_SIZE,
    MULTICAST_ADDR, PROTOCOL_VERSION, STREAM_PORT, UDP_VIDEO_PORT,
};
use crate::udp_transport::UdpFecReassembler;
use anyhow::Result;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Runs a local test receiver on the same PC (simulates the Android TV app).
/// Useful for verifying discovery, handshake, H.264 decoding, and PCM playback without a TV.
pub fn run_test_receiver(play_media: bool) -> Result<()> {
    gst::init()?;
    println!("=== LocalCast Test Receiver (Android TV Simulator) ===");
    println!("UDP discovery port: {} | TCP stream port: {}", DISCOVERY_PORT, STREAM_PORT);
    println!(
        "Media playback: {}",
        if play_media {
            "ON (GStreamer)"
        } else {
            "OFF (Counters only)"
        }
    );

    // Start UDP Beacon Responder thread
    thread::spawn(|| {
        if let Err(e) = run_udp_beacon() {
            eprintln!("UDP beacon error: {}", e);
        }
    });

    // Listen for TCP stream connections
    let listener = TcpListener::bind(("0.0.0.0", STREAM_PORT))?;
    println!("Waiting for connection... (Press Ctrl+C to exit)");

    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let peer = stream.peer_addr().ok();
                println!("New connection: {:?}", peer);
                if let Err(e) = handle_client(stream, play_media) {
                    eprintln!("Connection closed: {:#}", e);
                }
                println!("Waiting for new connection...");
            }
            Err(e) => eprintln!("TCP accept error: {}", e),
        }
    }
    Ok(())
}

fn run_udp_beacon() -> Result<()> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_broadcast(true)?;
    let _ = socket.set_multicast_loop_v4(true);
    let addr = SocketAddr::from(([0, 0, 0, 0], DISCOVERY_PORT));
    socket.bind(&addr.into())?;

    if let Ok(mcast_ip) = MULTICAST_ADDR.parse::<Ipv4Addr>() {
        let _ = socket.join_multicast_v4(&mcast_ip, &Ipv4Addr::UNSPECIFIED);
    }

    let udp: UdpSocket = socket.into();
    udp.set_read_timeout(Some(Duration::from_millis(250)))?;
    println!("[Discovery] Listening on UDP 0.0.0.0:{}...", DISCOVERY_PORT);

    let beacon = ReceiverBeacon {
        msg_type: "localcast_receiver".to_string(),
        version: PROTOCOL_VERSION,
        id: "localcast-test-receiver".to_string(),
        name: "LocalCast Test TV (PC)".to_string(),
        model: "Linux Test Receiver".to_string(),
        stream_port: STREAM_PORT,
        width: 1920,
        height: 1080,
        codecs: vec![
            "h264".to_string(),
            "h265".to_string(),
            "h265_10bit".to_string(),
        ],
        audio_codecs: vec!["pcm_s16le".to_string(), "opus".to_string()],
        pin_required: false,
    };
    let beacon_bytes = serde_json::to_vec(&beacon)?;
    let bcast = SocketAddrV4::new(Ipv4Addr::BROADCAST, DISCOVERY_PORT);
    let mcast = SocketAddrV4::new(MULTICAST_ADDR.parse()?, DISCOVERY_PORT);

    let mut buf = [0u8; 2048];
    let mut last_beacon = std::time::Instant::now() - Duration::from_secs(5);
    loop {
        if last_beacon.elapsed() >= Duration::from_millis(1500) {
            let _ = udp.send_to(&beacon_bytes, bcast);
            let _ = udp.send_to(&beacon_bytes, mcast);
            last_beacon = std::time::Instant::now();
        }

        match udp.recv_from(&mut buf) {
            Ok((len, src)) => {
                if let Ok(text) = std::str::from_utf8(&buf[..len]) {
                    if let Ok(probe) = serde_json::from_str::<DiscoveryProbe>(text) {
                        if probe.msg_type == "localcast_discover" {
                            println!("[Discovery] Received discovery probe from {}, replied.", src);
                            let _ = udp.send_to(&beacon_bytes, src);
                        }
                    }
                }
            }
            Err(_) => {}
        }
    }
}

fn handle_client(stream: TcpStream, play_media: bool) -> Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let line = read_bounded_line(&mut reader, MAX_HANDSHAKE_LINE_SIZE)?;
    let hs: StartHandshake = serde_json::from_str(line.trim())?;
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(15)))?;
    println!(
        "Handshake succeeded: {} -> {}x{}@{}fps | Codec: {} | Transport: {} | Audio: {} ({}) | LowLatency: {}",
        hs.sender_name,
        hs.width,
        hs.height,
        hs.fps,
        hs.video_codec,
        hs.transport,
        hs.audio_enabled,
        hs.audio_format,
        hs.low_latency
    );

    let udp_sock = if hs.transport.eq_ignore_ascii_case("udp") {
        UdpSocket::bind(("0.0.0.0", UDP_VIDEO_PORT))
            .or_else(|_| UdpSocket::bind(("0.0.0.0", 0)))
            .ok()
    } else {
        None
    };
    let udp_port = udp_sock.as_ref().and_then(|s| s.local_addr().ok()).map(|a| a.port());

    let reply = HandshakeReply {
        msg_type: "ok".to_string(),
        reason: None,
        udp_port,
    };
    writer.write_all(format!("{}\n", serde_json::to_string(&reply)?).as_bytes())?;
    writer.flush()?;

    // Optional local GStreamer player
    let mut pipeline_opt: Option<(gst::Pipeline, gst_app::AppSrc, Option<gst_app::AppSrc>)> = None;
    if play_media {
        let is_hevc = hs.video_codec.eq_ignore_ascii_case("h265")
            || hs.video_codec.eq_ignore_ascii_case("hevc");
        let is_opus = hs.audio_format.eq_ignore_ascii_case("opus");
        let video_pipe = if is_hevc {
            "appsrc name=vsrc is-live=true format=time caps=video/x-h265,stream-format=byte-stream,alignment=au ! \
             h265parse ! avdec_h265 ! videoconvert ! autovideosink sync=false"
        } else {
            "appsrc name=vsrc is-live=true format=time caps=video/x-h264,stream-format=byte-stream,alignment=au ! \
             h264parse ! avdec_h264 ! videoconvert ! autovideosink sync=false"
        };
        let desc = if hs.audio_enabled {
            let audio_pipe = if is_opus {
                "appsrc name=asrc is-live=true format=time caps=audio/x-opus,channel-mapping-family=0 ! \
                 opusparse ! opusdec ! audioconvert ! autoaudiosink sync=false"
            } else {
                "appsrc name=asrc is-live=true format=time caps=audio/x-raw,format=S16LE,rate=48000,channels=2,layout=interleaved ! \
                 audioconvert ! autoaudiosink sync=false"
            };
            format!("{} {}", video_pipe, audio_pipe)
        } else {
            video_pipe.to_string()
        };
        let pipeline = gst::parse::launch(&desc)?
            .downcast::<gst::Pipeline>()
            .unwrap();
        let vsrc = pipeline
            .by_name("vsrc")
            .unwrap()
            .downcast::<gst_app::AppSrc>()
            .unwrap();
        let asrc = pipeline
            .by_name("asrc")
            .and_then(|e| e.downcast::<gst_app::AppSrc>().ok());
        pipeline.set_state(gst::State::Playing)?;
        pipeline_opt = Some((pipeline, vsrc, asrc));
    }

    let stop_udp = Arc::new(AtomicBool::new(false));
    let v_count = Arc::new(AtomicU64::new(0));
    let udp_handle = udp_sock.map(|sock| {
        let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
        let stop = stop_udp.clone();
        let vc = v_count.clone();
        let vsrc_opt = pipeline_opt.as_ref().map(|(_, vsrc, _)| vsrc.clone());
        thread::spawn(move || {
            let mut reassembler = UdpFecReassembler::new();
            let mut buf = [0u8; 2048];
            while !stop.load(Ordering::SeqCst) {
                match sock.recv_from(&mut buf) {
                    Ok((len, _)) => {
                        if let Some((_fid, pts_us, payload)) = reassembler.push_packet(&buf[..len]) {
                            let c = vc.fetch_add(1, Ordering::Relaxed) + 1;
                            if c % 60 == 0 {
                                println!("Received UDP+FEC video frames: {}", c);
                            }
                            if let Some(ref vsrc) = vsrc_opt {
                                let mut gbuf = gst::Buffer::from_slice(payload);
                                if let Some(b) = gbuf.get_mut() {
                                    b.set_pts(gst::ClockTime::from_useconds(pts_us));
                                }
                                let _ = vsrc.push_buffer(gbuf);
                            }
                        }
                    }
                    Err(_) => {}
                }
            }
        })
    });

    let mut a_count = 0u64;
    let mut last_stats = Instant::now();
    let mut last_v_for_stats = 0u64;
    loop {
        if hs.feedback && last_stats.elapsed() >= Duration::from_secs(1) {
            let cur_v = v_count.load(Ordering::Relaxed);
            let elapsed = last_stats.elapsed().as_secs_f64();
            let fps_x10 = (((cur_v - last_v_for_stats) as f64 / elapsed) * 10.0) as u16;
            last_v_for_stats = cur_v;
            last_stats = Instant::now();
            let tel = ReceiverTelemetry {
                render_fps_x10: fps_x10,
                decode_us_avg: 1500,
                dropped_frames: 0,
                queue_depth: 0,
            };
            let _ = write_frame(&mut writer, FRAME_TYPE_STATS, 0, &tel.encode());
            let _ = writer.flush();
        }
        match read_frame(&mut reader) {
            Ok((ftype, pts_us, payload)) => match ftype {
                FRAME_TYPE_VIDEO => {
                    let c = v_count.fetch_add(1, Ordering::Relaxed) + 1;
                    if c % 60 == 0 {
                        println!("Received video frames: {} | audio chunks: {}", c, a_count);
                    }
                    if let Some((_, ref vsrc, _)) = pipeline_opt {
                        let mut buf = gst::Buffer::from_slice(payload);
                        if let Some(b) = buf.get_mut() {
                            b.set_pts(gst::ClockTime::from_useconds(pts_us));
                        }
                        let _ = vsrc.push_buffer(buf);
                    }
                }
                FRAME_TYPE_AUDIO => {
                    a_count += 1;
                    if let Some((_, _, Some(ref asrc))) = pipeline_opt {
                        let mut buf = gst::Buffer::from_slice(payload);
                        if let Some(b) = buf.get_mut() {
                            b.set_pts(gst::ClockTime::from_useconds(pts_us));
                        }
                        let _ = asrc.push_buffer(buf);
                    }
                }
                FRAME_TYPE_PING => {
                    if hs.feedback {
                        let _ = write_frame(&mut writer, FRAME_TYPE_PONG, pts_us, &[]);
                        let _ = writer.flush();
                    }
                }
                FRAME_TYPE_STOP => {
                    println!("Sender stopped the stream.");
                    break;
                }
                _ => {}
            },
            Err(e) => {
                println!(
                    "Stream disconnected ({}). Total video frames: {}, audio chunks: {}",
                    e,
                    v_count.load(Ordering::Relaxed),
                    a_count
                );
                break;
            }
        }
    }

    stop_udp.store(true, Ordering::SeqCst);
    if let Some(h) = udp_handle {
        let _ = h.join();
    }
    if let Some((p, _, _)) = pipeline_opt {
        let _ = p.set_state(gst::State::Null);
    }
    Ok(())
}
