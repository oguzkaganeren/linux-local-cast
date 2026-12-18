use crate::crypto::{
    decode_hex, derive_session_key_v2, encode_hex, generate_random_nonce_hex, x25519,
    x25519_keypair, zeroize, StreamCipher,
};
use crate::protocol::{
    read_bounded_line, read_frame_maybe_encrypted, write_frame_maybe_encrypted, BenchAckPacket,
    DiscoveryProbe, HandshakeReply, ReceiverBeacon, ReceiverTelemetry, StartHandshake,
    DISCOVERY_PORT, FRAME_TYPE_AUDIO, FRAME_TYPE_BENCH, FRAME_TYPE_BENCH_ACK, FRAME_TYPE_PING,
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
/// Useful for verifying discovery, handshake, video decoding, and audio playback without a TV.
pub fn run_test_receiver(play_media: bool) -> Result<()> {
    if play_media {
        gst::init()?;
    }
    println!("=== LocalCast Test Receiver (Android TV Simulator) ===");
    println!(
        "UDP discovery port: {} | TCP stream port: {}",
        DISCOVERY_PORT, STREAM_PORT
    );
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
            "hdr10".to_string(),
            "av1".to_string(),
        ],
        audio_codecs: vec!["pcm_s16le".to_string(), "opus".to_string()],
        pin_required: false,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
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
                            println!(
                                "[Discovery] Received discovery probe from {}, replied.",
                                src
                            );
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
    let peer_ip = stream.peer_addr().ok().map(|a| a.ip());
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let line = read_bounded_line(&mut reader, MAX_HANDSHAKE_LINE_SIZE)?;
    let hs: StartHandshake = serde_json::from_str(line.trim())?;
    if hs.msg_type != "start" {
        anyhow::bail!("Unexpected handshake type: {}", hs.msg_type);
    }
    if hs.version != PROTOCOL_VERSION {
        anyhow::bail!("Unsupported protocol version: {}", hs.version);
    }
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

    if hs.benchmark {
        let reply = HandshakeReply {
            msg_type: "ok".to_string(),
            reason: None,
            udp_port: None,
            encrypted: false,
            enc_nonce: None,
            enc_pubkey: None,
            pair_token_enc: None,
        };
        writer.write_all(format!("{}\n", serde_json::to_string(&reply)?).as_bytes())?;
        writer.flush()?;

        let mut bench_start: Option<Instant> = None;
        let mut bench_bytes = 0u64;
        let mut prev_bench: Option<Instant> = None;
        let mut prev_delta_us: Option<i64> = None;
        let mut jitter_sum_us: u64 = 0;
        let mut jitter_samples: u64 = 0;
        loop {
            match read_frame_maybe_encrypted(&mut reader, None) {
                Ok((FRAME_TYPE_PING, pts_us, _)) => {
                    let _ = write_frame_maybe_encrypted(
                        &mut writer,
                        FRAME_TYPE_PONG,
                        pts_us,
                        &[],
                        None,
                    );
                    let _ = writer.flush();
                }
                Ok((FRAME_TYPE_BENCH, _, payload)) => {
                    let now = Instant::now();
                    if bench_start.is_none() {
                        bench_start = Some(now);
                    }
                    if let Some(prev) = prev_bench {
                        let delta_us = now.duration_since(prev).as_micros() as i64;
                        if let Some(prev_d) = prev_delta_us {
                            jitter_sum_us += (delta_us - prev_d).unsigned_abs();
                            jitter_samples += 1;
                        }
                        prev_delta_us = Some(delta_us);
                    }
                    prev_bench = Some(now);
                    bench_bytes += payload.len() as u64;
                }
                Ok((FRAME_TYPE_STOP, _, _)) => {
                    let dur_ms = bench_start
                        .map(|t| t.elapsed().as_millis() as u32)
                        .unwrap_or(1)
                        .max(1);
                    let avg_jitter_us = if jitter_samples > 0 {
                        (jitter_sum_us / jitter_samples) as u32
                    } else {
                        0
                    };
                    let ack = BenchAckPacket {
                        bytes_received: bench_bytes,
                        duration_ms: dur_ms,
                        jitter_us: avg_jitter_us,
                    };
                    let _ = write_frame_maybe_encrypted(
                        &mut writer,
                        FRAME_TYPE_BENCH_ACK,
                        0,
                        &ack.encode(),
                        None,
                    );
                    let _ = writer.flush();
                    break;
                }
                _ => break,
            }
        }
        return Ok(());
    }

    let (session_key, server_nonce_hex, server_pubkey_hex) = if hs.encrypt {
        let s_nonce_hex = generate_random_nonce_hex()?;
        let (mut s_sk, s_pk) = x25519_keypair()?;
        let c_nonce = hs
            .enc_nonce
            .as_deref()
            .and_then(decode_hex)
            .filter(|v| v.len() >= 8)
            .ok_or_else(|| anyhow::anyhow!("Missing/invalid client enc_nonce"))?;
        let c_pk: [u8; 32] = hs
            .enc_pubkey
            .as_deref()
            .and_then(decode_hex)
            .and_then(|v| v.try_into().ok())
            .ok_or_else(|| anyhow::anyhow!("Missing/invalid client enc_pubkey"))?;
        let s_nonce = decode_hex(&s_nonce_hex).ok_or_else(|| anyhow::anyhow!("Invalid nonce"))?;
        let mut shared =
            x25519(&s_sk, &c_pk).ok_or_else(|| anyhow::anyhow!("Invalid X25519 client key"))?;
        zeroize(&mut s_sk);
        let key = derive_session_key_v2(&shared, &[], &c_nonce, &s_nonce);
        zeroize(&mut shared);
        (Some(key), Some(s_nonce_hex), Some(encode_hex(&s_pk)))
    } else {
        (None, None, None)
    };
    let mut rx_cipher = session_key.map(StreamCipher::for_receiver);
    let mut tx_cipher = session_key.map(StreamCipher::for_receiver);

    let udp_sock = if hs.transport.eq_ignore_ascii_case("udp") {
        UdpSocket::bind(("0.0.0.0", UDP_VIDEO_PORT))
            .or_else(|_| UdpSocket::bind(("0.0.0.0", 0)))
            .ok()
    } else {
        None
    };
    let udp_port = udp_sock
        .as_ref()
        .and_then(|s| s.local_addr().ok())
        .map(|a| a.port());

    let reply = HandshakeReply {
        msg_type: "ok".to_string(),
        reason: None,
        udp_port,
        encrypted: session_key.is_some(),
        enc_nonce: server_nonce_hex,
        enc_pubkey: server_pubkey_hex,
        pair_token_enc: None,
    };
    writer.write_all(format!("{}\n", serde_json::to_string(&reply)?).as_bytes())?;
    writer.flush()?;

    // Optional local GStreamer player
    let mut pipeline_opt: Option<(gst::Pipeline, gst_app::AppSrc, Option<gst_app::AppSrc>)> = None;
    if play_media {
        let is_av1 = hs.video_codec.eq_ignore_ascii_case("av1");
        let is_hevc = hs.video_codec.eq_ignore_ascii_case("h265")
            || hs.video_codec.eq_ignore_ascii_case("hevc");
        let is_opus = hs.audio_format.eq_ignore_ascii_case("opus");
        let video_pipe = if is_av1 {
            "appsrc name=vsrc is-live=true format=time caps=video/x-av1,stream-format=obu-stream,alignment=tu ! \
             av1parse ! avdec_av1 ! videoconvert ! autovideosink sync=false"
        } else if is_hevc {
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
            .map_err(|_| anyhow::anyhow!("Pipeline downcast failed"))?;
        let vsrc = pipeline
            .by_name("vsrc")
            .ok_or_else(|| anyhow::anyhow!("vsrc element missing"))?
            .downcast::<gst_app::AppSrc>()
            .map_err(|_| anyhow::anyhow!("vsrc is not an AppSrc"))?;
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
            let mut reassembler = UdpFecReassembler::new(session_key);
            let mut buf = [0u8; 2048];
            while !stop.load(Ordering::SeqCst) {
                if let Ok((len, src)) = sock.recv_from(&mut buf) {
                    if peer_ip.is_some_and(|ip| src.ip() != ip) {
                        continue;
                    }
                    if let Some((_fid, pts_us, payload)) = reassembler.push_packet(&buf[..len]) {
                        let c = vc.fetch_add(1, Ordering::Relaxed) + 1;
                        if c.is_multiple_of(60) {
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
            let _ = write_frame_maybe_encrypted(
                &mut writer,
                FRAME_TYPE_STATS,
                0,
                &tel.encode(),
                tx_cipher.as_mut(),
            );
            let _ = writer.flush();
        }
        match read_frame_maybe_encrypted(&mut reader, rx_cipher.as_mut()) {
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
                        let _ = write_frame_maybe_encrypted(
                            &mut writer,
                            FRAME_TYPE_PONG,
                            pts_us,
                            &[],
                            tx_cipher.as_mut(),
                        );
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
