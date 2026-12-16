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
  "codecs": ["h264", "h265"]
}
```
*(Older receivers omit `codecs`; senders default to `["h264"]`.)*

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
{"type":"start","version":1,"width":1920,"height":1080,"fps":60,"video_codec":"h265","low_latency":true,"audio_enabled":true,"audio_sample_rate":48000,"audio_channels":2,"audio_format":"pcm_s16le","sender_name":"cachyos-pc"}
```
*(Supported `video_codec` values: `"h264"` (default) and `"h265"`. `low_latency` defaults to `true` for Game mode; `false` enables smooth VSync jitter buffering.)*

2. **Receiver -> Sender**:
```json
{"type":"ok"}
```
or on error/busy:
```json
{"type":"error","reason":"Already receiving from another device"}
```

### Phase B: Binary Framed Stream

Immediately after `{"type":"ok"}\n`, the sender writes a continuous sequence of binary frames. Each frame begins with a **13-byte big-endian header**:

| Offset | Size | Type | Field | Description |
|--------|------|------|-------|-------------|
| 0 | 1 | `u8` | `frame_type` | `0x01` = H.264 Annex-B AU, `0x02` = PCM S16LE Audio, `0x03` = Keepalive/Ping, `0x04` = Stop |
| 1 | 8 | `u64` BE | `pts_us` | Presentation timestamp in microseconds |
| 9 | 4 | `u32` BE | `payload_len` | Payload size in bytes (max 16 MiB) |
| 13 | `payload_len` | `[u8]` | `payload` | Raw frame payload |

- **Video (`0x01`)**: H.264 or H.265/HEVC Annex-B byte-stream (`00 00 00 01` start codes), aligned to Access Units (1 frame per packet), with VPS/SPS/PPS repeated on every IDR keyframe (`config-interval=-1`).
- **Audio (`0x02`)**: Raw interleaved 16-bit signed little-endian PCM (`pcm_s16le`), 48000 Hz, 2 channels (stereo). Zero encoding/decoding latency.
- **Keepalive (`0x03`)**: Empty payload (`payload_len = 0`), sent periodically if video is idle.
- **Stop (`0x04`)**: Empty payload (`payload_len = 0`), graceful disconnect.
