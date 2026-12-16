# LocalCast Wire Protocol (v1)

LocalCast is a zero-internet, local-network screen mirroring protocol designed for ultra-low latency between a Linux sender and an Android TV receiver.

## 1. Device Discovery (UDP Port `53318`)

LocalCast uses UDP broadcast (`255.255.255.255:53318`) and IPv4 multicast (`224.0.0.167:53318`) for LocalSend-style automatic discovery without requiring mDNS/Avahi configuration or internet access.

### Receiver Beacon (TV -> LAN, every 1.5s & on probe)
```json
{
  "type": "localcast_receiver",
  "version": 1,
  "id": "tv-unique-id",
  "name": "Living Room TV",
  "model": "Android TV",
  "stream_port": 53320,
  "width": 1920,
  "height": 1080,
  "codecs": ["h264", "h265", "h265_10bit"],
  "audio_codecs": ["pcm_s16le", "opus"],
  "pin_required": false
}
```
*(Older receivers omit `codecs`/`audio_codecs`/`pin_required`; senders default to `["h264"]`, `["pcm_s16le"]`, and `false`.)*

### Sender Probe (PC -> LAN, on startup and manual refresh)
```json
{
  "type": "localcast_discover",
  "version": 1
}
```

Receivers listening on UDP `53318` reply immediately with their `localcast_receiver` JSON beacon to the sender's IP/port (and broadcast).

---

## 2. Media Transport (TCP Port `53320`, `TCP_NODELAY`)

TCP with `TCP_NODELAY` prevents H.264 P-frame corruption from dropped UDP packets while maintaining <30ms LAN transport latency.

### Phase A: JSON Line Handshake (UTF-8, terminated by `\n`)

1. **Sender -> Receiver**:
```json
{"type":"start","version":1,"width":1920,"height":1080,"fps":60,"video_codec":"h265","low_latency":true,"transport":"udp","feedback":true,"audio_enabled":true,"audio_sample_rate":48000,"audio_channels":2,"audio_format":"opus","sender_name":"cachyos-pc","sender_id":"pc-unique-id","pin":"1234"}
```
*(Supported `video_codec`: `"h264"`, `"h265"`. `audio_format`: `"pcm_s16le"` or `"opus"` (48 kHz stereo, 10 ms frames). `transport`: `"tcp"` (default) or `"udp"` (hybrid UDP+FEC video + TCP control/audio). `feedback`: `true` enables TV->PC reverse control/telemetry/gamepad frames. `sender_id` and `pin` are used only when optional PIN pairing is enabled on the TV.)*

2. **Receiver -> Sender**:
```json
{"type":"ok","udp_port":53321}
```
*(`udp_port` is returned only when `transport: "udp"` was requested and bound; otherwise `{"type":"ok"}` and video runs over TCP.)*
or when optional PIN pairing is enabled on the TV and the sender is not yet trusted:
```json
{"type":"pin_required","reason":"Enter 4-digit PIN shown on TV"}
```
or on error/busy:
```json
{"type":"error","reason":"Already receiving from another device"}
```

### Phase B: Binary Framed Stream

Immediately after `{"type":"ok"}\n`, the sender writes a continuous sequence of binary frames. Each frame begins with a **13-byte big-endian header**:

| Offset | Size | Type | Field | Description |
|--------|------|------|-------|-------------|
| 0 | 1 | `u8` | `frame_type` | `0x01` = Video AU, `0x02` = Audio (PCM/Opus), `0x03` = Ping, `0x04` = Stop, `0x05` = Keyframe Req (TV->PC), `0x06` = Stats (TV->PC), `0x07` = Pong (TV->PC), `0x08` = Gamepad Input (TV->PC) |
| 1 | 8 | `u64` BE | `pts_us` | Presentation timestamp (or Ping/Pong monotonic timestamp) in microseconds |
| 9 | 4 | `u32` BE | `payload_len` | Payload size in bytes (max 16 MiB) |
| 13 | `payload_len` | `[u8]` | `payload` | Raw frame payload |

- **Video (`0x01`)**: H.264 or H.265/HEVC (8-bit Main or 10-bit Main10) Annex-B byte-stream (`00 00 00 01` start codes), aligned to Access Units (1 frame per packet), with VPS/SPS/PPS repeated on every IDR keyframe (`config-interval=-1`).
- **Audio (`0x02`)**: Either raw interleaved 16-bit signed little-endian PCM (`pcm_s16le`, 48000 Hz stereo) or raw 10 ms Opus packets (`opus`, 48000 Hz stereo, ~160 kbps).
- **Ping (`0x03`) / Pong (`0x07`)**: Empty payload; `pts_us` carries sender's monotonic microsecond timestamp for LAN RTT measurement.
- **Stop (`0x04`)**: Empty payload (`payload_len = 0`), graceful disconnect.
- **Keyframe Request (`0x05`, TV -> PC)**: Empty payload; triggers immediate `GstForceKeyUnit` IDR frame on the sender (~16 ms recovery).
- **Stats (`0x06`, TV -> PC)**: 12-byte big-endian binary telemetry: `[render_fps_x10: u16][decode_us_avg: u32][dropped_frames: u32][queue_depth: u16]`.
- **Gamepad Input (`0x08`, TV -> PC)**: 16-byte big-endian binary state: `[buttons: u16][lx: i16][ly: i16][rx: i16][ry: i16][lt: u8][rt: u8][pad_id: u8][reserved: u8]`. Forwarded from Android TV Bluetooth gamepads to a Linux `/dev/uinput` virtual Xbox 360 controller.

### Phase C: Optional Hybrid UDP + XOR-FEC Video Transport

When `"transport": "udp"` is negotiated, video Access Units are fragmented into MTU-safe datagrams (max 1200 B payload) with a 20-byte big-endian header:

| Offset | Size | Type | Field | Description |
|--------|------|------|-------|-------------|
| 0 | 2 | `u16` BE | `magic` | `0x4C43` (`"LC"`) |
| 2 | 1 | `u8` | `flags` | `0x00` = Data fragment, `0x01` = XOR FEC parity packet |
| 3 | 1 | `u8` | `fec_k` | Data fragments per FEC block (e.g. `6`, `0` = no FEC) |
| 4 | 4 | `u32` BE | `frame_id` | Monotonic video frame counter |
| 8 | 8 | `u64` BE | `pts_us` | Presentation timestamp in microseconds |
| 16 | 2 | `u16` BE | `frag_idx` | Data fragment index (`0..frag_count-1`) or parity block index |
| 18 | 2 | `u16` BE | `frag_count` | Total data fragments in this frame |

Each parity packet carries `[xor_len: u16 BE][xor_bytes]` computed over the `fec_k` data fragments in that block, allowing instant single-packet loss recovery with zero retransmission delay.
