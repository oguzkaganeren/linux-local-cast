use crate::protocol::{
    read_bounded_line, read_frame, DiscoveryProbe, HandshakeReply, ReceiverBeacon, StartHandshake,
    DISCOVERY_PORT, FRAME_TYPE_AUDIO, FRAME_TYPE_STOP, FRAME_TYPE_VIDEO, MAX_HANDSHAKE_LINE_SIZE,
    MULTICAST_ADDR, PROTOCOL_VERSION, STREAM_PORT,
};
use anyhow::Result;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::thread;
use std::time::Duration;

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
        codecs: vec!["h264".to_string(), "h265".to_string()],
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
        "Handshake succeeded: {} -> {}x{}@{}fps | Codec: {} | LowLatency: {} | Audio: {}",
        hs.sender_name, hs.width, hs.height, hs.fps, hs.video_codec, hs.low_latency, hs.audio_enabled
    );

    let reply = HandshakeReply {
        msg_type: "ok".to_string(),
        reason: None,
    };
    writer.write_all(format!("{}\n", serde_json::to_string(&reply)?).as_bytes())?;
    writer.flush()?;

    // Optional local GStreamer player
    let mut pipeline_opt: Option<(gst::Pipeline, gst_app::AppSrc, Option<gst_app::AppSrc>)> = None;
    if play_media {
        let is_hevc = hs.video_codec.eq_ignore_ascii_case("h265")
            || hs.video_codec.eq_ignore_ascii_case("hevc");
        let video_pipe = if is_hevc {
            "appsrc name=vsrc is-live=true format=time caps=video/x-h265,stream-format=byte-stream,alignment=au ! \
             h265parse ! avdec_h265 ! videoconvert ! autovideosink sync=false"
        } else {
            "appsrc name=vsrc is-live=true format=time caps=video/x-h264,stream-format=byte-stream,alignment=au ! \
             h264parse ! avdec_h264 ! videoconvert ! autovideosink sync=false"
        };
        let desc = if hs.audio_enabled {
            format!(
                "{} \
                 appsrc name=asrc is-live=true format=time caps=audio/x-raw,format=S16LE,rate=48000,channels=2,layout=interleaved ! \
                 audioconvert ! autoaudiosink sync=false",
                video_pipe
            )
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

    let mut v_count = 0u64;
    let mut a_count = 0u64;
    loop {
        match read_frame(&mut reader) {
            Ok((ftype, pts_us, payload)) => match ftype {
                FRAME_TYPE_VIDEO => {
                    v_count += 1;
                    if v_count % 60 == 0 {
                        println!("Received video frames: {} | audio chunks: {}", v_count, a_count);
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
                FRAME_TYPE_STOP => {
                    println!("Sender stopped the stream.");
                    break;
                }
                _ => {}
            },
            Err(e) => {
                println!("Stream disconnected ({}). Total video frames: {}, audio chunks: {}", e, v_count, a_count);
                break;
            }
        }
    }

    if let Some((p, _, _)) = pipeline_opt {
        let _ = p.set_state(gst::State::Null);
    }
    Ok(())
}
