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

pub const STATS_PAYLOAD_LEN: usize = 12;
pub const GAMEPAD_PAYLOAD_LEN: usize = 16;

pub const MAX_FRAME_SIZE: usize = 16 * 1024 * 1024; // 16 MiB safety cap
pub const MAX_AUDIO_FRAME_SIZE: usize = 256 * 1024; // 256 KiB cap for PCM audio chunks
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
pub struct HandshakeReply {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp_port: Option<u16>,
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

/// Read a single UTF-8 line capped at `max_bytes` to prevent unbounded memory allocation.
pub fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: u64) -> io::Result<String> {
    let mut line = String::new();
    let n = reader.take(max_bytes + 1).read_line(&mut line)?;
    if n as u64 > max_bytes && !line.ends_with('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Handshake line exceeded {} bytes", max_bytes),
        ));
    }
    Ok(line)
}

/// Write a single framed packet: [type: u8][pts_us: u64 BE][len: u32 BE][payload]
pub fn write_frame<W: Write>(
    writer: &mut W,
    frame_type: u8,
    pts_us: u64,
    payload: &[u8],
) -> io::Result<()> {
    let max_size = if frame_type == FRAME_TYPE_AUDIO {
        MAX_AUDIO_FRAME_SIZE
    } else {
        MAX_FRAME_SIZE
    };
    if payload.len() > max_size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Frame payload too large: {} bytes", payload.len()),
        ));
    }
    let mut header = [0u8; 13];
    header[0] = frame_type;
    header[1..9].copy_from_slice(&pts_us.to_be_bytes());
    header[9..13].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    writer.write_all(&header)?;
    if !payload.is_empty() {
        writer.write_all(payload)?;
    }
    Ok(())
}

/// Read a single framed packet. Returns (frame_type, pts_us, payload).
pub fn read_frame<R: Read>(reader: &mut R) -> io::Result<(u8, u64, Vec<u8>)> {
    let mut header = [0u8; 13];
    reader.read_exact(&mut header)?;
    let frame_type = header[0];
    let pts_us = u64::from_be_bytes(header[1..9].try_into().unwrap());
    let len = u32::from_be_bytes(header[9..13].try_into().unwrap()) as usize;
    let max_size = if frame_type == FRAME_TYPE_AUDIO {
        MAX_AUDIO_FRAME_SIZE
    } else {
        MAX_FRAME_SIZE
    };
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
    Ok((frame_type, pts_us, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
