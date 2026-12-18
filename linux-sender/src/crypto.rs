//! Zero-dependency RFC 8439 ChaCha20-Poly1305 AEAD + SHA-256 / HKDF-SHA256
//! for optional authenticated LAN media encryption between Linux sender and Android TV.

use std::fs::File;
use std::io::{self, Read};

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;

// --- SHA-256 (FIPS 180-4) ---

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        k_block[..32].copy_from_slice(&sha256(key));
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(64 + msg.len());
    for b in k_block {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(msg);
    let inner_hash = sha256(&inner);

    let mut outer = [0u8; 64 + 32];
    for i in 0..64 {
        outer[i] = k_block[i] ^ 0x5c;
    }
    outer[64..].copy_from_slice(&inner_hash);
    sha256(&outer)
}

/// Fills `dest` with cryptographically secure random bytes from the OS CSPRNG.
pub fn fill_random_bytes(dest: &mut [u8]) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut offset = 0usize;
        while offset < dest.len() {
            let rc = unsafe {
                libc::getrandom(
                    dest[offset..].as_mut_ptr() as *mut libc::c_void,
                    dest.len() - offset,
                    0,
                )
            };
            if rc > 0 {
                offset += rc as usize;
            } else if rc == 0 {
                break;
            } else {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
        }
        if offset == dest.len() {
            return Ok(());
        }
    }
    let mut f = File::open("/dev/urandom")?;
    f.read_exact(dest)
}

pub fn zeroize(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

// --- Constant-time RFC 7748 X25519 (TweetNaCl 16x16-bit signed limbs) ---

type Fe = [i64; 16];

const X25519_BASEPOINT: [u8; 32] = {
    let mut b = [0u8; 32];
    b[0] = 9;
    b
};

fn fe_car(o: &mut Fe) {
    for i in 0..16 {
        o[i] += 1i64 << 16;
        let c = o[i] >> 16;
        if i < 15 {
            o[i + 1] += c - 1;
        } else {
            o[0] += (c - 1) * 38;
        }
        o[i] -= c << 16;
    }
}

fn fe_sel(p: &mut Fe, q: &mut Fe, b: i64) {
    let c = !(b - 1);
    for i in 0..16 {
        let t = c & (p[i] ^ q[i]);
        p[i] ^= t;
        q[i] ^= t;
    }
}

fn fe_unpack(o: &mut Fe, n: &[u8; 32]) {
    for i in 0..16 {
        o[i] = (n[2 * i] as i64) + ((n[2 * i + 1] as i64) << 8);
    }
    o[15] &= 0x7fff;
}

fn fe_pack(o: &mut [u8; 32], n: &Fe) {
    let mut t = *n;
    let mut m: Fe = [0; 16];
    fe_car(&mut t);
    fe_car(&mut t);
    fe_car(&mut t);
    for _ in 0..2 {
        m[0] = t[0] - 0xffed;
        for i in 1..15 {
            m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
            m[i - 1] &= 0xffff;
        }
        m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
        let b = (m[15] >> 16) & 1;
        m[14] &= 0xffff;
        fe_sel(&mut t, &mut m, 1 - b);
    }
    for i in 0..16 {
        o[2 * i] = (t[i] & 0xff) as u8;
        o[2 * i + 1] = ((t[i] >> 8) & 0xff) as u8;
    }
}

fn fe_add(o: &mut Fe, a: &Fe, b: &Fe) {
    for i in 0..16 {
        o[i] = a[i] + b[i];
    }
}

fn fe_sub(o: &mut Fe, a: &Fe, b: &Fe) {
    for i in 0..16 {
        o[i] = a[i] - b[i];
    }
}

fn fe_mul(o: &mut Fe, a: &Fe, b: &Fe) {
    let mut t = [0i64; 31];
    for i in 0..16 {
        for j in 0..16 {
            t[i + j] += a[i] * b[j];
        }
    }
    for i in 0..15 {
        t[i] += 38 * t[i + 16];
    }
    o.copy_from_slice(&t[..16]);
    fe_car(o);
    fe_car(o);
}

fn fe_sq(o: &mut Fe, a: &Fe) {
    fe_mul(o, a, a);
}

fn fe_inv(o: &mut Fe, i: &Fe) {
    let mut c = *i;
    for a in (0..=253).rev() {
        let tmp = c;
        fe_sq(&mut c, &tmp);
        if a != 2 && a != 4 {
            let tmp2 = c;
            fe_mul(&mut c, &tmp2, i);
        }
    }
    *o = c;
}

/// Computes X25519 scalar multiplication per RFC 7748.
/// Returns `None` if the resulting shared secret is the all-zero low-order point.
pub fn x25519(scalar: &[u8; 32], point: &[u8; 32]) -> Option<[u8; 32]> {
    let mut z = *scalar;
    z[31] = (z[31] & 127) | 64;
    z[0] &= 248;

    let mut x = [0i64; 16];
    fe_unpack(&mut x, point);
    let mut a = [0i64; 16];
    let mut b = x;
    let mut c = [0i64; 16];
    let mut d = [0i64; 16];
    let mut e = [0i64; 16];
    let mut f = [0i64; 16];
    let mut _121665 = [0i64; 16];
    a[0] = 1;
    d[0] = 1;
    _121665[0] = 0xdb41;
    _121665[1] = 1;

    for i in (0..=254).rev() {
        let r = ((z[i >> 3] >> (i & 7)) & 1) as i64;
        fe_sel(&mut a, &mut b, r);
        fe_sel(&mut c, &mut d, r);
        fe_add(&mut e, &a, &c);
        let a_prev = a;
        fe_sub(&mut a, &a_prev, &c);
        let c_tmp = b;
        fe_add(&mut c, &c_tmp, &d);
        let b_tmp = b;
        fe_sub(&mut b, &b_tmp, &d);
        let e_tmp = e;
        fe_sq(&mut d, &e_tmp);
        let a_tmp = a;
        fe_sq(&mut f, &a_tmp);
        let c_in = c;
        let a_in = a;
        fe_mul(&mut a, &c_in, &a_in);
        let e_in = e;
        let b_in = b;
        fe_mul(&mut c, &b_in, &e_in);
        let a_in = a;
        let c_in = c;
        fe_add(&mut e, &a_in, &c_in);
        fe_sub(&mut a, &a_in, &c_in);
        let a_in = a;
        fe_sq(&mut b, &a_in);
        let d_in = d;
        let f_in = f;
        fe_sub(&mut c, &d_in, &f_in);
        let c_in = c;
        fe_mul(&mut a, &c_in, &_121665);
        let a_in = a;
        fe_add(&mut a, &a_in, &d_in);
        let c_in = c;
        let a_in = a;
        fe_mul(&mut c, &c_in, &a_in);
        fe_mul(&mut a, &d_in, &f_in);
        let b_in = b;
        fe_mul(&mut d, &b_in, &x);
        let e_in = e;
        fe_sq(&mut b, &e_in);
        fe_sel(&mut a, &mut b, r);
        fe_sel(&mut c, &mut d, r);
    }

    let mut inv = [0i64; 16];
    fe_inv(&mut inv, &c);
    let a_in = a;
    fe_mul(&mut a, &a_in, &inv);
    let mut out = [0u8; 32];
    fe_pack(&mut out, &a);
    zeroize(&mut z);

    let mut acc = 0u8;
    for &byte in &out {
        acc |= byte;
    }
    if acc == 0 {
        None
    } else {
        Some(out)
    }
}

pub fn x25519_keypair() -> io::Result<([u8; 32], [u8; 32])> {
    let mut sk = [0u8; 32];
    fill_random_bytes(&mut sk)?;
    let pk = x25519(&sk, &X25519_BASEPOINT)
        .ok_or_else(|| io::Error::other("X25519 basepoint multiplication failed"))?;
    Ok((sk, pk))
}

/// Computes a transcript-bound HMAC-SHA256 authentication proof without transmitting `secret`.
pub fn compute_auth_proof(
    shared: &[u8; 32],
    client_pk: &[u8; 32],
    server_pk: &[u8; 32],
    client_nonce: &[u8],
    server_nonce: &[u8],
    secret: &[u8],
) -> [u8; 32] {
    let label = b"LocalCast-Auth-v2";
    let mut msg = Vec::with_capacity(
        label.len() + 64 + client_nonce.len() + server_nonce.len() + secret.len(),
    );
    msg.extend_from_slice(label);
    msg.extend_from_slice(client_pk);
    msg.extend_from_slice(server_pk);
    msg.extend_from_slice(client_nonce);
    msg.extend_from_slice(server_nonce);
    msg.extend_from_slice(secret);
    let proof = hmac_sha256(shared, &msg);
    zeroize(&mut msg);
    proof
}

/// Derives a 32-byte session AEAD key from the X25519 shared secret, optional PIN/pair-token,
/// and both nonces using HMAC-SHA256 extract + expand.
pub fn derive_session_key_v2(
    shared: &[u8; 32],
    secret: &[u8],
    client_nonce: &[u8],
    server_nonce: &[u8],
) -> [u8; 32] {
    let label = b"LocalCast-v2-Salt";
    let mut salt = Vec::with_capacity(label.len() + client_nonce.len() + server_nonce.len());
    salt.extend_from_slice(label);
    salt.extend_from_slice(client_nonce);
    salt.extend_from_slice(server_nonce);

    let mut ikm = Vec::with_capacity(shared.len() + secret.len());
    ikm.extend_from_slice(shared);
    ikm.extend_from_slice(secret);

    let mut prk = hmac_sha256(&salt, &ikm);
    zeroize(&mut ikm);
    let info = b"LocalCast-AEAD-Key-v2\x01";
    let key = hmac_sha256(&prk, info);
    zeroize(&mut prk);
    key
}

/// Legacy v1 KDF retained for compatibility with existing test vectors/test-receiver.
#[allow(dead_code)]
pub fn derive_session_key(secret: &str, client_nonce: &[u8], server_nonce: &[u8]) -> [u8; 32] {
    let mut salt = Vec::with_capacity(client_nonce.len() + server_nonce.len() + 17);
    salt.extend_from_slice(b"LocalCast-v1-Salt");
    salt.extend_from_slice(client_nonce);
    salt.extend_from_slice(server_nonce);

    let mut prk = hmac_sha256(&salt, secret.as_bytes());
    for _ in 0..4096 {
        prk = hmac_sha256(&prk, &salt);
    }

    let mut info = Vec::with_capacity(32);
    info.extend_from_slice(b"LocalCast-AEAD-Key-v1");
    info.push(0x01);
    let key = hmac_sha256(&prk, &info);
    zeroize(&mut prk);
    key
}

pub fn generate_random_nonce_hex() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    fill_random_bytes(&mut bytes)?;
    Ok(encode_hex(&bytes))
}

pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

pub fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = hex_val(bytes[i])?;
        let lo = hex_val(bytes[i + 1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// --- ChaCha20 (RFC 8439) ---

#[inline]
fn quarter_round(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] ^= s[a];
    s[d] = s[d].rotate_left(16);

    s[c] = s[c].wrapping_add(s[d]);
    s[b] ^= s[c];
    s[b] = s[b].rotate_left(12);

    s[a] = s[a].wrapping_add(s[b]);
    s[d] ^= s[a];
    s[d] = s[d].rotate_left(8);

    s[c] = s[c].wrapping_add(s[d]);
    s[b] ^= s[c];
    s[b] = s[b].rotate_left(7);
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[0] = 0x61707865;
    state[1] = 0x3320646e;
    state[2] = 0x79622d32;
    state[3] = 0x6b206574;
    for i in 0..8 {
        state[4 + i] =
            u32::from_le_bytes([key[i * 4], key[i * 4 + 1], key[i * 4 + 2], key[i * 4 + 3]]);
    }
    state[12] = counter;
    state[13] = u32::from_le_bytes([nonce[0], nonce[1], nonce[2], nonce[3]]);
    state[14] = u32::from_le_bytes([nonce[4], nonce[5], nonce[6], nonce[7]]);
    state[15] = u32::from_le_bytes([nonce[8], nonce[9], nonce[10], nonce[11]]);

    let mut working = state;
    for _ in 0..10 {
        quarter_round(&mut working, 0, 4, 8, 12);
        quarter_round(&mut working, 1, 5, 9, 13);
        quarter_round(&mut working, 2, 6, 10, 14);
        quarter_round(&mut working, 3, 7, 11, 15);
        quarter_round(&mut working, 0, 5, 10, 15);
        quarter_round(&mut working, 1, 6, 11, 12);
        quarter_round(&mut working, 2, 7, 8, 13);
        quarter_round(&mut working, 3, 4, 9, 14);
    }

    let mut out = [0u8; 64];
    for i in 0..16 {
        let word = working[i].wrapping_add(state[i]);
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], initial_counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    let mut counter = initial_counter;
    for chunk in data.chunks_mut(64) {
        let block = chacha20_block(key, counter, nonce);
        counter = counter.wrapping_add(1);
        for (dst, &ks) in chunk.iter_mut().zip(block.iter()) {
            *dst ^= ks;
        }
    }
}

// --- Poly1305 (RFC 8439, 5x26-bit limbs) ---

struct Poly1305 {
    r: [u32; 5],
    s: [u32; 4],
    h: [u32; 5],
    buf: [u8; 16],
    buf_len: usize,
}

impl Poly1305 {
    fn new(key: &[u8; 32]) -> Self {
        let t0 = u32::from_le_bytes([key[0], key[1], key[2], key[3]]);
        let t1 = u32::from_le_bytes([key[4], key[5], key[6], key[7]]);
        let t2 = u32::from_le_bytes([key[8], key[9], key[10], key[11]]);
        let t3 = u32::from_le_bytes([key[12], key[13], key[14], key[15]]);

        let r0 = t0 & 0x03ff_ffff;
        let r1 = ((t0 >> 26) | (t1 << 6)) & 0x03ff_ff03;
        let r2 = ((t1 >> 20) | (t2 << 12)) & 0x03ff_c0ff;
        let r3 = ((t2 >> 14) | (t3 << 18)) & 0x03f0_3fff;
        let r4 = (t3 >> 8) & 0x000f_ffff;

        let s = [
            u32::from_le_bytes([key[16], key[17], key[18], key[19]]),
            u32::from_le_bytes([key[20], key[21], key[22], key[23]]),
            u32::from_le_bytes([key[24], key[25], key[26], key[27]]),
            u32::from_le_bytes([key[28], key[29], key[30], key[31]]),
        ];

        Self {
            r: [r0, r1, r2, r3, r4],
            s,
            h: [0; 5],
            buf: [0; 16],
            buf_len: 0,
        }
    }

    fn process_block(&mut self, block: &[u8; 16], is_final: bool) {
        let hibit: u32 = if is_final { 0 } else { 1 << 24 };
        let t0 = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
        let t1 = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
        let t2 = u32::from_le_bytes([block[8], block[9], block[10], block[11]]);
        let t3 = u32::from_le_bytes([block[12], block[13], block[14], block[15]]);

        let h0 = self.h[0] + (t0 & 0x03ff_ffff);
        let h1 = self.h[1] + (((t0 >> 26) | (t1 << 6)) & 0x03ff_ffff);
        let h2 = self.h[2] + (((t1 >> 20) | (t2 << 12)) & 0x03ff_ffff);
        let h3 = self.h[3] + (((t2 >> 14) | (t3 << 18)) & 0x03ff_ffff);
        let h4 = self.h[4] + ((t3 >> 8) | hibit);

        let r0 = self.r[0] as u64;
        let r1 = self.r[1] as u64;
        let r2 = self.r[2] as u64;
        let r3 = self.r[3] as u64;
        let r4 = self.r[4] as u64;

        let s1 = r1 * 5;
        let s2 = r2 * 5;
        let s3 = r3 * 5;
        let s4 = r4 * 5;

        let h0 = h0 as u64;
        let h1 = h1 as u64;
        let h2 = h2 as u64;
        let h3 = h3 as u64;
        let h4 = h4 as u64;

        let mut d0 = h0 * r0 + h1 * s4 + h2 * s3 + h3 * s2 + h4 * s1;
        let mut d1 = h0 * r1 + h1 * r0 + h2 * s4 + h3 * s3 + h4 * s2;
        let mut d2 = h0 * r2 + h1 * r1 + h2 * r0 + h3 * s4 + h4 * s3;
        let mut d3 = h0 * r3 + h1 * r2 + h2 * r1 + h3 * r0 + h4 * s4;
        let mut d4 = h0 * r4 + h1 * r3 + h2 * r2 + h3 * r1 + h4 * r0;

        let mut c = d0 >> 26;
        d0 &= 0x03ff_ffff;
        d1 += c;
        c = d1 >> 26;
        d1 &= 0x03ff_ffff;
        d2 += c;
        c = d2 >> 26;
        d2 &= 0x03ff_ffff;
        d3 += c;
        c = d3 >> 26;
        d3 &= 0x03ff_ffff;
        d4 += c;
        c = d4 >> 26;
        d4 &= 0x03ff_ffff;
        d0 += c * 5;
        c = d0 >> 26;
        d0 &= 0x03ff_ffff;
        d1 += c;

        self.h = [d0 as u32, d1 as u32, d2 as u32, d3 as u32, d4 as u32];
    }

    fn update(&mut self, mut data: &[u8]) {
        if self.buf_len > 0 {
            let take = (16 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 16 {
                let b = self.buf;
                self.process_block(&b, false);
                self.buf_len = 0;
            }
        }
        while data.len() >= 16 {
            let mut b = [0u8; 16];
            b.copy_from_slice(&data[..16]);
            self.process_block(&b, false);
            data = &data[16..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn pad16(&mut self, len: usize) {
        let rem = len % 16;
        if rem != 0 {
            let zeros = [0u8; 16];
            self.update(&zeros[..16 - rem]);
        }
    }

    fn finalize(mut self) -> [u8; 16] {
        if self.buf_len > 0 {
            let mut block = [0u8; 16];
            block[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
            block[self.buf_len] = 1;
            self.process_block(&block, true);
        }

        let [mut h0, mut h1, mut h2, mut h3, mut h4] = self.h;
        let mut c = h1 >> 26;
        h1 &= 0x03ff_ffff;
        h2 += c;
        c = h2 >> 26;
        h2 &= 0x03ff_ffff;
        h3 += c;
        c = h3 >> 26;
        h3 &= 0x03ff_ffff;
        h4 += c;
        c = h4 >> 26;
        h4 &= 0x03ff_ffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x03ff_ffff;
        h1 += c;

        // Compute h + -p = h + 5 - 2^130
        let mut g0 = h0.wrapping_add(5);
        c = g0 >> 26;
        g0 &= 0x03ff_ffff;
        let mut g1 = h1.wrapping_add(c);
        c = g1 >> 26;
        g1 &= 0x03ff_ffff;
        let mut g2 = h2.wrapping_add(c);
        c = g2 >> 26;
        g2 &= 0x03ff_ffff;
        let mut g3 = h3.wrapping_add(c);
        c = g3 >> 26;
        g3 &= 0x03ff_ffff;
        let g4 = h4.wrapping_add(c).wrapping_sub(1 << 26);

        let mask = (g4 >> 31).wrapping_sub(1);
        g0 &= mask;
        g1 &= mask;
        g2 &= mask;
        g3 &= mask;
        let g4_masked = g4 & mask;
        let nmask = !mask;
        h0 = (h0 & nmask) | g0;
        h1 = (h1 & nmask) | g1;
        h2 = (h2 & nmask) | g2;
        h3 = (h3 & nmask) | g3;
        h4 = (h4 & nmask) | g4_masked;

        let f0 = ((h0) | (h1 << 26)) as u64 + self.s[0] as u64;
        let f1 = ((h1 >> 6) | (h2 << 20)) as u64 + self.s[1] as u64 + (f0 >> 32);
        let f2 = ((h2 >> 12) | (h3 << 14)) as u64 + self.s[2] as u64 + (f1 >> 32);
        let f3 = ((h3 >> 18) | (h4 << 8)) as u64 + self.s[3] as u64 + (f2 >> 32);

        let mut tag = [0u8; 16];
        tag[0..4].copy_from_slice(&(f0 as u32).to_le_bytes());
        tag[4..8].copy_from_slice(&(f1 as u32).to_le_bytes());
        tag[8..12].copy_from_slice(&(f2 as u32).to_le_bytes());
        tag[12..16].copy_from_slice(&(f3 as u32).to_le_bytes());
        tag
    }
}

fn poly1305_aead_tag(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let otk_block = chacha20_block(key, 0, nonce);
    let mut otk = [0u8; 32];
    otk.copy_from_slice(&otk_block[..32]);

    let mut mac = Poly1305::new(&otk);
    mac.update(aad);
    mac.pad16(aad.len());
    mac.update(ciphertext);
    mac.pad16(ciphertext.len());
    mac.update(&(aad.len() as u64).to_le_bytes());
    mac.update(&(ciphertext.len() as u64).to_le_bytes());
    mac.finalize()
}

/// Encrypts `plaintext` in place and returns the 16-byte Poly1305 authentication tag.
pub fn chacha20_poly1305_encrypt(
    key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(plaintext.len() + TAG_LEN);
    out.extend_from_slice(plaintext);
    chacha20_xor(key, 1, nonce, &mut out);
    let tag = poly1305_aead_tag(key, nonce, aad, &out);
    out.extend_from_slice(&tag);
    out
}

/// Authenticates and decrypts `ciphertext_with_tag` (ciphertext || 16-byte tag).
pub fn chacha20_poly1305_decrypt(
    key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    ciphertext_with_tag: &[u8],
) -> Option<Vec<u8>> {
    if ciphertext_with_tag.len() < TAG_LEN {
        return None;
    }
    let ct_len = ciphertext_with_tag.len() - TAG_LEN;
    let ct = &ciphertext_with_tag[..ct_len];
    let given_tag = &ciphertext_with_tag[ct_len..];
    let expected_tag = poly1305_aead_tag(key, nonce, aad, ct);

    let mut diff = 0u8;
    for (&a, &b) in given_tag.iter().zip(expected_tag.iter()) {
        diff |= a ^ b;
    }
    if diff != 0 {
        return None;
    }

    let mut pt = ct.to_vec();
    chacha20_xor(key, 1, nonce, &mut pt);
    Some(pt)
}

pub struct StreamCipher {
    key: [u8; KEY_LEN],
    tx_seq: u64,
    rx_seq: u64,
    tx_dir: u8,
    rx_dir: u8,
}

impl Drop for StreamCipher {
    fn drop(&mut self) {
        zeroize(&mut self.key);
    }
}

impl StreamCipher {
    /// Creates a cipher for the Linux Sender (PC -> TV dir=1, TV -> PC dir=2).
    pub fn for_sender(key: [u8; KEY_LEN]) -> Self {
        Self {
            key,
            tx_seq: 0,
            rx_seq: 0,
            tx_dir: 0x01,
            rx_dir: 0x02,
        }
    }

    /// Creates a cipher for the Receiver (TV -> PC dir=2, PC -> TV dir=1).
    pub fn for_receiver(key: [u8; KEY_LEN]) -> Self {
        Self {
            key,
            tx_seq: 0,
            rx_seq: 0,
            tx_dir: 0x02,
            rx_dir: 0x01,
        }
    }

    fn tcp_nonce(dir: u8, seq: u64) -> [u8; NONCE_LEN] {
        let mut n = [0u8; NONCE_LEN];
        n[0] = dir;
        n[4..12].copy_from_slice(&seq.to_be_bytes());
        n
    }

    pub fn encrypt_tcp_payload(&mut self, header_aad: &[u8; 13], plaintext: &[u8]) -> Vec<u8> {
        let nonce = Self::tcp_nonce(self.tx_dir, self.tx_seq);
        self.tx_seq = self.tx_seq.wrapping_add(1);
        chacha20_poly1305_encrypt(&self.key, &nonce, header_aad, plaintext)
    }

    pub fn decrypt_tcp_payload(
        &mut self,
        header_aad: &[u8; 13],
        ciphertext: &[u8],
    ) -> Option<Vec<u8>> {
        let nonce = Self::tcp_nonce(self.rx_dir, self.rx_seq);
        let pt = chacha20_poly1305_decrypt(&self.key, &nonce, header_aad, ciphertext)?;
        self.rx_seq = self.rx_seq.wrapping_add(1);
        Some(pt)
    }

    pub fn udp_nonce(flags: u8, frame_id: u32, frag_idx: u16, frag_count: u16) -> [u8; NONCE_LEN] {
        let mut n = [0u8; NONCE_LEN];
        n[0] = 0x03;
        n[1] = flags;
        n[4..8].copy_from_slice(&frame_id.to_be_bytes());
        n[8..10].copy_from_slice(&frag_idx.to_be_bytes());
        n[10..12].copy_from_slice(&frag_count.to_be_bytes());
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x25519_matches_rfc7748_vectors() {
        // RFC 7748 Section 6.1
        let alice_sk: [u8; 32] =
            decode_hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
                .unwrap()
                .try_into()
                .unwrap();
        let alice_pk = x25519(&alice_sk, &X25519_BASEPOINT).unwrap();
        assert_eq!(
            encode_hex(&alice_pk),
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
        );
        let bob_sk: [u8; 32] =
            decode_hex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
                .unwrap()
                .try_into()
                .unwrap();
        let bob_pk = x25519(&bob_sk, &X25519_BASEPOINT).unwrap();
        assert_eq!(
            encode_hex(&bob_pk),
            "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f"
        );
        let shared_a = x25519(&alice_sk, &bob_pk).unwrap();
        let shared_b = x25519(&bob_sk, &alice_pk).unwrap();
        assert_eq!(shared_a, shared_b);
        assert_eq!(
            encode_hex(&shared_a),
            "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742"
        );
        // Reject all-zero low-order point
        assert!(x25519(&alice_sk, &[0u8; 32]).is_none());
    }

    #[test]
    fn sha256_matches_nist_vector() {
        let digest = sha256(b"abc");
        assert_eq!(
            encode_hex(&digest),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn chacha20_poly1305_matches_rfc8439_section_2_8_2() {
        // Official RFC 8439 Section 2.8.2 AEAD test vector
        let key_bytes =
            decode_hex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f").unwrap();
        let mut key = [0u8; 32];
        key.copy_from_slice(&key_bytes);

        let nonce_bytes = decode_hex("070000004041424344454647").unwrap();
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&nonce_bytes);

        let aad = decode_hex("50515253c0c1c2c3c4c5c6c7").unwrap();
        let pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";

        let expected_ct = decode_hex(
            "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6\
             3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36\
             92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc\
             3ff4def08e4b7a9de576d26586cec64b6116",
        )
        .unwrap();
        let expected_tag = decode_hex("1ae10b594f09e26a7e902ecbd0600691").unwrap();

        let ct_tag = chacha20_poly1305_encrypt(&key, &nonce, &aad, pt);
        assert_eq!(&ct_tag[..expected_ct.len()], expected_ct.as_slice());
        assert_eq!(&ct_tag[expected_ct.len()..], expected_tag.as_slice());

        let decrypted = chacha20_poly1305_decrypt(&key, &nonce, &aad, &ct_tag).unwrap();
        assert_eq!(decrypted, pt);

        // Tampering with AAD or ciphertext must fail authentication
        let mut bad = ct_tag.clone();
        bad[0] ^= 0x01;
        assert!(chacha20_poly1305_decrypt(&key, &nonce, &aad, &bad).is_none());
        assert!(chacha20_poly1305_decrypt(&key, &nonce, b"wrong-aad", &ct_tag).is_none());
    }

    #[test]
    fn stream_cipher_sender_receiver_roundtrip() {
        let key = derive_session_key("1234", b"clientnonce12345", b"servernonce67890");
        let mut sender = StreamCipher::for_sender(key);
        let mut receiver = StreamCipher::for_receiver(key);

        let aad = [1u8; 13];
        let enc = sender.encrypt_tcp_payload(&aad, b"hello android tv");
        let dec = receiver.decrypt_tcp_payload(&aad, &enc).unwrap();
        assert_eq!(dec, b"hello android tv");

        let rev_aad = [2u8; 13];
        let rev_enc = receiver.encrypt_tcp_payload(&rev_aad, b"gamepad-state");
        let rev_dec = sender.decrypt_tcp_payload(&rev_aad, &rev_enc).unwrap();
        assert_eq!(rev_dec, b"gamepad-state");
    }
}
