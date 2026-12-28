//! COP-290: before/after oracle for "decoded payloads are unchanged".
//!
//! Prints FNV-1a 64 digests of `CoppaTransceiver::transmit` output, of
//! `CoppaModem::demodulate_frame` output (header fields, every payload symbol
//! and noise variance as f32 bits, delay spread), each `receive` outcome, the
//! resamplers' output, and the exact frame-error and failure-mode counts of all
//! 18 `waterfall_bracket` cells. It asserts nothing: f32 results depend on the
//! CPU's FFT kernels and libm, so the check is a diff of this output between
//! the merge base and the branch head on one machine. It uses only APIs that
//! exist at the merge base, so the same file compiles in a base worktree.
//!
//! `cargo test -p coppa-bench --test payload_oracle -- --ignored --nocapture`
use coppa_bench::runner::run_scenario;
use coppa_bench::scenario::{ChannelSpec, Scenario};
use coppa_channel::watterson::{watterson_preset, WattersonPreset};
use coppa_codec::ofdm::coppa_modem::CoppaModem;
use coppa_codec::ofdm::frame::{CoppaFrameType, CoppaHeader};
use coppa_codec::ofdm::CoppaProfile;
use coppa_protocol::modem::speed_levels::max_payload_for_level;
use coppa_protocol::modem::transceiver::CoppaTransceiver;

struct Fnv(u64);
impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
    fn u32(&mut self, v: u32) {
        for b in v.to_le_bytes() {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

fn profile_for(level: u8) -> CoppaProfile {
    if level == 9 {
        CoppaProfile::vhf_wide()
    } else {
        CoppaProfile::hf_standard()
    }
}

#[test]
#[ignore]
fn print_payload_oracle() {
    let snr = [8.0f32, 12.0, 12.0, 12.0, 14.0, 16.0, 18.0, 22.0, 28.0];
    for level in 1u8..=9 {
        let profile = profile_for(level);
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let modem = CoppaModem::new(profile.clone(), 1);
        let len = max_payload_for_level(level).unwrap();
        let header = CoppaHeader {
            version: 1,
            phy_mode: 0,
            frame_type: CoppaFrameType::Data,
            bandwidth: tx.profile().bandwidth_id,
            fec_type: 0,
            speed_level: level,
            seq_num: 0,
            payload_len: len as u16,
            codewords: 1,
        };
        let payload: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        let clean = tx.transmit(&header, &payload).unwrap();
        let mut t = Fnv::new();
        for s in &clean {
            t.u32(s.to_bits());
        }
        let p = coppa_channel::mean_power(&clean);
        let s = snr[level as usize - 1];
        let mut line = format!("L{level} tx {:016x} n={}", t.0, clean.len());
        for ch in ["awgn", "watterson_moderate", "cfo20"] {
            let rx = match ch {
                "awgn" => coppa_channel::awgn_ref_seeded(&clean, s, p, 48_000.0, 99),
                "watterson_moderate" => {
                    let f = watterson_preset(&clean, 48_000.0, WattersonPreset::Moderate, 7);
                    coppa_channel::awgn_ref_seeded(&f, s + 10.0, p, 48_000.0, 99)
                }
                _ => coppa_channel::frequency_shift(
                    &coppa_channel::awgn_ref_seeded(&clean, s, p, 48_000.0, 99),
                    20.0,
                    48_000.0,
                ),
            };
            let filtered = if profile.phy_mode == 0 {
                coppa_dsp::fir::Fir::new(coppa_dsp::fir::design_bandpass(
                    601, 48_000.0, 250.0, 2850.0,
                ))
                .filter_block(&rx)
            } else {
                rx.clone()
            };
            let mut d = Fnv::new();
            let mut nsym = 0;
            match modem.demodulate_frame(&filtered) {
                Some((h, syms, nv, spread)) => {
                    d.u32(u32::from(h.speed_level));
                    d.u32(u32::from(h.codewords));
                    d.u32(u32::from(h.payload_len));
                    for c in &syms {
                        d.u32(c.re.to_bits());
                        d.u32(c.im.to_bits());
                    }
                    for v in &nv {
                        d.u32(v.to_bits());
                    }
                    d.u32(spread.to_bits());
                    nsym = syms.len();
                }
                None => d.u32(0xdead_beef),
            }
            let ok = match tx.receive(&rx) {
                Ok((_, p2, _)) => format!("{}", p2[..len] == payload[..]),
                Err(e) => format!("err:{e:?}"),
            };
            tx.harq_evict(0);
            line += &format!(" | {ch} {:016x} sym={nsym} ok={ok}", d.0);
        }
        println!("{line}");
    }
    {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let modem = CoppaModem::new(profile, 1);
        let len = max_payload_for_level(6).unwrap() * 8;
        let header = CoppaHeader {
            version: 1,
            phy_mode: 0,
            frame_type: CoppaFrameType::Data,
            bandwidth: tx.profile().bandwidth_id,
            fec_type: 0,
            speed_level: 6,
            seq_num: 0,
            payload_len: len as u16,
            codewords: 8,
        };
        let payload: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        let clean = tx.transmit(&header, &payload).unwrap();
        let mut t = Fnv::new();
        for s in &clean {
            t.u32(s.to_bits());
        }
        let rx = coppa_channel::awgn_ref_seeded(
            &clean,
            20.0,
            coppa_channel::mean_power(&clean),
            48_000.0,
            99,
        );
        let filtered = coppa_dsp::fir::Fir::new(coppa_dsp::fir::design_bandpass(
            601, 48_000.0, 250.0, 2850.0,
        ))
        .filter_block(&rx);
        let mut d = Fnv::new();
        let (h, syms, nv, spread) = modem.demodulate_frame(&filtered).unwrap();
        d.u32(u32::from(h.speed_level));
        d.u32(u32::from(h.codewords));
        d.u32(u32::from(h.payload_len));
        for c in &syms {
            d.u32(c.re.to_bits());
            d.u32(c.im.to_bits());
        }
        for v in &nv {
            d.u32(v.to_bits());
        }
        d.u32(spread.to_bits());
        let ok = tx
            .receive(&rx)
            .map(|(_, p2, _)| p2[..len] == payload[..])
            .unwrap_or(false);
        println!(
            "L6x8 tx {:016x} n={} | awgn {:016x} sym={} ok={ok}",
            t.0,
            clean.len(),
            d.0,
            syms.len()
        );
    }
    {
        use coppa_audio::resampler::{ResamplingSink, ResamplingSource};
        use coppa_audio::{AudioSink, AudioSource};
        struct Src(u64, u64);
        impl AudioSource for Src {
            fn read(&mut self, buf: &mut [f32]) -> anyhow::Result<usize> {
                for s in buf.iter_mut() {
                    self.0 ^= self.0 << 13;
                    self.0 ^= self.0 >> 7;
                    self.0 ^= self.0 << 17;
                    self.1 += 1;
                    *s = 0.3 * (self.1 as f32 * 0.0712).sin()
                        + ((self.0 >> 40) as f32 / 1.6777216e7 - 0.5) * 0.05;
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
        struct Cap(Vec<f32>);
        impl AudioSink for Cap {
            fn write(&mut self, s: &[f32]) -> anyhow::Result<usize> {
                self.0.extend_from_slice(s);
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
        for chunk in [480usize, 960, 4096] {
            let mut src = ResamplingSource::new(Src(0x1234_5678, 0), 48_000).unwrap();
            let mut buf = vec![0.0f32; chunk];
            let mut h = Fnv::new();
            let mut got = 0usize;
            while got < 10 * 48_000 {
                let n = src.read(&mut buf).unwrap();
                for s in &buf[..n] {
                    h.u32(s.to_bits());
                }
                got += n;
            }
            let mut sink = ResamplingSink::new(Cap(Vec::new()), 48_000).unwrap();
            sink.start().unwrap();
            let sig: Vec<f32> = (0..10 * 48_000)
                .map(|i| 0.3 * (i as f32 * 0.0654).sin())
                .collect();
            for c in sig.chunks(chunk) {
                let mut o = 0;
                while o < c.len() {
                    o += sink.write(&c[o..]).unwrap();
                }
            }
            sink.finish_input().unwrap();
            let mut k = Fnv::new();
            for s in &sink.inner().0 {
                k.u32(s.to_bits());
            }
            println!(
                "resampler chunk {chunk}: source {:016x} n={got} | sink {:016x} n={}",
                h.0,
                k.0,
                sink.inner().0.len()
            );
        }
    }
    for (level, below, above) in [
        (1u8, 0.0f32, 8.0f32),
        (2, 0.0, 8.0),
        (3, 0.0, 8.0),
        (4, 0.0, 8.0),
        (5, 4.0, 12.0),
        (6, 2.0, 12.0),
        (7, 6.0, 14.0),
        (8, 10.0, 18.0),
        (9, 14.0, 24.0),
    ] {
        let pts = run_scenario(&Scenario {
            level,
            channel: ChannelSpec::Awgn,
            snr_db_points: vec![below, above],
            trials: 20,
            seed: 0x2710 + 10_000 * u64::from(level),
            profile_override: Some(CoppaProfile::hf_standard()),
            cfo_hz: 0.0,
            sco_ppm: 0.0,
            ssb: false,
        });
        for pt in &pts {
            println!(
                "bracket L{level} {} dB: {}/{} errors, goodput {:.3}, failures {:?}",
                pt.snr_db, pt.frame_errors, pt.trials, pt.goodput_bps, pt.failures
            );
        }
    }
}
