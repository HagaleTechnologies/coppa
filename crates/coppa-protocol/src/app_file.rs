//! COP-280: one-file transfers to the session peer (SPEC §23.9).
//!
//! Five `AppProtocol::FileTransfer` records travel on a session's stream 1
//! ([`crate::app_stream::APP_STREAM`]) next to chat: OFFER, ACCEPT, DECLINE,
//! DATA and CANCEL. Each payload starts `[kind: u8][transfer_id: u8]`. A peer
//! that predates these records skips them by the record length (SPEC §23.5
//! rule 3), so no capability bit is needed.
//!
//! This module holds the record codec, the file-name rule, the SHA-256 helper
//! and the receiver's in-order assembler. No clock and no I/O, so it builds
//! for `wasm32-unknown-unknown`.

use sha2::{Digest, Sha256};

use crate::app::{AppPdu, AppProtocol};
use crate::app_stream::encode_record;
use crate::error::ProtocolError;

/// Largest file a station offers or accepts, in bytes.
pub const FILE_MAX_BYTES: usize = 65_536;
/// Longest base64 text that can decode to [`FILE_MAX_BYTES`] (4 * ceil(n / 3)).
pub const FILE_MAX_BASE64_LEN: usize = 87_384;
/// Longest sanitised file name, in UTF-8 bytes.
pub const FILE_NAME_MAX_BYTES: usize = 64;
/// Most file bytes one DATA record carries.
pub const FILE_DATA_MAX_BYTES: usize = 256;
/// Bytes a DATA record adds around its data: record length (2), `AppPdu`
/// header (4), kind (1), transfer id (1) and offset (4).
pub const FILE_RECORD_OVERHEAD: usize = 12;
/// Seconds an offer waits for an answer.
pub const FILE_OFFER_TIMEOUT_S: u64 = 120;

const KIND_OFFER: u8 = 1;
const KIND_ACCEPT: u8 = 2;
const KIND_DECLINE: u8 = 3;
const KIND_DATA: u8 = 4;
const KIND_CANCEL: u8 = 5;

/// Why a receiver declined an offer (DECLINE `reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclineReason {
    /// 0: the receiver's user declined.
    Declined = 0,
    /// 1: the receiver already has an incoming transfer.
    Busy = 1,
    /// 2: the offer is outside the receiver's limits.
    Refused = 2,
}

impl DeclineReason {
    /// Decode a reason byte; an unknown value is [`DeclineReason::Declined`].
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Busy,
            2 => Self::Refused,
            _ => Self::Declined,
        }
    }
}

/// Which end of the file the station sending a CANCEL is (CANCEL `role`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRole {
    /// 0: the CANCEL's sender is the file's sender.
    Sender = 0,
    /// 1: the CANCEL's sender is the file's receiver.
    Receiver = 1,
}

impl FileRole {
    /// Decode a role byte; any value other than 1 is [`FileRole::Sender`].
    pub fn from_u8(v: u8) -> Self {
        if v == 1 {
            Self::Receiver
        } else {
            Self::Sender
        }
    }
}

/// Why a transfer was cancelled (CANCEL `reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelReason {
    /// 0: cancelled by the user.
    Cancelled = 0,
    /// 1: the offer was not answered in time.
    Unanswered = 1,
    /// 2: the receiver refused file data.
    DataRefused = 2,
    /// 3: the received file does not match its SHA-256.
    HashMismatch = 3,
}

impl CancelReason {
    /// Decode a reason byte; an unknown value is [`CancelReason::Cancelled`].
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Unanswered,
            2 => Self::DataRefused,
            3 => Self::HashMismatch,
            _ => Self::Cancelled,
        }
    }
}

/// One file-transfer record payload (SPEC §23.9.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRecord {
    /// Kind 1: the sender offers a file.
    Offer {
        /// Sender-chosen 8-bit id.
        transfer_id: u8,
        /// File size in bytes.
        size: u32,
        /// SHA-256 of the whole file.
        sha256: [u8; 32],
        /// Raw name bytes; a sender passes an already-sanitised name.
        name: Vec<u8>,
    },
    /// Kind 2: the receiver accepts the waiting offer.
    Accept {
        /// The offer's id.
        transfer_id: u8,
    },
    /// Kind 3: the receiver declines the offer.
    Decline {
        /// The offer's id.
        transfer_id: u8,
        /// Why.
        reason: DeclineReason,
    },
    /// Kind 4: file bytes at `offset`.
    Data {
        /// The transfer's id.
        transfer_id: u8,
        /// Offset of `data[0]` in the file.
        offset: u32,
        /// 1 or more file bytes.
        data: Vec<u8>,
    },
    /// Kind 5: either side ends the transfer.
    Cancel {
        /// The transfer's id.
        transfer_id: u8,
        /// Which end the CANCEL's sender is.
        role: FileRole,
        /// Why.
        reason: CancelReason,
    },
}

impl FileRecord {
    /// The record's 8-bit transfer id.
    pub fn transfer_id(&self) -> u8 {
        match self {
            Self::Offer { transfer_id, .. }
            | Self::Accept { transfer_id }
            | Self::Decline { transfer_id, .. }
            | Self::Data { transfer_id, .. }
            | Self::Cancel { transfer_id, .. } => *transfer_id,
        }
    }

    /// Encode the payload (without the `AppPdu` header).
    ///
    /// # Errors
    ///
    /// [`ProtocolError::FileRecordMalformed`] when an OFFER name is longer
    /// than 255 bytes.
    pub fn to_payload(&self) -> Result<Vec<u8>, ProtocolError> {
        let mut out = Vec::new();
        match self {
            Self::Offer {
                transfer_id,
                size,
                sha256,
                name,
            } => {
                let name_len =
                    u8::try_from(name.len()).map_err(|_| ProtocolError::FileRecordMalformed {
                        kind: KIND_OFFER,
                        len: name.len(),
                    })?;
                out.extend_from_slice(&[KIND_OFFER, *transfer_id]);
                out.extend_from_slice(&size.to_be_bytes());
                out.extend_from_slice(sha256);
                out.push(name_len);
                out.extend_from_slice(name);
            }
            Self::Accept { transfer_id } => out.extend_from_slice(&[KIND_ACCEPT, *transfer_id]),
            Self::Decline {
                transfer_id,
                reason,
            } => out.extend_from_slice(&[KIND_DECLINE, *transfer_id, *reason as u8]),
            Self::Data {
                transfer_id,
                offset,
                data,
            } => {
                out.extend_from_slice(&[KIND_DATA, *transfer_id]);
                out.extend_from_slice(&offset.to_be_bytes());
                out.extend_from_slice(data);
            }
            Self::Cancel {
                transfer_id,
                role,
                reason,
            } => out.extend_from_slice(&[KIND_CANCEL, *transfer_id, *role as u8, *reason as u8]),
        }
        Ok(out)
    }

    /// Encode a whole stream 1 record: `[length: u16 BE][30 00 00 01][payload]`.
    ///
    /// # Errors
    ///
    /// The [`FileRecord::to_payload`] and [`encode_record`] errors.
    pub fn to_record(&self) -> Result<Vec<u8>, ProtocolError> {
        encode_record(&AppPdu::new(AppProtocol::FileTransfer, self.to_payload()?))
    }

    /// Decode a `FileTransfer` payload. Bytes after the defined fields of
    /// kinds 1, 2, 3 and 5 are ignored.
    ///
    /// # Errors
    ///
    /// [`ProtocolError::FileRecordMalformed`] when the payload is too short
    /// for its kind (or a DATA record has no data), and
    /// [`ProtocolError::UnknownFileRecord`] for kinds 0 and 6 to 255.
    pub fn from_payload(p: &[u8]) -> Result<Self, ProtocolError> {
        let Some((&kind, rest)) = p.split_first() else {
            return Err(ProtocolError::FileRecordMalformed { kind: 0, len: 0 });
        };
        if !(KIND_OFFER..=KIND_CANCEL).contains(&kind) {
            return Err(ProtocolError::UnknownFileRecord { kind });
        }
        let bad = || ProtocolError::FileRecordMalformed { kind, len: p.len() };
        let Some((&transfer_id, rest)) = rest.split_first() else {
            return Err(bad());
        };
        match kind {
            KIND_OFFER => {
                if rest.len() < 4 + 32 + 1 {
                    return Err(bad());
                }
                let size = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]);
                let mut sha256 = [0u8; 32];
                sha256.copy_from_slice(&rest[4..36]);
                let name_len = usize::from(rest[36]);
                let name = rest.get(37..37 + name_len).ok_or_else(bad)?.to_vec();
                Ok(Self::Offer {
                    transfer_id,
                    size,
                    sha256,
                    name,
                })
            }
            KIND_ACCEPT => Ok(Self::Accept { transfer_id }),
            KIND_DECLINE => {
                let reason = *rest.first().ok_or_else(bad)?;
                Ok(Self::Decline {
                    transfer_id,
                    reason: DeclineReason::from_u8(reason),
                })
            }
            KIND_DATA => {
                if rest.len() < 5 {
                    return Err(bad());
                }
                let offset = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]);
                Ok(Self::Data {
                    transfer_id,
                    offset,
                    data: rest[4..].to_vec(),
                })
            }
            _ => {
                if rest.len() < 2 {
                    return Err(bad());
                }
                Ok(Self::Cancel {
                    transfer_id,
                    role: FileRole::from_u8(rest[0]),
                    reason: CancelReason::from_u8(rest[1]),
                })
            }
        }
    }
}

/// Check a file's size: 1 to [`FILE_MAX_BYTES`] bytes.
///
/// # Errors
///
/// [`ProtocolError::FileEmpty`] for 0 bytes and
/// [`ProtocolError::FileTooLarge`] above the limit.
pub fn check_file_size(len: usize) -> Result<(), ProtocolError> {
    if len == 0 {
        return Err(ProtocolError::FileEmpty);
    }
    if len > FILE_MAX_BYTES {
        return Err(ProtocolError::FileTooLarge {
            len,
            max: FILE_MAX_BYTES,
        });
    }
    Ok(())
}

/// The bidirectional, zero-width and line-breaking characters the name rule
/// removes besides `char::is_control` (SPEC §23.9.2).
fn is_hidden_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

/// Make a peer-supplied file name safe to show (SPEC §23.9.2).
///
/// Keeps the text after the last `/` or `\`, removes control characters and
/// the bidirectional and zero-width format characters, trims whitespace and
/// leading dots, cuts to [`FILE_NAME_MAX_BYTES`] on a character boundary and
/// returns `file` when nothing is left.
pub fn sanitize_file_name(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let base = text.rsplit(['/', '\\']).next().unwrap_or("");
    let kept: String = base
        .chars()
        .filter(|c| !c.is_control() && !is_hidden_format_char(*c))
        .collect();
    let trimmed = kept
        .trim()
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace());
    let mut out = String::new();
    for c in trimmed.chars() {
        if out.len() + c.len_utf8() > FILE_NAME_MAX_BYTES {
            break;
        }
        out.push(c);
    }
    let out = out.trim_end().to_string();
    if out.is_empty() {
        "file".to_string()
    } else {
        out
    }
}

/// SHA-256 of `bytes` (FIPS 180-4). Detects accidental corruption only; it
/// does not authenticate the sender.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Lowercase hex of a SHA-256 digest.
pub fn sha256_hex(digest: &[u8; 32]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Why a receiver refused a DATA record or the finished file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileDataError {
    /// The offset is not the number of bytes received so far.
    OutOfOrder,
    /// The data runs past the offered size.
    BeyondSize,
    /// The DATA record carries no bytes.
    Empty,
    /// Every byte arrived but the SHA-256 does not match the offer.
    HashMismatch,
}

/// The receiver's in-order assembler for one accepted file.
#[derive(Debug, Clone)]
pub struct IncomingFile {
    size: u32,
    sha256: [u8; 32],
    buf: Vec<u8>,
}

impl IncomingFile {
    /// Start assembling a file of `size` bytes with digest `sha256`.
    pub fn new(size: u32, sha256: [u8; 32]) -> Self {
        Self {
            size,
            sha256,
            buf: Vec::new(),
        }
    }

    /// Bytes received so far.
    pub fn received(&self) -> u32 {
        u32::try_from(self.buf.len()).unwrap_or(u32::MAX)
    }

    /// The offered size.
    pub fn size(&self) -> u32 {
        self.size
    }

    /// Add DATA at `offset`. Returns the whole file once its last byte
    /// arrived and the SHA-256 matched.
    ///
    /// # Errors
    ///
    /// A [`FileDataError`] for empty, out-of-order or oversized data, or a
    /// digest mismatch on the last byte.
    pub fn push(&mut self, offset: u32, data: &[u8]) -> Result<Option<Vec<u8>>, FileDataError> {
        if data.is_empty() {
            return Err(FileDataError::Empty);
        }
        if offset != self.received() {
            return Err(FileDataError::OutOfOrder);
        }
        if self.buf.len() + data.len() > self.size as usize {
            return Err(FileDataError::BeyondSize);
        }
        self.buf.extend_from_slice(data);
        if self.buf.len() < self.size as usize {
            return Ok(None);
        }
        if sha256(&self.buf) != self.sha256 {
            return Err(FileDataError::HashMismatch);
        }
        Ok(Some(std::mem::take(&mut self.buf)))
    }
}

/// Reasons and errors a station reports for a file transfer (`reason` of a
/// final `file_state`, or a WebSocket `error`).
pub mod file_reason {
    pub use crate::app_stream::chat_reason::{NO_SESSION, SESSION_CLOSING};

    /// A `file_offer` whose base64 is longer than any 64 KiB file.
    pub const BASE64_TOO_LONG: &str = "The file is over the 65536-byte limit";
    /// The session did not negotiate `app_messages`.
    pub const PEER_WITHOUT_FILES: &str = "The peer's coppad does not accept files: it needs coppad 0.19.0 or later with its WebSocket API enabled";
    /// An outgoing transfer is already live.
    pub const OUTGOING_BUSY: &str = "A file transfer to the peer is already in progress";
    /// The session ended with the transfer live.
    pub const SESSION_ENDED: &str = "The session ended before the transfer finished";
    /// Sender: the peer declined.
    pub const PEER_DECLINED: &str = "The peer declined the file";
    /// Sender: the peer already has an incoming transfer.
    pub const PEER_BUSY: &str = "The peer is already receiving a file";
    /// Sender: the offer is outside the peer's limits.
    pub const PEER_REFUSED_OFFER: &str =
        "The peer refused the offer: it is outside the peer's limits";
    /// Sender: no answer within the offer timeout.
    pub const SENDER_UNANSWERED: &str =
        "The peer did not answer within 120 seconds; its coppad may not accept files";
    /// Either side: cancelled by a local client.
    pub const CANCELLED_HERE: &str = "Cancelled on this station";
    /// Either side: the peer sent CANCEL reason 0.
    pub const PEER_CANCELLED: &str = "The peer cancelled the transfer";
    /// Sender: the peer refused file data.
    pub const PEER_REFUSED_DATA: &str = "The peer refused the file data";
    /// Sender: the peer's copy failed the SHA-256 check.
    pub const PEER_HASH_MISMATCH: &str = "The peer's copy does not match the SHA-256";
    /// Receiver: declined by a local client.
    pub const DECLINED_HERE: &str = "Declined on this station";
    /// Receiver: nobody answered within the offer timeout.
    pub const RECEIVER_UNANSWERED: &str = "Nobody answered the offer within 120 seconds";
    /// Receiver: the sender withdrew an unanswered offer.
    pub const PEER_WITHDREW: &str = "The peer withdrew the offer: no answer within 120 seconds";
    /// Receiver: DATA that was not accepted, out of order or too long.
    pub const BAD_DATA: &str =
        "The peer sent file data that was not accepted, out of order or beyond the offered size";
    /// Receiver: the assembled file failed its SHA-256 check.
    pub const HASH_MISMATCH: &str = "The received file does not match its SHA-256";

    /// `file_accept` or `file_decline` for an id that is not waiting.
    pub fn no_offer_waiting(transfer_id: u64) -> String {
        format!("No file offer with transfer_id {transfer_id} is waiting")
    }

    /// `file_cancel` for an id that is not live.
    pub fn no_transfer(transfer_id: u64) -> String {
        format!("No file transfer with transfer_id {transfer_id} is in progress")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_stream::RecordReader;

    fn all_kinds() -> Vec<FileRecord> {
        vec![
            FileRecord::Offer {
                transfer_id: 1,
                size: 3,
                sha256: sha256(b"abc"),
                name: b"abc.txt".to_vec(),
            },
            FileRecord::Accept { transfer_id: 2 },
            FileRecord::Decline {
                transfer_id: 3,
                reason: DeclineReason::Busy,
            },
            FileRecord::Data {
                transfer_id: 4,
                offset: 256,
                data: vec![1, 2, 3],
            },
            FileRecord::Cancel {
                transfer_id: 5,
                role: FileRole::Receiver,
                reason: CancelReason::HashMismatch,
            },
        ]
    }

    #[test]
    fn every_record_kind_round_trips() {
        let mut stream = Vec::new();
        for r in all_kinds() {
            stream.extend(r.to_record().unwrap());
        }
        let mut reader = RecordReader::default();
        let got: Vec<FileRecord> = reader
            .push(&stream)
            .into_iter()
            .map(|pdu| {
                let pdu = pdu.unwrap();
                assert_eq!(pdu.protocol, AppProtocol::FileTransfer);
                FileRecord::from_payload(&pdu.payload).unwrap()
            })
            .collect();
        assert_eq!(got, all_kinds());
    }

    #[test]
    fn truncated_and_unknown_records_are_typed_errors() {
        for r in all_kinds() {
            let p = r.to_payload().unwrap();
            // DATA with its bytes cut off entirely; every other kind one
            // byte short.
            let short = if matches!(r, FileRecord::Data { .. }) {
                &p[..6]
            } else {
                &p[..p.len() - 1]
            };
            assert!(
                matches!(
                    FileRecord::from_payload(short),
                    Err(ProtocolError::FileRecordMalformed { .. })
                ),
                "{r:?}"
            );
        }
        assert!(matches!(
            FileRecord::from_payload(&[]),
            Err(ProtocolError::FileRecordMalformed { .. })
        ));
        // OFFER whose name_len runs past the payload.
        let mut offer = all_kinds()[0].to_payload().unwrap();
        offer[38] = 200;
        assert!(matches!(
            FileRecord::from_payload(&offer),
            Err(ProtocolError::FileRecordMalformed { kind: 1, .. })
        ));
        for kind in [0u8, 6, 7, 128, 255] {
            assert!(matches!(
                FileRecord::from_payload(&[kind, 1, 0, 0]),
                Err(ProtocolError::UnknownFileRecord { kind: k }) if k == kind
            ));
        }
    }

    #[test]
    fn trailing_bytes_after_known_fields_are_ignored() {
        for r in all_kinds() {
            if matches!(r, FileRecord::Data { .. }) {
                continue;
            }
            let mut p = r.to_payload().unwrap();
            p.extend_from_slice(&[9, 9, 9]);
            assert_eq!(FileRecord::from_payload(&p).unwrap(), r);
        }
        assert_eq!(
            FileRecord::from_payload(&[3, 1, 77]).unwrap(),
            FileRecord::Decline {
                transfer_id: 1,
                reason: DeclineReason::Declined
            }
        );
    }

    #[test]
    fn sanitize_file_name_examples() {
        let cases: &[(&[u8], &str)] = &[
            (b"../../etc/passwd\x07", "passwd"),
            (b"..\\..\\boot.ini", "boot.ini"),
            (b"  .profile ", "profile"),
            ("evil\u{202E}txt.exe".as_bytes(), "eviltxt.exe"),
            (b"..", "file"),
            (b"", "file"),
            (b"report.txt", "report.txt"),
            ("a\u{200B}b\u{FEFF}c".as_bytes(), "abc"),
            ("in\u{2028}voice\u{2029}.txt".as_bytes(), "invoice.txt"),
            (
                "re\u{2060}po\u{061C}rt\u{206A}.txt".as_bytes(),
                "report.txt",
            ),
            (b"dir/", "file"),
        ];
        for (raw, want) in cases {
            assert_eq!(sanitize_file_name(raw), *want, "{raw:?}");
        }
        let long = "é".repeat(40);
        assert_eq!(sanitize_file_name(long.as_bytes()), "é".repeat(32));
        let s = sanitize_file_name(&[0xff, b'a', 0x1b, b'/', 0x0a, b'b']);
        assert_eq!(s, "b");
    }

    #[test]
    fn incoming_file_accepts_in_order_data_and_checks_the_hash() {
        let file = b"hello world".to_vec();
        let mut inc = IncomingFile::new(11, sha256(&file));
        assert_eq!(inc.push(3, b"lo"), Err(FileDataError::OutOfOrder));
        assert_eq!(inc.push(0, b""), Err(FileDataError::Empty));
        assert_eq!(inc.push(0, b"hello"), Ok(None));
        assert_eq!(inc.received(), 5);
        assert_eq!(inc.push(5, b" world!"), Err(FileDataError::BeyondSize));
        assert_eq!(inc.push(5, b" world"), Ok(Some(file.clone())));

        let mut bad = IncomingFile::new(3, sha256(b"abc"));
        assert_eq!(bad.push(0, b"abd"), Err(FileDataError::HashMismatch));
    }

    #[test]
    fn offer_limits_are_checked() {
        assert!(matches!(check_file_size(0), Err(ProtocolError::FileEmpty)));
        assert!(check_file_size(1).is_ok());
        assert!(check_file_size(FILE_MAX_BYTES).is_ok());
        let err = check_file_size(65_537).unwrap_err();
        assert!(matches!(
            err,
            ProtocolError::FileTooLarge {
                len: 65_537,
                max: 65_536
            }
        ));
        assert_eq!(
            err.to_string(),
            "The file is 65537 bytes; the limit is 65536"
        );
        assert_eq!(ProtocolError::FileEmpty.to_string(), "The file is empty");
        assert_eq!(FILE_MAX_BASE64_LEN, FILE_MAX_BYTES.div_ceil(3) * 4);
    }

    #[test]
    fn sha256_matches_the_fips_known_answer() {
        assert_eq!(
            sha256_hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
