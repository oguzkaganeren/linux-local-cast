use crate::crypto::{
    chacha20_poly1305_decrypt, chacha20_poly1305_encrypt, StreamCipher, KEY_LEN, TAG_LEN,
};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::os::fd::AsRawFd;
use std::thread;
use std::time::{Duration, Instant};

pub const UDP_MAGIC: u16 = 0x4C43; // "LC"
pub const UDP_FLAG_DATA: u8 = 0x00;
pub const UDP_FLAG_PARITY: u8 = 0x01;
pub const UDP_HEADER_LEN: usize = 20;
pub const UDP_MAX_CHUNK: usize = 1200;

/// Interleaved stride-4 XOR FEC:
/// Parity group `g` (0..stride) XORs fragments `g, g + stride, g + 2*stride, ...`.
/// Because Wi-Fi AP drops usually lose 2-4 *consecutive* packets in a burst,
/// strided interleaving places each lost packet into a *different* parity group,
/// recovering up to 4 consecutive dropped Wi-Fi packets in <0.1ms with zero RTT!
pub const UDP_FEC_STRIDE: usize = 4;
pub const UDP_MAX_STRIDE: usize = 32;
pub const UDP_MAX_FRAG_COUNT: usize = crate::protocol::MAX_FRAME_SIZE.div_ceil(UDP_MAX_CHUNK);

/// MTU-safe UDP video packetizer with burst-resistant interleaved XOR FEC, optional
/// per-datagram ChaCha20-Poly1305 AEAD encryption, and smooth frame pacing.
pub struct UdpFecSender {
    socket: UdpSocket,
    target: SocketAddr,
    next_frame_id: u32,
    packet_buf: Vec<u8>,
    encryption_key: Option<[u8; KEY_LEN]>,
}

impl UdpFecSender {
    pub fn connect(target: SocketAddr, encryption_key: Option<[u8; KEY_LEN]>) -> io::Result<Self> {
        let bind_addr: SocketAddr = if target.is_ipv6() {
            ([0u16; 8], 0).into()
        } else {
            ([0, 0, 0, 0], 0).into()
        };
        let socket = UdpSocket::bind(bind_addr)?;
        #[cfg(target_os = "linux")]
        unsafe {
            let fd = socket.as_raw_fd();
            let tos: libc::c_int = 0xB8;
            if target.is_ipv6() {
                let _ = libc::setsockopt(
                    fd,
                    libc::IPPROTO_IPV6,
                    libc::IPV6_TCLASS,
                    &tos as *const _ as *const libc::c_void,
                    std::mem::size_of_val(&tos) as libc::socklen_t,
                );
            } else {
                let _ = libc::setsockopt(
                    fd,
                    libc::IPPROTO_IP,
                    libc::IP_TOS,
                    &tos as *const _ as *const libc::c_void,
                    std::mem::size_of_val(&tos) as libc::socklen_t,
                );
            }
            let sndbuf: libc::c_int = 2 * 1024 * 1024;
            let _ = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                &sndbuf as *const _ as *const libc::c_void,
                std::mem::size_of_val(&sndbuf) as libc::socklen_t,
            );
        }

        Ok(Self {
            socket,
            target,
            next_frame_id: 1,
            packet_buf: Vec::with_capacity(UDP_HEADER_LEN + UDP_MAX_CHUNK + TAG_LEN + 2),
            encryption_key,
        })
    }

    /// Fragments a single H.264/H.265/AV1 Access Unit into MTU-safe UDP datagrams + interleaved
    /// XOR FEC parity packets, smoothly paced over up to 5ms so large IDR keyframes never
    /// overflow Wi-Fi AP TX queues.
    pub fn send_frame(&mut self, pts_us: u64, payload: &[u8]) -> io::Result<usize> {
        if payload.is_empty() {
            return Ok(0);
        }

        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1);
        if self.next_frame_id == 0 {
            self.next_frame_id = 1;
        }

        let packets = build_interleaved_fec_packets_encrypted(
            frame_id,
            pts_us,
            payload,
            UDP_MAX_CHUNK,
            UDP_FEC_STRIDE,
            self.encryption_key.as_ref(),
            &mut self.packet_buf,
        )?;

        let total_pkts = packets.len();
        let pace_budget_us: u64 = if total_pkts > 48 {
            5_000
        } else if total_pkts > 16 {
            2_500
        } else {
            0
        };

        let start = Instant::now();
        let mut total_bytes = 0usize;
        for (idx, pkt) in packets.iter().enumerate() {
            if pace_budget_us > 0 && idx > 0 && idx % 4 == 0 {
                let target_us = (pace_budget_us * idx as u64) / total_pkts as u64;
                let elapsed_us = start.elapsed().as_micros() as u64;
                if target_us > elapsed_us {
                    let wait_us = target_us - elapsed_us;
                    if wait_us >= 150 {
                        thread::sleep(Duration::from_micros(wait_us - 50));
                    } else {
                        thread::yield_now();
                    }
                }
            }
            self.socket.send_to(pkt, self.target)?;
            total_bytes += pkt.len();
        }
        Ok(total_bytes)
    }
}

fn write_udp_header(
    out: &mut Vec<u8>,
    flags: u8,
    stride: u8,
    frame_id: u32,
    pts_us: u64,
    frag_idx: u16,
    frag_count: u16,
) {
    out.clear();
    out.extend_from_slice(&UDP_MAGIC.to_be_bytes());
    out.push(flags);
    out.push(stride);
    out.extend_from_slice(&frame_id.to_be_bytes());
    out.extend_from_slice(&pts_us.to_be_bytes());
    out.extend_from_slice(&frag_idx.to_be_bytes());
    out.extend_from_slice(&frag_count.to_be_bytes());
}

#[allow(dead_code)]
pub fn build_interleaved_fec_packets(
    frame_id: u32,
    pts_us: u64,
    payload: &[u8],
    max_chunk: usize,
    max_stride: usize,
    scratch_pkt: &mut Vec<u8>,
) -> io::Result<Vec<Vec<u8>>> {
    build_interleaved_fec_packets_encrypted(
        frame_id,
        pts_us,
        payload,
        max_chunk,
        max_stride,
        None,
        scratch_pkt,
    )
}

/// Builds all data + interleaved strided XOR FEC parity datagrams for a video frame.
/// When `encryption_key` is `Some`, each datagram's body is authenticated & encrypted with
/// ChaCha20-Poly1305 using the 20-byte header as AAD and a unique per-fragment nonce.
pub fn build_interleaved_fec_packets_encrypted(
    frame_id: u32,
    pts_us: u64,
    payload: &[u8],
    max_chunk: usize,
    max_stride: usize,
    encryption_key: Option<&[u8; KEY_LEN]>,
    scratch_pkt: &mut Vec<u8>,
) -> io::Result<Vec<Vec<u8>>> {
    if max_chunk == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "max_chunk must be non-zero",
        ));
    }
    let frag_count = payload.len().div_ceil(max_chunk);
    if frag_count == 0 || frag_count > UDP_MAX_FRAG_COUNT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid UDP fragment count: {}", frag_count),
        ));
    }

    let max_stride = max_stride.clamp(1, UDP_MAX_STRIDE);
    let stride = if frag_count <= 24 {
        max_stride.min(frag_count)
    } else {
        frag_count
            .div_ceil(6)
            .clamp(max_stride, UDP_MAX_STRIDE)
            .min(frag_count)
    };

    let mut parity_xors: Vec<(u16, Vec<u8>)> = (0..stride).map(|_| (0u16, Vec::new())).collect();
    let mut packets = Vec::with_capacity(frag_count + stride);

    for frag_idx in 0..frag_count {
        let offset = frag_idx * max_chunk;
        let chunk = &payload[offset..(offset + max_chunk).min(payload.len())];
        let g = frag_idx % stride;

        let (ref mut xor_len, ref mut xor_buf) = parity_xors[g];
        *xor_len ^= chunk.len() as u16;
        if xor_buf.len() < chunk.len() {
            xor_buf.resize(chunk.len(), 0);
        }
        for (dst, &src) in xor_buf.iter_mut().zip(chunk.iter()) {
            *dst ^= src;
        }

        write_udp_header(
            scratch_pkt,
            UDP_FLAG_DATA,
            stride as u8,
            frame_id,
            pts_us,
            frag_idx as u16,
            frag_count as u16,
        );
        if let Some(key) = encryption_key {
            let nonce = StreamCipher::udp_nonce(
                UDP_FLAG_DATA,
                frame_id,
                frag_idx as u16,
                frag_count as u16,
            );
            let enc = chacha20_poly1305_encrypt(key, &nonce, &scratch_pkt[..UDP_HEADER_LEN], chunk);
            scratch_pkt.extend_from_slice(&enc);
        } else {
            scratch_pkt.extend_from_slice(chunk);
        }
        packets.push(scratch_pkt.clone());
    }

    for (g, (xor_len, xor_buf)) in parity_xors.into_iter().enumerate() {
        write_udp_header(
            scratch_pkt,
            UDP_FLAG_PARITY,
            stride as u8,
            frame_id,
            pts_us,
            g as u16,
            frag_count as u16,
        );
        if let Some(key) = encryption_key {
            let mut plain = Vec::with_capacity(2 + xor_buf.len());
            plain.extend_from_slice(&xor_len.to_be_bytes());
            plain.extend_from_slice(&xor_buf);
            let nonce =
                StreamCipher::udp_nonce(UDP_FLAG_PARITY, frame_id, g as u16, frag_count as u16);
            let enc =
                chacha20_poly1305_encrypt(key, &nonce, &scratch_pkt[..UDP_HEADER_LEN], &plain);
            scratch_pkt.extend_from_slice(&enc);
        } else {
            scratch_pkt.extend_from_slice(&xor_len.to_be_bytes());
            scratch_pkt.extend_from_slice(&xor_buf);
        }
        packets.push(scratch_pkt.clone());
    }

    Ok(packets)
}

/// Reassembles UDP+FEC video frames with interleaved strided XOR recovery and optional decryption.
pub struct UdpFecReassembler {
    active: std::collections::BTreeMap<u32, FrameSlot>,
    last_delivered_id: u32,
    encryption_key: Option<[u8; KEY_LEN]>,
}

struct FrameSlot {
    pts_us: u64,
    frag_count: usize,
    stride: usize,
    data: Vec<Option<Vec<u8>>>,
    parity: Vec<Option<Vec<u8>>>,
    received_data: usize,
}

impl UdpFecReassembler {
    pub fn new(encryption_key: Option<[u8; KEY_LEN]>) -> Self {
        Self {
            active: std::collections::BTreeMap::new(),
            last_delivered_id: 0,
            encryption_key,
        }
    }

    pub fn push_packet(&mut self, datagram: &[u8]) -> Option<(u32, u64, Vec<u8>)> {
        if datagram.len() < UDP_HEADER_LEN {
            return None;
        }
        let magic = u16::from_be_bytes([datagram[0], datagram[1]]);
        if magic != UDP_MAGIC {
            return None;
        }
        let flags = datagram[2];
        let stride = datagram[3] as usize;
        let frame_id = u32::from_be_bytes([datagram[4], datagram[5], datagram[6], datagram[7]]);
        let pts_us = u64::from_be_bytes([
            datagram[8],
            datagram[9],
            datagram[10],
            datagram[11],
            datagram[12],
            datagram[13],
            datagram[14],
            datagram[15],
        ]);
        let frag_idx = u16::from_be_bytes([datagram[16], datagram[17]]) as usize;
        let frag_count = u16::from_be_bytes([datagram[18], datagram[19]]) as usize;
        if frame_id == 0
            || frag_count == 0
            || frag_count > UDP_MAX_FRAG_COUNT
            || stride == 0
            || stride > UDP_MAX_STRIDE
        {
            return None;
        }
        match flags {
            UDP_FLAG_DATA if frag_idx < frag_count => {}
            UDP_FLAG_PARITY if frag_idx < stride => {}
            _ => return None,
        }

        if self.last_delivered_id != 0
            && (frame_id.wrapping_sub(self.last_delivered_id) as i32) <= 0
        {
            return None;
        }

        let decrypted_body: Vec<u8>;
        let body: &[u8] = if let Some(ref key) = self.encryption_key {
            let nonce =
                StreamCipher::udp_nonce(flags, frame_id, frag_idx as u16, frag_count as u16);
            decrypted_body = chacha20_poly1305_decrypt(
                key,
                &nonce,
                &datagram[..UDP_HEADER_LEN],
                &datagram[UDP_HEADER_LEN..],
            )?;
            &decrypted_body
        } else {
            &datagram[UDP_HEADER_LEN..]
        };

        if flags == UDP_FLAG_PARITY && body.len() < 2 {
            return None;
        }

        while self.active.len() >= 4 && !self.active.contains_key(&frame_id) {
            let anchor = self.last_delivered_id;
            let oldest = self
                .active
                .keys()
                .copied()
                .min_by_key(|&id| id.wrapping_sub(anchor) as i32);
            if let Some(oldest) = oldest {
                self.active.remove(&oldest);
            } else {
                break;
            }
        }

        let slot = self.active.entry(frame_id).or_insert_with(|| FrameSlot {
            pts_us,
            frag_count,
            stride,
            data: vec![None; frag_count],
            parity: vec![None; stride],
            received_data: 0,
        });
        if slot.frag_count != frag_count || slot.stride != stride {
            return None;
        }

        let group_idx = if flags == UDP_FLAG_DATA {
            if frag_idx >= frag_count {
                return None;
            }
            if slot.data[frag_idx].is_none() {
                slot.data[frag_idx] = Some(body.to_vec());
                slot.received_data += 1;
            }
            frag_idx % slot.stride
        } else if flags == UDP_FLAG_PARITY {
            if frag_idx >= slot.stride || body.len() < 2 {
                return None;
            }
            if slot.parity[frag_idx].is_none() {
                slot.parity[frag_idx] = Some(body.to_vec());
            }
            frag_idx
        } else {
            return None;
        };

        if let Some(parity) = slot.parity.get(group_idx).and_then(|p| p.as_ref()) {
            let mut missing_idx = None;
            let mut missing_count = 0usize;
            let mut i = group_idx;
            while i < slot.frag_count {
                if slot.data[i].is_none() {
                    missing_idx = Some(i);
                    missing_count += 1;
                }
                i += slot.stride;
            }
            if missing_count == 1 {
                if let Some(m) = missing_idx {
                    let mut rec_len = u16::from_be_bytes([parity[0], parity[1]]);
                    let mut j = group_idx;
                    while j < slot.frag_count {
                        if let Some(ref d) = slot.data[j] {
                            rec_len ^= d.len() as u16;
                        }
                        j += slot.stride;
                    }
                    let rec_len = rec_len as usize;
                    if rec_len <= parity.len().saturating_sub(2) {
                        let mut rec = parity[2..2 + rec_len].to_vec();
                        let mut k = group_idx;
                        while k < slot.frag_count {
                            if let Some(ref d) = slot.data[k] {
                                for (dst, &src) in rec.iter_mut().zip(d.iter()) {
                                    *dst ^= src;
                                }
                            }
                            k += slot.stride;
                        }
                        slot.data[m] = Some(rec);
                        slot.received_data += 1;
                    }
                }
            }
        }

        if slot.received_data == slot.frag_count {
            let done = self.active.remove(&frame_id)?;
            self.active
                .retain(|&id, _| (id.wrapping_sub(frame_id) as i32) > 0);
            self.last_delivered_id = frame_id;

            let total_len: usize = done
                .data
                .iter()
                .filter_map(|d| d.as_ref().map(|v| v.len()))
                .try_fold(0usize, |acc, n| acc.checked_add(n))?;
            if total_len > crate::protocol::MAX_FRAME_SIZE {
                return None;
            }
            let mut out = Vec::with_capacity(total_len);
            for chunk in done.data.into_iter().flatten() {
                out.extend_from_slice(&chunk);
            }
            return Some((frame_id, done.pts_us, out));
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::derive_session_key;

    #[test]
    fn interleaved_fec_recovers_four_consecutive_wifi_burst_drops() {
        let original: Vec<u8> = (0..15_123u32)
            .map(|i| ((i * 31 + 7) & 0xFF) as u8)
            .collect();
        let mut scratch = Vec::new();
        let packets = build_interleaved_fec_packets(
            42,
            987_654,
            &original,
            UDP_MAX_CHUNK,
            UDP_FEC_STRIDE,
            &mut scratch,
        )
        .unwrap();

        let mut reassembler = UdpFecReassembler::new(None);
        let mut result = None;
        for pkt in packets {
            let flags = pkt[2];
            let frag_idx = u16::from_be_bytes([pkt[16], pkt[17]]);
            if flags == UDP_FLAG_DATA && matches!(frag_idx, 5..=8) {
                continue;
            }
            if let Some(done) = reassembler.push_packet(&pkt) {
                result = Some(done);
            }
        }

        let (fid, pts, recovered) =
            result.expect("Interleaved FEC must recover 4 consecutive drops");
        assert_eq!(fid, 42);
        assert_eq!(pts, 987_654);
        assert_eq!(recovered, original);
    }

    #[test]
    fn encrypted_udp_fec_recovers_drops_and_rejects_tampering() {
        let key = derive_session_key("4321", b"clientnonce00001", b"servernonce00002");
        let original: Vec<u8> = (0..8_000u32).map(|i| ((i * 17 + 3) & 0xFF) as u8).collect();
        let mut scratch = Vec::new();
        let packets = build_interleaved_fec_packets_encrypted(
            9,
            555_555,
            &original,
            UDP_MAX_CHUNK,
            UDP_FEC_STRIDE,
            Some(&key),
            &mut scratch,
        )
        .unwrap();

        let mut reassembler = UdpFecReassembler::new(Some(key));
        let mut result = None;
        for (i, mut pkt) in packets.into_iter().enumerate() {
            if i == 2 {
                // Corrupt packet 2 -> AEAD rejects it, FEC recovers it from parity!
                pkt[25] ^= 0xFF;
            }
            if let Some(done) = reassembler.push_packet(&pkt) {
                result = Some(done);
            }
        }

        let (fid, pts, recovered) = result.expect("Encrypted FEC must recover corrupted packet");
        assert_eq!(fid, 9);
        assert_eq!(pts, 555_555);
        assert_eq!(recovered, original);
    }

    #[test]
    fn handles_single_fragment_frame_with_parity_backup() {
        let original = b"tiny-p-frame-payload-0123456789".to_vec();
        let mut scratch = Vec::new();
        let packets =
            build_interleaved_fec_packets(7, 111, &original, UDP_MAX_CHUNK, 4, &mut scratch)
                .unwrap();
        assert_eq!(packets.len(), 2);

        let mut reassembler = UdpFecReassembler::new(None);
        let (fid, pts, recovered) = reassembler
            .push_packet(&packets[1])
            .expect("parity recovers 1-frag frame");
        assert_eq!(fid, 7);
        assert_eq!(pts, 111);
        assert_eq!(recovered, original);
    }

    #[test]
    fn rejects_invalid_chunk_and_stride_without_panic() {
        let mut scratch = Vec::new();
        assert!(build_interleaved_fec_packets(1, 0, b"abc", 0, 4, &mut scratch).is_err());
        // max_stride > 32 must be clamped instead of panicking on large fragment counts
        let big = vec![0u8; 40 * 100];
        let pkts = build_interleaved_fec_packets(2, 0, &big, 100, 99, &mut scratch).unwrap();
        assert!(!pkts.is_empty());

        let mut reassembler = UdpFecReassembler::new(None);
        let mut bad_stride = pkts[0].clone();
        bad_stride[3] = 200; // > UDP_MAX_STRIDE
        assert!(reassembler.push_packet(&bad_stride).is_none());
        let mut bad_zero_id = pkts[0].clone();
        bad_zero_id[4..8].copy_from_slice(&0u32.to_be_bytes());
        assert!(reassembler.push_packet(&bad_zero_id).is_none());
    }
}
