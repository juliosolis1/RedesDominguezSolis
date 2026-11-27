//! Fragmentación de frames grandes en datagramas <= MTU y reensamblado en el receptor.

use crate::protocol::{encode, Header, PacketType, MAX_PAYLOAD};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Divide `data` en datagramas listos para enviar, todos con el mismo `seq` (id de frame).
pub fn fragment(
    ptype: PacketType,
    sender_id: u32,
    seq: u32,
    timestamp_ms: u32,
    data: &[u8],
) -> Vec<Vec<u8>> {
    let chunks: Vec<&[u8]> = if data.is_empty() {
        vec![&[]]
    } else {
        data.chunks(MAX_PAYLOAD).collect()
    };
    assert!(chunks.len() <= u16::MAX as usize, "frame demasiado grande para fragmentar");
    let count = chunks.len() as u16;
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let h = Header {
                ptype,
                sender_id,
                seq,
                frag_idx: i as u16,
                frag_count: count,
                timestamp_ms,
            };
            encode(&h, chunk)
        })
        .collect()
}

struct Partial {
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
    first_seen: Instant,
}

/// Frame completo entregado por el reensamblador.
#[derive(Debug)]
pub struct Assembled {
    pub sender_id: u32,
    pub seq: u32,
    pub timestamp_ms: u32,
    pub data: Vec<u8>,
}

/// Reensambla fragmentos de frames. Descarta frames incompletos que caducan
/// (`timeout`) o que quedan demasiado atrás de lo último recibido (`max_lag`).
pub struct Reassembler {
    partial: HashMap<(u32, u32), Partial>,
    /// Último frame entregado por emisor, para descartar fragmentos atrasados.
    last_done: HashMap<u32, u32>,
    timeout: Duration,
    max_lag: u32,
    /// Frames que se dieron por perdidos (incompletos al caducar).
    pub dropped_frames: u64,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new(Duration::from_millis(500), 3)
    }
}

impl Reassembler {
    pub fn new(timeout: Duration, max_lag: u32) -> Self {
        Self {
            partial: HashMap::new(),
            last_done: HashMap::new(),
            timeout,
            max_lag,
            dropped_frames: 0,
        }
    }

    /// Entrega un fragmento. Devuelve el frame si con este quedó completo.
    pub fn push(&mut self, h: &Header, payload: &[u8]) -> Option<Assembled> {
        if let Some(&done) = self.last_done.get(&h.sender_id) {
            // seq <= último entregado (con aritmética circular): duplicado o atrasado.
            if (h.seq.wrapping_sub(done) as i32) <= 0 {
                return None;
            }
        }

        if h.frag_count == 1 {
            self.finish(h.sender_id, h.seq);
            return Some(Assembled {
                sender_id: h.sender_id,
                seq: h.seq,
                timestamp_ms: h.timestamp_ms,
                data: payload.to_vec(),
            });
        }

        let key = (h.sender_id, h.seq);
        let entry = self.partial.entry(key).or_insert_with(|| Partial {
            parts: vec![None; h.frag_count as usize],
            received: 0,
            first_seen: Instant::now(),
        });
        let idx = h.frag_idx as usize;
        if entry.parts.len() != h.frag_count as usize || idx >= entry.parts.len() {
            return None; // cabecera inconsistente con fragmentos anteriores
        }
        if entry.parts[idx].is_none() {
            entry.parts[idx] = Some(payload.to_vec());
            entry.received += 1;
        }
        if entry.received < entry.parts.len() {
            self.expire(h.sender_id, h.seq);
            return None;
        }

        let entry = self.partial.remove(&key).unwrap();
        let mut data = Vec::with_capacity(entry.parts.len() * crate::protocol::MAX_PAYLOAD);
        for p in entry.parts.into_iter().flatten() {
            data.extend_from_slice(&p);
        }
        self.finish(h.sender_id, h.seq);
        Some(Assembled { sender_id: h.sender_id, seq: h.seq, timestamp_ms: h.timestamp_ms, data })
    }

    fn finish(&mut self, sender: u32, seq: u32) {
        self.last_done.insert(sender, seq);
        // Todo lo anterior a este frame ya no sirve.
        let before = self.partial.len();
        self.partial
            .retain(|&(s, q), _| s != sender || (q.wrapping_sub(seq) as i32) > 0);
        self.dropped_frames += (before - self.partial.len()) as u64;
    }

    fn expire(&mut self, sender: u32, newest: u32) {
        let now = Instant::now();
        let (timeout, max_lag) = (self.timeout, self.max_lag);
        let before = self.partial.len();
        self.partial.retain(|&(s, q), p| {
            let too_old = now.duration_since(p.first_seen) > timeout;
            let lagging = s == sender && (newest.wrapping_sub(q) as i32) > max_lag as i32;
            !(too_old || lagging)
        });
        self.dropped_frames += (before - self.partial.len()) as u64;
    }

    /// Olvida a un emisor (por ejemplo cuando sale de la llamada).
    pub fn forget(&mut self, sender: u32) {
        self.partial.retain(|&(s, _), _| s != sender);
        self.last_done.remove(&sender);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{decode, MAX_DATAGRAM};

    fn feed(r: &mut Reassembler, pkts: &[Vec<u8>]) -> Vec<Assembled> {
        pkts.iter()
            .filter_map(|p| {
                let (h, pl) = decode(p).unwrap();
                r.push(&h, pl)
            })
            .collect()
    }

    #[test]
    fn splits_and_rebuilds() {
        let data: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
        let pkts = fragment(PacketType::Video, 7, 1, 0, &data);
        assert_eq!(pkts.len(), 50_000usize.div_ceil(MAX_PAYLOAD));
        assert!(pkts.iter().all(|p| p.len() <= MAX_DATAGRAM));
        let mut r = Reassembler::default();
        let out = feed(&mut r, &pkts);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].data, data);
    }

    #[test]
    fn out_of_order_and_duplicates() {
        let data = vec![9u8; 5000];
        let mut pkts = fragment(PacketType::Video, 1, 10, 0, &data);
        pkts.reverse();
        let dup = pkts[0].clone();
        pkts.insert(1, dup);
        let mut r = Reassembler::default();
        let out = feed(&mut r, &pkts);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].data, data);
        // Reenviar el mismo frame no lo entrega dos veces.
        assert!(feed(&mut r, &fragment(PacketType::Video, 1, 10, 0, &data)).is_empty());
    }

    #[test]
    fn lost_fragment_drops_frame_and_next_one_arrives() {
        let mut r = Reassembler::default();
        let mut f1 = fragment(PacketType::Video, 1, 1, 0, &vec![1u8; 4000]);
        f1.remove(2); // se pierde un fragmento
        assert!(feed(&mut r, &f1).is_empty());
        let f2 = fragment(PacketType::Video, 1, 2, 0, &vec![2u8; 4000]);
        let out = feed(&mut r, &f2);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].seq, 2);
        assert_eq!(r.dropped_frames, 1);
    }

    #[test]
    fn senders_are_independent() {
        let mut r = Reassembler::default();
        let a = fragment(PacketType::Video, 1, 5, 0, &vec![1u8; 3000]);
        let b = fragment(PacketType::Video, 2, 5, 0, &vec![2u8; 3000]);
        let mut mixed = Vec::new();
        for (x, y) in a.iter().zip(b.iter()) {
            mixed.push(x.clone());
            mixed.push(y.clone());
        }
        assert_eq!(feed(&mut r, &mixed).len(), 2);
    }
}
