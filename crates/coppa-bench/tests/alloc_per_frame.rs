//! COP-290: per-frame allocation guard.
//!
//! Installs a counting global allocator and counts allocation events on the
//! calling thread: `alloc`, `alloc_zeroed` and `realloc` each count one. That
//! rule reproduces the ticket's baseline (367 encode and 3138 decode events
//! measured on aarch64; 361 and 3204 here on x86-64 with debug assertions on).
//! Counting per thread keeps the harness's other test threads out.
//!
//! `coppa-bench` keeps its own `[lints]` table with `unsafe_code = "deny"`
//! (not the workspace's `forbid`) so that this one file can opt in below.
#![allow(unsafe_code)]

use coppa_audio::resampler::{ResamplingSink, ResamplingSource};
use coppa_audio::{AudioSink, AudioSource, PlaybackProgress};
use coppa_bench::efficiency::workloads::{afsk_frames, afsk_fx25_stream, afsk_stream, BLOCK, RATE};
use coppa_codec::afsk::{self, append_fcs};
use coppa_codec::ofdm::frame::{CoppaFrameType, CoppaHeader};
use coppa_codec::ofdm::CoppaProfile;
use coppa_protocol::modem::speed_levels::max_payload_for_level;
use coppa_protocol::modem::transceiver::CoppaTransceiver;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::f64::consts::TAU;
use std::time::Duration;

struct Counting;

thread_local! {
    static EVENTS: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    let _ = EVENTS.try_with(|n| n.set(n.get() + 1));
}

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged and only bumps a thread-local counter, so `Counting` upholds
// exactly the guarantees `System` does.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: forwarded unchanged; the caller upholds `alloc`'s contract.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn events<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let before = EVENTS.with(Cell::get);
    let out = f();
    (out, EVENTS.with(Cell::get) - before)
}

const ENCODE_BUDGET: u64 = 40;
const DECODE_BUDGET: u64 = 300;

/// COP-348: ten times plain AX.25's 116 events for the same 8 frames, rounded.
const FX25_RECEIVE_BUDGET: u64 = 1200;

/// One warm level 4 frame on `hf_standard`: (encode events, decode events).
fn level4_frame() -> (u64, u64) {
    let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
    let len = max_payload_for_level(4).expect("level 4 exists");
    let header = CoppaHeader {
        version: 1,
        phy_mode: 0,
        frame_type: CoppaFrameType::Data,
        bandwidth: tx.profile().bandwidth_id,
        fec_type: 0,
        speed_level: 4,
        seq_num: 0,
        payload_len: len as u16,
        codewords: 1,
    };
    let payload: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
    // Warm call first: scratch held across calls is sized here.
    tx.transmit(&header, &payload).expect("warm transmit");
    let (clean, encode) = events(|| tx.transmit(&header, &payload).expect("transmit"));
    // The exact transmitted length: trailing audio adds one more payload symbol.
    let rx = coppa_channel::awgn_ref_seeded(
        &clean,
        12.0,
        coppa_channel::mean_power(&clean),
        48_000.0,
        99,
    );
    // `receive` also succeeds when a turbo retry rescues a failed first LDPC
    // pass, so a zero `turbo_attempts()` is what proves each pass was first.
    let (_, warm, _) = tx
        .receive(&rx)
        .expect("warm receive decodes on the first pass");
    assert_eq!(
        tx.turbo_attempts(),
        0,
        "warm receive needed a turbo retry, not the first LDPC pass"
    );
    assert_eq!(warm[..len], payload[..]);
    tx.harq_evict(0);
    let (result, decode) = events(|| tx.receive(&rx));
    let (_, got, _) = result.expect("receive decodes on the first pass");
    assert_eq!(
        tx.turbo_attempts(),
        0,
        "measured receive needed a turbo retry, not the first LDPC pass"
    );
    assert_eq!(got[..len], payload[..]);
    tx.harq_evict(0);
    (encode, decode)
}

#[test]
fn level4_encode_makes_fewer_than_40_allocations() {
    let (encode, _) = level4_frame();
    println!("level 4 encode: {encode} allocation events, budget < {ENCODE_BUDGET}");
    assert!(
        encode < ENCODE_BUDGET,
        "level 4 encode made {encode} allocation events; budget < {ENCODE_BUDGET}"
    );
}

#[test]
fn level4_decode_makes_fewer_than_300_allocations() {
    let (_, decode) = level4_frame();
    println!("level 4 decode: {decode} allocation events, budget < {DECODE_BUDGET}");
    assert!(
        decode < DECODE_BUDGET,
        "level 4 decode made {decode} allocation events; budget < {DECODE_BUDGET}"
    );
}

/// 44.1 kHz noise for the capture side.
struct Noise(u64);
impl AudioSource for Noise {
    fn read(&mut self, buf: &mut [f32]) -> anyhow::Result<usize> {
        for s in buf.iter_mut() {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            *s = ((self.0 >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.1;
        }
        Ok(buf.len())
    }
    fn sample_rate(&self) -> u32 {
        44_100
    }
    fn start(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
}

/// A 44.1 kHz device that accepts everything.
struct Discard;
impl AudioSink for Discard {
    fn write(&mut self, s: &[f32]) -> anyhow::Result<usize> {
        Ok(s.len())
    }
    fn sample_rate(&self) -> u32 {
        44_100
    }
    fn start(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
}

#[test]
fn resamplers_allocate_nothing_in_steady_state() {
    for chunk in [480usize, 960, 4096] {
        let mut source = ResamplingSource::new(Noise(0x1234_5678), 48_000).expect("source");
        let mut buf = vec![0.0f32; chunk];
        let mut read_seconds = |source: &mut ResamplingSource<Noise>, seconds: usize| {
            let mut got = 0;
            while got < seconds * 48_000 {
                got += source.read(&mut buf).expect("read");
            }
        };
        read_seconds(&mut source, 1);
        let ((), capture) = events(|| read_seconds(&mut source, 10));

        let mut sink = ResamplingSink::new(Discard, 48_000).expect("sink");
        sink.start().expect("start");
        let block = vec![0.01f32; chunk];
        // Poll progress after each write as the cpal backend does; the
        // conversion ledger is drained only by that poll.
        let all_played = PlaybackProgress {
            consumed_samples: u64::MAX,
            remaining: Duration::ZERO,
        };
        let write_seconds = |sink: &mut ResamplingSink<Discard>, seconds: usize| {
            for _ in 0..seconds * 48_000 / chunk {
                let mut off = 0;
                while off < chunk {
                    off += sink.write(&block[off..]).expect("write");
                }
                let _ = sink.progress_from_hardware(all_played);
            }
        };
        write_seconds(&mut sink, 1);
        let ((), playback) = events(|| write_seconds(&mut sink, 10));
        println!(
            "chunk {chunk}: capture {capture} and playback {playback} allocation events in 10 s"
        );
        assert_eq!(
            (capture, playback),
            (0, 0),
            "chunk {chunk}: resamplers allocated in steady state"
        );
    }
}

/// COP-347: seed of the -26 dBFS noise both idle guards push.
const IDLE_SEED: u64 = 0x0C0F_F347;

/// COP-347 AC1: a `StreamingReceiver` that has heard 10 s of -26 dBFS noise
/// allocates nothing over the next 10 s. Before COP-347 it made 6 allocation
/// events per push on `hf_standard` and 3 on `vhf_wide`, so smaller chunks
/// cost more.
#[test]
fn idle_streaming_receiver_allocates_nothing_in_steady_state() {
    use coppa_bench::efficiency::workloads::idle_noise;
    use coppa_protocol::modem::streaming::StreamingReceiver;
    use coppa_protocol::AIR_PROTOCOL_VERSION;
    let noise = idle_noise(20, IDLE_SEED);
    let (warm, window) = noise.split_at(10 * 48_000);
    let mut counts = Vec::new();
    for (name, profile) in [
        ("hf_standard", CoppaProfile::hf_standard()),
        ("vhf_wide", CoppaProfile::vhf_wide()),
    ] {
        // A fresh receiver per chunk size: its buffers keep the capacity of
        // the largest chunk they have seen, so the warm-up uses the measured
        // size.
        for chunk in [100usize, 960, 4096] {
            let mut rx = StreamingReceiver::new(profile.clone(), AIR_PROTOCOL_VERSION);
            let mut frames = 0;
            for c in warm.chunks(chunk) {
                frames += rx.push_samples(c).len();
            }
            let ((), idle) = events(|| {
                for c in window.chunks(chunk) {
                    frames += rx.push_samples(c).len();
                }
            });
            println!("{name} chunk {chunk}: {idle} allocation events in 10 s, {frames} frames");
            counts.push((name, chunk, idle, frames));
        }
    }
    assert!(
        counts
            .iter()
            .all(|&(_, _, idle, frames)| idle == 0 && frames == 0),
        "idle receive allocated or decoded noise: {counts:?}"
    );
}

/// COP-347 AC2: the same through `CoppaCore::push_samples`, which a host's
/// `coppa_engine_feed_samples` calls, with squelch off as by default.
#[test]
fn idle_engine_allocates_nothing_in_steady_state() {
    use coppa_bench::efficiency::workloads::idle_noise;
    use coppa_engine::{CoppaCore, EngineConfig, OfdmBand};
    let noise = idle_noise(20, IDLE_SEED);
    let (warm, window) = noise.split_at(10 * 48_000);
    let mut counts = Vec::new();
    for (name, band) in [("hf", OfdmBand::Hf), ("vhf", OfdmBand::Vhf)] {
        let mut core = CoppaCore::with_config(EngineConfig {
            ofdm_band: band,
            ..EngineConfig::default()
        });
        let mut frames = 0;
        for c in warm.chunks(960) {
            frames += core.push_samples(c).len();
        }
        let ((), idle) = events(|| {
            for c in window.chunks(960) {
                frames += core.push_samples(c).len();
            }
        });
        println!("engine {name}: {idle} allocation events in 10 s, {frames} frames");
        counts.push((name, idle, frames));
    }
    assert!(
        counts
            .iter()
            .all(|&(_, idle, frames)| idle == 0 && frames == 0),
        "idle engine receive allocated or decoded noise: {counts:?}"
    );
}

/// Prints the warm encode and decode counts of the other frames the
/// benchmark record tables (COP-290): level 1 at 8 dB, level 6 with 8
/// codewords at 20 dB and VHF level 9 at 30 dB. Not a guard.
#[test]
#[ignore]
fn report_other_frames() {
    for (name, profile, level, codewords, snr) in [
        ("level 1", CoppaProfile::hf_standard(), 1u8, 1u8, 8.0f32),
        ("level 6 x8", CoppaProfile::hf_standard(), 6, 8, 20.0),
        ("level 9 vhf_wide", CoppaProfile::vhf_wide(), 9, 1, 30.0),
    ] {
        let tx = CoppaTransceiver::new(profile, 1);
        let len = max_payload_for_level(level).expect("level exists") * usize::from(codewords);
        let header = CoppaHeader {
            version: 1,
            phy_mode: 0,
            frame_type: CoppaFrameType::Data,
            bandwidth: tx.profile().bandwidth_id,
            fec_type: 0,
            speed_level: level,
            seq_num: 0,
            payload_len: len as u16,
            codewords,
        };
        let payload: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        tx.transmit(&header, &payload).expect("warm transmit");
        let (clean, encode) = events(|| tx.transmit(&header, &payload).expect("transmit"));
        let rx = coppa_channel::awgn_ref_seeded(
            &clean,
            snr,
            coppa_channel::mean_power(&clean),
            48_000.0,
            99,
        );
        let warm = tx.receive(&rx);
        tx.harq_evict(0);
        let (result, decode) = events(|| tx.receive(&rx));
        tx.harq_evict(0);
        println!(
            "{name}: encode {encode} and decode {decode} allocation events \
             (warm ok={}, ok={}, turbo retries={})",
            warm.is_ok(),
            result.is_ok(),
            tx.turbo_attempts()
        );
    }
}

/// Receive `audio` on a fresh demodulator in 960-sample blocks, as coppad
/// feeds it: (frames, allocation events). The demodulator is built outside
/// the count, as `coppa-bench efficiency`'s AFSK rows build it, so the count
/// includes its first-use buffer growth.
fn afsk_receive_events(audio: &[f32]) -> (Vec<Vec<u8>>, u64) {
    let mut demodulator = afsk::Demodulator::new();
    events(|| {
        let mut frames = Vec::new();
        for block in audio.chunks(BLOCK) {
            demodulator.process(block);
            frames.extend(demodulator.take_frames());
        }
        frames
    })
}

/// COP-348: the eight 100-byte frames of `coppa-bench efficiency`'s AFSK rows,
/// sent as FX.25 back to back (the 128 + 32 profile). Plain AX.25 of the same
/// frames is measured alongside for the record.
#[test]
fn fx25_receive_of_8_frames_makes_fewer_than_1200_allocations() {
    let sent = afsk_frames(true);
    let (plain, plain_events) = afsk_receive_events(&afsk_stream(&sent, 0));
    assert_eq!(plain, sent, "plain AX.25 receive");
    let (got, fx25) = afsk_receive_events(&afsk_fx25_stream(&sent));
    assert_eq!(got, sent, "FX.25 receive");
    println!(
        "8 FX.25 frames: {fx25} allocation events, budget < {FX25_RECEIVE_BUDGET} \
         (plain AX.25: {plain_events})"
    );
    assert!(
        fx25 < FX25_RECEIVE_BUDGET,
        "8 FX.25 frames made {fx25} allocation events; budget < {FX25_RECEIVE_BUDGET}"
    );
}

/// COP-114's FX.25 fixture frame: an AX.25 UI header and "????~~~~\n", FCS appended.
fn fx25_fixture_frame() -> Vec<u8> {
    let mut frame = vec![
        0x82, 0xa0, 0xa4, 0xa6, 0x40, 0x40, 0xe0, 0x9c, 0x60, 0x86, 0x82, 0x98, 0x98, 0xe1, 3, 0xf0,
    ];
    frame.extend(b"????~~~~\n");
    append_fcs(&frame)
}

/// NRZI AFSK 1200 at 48 kHz, LSB first, without coppa's modulator: the
/// renderer of `crates/coppa-codec/tests/fx25_vectors.rs`.
fn render(bytes: &[u8]) -> Vec<f32> {
    let (mut phase, mut state) = (0.0_f64, true);
    let mut out = Vec::new();
    for &b in bytes {
        for i in 0..8 {
            if b & (1 << i) == 0 {
                state = !state;
            }
            for _ in 0..40 {
                out.push(phase.sin() as f32);
                phase = (phase + TAU * if state { 1200.0 } else { 2200.0 } / 48000.0) % TAU;
            }
        }
    }
    out
}

/// COP-348: eight blocks that Reed-Solomon must correct, at the most symbols
/// each profile corrects. The damage covers the inner frame's opening flag,
/// so only the corrected copy can deliver the frame.
#[test]
fn damaged_fx25_receive_makes_fewer_than_1200_allocations() {
    let expected = fx25_fixture_frame();
    // (fixture block, its correlation tag, damaged symbols = parity / 2)
    for (name, tag, damaged_symbols) in [
        ("tag06.bin", 0xFF94_DC63_4F1C_FF4E_u64, 16_usize),
        ("tag09.bin", 0x3ADB_0C13_DEAE_2836, 32),
    ] {
        let path = format!(
            "{}/../coppa-codec/tests/fixtures/fx25/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let clean = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let mut block = clean.clone();
        // First and last symbols alternately, as `fx25.rs`'s correction test does.
        for k in 0..damaged_symbols {
            let at = if k % 2 == 0 {
                k / 2
            } else {
                clean.len() - 1 - k / 2
            };
            block[at] ^= 0xff;
        }
        let mut wire = vec![0x7e; 36];
        for _ in 0..8 {
            wire.extend(tag.to_le_bytes());
            wire.extend(&block);
            wire.extend([0x7e; 4]);
        }
        let mut audio = vec![0.0; RATE / 5];
        audio.extend(render(&wire));
        audio.extend(vec![0.0; RATE / 5]);
        let (got, fx25) = afsk_receive_events(&audio);
        assert_eq!(got, vec![expected.clone(); 8], "{name}");
        println!(
            "8 FX.25 blocks of {name} with {damaged_symbols} damaged symbols: \
             {fx25} allocation events, budget < {FX25_RECEIVE_BUDGET}"
        );
        assert!(
            fx25 < FX25_RECEIVE_BUDGET,
            "{name}: {fx25} allocation events; budget < {FX25_RECEIVE_BUDGET}"
        );
    }
}
