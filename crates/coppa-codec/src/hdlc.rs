//! Shared AX.25 HDLC framing.
//! COP-299 tracks consecutive flags to sense a packet before its body decodes.
use crc::{Crc, CRC_16_IBM_SDLC};
/// Convert a byte to 8 bits, LSB first (AX.25 standard).
pub(crate) fn byte_to_bits_lsb(byte: u8) -> [u8; 8] {
    let mut bits = [0u8; 8];
    for (i, b) in bits.iter_mut().enumerate() {
        *b = (byte >> i) & 1;
    }
    bits
}

/// Convert 8 bits (LSB first) back to a byte.
pub(crate) fn bits_to_byte_lsb(bits: &[u8]) -> u8 {
    debug_assert!(bits.len() >= 8);
    let mut byte = 0u8;
    for (i, &b) in bits.iter().enumerate().take(8) {
        byte |= b << i;
    }
    byte
}

/// Insert a zero bit after every run of five consecutive 1s (HDLC bit stuffing).
/// Operates on the frame body only; flag sequences are exempt.
pub(crate) fn bit_stuff(bits: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bits.len() + bits.len() / 5);
    let mut ones_run = 0u32;
    for &bit in bits {
        out.push(bit);
        if bit == 1 {
            ones_run += 1;
            if ones_run == 5 {
                out.push(0); // stuffed zero
                ones_run = 0;
            }
        } else {
            ones_run = 0;
        }
    }
    out
}

/// Remove stuffed zero bits.  Returns `None` if 6 or more consecutive 1s are
/// encountered (which would indicate a flag or an abort sequence, not data).
#[allow(dead_code)] // used in tests
pub(crate) fn bit_unstuff(bits: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(bits.len());
    let mut ones_run = 0u32;
    let mut i = 0;
    while i < bits.len() {
        let bit = bits[i];
        if bit == 1 {
            ones_run += 1;
            if ones_run == 6 {
                // Six consecutive 1s — invalid in data context.
                return None;
            }
            out.push(1);
        } else {
            if ones_run == 5 {
                // This is a stuffed zero — skip it (do not push).
                ones_run = 0;
                i += 1;
                continue;
            }
            ones_run = 0;
            out.push(0);
        }
        i += 1;
    }
    Some(out)
}

/// NRZI encode: bit 1 means *no change*, bit 0 means *transition*.
/// Initial state is `true` (mark frequency).
pub(crate) fn nrzi_encode(bits: &[u8]) -> Vec<bool> {
    let mut out = Vec::with_capacity(bits.len());
    let mut state = true;
    for &bit in bits {
        if bit == 0 {
            state = !state; // transition
        }
        // bit == 1: no change
        out.push(state);
    }
    out
}

/// NRZI decode: same consecutive value → 1, different → 0.
/// Previous symbol starts as `true` (mark).
#[allow(dead_code)] // used in tests
pub(crate) fn nrzi_decode(symbols: &[bool]) -> Vec<u8> {
    let mut out = Vec::with_capacity(symbols.len());
    let mut prev = true;
    for &sym in symbols {
        out.push(if sym == prev { 1 } else { 0 });
        prev = sym;
    }
    out
}

/// Append the AX.25 FCS, low byte first.
pub fn append_fcs(frame: &[u8]) -> Vec<u8> {
    let fcs = Crc::<u16>::new(&CRC_16_IBM_SDLC).checksum(frame);
    let mut out = Vec::with_capacity(frame.len() + 2);
    out.extend_from_slice(frame);
    out.extend_from_slice(&fcs.to_le_bytes());
    out
}

/// Four consecutive flags suppress random-bit false carrier readings.
const CARRIER_FLAGS: u32 = 4;
/// An abort may be followed by a 64-bit FX.25 correlation tag.
const CARRIER_ABORT_GRACE_BITS: u32 = 64;
/// Larger than the worst-case stuffed TNC frame, but bounds a lost closing flag.
const CARRIER_MAX_FRAME_BITS: u32 = 10_000;

#[derive(Debug, Clone)]
pub(crate) struct FlagCarrier {
    run: u32,
    since_flag: u32,
    on: bool,
    grace: u32,
}
impl Default for FlagCarrier {
    fn default() -> Self {
        Self {
            run: 0,
            since_flag: u32::MAX,
            on: false,
            grace: 0,
        }
    }
}
impl FlagCarrier {
    pub(crate) fn bit(&mut self) {
        self.grace = self.grace.saturating_sub(1);
        self.since_flag = self.since_flag.saturating_add(1);
        if self.since_flag > CARRIER_MAX_FRAME_BITS {
            self.on = false;
        }
    }
    pub(crate) fn flag(&mut self) {
        self.run = if self.since_flag == 8 {
            self.run.saturating_add(1)
        } else {
            1
        };
        self.since_flag = 0;
        if self.run >= CARRIER_FLAGS {
            self.on = true;
        }
    }
    pub(crate) fn abort(&mut self) {
        if self.on {
            self.grace = CARRIER_ABORT_GRACE_BITS;
        }
        self.on = false;
        self.run = 0;
    }
    pub(crate) fn detected(&self) -> bool {
        self.on || self.grace > 0
    }
}

#[derive(Debug, Default)]
pub(crate) struct HdlcDecoder {
    in_frame: bool,
    bit_buffer: Vec<u8>,
    ones_count: u32,
    frames: Vec<Vec<u8>>,
    carrier: FlagCarrier,
}
impl HdlcDecoder {
    /// HDLC bit-level state machine using ones-counting approach.
    ///
    /// Strategy: track consecutive 1-bits. Only push data bits when we know
    /// they are not part of a flag or stuffing. The key rules:
    ///   - 1-bits with ones_count < 5: push as data, increment count
    ///   - 0-bit after ones_count == 5: stuffed zero, discard (data 1s already pushed)
    ///   - 0-bit after ones_count == 6: flag! Remove last 5 pushed 1s from buffer
    ///   - ones_count reaches 7+: abort
    pub(crate) fn process_bit(&mut self, bit: u8) {
        self.carrier.bit();
        if bit == 1 {
            self.ones_count += 1;
            if self.ones_count >= 7 {
                self.carrier.abort();
                // Abort: 7+ consecutive 1s
                self.in_frame = false;
                self.bit_buffer.clear();
                return;
            }
            // Push the 1-bit as data. For the 6th consecutive 1, we also push
            // it tentatively; if it turns out to be part of a flag (next bit 0),
            // we'll remove 6 ones from the buffer.
            if self.in_frame {
                self.bit_buffer.push(1);
            }
        } else {
            // bit == 0
            if self.ones_count >= 7 {
                // Recovery from abort
                self.ones_count = 0;
                return;
            }

            if self.ones_count == 6 {
                self.carrier.flag();
                // Flag detected (01111110).
                // We pushed 7 bits into bit_buffer as data: the leading 0 of the
                // flag plus the 6 ones. Remove all 7.
                if self.in_frame {
                    let buf_len = self.bit_buffer.len();
                    let remove = 7.min(buf_len);
                    self.bit_buffer.truncate(buf_len - remove);
                    if !self.bit_buffer.is_empty() {
                        self.try_extract_frame();
                    }
                }
                self.in_frame = true;
                self.bit_buffer.clear();
                self.ones_count = 0;
                return;
            }

            if self.ones_count == 5 {
                // Stuffed zero — the 5 ones were real data (already pushed).
                // Discard this 0.
                self.ones_count = 0;
                return;
            }

            // Normal 0 bit
            self.ones_count = 0;
            if self.in_frame {
                self.bit_buffer.push(0);
            }
        }
    }

    pub(crate) fn carrier_detected(&self) -> bool {
        self.carrier.detected()
    }

    /// Attempt to extract a frame from the accumulated bit buffer.
    fn try_extract_frame(&mut self) {
        // Need at least 16 bits for 2-byte CRC
        if self.bit_buffer.len() < 16 {
            return;
        }

        // Must be a multiple of 8 bits
        let bit_len = self.bit_buffer.len();
        if bit_len % 8 != 0 {
            return;
        }

        let num_bytes = bit_len / 8;
        let mut bytes = Vec::with_capacity(num_bytes);
        for i in 0..num_bytes {
            bytes.push(bits_to_byte_lsb(&self.bit_buffer[i * 8..(i + 1) * 8]));
        }

        // CRC verification: last 2 bytes are FCS (low byte first)
        if bytes.len() < 3 {
            return; // Need at least 1 data byte + 2 CRC bytes
        }

        let data = &bytes[..bytes.len() - 2];
        let fcs_lo = bytes[bytes.len() - 2];
        let fcs_hi = bytes[bytes.len() - 1];
        let received_fcs = u16::from_le_bytes([fcs_lo, fcs_hi]);

        let crc_alg = Crc::<u16>::new(&CRC_16_IBM_SDLC);
        let computed_fcs = crc_alg.checksum(data);

        if computed_fcs == received_fcs {
            // Push the full frame including CRC (as the modulator expects)
            self.frames.push(bytes);
        }
    }

    /// Extract all completed frames, draining the internal buffer.
    pub(crate) fn take_frames(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn flag(d: &mut HdlcDecoder) {
        for bit in byte_to_bits_lsb(0x7e) {
            d.process_bit(bit);
        }
    }
    #[test]
    fn carrier_needs_four_flags_in_a_row() {
        let mut d = HdlcDecoder::default();
        for _ in 0..3 {
            flag(&mut d);
            assert!(!d.carrier_detected());
        }
        flag(&mut d);
        assert!(d.carrier_detected());
        let mut d = HdlcDecoder::default();
        for _ in 0..2 {
            flag(&mut d);
        }
        d.process_bit(0);
        for _ in 0..2 {
            flag(&mut d);
            assert!(!d.carrier_detected());
        }
        for _ in 0..2 {
            flag(&mut d);
        }
        assert!(d.carrier_detected());
    }
    #[test]
    fn carrier_holds_through_a_frame_body() {
        let mut d = HdlcDecoder::default();
        for _ in 0..4 {
            flag(&mut d);
        }
        let mut state = 0x9e37u32;
        let bytes: Vec<u8> = (0..200)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 8) as u8
            })
            .collect();
        let bits: Vec<u8> = bytes.into_iter().flat_map(byte_to_bits_lsb).collect();
        for bit in bit_stuff(&bits) {
            d.process_bit(bit);
            assert!(d.carrier_detected());
        }
        flag(&mut d);
        assert!(d.carrier_detected());
    }
    #[test]
    fn carrier_ends_64_bits_after_an_abort() {
        let mut d = HdlcDecoder::default();
        for _ in 0..4 {
            flag(&mut d);
        }
        for _ in 0..7 {
            d.process_bit(1);
        }
        for _ in 0..63 {
            assert!(d.carrier_detected());
            d.process_bit(0);
        }
        assert!(d.carrier_detected());
        d.process_bit(0);
        assert!(!d.carrier_detected());
    }
    #[test]
    fn carrier_ends_after_10_000_bits_without_a_flag() {
        let mut d = HdlcDecoder::default();
        for _ in 0..4 {
            flag(&mut d);
        }
        for _ in 0..10_000 {
            d.process_bit(0);
            assert!(d.carrier_detected());
        }
        d.process_bit(0);
        assert!(!d.carrier_detected());
    }
}
