//! Committed diagnostic for COP-274: data-frame airtime for 16,384 seeded
//! random bytes on `HF_STANDARD`, before and after the SPEC §15.5 sender
//! rule (send a payload raw when the compression envelope is not shorter).
//!
//! Method: the data is cut into session data frames exactly as coppad cuts
//! them (MAC PDU around a reliable `TransportPdu`, chunk lengths from
//! `tx_chunker`), at levels 2, 4 and 6, with up to 8 codewords per frame
//! (coppad's default with `multi_frame_ack`) and with 1 codeword per frame.
//! Each frame uses the fewest codewords that hold its encoded payload.
//! "Before" measures and sends the always-envelope bytes every release
//! before COP-274 emitted, through `encode_uncompressed_with_codewords`;
//! "after" uses the engine's own `encode_bytes_with_codewords`. Airtime is
//! synthesized samples / 48,000.
//!
//! It counts data frames only: no ACK frames, turnaround or PTT delays, and
//! no on-air or Winlink traffic. Run with
//! `cargo run --release -p coppa-daemon --example cop274_airtime`.

use coppa_daemon::tx_chunker::{next_chunk_len, next_growing_chunk_len};
use coppa_engine::profiles::HF_STANDARD;
use coppa_engine::CoppaCore;
use coppa_protocol::compression::{lz4_compress, HuffmanCodec};
use coppa_protocol::mac::{Callsign, MacPdu};
use coppa_protocol::modem::speed_levels::max_multi_payload_for_level;
use coppa_protocol::transport::TransportPdu;

/// Seeded xorshift bytes (seed `0x00c0_ffee_0274_0001`).
fn xorshift(seed: u64, n: usize) -> Vec<u8> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 24) as u8
        })
        .collect()
}

/// The pre-COP-274 sender output: always the envelope.
fn envelope(d: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFE];
    v.extend(lz4_compress(&HuffmanCodec::new().encode(d)));
    v
}

fn main() {
    let data = xorshift(0x00c0_ffee_0274_0001, 16_384);
    let dest = Callsign::new("N0BBB").unwrap();
    let src = Callsign::new("N0AAA").unwrap();
    let frame = |seq: u8, c: &[u8]| {
        MacPdu::new_data(
            dest.clone(),
            src.clone(),
            0,
            TransportPdu::new_reliable(0, seq, 0, c.to_vec()).to_bytes(),
        )
        .to_bytes()
    };
    let header_len = MacPdu::HEADER_SIZE + 7;
    for cap in [8u8, 1] {
        for level in [2u8, 4, 6] {
            let mut core = CoppaCore::from_profile(&HF_STANDARD);
            core.set_speed_level(level).unwrap();
            let budget = max_multi_payload_for_level(level, cap).unwrap();
            let mut out = Vec::new();
            for before in [true, false] {
                let len = |f: &[u8]| {
                    if before {
                        envelope(f).len()
                    } else {
                        core.encoded_payload_len_with_codewords(f, cap)
                    }
                };
                let (mut rest, mut seq) = (&data[..], 0u8);
                let (mut frames, mut wire, mut samples) = (0usize, 0usize, 0usize);
                while !rest.is_empty() {
                    let fits = |c: &[u8]| len(&frame(seq, c)) <= budget;
                    let take = if cap == 1 {
                        next_chunk_len(rest, header_len, budget, fits)
                    } else {
                        next_growing_chunk_len(rest, header_len, budget, 4096, fits)
                    };
                    let f = frame(seq, &rest[..take]);
                    let enc = len(&f);
                    let cw = if cap == 1 {
                        1
                    } else {
                        (1..=cap)
                            .find(|&c| max_multi_payload_for_level(level, c).unwrap() >= enc)
                            .unwrap_or(cap)
                    };
                    samples += if before {
                        core.encode_uncompressed_with_codewords(&envelope(&f), cw)
                            .unwrap()
                            .len()
                    } else {
                        core.encode_bytes_with_codewords(&f, cw).unwrap().len()
                    };
                    wire += enc;
                    frames += 1;
                    rest = &rest[take..];
                    seq = seq.wrapping_add(1);
                }
                out.push((frames, wire, samples as f64 / 48_000.0));
            }
            let (b, a) = (out[0], out[1]);
            println!(
                "cap {cap} level {level}: frames {}/{} wire {}/{} airtime {:.1}s/{:.1}s change {:+.1}%",
                b.0,
                a.0,
                b.1,
                a.1,
                b.2,
                a.2,
                (a.2 / b.2 - 1.0) * 100.0
            );
        }
    }
}
