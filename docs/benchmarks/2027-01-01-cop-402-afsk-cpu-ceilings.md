> Dated benchmark log. Current numbers and conventions: [BENCHMARKS.md](../../BENCHMARKS.md).

## COP-402: AFSK receive CPU ceilings re-recorded after COP-288

### Scope

`crates/coppa-bench/efficiency-ceilings.toml` recorded the CPU ratio of four
AFSK receive rows (`afsk-rx-idle`, `afsk-rx-gaps`, `afsk-rx-back-to-back` and
`afsk-il2p-rx`) at `0329926` (COP-283). That commit predates COP-288's 12 kHz
receiver (`9914d5e`), which cut AFSK receive CPU about 6x. Each limit is twice
its baseline, so the four limits sat 12x to 15x above the current cost, and a
CPU regression of that size in AFSK receive passed
`efficiency_cpu_within_ceilings`.

COP-402 re-records the CPU baseline and limit of those four rows at current
main. It changes no source code, no allocation column and no other row.

### Environment and commands

- Commit measured: `5de39bb` (`origin/main`, COP-347).
- Host: shared cloud Linux x86-64 container, AMD Ryzen 9 5950X 16-Core
  Processor, 32 threads visible, a 6-CPU cgroup quota, host load average 10 to
  23 during the runs. Nothing else ran in the container during the recording
  runs.
- Toolchain: rustc 1.98.0 (88d9e12ae 2026-08-18).
- Commands:

```sh
cargo build --release -p coppa-bench --lib --tests
cargo test --release -p coppa-bench --lib efficiency_record_baselines -- --ignored --nocapture   # three times
cargo test --release -p coppa-bench --lib efficiency_cpu
cargo test --release -p coppa-bench --lib efficiency
cargo test -p coppa-bench --lib efficiency
```

`cpu_ratio` is thread CPU ms per audio second divided by the CPU ms of the
fixed calibration loop. The COP-283 recording host's calibration loop took
2.641 ms.

### Recording runs

Two sets of three consecutive runs ran at 23:30 to 23:32 UTC. The plan's
reference medians at the same commit were 0.4736 (idle), 0.4433 (gaps),
0.4451 (back-to-back) and 0.6012 (IL2P), and the plan asked for a rerun of all
three if any median landed more than 10% away.

Set A (discarded): calibration 2.661, 2.613 and 2.692 ms, host load average
about 22. `afsk-rx-idle` read 0.6592, 0.6614 and 0.6328, a median 39% above
the reference; the other rows were within 9%. The three runs were rerun as
set B.

| row | A1 | A2 | A3 |
|---|---:|---:|---:|
| `afsk-rx-idle` | 0.6592 | 0.6614 | 0.6328 |
| `afsk-rx-gaps` | 0.4792 | 0.4830 | 0.4530 |
| `afsk-rx-back-to-back` | 0.4667 | 0.4580 | 0.4676 |
| `afsk-fx25-rx` | 0.5201 | 0.5390 | 0.5304 |
| `afsk-il2p-rx` | 0.6107 | 0.6567 | 0.6162 |
| `afsk-tx` | 0.0767 | 0.0769 | 0.0767 |

Set B (recorded): calibration 2.606, 2.666 and 2.649 ms, host load average 19
to 21. Every median is within 3% of the plan's reference.

| row | B1 | B2 | B3 | median | old baseline / limit | new baseline / limit |
|---|---:|---:|---:|---:|---|---|
| `afsk-rx-idle` | 0.4872 | 0.4939 | 0.4623 | 0.4872 | 3.5049 / 7.0098 | 0.4872 / 0.9744 |
| `afsk-rx-gaps` | 0.4637 | 0.4474 | 0.4557 | 0.4557 | 3.3235 / 6.647 | 0.4557 / 0.9114 |
| `afsk-rx-back-to-back` | 0.4879 | 0.4447 | 0.4483 | 0.4483 | 3.4369 / 6.8738 | 0.4483 / 0.8966 |
| `afsk-il2p-rx` | 0.6138 | 0.6167 | 0.6103 | 0.6138 | 3.7770 / 7.5540 | 0.6138 / 1.2276 |
| `afsk-fx25-rx` | 0.5238 | 0.5147 | 0.5104 | 0.5147 | 0.5225 / 1.045 | kept |
| `afsk-tx` | 0.0770 | 0.0769 | 0.0765 | 0.0769 | 0.0772 / 0.1544 | kept |

The old limits sat 14.4x (idle), 14.6x (gaps), 15.3x (back-to-back) and 12.3x
(IL2P) above the new medians. `afsk-fx25-rx` (COP-348, recorded on post-COP-288
code) and `afsk-tx` (transmit) measured within 2% of their baselines, so they
keep their recordings; their runs are listed as a cross-check.

### Allocation counts left unchanged

All six runs counted 18, 286, 297, 507, 585 and 14 allocation events (release)
for `afsk-rx-idle`, `afsk-rx-gaps`, `afsk-rx-back-to-back`, `afsk-fx25-rx`,
`afsk-il2p-rx` and `afsk-tx`. The table records 13, 273, 277, 507, 571 and 14
from `0329926`. Every count is under its limit (25, 545, 553, 1013, 1141 and
27). COP-402 keeps the allocation columns: re-recording them would raise four
limits (for example idle from 25 to 35), which loosens a gate the ticket does
not cover. This departs from the README's "update every column"; the row
comments in `efficiency-ceilings.toml` say so. COP-403 covers the table-wide
allocation drift.

### The ceiling tests

With set B's medians in the table:

- `cargo test --release -p coppa-bench --lib efficiency_cpu`: 1 passed
  (`efficiency_cpu_within_ceilings`).
- `cargo test --release -p coppa-bench --lib efficiency`: 20 passed, 0 failed,
  1 ignored (`efficiency_record_baselines`).

### Injected receive cost

A temporary patch (never committed) in
`crates/coppa-bench/src/efficiency/workloads.rs` fed every receive block to
`COP402_EXTRA=N` extra AX.25 demodulators in `afsk_receive`, and to N extra
AX.25 and N extra IL2P demodulators in the `afsk-il2p-rx` loop, so a receive
row costs about N+1 times its base. Command:
`COP402_EXTRA=N cargo test --release -p coppa-bench --lib efficiency_cpu_within_ceilings`.
`afsk_receive` also carries `afsk-fx25-rx`, so that row rises too.

| ceilings | N | result |
|---|---:|---|
| new | 0 | passed |
| new | 2 (about 3x) | failed: `afsk-rx-idle` 1.413 > 0.974, `afsk-rx-gaps` 1.375 > 0.911, `afsk-rx-back-to-back` 1.380 > 0.897, `afsk-fx25-rx` 1.524 > 1.045, `afsk-il2p-rx` 1.761 > 1.228 |
| new | 12 (about 13x) | failed: idle 6.066, gaps 5.721, back-to-back 6.041, fx25 6.504, IL2P 7.765, each over its limit |
| old | 2 (about 3x) | failed on `afsk-fx25-rx` only (1.588 > 1.045) |
| old | 12 (about 13x) | failed on `afsk-fx25-rx` only (6.616 > 1.045); idle, gaps, back-to-back and IL2P passed |

Each failure line starts with the row id (`<id>: CPU ratio … exceeds limit
…`), which `cpu_over_ceiling_names_workload` pins. With the old ceilings a
13x AFSK receive regression passed on four rows; with the new ones a 3x
regression fails each of them by name.

### CI

No workflow runs the CPU gate. `efficiency_cpu_within_ceilings` is compiled
only on Linux x86-64 and is ignored in builds with debug assertions, and
neither `ci.yml` nor `ci-full.yml` runs a release `coppa-bench` test. CI runs the ceiling parser
(`efficiency_ceilings_cover_registry`, which checks every limit is twice its
baseline) and the allocation gate. The CPU gate stays a maintainer-run release
check (`crates/coppa-bench/README.md`).
