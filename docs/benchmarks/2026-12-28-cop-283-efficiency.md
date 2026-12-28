> Dated benchmark log. Current numbers and conventions: [BENCHMARKS.md](../../BENCHMARKS.md).

## COP-283: CPU and allocations per frame

### Scope

`coppa-bench efficiency` measures, per in-process workload, thread CPU time per
second of audio, allocation events and requested bytes per frame and per
audio second, and peak transient heap, with the measuring CPU's clock and the
host load at both ends of each window. Two lib tests hold the figures:
`efficiency_allocations_within_ceilings` (every profile and platform) and
`efficiency_cpu_within_ceilings` (release, Linux x86-64). The ceilings live in
`crates/coppa-bench/efficiency-ceilings.toml`; the run book is the
`Efficiency` section of `crates/coppa-bench/README.md`. No modem code changed.

### How this was measured

- Tree: `23d818d` plus the plan-conformance repair. Shared cloud Linux host
  with AMD Ryzen 9 5950X (32 threads), Rust 1.98.0, and the workspace
  release profile (fat LTO, one codegen unit). Each raw row carries the
  clock, governor, load and throttle readings for that run.
- Command: `cargo run --release -p coppa-bench -- efficiency` (15 measured
  repetitions per per-frame row after one warm call; the fastest CPU sample is
  shown with its own counters).
- Fixtures: HF rows use `CoppaProfile::hf_standard()`, VHF rows
  `vhf_wide()`, short-CP rows `hf_standard_short_cp()`, each with the maximum
  payload of one codeword (eight for the `-8cw` rows), payload byte
  `i * 37 + 11`. The L6 eight-codeword fixture uses 20 dB AWGN with seed 99.
  The four fading and control fixtures use HF standard at L4 (15 dB, base
  seed 3) and L6 (10 dB, base seed 50). Each pair uses clean frame power as the
  3 kHz SNR reference, noise seed XOR `0x5555555555555555`, and a 1,200-sample
  tail. L6 also uses an 8,640-sample lead-in. Moderate Watterson uses the
  base seed XOR `0x3333333333333333`. L6 Watterson delivers with one turbo
  retry. All other frame decodes deliver on the first pass. The harness evicts
  HARQ state between windows.
- Idle rows (`*-stream-idle`, `floor-idle`, `busy-idle`, `afsk-rx-idle`) push
  seeded Gaussian noise at -26 dBFS RMS (seed `0x0C0FF283`) in 960-sample
  blocks: 10 s warm-up, then one 10 s window. Receivers must deliver nothing
  and the busy detector must stay clear.
- `hf-stream-l4` and `vhf-stream-l9` push a 4.8 s or 4.2 s stream (1 s of
  zeroes, one frame, zeroes) after warming the receiver with a different frame
  in the same layout; the window must deliver exactly that frame.
- AFSK receive rows feed eight distinct 100-byte frames with FCS (200 ms gaps,
  or back to back, with 200 ms of leading and trailing silence) to a fresh
  `afsk::Demodulator` per window and must deliver each frame exactly once.
  `afsk-tx` modulates one such frame. The paired row alternates four valid AX.25
  and four IL2P frames with 200 ms padding/gaps. It feeds both decoders each
  block, strips AX.25 FCS after validation, and checks both payload sets.
- The resamplers use in-memory 44.1 kHz endpoints with 960-sample blocks on
  the 48 kHz side. The warm-up runs for 10 s. Each measured 10 s window checks
  the device-side sample count within one conversion block. The playback
  row polls resampler progress after each write.
- The level meter reads 250 ms windows. Spectrum runs a 4,096-sample FFT
  over the HF standard band four times per second. Both warm for 10 s and
  verify 40 updates in the 10 s window.
- Idle library Links use the seeded noise and the same 10 s warm-up and
  window, with the floor on or off. The L4 session routes both stations over
  a clean channel with a one-block delay and floor off. It times the virtual
  audio from dial through exact delivery of 2,000 bytes in one window.
  The session's allocation and byte totals are per transfer.
- `engine-construction` times `CoppaCore::new()`; the drop is outside the
  window.
- Allocation ceilings are the largest event count over each row's windows,
  recorded with `efficiency_record_baselines` under the default `test`
  profile, `--profile ci` and `--release`. CPU ceilings are twice the median
  of three release runs of the CPU ratio (CPU ms per audio second over the
  CPU ms of a fixed 2,000,000-step calibration loop).

### Results, cloud x86-64, release

CPU is CPU time as a share of one core in real time (CPU ms per audio second
divided by 10). Allocations and bytes are per frame, per audio second for
idle and metering, or per operation for construction and the link session.
The ratio column is this run's CPU ratio and its ceiling.

| workload | audio s | CPU | decoded | allocations | bytes | peak transient | alloc limit (release) | CPU ratio / limit |
|---|---|---|---|---|---|---|---|---|
| `hf-encode-l1` | 1.365000 | 0.084% | na | 25 | 1,192,766 B | 1,129,552 B | 49 | 0.319 / 0.616 |
| `hf-encode-l4` | 0.787500 | 0.070% | na | 25 | 734,788 B | 678,256 B | 49 | 0.264 / 0.558 |
| `hf-encode-l8` | 0.393750 | 0.105% | na | 25 | 421,838 B | 370,672 B | 49 | 0.398 / 0.813 |
| `hf-decode-l1` | 1.365000 | 0.196% | 1/1 | 138 | 2,512,452 B | 627,544 B | 489 | 0.743 / 1.477 |
| `hf-decode-l4` | 0.787500 | 0.311% | 1/1 | 137 | 2,365,928 B | 505,048 B | 393 | 1.176 / 2.476 |
| `hf-decode-l8` | 0.393750 | 0.687% | 1/1 | 137 | 2,267,800 B | 421,528 B | 321 | 2.601 / 4.934 |
| `hf-encode-l6-8cw` | 2.520000 | 0.154% | na | 121 | 2,614,592 B | 2,032,144 B | 241 | 0.585 / 1.206 |
| `hf-decode-l6-8cw` | 2.520000 | 0.167% | 1/1 | 235 | 5,197,371 B | 912,179 B | 865 | 0.634 / 1.246 |
| `vhf-encode-l5` | 0.255000 | 0.134% | na | 22 | 205,962 B | 152,208 B | 43 | 0.507 / 1.007 |
| `vhf-encode-l9` | 0.191250 | 0.170% | na | 22 | 164,422 B | 112,896 B | 43 | 0.645 / 1.291 |
| `vhf-decode-l5` | 0.255000 | 0.870% | 1/1 | 135 | 1,681,576 B | 350,968 B | 331 | 3.293 / 6.517 |
| `vhf-decode-l9` | 0.191250 | 1.463% | 1/1 | 154 | 1,679,160 B | 358,392 B | 307 | 5.538 / 10.858 |
| `vhf-decode-l9-8cw` | 0.637500 | 0.496% | 1/1 | 233 | 4,224,266 B | 413,642 B | 647 | 1.877 / 3.628 |
| `hf-encode-l4-short-cp` | 0.690000 | 0.078% | na | 25 | 659,908 B | 603,376 B | 49 | 0.296 / 0.590 |
| `hf-decode-l4-short-cp` | 0.690000 | 0.362% | 1/1 | 137 | 2,003,016 B | 486,328 B | 393 | 1.369 / 2.692 |
| `hf-decode-l4-watterson` | 0.812500 | 0.341% | 1/1 | 199 | 2,431,008 B | 546,032 B | 397 | 1.290 / 2.614 |
| `hf-decode-l4-awgn` | 0.812500 | 0.299% | 1/1 | 137 | 2,372,184 B | 510,376 B | 397 | 1.131 / 2.243 |
| `hf-decode-l6-watterson` | 0.703750 | 1.597% | 1/1 | 375 | 3,126,510 B | 532,240 B | 823 | 6.048 / 11.991 |
| `hf-decode-l6-awgn` | 0.703750 | 0.452% | 1/1 | 144 | 2,513,702 B | 483,688 B | 361 | 1.711 / 3.415 |
| `hf-stream-idle` | 10.000000 | 0.074% | 0/0 | 300 per s | 649,800 B per s | 9,604 B | 5999 | 0.281 / 0.586 |
| `vhf-stream-idle` | 10.000000 | 0.129% | 0/0 | 150 per s | 601,600 B per s | 12,032 B | 2999 | 0.487 / 0.990 |
| `hf-stream-l4` | 4.800000 | 0.236% | 1/1 | 1919 | 10,289,528 B | 691,456 B | 3837 | 0.892 / 1.746 |
| `vhf-stream-l9` | 4.200000 | 0.296% | 1/1 | 1060 | 7,203,016 B | 395,112 B | 2119 | 1.120 / 2.344 |
| `floor-idle` | 10.000000 | 0.152% | 0/0 | 0 per s | 0 B per s | 0 B | 0 | 0.576 / 1.102 |
| `busy-idle` | 10.000000 | 0.042% | na | 0 per s | 0 B per s | 0 B | 0 | 0.161 / 0.323 |
| `afsk-rx-idle` | 10.000000 | 0.897% | 0/0 | 1.3 per s | 57 B per s | 266 B | 25 | 3.396 / 7.010 |
| `afsk-rx-gaps` | 9.242500 | 0.888% | 8/8 | 34.125 | 55,147 B | 216,304 B | 545 | 3.364 / 6.647 |
| `afsk-rx-back-to-back` | 7.842500 | 0.899% | 8/8 | 34.625 | 55,212 B | 216,404 B | 553 | 3.403 / 6.874 |
| `afsk-il2p-rx` | 9.813333 | 1.033% | 8/8 | 71.375 | 56,209 B | 217,445 B | 1141 | 3.912 / 7.554 |
| `afsk-tx` | 0.929167 | 0.020% | na | 14 | 185,596 B | 183,481 B | 27 | 0.077 / 0.154 |
| `resample-capture` | 10.000000 | 0.044% | na | 0 per s | 0 B per s | 0 B | 0 | 0.166 / 0.242 |
| `resample-playback` | 10.000000 | 0.032% | na | 0 per s | 0 B per s | 0 B | 0 | 0.122 / 0.244 |
| `level-meter` | 10.000000 | 0.006% | na | 0 per s | 0 B per s | 0 B | 0 | 0.022 / 0.042 |
| `websocket-spectrum` | 10.000000 | 0.016% | na | 8 per s | 67,584 B per s | 16,896 B | 159 | 0.061 / 0.107 |
| `link-idle-floor-on` | 10.000000 | 0.314% | 0/0 | 300 per s | 649,800 B per s | 9,604 B | 5999 | 1.187 / 2.237 |
| `link-idle-floor-off` | 10.000000 | 0.130% | 0/0 | 300 per s | 649,800 B per s | 9,604 B | 5999 | 0.493 / 0.896 |
| `link-session-l4` | 35.420000 | 1.329% | na | 45282 per session | 390,915,438 B per session | 3,504,542 B | 90563 | 5.031 / 9.569 |
| `engine-construction` | na | 7.441 ms per construction | na | 690 | 7,439,988 B | 2,418,072 B | 1379 | 2.818 / 5.807 |

The report shows the counters of the fastest sample; the gate holds the
largest count over all windows. For a level 4 decode those differ: 137 events
in the fastest window here, 197 at most over 15 windows in release and 253 in
the `test` profile, where the sync detector's debug-only comparator runs.
`efficiency_cpu_within_ceilings` passed on this host with every row under its
limit.

Raw output:

```text
efficiency profile=release arch=x86_64 clock=thread_cpu calibration_ms=2.641
hf-encode-l1 audio_s=1.365000 cpu_ms=1.150 cpu_ms_per_audio_s=0.842 wall_ms=1.148 decoded=na frames=1 allocs=25 allocs_per_frame=25.000 bytes=1192766 bytes_per_frame=1192766.000 allocs_per_audio_s=18.315 bytes_per_audio_s=873821.245 peak_bytes=1129552 live_delta_bytes=262080 alloc_limit=49 cpu_ratio=0.319 cpu_ratio_limit=0.616 cpu_start=9 cpu_end=9 freq_start_khz=4411940 freq_end_khz=4386685 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-encode-l4 audio_s=0.787500 cpu_ms=0.548 cpu_ms_per_audio_s=0.696 wall_ms=0.547 decoded=na frames=1 allocs=25 allocs_per_frame=25.000 bytes=734788 bytes_per_frame=734788.000 allocs_per_audio_s=31.746 bytes_per_audio_s=933064.127 peak_bytes=678256 live_delta_bytes=151200 alloc_limit=49 cpu_ratio=0.264 cpu_ratio_limit=0.558 cpu_start=9 cpu_end=9 freq_start_khz=4466575 freq_end_khz=4466575 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-encode-l8 audio_s=0.393750 cpu_ms=0.413 cpu_ms_per_audio_s=1.050 wall_ms=0.412 decoded=na frames=1 allocs=25 allocs_per_frame=25.000 bytes=421838 bytes_per_frame=421838.000 allocs_per_audio_s=63.492 bytes_per_audio_s=1071334.603 peak_bytes=370672 live_delta_bytes=75600 alloc_limit=49 cpu_ratio=0.398 cpu_ratio_limit=0.813 cpu_start=9 cpu_end=9 freq_start_khz=4466591 freq_end_khz=4466591 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-decode-l1 audio_s=1.365000 cpu_ms=2.680 cpu_ms_per_audio_s=1.963 wall_ms=2.678 decoded=1/1 frames=1 allocs=138 allocs_per_frame=138.000 bytes=2512452 bytes_per_frame=2512452.000 allocs_per_audio_s=101.099 bytes_per_audio_s=1840624.176 peak_bytes=627544 live_delta_bytes=56 alloc_limit=489 cpu_ratio=0.743 cpu_ratio_limit=1.477 cpu_start=9 cpu_end=9 freq_start_khz=4366713 freq_end_khz=4384190 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-decode-l4 audio_s=0.787500 cpu_ms=2.446 cpu_ms_per_audio_s=3.106 wall_ms=2.445 decoded=1/1 frames=1 allocs=137 allocs_per_frame=137.000 bytes=2365928 bytes_per_frame=2365928.000 allocs_per_audio_s=173.968 bytes_per_audio_s=3004353.016 peak_bytes=505048 live_delta_bytes=178 alloc_limit=393 cpu_ratio=1.176 cpu_ratio_limit=2.476 cpu_start=9 cpu_end=9 freq_start_khz=4441616 freq_end_khz=4466583 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-decode-l8 audio_s=0.393750 cpu_ms=2.705 cpu_ms_per_audio_s=6.869 wall_ms=2.703 decoded=1/1 frames=1 allocs=137 allocs_per_frame=137.000 bytes=2267800 bytes_per_frame=2267800.000 allocs_per_audio_s=347.937 bytes_per_audio_s=5759492.063 peak_bytes=421528 live_delta_bytes=158 alloc_limit=321 cpu_ratio=2.601 cpu_ratio_limit=4.934 cpu_start=9 cpu_end=9 freq_start_khz=4428080 freq_end_khz=4329268 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-encode-l6-8cw audio_s=2.520000 cpu_ms=3.891 cpu_ms_per_audio_s=1.544 wall_ms=3.890 decoded=na frames=1 allocs=121 allocs_per_frame=121.000 bytes=2614592 bytes_per_frame=2614592.000 allocs_per_audio_s=48.016 bytes_per_audio_s=1037536.508 peak_bytes=2032144 live_delta_bytes=483840 alloc_limit=241 cpu_ratio=0.585 cpu_ratio_limit=1.206 cpu_start=9 cpu_end=9 freq_start_khz=4466561 freq_end_khz=4466564 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-decode-l6-8cw audio_s=2.520000 cpu_ms=4.216 cpu_ms_per_audio_s=1.673 wall_ms=4.215 decoded=1/1 frames=1 allocs=235 allocs_per_frame=235.000 bytes=5197371 bytes_per_frame=5197371.000 allocs_per_audio_s=93.254 bytes_per_audio_s=2062448.810 peak_bytes=912179 live_delta_bytes=936 alloc_limit=865 cpu_ratio=0.634 cpu_ratio_limit=1.246 cpu_start=9 cpu_end=9 freq_start_khz=4322317 freq_end_khz=4410389 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
vhf-encode-l5 audio_s=0.255000 cpu_ms=0.341 cpu_ms_per_audio_s=1.338 wall_ms=0.340 decoded=na frames=1 allocs=22 allocs_per_frame=22.000 bytes=205962 bytes_per_frame=205962.000 allocs_per_audio_s=86.275 bytes_per_audio_s=807694.118 peak_bytes=152208 live_delta_bytes=48960 alloc_limit=43 cpu_ratio=0.507 cpu_ratio_limit=1.007 cpu_start=9 cpu_end=9 freq_start_khz=4391669 freq_end_khz=4391669 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
vhf-encode-l9 audio_s=0.191250 cpu_ms=0.326 cpu_ms_per_audio_s=1.703 wall_ms=0.325 decoded=na frames=1 allocs=22 allocs_per_frame=22.000 bytes=164422 bytes_per_frame=164422.000 allocs_per_audio_s=115.033 bytes_per_audio_s=859722.876 peak_bytes=112896 live_delta_bytes=36720 alloc_limit=43 cpu_ratio=0.645 cpu_ratio_limit=1.291 cpu_start=9 cpu_end=9 freq_start_khz=4413297 freq_end_khz=4413297 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
vhf-decode-l5 audio_s=0.255000 cpu_ms=2.218 cpu_ms_per_audio_s=8.698 wall_ms=2.217 decoded=1/1 frames=1 allocs=135 allocs_per_frame=135.000 bytes=1681576 bytes_per_frame=1681576.000 allocs_per_audio_s=529.412 bytes_per_audio_s=6594415.686 peak_bytes=350968 live_delta_bytes=158 alloc_limit=331 cpu_ratio=3.293 cpu_ratio_limit=6.517 cpu_start=9 cpu_end=9 freq_start_khz=4367351 freq_end_khz=4366747 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
vhf-decode-l9 audio_s=0.191250 cpu_ms=2.798 cpu_ms_per_audio_s=14.628 wall_ms=2.796 decoded=1/1 frames=1 allocs=154 allocs_per_frame=154.000 bytes=1679160 bytes_per_frame=1679160.000 allocs_per_audio_s=805.229 bytes_per_audio_s=8779921.569 peak_bytes=358392 live_delta_bytes=11366 alloc_limit=307 cpu_ratio=5.538 cpu_ratio_limit=10.858 cpu_start=9 cpu_end=9 freq_start_khz=4341767 freq_end_khz=4365135 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
vhf-decode-l9-8cw audio_s=0.637500 cpu_ms=3.160 cpu_ms_per_audio_s=4.957 wall_ms=3.158 decoded=1/1 frames=1 allocs=233 allocs_per_frame=233.000 bytes=4224266 bytes_per_frame=4224266.000 allocs_per_audio_s=365.490 bytes_per_audio_s=6626299.608 peak_bytes=413642 live_delta_bytes=1584 alloc_limit=647 cpu_ratio=1.877 cpu_ratio_limit=3.628 cpu_start=9 cpu_end=9 freq_start_khz=4366743 freq_end_khz=4371585 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-encode-l4-short-cp audio_s=0.690000 cpu_ms=0.540 cpu_ms_per_audio_s=0.783 wall_ms=0.539 decoded=na frames=1 allocs=25 allocs_per_frame=25.000 bytes=659908 bytes_per_frame=659908.000 allocs_per_audio_s=36.232 bytes_per_audio_s=956388.406 peak_bytes=603376 live_delta_bytes=132480 alloc_limit=49 cpu_ratio=0.296 cpu_ratio_limit=0.590 cpu_start=9 cpu_end=9 freq_start_khz=4372077 freq_end_khz=4385710 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-decode-l4-short-cp audio_s=0.690000 cpu_ms=2.495 cpu_ms_per_audio_s=3.616 wall_ms=2.494 decoded=1/1 frames=1 allocs=137 allocs_per_frame=137.000 bytes=2003016 bytes_per_frame=2003016.000 allocs_per_audio_s=198.551 bytes_per_audio_s=2902921.739 peak_bytes=486328 live_delta_bytes=178 alloc_limit=393 cpu_ratio=1.369 cpu_ratio_limit=2.692 cpu_start=9 cpu_end=9 freq_start_khz=4359759 freq_end_khz=4404473 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-decode-l4-watterson audio_s=0.812500 cpu_ms=2.768 cpu_ms_per_audio_s=3.407 wall_ms=2.767 decoded=1/1 frames=1 allocs=199 allocs_per_frame=199.000 bytes=2431008 bytes_per_frame=2431008.000 allocs_per_audio_s=244.923 bytes_per_audio_s=2992009.846 peak_bytes=546032 live_delta_bytes=35834 alloc_limit=397 cpu_ratio=1.290 cpu_ratio_limit=2.614 cpu_start=8 cpu_end=8 freq_start_khz=4407283 freq_end_khz=4441586 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-decode-l4-awgn audio_s=0.812500 cpu_ms=2.426 cpu_ms_per_audio_s=2.986 wall_ms=2.425 decoded=1/1 frames=1 allocs=137 allocs_per_frame=137.000 bytes=2372184 bytes_per_frame=2372184.000 allocs_per_audio_s=168.615 bytes_per_audio_s=2919611.077 peak_bytes=510376 live_delta_bytes=178 alloc_limit=397 cpu_ratio=1.131 cpu_ratio_limit=2.243 cpu_start=20 cpu_end=20 freq_start_khz=4366737 freq_end_khz=4379150 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-decode-l6-watterson audio_s=0.703750 cpu_ms=11.241 cpu_ms_per_audio_s=15.973 wall_ms=11.239 decoded=1/1 frames=1 allocs=375 allocs_per_frame=375.000 bytes=3126510 bytes_per_frame=3126510.000 allocs_per_audio_s=532.860 bytes_per_audio_s=4442642.984 peak_bytes=532240 live_delta_bytes=117 alloc_limit=823 cpu_ratio=6.048 cpu_ratio_limit=11.991 cpu_start=20 cpu_end=20 freq_start_khz=4344453 freq_end_khz=4438934 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-decode-l6-awgn audio_s=0.703750 cpu_ms=3.180 cpu_ms_per_audio_s=4.519 wall_ms=3.178 decoded=1/1 frames=1 allocs=144 allocs_per_frame=144.000 bytes=2513702 bytes_per_frame=2513702.000 allocs_per_audio_s=204.618 bytes_per_audio_s=3571867.851 peak_bytes=483688 live_delta_bytes=117 alloc_limit=361 cpu_ratio=1.711 cpu_ratio_limit=3.415 cpu_start=20 cpu_end=20 freq_start_khz=4441613 freq_end_khz=4466592 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-stream-idle audio_s=10.000000 cpu_ms=7.432 cpu_ms_per_audio_s=0.743 wall_ms=7.429 decoded=0/0 frames=0 allocs=3000 allocs_per_frame=na bytes=6498000 bytes_per_frame=na allocs_per_audio_s=300.000 bytes_per_audio_s=649800.000 peak_bytes=9604 live_delta_bytes=0 alloc_limit=5999 cpu_ratio=0.281 cpu_ratio_limit=0.586 cpu_start=20 cpu_end=20 freq_start_khz=4441561 freq_end_khz=4469119 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
vhf-stream-idle audio_s=10.000000 cpu_ms=12.853 cpu_ms_per_audio_s=1.285 wall_ms=12.849 decoded=0/0 frames=0 allocs=1500 allocs_per_frame=na bytes=6016000 bytes_per_frame=na allocs_per_audio_s=150.000 bytes_per_audio_s=601600.000 peak_bytes=12032 live_delta_bytes=0 alloc_limit=2999 cpu_ratio=0.487 cpu_ratio_limit=0.990 cpu_start=20 cpu_end=20 freq_start_khz=4381179 freq_end_khz=4441625 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
hf-stream-l4 audio_s=4.800000 cpu_ms=11.311 cpu_ms_per_audio_s=2.357 wall_ms=11.302 decoded=1/1 frames=1 allocs=1919 allocs_per_frame=1919.000 bytes=10289528 bytes_per_frame=10289528.000 allocs_per_audio_s=399.792 bytes_per_audio_s=2143651.667 peak_bytes=691456 live_delta_bytes=35610 alloc_limit=3837 cpu_ratio=0.892 cpu_ratio_limit=1.746 cpu_start=20 cpu_end=20 freq_start_khz=4366746 freq_end_khz=4416627 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
vhf-stream-l9 audio_s=4.200000 cpu_ms=12.429 cpu_ms_per_audio_s=2.959 wall_ms=12.426 decoded=1/1 frames=1 allocs=1060 allocs_per_frame=1060.000 bytes=7203016 bytes_per_frame=7203016.000 allocs_per_audio_s=252.381 bytes_per_audio_s=1715003.810 peak_bytes=395112 live_delta_bytes=11590 alloc_limit=2119 cpu_ratio=1.120 cpu_ratio_limit=2.344 cpu_start=20 cpu_end=20 freq_start_khz=4416668 freq_end_khz=4416640 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
floor-idle audio_s=10.000000 cpu_ms=15.205 cpu_ms_per_audio_s=1.520 wall_ms=15.202 decoded=0/0 frames=0 allocs=0 allocs_per_frame=na bytes=0 bytes_per_frame=na allocs_per_audio_s=0.000 bytes_per_audio_s=0.000 peak_bytes=0 live_delta_bytes=0 alloc_limit=0 cpu_ratio=0.576 cpu_ratio_limit=1.102 cpu_start=20 cpu_end=20 freq_start_khz=4444936 freq_end_khz=4416658 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
busy-idle audio_s=10.000000 cpu_ms=4.243 cpu_ms_per_audio_s=0.424 wall_ms=4.241 decoded=na frames=0 allocs=0 allocs_per_frame=na bytes=0 bytes_per_frame=na allocs_per_audio_s=0.000 bytes_per_audio_s=0.000 peak_bytes=0 live_delta_bytes=0 alloc_limit=0 cpu_ratio=0.161 cpu_ratio_limit=0.323 cpu_start=20 cpu_end=20 freq_start_khz=4390070 freq_end_khz=4366050 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
afsk-rx-idle audio_s=10.000000 cpu_ms=89.692 cpu_ms_per_audio_s=8.969 wall_ms=89.690 decoded=0/0 frames=0 allocs=13 allocs_per_frame=na bytes=567 bytes_per_frame=na allocs_per_audio_s=1.300 bytes_per_audio_s=56.700 peak_bytes=266 live_delta_bytes=256 alloc_limit=25 cpu_ratio=3.396 cpu_ratio_limit=7.010 cpu_start=20 cpu_end=20 freq_start_khz=4491508 freq_end_khz=4491502 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
afsk-rx-gaps audio_s=9.242500 cpu_ms=82.112 cpu_ms_per_audio_s=8.884 wall_ms=82.110 decoded=8/8 frames=8 allocs=273 allocs_per_frame=34.125 bytes=441178 bytes_per_frame=55147.250 allocs_per_audio_s=29.537 bytes_per_audio_s=47733.622 peak_bytes=216304 live_delta_bytes=215916 alloc_limit=545 cpu_ratio=3.364 cpu_ratio_limit=6.647 cpu_start=20 cpu_end=20 freq_start_khz=4346206 freq_end_khz=4457423 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
afsk-rx-back-to-back audio_s=7.842500 cpu_ms=70.484 cpu_ms_per_audio_s=8.987 wall_ms=70.482 decoded=8/8 frames=8 allocs=277 allocs_per_frame=34.625 bytes=441698 bytes_per_frame=55212.250 allocs_per_audio_s=35.320 bytes_per_audio_s=56321.071 peak_bytes=216404 live_delta_bytes=216016 alloc_limit=553 cpu_ratio=3.403 cpu_ratio_limit=6.874 cpu_start=20 cpu_end=20 freq_start_khz=4366744 freq_end_khz=4366737 governor=schedutil load1_start=26.20 load1_end=26.20 cgroup_throttled_delta=0
afsk-il2p-rx audio_s=9.813333 cpu_ms=101.397 cpu_ms_per_audio_s=10.333 wall_ms=101.395 decoded=8/8 frames=8 allocs=571 allocs_per_frame=71.375 bytes=449671 bytes_per_frame=56208.875 allocs_per_audio_s=58.186 bytes_per_audio_s=45822.452 peak_bytes=217445 live_delta_bytes=216674 alloc_limit=1141 cpu_ratio=3.912 cpu_ratio_limit=7.554 cpu_start=20 cpu_end=20 freq_start_khz=4344795 freq_end_khz=4416631 governor=schedutil load1_start=25.46 load1_end=25.46 cgroup_throttled_delta=0
afsk-tx audio_s=0.929167 cpu_ms=0.190 cpu_ms_per_audio_s=0.204 wall_ms=0.189 decoded=na frames=1 allocs=14 allocs_per_frame=14.000 bytes=185596 bytes_per_frame=185596.000 allocs_per_audio_s=15.067 bytes_per_audio_s=199744.574 peak_bytes=183481 live_delta_bytes=178400 alloc_limit=27 cpu_ratio=0.077 cpu_ratio_limit=0.154 cpu_start=3 cpu_end=3 freq_start_khz=4416641 freq_end_khz=4416641 governor=schedutil load1_start=25.46 load1_end=25.46 cgroup_throttled_delta=0
resample-capture audio_s=10.000000 cpu_ms=4.372 cpu_ms_per_audio_s=0.437 wall_ms=4.368 decoded=na frames=0 allocs=0 allocs_per_frame=na bytes=0 bytes_per_frame=na allocs_per_audio_s=0.000 bytes_per_audio_s=0.000 peak_bytes=0 live_delta_bytes=0 alloc_limit=0 cpu_ratio=0.166 cpu_ratio_limit=0.242 cpu_start=3 cpu_end=3 freq_start_khz=4341801 freq_end_khz=4391768 governor=schedutil load1_start=25.46 load1_end=25.46 cgroup_throttled_delta=0
resample-playback audio_s=10.000000 cpu_ms=3.232 cpu_ms_per_audio_s=0.323 wall_ms=3.228 decoded=na frames=0 allocs=0 allocs_per_frame=na bytes=0 bytes_per_frame=na allocs_per_audio_s=0.000 bytes_per_audio_s=0.000 peak_bytes=0 live_delta_bytes=0 alloc_limit=0 cpu_ratio=0.122 cpu_ratio_limit=0.244 cpu_start=3 cpu_end=3 freq_start_khz=4417571 freq_end_khz=4466573 governor=schedutil load1_start=25.46 load1_end=25.46 cgroup_throttled_delta=0
level-meter audio_s=10.000000 cpu_ms=0.575 cpu_ms_per_audio_s=0.057 wall_ms=0.573 decoded=na frames=0 allocs=0 allocs_per_frame=na bytes=0 bytes_per_frame=na allocs_per_audio_s=0.000 bytes_per_audio_s=0.000 peak_bytes=0 live_delta_bytes=0 alloc_limit=0 cpu_ratio=0.022 cpu_ratio_limit=0.042 cpu_start=3 cpu_end=3 freq_start_khz=4366718 freq_end_khz=4366731 governor=schedutil load1_start=25.46 load1_end=25.46 cgroup_throttled_delta=0
websocket-spectrum audio_s=10.000000 cpu_ms=1.605 cpu_ms_per_audio_s=0.160 wall_ms=1.602 decoded=na frames=0 allocs=80 allocs_per_frame=na bytes=675840 bytes_per_frame=na allocs_per_audio_s=8.000 bytes_per_audio_s=67584.000 peak_bytes=16896 live_delta_bytes=0 alloc_limit=159 cpu_ratio=0.061 cpu_ratio_limit=0.107 cpu_start=3 cpu_end=3 freq_start_khz=4441590 freq_end_khz=4441651 governor=schedutil load1_start=25.46 load1_end=25.46 cgroup_throttled_delta=0
link-idle-floor-on audio_s=10.000000 cpu_ms=31.354 cpu_ms_per_audio_s=3.135 wall_ms=31.350 decoded=0/0 frames=0 allocs=3000 allocs_per_frame=na bytes=6498000 bytes_per_frame=na allocs_per_audio_s=300.000 bytes_per_audio_s=649800.000 peak_bytes=9604 live_delta_bytes=0 alloc_limit=5999 cpu_ratio=1.187 cpu_ratio_limit=2.237 cpu_start=3 cpu_end=3 freq_start_khz=4309959 freq_end_khz=4416684 governor=schedutil load1_start=25.46 load1_end=25.46 cgroup_throttled_delta=0
link-idle-floor-off audio_s=10.000000 cpu_ms=13.009 cpu_ms_per_audio_s=1.301 wall_ms=13.000 decoded=0/0 frames=0 allocs=3000 allocs_per_frame=na bytes=6498000 bytes_per_frame=na allocs_per_audio_s=300.000 bytes_per_audio_s=649800.000 peak_bytes=9604 live_delta_bytes=0 alloc_limit=5999 cpu_ratio=0.493 cpu_ratio_limit=0.896 cpu_start=3 cpu_end=3 freq_start_khz=4366780 freq_end_khz=4366703 governor=schedutil load1_start=25.46 load1_end=25.46 cgroup_throttled_delta=0
link-session-l4 audio_s=35.420000 cpu_ms=470.652 cpu_ms_per_audio_s=13.288 wall_ms=470.729 decoded=na frames=0 allocs=45282 allocs_per_frame=na bytes=390915438 bytes_per_frame=na allocs_per_audio_s=1278.430 bytes_per_audio_s=11036573.631 peak_bytes=3504542 live_delta_bytes=740373 alloc_limit=90563 cpu_ratio=5.031 cpu_ratio_limit=9.569 cpu_start=3 cpu_end=3 freq_start_khz=4339545 freq_end_khz=4366729 governor=schedutil load1_start=25.46 load1_end=25.46 cgroup_throttled_delta=0
engine-construction audio_s=na cpu_ms=7.441 cpu_ms_per_audio_s=na wall_ms=7.438 decoded=na frames=1 allocs=690 allocs_per_frame=690.000 bytes=7439988 bytes_per_frame=7439988.000 allocs_per_audio_s=na bytes_per_audio_s=na peak_bytes=2418072 live_delta_bytes=2296080 alloc_limit=1379 cpu_ratio=2.818 cpu_ratio_limit=5.807 cpu_start=3 cpu_end=3 freq_start_khz=4437507 freq_end_khz=4426113 governor=schedutil load1_start=25.46 load1_end=25.46 cgroup_throttled_delta=0
```

### Historical Pi figures at `eb4f0ae` (from the ticket, not reproduced)

These were measured with a throwaway single-threaded driver before COP-284 to
COP-290 landed, on a different stream layout and push size. They are a
"before" column only; do not read a speedup from them against the cloud rows.

| workload | CPU / real time | allocations | bytes allocated |
| -- | -- | -- | -- |
| encode L1 / L4 / L8 | 7.8% / 7.8% / 8.0% | 610 / 367 / 201 per frame | 3.0 / 1.7 / 0.9 MB |
| decode L1 / L4 / L8, clean | 10.7% / 12.2% / 16.0% | 5828 / 3138 / 1299 per frame | 5.2 / 3.5 / 2.5 MB |
| encode / decode L6, 8 codewords | 8.1% / 9.9% | 1191 / 11 298 | 6.2 / 10.8 MB |
| streaming, idle noise | 0.57% | 250 per s | 434 KB per s |
| streaming, one L4 frame in 4.8 s | 3.5% | 4714 | 6.3 MB |
| floor receiver, idle | 32.5% | 24 per s | 4.7 MB per s |
| busy detector, idle | 1.36% | 1950 per s | 3.3 MB per s |
| AFSK 1200 receive | 3.3% | about 1 per s | negligible |
| AFSK 1200 transmit | 0.09% | 14 per frame | 0.2 MB |
| engine construction | 121 ms | 1073 | 7.0 MB |

Live heap after construction was 1.8-2.0 MB and 3-6 MB after the first decode
(10 MB after an 8-codeword frame). Peak transient per decode was 0.5-2.5 MB.

The 2026-12-23 follow-up added (`eb4f0ae`, full clock, single-threaded driver
unless it says "process"):

| workload | Pi 4 | Pi 5 | allocations |
| -- | -- | -- | -- |
| VHF encode, level 5 / level 9 | 0.78% / 0.99% of real time | 0.47% / 0.60% | 177 / 141 per frame |
| VHF decode, level 5 / level 9, clean | 4.1% / 6.3% | 2.2% / 3.4% | 1492 / 918 per frame |
| VHF decode, level 9, 8 codewords | 3.2% | 1.7% | 5019 |
| VHF streaming idle / one level 9 frame in 4.2 s | 0.96% / 1.6% | 0.55% / 0.86% | 150 per s |
| HF level 4, short prefix: encode / decode | 7.7% / 10.5% | 5.1% / 6.8% | 367 / 3131 |
| HF level 4 decode, Watterson moderate, 15 dB in 3 kHz | n/a | 69.8 ms per frame (AWGN 64.2 ms) | 3870 |
| HF level 6 decode, Watterson moderate, 10 dB | n/a | 55.6 ms (AWGN 45.1 ms) | 2105 |
| resampler 44.1 to 48 kHz capture / 48 to 44.1 kHz playback | 0.46% / 0.42% | 0.16% / 0.15% | 139 / 50 per s |
| AFSK 1200 receive: noise / 8 frames with gaps / back to back | 3.3% / 3.9% / 3.3% | 1.3-1.5% / 1.3% / 1.3% | about 11 per s |
| AFSK 1200 plus IL2P receiver, as the TNC runs them | 3.7-3.9% | 1.6-1.7% | |
| level meter / WebSocket spectrum at 4 per second | 0.034% / 0.38% | 0.016% / 0.105% | 10 / 52 per s |
| library link, listening, robust floor on / off | n/a / 0.60% | 19.6% / 0.31% | |
| library link session, 2000 bytes at level 4, both stations, floor off | n/a | 16% of real time, 38 s | 169 617 |
| `coppad` process, idle | 47% (one other core busy) to 64-69% (three busy) | 24.3% | |
| `coppad` process, 3000-byte `HF_STANDARD` session | 70% | 28.2% | |
| `coppad --tnc` process, idle | 5.6% at full clock, 12.6% on a quiet board | 4.45% | |

Pi 4 and Pi 5 figures at this tree: unmeasured. No board was available; the
same command runs on aarch64 and prints the board's `scaling_cur_freq` and
governor next to every row.

### Process mode, cloud x86-64, release

The bench launches the release daemon and CLI over the userspace ALSA
file-PCM cable. Idle cases use seeded -26 dBFS noise, a five-second warm-up,
and a 20-second measurement window. The clean HF standard session measures
from dial through delivery and checks all 3,000 bytes. Each station's window
starts just before its start counters and ends just after its end counters.
Its `audio_s` counts the 20 ms blocks the cable wrote to that station's
capture in that window. A case fails if the cable dropped a capture block in
the window, which means the receiver fell a 64 KiB pipe buffer (about 0.34 s)
behind, or if the audio covers less than 90% of the station's wall window. A
stall that starts in the last 0.34 s is not caught.

The output below predates those checks and the per-station windows. A rerun
with them on the same host class (load 20-24, bench binary built with the dev
profile, release children) passed all three cases with `audio_s` within
0.02 s of `wall_s`.

```sh
cargo build --release -p coppa-daemon -p coppa-cli --features cpal-backend,kiss-tnc
cargo run --release -p coppa-bench --features cpal-backend -- efficiency process \
  --coppad target/release/coppad --coppa target/release/coppa
```

```text
efficiency-process arch=x86_64 clock=proc audio=alsa-file-pcm
coppad-idle station=A wall_s=20.093 audio_s=20.100 cpu_ms=350.000 cpu_ms_per_audio_s=17.413 kernel_ms=40.000 voluntary_switches=8276 voluntary_switches_per_wall_s=411.882 threads_matched=12 threads_seen=12 threads_unread_max=0 switch_threads=12 delivered_bytes=0 allocs=na bytes=na peak_bytes=na freq_min_khz=2200000 freq_max_khz=4516623 governor=schedutil load1_start=24.960 load1_end=22.150 cgroup_throttled_delta=0
coppad-idle station=A tid=19478 name=coppad cpu_ms=78.424 voluntary_switches=2050
coppad-idle station=A tid=19479 name=tokio-rt-worker cpu_ms=28.826 voluntary_switches=1998
coppad-idle station=A tid=19480 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
coppad-idle station=A tid=19481 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
coppad-idle station=A tid=19482 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
coppad-idle station=A tid=19483 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
coppad-idle station=A tid=19484 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
coppad-idle station=A tid=19485 name=tokio-rt-worker cpu_ms=22.045 voluntary_switches=1005
coppad-idle station=A tid=19486 name=cpal_alsa_in cpu_ms=42.034 voluntary_switches=1005
coppad-idle station=A tid=19487 name=tokio-rt-worker cpu_ms=4.046 voluntary_switches=200
coppad-idle station=A tid=19488 name=cpal_alsa_out cpu_ms=50.862 voluntary_switches=1013
coppad-idle station=A tid=19489 name=tokio-rt-worker cpu_ms=123.788 voluntary_switches=1005
coppad-session station=A wall_s=50.920 audio_s=50.920 cpu_ms=1380.000 cpu_ms_per_audio_s=27.101 kernel_ms=400.000 voluntary_switches=46778 voluntary_switches_per_wall_s=918.664 threads_matched=12 threads_seen=13 threads_unread_max=0 switch_threads=12 delivered_bytes=3000 allocs=na bytes=na peak_bytes=na freq_min_khz=2200000 freq_max_khz=4495486 governor=schedutil load1_start=22.150 load1_end=19.500 cgroup_throttled_delta=0
coppad-session station=A tid=19525 name=coppad cpu_ms=190.352 voluntary_switches=5145
coppad-session station=A tid=19526 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
coppad-session station=A tid=19527 name=tokio-rt-worker cpu_ms=95.102 voluntary_switches=5295
coppad-session station=A tid=19528 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
coppad-session station=A tid=19529 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
coppad-session station=A tid=19530 name=tokio-rt-worker cpu_ms=100.853 voluntary_switches=5554
coppad-session station=A tid=19531 name=tokio-rt-worker cpu_ms=67.747 voluntary_switches=3985
coppad-session station=A tid=19532 name=tokio-rt-worker cpu_ms=56.025 voluntary_switches=2546
coppad-session station=A tid=19533 name=cpal_alsa_in cpu_ms=104.557 voluntary_switches=2546
coppad-session station=A tid=19534 name=tokio-rt-worker cpu_ms=177.755 voluntary_switches=17680
coppad-session station=A tid=19535 name=cpal_alsa_out cpu_ms=137.857 voluntary_switches=2633
coppad-session station=A tid=19536 name=tokio-rt-worker cpu_ms=235.806 voluntary_switches=1394
coppad-session station=B wall_s=50.920 audio_s=50.920 cpu_ms=1090.000 cpu_ms_per_audio_s=21.406 kernel_ms=170.000 voluntary_switches=25933 voluntary_switches_per_wall_s=509.293 threads_matched=12 threads_seen=12 threads_unread_max=0 switch_threads=12 delivered_bytes=3000 allocs=na bytes=na peak_bytes=na freq_min_khz=2200000 freq_max_khz=4495486 governor=schedutil load1_start=22.150 load1_end=19.500 cgroup_throttled_delta=0
coppad-session station=B tid=19537 name=coppad cpu_ms=207.557 voluntary_switches=5120
coppad-session station=B tid=19538 name=tokio-rt-worker cpu_ms=29.250 voluntary_switches=1597
coppad-session station=B tid=19539 name=tokio-rt-worker cpu_ms=23.777 voluntary_switches=1451
coppad-session station=B tid=19540 name=tokio-rt-worker cpu_ms=58.218 voluntary_switches=3798
coppad-session station=B tid=19541 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
coppad-session station=B tid=19542 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
coppad-session station=B tid=19543 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
coppad-session station=B tid=19544 name=tokio-rt-worker cpu_ms=58.002 voluntary_switches=2549
coppad-session station=B tid=19545 name=cpal_alsa_in cpu_ms=114.055 voluntary_switches=2546
coppad-session station=B tid=19546 name=tokio-rt-worker cpu_ms=39.585 voluntary_switches=3772
coppad-session station=B tid=19547 name=cpal_alsa_out cpu_ms=120.125 voluntary_switches=2651
coppad-session station=B tid=19548 name=tokio-rt-worker cpu_ms=437.600 voluntary_switches=2449
tnc-idle station=A wall_s=20.022 audio_s=20.020 cpu_ms=420.000 cpu_ms_per_audio_s=20.979 kernel_ms=110.000 voluntary_switches=4205 voluntary_switches_per_wall_s=210.024 threads_matched=12 threads_seen=12 threads_unread_max=0 switch_threads=12 delivered_bytes=0 allocs=na bytes=na peak_bytes=na freq_min_khz=2200000 freq_max_khz=4516464 governor=schedutil load1_start=19.540 load1_end=18.520 cgroup_throttled_delta=0
tnc-idle station=A tid=19620 name=coppa cpu_ms=0.000 voluntary_switches=0
tnc-idle station=A tid=19621 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
tnc-idle station=A tid=19622 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
tnc-idle station=A tid=19623 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
tnc-idle station=A tid=19624 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
tnc-idle station=A tid=19625 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
tnc-idle station=A tid=19626 name=tokio-rt-worker cpu_ms=0.000 voluntary_switches=0
tnc-idle station=A tid=19627 name=tokio-rt-worker cpu_ms=297.573 voluntary_switches=1001
tnc-idle station=A tid=19628 name=tokio-rt-worker cpu_ms=20.992 voluntary_switches=1001
tnc-idle station=A tid=19629 name=cpal_alsa_in cpu_ms=42.399 voluntary_switches=1001
tnc-idle station=A tid=19630 name=tokio-rt-worker cpu_ms=2.991 voluntary_switches=200
tnc-idle station=A tid=19631 name=cpal_alsa_out cpu_ms=51.525 voluntary_switches=1002
```

### Line-level attribution

With fat LTO the receive path inlines into one symbol. Build with symbols and
profile one row:

```text
CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_DEBUG=1 cargo build --release -p coppa-bench
perf record -g -- target/release/coppa-bench efficiency --workload hf-decode-l6-watterson
perf report --sort srcline
```

Keep baseline runs on the standard release profile. `perf` needs
`perf_event_paranoid` to allow user profiling. The container had no
`perf` executable and reported `perf_event_paranoid=4`.
