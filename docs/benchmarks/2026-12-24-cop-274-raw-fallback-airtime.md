> Dated benchmark log. Current numbers and conventions: [BENCHMARKS.md](../../BENCHMARKS.md).

## COP-274: airtime of incompressible data with the raw fallback

### Scope

With compression on (`HF_STANDARD`, `VHF_FAST`), `compress_payload`
(`crates/coppa-engine/src/engine.rs`) used to wrap every payload in the
`0xFE` + LZ4(Huffman) envelope of SPEC §15.1. Random or already-compressed
data grew about 1.7 times on the wire. COP-274 sends a payload raw when the
envelope is not shorter. A payload whose first byte is `0xFE` keeps the
envelope, so a receiver cannot misread it (SPEC §15.5). Receivers do not
change.

This log measures the data-frame airtime of one incompressible transfer
before and after the rule, from one build.

### Method

- Data: 16,384 bytes from a seeded xorshift generator (seed
  `0x00c0_ffee_0274_0001`). The first byte is `0x53`, not `0xFE`.
- Engine: `CoppaCore::from_profile(&HF_STANDARD)`, set to levels 2, 4 and 6
  in turn.
- Frames: built as coppad builds session data, a MAC `Data` frame around a
  transport `Reliable` PDU (21 header bytes in all).
- Chunk lengths: from `crates/coppa-daemon/src/tx_chunker.rs`.
  `next_growing_chunk_len` (up to 4,096 bytes) for the multi-codeword case,
  as coppad's session link uses it, and `next_chunk_len` for one codeword per
  frame. Each column measures with its own encoder, so each column's chunker
  sees its own rule.
- Codewords: each frame uses the fewest codewords that hold its encoded
  length, up to the cap. A cap of 8 is coppad's default with
  `multi_frame_ack`. A cap of 1 is a single-codeword link.
- Before: the always-envelope bytes, encoded through
  `encode_uncompressed_with_codewords`. This is sample-identical to the
  pre-COP-274 `encode_bytes_with_codewords` path.
- After: `encode_bytes_with_codewords`, which applies the new rule.
- Airtime: total transmit samples divided by 48,000.

### Command

```sh
cargo run --release -p coppa-daemon --example cop274_airtime
```

The harness is `crates/coppa-daemon/examples/cop274_airtime.rs`. It lives in
the daemon crate because it needs `tx_chunker`, and `coppa-bench` does not
depend on `coppa-daemon`.

### Results

On-air bytes are the encoded payload bytes that each PHY header's
`payload_len` counts, summed over the frames.

Up to 8 codewords per frame:

| level | frames (before / after) | on-air bytes (before / after) | airtime (before / after) | change |
|---|---|---|---|---|
| 2 | 32 / 18 | 29,797 / 16,762 | 302.1 s / 170.6 s | -43.5% |
| 4 | 21 / 12 | 29,337 / 16,636 | 99.7 s / 56.8 s | -43.0% |
| 6 | 32 / 18 | 29,797 / 16,762 | 80.4 s / 45.4 s | -43.5% |

One codeword per frame:

| level | frames (before / after) | on-air bytes (before / after) | airtime (before / after) | change |
|---|---|---|---|---|
| 2 | 377 / 173 | 43,935 / 20,017 | 514.6 s / 236.1 s | -54.1% |
| 4 | 209 / 106 | 36,993 / 18,610 | 164.6 s / 83.5 s | -49.3% |
| 6 | 377 / 173 | 43,935 / 20,017 | 188.0 s / 86.3 s | -54.1% |

Every frame in the after column went raw. Their on-air bytes add up to the
16,384 data bytes plus 21 header bytes per frame. Levels 2 and 6 share a 117-byte
codeword budget, so they cut the same frames. Level 6 is 16-QAM, so it sends
them in fewer symbols than level 2's BPSK.

The single-codeword case gains more because its frames are small. The whole
MAC frame sits inside the envelope (SPEC §16.1), so the old rule grew the 21
header bytes along with the data. A 117-byte level-2 frame then carried
about 43 data bytes, and now carries about 95. At up to 8 codewords the frame
is about 936 bytes, the header is a small share of it, and data per frame
rises from about 512 to about 910 bytes.

### Limits

- Data frames only. ACK frames, turnaround and PTT delays are not counted.
- In-process simulation: frames are encoded, not sent through a channel or
  decoded. There is no on-air or Winlink traffic in this log.
- One incompressible input. Text that the envelope shrinks takes the same
  path as before. The daemon test `cop274_english_text_costs_no_more_on_the_wire`
  checks that 2,000 bytes of English text put no more bytes on the wire than
  before.

### Clean room

The raw fallback follows from this repository's own SPEC §15.5. No other
modem's source was read or ported.
