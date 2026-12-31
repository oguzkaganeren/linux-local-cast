use crate::crypto::{
    compute_auth_proof, decode_hex, encode_hex, generate_random_nonce_hex, x25519, x25519_keypair,
    zeroize,
};
use crate::protocol::{
    read_bounded_line, read_frame, write_frame, AuthResponse, BenchAckPacket, HandshakeReply,
    StartHandshake, FRAME_TYPE_BENCH, FRAME_TYPE_BENCH_ACK, FRAME_TYPE_PING, FRAME_TYPE_PONG,
    FRAME_TYPE_STOP, MAX_HANDSHAKE_LINE_SIZE, PROTOCOL_VERSION,
};
use crate::settings::ResolutionPreset;
use crate::streamer::{AudioCodecChoice, CodecChoice, StreamMode, TransportChoice};
use std::io::{BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetCapabilities {
    pub width: u32,
    pub height: u32,
    pub supports_av1: bool,
    pub supports_h265: bool,
    pub supports_h265_10bit: bool,
    pub supports_opus: bool,
}

impl Default for TargetCapabilities {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            supports_av1: false,
            supports_h265: false,
            supports_h265_10bit: false,
            supports_opus: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkQuality {
    Excellent,
    Good,
    Fair,
    Weak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecommendationReason {
    ExcellentLink,
    GoodLink,
    JitteryLink,
    LimitedBandwidth,
    WeakLink,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkPhase {
    Connecting,
    MeasuringLatency,
    MeasuringBandwidth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecommendedSettings {
    pub resolution: ResolutionPreset,
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub mode: StreamMode,
    pub transport: TransportChoice,
    pub codec: CodecChoice,
    pub audio_codec: AudioCodecChoice,
    pub adaptive_bitrate: bool,
    pub color_10bit: bool,
}

#[derive(Debug, Clone)]
pub struct BenchmarkResult {
    pub target_name: String,
    pub target_ip: String,
    pub target_port: u16,
    pub target_caps: TargetCapabilities,
    pub rtt_min_ms: f64,
    pub rtt_ms: f64,
    pub rtt_p95_ms: f64,
    pub rtt_max_ms: f64,
    pub jitter_ms: f64,
    pub spike_count: usize,
    pub throughput_mbps: f64,
    pub quality: NetworkQuality,
    pub reason: RecommendationReason,
    pub recommendation: RecommendedSettings,
}

#[derive(Debug, Clone, Default)]
pub struct BenchmarkState {
    pub running: bool,
    pub phase: Option<BenchmarkPhase>,
    pub target_label: Option<String>,
    pub result: Option<BenchmarkResult>,
    pub applied: bool,
    pub error: Option<String>,
}

/// Evaluates network quality tier and computes a complete, target-aware stream profile
/// (resolution, FPS, bitrate, mode, transport, video/audio codec, ABR, 10-bit color).
pub fn recommend_stream_profile(
    throughput_mbps: f64,
    rtt_avg_ms: f64,
    rtt_p95_ms: f64,
    jitter_ms: f64,
    spike_count: usize,
    caps: TargetCapabilities,
) -> (NetworkQuality, RecommendationReason, RecommendedSettings) {
    let quality = if throughput_mbps >= 90.0
        && rtt_avg_ms <= 6.0
        && jitter_ms <= 2.5
        && rtt_p95_ms <= 12.0
        && spike_count <= 1
    {
        NetworkQuality::Excellent
    } else if throughput_mbps >= 45.0
        && rtt_avg_ms <= 12.0
        && jitter_ms <= 5.5
        && rtt_p95_ms <= 25.0
        && spike_count <= 2
    {
        NetworkQuality::Good
    } else if throughput_mbps >= 20.0 && rtt_avg_ms <= 25.0 && jitter_ms <= 12.0 {
        NetworkQuality::Fair
    } else {
        NetworkQuality::Weak
    };

    let jittery = jitter_ms > 7.5 || rtt_p95_ms > 28.0 || spike_count >= 3;

    // Keep ~45% safety headroom for Wi-Fi bursts & keyframe spikes; add extra margin on jittery links
    let headroom = if jittery { 0.36 } else { 0.45 };
    let usable = throughput_mbps * headroom;
    let bitrate_mbps = if usable >= 42.0 {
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

    // Recommend UDP+FEC only on clean, low-latency, low-jitter LAN/5GHz links; TCP otherwise
    let transport = if rtt_avg_ms <= 8.0
        && jitter_ms <= 4.0
        && rtt_p95_ms <= 18.0
        && spike_count <= 1
        && throughput_mbps >= 35.0
    {
        TransportChoice::Udp
    } else {
        TransportChoice::Tcp
    };

    // Game mode (tight VBV, ultra-low latency) when link is responsive and stable
    let mode =
        if rtt_avg_ms <= 12.0 && jitter_ms <= 5.0 && spike_count <= 2 && throughput_mbps >= 25.0 {
            StreamMode::Game
        } else {
            StreamMode::Smooth
        };

    let tv_is_4k = caps.width >= 3200 || caps.height >= 1800;
    let tv_is_1440p = caps.width >= 2400 || caps.height >= 1300;
    let tv_is_1080p = caps.width >= 1600 || caps.height >= 900;
    let efficient_codec = caps.supports_h265 || caps.supports_av1;

    let resolution = if throughput_mbps < 18.0
        || (quality == NetworkQuality::Weak && bitrate_mbps <= 6)
    {
        ResolutionPreset::Hd720
    } else if efficient_codec {
        if bitrate_mbps >= 25 && tv_is_4k && quality != NetworkQuality::Weak {
            ResolutionPreset::Uhd4k
        } else if bitrate_mbps >= 18 && (tv_is_1440p || tv_is_4k) && quality != NetworkQuality::Weak
        {
            ResolutionPreset::Qhd1440
        } else if bitrate_mbps >= 12 && tv_is_1080p {
            ResolutionPreset::Fhd1080
        } else {
            ResolutionPreset::Hd720
        }
    } else if bitrate_mbps >= 40 && tv_is_4k && quality != NetworkQuality::Weak {
        ResolutionPreset::Uhd4k
    } else if bitrate_mbps >= 25 && tv_is_1440p && quality != NetworkQuality::Weak {
        ResolutionPreset::Qhd1440
    } else if bitrate_mbps >= 12 && tv_is_1080p {
        ResolutionPreset::Fhd1080
    } else {
        ResolutionPreset::Hd720
    };

    let fps = if throughput_mbps < 12.0
        || rtt_avg_ms > 35.0
        || (throughput_mbps < 20.0 && jitter_ms > 10.0)
    {
        30
    } else {
        60
    };

    // Prioritize H.265 when receiver supports it and bandwidth or 4K resolution benefits from HEVC;
    // otherwise use Auto so the sender picks the best mutually supported hardware codec.
    let codec = if caps.supports_h265
        && !caps.supports_av1
        && (bitrate_mbps <= 18 || resolution == ResolutionPreset::Uhd4k)
    {
        CodecChoice::H265
    } else {
        CodecChoice::Auto
    };

    // Opus saves ~1.4 Mbps vs uncompressed PCM on slower Wi-Fi links
    let audio_codec = if caps.supports_opus && throughput_mbps < 60.0 {
        AudioCodecChoice::Opus
    } else {
        AudioCodecChoice::Auto
    };

    // Keep ABR enabled as a safety net against sudden Wi-Fi interference
    let adaptive_bitrate = true;

    // 10-bit color only on pristine, high-bandwidth links when TV supports Main10
    let color_10bit =
        quality == NetworkQuality::Excellent && caps.supports_h265_10bit && bitrate_mbps >= 25;

    let reason = match quality {
        NetworkQuality::Excellent => RecommendationReason::ExcellentLink,
        NetworkQuality::Good => RecommendationReason::GoodLink,
        NetworkQuality::Fair => {
            if jittery && throughput_mbps >= 35.0 {
                RecommendationReason::JitteryLink
            } else {
                RecommendationReason::LimitedBandwidth
            }
        }
        NetworkQuality::Weak => {
            if jittery && throughput_mbps >= 25.0 {
                RecommendationReason::JitteryLink
            } else {
                RecommendationReason::WeakLink
            }
        }
    };

    (
        quality,
        reason,
        RecommendedSettings {
            resolution,
            fps,
            bitrate_mbps,
            mode,
            transport,
            codec,
            audio_codec,
            adaptive_bitrate,
            color_10bit,
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub fn start_lan_benchmark(
    target_ip: String,
    target_port: u16,
    target_name: String,
    target_caps: TargetCapabilities,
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
        s.phase = Some(BenchmarkPhase::Connecting);
        s.target_label = Some(format!("{} ({})", target_name, target_ip));
        s.result = None;
        s.applied = false;
        s.error = None;
    }

    thread::spawn(move || {
        let on_phase = {
            let state = state.clone();
            move |phase: BenchmarkPhase| {
                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                s.phase = Some(phase);
            }
        };
        let outcome = run_benchmark_blocking(
            &target_ip,
            target_port,
            &target_name,
            target_caps,
            &sender_id,
            pin,
            on_phase,
        );
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.running = false;
        s.phase = None;
        match outcome {
            Ok(res) => {
                s.result = Some(res);
                s.applied = false;
                s.error = None;
            }
            Err(e) => {
                s.error = Some(e);
            }
        }
    });
}

fn resolve_benchmark_addr(target: &str, port: u16) -> Result<SocketAddr, String> {
    let raw_host = target.trim().trim_start_matches('[').trim_end_matches(']');
    if raw_host.is_empty() {
        return Err("Empty target address".to_string());
    }
    if let Ok(ip) = raw_host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    let addrs: Vec<SocketAddr> = (raw_host, port)
        .to_socket_addrs()
        .map_err(|e| format!("Failed to resolve '{}': {}", raw_host, e))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .ok_or_else(|| format!("No addresses resolved for '{}'", raw_host))
}

/// Selects the authentication secret for a benchmark auth challenge:
/// prefers an explicitly supplied non-empty PIN over a previously cached pair token.
fn select_auth_secret(pin: Option<&str>, saved_token: Option<String>) -> Option<String> {
    pin.map(str::trim)
        .filter(|p| !p.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| saved_token.filter(|t| !t.trim().is_empty()))
}

/// Runs a blocking LAN network test against a LocalCast receiver (used by both GUI worker & CLI).
pub fn run_benchmark_blocking<F>(
    target_ip: &str,
    target_port: u16,
    target_name: &str,
    target_caps: TargetCapabilities,
    sender_id: &str,
    pin: Option<String>,
    mut on_phase: F,
) -> Result<BenchmarkResult, String>
where
    F: FnMut(BenchmarkPhase),
{
    on_phase(BenchmarkPhase::Connecting);

    let addr = resolve_benchmark_addr(target_ip, target_port)?;
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(4))
        .map_err(|e| format!("Connect failed: {}", e))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(6)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(6)));

    let (mut client_sk, client_pk) =
        x25519_keypair().map_err(|e| format!("CSPRNG failed: {}", e))?;
    let client_nonce_hex =
        generate_random_nonce_hex().map_err(|e| format!("CSPRNG failed: {}", e))?;
    let client_nonce = decode_hex(&client_nonce_hex).ok_or_else(|| "Invalid nonce".to_string())?;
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
        enc_nonce: Some(client_nonce_hex),
        enc_pubkey: Some(encode_hex(&client_pk)),
        benchmark: true,
        audio_enabled: false,
        audio_sample_rate: 48000,
        audio_channels: 2,
        audio_format: "pcm_s16le".to_string(),
        sender_name: "LocalCast Network Test".to_string(),
        sender_id: sender_id.to_string(),
        pin: None,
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
    let mut reply: HandshakeReply =
        serde_json::from_str(reply_line.trim()).map_err(|e| format!("Invalid TV reply: {}", e))?;
    if reply.msg_type == "auth_challenge" {
        let auth_result = (|| -> Result<HandshakeReply, String> {
            let s_pk_vec = reply
                .enc_pubkey
                .as_deref()
                .and_then(decode_hex)
                .filter(|v| v.len() == 32)
                .ok_or_else(|| "Invalid server auth pubkey".to_string())?;
            let s_pk: [u8; 32] = s_pk_vec.try_into().unwrap();
            let s_nonce = reply
                .enc_nonce
                .as_deref()
                .and_then(decode_hex)
                .filter(|v| v.len() >= 8)
                .ok_or_else(|| "Invalid server auth nonce".to_string())?;
            let mut shared =
                x25519(&client_sk, &s_pk).ok_or_else(|| "Invalid X25519 peer key".to_string())?;
            let saved_token =
                crate::settings::get_pair_token_for(reply.device_id.as_deref(), target_ip);
            let Some(secret) = select_auth_secret(pin.as_deref(), saved_token) else {
                zeroize(&mut shared);
                return Err("PIN required for network test".to_string());
            };
            let proof = compute_auth_proof(
                &shared,
                &client_pk,
                &s_pk,
                &client_nonce,
                &s_nonce,
                secret.as_bytes(),
            );
            zeroize(&mut shared);
            let auth_resp = AuthResponse {
                msg_type: "auth_response".to_string(),
                auth_proof: encode_hex(&proof),
                sender_id: sender_id.to_string(),
            };
            let resp_line = format!(
                "{}\n",
                serde_json::to_string(&auth_resp).map_err(|e| e.to_string())?
            );
            writer
                .write_all(resp_line.as_bytes())
                .and_then(|_| writer.flush())
                .map_err(|e| format!("Auth response write failed: {}", e))?;
            let reply2 = read_bounded_line(&mut reader, MAX_HANDSHAKE_LINE_SIZE)
                .map_err(|e| format!("No auth reply from TV: {}", e))?;
            serde_json::from_str(reply2.trim())
                .map_err(|e| format!("Invalid TV auth reply: {}", e))
        })();
        zeroize(&mut client_sk);
        reply = auth_result?;
    } else {
        zeroize(&mut client_sk);
    }
    if reply.msg_type != "ok" {
        return Err(reply
            .reason
            .unwrap_or_else(|| format!("TV rejected network test ({})", reply.msg_type)));
    }

    // Helper that skips unrelated stray frames (e.g. STATS) until the expected frame arrives.
    fn read_until_frame(
        reader: &mut BufReader<TcpStream>,
        expected_type: u8,
        expected_pts: Option<u64>,
    ) -> Result<Vec<u8>, String> {
        for _ in 0..64 {
            let (ft, pts, payload) =
                read_frame(reader).map_err(|e| format!("Frame read failed: {}", e))?;
            if ft == expected_type && expected_pts.is_none_or(|p| p == pts) {
                return Ok(payload);
            }
        }
        Err("Timed out waiting for expected benchmark frame".to_string())
    }

    // Phase 1: 2 warmup probes (wake Wi-Fi radio) + 16 spaced Ping/Pong probes for RTT, p95, jitter & spikes
    on_phase(BenchmarkPhase::MeasuringLatency);
    for seq in 1u64..=2 {
        write_frame(&mut writer, FRAME_TYPE_PING, seq, &[])
            .and_then(|_| writer.flush())
            .map_err(|e| format!("Warmup ping failed: {}", e))?;
        let _ = read_until_frame(&mut reader, FRAME_TYPE_PONG, Some(seq))
            .map_err(|e| format!("Warmup pong failed: {}", e))?;
    }

    const PROBE_COUNT: usize = 16;
    let mut rtts_ms: Vec<f64> = Vec::with_capacity(PROBE_COUNT);
    for seq in 1u64..=(PROBE_COUNT as u64) {
        let token = 100 + seq;
        let t0 = Instant::now();
        write_frame(&mut writer, FRAME_TYPE_PING, token, &[])
            .and_then(|_| writer.flush())
            .map_err(|e| format!("Ping write failed: {}", e))?;
        read_until_frame(&mut reader, FRAME_TYPE_PONG, Some(token))
            .map_err(|e| format!("Pong read failed: {}", e))?;
        rtts_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        if seq < PROBE_COUNT as u64 {
            thread::sleep(Duration::from_millis(12));
        }
    }

    if rtts_ms.is_empty() {
        return Err("No latency samples received from TV".to_string());
    }
    let (rtt_min_ms, rtt_ms, rtt_p95_ms, rtt_max_ms, mut jitter_ms, spike_count) =
        summarize_rtt_samples(&rtts_ms);

    // Phase 2: 1.5s sustained 64 KiB burst throughput measurement
    on_phase(BenchmarkPhase::MeasuringBandwidth);
    let chunk = vec![0xA5u8; 64 * 1024];
    let burst_start = Instant::now();
    let mut sent_bytes = 0u64;
    while burst_start.elapsed() < Duration::from_millis(1500) {
        write_frame(
            &mut writer,
            FRAME_TYPE_BENCH,
            burst_start.elapsed().as_micros() as u64,
            &chunk,
        )
        .map_err(|e| format!("Bandwidth burst failed: {}", e))?;
        sent_bytes += chunk.len() as u64;
    }
    let _ = write_frame(&mut writer, FRAME_TYPE_STOP, 0, &[]);
    let _ = writer.flush();
    let local_elapsed = burst_start.elapsed().as_secs_f64().max(0.05);

    // Read TV's BenchAck summary for true receiver-verified throughput
    let mut throughput_mbps = (sent_bytes as f64 * 8.0) / (local_elapsed * 1_000_000.0);
    if let Ok(payload) = read_until_frame(&mut reader, FRAME_TYPE_BENCH_ACK, None) {
        if let Some(ack) = BenchAckPacket::decode(&payload) {
            if ack.duration_ms > 50 && ack.bytes_received > 0 {
                throughput_mbps = (ack.bytes_received as f64 * 8.0)
                    / ((ack.duration_ms as f64 / 1000.0) * 1_000_000.0);
            }
            // Blend receiver inter-frame burst jitter cautiously so TCP coalescing on fast LANs
            // doesn't produce false jitter alarms, while still catching severe Wi-Fi stalls.
            if ack.jitter_us > 0 {
                let rx_jitter_ms = ack.jitter_us as f64 / 1000.0;
                if rx_jitter_ms > 8.0 {
                    jitter_ms = jitter_ms.max(rx_jitter_ms * 0.5);
                }
            }
        }
    }

    let (quality, reason, recommendation) = recommend_stream_profile(
        throughput_mbps,
        rtt_ms,
        rtt_p95_ms,
        jitter_ms,
        spike_count,
        target_caps,
    );

    Ok(BenchmarkResult {
        target_name: target_name.to_string(),
        target_ip: target_ip.to_string(),
        target_port,
        target_caps,
        rtt_min_ms,
        rtt_ms,
        rtt_p95_ms,
        rtt_max_ms,
        jitter_ms,
        spike_count,
        throughput_mbps,
        quality,
        reason,
        recommendation,
    })
}

fn summarize_rtt_samples(samples: &[f64]) -> (f64, f64, f64, f64, f64, usize) {
    if samples.is_empty() {
        return (1.0, 1.0, 1.0, 1.0, 0.0, 0);
    }
    let avg = samples.iter().sum::<f64>() / samples.len() as f64;
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let min = sorted[0];
    let max = *sorted.last().unwrap_or(&min);
    let p95_idx = (((sorted.len() as f64) * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    let p95 = sorted[p95_idx];

    let jitter = if samples.len() >= 2 {
        let diffs: f64 = samples.windows(2).map(|w| (w[1] - w[0]).abs()).sum();
        diffs / (samples.len() - 1) as f64
    } else {
        0.0
    };

    let spike_threshold = (min * 3.0).max(20.0);
    let spikes = samples.iter().filter(|&&r| r > spike_threshold).count();
    (min, avg, p95, max, jitter, spikes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps_4k_full() -> TargetCapabilities {
        TargetCapabilities {
            width: 3840,
            height: 2160,
            supports_av1: true,
            supports_h265: true,
            supports_h265_10bit: true,
            supports_opus: true,
        }
    }

    fn caps_1080p_hevc() -> TargetCapabilities {
        TargetCapabilities {
            width: 1920,
            height: 1080,
            supports_av1: false,
            supports_h265: true,
            supports_h265_10bit: false,
            supports_opus: true,
        }
    }

    fn caps_1080p_basic() -> TargetCapabilities {
        TargetCapabilities::default()
    }

    #[test]
    fn excellent_lan_recommends_high_res_udp_and_10bit_on_4k_tv() {
        let (q, reason, rec) = recommend_stream_profile(140.0, 2.0, 3.5, 0.6, 0, caps_4k_full());
        assert_eq!(q, NetworkQuality::Excellent);
        assert_eq!(reason, RecommendationReason::ExcellentLink);
        assert_eq!(rec.resolution, ResolutionPreset::Uhd4k);
        assert_eq!(rec.fps, 60);
        assert_eq!(rec.bitrate_mbps, 40);
        assert_eq!(rec.transport, TransportChoice::Udp);
        assert_eq!(rec.mode, StreamMode::Game);
        assert!(rec.color_10bit);
        assert!(rec.adaptive_bitrate);
    }

    #[test]
    fn excellent_lan_caps_resolution_to_tv_native_1080p() {
        let (q, _reason, rec) =
            recommend_stream_profile(150.0, 1.8, 3.0, 0.5, 0, caps_1080p_hevc());
        assert_eq!(q, NetworkQuality::Excellent);
        assert_eq!(rec.resolution, ResolutionPreset::Fhd1080);
        assert_eq!(rec.bitrate_mbps, 40);
        assert_eq!(rec.transport, TransportChoice::Udp);
        assert!(!rec.color_10bit);
    }

    #[test]
    fn jittery_wifi_switches_to_tcp_smooth_and_conservative_bitrate() {
        let (q, reason, rec) =
            recommend_stream_profile(55.0, 14.0, 38.0, 11.0, 4, caps_1080p_hevc());
        assert_eq!(q, NetworkQuality::Fair);
        assert_eq!(reason, RecommendationReason::JitteryLink);
        assert_eq!(rec.transport, TransportChoice::Tcp);
        assert_eq!(rec.mode, StreamMode::Smooth);
        assert_eq!(rec.bitrate_mbps, 18);
        assert_eq!(rec.codec, CodecChoice::H265);
        assert_eq!(rec.audio_codec, AudioCodecChoice::Opus);
        assert!(rec.adaptive_bitrate);
    }

    #[test]
    fn weak_wifi_recommends_720p_30fps_low_bitrate_tcp() {
        let (q, reason, rec) =
            recommend_stream_profile(10.0, 28.0, 55.0, 14.0, 5, caps_1080p_basic());
        assert_eq!(q, NetworkQuality::Weak);
        assert_eq!(reason, RecommendationReason::WeakLink);
        assert_eq!(rec.resolution, ResolutionPreset::Hd720);
        assert_eq!(rec.fps, 30);
        assert_eq!(rec.bitrate_mbps, 6);
        assert_eq!(rec.transport, TransportChoice::Tcp);
        assert_eq!(rec.mode, StreamMode::Smooth);
        assert!(rec.adaptive_bitrate);
        assert!(!rec.color_10bit);
    }

    #[test]
    fn rtt_summary_computes_min_avg_p95_max_jitter_and_spikes() {
        let samples = [2.0, 2.2, 2.1, 2.3, 25.0, 2.0, 2.1, 2.0];
        let (min, avg, p95, max, jitter, spikes) = summarize_rtt_samples(&samples);
        assert!((min - 2.0).abs() < 1e-6);
        assert!((max - 25.0).abs() < 1e-6);
        assert!(avg > 4.0 && avg < 6.0);
        assert!((p95 - 25.0).abs() < 1e-6);
        assert!(jitter > 5.0);
        assert_eq!(spikes, 1);
    }

    #[test]
    fn end_to_end_loopback_network_test_succeeds_and_reports_phases() {
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
        let port = listener.local_addr().unwrap().port();

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let line = read_bounded_line(&mut reader, MAX_HANDSHAKE_LINE_SIZE).unwrap();
            let hs: StartHandshake = serde_json::from_str(line.trim()).unwrap();
            assert!(hs.benchmark);

            let reply = HandshakeReply {
                msg_type: "ok".to_string(),
                reason: None,
                udp_port: None,
                encrypted: false,
                enc_nonce: None,
                enc_pubkey: None,
                pair_token_enc: None,
                device_id: None,
            };
            writer
                .write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes())
                .unwrap();
            writer.flush().unwrap();

            let mut start: Option<Instant> = None;
            let mut total_bytes = 0u64;
            loop {
                let (ft, pts, payload) = read_frame(&mut reader).unwrap();
                match ft {
                    FRAME_TYPE_PING => {
                        write_frame(&mut writer, FRAME_TYPE_PONG, pts, &[]).unwrap();
                        writer.flush().unwrap();
                    }
                    FRAME_TYPE_BENCH => {
                        if start.is_none() {
                            start = Some(Instant::now());
                        }
                        total_bytes += payload.len() as u64;
                    }
                    FRAME_TYPE_STOP => {
                        let dur_ms = start
                            .map(|t| t.elapsed().as_millis() as u32)
                            .unwrap_or(1)
                            .max(1);
                        let ack = BenchAckPacket {
                            bytes_received: total_bytes,
                            duration_ms: dur_ms,
                            jitter_us: 250,
                        };
                        write_frame(&mut writer, FRAME_TYPE_BENCH_ACK, 0, &ack.encode()).unwrap();
                        writer.flush().unwrap();
                        break;
                    }
                    _ => break,
                }
            }
        });

        let mut phases = Vec::new();
        let res = run_benchmark_blocking(
            "127.0.0.1",
            port,
            "Loopback TV",
            caps_4k_full(),
            "test-sender",
            None,
            |p| phases.push(p),
        )
        .expect("loopback benchmark");

        server.join().unwrap();

        assert_eq!(
            phases,
            vec![
                BenchmarkPhase::Connecting,
                BenchmarkPhase::MeasuringLatency,
                BenchmarkPhase::MeasuringBandwidth,
            ]
        );
        assert!(res.throughput_mbps > 50.0);
        assert!(res.rtt_min_ms <= res.rtt_ms && res.rtt_ms <= res.rtt_max_ms);
        assert_eq!(res.quality, NetworkQuality::Excellent);
        assert_eq!(res.recommendation.resolution, ResolutionPreset::Uhd4k);
        assert_eq!(res.recommendation.bitrate_mbps, 40);
        assert_eq!(res.recommendation.transport, TransportChoice::Udp);
    }

    #[test]
    fn resolve_benchmark_addr_supports_ips_and_localhost() {
        assert_eq!(
            resolve_benchmark_addr("192.168.1.50", 53320).unwrap(),
            "192.168.1.50:53320".parse().unwrap()
        );
        assert_eq!(
            resolve_benchmark_addr("[::1]", 53320).unwrap(),
            "[::1]:53320".parse().unwrap()
        );
        let local = resolve_benchmark_addr("localhost", 53320).unwrap();
        assert_eq!(local.port(), 53320);
        assert!(local.ip().is_loopback());
        assert!(resolve_benchmark_addr("   ", 53320).is_err());
    }

    #[test]
    fn select_auth_secret_prefers_explicit_pin_over_cached_token() {
        assert_eq!(
            select_auth_secret(Some(" 4821 "), Some("cached-tok".to_string())).as_deref(),
            Some("4821")
        );
        assert_eq!(
            select_auth_secret(Some("   "), Some("cached-tok".to_string())).as_deref(),
            Some("cached-tok")
        );
        assert_eq!(
            select_auth_secret(None, Some("cached-tok".to_string())).as_deref(),
            Some("cached-tok")
        );
        assert_eq!(select_auth_secret(None, Some("   ".to_string())), None);
        assert_eq!(select_auth_secret(None, None), None);
    }
}
