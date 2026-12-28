//! Bounded stop-and-wait fragments for one reliable transport PDU on the
//! robust floor (COP-222, `docs/SPEC.md` "Negotiated low-rate floor session
//! policy").
//!
//! When a session that negotiated CONNECT bit 7 (`floor_fragments`) falls
//! back to the floor with a reliable segment too large for one 40-byte floor
//! frame in flight, the sender carries that segment's transport PDU as
//! `FloorFragment` frames under its original sequence. Each fragment payload is
//! an eight-byte header (sequence, fragment index, big-endian u16 transport
//! length, big-endian u32 CRC-32/ISO-HDLC of the whole transport PDU) followed
//! by up to [`CHUNK`] transport bytes. The receiver answers each accepted
//! fragment with a `FloorFragmentAck` carrying the header with the next index
//! it wants, and answers the last one with the ordinary transport ACK once the
//! reassembled PDU passes its CRC.
//!
//! Both adapters share this codec: coppad's session event loop and the
//! library `Link` in `coppa-engine` (COP-293).

use crate::transport::{TransportPdu, TransportType};
use crc::{Crc, CRC_32_ISO_HDLC};

/// Bytes in a fragment header: sequence, index, u16 BE length, u32 BE CRC.
pub const HEADER: usize = 8;
/// Transport bytes carried by every fragment except possibly the last.
pub const CHUNK: usize = 18;
/// Smallest transport PDU sent as fragments; a shorter one fits one floor
/// frame as plain Data.
pub const MIN_TRANSPORT: usize = 27;
/// Largest transport PDU sent as fragments (228 fragments).
pub const MAX_TRANSPORT: usize = 4103;
const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);

/// The identity of one fragmented transport PDU: its reliable sequence, its
/// length and its CRC-32/ISO-HDLC. Every fragment and progress reply repeats it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    /// Reliable transport sequence of the segment.
    pub seq: u8,
    /// Length of the whole transport PDU in bytes.
    pub len: u16,
    /// CRC-32/ISO-HDLC of the whole transport PDU.
    pub crc: u32,
}

impl Identity {
    /// Identify `data`, a whole transport PDU, sent under sequence `seq`.
    /// Returns `None` outside [`MIN_TRANSPORT`]`..=`[`MAX_TRANSPORT`] bytes.
    pub fn new(data: &[u8], seq: u8) -> Option<Self> {
        if !(MIN_TRANSPORT..=MAX_TRANSPORT).contains(&data.len()) {
            return None;
        }
        Some(Self {
            seq,
            len: data.len() as u16,
            crc: CRC.checksum(data),
        })
    }

    /// Split a fragment or progress-reply payload into its identity, its
    /// fragment index and its data bytes. Returns `None` for a payload shorter
    /// than [`HEADER`] or a length outside the fragmentable range.
    pub fn parse(bytes: &[u8]) -> Option<(Self, u8, &[u8])> {
        if bytes.len() < HEADER {
            return None;
        }
        let id = Self {
            seq: bytes[0],
            len: u16::from_be_bytes([bytes[2], bytes[3]]),
            crc: u32::from_be_bytes(bytes[4..8].try_into().ok()?),
        };
        if !(MIN_TRANSPORT..=MAX_TRANSPORT).contains(&(id.len as usize)) {
            return None;
        }
        Some((id, bytes[1], &bytes[HEADER..]))
    }

    /// The eight-byte header naming fragment `index` of this PDU. A progress
    /// reply is this header alone, naming the next index the receiver wants.
    pub fn header(self, index: u8) -> Vec<u8> {
        let mut out = vec![self.seq, index];
        out.extend_from_slice(&self.len.to_be_bytes());
        out.extend_from_slice(&self.crc.to_be_bytes());
        out
    }

    /// Number of fragments the PDU takes.
    pub fn count(self) -> usize {
        (self.len as usize).div_ceil(CHUNK)
    }

    /// Data bytes fragment `index` carries, or `None` past the last fragment.
    pub fn expected(self, index: u8) -> Option<usize> {
        let start = index as usize * CHUNK;
        (start < self.len as usize).then(|| (self.len as usize - start).min(CHUNK))
    }
}

/// The sender's state for one fragment exchange.
#[derive(Debug)]
pub struct Tx {
    /// Identity of the PDU being sent.
    pub id: Identity,
    /// The whole transport PDU.
    pub data: Vec<u8>,
    /// Index of the fragment being sent.
    pub index: u8,
    /// When the current fragment's reply window ends.
    pub deadline: std::time::Instant,
    /// Whether the current fragment has been keyed and awaits its reply.
    pub keyed: bool,
    /// Consecutive unanswered windows for the current fragment.
    pub failed_exchanges: u8,
}

impl Tx {
    /// The `FloorFragment` payload for the current index: header plus data.
    pub fn frame_payload(&self) -> Vec<u8> {
        let start = self.index as usize * CHUNK;
        let mut out = self.id.header(self.index);
        out.extend_from_slice(&self.data[start..start + self.id.expected(self.index).unwrap()]);
        out
    }
}

/// The receiver's reassembly state: at most one PDU, built in index order.
#[derive(Debug, Default)]
pub struct Rx {
    id: Option<Identity>,
    prefix: Vec<u8>,
}

/// What the receiver does with one fragment.
#[derive(Debug)]
pub enum Receive {
    /// Drop the fragment silently.
    Ignore,
    /// Reply with a progress header naming this next index (0 restarts).
    Progress(u8),
    /// The PDU is whole and passed its CRC: deliver it and send the ACK.
    Complete(TransportPdu),
}

impl Rx {
    /// Forget any partial PDU.
    pub fn reset(&mut self) {
        self.id = None;
        self.prefix.clear();
    }

    /// Accept fragment `index` of `id` carrying `bytes`, when the receiver
    /// expects reliable sequence `expected_seq` next.
    pub fn push(&mut self, id: Identity, index: u8, bytes: &[u8], expected_seq: u8) -> Receive {
        if id.seq != expected_seq || id.expected(index) != Some(bytes.len()) {
            return Receive::Ignore;
        }
        if self.id != Some(id) {
            if self.id.is_some() {
                return Receive::Ignore;
            }
            if index != 0 {
                return Receive::Progress(0);
            }
            self.reset();
            self.id = Some(id);
        }
        let next = self.prefix.len() / CHUNK;
        if index as usize > next {
            return Receive::Progress(0);
        }
        if (index as usize) < next {
            let start = index as usize * CHUNK;
            return if self.prefix[start..start + bytes.len()] == *bytes {
                Receive::Progress(index.saturating_add(1))
            } else {
                Receive::Ignore
            };
        }
        self.prefix.extend_from_slice(bytes);
        if self.prefix.len() < id.len as usize {
            return Receive::Progress(index + 1);
        }
        let result = if CRC.checksum(&self.prefix) == id.crc {
            TransportPdu::from_bytes(&self.prefix)
                .ok()
                .filter(|p| p.transport_type == TransportType::Reliable && p.seq_num == id.seq)
        } else {
            None
        };
        self.reset();
        result.map_or(Receive::Progress(0), Receive::Complete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cop222_fragment_bounds_and_integrity() {
        assert!(Identity::new(&[0; 26], 0).is_none());
        assert!(Identity::new(&vec![0; 4104], 0).is_none());
        assert!(Identity::new(&[0; 27], 0).is_some());
        assert!(Identity::new(&[0; 4103], 0).is_some());
        let maximum = TransportPdu::new_reliable(0, 4, 0, vec![11; 4096]).to_bytes();
        let maximum_id = Identity::new(&maximum, 4).unwrap();
        assert_eq!(maximum_id.count(), 228);
        let mut max_rx = Rx::default();
        for (index, chunk) in maximum.chunks(CHUNK).enumerate() {
            let result = max_rx.push(maximum_id, index as u8, chunk, 4);
            if index == 227 {
                assert!(matches!(result, Receive::Complete(_)));
            }
        }
        let data = TransportPdu::new_reliable(0, 6, 0, vec![9; 252]).to_bytes();
        let id = Identity::new(&data, 6).unwrap();
        let mut rx = Rx::default();
        for (i, chunk) in data.chunks(CHUNK).enumerate() {
            let outcome = rx.push(id, i as u8, chunk, 6);
            if i + 1 == id.count() {
                assert!(matches!(outcome, Receive::Complete(_)));
            } else {
                assert!(matches!(outcome, Receive::Progress(_)));
            }
        }
        let mut rx = Rx::default();
        assert!(matches!(
            rx.push(id, 1, &data[CHUNK..2 * CHUNK], 6),
            Receive::Progress(0)
        ));
        assert!(matches!(
            rx.push(id, 0, &data[..CHUNK - 1], 6),
            Receive::Ignore
        ));
        assert!(matches!(rx.push(id, 0, &data[..CHUNK], 7), Receive::Ignore));
        assert!(matches!(
            rx.push(id, 0, &data[..CHUNK], 6),
            Receive::Progress(1)
        ));
        assert!(matches!(
            rx.push(id, 0, &data[..CHUNK], 6),
            Receive::Progress(1)
        ));
        let mut corrupt = data[CHUNK..2 * CHUNK].to_vec();
        corrupt[0] ^= 1;
        assert!(matches!(rx.push(id, 1, &corrupt, 6), Receive::Progress(2)));
        for (i, chunk) in data.chunks(CHUNK).enumerate().skip(2) {
            let result = rx.push(id, i as u8, chunk, 6);
            if i + 1 == id.count() {
                assert!(matches!(result, Receive::Progress(0)));
            }
        }
        let wrap = TransportPdu::new_reliable(1, 255, 0, vec![7; 20]).to_bytes();
        let wrap_id = Identity::new(&wrap, 255).unwrap();
        let mut rx = Rx::default();
        assert!(matches!(
            rx.push(wrap_id, 0, &wrap[..CHUNK], 255),
            Receive::Progress(1)
        ));
        match rx.push(wrap_id, 1, &wrap[CHUNK..], 255) {
            Receive::Complete(segment) => {
                assert_eq!(segment.seq_num, 255);
                assert_eq!(segment.session_id, 1);
            }
            _ => panic!("stream 1 across the wrapped sequence must reassemble"),
        }
    }
}
