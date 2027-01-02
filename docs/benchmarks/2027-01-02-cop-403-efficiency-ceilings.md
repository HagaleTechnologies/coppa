> Dated benchmark log. Current numbers and conventions: [BENCHMARKS.md](../../BENCHMARKS.md).

## COP-403: stale engine-construction and decode-row efficiency ceilings re-recorded

### Scope

`crates/coppa-bench/efficiency-ceilings.toml` was recorded at `0329926`
(COP-283). That commit predates COP-287 (#377), which cut a warm engine
construction from 690 allocation events to 166 and its CPU ratio from 2.9034
to about 0.19, and the later decode-path work that cut per-frame allocations.
Each limit is twice its baseline, so the `engine-construction` CPU limit sat
30.5x above the current cost, and seven decode rows carried release
allocation limits 3.2x to 3.9x above their current counts. A regression of
that size passed both gates.

COP-403 re-measures every row in all three profiles and re-records, in every
column, each row where at least one recorded figure differs from its measured
median by more than 1.5x in either direction. Eight rows qualify. The other
31 rows, including `link-session-l4` and the AFSK rows COP-402 covered, keep
their recordings. No source code changes.

### Environment and commands

- Commit measured: `d33ea9a` (`origin/main`, COP-389).
- Host: shared cloud Linux x86-64 container, AMD Ryzen 9 5950X 16-Core
  Processor, 32 threads visible, a 6-CPU cgroup quota (`cpu.max 600000
  100000`). Host load average 22.7 to 23.5 during the release runs, 35 to 39
  during the default-profile runs and 27 to 31 during the `--profile ci` runs.
  No build ran in the container during the release runs.
- Toolchain: rustc 1.98.0 (88d9e12ae 2026-08-18).
- Commands, each run three times, release at 03:57 UTC, default profile at
  04:04 to 04:07 UTC and `--profile ci` at 04:07 UTC on 2027-01-02:

```sh
cargo test --release -p coppa-bench --lib efficiency_record_baselines -- --ignored --nocapture
cargo test -p coppa-bench --lib efficiency_record_baselines -- --ignored --nocapture
cargo test --profile ci -p coppa-bench --lib efficiency_record_baselines -- --ignored --nocapture
```

- `calibration_ms`: release 2.738, 2.628 and 2.635; default profile 18.968,
  14.223 and 14.687; `--profile ci` 2.619, 2.662 and 2.672. The COP-283
  recording host's release calibration loop took 2.641 ms.

`cpu_ratio` is thread CPU ms per audio second (per construction for
`engine-construction`) divided by the CPU ms of the fixed calibration loop.

### Recording runs

Every row's `max_allocs` was identical across the three runs of each profile,
and the default-profile and `--profile ci` counts were identical to each
other for every row. "diff" is `max(recorded, median) / min(recorded,
median)`. A row is re-recorded when the CPU ratio (median of the three
release runs) or any of the three allocation baselines (median of that
profile's three runs) has a diff above 1.5x.

| row | release CPU runs | median | recorded | diff | test allocs rec / runs (diff) | ci allocs rec / runs (diff) | release allocs rec / runs (diff) | flagged by |
|---|---|---:|---:|---:|---|---|---|---|
| `hf-encode-l1` | 0.3172 / 0.3130 / 0.4215 | 0.3172 | 0.3079 | 1.03x | 25 / 25/25/25 (1.00x) | 25 / 25/25/25 (1.00x) | 25 / 25/25/25 (1.00x) | - |
| `hf-encode-l4` | 0.2750 / 0.2707 / 0.2684 | 0.2707 | 0.2791 | 1.03x | 25 / 25/25/25 (1.00x) | 25 / 25/25/25 (1.00x) | 25 / 25/25/25 (1.00x) | - |
| `hf-encode-l8` | 0.4175 / 0.4078 / 0.5388 | 0.4175 | 0.4063 | 1.03x | 25 / 25/25/25 (1.00x) | 25 / 25/25/25 (1.00x) | 25 / 25/25/25 (1.00x) | - |
| `hf-decode-l1` | 0.7158 / 0.6621 / 0.7071 | 0.7071 | 0.7383 | 1.04x | 301 / 223/223/223 (1.35x) | 301 / 223/223/223 (1.35x) | 245 / 166/166/166 (1.48x) | - |
| `hf-decode-l4` | 1.1090 / 1.0690 / 1.1017 | 1.1017 | 1.2378 | 1.12x | 253 / 175/175/175 (1.45x) | 253 / 175/175/175 (1.45x) | 197 / 118/118/118 (1.67x) | release 1.67x |
| `hf-decode-l8` | 2.0780 / 2.0075 / 2.0761 | 2.0761 | 2.4671 | 1.19x | 217 / 139/139/139 (1.56x) | 217 / 139/139/139 (1.56x) | 161 / 82/82/82 (1.96x) | test 1.56x; ci 1.56x; release 1.96x |
| `hf-encode-l6-8cw` | 0.6148 / 0.6143 / 0.6095 | 0.6143 | 0.6031 | 1.02x | 121 / 121/121/121 (1.00x) | 121 / 121/121/121 (1.00x) | 121 / 121/121/121 (1.00x) | - |
| `hf-decode-l6-8cw` | 0.5078 / 0.5011 / 0.5492 | 0.5078 | 0.6229 | 1.23x | 489 / 411/411/411 (1.19x) | 489 / 411/411/411 (1.19x) | 433 / 354/354/354 (1.22x) | - |
| `vhf-encode-l5` | 0.4986 / 0.4997 / 0.5202 | 0.4997 | 0.5036 | 1.01x | 22 / 22/22/22 (1.00x) | 22 / 22/22/22 (1.00x) | 22 / 22/22/22 (1.00x) | - |
| `vhf-encode-l9` | 0.6651 / 0.6471 / 0.6543 | 0.6543 | 0.6457 | 1.01x | 22 / 22/22/22 (1.00x) | 22 / 22/22/22 (1.00x) | 22 / 22/22/22 (1.00x) | - |
| `vhf-decode-l5` | 2.8962 / 2.9348 / 2.9593 | 2.9348 | 3.2584 | 1.11x | 216 / 154/154/154 (1.40x) | 216 / 154/154/154 (1.40x) | 166 / 103/103/103 (1.61x) | release 1.61x |
| `vhf-decode-l9` | 4.1624 / 4.0807 / 4.1496 | 4.1496 | 5.4291 | 1.31x | 204 / 142/142/142 (1.44x) | 204 / 142/142/142 (1.44x) | 154 / 91/91/91 (1.69x) | release 1.69x |
| `vhf-decode-l9-8cw` | 1.5479 / 1.5398 / 1.6900 | 1.5479 | 1.8142 | 1.17x | 374 / 312/312/312 (1.20x) | 374 / 312/312/312 (1.20x) | 324 / 261/261/261 (1.24x) | - |
| `hf-encode-l4-short-cp` | 0.3309 / 0.2940 / 0.3046 | 0.3046 | 0.2952 | 1.03x | 25 / 25/25/25 (1.00x) | 25 / 25/25/25 (1.00x) | 25 / 25/25/25 (1.00x) | - |
| `hf-decode-l4-short-cp` | 1.1935 / 1.1632 / 1.1788 | 1.1788 | 1.3461 | 1.14x | 253 / 191/191/191 (1.32x) | 253 / 191/191/191 (1.32x) | 197 / 134/134/134 (1.47x) | - |
| `hf-decode-l4-watterson` | 1.0630 / 1.0649 / 1.2364 | 1.0649 | 1.3068 | 1.23x | 255 / 177/177/177 (1.44x) | 255 / 177/177/177 (1.44x) | 199 / 120/120/120 (1.66x) | release 1.66x |
| `hf-decode-l4-awgn` | 1.0793 / 1.0066 / 1.1353 | 1.0793 | 1.1214 | 1.04x | 255 / 177/177/177 (1.44x) | 255 / 177/177/177 (1.44x) | 199 / 120/120/120 (1.66x) | release 1.66x |
| `hf-decode-l6-watterson` | 2.5405 / 2.5216 / 2.8351 | 2.5405 | 3.4082 | 1.34x | 468 / 384/384/384 (1.22x) | 468 / 384/384/384 (1.22x) | 412 / 327/327/327 (1.26x) | - |
| `hf-decode-l6-awgn` | 1.3426 / 1.3660 / 1.4129 | 1.3660 | 1.7077 | 1.25x | 237 / 153/153/153 (1.55x) | 237 / 153/153/153 (1.55x) | 181 / 96/96/96 (1.89x) | test 1.55x; ci 1.55x; release 1.89x |
| `hf-stream-idle` | 0.2951 / 0.3169 / 0.3322 | 0.3169 | 0.2969 | 1.07x | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | - |
| `vhf-stream-idle` | 0.5003 / 0.5031 / 0.5632 | 0.5031 | 0.4966 | 1.01x | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | - |
| `hf-stream-l4` | 0.6078 / 0.7328 / 0.6942 | 0.6942 | 0.6234 | 1.11x | 195 / 195/195/195 (1.00x) | 195 / 195/195/195 (1.00x) | 138 / 138/138/138 (1.00x) | - |
| `vhf-stream-l9` | 0.8590 / 0.9716 / 0.9709 | 0.9709 | 0.8399 | 1.16x | 159 / 159/159/159 (1.00x) | 159 / 159/159/159 (1.00x) | 108 / 108/108/108 (1.00x) | - |
| `floor-idle` | 0.5187 / 0.8684 / 0.6686 | 0.6686 | 0.5511 | 1.21x | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | - |
| `busy-idle` | 0.1527 / 0.1620 / 0.2206 | 0.1620 | 0.1614 | 1.00x | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | - |
| `afsk-rx-idle` | 0.4931 / 0.5545 / 0.5538 | 0.5538 | 0.4872 | 1.14x | 13 / 18/18/18 (1.38x) | 13 / 18/18/18 (1.38x) | 13 / 18/18/18 (1.38x) | - |
| `afsk-rx-gaps` | 0.4521 / 0.4555 / 0.4605 | 0.4555 | 0.4557 | 1.00x | 273 / 286/286/286 (1.05x) | 273 / 286/286/286 (1.05x) | 273 / 286/286/286 (1.05x) | - |
| `afsk-rx-back-to-back` | 0.4551 / 0.4456 / 0.5316 | 0.4551 | 0.4483 | 1.02x | 277 / 297/297/297 (1.07x) | 277 / 297/297/297 (1.07x) | 277 / 297/297/297 (1.07x) | - |
| `afsk-fx25-rx` | 0.5194 / 0.5312 / 0.5313 | 0.5312 | 0.5225 | 1.02x | 507 / 507/507/507 (1.00x) | 507 / 507/507/507 (1.00x) | 507 / 507/507/507 (1.00x) | - |
| `afsk-il2p-rx` | 0.6289 / 0.6143 / 0.8838 | 0.6289 | 0.6138 | 1.02x | 571 / 585/585/585 (1.02x) | 571 / 585/585/585 (1.02x) | 571 / 585/585/585 (1.02x) | - |
| `afsk-tx` | 0.0767 / 0.0784 / 0.1121 | 0.0784 | 0.0772 | 1.02x | 14 / 14/14/14 (1.00x) | 14 / 14/14/14 (1.00x) | 14 / 14/14/14 (1.00x) | - |
| `resample-capture` | 0.1170 / 0.1215 / 0.1477 | 0.1215 | 0.1210 | 1.00x | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | - |
| `resample-playback` | 0.1182 / 0.1143 / 0.1467 | 0.1182 | 0.1220 | 1.03x | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | - |
| `level-meter` | 0.0216 / 0.0254 / 0.0346 | 0.0254 | 0.0209 | 1.22x | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | - |
| `websocket-spectrum` | 0.0549 / 0.0559 / 0.0597 | 0.0559 | 0.0534 | 1.05x | 80 / 80/80/80 (1.00x) | 80 / 80/80/80 (1.00x) | 80 / 80/80/80 (1.00x) | - |
| `link-idle-floor-on` | 1.0225 / 1.2546 / 1.4697 | 1.2546 | 1.0373 | 1.21x | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | - |
| `link-idle-floor-off` | 0.4577 / 0.4724 / 0.5019 | 0.4724 | 0.4569 | 1.03x | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | 0 / 0/0/0 (1.00x) | - |
| `link-session-l4` | 2.2123 / 2.4603 / 2.6119 | 2.4603 | 2.2947 | 1.07x | 14002 / 14002/14002/14002 (1.00x) | 14002 / 14002/14002/14002 (1.00x) | 12406 / 12406/12406/12406 (1.00x) | - |
| `engine-construction` | 0.1816 / 0.1954 / 0.1903 | 0.1903 | 2.9034 | 15.26x | 802 / 166/166/166 (4.83x) | 802 / 166/166/166 (4.83x) | 690 / 166/166/166 (4.16x) | CPU 15.26x; test 4.83x; ci 4.83x; release 4.16x |

The eight flagged rows match the plan's reference campaign at `d33ea9a`.
Their allocation counts equal the reference exactly, and their CPU medians
are within 7.4% of it (`engine-construction` 0.1903 against 0.1772, the
largest gap; the host was more loaded here).

No row is under-recorded by more than 1.5x: the largest is `afsk-rx-idle`,
18 measured against 13 recorded (1.38x), so no limit rises. Rows at 1.19x to
1.48x, such as `hf-decode-l1` (release 1.48x) and `hf-decode-l6-watterson`
(CPU 1.34x), keep their recordings under the ticket's 1.5x line.

### Re-recorded rows

Each flagged row has all seven fields rewritten from the medians above:
`debug_alloc_limit = 2 x max(test, ci) - 1`, `release_alloc_limit = 2 x
release - 1`, and a CPU limit twice the baseline. Columns under 1.5x in a
flagged row (the CPU ratio of every decode row, and the test and ci counts of
five of them) are re-recorded too, as the README's run book asks ("update
every column of the changed rows"). Each of those also fell, so every limit
tightens.

| row | test / ci | release | debug limit | release limit | CPU baseline | CPU limit |
|---|---|---|---|---|---|---|
| `hf-decode-l4` | 253 / 253 → 175 / 175 | 197 → 118 | 505 → 349 | 393 → 235 | 1.2378 → 1.1017 | 2.4756 → 2.2034 |
| `hf-decode-l8` | 217 / 217 → 139 / 139 | 161 → 82 | 433 → 277 | 321 → 163 | 2.4671 → 2.0761 | 4.9342 → 4.1522 |
| `vhf-decode-l5` | 216 / 216 → 154 / 154 | 166 → 103 | 431 → 307 | 331 → 205 | 3.2584 → 2.9348 | 6.5168 → 5.8696 |
| `vhf-decode-l9` | 204 / 204 → 142 / 142 | 154 → 91 | 407 → 283 | 307 → 181 | 5.4291 → 4.1496 | 10.8582 → 8.2992 |
| `engine-construction` | 802 / 802 → 166 / 166 | 690 → 166 | 1603 → 331 | 1379 → 331 | 2.9034 → 0.1903 | 5.8068 → 0.3806 |
| `hf-decode-l4-watterson` | 255 / 255 → 177 / 177 | 199 → 120 | 509 → 353 | 397 → 239 | 1.3068 → 1.0649 | 2.6136 → 2.1298 |
| `hf-decode-l4-awgn` | 255 / 255 → 177 / 177 | 199 → 120 | 509 → 353 | 397 → 239 | 1.1214 → 1.0793 | 2.2428 → 2.1586 |
| `hf-decode-l6-awgn` | 237 / 237 → 153 / 153 | 181 → 96 | 473 → 305 | 361 → 191 | 1.7077 → 1.3660 | 3.4154 → 2.7320 |

Each group of consecutive re-recorded rows in `efficiency-ceilings.toml`
carries a comment naming COP-403, the date, `d33ea9a` and this log.

### `link-session-l4` cross-check

The ticket quotes a recorded CPU ratio of 4.7847 and 45,282 release
allocation events for `link-session-l4`. Those figures predate COP-347
(`5de39bb`), which re-recorded the row after the ticket's `c978d8f`
measurement. At `d33ea9a` the row measures 14,002 / 14,002 / 12,406
allocation events, exactly its recording, and a CPU median of 2.4603 against
2.2947 recorded (1.07x). It is not re-recorded.

### The ceiling tests

With the new table, at `d33ea9a`:

- `cargo test --release -p coppa-bench --lib efficiency`: 20 passed, 0
  failed, 1 ignored (`efficiency_record_baselines`), including
  `efficiency_cpu_within_ceilings` and
  `efficiency_allocations_within_ceilings`.
- `cargo test -p coppa-bench --lib`: 331 passed, 0 failed, 5 ignored.
- `cargo test --profile ci -p coppa-bench --lib`: 331 passed, 0 failed, 5
  ignored.

The last two run the allocation gate beside every other lib test in
parallel, the shape of the CI platform job.

### Injected construction cost

A temporary patch (never committed) in
`crates/coppa-bench/src/efficiency/workloads.rs` made `engine_construction`
build `COP403_EXTRA=N` extra `CoppaCore` values inside each timed window, so
the row costs about N+1 times its base. The variable is read outside the
window, so N=0 measures the unpatched workload. Command:
`COP403_EXTRA=N cargo test --release -p coppa-bench --lib efficiency_cpu_within_ceilings`.

| ceilings | N | result |
|---|---:|---|
| new | 0 | passed |
| new | 2 (about 3x) | failed: `engine-construction: CPU ratio 0.552 exceeds limit 0.381 (release, linux x86_64)` |
| old | 2 (about 3x) | passed (limit 5.807) |

The recorder at N=2 printed `max_allocs=499 cpu_ratio=0.5280` (new-table
build) and `max_allocs=499 cpu_ratio=0.5136` (old-table build). N=1 would
land on the inclusive 2x boundary, so it cannot show "more than twice"; N=2
is the scenario 2 run. The failure line starts with the row id, which
`cpu_over_ceiling_names_workload` pins. Under the old ceiling the same 3x
construction cost passed, because the old limit sat 30.5x above the current
median.

### CI

No workflow runs the CPU gate. `efficiency_cpu_within_ceilings` is compiled
only on Linux x86-64 and is ignored in builds with debug assertions, and
neither `ci.yml` nor `ci-full.yml` runs a release `coppa-bench` test. The
allocation gate runs in `ci.yml`'s platform job on Linux, macOS and Windows,
so the tighter allocation limits, recorded on Linux x86-64, are checked on
the other two platforms only there.
