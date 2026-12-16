use crate::protocol::{
    read_bounded_line, read_frame, write_frame, BenchAckPacket, HandshakeReply, StartHandshake,
    FRAME_TYPE_BENCH, FRAME_TYPE_BENCH_ACK, FRAME_TYPE_PING, FRAME_TYPE_PONG, FRAME_TYPE_STOP,
    MAX_HANDSHAKE_LINE_SIZE, PROTOCOL_VERSION,
};
use crate::streamer::TransportChoice;
use std::io::{BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct BenchmarkResult {
    pub target_name: String,
    pub target_ip: String,
    pub rtt_ms: f64,
    pub jitter_ms: f64,
    pub throughput_mbps: f64,
    pub recommended_bitrate_mbps: u32,
    pub recommended_transport: TransportChoice,
}

#[derive(Debug, Clone, Default)]
pub struct BenchmarkState {
    pub running: bool,
    pub result: Option<BenchmarkResult>,
    pub error: Option<String>,
}

/// Computes an ideal bitrate (6/12/18/25/40 Mbps) and transport recommendation from measured LAN metrics.
pub fn recommend_stream_profile(
    throughput_mbps: f64,
    rtt_ms: f64,
    jitter_ms: f64,
) -> (u32, TransportChoice) {
    // Keep ~45% safety headroom for Wi-Fi bursts & keyframe spikes
    let usable = throughput_mbps * 0.45;
    let bitrate = if usable >= 42.0 {
        40
    } else if usable >= 26.0 {
        25
    } else if usable >= 18.0 {
        18
    } else if usable >= 12.0 {
        12
    } else {
        6
    };
    // Recommend UDP+FEC when LAN RTT & jitter are low (clean 5GHz/Ethernet), otherwise TCP for reliability
    let transport = if rtt_ms <= 8.0 && jitter_ms <= 4.0 && throughput_mbps >= 35.0 {
        TransportChoice::Udp
    } else {
        TransportChoice::Tcp
    };
    (bitrate, transport)
}

pub fn start_lan_benchmark(
    target_ip: String,
    target_port: u16,
    target_name: String,
    sender_id: String,
    pin: Option<String>,
    state: Arc<Mutex<BenchmarkState>>,
) {
    {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        if s.running {
            return;
        }
        s.running = true;
        s.result = None;
        s.error = None;
    }

    thread::spawn(move || {
        let outcome = run_benchmark_blocking(&target_ip, target_port, &target_name, &sender_id, pin);
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.running = false;
        match outcome {
            Ok(res) => {
                s.result = Some(res);
                s.error = None;
            }
            Err(e) => {
                s.error = Some(e);
            }
        }
    });
}

fn run_benchmark_blocking(
    target_ip: &str,
    target_port: u16,
    target_name: &str,
    sender_id: &str,
    pin: Option<String>,
) -> Result<BenchmarkResult, String> {
    let addr: SocketAddr = format!("{}:{}", target_ip, target_port)
        .parse()
        .map_err(|e| format!("Invalid address: {}", e))?;
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(4))
        .map_err(|e| format!("Connect failed: {}", e))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(4)));

    let hs = StartHandshake {
        msg_type: "start".to_string(),
        version: PROTOCOL_VERSION,
        width: 1920,
        height: 1080,
        fps: 60,
        video_codec: "h264".to_string(),
        low_latency: true,
        transport: "tcp".to_string(),
        feedback: true,
        diag_log: false,
        hdr: false,
        encrypt: false,
        enc_nonce: None,
        benchmark: true,
        audio_enabled: false,
        audio_sample_rate: 48000,
        audio_channels: 2,
        audio_format: "pcm_s16le".to_string(),
        sender_name: "LocalCast Benchmark".to_string(),
        sender_id: sender_id.to_string(),
        pin: pin.filter(|p| !p.trim().is_empty()),
    };

    let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);

    let line = format!(
        "{}\n",
        serde_json::to_string(&hs).map_err(|e| e.to_string())?
    );
    writer
        .write_all(line.as_bytes())
        .and_then(|_| writer.flush())
        .map_err(|e| format!("Handshake write failed: {}", e))?;

    let reply_line = read_bounded_line(&mut reader, MAX_HANDSHAKE_LINE_SIZE)
        .map_err(|e| format!("No response from TV: {}", e))?;
    let reply: HandshakeReply = serde_json::from_str(reply_line.trim())
        .map_err(|e| format!("Invalid TV reply: {}", e))?;
    if reply.msg_type != "ok" {
        return Err(reply
            .reason
            .unwrap_or_else(|| format!("TV rejected benchmark ({})", reply.msg_type)));
    }

    // Phase 1: 10x Ping/Pong RTT & Jitter probes
    let mut rtts_ms: Vec<f64> = Vec::with_capacity(10);
    for seq in 1u64..=10 {
        let t0 = Instant::now();
        write_frame(&mut writer, FRAME_TYPE_PING, seq, &[])
            .and_then(|_| writer.flush())
            .map_err(|e| format!("Ping write failed: {}", e))?;
        let (ft, _pts, _payload) =
            read_frame(&mut reader).map_err(|e| format!("Pong read failed: {}", e))?;
        if ft == FRAME_TYPE_PONG {
            rtts_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }

    let rtt_ms = if rtts_ms.is_empty() {
        1.0
    } else {
        rtts_ms.iter().sum::<f64>() / rtts_ms.len() as f64
    };
    let mut jitter_ms = 0.0;
    if rtts_ms.len() >= 2 {
        let mut diffs = 0.0;
        for w in rtts_ms.windows(2) {
            diffs += (w[1] - w[0]).abs();
        }
        jitter_ms = diffs / (rtts_ms.len() - 1) as f64;
    }

    // Phase 2: 1.2s sustained 64 KiB burst throughput measurement
    let chunk = vec![0xA5u8; 64 * 1024];
    let burst_start = Instant::now();
    let mut sent_bytes = 0u64;
    while burst_start.elapsed() < Duration::from_millis(1200) {
        write_frame(
            &mut writer,
            FRAME_TYPE_BENCH,
            burst_start.elapsed().as_micros() as u64,
            &chunk,
        )
        .map_err(|e| format!("Benchmark burst failed: {}", e))?;
        sent_bytes += chunk.len() as u64;
    }
    let _ = write_frame(&mut writer, FRAME_TYPE_STOP, 0, &[]);
    let _ = writer.flush();
    let local_elapsed = burst_start.elapsed().as_secs_f64().max(0.05);

    // Read TV's BenchAck summary if returned cleanly
    let mut throughput_mbps = (sent_bytes as f64 * 8.0) / (local_elapsed * 1_000_000.0);
    if let Ok((FRAME_TYPE_BENCH_ACK, _, payload)) = read_frame(&mut reader) {
        if let Some(ack) = BenchAckPacket::decode(&payload) {
            if ack.duration_ms > 50 && ack.bytes_received > 0 {
                throughput_mbps =
                    (ack.bytes_received as f64 * 8.0) / ((ack.duration_ms as f64 / 1000.0) * 1_000_000.0);
            }
            if ack.jitter_us > 0 {
                jitter_ms = jitter_ms.max(ack.jitter_us as f64 / 1000.0);
            }
        }
    }

    let (recommended_bitrate_mbps, recommended_transport) =
        recommend_stream_profile(throughput_mbps, rtt_ms, jitter_ms);

    Ok(BenchmarkResult {
        target_name: target_name.to_string(),
        target_ip: target_ip.to_string(),
        rtt_ms,
        jitter_ms,
        throughput_mbps,
        recommended_bitrate_mbps,
        recommended_transport,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_recommendations_scale_with_lan_speed_and_jitter() {
        let (br_fast, tr_fast) = recommend_stream_profile(120.0, 2.0, 0.8);
        assert_eq!(br_fast, 40);
        assert_eq!(tr_fast, TransportChoice::Udp);

        let (br_mid, tr_mid) = recommend_stream_profile(45.0, 12.0, 6.0);
        assert_eq!(br_mid, 18);
        assert_eq!(tr_mid, TransportChoice::Tcp);

        let (br_slow, tr_slow) = recommend_stream_profile(15.0, 20.0, 10.0);
        assert_eq!(br_slow, 6);
        assert_eq!(tr_slow, TransportChoice::Tcp);
    }
}
