use crate::crypto::{StreamCipher, TAG_LEN};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Read, Write};

pub const DISCOVERY_PORT: u16 = 53318;
pub const STREAM_PORT: u16 = 53320;
pub const UDP_VIDEO_PORT: u16 = 53321;
pub const MULTICAST_ADDR: &str = "224.0.0.167";
pub const PROTOCOL_VERSION: u32 = 1;

pub const FRAME_TYPE_VIDEO: u8 = 0x01;
pub const FRAME_TYPE_AUDIO: u8 = 0x02;
pub const FRAME_TYPE_PING: u8 = 0x03;
pub const FRAME_TYPE_STOP: u8 = 0x04;
pub const FRAME_TYPE_KEYFRAME_REQ: u8 = 0x05;
pub const FRAME_TYPE_STATS: u8 = 0x06;
pub const FRAME_TYPE_PONG: u8 = 0x07;
pub const FRAME_TYPE_GAMEPAD: u8 = 0x08;
pub const FRAME_TYPE_DIAG: u8 = 0x09;
pub const FRAME_TYPE_INPUT: u8 = 0x0A;
pub const FRAME_TYPE_RUMBLE: u8 = 0x0B;
pub const FRAME_TYPE_BENCH: u8 = 0x0C;
pub const FRAME_TYPE_BENCH_ACK: u8 = 0x0D;

pub const STATS_PAYLOAD_LEN: usize = 12;
pub const GAMEPAD_PAYLOAD_LEN: usize = 16;
pub const INPUT_PAYLOAD_LEN: usize = 12;
pub const RUMBLE_PAYLOAD_LEN: usize = 7;
pub const BENCH_ACK_PAYLOAD_LEN: usize = 16;

pub const MAX_FRAME_SIZE: usize = 16 * 1024 * 1024; // 16 MiB safety cap
pub const MAX_AUDIO_FRAME_SIZE: usize = 256 * 1024; // 256 KiB cap for PCM/Opus audio chunks
pub const MAX_HANDSHAKE_LINE_SIZE: u64 = 16 * 1024; // 16 KiB cap for JSON handshake line

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryProbe {
    #[serde(rename = "type")]
    pub msg_type: String,
    pub version: u32,
}

impl DiscoveryProbe {
    pub fn new() -> Self {
        Self {
            msg_type: "localcast_discover".to_string(),
            version: PROTOCOL_VERSION,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiverBeacon {
    #[serde(rename = "type")]
    pub msg_type: String,
    pub version: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_stream_port")]
    pub stream_port: u16,
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
    #[serde(default = "default_codecs")]
    pub codecs: Vec<String>,
    #[serde(default = "default_audio_codecs")]
    pub audio_codecs: Vec<String>,
    #[serde(default)]
    pub pin_required: bool,
    #[serde(default)]
    pub app_version: String,
}

fn default_stream_port() -> u16 {
    STREAM_PORT
}
fn default_width() -> u32 {
    1920
}
fn default_height() -> u32 {
    1080
}
fn default_codecs() -> Vec<String> {
    vec!["h264".to_string()]
}
fn default_audio_codecs() -> Vec<String> {
    vec!["pcm_s16le".to_string()]
}
fn default_low_latency() -> bool {
    true
}
fn default_transport() -> String {
    "tcp".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartHandshake {
    #[serde(rename = "type")]
    pub msg_type: String,
    pub version: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_codec: String,
    #[serde(default = "default_low_latency")]
    pub low_latency: bool,
    #[serde(default = "default_transport")]
    pub transport: String,
    #[serde(default)]
    pub feedback: bool,
    #[serde(default)]
    pub diag_log: bool,
    #[serde(default)]
    pub hdr: bool,
    #[serde(default)]
    pub encrypt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enc_nonce: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enc_pubkey: Option<String>,
    #[serde(default)]
    pub benchmark: bool,
    pub audio_enabled: bool,
    pub audio_sample_rate: u32,
    pub audio_channels: u32,
    pub audio_format: String,
    pub sender_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sender_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthResponse {
    #[serde(rename = "type")]
    pub msg_type: String,
    pub auth_proof: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sender_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandshakeReply {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp_port: Option<u16>,
    #[serde(default)]
    pub encrypted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enc_nonce: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enc_pubkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_token_enc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReceiverTelemetry {
    pub render_fps_x10: u16,
    pub decode_us_avg: u32,
    pub dropped_frames: u32,
    pub queue_depth: u16,
}

impl ReceiverTelemetry {
    pub fn encode(&self) -> [u8; STATS_PAYLOAD_LEN] {
        let mut buf = [0u8; STATS_PAYLOAD_LEN];
        buf[0..2].copy_from_slice(&self.render_fps_x10.to_be_bytes());
        buf[2..6].copy_from_slice(&self.decode_us_avg.to_be_bytes());
        buf[6..10].copy_from_slice(&self.dropped_frames.to_be_bytes());
        buf[10..12].copy_from_slice(&self.queue_depth.to_be_bytes());
        buf
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < STATS_PAYLOAD_LEN {
            return None;
        }
        Some(Self {
            render_fps_x10: u16::from_be_bytes([data[0], data[1]]),
            decode_us_avg: u32::from_be_bytes([data[2], data[3], data[4], data[5]]),
            dropped_frames: u32::from_be_bytes([data[6], data[7], data[8], data[9]]),
            queue_depth: u16::from_be_bytes([data[10], data[11]]),
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GamepadStatePacket {
    pub buttons: u16,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
    pub lt: u8,
    pub rt: u8,
    pub pad_id: u8,
}

// Bitmask constants shared between Android TV and Linux virtual Xbox 360 gamepad
pub const GP_BTN_A: u16 = 1 << 0;
pub const GP_BTN_B: u16 = 1 << 1;
pub const GP_BTN_X: u16 = 1 << 2;
pub const GP_BTN_Y: u16 = 1 << 3;
pub const GP_BTN_LB: u16 = 1 << 4;
pub const GP_BTN_RB: u16 = 1 << 5;
pub const GP_BTN_BACK: u16 = 1 << 6;
pub const GP_BTN_START: u16 = 1 << 7;
pub const GP_BTN_GUIDE: u16 = 1 << 8;
pub const GP_BTN_LS: u16 = 1 << 9;
pub const GP_BTN_RS: u16 = 1 << 10;
pub const GP_DPAD_UP: u16 = 1 << 11;
pub const GP_DPAD_DOWN: u16 = 1 << 12;
pub const GP_DPAD_LEFT: u16 = 1 << 13;
pub const GP_DPAD_RIGHT: u16 = 1 << 14;

impl GamepadStatePacket {
    #[allow(dead_code)]
    pub fn encode(&self) -> [u8; GAMEPAD_PAYLOAD_LEN] {
        let mut buf = [0u8; GAMEPAD_PAYLOAD_LEN];
        buf[0..2].copy_from_slice(&self.buttons.to_be_bytes());
        buf[2..4].copy_from_slice(&self.lx.to_be_bytes());
        buf[4..6].copy_from_slice(&self.ly.to_be_bytes());
        buf[6..8].copy_from_slice(&self.rx.to_be_bytes());
        buf[8..10].copy_from_slice(&self.ry.to_be_bytes());
        buf[10] = self.lt;
        buf[11] = self.rt;
        buf[12] = self.pad_id;
        buf[13..16].fill(0);
        buf
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < GAMEPAD_PAYLOAD_LEN {
            return None;
        }
        Some(Self {
            buttons: u16::from_be_bytes([data[0], data[1]]),
            lx: i16::from_be_bytes([data[2], data[3]]),
            ly: i16::from_be_bytes([data[4], data[5]]),
            rx: i16::from_be_bytes([data[6], data[7]]),
            ry: i16::from_be_bytes([data[8], data[9]]),
            lt: data[10],
            rt: data[11],
            pad_id: data[12],
        })
    }
}

/// Rumble / force feedback packet forwarded from Linux `/dev/uinput` to Android TV Bluetooth gamepad.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RumblePacket {
    pub pad_id: u8,
    pub strong_magnitude: u16,
    pub weak_magnitude: u16,
    pub duration_ms: u16,
}

impl RumblePacket {
    pub fn encode(&self) -> [u8; RUMBLE_PAYLOAD_LEN] {
        let mut buf = [0u8; RUMBLE_PAYLOAD_LEN];
        buf[0] = self.pad_id;
        buf[1..3].copy_from_slice(&self.strong_magnitude.to_be_bytes());
        buf[3..5].copy_from_slice(&self.weak_magnitude.to_be_bytes());
        buf[5..7].copy_from_slice(&self.duration_ms.to_be_bytes());
        buf
    }

    #[allow(dead_code)]
    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < RUMBLE_PAYLOAD_LEN {
            return None;
        }
        Some(Self {
            pad_id: data[0],
            strong_magnitude: u16::from_be_bytes([data[1], data[2]]),
            weak_magnitude: u16::from_be_bytes([data[3], data[4]]),
            duration_ms: u16::from_be_bytes([data[5], data[6]]),
        })
    }
}

/// Remote mouse & keyboard input event forwarded from Android TV / tablet to Linux `/dev/uinput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteInputEvent {
    MouseMove { dx: i16, dy: i16 },
    MouseButton { button: u8, pressed: bool }, // 1=left, 2=right, 3=middle
    MouseScroll { dy: i16, dx: i16 },
    Key { linux_keycode: u16, pressed: bool },
}

impl RemoteInputEvent {
    #[allow(dead_code)]
    pub fn encode(&self) -> [u8; INPUT_PAYLOAD_LEN] {
        let mut buf = [0u8; INPUT_PAYLOAD_LEN];
        match *self {
            Self::MouseMove { dx, dy } => {
                buf[0] = 1;
                buf[2..4].copy_from_slice(&dx.to_be_bytes());
                buf[4..6].copy_from_slice(&dy.to_be_bytes());
            }
            Self::MouseButton { button, pressed } => {
                buf[0] = 2;
                buf[1] = if pressed { 1 } else { 0 };
                buf[2] = button;
            }
            Self::MouseScroll { dy, dx } => {
                buf[0] = 3;
                buf[2..4].copy_from_slice(&dy.to_be_bytes());
                buf[4..6].copy_from_slice(&dx.to_be_bytes());
            }
            Self::Key {
                linux_keycode,
                pressed,
            } => {
                buf[0] = 4;
                buf[1] = if pressed { 1 } else { 0 };
                buf[2..4].copy_from_slice(&linux_keycode.to_be_bytes());
            }
        }
        buf
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < INPUT_PAYLOAD_LEN {
            return None;
        }
        match data[0] {
            1 => Some(Self::MouseMove {
                dx: i16::from_be_bytes([data[2], data[3]]),
                dy: i16::from_be_bytes([data[4], data[5]]),
            }),
            2 => Some(Self::MouseButton {
                button: data[2],
                pressed: data[1] != 0,
            }),
            3 => Some(Self::MouseScroll {
                dy: i16::from_be_bytes([data[2], data[3]]),
                dx: i16::from_be_bytes([data[4], data[5]]),
            }),
            4 => Some(Self::Key {
                linux_keycode: u16::from_be_bytes([data[2], data[3]]),
                pressed: data[1] != 0,
            }),
            _ => None,
        }
    }
}

/// Summary echoed back by TV at the end of a LAN speed/jitter benchmark.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BenchAckPacket {
    pub bytes_received: u64,
    pub duration_ms: u32,
    pub jitter_us: u32,
}

impl BenchAckPacket {
    pub fn encode(&self) -> [u8; BENCH_ACK_PAYLOAD_LEN] {
        let mut buf = [0u8; BENCH_ACK_PAYLOAD_LEN];
        buf[0..8].copy_from_slice(&self.bytes_received.to_be_bytes());
        buf[8..12].copy_from_slice(&self.duration_ms.to_be_bytes());
        buf[12..16].copy_from_slice(&self.jitter_us.to_be_bytes());
        buf
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < BENCH_ACK_PAYLOAD_LEN {
            return None;
        }
        Some(Self {
            bytes_received: u64::from_be_bytes(data[0..8].try_into().ok()?),
            duration_ms: u32::from_be_bytes(data[8..12].try_into().ok()?),
            jitter_us: u32::from_be_bytes(data[12..16].try_into().ok()?),
        })
    }
}

/// Read a single UTF-8 line capped at `max_bytes` to prevent unbounded memory allocation.
pub fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: u64) -> io::Result<String> {
    let mut line = String::new();
    let limit = max_bytes.saturating_add(1);
    let n = reader.take(limit).read_line(&mut line)?;
    if n as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Line exceeded {} bytes", max_bytes),
        ));
    }
    Ok(line)
}

/// Returns the maximum permitted wire payload length for a given frame type.
pub fn max_frame_payload_size(frame_type: u8, encrypted: bool) -> usize {
    let overhead = if encrypted { TAG_LEN } else { 0 };
    match frame_type {
        FRAME_TYPE_VIDEO | FRAME_TYPE_BENCH => MAX_FRAME_SIZE,
        FRAME_TYPE_AUDIO => MAX_AUDIO_FRAME_SIZE,
        FRAME_TYPE_DIAG => 16 * 1024 + overhead,
        FRAME_TYPE_STOP
        | FRAME_TYPE_KEYFRAME_REQ
        | FRAME_TYPE_STATS
        | FRAME_TYPE_PING
        | FRAME_TYPE_PONG
        | FRAME_TYPE_GAMEPAD
        | FRAME_TYPE_INPUT
        | FRAME_TYPE_RUMBLE
        | FRAME_TYPE_BENCH_ACK => 1024 + overhead,
        _ => 1024 + overhead,
    }
}

/// Write a single framed packet: [type: u8][pts_us: u64 BE][len: u32 BE][payload]
pub fn write_frame<W: Write>(
    writer: &mut W,
    frame_type: u8,
    pts_us: u64,
    payload: &[u8],
) -> io::Result<()> {
    write_frame_maybe_encrypted(writer, frame_type, pts_us, payload, None)
}

/// Write a framed packet, encrypting payload with ChaCha20-Poly1305 AEAD (using the 13-byte header as AAD)
/// when `cipher` is `Some`.
pub fn write_frame_maybe_encrypted<W: Write>(
    writer: &mut W,
    frame_type: u8,
    pts_us: u64,
    payload: &[u8],
    cipher: Option<&mut StreamCipher>,
) -> io::Result<()> {
    let max_size = if frame_type == FRAME_TYPE_AUDIO {
        MAX_AUDIO_FRAME_SIZE
    } else {
        MAX_FRAME_SIZE
    };
    let wire_len = if cipher.is_some() {
        payload.len() + TAG_LEN
    } else {
        payload.len()
    };
    if wire_len > max_size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Frame payload too large: {} bytes", wire_len),
        ));
    }
    let mut header = [0u8; 13];
    header[0] = frame_type;
    header[1..9].copy_from_slice(&pts_us.to_be_bytes());
    header[9..13].copy_from_slice(&(wire_len as u32).to_be_bytes());
    writer.write_all(&header)?;
    if let Some(c) = cipher {
        let encrypted = c.encrypt_tcp_payload(&header, payload);
        writer.write_all(&encrypted)?;
    } else if !payload.is_empty() {
        writer.write_all(payload)?;
    }
    Ok(())
}

/// Read a single framed packet. Returns (frame_type, pts_us, payload).
pub fn read_frame<R: Read>(reader: &mut R) -> io::Result<(u8, u64, Vec<u8>)> {
    read_frame_maybe_encrypted(reader, None)
}

/// Read a single framed packet, authenticating and decrypting when `cipher` is `Some`.
pub fn read_frame_maybe_encrypted<R: Read>(
    reader: &mut R,
    cipher: Option<&mut StreamCipher>,
) -> io::Result<(u8, u64, Vec<u8>)> {
    let mut header = [0u8; 13];
    reader.read_exact(&mut header)?;
    let frame_type = header[0];
    let pts_us = u64::from_be_bytes(header[1..9].try_into().unwrap());
    let max_size = max_frame_payload_size(frame_type, cipher.is_some());
    let len = u32::from_be_bytes(header[9..13].try_into().unwrap()) as usize;
    if len > max_size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Frame payload too large: {} bytes", len),
        ));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut payload)?;
    }
    if let Some(c) = cipher {
        let pt = c.decrypt_tcp_payload(&header, &payload).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "AEAD frame authentication failed (wrong PIN or tampered packet)",
            )
        })?;
        Ok((frame_type, pts_us, pt))
    } else {
        Ok((frame_type, pts_us, payload))
    }
}

/// Incremental TCP frame reader that preserves partial header/payload bytes across
/// `WouldBlock` / `TimedOut` reads so short read timeouts never desynchronize framing.
#[derive(Default)]
pub struct IncrementalFrameReader {
    header: [u8; 13],
    header_pos: usize,
    payload: Vec<u8>,
    payload_pos: usize,
}

impl IncrementalFrameReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the next complete frame, returning `Err(WouldBlock | TimedOut)` if more bytes
    /// are needed without losing already-buffered partial bytes.
    pub fn read_next<R: Read>(
        &mut self,
        reader: &mut R,
        cipher: Option<&mut StreamCipher>,
    ) -> io::Result<(u8, u64, Vec<u8>)> {
        while self.header_pos < 13 {
            match reader.read(&mut self.header[self.header_pos..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "EOF while reading frame header",
                    ));
                }
                Ok(n) => self.header_pos += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }

        let frame_type = self.header[0];
        let pts_us = u64::from_be_bytes(self.header[1..9].try_into().unwrap());
        let len = u32::from_be_bytes(self.header[9..13].try_into().unwrap()) as usize;
        let max_size = max_frame_payload_size(frame_type, cipher.is_some());
        if len > max_size {
            self.header_pos = 0;
            self.payload.clear();
            self.payload_pos = 0;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Frame payload too large: {} bytes", len),
            ));
        }

        if self.payload.len() != len && self.payload_pos == 0 {
            self.payload.resize(len, 0);
        }

        while self.payload_pos < len {
            match reader.read(&mut self.payload[self.payload_pos..len]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "EOF while reading frame payload",
                    ));
                }
                Ok(n) => self.payload_pos += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }

        let header = self.header;
        let payload = std::mem::take(&mut self.payload);
        self.header_pos = 0;
        self.payload_pos = 0;

        if let Some(c) = cipher {
            let pt = c.decrypt_tcp_payload(&header, &payload).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "AEAD frame authentication failed (wrong PIN or tampered packet)",
                )
            })?;
            Ok((frame_type, pts_us, pt))
        } else {
            Ok((frame_type, pts_us, payload))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::derive_session_key;
    use std::io::Cursor;

    #[test]
    fn frame_roundtrip_video_and_audio() {
        let mut buf = Vec::new();
        let video_payload = vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x80, 0x1e];
        let audio_payload = vec![1u8, 2, 3, 4, 5, 6, 7, 8];

        write_frame(&mut buf, FRAME_TYPE_VIDEO, 123_456, &video_payload).unwrap();
        write_frame(&mut buf, FRAME_TYPE_AUDIO, 125_000, &audio_payload).unwrap();
        write_frame(&mut buf, FRAME_TYPE_STOP, 0, &[]).unwrap();

        let mut cursor = Cursor::new(buf);
        let (t1, p1, d1) = read_frame(&mut cursor).unwrap();
        assert_eq!(t1, FRAME_TYPE_VIDEO);
        assert_eq!(p1, 123_456);
        assert_eq!(d1, video_payload);

        let (t2, p2, d2) = read_frame(&mut cursor).unwrap();
        assert_eq!(t2, FRAME_TYPE_AUDIO);
        assert_eq!(p2, 125_000);
        assert_eq!(d2, audio_payload);

        let (t3, p3, d3) = read_frame(&mut cursor).unwrap();
        assert_eq!(t3, FRAME_TYPE_STOP);
        assert_eq!(p3, 0);
        assert!(d3.is_empty());
    }

    #[test]
    fn encrypted_frame_roundtrip_and_tamper_rejection() {
        let key = derive_session_key("5678", b"aaaaaaaaaaaaaaaa", b"bbbbbbbbbbbbbbbb");
        let mut tx = StreamCipher::for_sender(key);
        let mut rx = StreamCipher::for_receiver(key);

        let mut buf = Vec::new();
        write_frame_maybe_encrypted(
            &mut buf,
            FRAME_TYPE_VIDEO,
            999,
            b"secret-frame",
            Some(&mut tx),
        )
        .unwrap();
        write_frame_maybe_encrypted(&mut buf, FRAME_TYPE_PING, 1000, &[], Some(&mut tx)).unwrap();

        let mut cur = Cursor::new(buf.clone());
        let (t1, p1, d1) = read_frame_maybe_encrypted(&mut cur, Some(&mut rx)).unwrap();
        assert_eq!(
            (t1, p1, d1.as_slice()),
            (FRAME_TYPE_VIDEO, 999, b"secret-frame".as_slice())
        );
        let (t2, p2, d2) = read_frame_maybe_encrypted(&mut cur, Some(&mut rx)).unwrap();
        assert_eq!((t2, p2, d2.len()), (FRAME_TYPE_PING, 1000, 0));

        // Flip a byte in the ciphertext and verify AEAD rejects it
        buf[15] ^= 0x80;
        let mut rx2 = StreamCipher::for_receiver(key);
        let mut cur2 = Cursor::new(buf);
        assert!(read_frame_maybe_encrypted(&mut cur2, Some(&mut rx2)).is_err());
    }

    #[test]
    fn remote_input_and_rumble_packets_roundtrip() {
        let evs = [
            RemoteInputEvent::MouseMove { dx: -15, dy: 42 },
            RemoteInputEvent::MouseButton {
                button: 1,
                pressed: true,
            },
            RemoteInputEvent::MouseScroll { dy: -3, dx: 1 },
            RemoteInputEvent::Key {
                linux_keycode: 28,
                pressed: false,
            },
        ];
        for ev in evs {
            assert_eq!(RemoteInputEvent::decode(&ev.encode()).unwrap(), ev);
        }
        let rumble = RumblePacket {
            pad_id: 2,
            strong_magnitude: 45000,
            weak_magnitude: 12000,
            duration_ms: 250,
        };
        assert_eq!(RumblePacket::decode(&rumble.encode()).unwrap(), rumble);
    }

    #[test]
    fn rejects_oversized_audio_frame_and_handshake_line() {
        let mut buf = Vec::new();
        let big_audio = vec![0u8; MAX_AUDIO_FRAME_SIZE + 1];
        assert!(write_frame(&mut buf, FRAME_TYPE_AUDIO, 0, &big_audio).is_err());

        let long_line = "a".repeat(MAX_HANDSHAKE_LINE_SIZE as usize + 10);
        let mut reader = std::io::BufReader::new(long_line.as_bytes());
        assert!(read_bounded_line(&mut reader, MAX_HANDSHAKE_LINE_SIZE).is_err());

        let ok_line = "{\"type\":\"ok\"}\n";
        let mut ok_reader = std::io::BufReader::new(ok_line.as_bytes());
        assert_eq!(
            read_bounded_line(&mut ok_reader, MAX_HANDSHAKE_LINE_SIZE).unwrap(),
            ok_line
        );
    }

    #[test]
    fn incremental_frame_reader_survives_partial_would_block() {
        struct TrickleReader {
            data: Vec<u8>,
            pos: usize,
            toggle: bool,
        }
        impl Read for TrickleReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.toggle = !self.toggle;
                if self.toggle && self.pos < self.data.len() {
                    return Err(io::Error::new(io::ErrorKind::WouldBlock, "wait"));
                }
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                let take = 3.min(buf.len()).min(self.data.len() - self.pos);
                buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
                self.pos += take;
                Ok(take)
            }
        }

        let mut wire = Vec::new();
        let payload = b"hello incremental frame reader!".to_vec();
        write_frame(&mut wire, FRAME_TYPE_STATS, 42_000, &payload).unwrap();
        let mut trickle = TrickleReader {
            data: wire,
            pos: 0,
            toggle: false,
        };
        let mut fr = IncrementalFrameReader::new();
        loop {
            match fr.read_next(&mut trickle, None) {
                Ok((ft, pts, got)) => {
                    assert_eq!(ft, FRAME_TYPE_STATS);
                    assert_eq!(pts, 42_000);
                    assert_eq!(got, payload);
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => panic!("unexpected error: {}", e),
            }
        }
    }
}
