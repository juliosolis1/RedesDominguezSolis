//! Formato de los datagramas RedesCall.
//!
//! Cabecera fija de 20 bytes en orden de red (big-endian):
//!
//! | off | tam | campo        |
//! |-----|-----|--------------|
//! | 0   | 2   | magic 0x5243 ("RC") |
//! | 2   | 1   | versión      |
//! | 3   | 1   | tipo         |
//! | 4   | 4   | sender_id    |
//! | 8   | 4   | seq / id de frame |
//! | 12  | 2   | frag_idx     |
//! | 14  | 2   | frag_count   |
//! | 16  | 4   | timestamp ms |

use std::fmt;

pub const MAGIC: u16 = 0x5243;
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 20;
/// Carga útil máxima por datagrama. 1200 + 20 + 8 (UDP) + 20 (IP) = 1248 < 1500 (MTU Ethernet).
pub const MAX_PAYLOAD: usize = 1200;
pub const MAX_DATAGRAM: usize = HEADER_LEN + MAX_PAYLOAD;
pub const DEFAULT_PORT: u16 = 5005;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketType {
    Video = 1,
    Audio = 2,
    Join = 10,
    JoinAck = 11,
    Leave = 12,
    Heartbeat = 13,
}

impl PacketType {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => Self::Video,
            2 => Self::Audio,
            10 => Self::Join,
            11 => Self::JoinAck,
            12 => Self::Leave,
            13 => Self::Heartbeat,
            _ => return None,
        })
    }

    pub fn is_media(self) -> bool {
        matches!(self, Self::Video | Self::Audio)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub ptype: PacketType,
    pub sender_id: u32,
    pub seq: u32,
    pub frag_idx: u16,
    pub frag_count: u16,
    pub timestamp_ms: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    TooShort,
    BadMagic,
    BadVersion(u8),
    UnknownType(u8),
    BadFragment,
    PayloadTooLarge,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => write!(f, "datagrama más corto que la cabecera"),
            Self::BadMagic => write!(f, "magic incorrecto (no es RedesCall)"),
            Self::BadVersion(v) => write!(f, "versión de protocolo {v} no soportada"),
            Self::UnknownType(t) => write!(f, "tipo de paquete desconocido {t}"),
            Self::BadFragment => write!(f, "índice de fragmento fuera de rango"),
            Self::PayloadTooLarge => write!(f, "carga útil mayor que {MAX_PAYLOAD} bytes"),
        }
    }
}

impl std::error::Error for ParseError {}

impl Header {
    pub fn new(ptype: PacketType, sender_id: u32, seq: u32, timestamp_ms: u32) -> Self {
        Self { ptype, sender_id, seq, frag_idx: 0, frag_count: 1, timestamp_ms }
    }

    pub fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&MAGIC.to_be_bytes());
        out.push(VERSION);
        out.push(self.ptype as u8);
        out.extend_from_slice(&self.sender_id.to_be_bytes());
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.frag_idx.to_be_bytes());
        out.extend_from_slice(&self.frag_count.to_be_bytes());
        out.extend_from_slice(&self.timestamp_ms.to_be_bytes());
    }
}

/// Construye un datagrama completo (cabecera + payload).
pub fn encode(header: &Header, payload: &[u8]) -> Vec<u8> {
    debug_assert!(payload.len() <= MAX_PAYLOAD);
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    header.write_to(&mut out);
    out.extend_from_slice(payload);
    out
}

/// Interpreta un datagrama recibido. Devuelve la cabecera y una vista del payload.
pub fn decode(buf: &[u8]) -> Result<(Header, &[u8]), ParseError> {
    if buf.len() < HEADER_LEN {
        return Err(ParseError::TooShort);
    }
    let be16 = |o: usize| u16::from_be_bytes([buf[o], buf[o + 1]]);
    let be32 = |o: usize| u32::from_be_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);

    if be16(0) != MAGIC {
        return Err(ParseError::BadMagic);
    }
    if buf[2] != VERSION {
        return Err(ParseError::BadVersion(buf[2]));
    }
    let ptype = PacketType::from_u8(buf[3]).ok_or(ParseError::UnknownType(buf[3]))?;
    let header = Header {
        ptype,
        sender_id: be32(4),
        seq: be32(8),
        frag_idx: be16(12),
        frag_count: be16(14),
        timestamp_ms: be32(16),
    };
    if header.frag_count == 0 || header.frag_idx >= header.frag_count {
        return Err(ParseError::BadFragment);
    }
    let payload = &buf[HEADER_LEN..];
    if payload.len() > MAX_PAYLOAD {
        return Err(ParseError::PayloadTooLarge);
    }
    Ok((header, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let h = Header {
            ptype: PacketType::Video,
            sender_id: 0xDEADBEEF,
            seq: 42,
            frag_idx: 3,
            frag_count: 7,
            timestamp_ms: 123_456,
        };
        let pkt = encode(&h, b"hola");
        assert_eq!(pkt.len(), HEADER_LEN + 4);
        assert_eq!(&pkt[0..2], &[0x52, 0x43]);
        let (h2, p) = decode(&pkt).unwrap();
        assert_eq!(h, h2);
        assert_eq!(p, b"hola");
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(decode(&[0u8; 5]).unwrap_err(), ParseError::TooShort);
        assert_eq!(decode(&[0u8; 20]).unwrap_err(), ParseError::BadMagic);
        let mut pkt = encode(&Header::new(PacketType::Audio, 1, 1, 1), &[]);
        pkt[3] = 99;
        assert_eq!(decode(&pkt).unwrap_err(), ParseError::UnknownType(99));
        let mut pkt = encode(&Header::new(PacketType::Audio, 1, 1, 1), &[]);
        pkt[12..14].copy_from_slice(&5u16.to_be_bytes()); // idx 5 de 1
        assert_eq!(decode(&pkt).unwrap_err(), ParseError::BadFragment);
    }
}
