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

- Tree: `0329926` plus this change. Host: shared cloud container, AMD Ryzen 9
  5950X (32 threads), Linux, `schedutil` governor, load average 13-22 during
  the runs. Rust 1.98.0. Workspace release profile (fat LTO, one codegen unit).
- Command: `cargo run --release -p coppa-bench -- efficiency` (15 measured
  repetitions per per-frame row after one warm call; the fastest CPU sample is
  shown with its own counters).
- Fixtures: HF rows use `CoppaProfile::hf_standard()`, VHF rows
  `vhf_wide()`, short-CP rows `hf_standard_short_cp()`, each with the maximum
  payload of one codeword (eight for the `-8cw` rows), payload byte
  `i * 37 + 11`. Decodes are clean except `hf-decode-l6-8cw`, which adds 20 dB
  AWGN (seed 99, clean-reference power rule), and each must return the
  payload on the first LDPC pass (`turbo_attempts` unchanged), with
  `harq_evict` between windows.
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
  `afsk-tx` modulates one such frame.
- `engine-construction` times `CoppaCore::new()`; the drop is outside the
  window.
- Allocation ceilings are the largest event count over each row's windows,
  recorded with `efficiency_record_baselines` under the default `test`
  profile, `--profile ci` and `--release`. The test and ci counts matched on
  every row. CPU ceilings are twice the median of three release runs of the
  CPU ratio (CPU ms per audio second over the CPU ms of a fixed 2,000,000-step
  calibration loop, which took 2.59-2.66 ms here).

### Results, cloud x86-64, release

CPU is CPU time as a share of one core in real time (CPU ms per audio second
divided by 10). Allocations and bytes are per frame, or per second for idle
rows. The ratio column is this run's CPU ratio and its ceiling.

| workload | audio s | CPU | decoded | allocations | bytes | peak transient | alloc limit (release) | CPU ratio / limit |
|---|---|---|---|---|---|---|---|---|
| `hf-encode-l1` | 1.365000 | 0.080% | na | 25 | 1.19 MB | 1.13 MB | 49 | 0.310 / 0.616 |
| `hf-encode-l4` | 0.787500 | 0.071% | na | 25 | 0.73 MB | 0.68 MB | 49 | 0.276 / 0.558 |
| `hf-encode-l8` | 0.393750 | 0.108% | na | 25 | 0.42 MB | 0.37 MB | 49 | 0.418 / 0.813 |
| `hf-decode-l1` | 1.365000 | 0.191% | 1/1 | 138 | 2.51 MB | 0.63 MB | 489 | 0.739 / 1.477 |
| `hf-decode-l4` | 0.787500 | 0.324% | 1/1 | 137 | 2.37 MB | 0.51 MB | 393 | 1.250 / 2.476 |
| `hf-decode-l8` | 0.393750 | 0.656% | 1/1 | 137 | 2.27 MB | 0.42 MB | 321 | 2.533 / 4.934 |
| `hf-encode-l6-8cw` | 2.520000 | 0.166% | na | 121 | 2.61 MB | 2.03 MB | 241 | 0.640 / 1.206 |
| `hf-decode-l6-8cw` | 2.520000 | 0.165% | 1/1 | 235 | 5.20 MB | 0.91 MB | 865 | 0.637 / 1.246 |
| `vhf-encode-l5` | 0.255000 | 0.140% | na | 22 | 0.21 MB | 0.15 MB | 43 | 0.542 / 1.007 |
| `vhf-encode-l9` | 0.191250 | 0.175% | na | 22 | 0.16 MB | 0.11 MB | 43 | 0.677 / 1.291 |
| `vhf-decode-l5` | 0.255000 | 0.886% | 1/1 | 135 | 1.68 MB | 0.35 MB | 331 | 3.419 / 6.517 |
| `vhf-decode-l9` | 0.191250 | 1.460% | 1/1 | 135 | 1.66 MB | 0.35 MB | 307 | 5.636 / 10.858 |
| `vhf-decode-l9-8cw` | 0.637500 | 0.490% | 1/1 | 233 | 4.22 MB | 0.41 MB | 647 | 1.892 / 3.628 |
| `hf-encode-l4-short-cp` | 0.690000 | 0.080% | na | 25 | 0.66 MB | 0.60 MB | 49 | 0.307 / 0.590 |
| `hf-decode-l4-short-cp` | 0.690000 | 0.360% | 1/1 | 137 | 2.00 MB | 0.49 MB | 393 | 1.391 / 2.692 |
| `hf-stream-idle` | 10.000000 | 0.087% | 0/0 | 300 per s | 0.65 MB per s | 0.01 MB | 5999 | 0.335 / 0.586 |
| `vhf-stream-idle` | 10.000000 | 0.138% | 0/0 | 150 per s | 0.60 MB per s | 0.01 MB | 2999 | 0.533 / 0.990 |
| `hf-stream-l4` | 4.800000 | 0.227% | 1/1 | 1919 | 10.29 MB | 0.69 MB | 3837 | 0.877 / 1.746 |
| `vhf-stream-l9` | 4.200000 | 0.320% | 1/1 | 1060 | 7.20 MB | 0.40 MB | 2119 | 1.235 / 2.344 |
| `floor-idle` | 10.000000 | 0.162% | 0/0 | 0 per s | 0 B per s | 0.00 MB | 0 | 0.623 / 1.102 |
| `busy-idle` | 10.000000 | 0.052% | na | 0 per s | 0 B per s | 0.00 MB | 0 | 0.200 / 0.323 |
| `afsk-rx-idle` | 10.000000 | 0.929% | 0/0 | 1.300 per s | 57 B per s | 0.00 MB | 25 | 3.585 / 7.010 |
| `afsk-rx-gaps` | 9.242500 | 0.908% | 8/8 | 34.125 | 55147 B | 0.22 MB | 545 | 3.506 / 6.647 |
| `afsk-rx-back-to-back` | 7.842500 | 0.911% | 8/8 | 34.625 | 55212 B | 0.22 MB | 553 | 3.516 / 6.874 |
| `afsk-tx` | 0.929167 | 0.025% | na | 14 | 0.19 MB | 0.18 MB | 27 | 0.098 / 0.154 |
| `engine-construction` | na | 8.458 ms per construction | na | 690 | 7.44 MB | 2.42 MB | 1379 | 3.265 / 5.807 |

The report shows the counters of the fastest sample; the gate holds the
largest count over all windows. For a level 4 decode those differ: 137 events
in the fastest window here, 197 at most over 15 windows in release and 253 in
the `test` profile, where the sync detector's debug-only comparator runs.
`efficiency_cpu_within_ceilings` passed on this host with every row under its
limit.

Raw output:

```text
efficiency profile=release arch=x86_64 clock=thread_cpu calibration_ms=2.591
hf-encode-l1 audio_s=1.365000 cpu_ms=1.095 cpu_ms_per_audio_s=0.802 wall_ms=1.094 decoded=na frames=1 allocs=25 allocs_per_frame=25.000 bytes=1192766 bytes_per_frame=1192766.000 allocs_per_audio_s=18.315 bytes_per_audio_s=873821.245 peak_bytes=1129552 live_delta_bytes=262080 alloc_limit=49 cpu_ratio=0.310 cpu_ratio_limit=0.616 cpu_start=14 cpu_end=14 freq_start_khz=4491597 freq_end_khz=4491538 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
hf-encode-l4 audio_s=0.787500 cpu_ms=0.563 cpu_ms_per_audio_s=0.715 wall_ms=0.562 decoded=na frames=1 allocs=25 allocs_per_frame=25.000 bytes=734788 bytes_per_frame=734788.000 allocs_per_audio_s=31.746 bytes_per_audio_s=933064.127 peak_bytes=678256 live_delta_bytes=151200 alloc_limit=49 cpu_ratio=0.276 cpu_ratio_limit=0.558 cpu_start=14 cpu_end=14 freq_start_khz=4421897 freq_end_khz=4421897 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
hf-encode-l8 audio_s=0.393750 cpu_ms=0.426 cpu_ms_per_audio_s=1.082 wall_ms=0.425 decoded=na frames=1 allocs=25 allocs_per_frame=25.000 bytes=421838 bytes_per_frame=421838.000 allocs_per_audio_s=63.492 bytes_per_audio_s=1071334.603 peak_bytes=370672 live_delta_bytes=75600 alloc_limit=49 cpu_ratio=0.418 cpu_ratio_limit=0.813 cpu_start=14 cpu_end=14 freq_start_khz=4416684 freq_end_khz=4416684 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
hf-decode-l1 audio_s=1.365000 cpu_ms=2.612 cpu_ms_per_audio_s=1.914 wall_ms=2.611 decoded=1/1 frames=1 allocs=138 allocs_per_frame=138.000 bytes=2512452 bytes_per_frame=2512452.000 allocs_per_audio_s=101.099 bytes_per_audio_s=1840624.176 peak_bytes=627544 live_delta_bytes=56 alloc_limit=489 cpu_ratio=0.739 cpu_ratio_limit=1.477 cpu_start=30 cpu_end=30 freq_start_khz=4416662 freq_end_khz=4438266 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
hf-decode-l4 audio_s=0.787500 cpu_ms=2.551 cpu_ms_per_audio_s=3.240 wall_ms=2.550 decoded=1/1 frames=1 allocs=137 allocs_per_frame=137.000 bytes=2365928 bytes_per_frame=2365928.000 allocs_per_audio_s=173.968 bytes_per_audio_s=3004353.016 peak_bytes=505048 live_delta_bytes=178 alloc_limit=393 cpu_ratio=1.250 cpu_ratio_limit=2.476 cpu_start=30 cpu_end=30 freq_start_khz=4317742 freq_end_khz=4341785 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
hf-decode-l8 audio_s=0.393750 cpu_ms=2.584 cpu_ms_per_audio_s=6.562 wall_ms=2.583 decoded=1/1 frames=1 allocs=137 allocs_per_frame=137.000 bytes=2267800 bytes_per_frame=2267800.000 allocs_per_audio_s=347.937 bytes_per_audio_s=5759492.063 peak_bytes=421528 live_delta_bytes=158 alloc_limit=321 cpu_ratio=2.533 cpu_ratio_limit=4.934 cpu_start=14 cpu_end=14 freq_start_khz=4289646 freq_end_khz=4316875 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
hf-encode-l6-8cw audio_s=2.520000 cpu_ms=4.178 cpu_ms_per_audio_s=1.658 wall_ms=4.177 decoded=na frames=1 allocs=121 allocs_per_frame=121.000 bytes=2614592 bytes_per_frame=2614592.000 allocs_per_audio_s=48.016 bytes_per_audio_s=1037536.508 peak_bytes=2032144 live_delta_bytes=483840 alloc_limit=241 cpu_ratio=0.640 cpu_ratio_limit=1.206 cpu_start=14 cpu_end=14 freq_start_khz=4291866 freq_end_khz=4341777 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
hf-decode-l6-8cw audio_s=2.520000 cpu_ms=4.159 cpu_ms_per_audio_s=1.651 wall_ms=4.158 decoded=1/1 frames=1 allocs=235 allocs_per_frame=235.000 bytes=5197371 bytes_per_frame=5197371.000 allocs_per_audio_s=93.254 bytes_per_audio_s=2062448.810 peak_bytes=912179 live_delta_bytes=936 alloc_limit=865 cpu_ratio=0.637 cpu_ratio_limit=1.246 cpu_start=30 cpu_end=30 freq_start_khz=4306694 freq_end_khz=4335853 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
vhf-encode-l5 audio_s=0.255000 cpu_ms=0.358 cpu_ms_per_audio_s=1.403 wall_ms=0.357 decoded=na frames=1 allocs=22 allocs_per_frame=22.000 bytes=205962 bytes_per_frame=205962.000 allocs_per_audio_s=86.275 bytes_per_audio_s=807694.118 peak_bytes=152208 live_delta_bytes=48960 alloc_limit=43 cpu_ratio=0.542 cpu_ratio_limit=1.007 cpu_start=14 cpu_end=14 freq_start_khz=4205602 freq_end_khz=4243790 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
vhf-encode-l9 audio_s=0.191250 cpu_ms=0.335 cpu_ms_per_audio_s=1.754 wall_ms=0.335 decoded=na frames=1 allocs=22 allocs_per_frame=22.000 bytes=164422 bytes_per_frame=164422.000 allocs_per_audio_s=115.033 bytes_per_audio_s=859722.876 peak_bytes=112896 live_delta_bytes=36720 alloc_limit=43 cpu_ratio=0.677 cpu_ratio_limit=1.291 cpu_start=14 cpu_end=14 freq_start_khz=4328033 freq_end_khz=4328033 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
vhf-decode-l5 audio_s=0.255000 cpu_ms=2.259 cpu_ms_per_audio_s=8.859 wall_ms=2.258 decoded=1/1 frames=1 allocs=135 allocs_per_frame=135.000 bytes=1681576 bytes_per_frame=1681576.000 allocs_per_audio_s=529.412 bytes_per_audio_s=6594415.686 peak_bytes=350968 live_delta_bytes=158 alloc_limit=331 cpu_ratio=3.419 cpu_ratio_limit=6.517 cpu_start=14 cpu_end=14 freq_start_khz=4341818 freq_end_khz=4329753 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
vhf-decode-l9 audio_s=0.191250 cpu_ms=2.792 cpu_ms_per_audio_s=14.601 wall_ms=2.791 decoded=1/1 frames=1 allocs=135 allocs_per_frame=135.000 bytes=1662744 bytes_per_frame=1662744.000 allocs_per_audio_s=705.882 bytes_per_audio_s=8694086.275 peak_bytes=347224 live_delta_bytes=198 alloc_limit=307 cpu_ratio=5.636 cpu_ratio_limit=10.858 cpu_start=14 cpu_end=14 freq_start_khz=4341759 freq_end_khz=4316857 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
vhf-decode-l9-8cw audio_s=0.637500 cpu_ms=3.124 cpu_ms_per_audio_s=4.901 wall_ms=3.123 decoded=1/1 frames=1 allocs=233 allocs_per_frame=233.000 bytes=4224266 bytes_per_frame=4224266.000 allocs_per_audio_s=365.490 bytes_per_audio_s=6626299.608 peak_bytes=413642 live_delta_bytes=1584 alloc_limit=647 cpu_ratio=1.892 cpu_ratio_limit=3.628 cpu_start=30 cpu_end=30 freq_start_khz=4341829 freq_end_khz=4341836 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
hf-encode-l4-short-cp audio_s=0.690000 cpu_ms=0.549 cpu_ms_per_audio_s=0.795 wall_ms=0.548 decoded=na frames=1 allocs=25 allocs_per_frame=25.000 bytes=659908 bytes_per_frame=659908.000 allocs_per_audio_s=36.232 bytes_per_audio_s=956388.406 peak_bytes=603376 live_delta_bytes=132480 alloc_limit=49 cpu_ratio=0.307 cpu_ratio_limit=0.590 cpu_start=30 cpu_end=30 freq_start_khz=4316848 freq_end_khz=4316848 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
hf-decode-l4-short-cp audio_s=0.690000 cpu_ms=2.486 cpu_ms_per_audio_s=3.603 wall_ms=2.485 decoded=1/1 frames=1 allocs=137 allocs_per_frame=137.000 bytes=2003016 bytes_per_frame=2003016.000 allocs_per_audio_s=198.551 bytes_per_audio_s=2902921.739 peak_bytes=486328 live_delta_bytes=178 alloc_limit=393 cpu_ratio=1.391 cpu_ratio_limit=2.692 cpu_start=14 cpu_end=14 freq_start_khz=4316876 freq_end_khz=4313162 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
hf-stream-idle audio_s=10.000000 cpu_ms=8.667 cpu_ms_per_audio_s=0.867 wall_ms=11.665 decoded=0/0 frames=0 allocs=3000 allocs_per_frame=na bytes=6498000 bytes_per_frame=na allocs_per_audio_s=300.000 bytes_per_audio_s=649800.000 peak_bytes=9604 live_delta_bytes=0 alloc_limit=5999 cpu_ratio=0.335 cpu_ratio_limit=0.586 cpu_start=14 cpu_end=14 freq_start_khz=4267444 freq_end_khz=4217023 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
vhf-stream-idle audio_s=10.000000 cpu_ms=13.810 cpu_ms_per_audio_s=1.381 wall_ms=13.807 decoded=0/0 frames=0 allocs=1500 allocs_per_frame=na bytes=6016000 bytes_per_frame=na allocs_per_audio_s=150.000 bytes_per_audio_s=601600.000 peak_bytes=12032 live_delta_bytes=0 alloc_limit=2999 cpu_ratio=0.533 cpu_ratio_limit=0.990 cpu_start=30 cpu_end=30 freq_start_khz=4269390 freq_end_khz=4214472 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
hf-stream-l4 audio_s=4.800000 cpu_ms=10.904 cpu_ms_per_audio_s=2.272 wall_ms=10.902 decoded=1/1 frames=1 allocs=1919 allocs_per_frame=1919.000 bytes=10289528 bytes_per_frame=10289528.000 allocs_per_audio_s=399.792 bytes_per_audio_s=2143651.667 peak_bytes=691456 live_delta_bytes=35610 alloc_limit=3837 cpu_ratio=0.877 cpu_ratio_limit=1.746 cpu_start=30 cpu_end=30 freq_start_khz=4341808 freq_end_khz=4341812 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
vhf-stream-l9 audio_s=4.200000 cpu_ms=13.437 cpu_ms_per_audio_s=3.199 wall_ms=13.442 decoded=1/1 frames=1 allocs=1060 allocs_per_frame=1060.000 bytes=7203016 bytes_per_frame=7203016.000 allocs_per_audio_s=252.381 bytes_per_audio_s=1715003.810 peak_bytes=395112 live_delta_bytes=11590 alloc_limit=2119 cpu_ratio=1.235 cpu_ratio_limit=2.344 cpu_start=30 cpu_end=14 freq_start_khz=4236772 freq_end_khz=4341818 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
floor-idle audio_s=10.000000 cpu_ms=16.150 cpu_ms_per_audio_s=1.615 wall_ms=16.146 decoded=0/0 frames=0 allocs=0 allocs_per_frame=na bytes=0 bytes_per_frame=na allocs_per_audio_s=0.000 bytes_per_audio_s=0.000 peak_bytes=0 live_delta_bytes=0 alloc_limit=0 cpu_ratio=0.623 cpu_ratio_limit=1.102 cpu_start=14 cpu_end=14 freq_start_khz=4329460 freq_end_khz=4291893 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
busy-idle audio_s=10.000000 cpu_ms=5.187 cpu_ms_per_audio_s=0.519 wall_ms=5.183 decoded=na frames=0 allocs=0 allocs_per_frame=na bytes=0 bytes_per_frame=na allocs_per_audio_s=0.000 bytes_per_audio_s=0.000 peak_bytes=0 live_delta_bytes=0 alloc_limit=0 cpu_ratio=0.200 cpu_ratio_limit=0.323 cpu_start=14 cpu_end=14 freq_start_khz=4207763 freq_end_khz=4242030 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
afsk-rx-idle audio_s=10.000000 cpu_ms=92.887 cpu_ms_per_audio_s=9.289 wall_ms=92.928 decoded=0/0 frames=0 allocs=13 allocs_per_frame=na bytes=567 bytes_per_frame=na allocs_per_audio_s=1.300 bytes_per_audio_s=56.700 peak_bytes=266 live_delta_bytes=256 alloc_limit=25 cpu_ratio=3.585 cpu_ratio_limit=7.010 cpu_start=13 cpu_end=29 freq_start_khz=4291923 freq_end_khz=4321947 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
afsk-rx-gaps audio_s=9.242500 cpu_ms=83.941 cpu_ms_per_audio_s=9.082 wall_ms=86.960 decoded=8/8 frames=8 allocs=273 allocs_per_frame=34.125 bytes=441178 bytes_per_frame=55147.250 allocs_per_audio_s=29.537 bytes_per_audio_s=47733.622 peak_bytes=216304 live_delta_bytes=215916 alloc_limit=545 cpu_ratio=3.506 cpu_ratio_limit=6.647 cpu_start=8 cpu_end=24 freq_start_khz=4295708 freq_end_khz=4366337 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
afsk-rx-back-to-back audio_s=7.842500 cpu_ms=71.439 cpu_ms_per_audio_s=9.109 wall_ms=71.437 decoded=8/8 frames=8 allocs=277 allocs_per_frame=34.625 bytes=441698 bytes_per_frame=55212.250 allocs_per_audio_s=35.320 bytes_per_audio_s=56321.071 peak_bytes=216404 live_delta_bytes=216016 alloc_limit=553 cpu_ratio=3.516 cpu_ratio_limit=6.874 cpu_start=24 cpu_end=24 freq_start_khz=4192057 freq_end_khz=4341823 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
afsk-tx audio_s=0.929167 cpu_ms=0.236 cpu_ms_per_audio_s=0.254 wall_ms=0.235 decoded=na frames=1 allocs=14 allocs_per_frame=14.000 bytes=185596 bytes_per_frame=185596.000 allocs_per_audio_s=15.067 bytes_per_audio_s=199744.574 peak_bytes=183481 live_delta_bytes=178400 alloc_limit=27 cpu_ratio=0.098 cpu_ratio_limit=0.154 cpu_start=24 cpu_end=24 freq_start_khz=4297849 freq_end_khz=4338031 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
engine-construction audio_s=na cpu_ms=8.458 cpu_ms_per_audio_s=na wall_ms=8.455 decoded=na frames=1 allocs=690 allocs_per_frame=690.000 bytes=7439988 bytes_per_frame=7439988.000 allocs_per_audio_s=na bytes_per_audio_s=na peak_bytes=2418072 live_delta_bytes=2296080 alloc_limit=1379 cpu_ratio=3.265 cpu_ratio_limit=5.807 cpu_start=24 cpu_end=24 freq_start_khz=4291881 freq_end_khz=4366781 governor=schedutil load1_start=21.61 load1_end=21.61 cgroup_throttled_delta=0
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

### Not measured by the command yet

Rows the follow-up lists that this change does not drive: Watterson fading
decode and its AWGN controls, the resamplers, the level meter and WebSocket
spectrum, the AFSK plus IL2P pair, the library link rows, and the
process-level `coppad` and `coppa tnc` mode. They stay a follow-up; the
historical figures above are the only ones recorded for them.

### Line-level attribution

With fat LTO the receive path inlines into one symbol. Build with symbols and
profile one row:

```text
CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_DEBUG=1 cargo build --release -p coppa-bench
perf record -g -- target/release/coppa-bench efficiency --workload hf-decode-l6-8cw
perf report --sort srcline
```

Keep baseline runs on the standard release profile. `perf` needs
`perf_event_paranoid` to allow user profiling; it was not run here.
