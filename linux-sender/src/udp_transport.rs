use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::os::fd::AsRawFd;
use std::thread;
use std::time::Duration;

pub const UDP_MAGIC: u16 = 0x4C43; // "LC"
pub const UDP_FLAG_DATA: u8 = 0x00;
pub const UDP_FLAG_PARITY: u8 = 0x01;
pub const UDP_HEADER_LEN: usize = 20;
pub const UDP_MAX_CHUNK: usize = 1200;
pub const UDP_FEC_BLOCK_SIZE: usize = 6;

/// MTU-safe UDP video packetizer with lightweight XOR block FEC parity packets.
/// Recovers any single lost packet per block of `fec_k` datagrams on Wi-Fi with zero RTT delay.
pub struct UdpFecSender {
    socket: UdpSocket,
    target: SocketAddr,
    next_frame_id: u32,
    packet_buf: Vec<u8>,
    parity_buf: Vec<u8>,
}

impl UdpFecSender {
    pub fn connect(target: SocketAddr) -> io::Result<Self> {
        let socket = UdpSocket::bind(("0.0.0.0", 0))?;
        #[cfg(target_os = "linux")]
        unsafe {
            let fd = socket.as_raw_fd();
            // DSCP EF (0xB8) for Wi-Fi 802.11e WMM Voice/Video priority
            let tos: libc::c_int = 0xB8;
            let _ = libc::setsockopt(
                fd,
                libc::IPPROTO_IP,
                libc::IP_TOS,
                &tos as *const _ as *const libc::c_void,
                std::mem::size_of_val(&tos) as libc::socklen_t,
            );
            let sndbuf: libc::c_int = 1024 * 1024;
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
            packet_buf: Vec::with_capacity(UDP_HEADER_LEN + UDP_MAX_CHUNK + 2),
            parity_buf: Vec::with_capacity(UDP_MAX_CHUNK),
        })
    }

    /// Fragments a single H.264/H.265 Access Unit into MTU-safe UDP datagrams + XOR FEC parity packets.
    /// Returns total UDP payload bytes transmitted.
    pub fn send_frame(&mut self, pts_us: u64, payload: &[u8]) -> io::Result<usize> {
        if payload.is_empty() {
            return Ok(0);
        }

        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1);
        if self.next_frame_id == 0 {
            self.next_frame_id = 1;
        }

        let packets = build_fec_packets(
            frame_id,
            pts_us,
            payload,
            UDP_MAX_CHUNK,
            UDP_FEC_BLOCK_SIZE,
            &mut self.packet_buf,
            &mut self.parity_buf,
        )?;

        let mut total_bytes = 0usize;
        let mut sent_since_pace = 0usize;
        for pkt in &packets {
            self.socket.send_to(pkt, self.target)?;
            total_bytes += pkt.len();
            sent_since_pace += 1;
            // Gentle micro-pacing on large IDR keyframes prevents overflowing consumer Wi-Fi AP TX queues
            if packets.len() > 24 && sent_since_pace >= 8 {
                sent_since_pace = 0;
                thread::sleep(Duration::from_micros(60));
            }
        }
        Ok(total_bytes)
    }
}

fn write_udp_header(
    out: &mut Vec<u8>,
    flags: u8,
    fec_k: u8,
    frame_id: u32,
    pts_us: u64,
    frag_idx: u16,
    frag_count: u16,
) {
    out.clear();
    out.extend_from_slice(&UDP_MAGIC.to_be_bytes());
    out.push(flags);
    out.push(fec_k);
    out.extend_from_slice(&frame_id.to_be_bytes());
    out.extend_from_slice(&pts_us.to_be_bytes());
    out.extend_from_slice(&frag_idx.to_be_bytes());
    out.extend_from_slice(&frag_count.to_be_bytes());
}

/// Builds all data + XOR FEC parity datagrams for a video frame.
pub fn build_fec_packets(
    frame_id: u32,
    pts_us: u64,
    payload: &[u8],
    max_chunk: usize,
    fec_block_size: usize,
    scratch_pkt: &mut Vec<u8>,
    scratch_parity: &mut Vec<u8>,
) -> io::Result<Vec<Vec<u8>>> {
    let frag_count = payload.len().div_ceil(max_chunk);
    if frag_count == 0 || frag_count > u16::MAX as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid UDP fragment count: {}", frag_count),
        ));
    }
    let fec_k = fec_block_size.clamp(1, u8::MAX as usize).min(frag_count);
    let num_blocks = frag_count.div_ceil(fec_k);
    let mut packets = Vec::with_capacity(frag_count + num_blocks);

    for block_idx in 0..num_blocks {
        let start = block_idx * fec_k;
        let end = (start + fec_k).min(frag_count);
        let mut xor_len: u16 = 0;
        let mut max_len_in_block = 0usize;

        for frag_idx in start..end {
            let offset = frag_idx * max_chunk;
            let chunk = &payload[offset..(offset + max_chunk).min(payload.len())];
            max_len_in_block = max_len_in_block.max(chunk.len());
        }

        scratch_parity.clear();
        scratch_parity.resize(max_len_in_block, 0);

        for frag_idx in start..end {
            let offset = frag_idx * max_chunk;
            let chunk = &payload[offset..(offset + max_chunk).min(payload.len())];
            xor_len ^= chunk.len() as u16;
            for (dst, &src) in scratch_parity.iter_mut().zip(chunk.iter()) {
                *dst ^= src;
            }

            write_udp_header(
                scratch_pkt,
                UDP_FLAG_DATA,
                fec_k as u8,
                frame_id,
                pts_us,
                frag_idx as u16,
                frag_count as u16,
            );
            scratch_pkt.extend_from_slice(chunk);
            packets.push(scratch_pkt.clone());
        }

        // Emit XOR parity packet immediately after its data block
        write_udp_header(
            scratch_pkt,
            UDP_FLAG_PARITY,
            fec_k as u8,
            frame_id,
            pts_us,
            block_idx as u16,
            frag_count as u16,
        );
        scratch_pkt.extend_from_slice(&xor_len.to_be_bytes());
        scratch_pkt.extend_from_slice(scratch_parity);
        packets.push(scratch_pkt.clone());
    }

    Ok(packets)
}

/// Reassembles UDP+FEC video frames on the receiver (used by `--test-receiver` and unit tests).
pub struct UdpFecReassembler {
    active: std::collections::BTreeMap<u32, FrameSlot>,
    last_delivered_id: u32,
}

struct FrameSlot {
    pts_us: u64,
    frag_count: usize,
    fec_k: usize,
    data: Vec<Option<Vec<u8>>>,
    parity: Vec<Option<Vec<u8>>>,
    received_data: usize,
}

impl UdpFecReassembler {
    pub fn new() -> Self {
        Self {
            active: std::collections::BTreeMap::new(),
            last_delivered_id: 0,
        }
    }

    /// Feeds one UDP datagram. Returns `Some((frame_id, pts_us, frame_bytes))` once a frame is complete.
    pub fn push_packet(&mut self, datagram: &[u8]) -> Option<(u32, u64, Vec<u8>)> {
        if datagram.len() < UDP_HEADER_LEN {
            return None;
        }
        let magic = u16::from_be_bytes([datagram[0], datagram[1]]);
        if magic != UDP_MAGIC {
            return None;
        }
        let flags = datagram[2];
        let fec_k = (datagram[3] as usize).max(1);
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
        if frag_count == 0 {
            return None;
        }

        // Ignore stale frames older than or equal to the last delivered frame
        if self.last_delivered_id != 0
            && (frame_id.wrapping_sub(self.last_delivered_id) as i32) <= 0
        {
            return None;
        }

        // Keep at most 4 concurrent frames in flight
        while self.active.len() >= 4 && !self.active.contains_key(&frame_id) {
            if let Some(&oldest) = self.active.keys().next() {
                self.active.remove(&oldest);
            } else {
                break;
            }
        }

        let num_blocks = frag_count.div_ceil(fec_k);
        let slot = self.active.entry(frame_id).or_insert_with(|| FrameSlot {
            pts_us,
            frag_count,
            fec_k,
            data: vec![None; frag_count],
            parity: vec![None; num_blocks],
            received_data: 0,
        });
        if slot.frag_count != frag_count {
            return None;
        }

        let body = &datagram[UDP_HEADER_LEN..];
        let block_idx = if flags == UDP_FLAG_DATA {
            if frag_idx >= frag_count {
                return None;
            }
            if slot.data[frag_idx].is_none() {
                slot.data[frag_idx] = Some(body.to_vec());
                slot.received_data += 1;
            }
            frag_idx / slot.fec_k
        } else if flags == UDP_FLAG_PARITY {
            if frag_idx >= slot.parity.len() || body.len() < 2 {
                return None;
            }
            if slot.parity[frag_idx].is_none() {
                slot.parity[frag_idx] = Some(body.to_vec());
            }
            frag_idx
        } else {
            return None;
        };

        // Attempt instant XOR FEC recovery for this block
        if let Some(parity) = slot.parity.get(block_idx).and_then(|p| p.as_ref()) {
            let start = block_idx * slot.fec_k;
            let end = (start + slot.fec_k).min(slot.frag_count);
            let mut missing_idx = None;
            let mut missing_count = 0usize;
            for i in start..end {
                if slot.data[i].is_none() {
                    missing_idx = Some(i);
                    missing_count += 1;
                }
            }
            if missing_count == 1 {
                if let Some(m) = missing_idx {
                    let mut rec_len = u16::from_be_bytes([parity[0], parity[1]]);
                    for i in start..end {
                        if let Some(ref d) = slot.data[i] {
                            rec_len ^= d.len() as u16;
                        }
                    }
                    let rec_len = rec_len as usize;
                    if rec_len <= parity.len().saturating_sub(2) {
                        let mut rec = parity[2..2 + rec_len].to_vec();
                        for i in start..end {
                            if let Some(ref d) = slot.data[i] {
                                for (dst, &src) in rec.iter_mut().zip(d.iter()) {
                                    *dst ^= src;
                                }
                            }
                        }
                        slot.data[m] = Some(rec);
                        slot.received_data += 1;
                    }
                }
            }
        }

        if slot.received_data == slot.frag_count {
            let done = self.active.remove(&frame_id)?;
            // Drop any older incomplete frames
            self.active
                .retain(|&id, _| (id.wrapping_sub(frame_id) as i32) > 0);
            self.last_delivered_id = frame_id;

            let total_len: usize = done
                .data
                .iter()
                .filter_map(|d| d.as_ref().map(|v| v.len()))
                .sum();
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

    #[test]
    fn fec_recovers_single_dropped_packet_per_block() {
        // 15 KB frame -> 13 data fragments -> 3 FEC blocks (6 + 6 + 1)
        let original: Vec<u8> = (0..15_123u32).map(|i| ((i * 31 + 7) & 0xFF) as u8).collect();
        let mut scratch_pkt = Vec::new();
        let mut scratch_parity = Vec::new();
        let packets = build_fec_packets(
            42,
            987_654,
            &original,
            UDP_MAX_CHUNK,
            UDP_FEC_BLOCK_SIZE,
            &mut scratch_pkt,
            &mut scratch_parity,
        )
        .unwrap();

        // Drop 1 data packet from EVERY block (frag 2 in block 0, frag 11 in block 1, frag 12 in block 2)
        let mut reassembler = UdpFecReassembler::new();
        let mut result = None;
        for pkt in packets {
            let flags = pkt[2];
            let frag_idx = u16::from_be_bytes([pkt[16], pkt[17]]);
            if flags == UDP_FLAG_DATA && matches!(frag_idx, 2 | 11 | 12) {
                continue;
            }
            if let Some(done) = reassembler.push_packet(&pkt) {
                result = Some(done);
            }
        }

        let (fid, pts, recovered) = result.expect("FEC must reconstruct missing fragments");
        assert_eq!(fid, 42);
        assert_eq!(pts, 987_654);
        assert_eq!(recovered, original);
    }

    #[test]
    fn handles_single_fragment_frame_with_parity_backup() {
        let original = b"tiny-p-frame-payload-0123456789".to_vec();
        let mut p1 = Vec::new();
        let mut p2 = Vec::new();
        let packets = build_fec_packets(7, 111, &original, UDP_MAX_CHUNK, 6, &mut p1, &mut p2)
            .unwrap();
        assert_eq!(packets.len(), 2); // 1 data + 1 parity

        // Drop the data packet; parity alone must recover the entire frame!
        let mut reassembler = UdpFecReassembler::new();
        let (fid, pts, recovered) = reassembler
            .push_packet(&packets[1])
            .expect("parity recovers 1-frag frame");
        assert_eq!(fid, 7);
        assert_eq!(pts, 111);
        assert_eq!(recovered, original);
    }
}
