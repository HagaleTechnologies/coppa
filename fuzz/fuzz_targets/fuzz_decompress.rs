//! COP-310: the compressed-payload envelope, through the engine's public check
//! and through the same two calls `decompress_if_needed` makes.
#![no_main]
use coppa_engine::{CoppaCore, EngineConfig};
use coppa_protocol::compression::{lz4_decompress, HuffmanCodec};
use libfuzzer_sys::fuzz_target;

thread_local! {
    static CORE: CoppaCore = CoppaCore::with_config(EngineConfig {
        compression_enabled: false,
        ..EngineConfig::default()
    });
}

fuzz_target!(|data: &[u8]| {
    let mut framed = vec![0xFE]; // engine.rs COMPRESSION_MARKER
    framed.extend_from_slice(data);
    CORE.with(|core| {
        let _ = core.appears_compressed_with_wrong_profile(&framed);
    });
    if let Ok(huffman) = lz4_decompress(data) {
        assert!(huffman.len() <= 16_384); // lz4::MAX_DECOMPRESS_SIZE
        let codec = HuffmanCodec::new();
        assert!(codec.decode(&huffman).len() <= 8 * huffman.len());
        let _ = codec.try_decode(&huffman);
    }
});
