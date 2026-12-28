//! COP-310: KISS one-shot and streaming decoders. Input: `<step:u8><stream>`;
//! the stream reaches the streaming decoder in `step`-byte chunks.
#![no_main]
use coppa_host::kiss::{kiss_decode, KissDecoder, KissFrame};
use libfuzzer_sys::fuzz_target;

fn bounded(frames: &[KissFrame]) {
    for f in frames {
        if let KissFrame::Data(payload) = f {
            assert!(payload.len() <= 64 * 1024); // kiss::MAX_KISS_FRAME_LEN
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let (&step, stream) = data.split_first().unwrap_or((&1, &[]));
    let whole = kiss_decode(stream);
    assert!(whole.len() <= stream.len());
    bounded(&whole);
    let mut decoder = KissDecoder::new();
    let mut count = 0;
    for chunk in stream.chunks(usize::from(step).max(1)) {
        let frames = decoder.push(chunk);
        bounded(&frames);
        count += frames.len();
    }
    assert!(count <= stream.len());
});
