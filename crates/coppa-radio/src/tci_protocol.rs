//! TCI 2.1 wire format, from the published protocol PDF (§3.1, §3.4, §4.7).
//! Binary data is interpreted as little endian; the PDF does not specify byte order.

use std::fmt;

pub const HEADER_LEN: usize = 64;
pub const MAX_DATA_BYTES: usize = 16_384;
pub const MAX_BLOCK_SAMPLES: u32 = 4_096;

/// Stream kinds from the TCI 2.1 binary header.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamType {
    RxAudio = 1,
    TxAudio = 2,
    TxChrono = 3,
}
/// Sample formats from the TCI 2.1 binary header.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    Int16 = 0,
    Int24 = 1,
    Int32 = 2,
    Float32 = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockError {
    TooShort,
    Receiver,
    Format,
    CodecOrCrc,
    Channels,
    Type,
    SampleRate,
    Length,
    SizeMismatch,
}
impl fmt::Display for BlockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for BlockError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamHeader {
    pub receiver: u32,
    pub sample_rate: u32,
    pub format: u32,
    pub codec: u32,
    pub crc: u32,
    pub length: u32,
    pub stream_type: u32,
    pub channels: u32,
    pub count: u32,
}
impl StreamHeader {
    pub fn parse(bytes: &[u8]) -> Result<Self, BlockError> {
        if bytes.len() < HEADER_LEN {
            return Err(BlockError::TooShort);
        }
        let field =
            |n: usize| u32::from_le_bytes(bytes[n * 4..n * 4 + 4].try_into().expect("four bytes"));
        Ok(Self {
            receiver: field(0),
            sample_rate: field(1),
            format: field(2),
            codec: field(3),
            crc: field(4),
            length: field(5),
            stream_type: field(6),
            channels: field(7),
            count: field(8),
        })
    }
    pub fn write_to(&self, out: &mut [u8; HEADER_LEN]) {
        out.fill(0);
        for (i, value) in [
            self.receiver,
            self.sample_rate,
            self.format,
            self.codec,
            self.crc,
            self.length,
            self.stream_type,
            self.channels,
            self.count,
        ]
        .iter()
        .enumerate()
        {
            out[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
}

pub struct RxBlock<'a> {
    pub header: StreamHeader,
    pub data: &'a [u8],
}
impl RxBlock<'_> {
    pub fn samples(&self) -> impl Iterator<Item = f32> + '_ {
        self.data
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().expect("four bytes")))
    }
}

pub fn parse_rx_block(bytes: &[u8], expected_rate: u32) -> Result<RxBlock<'_>, BlockError> {
    let h = StreamHeader::parse(bytes)?;
    if h.receiver != 0 {
        return Err(BlockError::Receiver);
    }
    if h.format != SampleFormat::Float32 as u32 {
        return Err(BlockError::Format);
    }
    if h.codec != 0 || h.crc != 0 {
        return Err(BlockError::CodecOrCrc);
    }
    if h.channels != 1 {
        return Err(BlockError::Channels);
    }
    if h.stream_type != StreamType::RxAudio as u32 {
        return Err(BlockError::Type);
    }
    if h.sample_rate != expected_rate {
        return Err(BlockError::SampleRate);
    }
    if !(1..=MAX_BLOCK_SAMPLES).contains(&h.length) {
        return Err(BlockError::Length);
    }
    if bytes.len() != HEADER_LEN + h.length as usize * 4 {
        return Err(BlockError::SizeMismatch);
    }
    Ok(RxBlock {
        header: h,
        data: &bytes[HEADER_LEN..],
    })
}

pub fn parse_tx_chrono(bytes: &[u8]) -> Result<u32, BlockError> {
    let h = StreamHeader::parse(bytes)?;
    if h.stream_type != StreamType::TxChrono as u32 {
        return Err(BlockError::Type);
    }
    if !(1..=MAX_BLOCK_SAMPLES).contains(&h.length) {
        return Err(BlockError::Length);
    }
    Ok(h.length)
}

pub fn encode_tx_block(
    buf: &mut Vec<u8>,
    rate: u32,
    count: u32,
    samples: &[f32],
) -> Result<(), BlockError> {
    if samples.is_empty() || samples.len() > MAX_BLOCK_SAMPLES as usize {
        return Err(BlockError::Length);
    }
    let h = StreamHeader {
        receiver: 0,
        sample_rate: rate,
        format: SampleFormat::Float32 as u32,
        codec: 0,
        crc: 0,
        length: samples.len() as u32,
        stream_type: StreamType::TxAudio as u32,
        channels: 1,
        count,
    };
    let mut header = [0; HEADER_LEN];
    h.write_to(&mut header);
    buf.clear();
    buf.extend_from_slice(&header);
    for sample in samples {
        buf.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command<'a> {
    pub name: String,
    pub args: Vec<&'a str>,
}
pub fn parse_text(input: &str) -> Vec<Command<'_>> {
    input
        .split_terminator(';')
        .take(input.matches(';').count())
        .filter_map(|part| {
            let part = part.trim();
            if part.is_empty() {
                return None;
            }
            let (name, args) = part.split_once(':').unwrap_or((part, ""));
            Some(Command {
                name: name.trim().to_ascii_lowercase(),
                args: args
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect(),
            })
        })
        .collect()
}
pub fn parse_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}
pub fn format_command(name: &str, args: &[&str]) -> String {
    if args.is_empty() {
        format!("{name};")
    } else {
        format!("{name}:{};", args.join(","))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rx(n: u32) -> Vec<u8> {
        let mut bytes = vec![0; HEADER_LEN + 4 * n as usize];
        let h = StreamHeader {
            receiver: 0,
            sample_rate: 48_000,
            format: 3,
            codec: 0,
            crc: 0,
            length: n,
            stream_type: 1,
            channels: 1,
            count: 7,
        };
        h.write_to((&mut bytes[..HEADER_LEN]).try_into().unwrap());
        bytes
    }
    #[test]
    fn header_fields_sit_at_the_pdf_offsets() {
        let mut bytes = [0; HEADER_LEN];
        for (i, v) in [0x0101_0101u32, 48_000, 3, 0, 0, 512, 1, 1, 7]
            .iter()
            .enumerate()
        {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let h = StreamHeader::parse(&bytes).unwrap();
        assert_eq!(
            h,
            StreamHeader {
                receiver: 0x0101_0101,
                sample_rate: 48_000,
                format: 3,
                codec: 0,
                crc: 0,
                length: 512,
                stream_type: 1,
                channels: 1,
                count: 7,
            }
        );
        let mut written = [0; HEADER_LEN];
        h.write_to(&mut written);
        assert_eq!(bytes, written);
    }
    #[test]
    fn rx_block_accepts_a_float32_mono_block() {
        let mut b = rx(2);
        b[64..68].copy_from_slice(&0.25f32.to_le_bytes());
        assert_eq!(
            parse_rx_block(&b, 48_000)
                .unwrap()
                .samples()
                .collect::<Vec<_>>(),
            [0.25, 0.0]
        );
    }
    #[test]
    fn rx_block_rejects_each_invalid_field() {
        let cases = [
            (0, 1u32, BlockError::Receiver),
            (2, 0, BlockError::Format),
            (3, 1, BlockError::CodecOrCrc),
            (4, 1, BlockError::CodecOrCrc),
            (7, 2, BlockError::Channels),
            (6, 2, BlockError::Type),
            (1, 24_000, BlockError::SampleRate),
            (5, 0, BlockError::Length),
        ];
        for (field, value, error) in cases {
            let mut b = rx(2);
            b[field * 4..field * 4 + 4].copy_from_slice(&value.to_le_bytes());
            assert!(matches!(parse_rx_block(&b, 48_000), Err(e) if e == error));
        }
        assert!(matches!(
            parse_rx_block(&[0; 63], 48_000),
            Err(BlockError::TooShort)
        ));
        assert!(matches!(
            parse_rx_block(&rx(2)[..67], 48_000),
            Err(BlockError::SizeMismatch)
        ));
    }
    #[test]
    fn tx_chrono_length_is_bounded() {
        for n in [0, 1, 4096, 4097, u32::MAX] {
            let mut b = rx(0);
            b[24..28].copy_from_slice(&3u32.to_le_bytes());
            b[20..24].copy_from_slice(&n.to_le_bytes());
            assert_eq!(parse_tx_chrono(&b).is_ok(), (1..=4096).contains(&n));
        }
    }
    #[test]
    fn text_parser_splits_commands_and_lowercases_names() {
        let c = parse_text("VFO:0,0,14105000;READY;\r\n");
        assert_eq!(c[0].name, "vfo");
        assert_eq!(c[0].args, ["0", "0", "14105000"]);
        assert_eq!(c[1].name, "ready");
        assert_eq!(parse_bool(parse_text("trx:0,TRUE;")[0].args[1]), Some(true));
        assert_eq!(parse_text("VFO:0,,7100000;")[0].args, ["0", "7100000"]);
        assert!(parse_text("READY").is_empty());
    }
    #[test]
    fn tx_block_encoder_writes_a_parseable_tx_audio_block() {
        let mut b = Vec::new();
        encode_tx_block(&mut b, 48_000, 8, &[0.5, 0.0]).unwrap();
        let h = StreamHeader::parse(&b).unwrap();
        assert_eq!((h.stream_type, h.length, h.count), (2, 2, 8));
        assert_eq!(b.len(), 72);
    }
    #[test]
    fn parsers_never_panic_on_arbitrary_bytes() {
        let mut seed = 1234567u32;
        for n in 0..20_000 {
            let len = n % 17_001;
            let mut b = Vec::with_capacity(len);
            for _ in 0..len {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                b.push(seed as u8);
            }
            let _ = StreamHeader::parse(&b);
            let _ = parse_rx_block(&b, 48_000);
            let _ = parse_tx_chrono(&b);
            let _ = parse_text(&String::from_utf8_lossy(&b));
        }
    }
}
