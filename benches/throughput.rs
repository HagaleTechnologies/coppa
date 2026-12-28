//! Benchmark suite for Coppa DSP and codec performance.

use coppa_codec::traits::{FecCodec, Modem};
use coppa_codec::BpskModem;
use coppa_dsp::agc::AdaptiveAgc;
use coppa_dsp::fft::FftProcessor;
use coppa_dsp::filter::RrcFilter;
use coppa_dsp::fir::{design_bandpass, design_hilbert, DecimatingFir, Fir, StreamingFir};
use coppa_protocol::fec::convolutional::{ConvEncoder, ViterbiDecoder};
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use num_complex::Complex32;
use std::hint::black_box;
use std::num::NonZeroUsize;

#[path = "support/engine_cases.rs"]
mod engine_cases;

fn bench_engine(c: &mut Criterion) {
    let cases = engine_cases::prepare_cases().expect("engine benchmark setup");
    print!("{}", engine_cases::frame_report(&cases));

    let mut encode = c.benchmark_group("engine_encode");
    encode.throughput(Throughput::Bytes(engine_cases::PAYLOAD.len() as u64));
    for case in &cases {
        encode.bench_function(BenchmarkId::from_parameter(case.level), |b| {
            b.iter(|| {
                black_box(case.core.encode(black_box(engine_cases::PAYLOAD)).unwrap());
            });
        });
    }
    encode.finish();

    let mut decode = c.benchmark_group("engine_decode");
    decode.throughput(Throughput::Bytes(engine_cases::PAYLOAD.len() as u64));
    for case in &cases {
        decode.bench_function(BenchmarkId::from_parameter(case.level), |b| {
            b.iter(|| {
                black_box(case.core.decode(black_box(&case.samples)).unwrap());
            });
        });
    }
    decode.finish();
}

fn bench_agc(c: &mut Criterion) {
    let mut agc = AdaptiveAgc::new(1.0, 64);
    let samples: Vec<f32> = (0..4096).map(|i| 0.1 * (i as f32 * 0.1).sin()).collect();

    c.bench_function("agc_4096_samples", |b| {
        b.iter(|| {
            agc.reset();
            let _ = agc.process(black_box(&samples));
        });
    });
}

fn bench_rrc_filter(c: &mut Criterion) {
    let filter = RrcFilter::new(0.35, 8, 6);
    let samples: Vec<f32> = (0..4096).map(|i| (i as f32 * 0.1).sin()).collect();

    c.bench_function("rrc_filter_4096", |b| {
        b.iter(|| {
            let _ = filter.filter(black_box(&samples));
        });
    });
}

/// COP-284: the three FIR kernels on one level-4 frame's worth of audio
/// (37,800 samples), each in isolation.
fn bench_fir(c: &mut Criterion) {
    let samples: Vec<f32> = (0..37_800)
        .map(|i| (i as f32 * 0.13).sin() + 0.3 * (i as f32 * 0.021).cos())
        .collect();

    let bandpass = Fir::new(design_bandpass(601, 48_000.0, 250.0, 2850.0));
    c.bench_function("fir_bandpass_601_37800", |b| {
        b.iter(|| {
            let _ = bandpass.filter_block(black_box(&samples));
        });
    });

    let hilbert = StreamingFir::new(design_hilbert(129));
    c.bench_function("streaming_fir_hilbert129_37800", |b| {
        b.iter(|| {
            let mut fir = hilbert.clone();
            let mut out = Vec::with_capacity(samples.len());
            fir.process(black_box(&samples), &mut out);
            out
        });
    });

    let decimating = DecimatingFir::new(
        design_bandpass(121, 48_000.0, 250.0, 2850.0),
        NonZeroUsize::new(4).expect("4 is non-zero"),
    );
    c.bench_function("decimating_fir_121x4_37800", |b| {
        b.iter(|| {
            let mut fir = decimating.clone();
            let mut out = Vec::with_capacity(samples.len() / 4 + 1);
            fir.process(black_box(&samples), &mut out);
            out
        });
    });
}

fn bench_fft(c: &mut Criterion) {
    let fft = FftProcessor::new(256);
    let samples: Vec<Complex32> = (0..256)
        .map(|i| Complex32::new((i as f32 * 0.1).sin(), 0.0))
        .collect();

    c.bench_function("fft_256", |b| {
        b.iter(|| {
            let _ = fft.forward(black_box(&samples));
        });
    });

    let fft_1024 = FftProcessor::new(1024);
    let samples_1024: Vec<Complex32> = (0..1024)
        .map(|i| Complex32::new((i as f32 * 0.1).sin(), 0.0))
        .collect();

    c.bench_function("fft_1024", |b| {
        b.iter(|| {
            let _ = fft_1024.forward(black_box(&samples_1024));
        });
    });
}

fn bench_conv_encode(c: &mut Criterion) {
    let mut encoder = ConvEncoder::new();
    let data: Vec<u8> = (0..128).map(|i| i & 1).collect();

    c.bench_function("conv_encode_128bits", |b| {
        b.iter(|| {
            let _ = encoder.encode(black_box(&data));
        });
    });
}

fn bench_viterbi_decode(c: &mut Criterion) {
    let mut encoder = ConvEncoder::new();
    let decoder = ViterbiDecoder::new();
    let data: Vec<u8> = (0..128).map(|i| i & 1).collect();
    let encoded = encoder.encode(&data);
    let soft: Vec<f32> = encoded
        .iter()
        .map(|&b| if b == 1 { 1.0 } else { -1.0 })
        .collect();

    c.bench_function("viterbi_decode_128bits", |b| {
        b.iter(|| {
            let _ = decoder.decode(black_box(&soft));
        });
    });
}

fn bench_bpsk_modulate(c: &mut Criterion) {
    let modem = BpskModem::new();
    let bits: Vec<u8> = (0..128).map(|i| i & 1).collect();

    c.bench_function("bpsk_modulate_128bits", |b| {
        b.iter(|| {
            let _ = modem.modulate(black_box(&bits)).unwrap();
        });
    });
}

fn bench_bpsk_demodulate(c: &mut Criterion) {
    let mut modem = BpskModem::new();
    let bits: Vec<u8> = (0..64).map(|i| i & 1).collect();
    let samples = modem.modulate(&bits).unwrap();

    c.bench_function("bpsk_demodulate_64bits", |b| {
        b.iter(|| {
            modem.reset();
            let _ = modem.demodulate_soft(black_box(&samples)).unwrap();
        });
    });
}

criterion_group!(
    benches,
    bench_engine,
    bench_agc,
    bench_rrc_filter,
    bench_fir,
    bench_fft,
    bench_conv_encode,
    bench_viterbi_decode,
    bench_bpsk_modulate,
    bench_bpsk_demodulate,
);
criterion_main!(benches);
