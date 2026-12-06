//! Tuya "Razer Chroma" UDP protocol (port 40001) as pure functions: no sockets, no randomness.
//!
//! Frame layout (all integers big-endian):
//! `00006699` | AAD (22) | nonce (12) | dev crc (4) | ct len (4) | ciphertext | GCM tag (16) | `00009966`
//! AAD = `0000` seq32 type32 crc32 total_len32 frames32, where total_len = 66 + payload length.
//! Byte-for-byte compatible with `reference/razer.py` (see golden/vectors.json).
use crate::config::MAX_SEGMENTS;
use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce, Tag};
use hmac::{Hmac, Mac};
use sha2::Sha256;

pub const PORT: u16 = 40001;
pub const CTRL_UUID: &str = "420691337420b00b";

/// Fixed AES key for the type-5 handshake request.
pub const FIXED_KEY: [u8; 16] = [
    0x6f, 0x36, 0x04, 0x5d, 0x84, 0xb0, 0x42, 0xe0, 0x1e, 0x29, 0xb7, 0xc8, 0x19, 0xe3, 0x7c, 0xf7,
];
pub const TYPE_HANDSHAKE_REQUEST: u32 = 5;
pub const TYPE_HANDSHAKE_REPLY: u32 = 6;
pub const TYPE_COLOUR: u32 = 0x10;

const HDR: [u8; 4] = [0x00, 0x00, 0x66, 0x99];
const TAIL: [u8; 4] = [0x00, 0x00, 0x99, 0x66];
const AAD_LEN: usize = 22;
/// Fixed bytes around the ciphertext: header, AAD, nonce, dev crc, length, tag, tail.
const OVERHEAD: usize = 4 + AAD_LEN + 12 + 4 + 4 + 16 + 4;
/// Type-6 plaintext: rndB (16) | HMAC(negKey, rnd) (32) | HMAC(negKey, sessionKey) (32).
const REPLY_PLAINTEXT_LEN: usize = 16 + 32 + 32;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProtoError {
    #[error("segment count {0} out of range 1..={MAX_SEGMENTS}")]
    SegmentCount(usize),
    #[error("colour count {0} out of range 1..={MAX_SEGMENTS}")]
    ColourCount(usize),
    #[error("segment {segment} maps to colour index {index}, valid is 1..={colours}")]
    ColourIndex { segment: usize, index: u8, colours: usize },
    #[error("malformed frame: {0}")]
    Malformed(&'static str),
    #[error("unexpected message type {0}")]
    UnexpectedType(u32),
    #[error("device crc mismatch")]
    DevCrc,
    #[error("AES-GCM authentication failed (wrong local key?)")]
    Decrypt,
    #[error("handshake HMAC mismatch: {0}")]
    Hmac(&'static str),
}

/// CRC32 of `ident` zero-padded to 25 bytes, one 0x00, then `extra`.
fn crc_bytes(ident: &str, extra: &[u8]) -> [u8; 4] {
    let mut buf = ident.as_bytes().to_vec();
    if buf.len() < 25 {
        buf.resize(25, 0);
    }
    buf.push(0);
    buf.extend_from_slice(extra);
    crc32fast::hash(&buf).to_be_bytes()
}

pub fn ctrl_crc(uuid: &str) -> [u8; 4] {
    crc_bytes(uuid, &[])
}

pub fn dev_crc(dev_id: &str, ctrl_crc: [u8; 4]) -> [u8; 4] {
    crc_bytes(dev_id, &ctrl_crc)
}

/// Segment -> 1-based colour index. Constructor rejects len 0 or > MAX_SEGMENTS, and indices out of range.
/// The only way to build a colour payload, so more than MAX_SEGMENTS segments can never be encoded
/// (the real strip hangs until a power cycle at >= 32 segments and ignores 24).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentMap(Vec<u8>);

impl SegmentMap {
    pub fn new(map: Vec<u8>, n_colours: usize) -> Result<Self, ProtoError> {
        if map.is_empty() || map.len() > MAX_SEGMENTS {
            return Err(ProtoError::SegmentCount(map.len()));
        }
        if n_colours == 0 || n_colours > MAX_SEGMENTS {
            return Err(ProtoError::ColourCount(n_colours));
        }
        check_indices(&map, n_colours)?;
        Ok(Self(map))
    }

    /// Segment i shows colour i (1-based), for `n` segments and `n` colours.
    pub fn identity(n: usize) -> Result<Self, ProtoError> {
        if n == 0 || n > MAX_SEGMENTS {
            return Err(ProtoError::SegmentCount(n));
        }
        Self::new((1..=n as u8).collect(), n)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Never true: a SegmentMap always has at least one segment.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

fn check_indices(map: &[u8], colours: usize) -> Result<(), ProtoError> {
    for (segment, &index) in map.iter().enumerate() {
        if index == 0 || index as usize > colours {
            return Err(ProtoError::ColourIndex { segment, index, colours });
        }
    }
    Ok(())
}

/// RGB -> H(0..359) S(0..1000) V(0..1000), each u16 BE. Mirrors Python's `colorsys.rgb_to_hsv`
/// plus `round()` (ties to even), so it matches `razer.hsv_hex` exactly.
pub fn hsv_encode(rgb: [u8; 3]) -> [u8; 6] {
    let [r, g, b] = rgb.map(|c| c as f64 / 255.0);
    let maxc = r.max(g).max(b);
    let minc = r.min(g).min(b);
    let (h, s, v) = if minc == maxc {
        (0.0, 0.0, maxc)
    } else {
        let range = maxc - minc;
        let s = range / maxc;
        let rc = (maxc - r) / range;
        let gc = (maxc - g) / range;
        let bc = (maxc - b) / range;
        let h = if r == maxc {
            bc - gc
        } else if g == maxc {
            2.0 + rc - bc
        } else {
            4.0 + gc - rc
        };
        ((h / 6.0).rem_euclid(1.0), s, maxc)
    };
    let hue = ((h * 360.0).round_ties_even() as u32 % 360) as u16;
    let sat = (s * 1000.0).round_ties_even() as u16;
    let val = (v * 1000.0).round_ties_even() as u16;
    let mut out = [0u8; 6];
    out[0..2].copy_from_slice(&hue.to_be_bytes());
    out[2..4].copy_from_slice(&sat.to_be_bytes());
    out[4..6].copy_from_slice(&val.to_be_bytes());
    out
}

/// Type-0x10 payload: `00` N, N x HSV(6), segCount16, segCount x 1-based colour index.
pub fn colour_payload(colours: &[[u8; 3]], map: &SegmentMap) -> Result<Vec<u8>, ProtoError> {
    if colours.is_empty() || colours.len() > MAX_SEGMENTS {
        return Err(ProtoError::ColourCount(colours.len()));
    }
    check_indices(&map.0, colours.len())?;
    let mut p = Vec::with_capacity(2 + 6 * colours.len() + 2 + map.len());
    p.push(0);
    p.push(colours.len() as u8);
    for &c in colours {
        p.extend_from_slice(&hsv_encode(c));
    }
    p.extend_from_slice(&(map.len() as u16).to_be_bytes());
    p.extend_from_slice(&map.0);
    Ok(p)
}

fn aad(msg_type: u32, seq: u32, aad_crc: [u8; 4], payload_len: usize) -> [u8; AAD_LEN] {
    let mut a = [0u8; AAD_LEN];
    a[2..6].copy_from_slice(&seq.to_be_bytes());
    a[6..10].copy_from_slice(&msg_type.to_be_bytes());
    a[10..14].copy_from_slice(&aad_crc);
    a[14..18].copy_from_slice(&((OVERHEAD + payload_len) as u32).to_be_bytes());
    a[18..22].copy_from_slice(&1u32.to_be_bytes());
    a
}

/// AES-128-GCM encrypt in place, returning the tag.
fn gcm_encrypt(key: &[u8; 16], nonce: &[u8; 12], aad: &[u8], buf: &mut [u8]) -> [u8; 16] {
    Aes128Gcm::new(key.into())
        .encrypt_in_place_detached(Nonce::from_slice(nonce), aad, buf)
        .expect("AES-GCM encrypt cannot fail for small buffers")
        .into()
}

/// GCM ciphertext without tag (= AES-CTR keystream starting at counter 2), 16-byte input.
fn gcm_ct16(data: &[u8; 16], nonce: &[u8; 12], key: &[u8; 16]) -> [u8; 16] {
    let mut buf = *data;
    gcm_encrypt(key, nonce, &[], &mut buf);
    buf
}

pub fn build_frame(
    msg_type: u32,
    payload: &[u8],
    key: &[u8; 16],
    seq: u32,
    nonce: &[u8; 12],
    aad_crc: [u8; 4],
    dev_crc: [u8; 4],
) -> Vec<u8> {
    let a = aad(msg_type, seq, aad_crc, payload.len());
    let mut ct = payload.to_vec();
    let tag = gcm_encrypt(key, nonce, &a, &mut ct);
    let mut f = Vec::with_capacity(OVERHEAD + payload.len());
    f.extend_from_slice(&HDR);
    f.extend_from_slice(&a);
    f.extend_from_slice(nonce);
    f.extend_from_slice(&dev_crc);
    f.extend_from_slice(&(ct.len() as u32).to_be_bytes());
    f.extend_from_slice(&ct);
    f.extend_from_slice(&tag);
    f.extend_from_slice(&TAIL);
    f
}

/// Quick header check: magic header/tail and minimum length. Returns (type, crc field at bytes 14..18).
pub fn parse_header(pkt: &[u8]) -> Option<(u32, [u8; 4])> {
    if pkt.len() < OVERHEAD || pkt[..4] != HDR || pkt[pkt.len() - 4..] != TAIL {
        return None;
    }
    let msg_type = u32::from_be_bytes(pkt[10..14].try_into().ok()?);
    let crc = pkt[14..18].try_into().ok()?;
    Some((msg_type, crc))
}

/// One side of the Razer handshake. `token` and `rnd` come from the caller (random in production,
/// fixed in tests), so everything here is deterministic.
pub struct Handshake {
    token: [u8; 16],
    rnd: [u8; 16],
    neg_key: [u8; 16],
}

impl Handshake {
    pub fn new(local_key: &[u8; 16], token: [u8; 16], rnd: [u8; 16]) -> Self {
        let nonce: [u8; 12] = token[..12].try_into().unwrap();
        let neg_key = gcm_ct16(&token, &nonce, local_key);
        Self { token, rnd, neg_key }
    }

    /// Type-5 request: plaintext `00000000` | token | rnd, encrypted with the fixed key.
    pub fn request(&self, seq: u32, nonce: &[u8; 12], ctrl_crc: [u8; 4], dev_crc: [u8; 4]) -> Vec<u8> {
        let mut pt = [0u8; 36];
        pt[4..20].copy_from_slice(&self.token);
        pt[20..36].copy_from_slice(&self.rnd);
        build_frame(TYPE_HANDSHAKE_REQUEST, &pt, &FIXED_KEY, seq, nonce, ctrl_crc, dev_crc)
    }

    /// Parse + verify a type-6 reply (header/tail, type, dev crc, GCM, both HMACs) -> session key.
    ///
    /// The dev crc checked is the one in the authenticated AAD (bytes 14..18), which is what the
    /// real strip was seen to send; the unauthenticated copy at bytes 38..42 is not relied upon.
    pub fn finish(&self, reply: &[u8], dev_crc: [u8; 4]) -> Result<[u8; 16], ProtoError> {
        let (msg_type, crc) = parse_header(reply).ok_or(ProtoError::Malformed("header/tail/length"))?;
        if msg_type != TYPE_HANDSHAKE_REPLY {
            return Err(ProtoError::UnexpectedType(msg_type));
        }
        if crc != dev_crc {
            return Err(ProtoError::DevCrc);
        }
        let a = &reply[4..4 + AAD_LEN];
        if a[..2] != [0, 0] {
            return Err(ProtoError::Malformed("AAD prefix"));
        }
        if u32::from_be_bytes(a[14..18].try_into().unwrap()) as usize != reply.len() {
            return Err(ProtoError::Malformed("AAD length field"));
        }
        if u32::from_be_bytes(a[18..22].try_into().unwrap()) != 1 {
            return Err(ProtoError::Malformed("frame count"));
        }
        let n = u32::from_be_bytes(reply[42..46].try_into().unwrap()) as usize;
        if n != REPLY_PLAINTEXT_LEN || reply.len() != OVERHEAD + n {
            return Err(ProtoError::Malformed("ciphertext length"));
        }
        let nonce = &reply[26..38];
        let mut pt = reply[46..46 + n].to_vec();
        let tag = Tag::from_slice(&reply[46 + n..46 + n + 16]);
        Aes128Gcm::new((&self.neg_key).into())
            .decrypt_in_place_detached(Nonce::from_slice(nonce), a, &mut pt, tag)
            .map_err(|_| ProtoError::Decrypt)?;

        let rnd_b = &pt[..16];
        self.hmac(&self.rnd)
            .verify_slice(&pt[16..48])
            .map_err(|_| ProtoError::Hmac("rnd"))?;
        let mut token2 = [0u8; 16];
        for i in 0..16 {
            token2[i] = self.rnd[i] ^ rnd_b[i];
        }
        let session_key = gcm_ct16(&token2, &self.rnd[..12].try_into().unwrap(), &self.neg_key);
        self.hmac(&session_key)
            .verify_slice(&pt[48..80])
            .map_err(|_| ProtoError::Hmac("session key"))?;
        Ok(session_key)
    }

    fn hmac(&self, data: &[u8]) -> Hmac<Sha256> {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&self.neg_key).expect("HMAC takes any key length");
        m.update(data);
        m
    }
}
