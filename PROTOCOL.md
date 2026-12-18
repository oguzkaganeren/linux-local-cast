# LocalCast Wire Protocol (v1)

LocalCast is a zero-internet, local-network screen mirroring protocol designed for ultra-low latency between a Linux sender and an Android TV / tablet / phone receiver.

## 1. Device Discovery (UDP Port `53318`)

LocalCast uses UDP broadcast (`255.255.255.255:53318`), IPv4 multicast (`224.0.0.167:53318`), and one-shot `/24` unicast probes for LocalSend-style automatic discovery without mDNS/Avahi or internet access.

### Receiver Beacon (TV -> LAN, every 1.5s & on probe)
*(The Linux sender listens passively on UDP `53318` + multicast `224.0.0.167` when available, and also receives direct unicast probe replies on an ephemeral port.)*
```json
{
  "type": "localcast_receiver",
  "version": 1,
  "id": "tv-unique-id",
  "name": "Living Room TV",
  "model": "Android TV",
  "stream_port": 53320,
  "width": 3840,
  "height": 2160,
  "codecs": ["h264", "h265", "h265_10bit", "hdr10", "av1"],
  "audio_codecs": ["pcm_s16le", "opus"],
  "pin_required": false,
  "app_version": "1.0.3"
}
```
*(Older receivers omit optional fields; senders default to `["h264"]`, `["pcm_s16le"]`, `pin_required: false`, `app_version: ""`.)*

### Sender Probe (PC -> LAN, on startup and manual refresh)
```json
{
  "type": "localcast_discover",
  "version": 1
}
```

---

## 2. Media & Control Transport (TCP Port `53320`, `TCP_NODELAY`)

### Phase A: JSON Line Handshake (UTF-8, terminated by `\n`)

1. **Sender -> Receiver** (max 16 KiB line; `pin` is never sent in plaintext):
```json
{"type":"start","version":1,"width":1920,"height":1080,"fps":60,"video_codec":"h265","low_latency":true,"transport":"udp","feedback":true,"diag_log":false,"hdr":false,"encrypt":true,"enc_nonce":"00112233445566778899aabbccddeeff","enc_pubkey":"<64-hex-x25519-pub>","benchmark":false,"audio_enabled":true,"audio_sample_rate":48000,"audio_channels":2,"audio_format":"opus","sender_name":"cachyos-pc","sender_id":"pc-unique-id"}
```
*(Supported `video_codec`: `"h264"`, `"h265"`, `"av1"`. `audio_format`: `"pcm_s16le"` or `"opus"` (48 kHz stereo, 10 ms frames). `transport`: `"tcp"` or `"udp"` (hybrid UDP+FEC video + TCP control/audio). `hdr`: enables BT.2020/ST2084 HDR10 decoder metadata. `encrypt` + `enc_pubkey` + `enc_nonce`: enables RFC 7748 X25519 + RFC 8439 ChaCha20-Poly1305 AEAD encryption. When PIN pairing is enabled on the TV, `encrypt: true` is required for streaming (plaintext downgrade is rejected). `benchmark: true` runs a fast unencrypted LAN RTT/jitter/throughput test without opening MediaCodec.)*

2. **Optional PIN Challenge (when PIN pairing is enabled on Receiver)**:
- Receiver -> Sender:
```json
{"type":"auth_challenge","reason":"Enter the 4-digit PIN shown on TV","enc_nonce":"<hex>","enc_pubkey":"<64-hex-x25519-pub>"}
```
- Sender -> Receiver (no plaintext PIN or `pair_token`; proof is `HMAC-SHA256(shared, "LocalCast-Auth-v2" || c_pk || s_pk || c_nonce || s_nonce || secret)`):
```json
{"type":"auth_response","auth_proof":"<64-hex-hmac>","sender_id":"pc-unique-id"}
```

3. **Receiver -> Sender**:
```json
{"type":"ok","udp_port":53321,"encrypted":true,"enc_nonce":"ffeeddccbbaa99887766554433221100","enc_pubkey":"<64-hex-x25519-pub>","pair_token_enc":"<optional-aead-hex>"}
```
*(On first successful PIN pairing, `pair_token_enc` carries a fresh 32-byte per-device token encrypted under `session_key` with nonce `[0x04, 0..0]` and AAD `"LocalCast-PairToken-v2"`. Failed PIN attempts are rate-limited: 5 failures trigger a 30-second lockout.)*
or when PIN pairing is required:
```json
{"type":"pin_required","reason":"Enter the 4-digit PIN shown on TV"}
```
or on error/busy:
```json
{"type":"error","reason":"Already receiving from another device"}
```

### Phase B: Binary Framed Stream

Each frame begins with a **13-byte big-endian header**:

| Offset | Size | Type | Field | Description |
|--------|------|------|-------|-------------|
| 0 | 1 | `u8` | `frame_type` | See table below |
| 1 | 8 | `u64` BE | `pts_us` | Presentation timestamp (or Ping/Pong monotonic timestamp) in microseconds |
| 9 | 4 | `u32` BE | `payload_len` | Wire payload size in bytes (max 16 MiB for video/bench, 256 KiB for audio, 16 KiB + tag for diag, 1 KiB + tag for control frames; includes 16-byte Poly1305 tag when encrypted) |
| 13 | `payload_len` | `[u8]` | `payload` | Raw or AEAD-encrypted payload |

#### Frame Types
| ID | Direction | Name | Payload |
|----|-----------|------|---------|
| `0x01` | PC → TV | Video AU/TU | H.264/H.265 Annex-B AU or AV1 OBU TU |
| `0x02` | PC → TV | Audio | Raw 48 kHz stereo `pcm_s16le` or 10 ms `opus` packet |
| `0x03` | PC → TV | Ping | Empty; `pts_us` carries sender monotonic µs for RTT |
| `0x04` | Both | Stop | Empty; graceful disconnect |
| `0x05` | TV → PC | Keyframe Req | Empty; triggers immediate `GstForceKeyUnit` IDR |
| `0x06` | TV → PC | Stats | 12 B BE: `[render_fps_x10: u16][decode_us_avg: u32][dropped_frames: u32][queue_depth: u16]` |
| `0x07` | TV → PC | Pong | Empty; echoes Ping `pts_us` |
| `0x08` | TV → PC | Gamepad Input | 16 B BE: `[buttons: u16][lx..ry: 4×i16][lt: u8][rt: u8][pad_id: u8 (0..3)][reserved: 3 B]` |
| `0x09` | TV → PC | Diagnostic Log | UTF-8 diagnostic event line (when `diag_log: true`) |
| `0x0A` | TV → PC | Remote Input | 12 B BE: `[kind: u8 (1=Move,2=Btn,3=Scroll,4=Key)][flag: u8][arg1: u16/i16][arg2: i16][pad]` |
| `0x0B` | PC → TV | Gamepad Rumble | 7 B BE: `[pad_id: u8][strong: u16][weak: u16][duration_ms: u16]` |
| `0x0C` | PC → TV | Benchmark Burst | 64 KiB test payload (when `benchmark: true`) |
| `0x0D` | TV → PC | Benchmark Ack | 16 B BE: `[bytes_received: u64][duration_ms: u32][jitter_us: u32]` |

### Optional AEAD Encryption (X25519 + RFC 8439 ChaCha20-Poly1305)

When `"encrypted": true` is negotiated, both endpoints compute `shared = X25519(sk, peer_pk)` (rejecting all-zero points) and derive a 32-byte key via HMAC-SHA256 extract (`salt = "LocalCast-v2-Salt" || client_nonce || server_nonce`, `ikm = shared || auth_secret`) and expand (`info = "LocalCast-AEAD-Key-v2" || 0x01`).
- **TCP frames**: 12-byte nonce `[dir: 0x01=PC→TV / 0x02=TV→PC][0,0,0][seq: u64 BE]`, AAD = 13-byte frame header, wire payload = `ciphertext || 16-byte Poly1305 tag` (minimum 16 bytes even for empty control frames).
- **UDP datagrams**: 12-byte nonce `[0x03][flags][0,0][frame_id: u32 BE][frag_idx: u16 BE][frag_count: u16 BE]`, AAD = 20-byte UDP header, wire body = `ciphertext || 16-byte Poly1305 tag`.
- **Pair token envelope**: 12-byte nonce `[0x04][0..0]`, AAD = `"LocalCast-PairToken-v2"`.

---

## 3. Optional Hybrid UDP + Interleaved Strided XOR-FEC Video Transport

When `"transport": "udp"` is negotiated, video frames are fragmented into MTU-safe datagrams (max 1200 B chunk) with a 20-byte big-endian header:

| Offset | Size | Type | Field | Description |
|--------|------|------|-------|-------------|
| 0 | 2 | `u16` BE | `magic` | `0x4C43` (`"LC"`) |
| 2 | 1 | `u8` | `flags` | `0x00` = Data fragment, `0x01` = XOR FEC parity packet |
| 3 | 1 | `u8` | `stride` | Interleaving stride `s` (`1..32`; parity group `g` covers fragments `i % s == g`) |
| 4 | 4 | `u32` BE | `frame_id` | Monotonic video frame counter (`0` is reserved and skipped on wraparound) |
| 8 | 8 | `u64` BE | `pts_us` | Presentation timestamp in microseconds |
| 16 | 2 | `u16` BE | `frag_idx` | Data fragment index (`0..frag_count-1`) or parity group index (`0..stride-1`) |
| 18 | 2 | `u16` BE | `frag_count` | Total data fragments in this frame (`1..13982`) |

Interleaved strided parity recovers up to `stride` **consecutive** Wi-Fi burst packet drops in `<0.1 ms` with zero RTT delay. Each parity body carries `[xor_len: u16 BE][xor_bytes]` over its strided group.
