//! COP-280: the pure session-link state for one-file transfers (SPEC §23.9).
//!
//! The event loop owns the clock, the pushes and the radio; this module owns
//! what goes into stream 1 and in what order: the delivery-tracker item
//! type, the scheduler that decides which stream the next segment carries,
//! and the just-in-time DATA pull (SPEC §23.9.3). Nothing here touches the
//! file system.

use std::collections::VecDeque;
use std::time::Instant;

use coppa_protocol::app_file::{
    FileRecord, IncomingFile, FILE_DATA_MAX_BYTES, FILE_RECORD_OVERHEAD,
};
use coppa_protocol::app_stream::DeliveryTracker;

/// What a run of stream 1 bytes belongs to, so the peer's ACK can release
/// it (ADR-015 D4). Every byte appended to `app_backlog` is registered in
/// the tracker at the same moment, in the same order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppItem {
    /// A chat message, by its station-local `message_id`.
    Chat(u64),
    /// The OFFER of outgoing transfer `transfer` (station-local id). Its
    /// acknowledgement starts the sender's 120 s offer timer.
    FileOffer { transfer: u64 },
    /// DATA of outgoing transfer `transfer` that ends at file offset `end`.
    FileData { transfer: u64, end: u32 },
    /// ACCEPT, DECLINE or CANCEL: nothing to report on acknowledgement.
    FileControl,
}

/// Which kind of data segment went last, for the alternation rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DataTurn {
    /// The last data segment carried host bytes (stream 0).
    Host,
    /// The last data segment carried file DATA (stream 1).
    File,
}

/// What the next session segment carries (ADR-015 D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// Stream 1 with chat or file control records waiting (any DATA prefix
    /// goes first).
    App,
    /// Stream 0 host bytes.
    Host,
    /// Stream 1 file DATA, pulled just in time.
    FileData,
    /// Nothing waits.
    Idle,
}

/// The scheduler (ADR-015 D3, SPEC §23.9.3). `app_len` is the length of
/// `app_backlog`, `app_data_prefix` the DATA bytes at its front, `host_len`
/// the host backlog, `file_waiting` whether an accepted outgoing file still
/// has bytes to pull, and `last` the kind of the last data segment.
pub(crate) fn next_segment_source(
    app_len: usize,
    app_data_prefix: usize,
    host_len: usize,
    file_waiting: bool,
    last: DataTurn,
) -> Source {
    if app_len > app_data_prefix {
        return Source::App;
    }
    let file = file_waiting || app_data_prefix > 0;
    match (host_len > 0, file) {
        (true, true) if last == DataTurn::File => Source::Host,
        (true, true) => Source::FileData,
        (true, false) => Source::Host,
        (false, true) => Source::FileData,
        (false, false) => Source::Idle,
    }
}

/// Where an outgoing transfer stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutgoingState {
    /// The OFFER is queued or sent. `delivered_at` is when the peer's ACK
    /// covered its last byte, the start of the 120 s offer timer.
    Offered { delivered_at: Option<Instant> },
    /// The peer accepted; DATA flows.
    Sending,
}

/// This station's one outgoing transfer.
#[derive(Debug, Clone)]
pub(crate) struct OutgoingFile {
    /// The WebSocket `transfer_id`.
    pub local_id: u64,
    /// The 8-bit id on the air.
    pub wire_id: u8,
    /// The sanitised name.
    pub name: String,
    /// The whole file.
    pub data: Vec<u8>,
    /// Its SHA-256.
    pub sha256: [u8; 32],
    pub state: OutgoingState,
    /// File bytes already appended to `app_backlog` as DATA.
    pub pulled: u32,
    /// File bytes the peer acknowledged.
    pub acked: u32,
    /// The peer's callsign.
    pub remote: String,
}

impl OutgoingFile {
    /// The file size.
    pub fn size(&self) -> u32 {
        u32::try_from(self.data.len()).unwrap_or(u32::MAX)
    }

    /// Whether DATA is waiting to be pulled.
    pub fn wants_data(&self) -> bool {
        self.state == OutgoingState::Sending && (self.pulled as usize) < self.data.len()
    }

    /// A transfer the peer already accepted, for scheduling tests that skip
    /// the handshake.
    #[cfg(test)]
    pub fn accepted(local_id: u64, wire_id: u8, data: Vec<u8>, remote: &str) -> Self {
        let sha256 = coppa_protocol::app_file::sha256(&data);
        Self {
            local_id,
            wire_id,
            name: "test.bin".to_string(),
            data,
            sha256,
            state: OutgoingState::Sending,
            pulled: 0,
            acked: 0,
            remote: remote.to_string(),
        }
    }
}

/// Where an incoming transfer stands.
#[derive(Debug, Clone)]
pub(crate) enum IncomingPhase {
    /// The offer waits for a client's answer since `since`.
    Waiting { since: Instant },
    /// Accepted; the assembler holds the bytes received so far.
    Receiving(IncomingFile),
}

/// This station's one incoming transfer.
#[derive(Debug, Clone)]
pub(crate) struct IncomingFileState {
    /// The WebSocket `transfer_id`.
    pub local_id: u64,
    /// The peer's 8-bit id.
    pub wire_id: u8,
    /// The sanitised name.
    pub name: String,
    pub size: u32,
    pub sha256: [u8; 32],
    /// The peer's callsign.
    pub remote: String,
    pub phase: IncomingPhase,
}

impl IncomingFileState {
    /// Bytes received so far.
    pub fn received(&self) -> u32 {
        match &self.phase {
            IncomingPhase::Waiting { .. } => 0,
            IncomingPhase::Receiving(file) => file.received(),
        }
    }
}

/// Append DATA records for `file` to `app_backlog` until it holds at least
/// `budget` bytes or the file has nothing left to pull (ADR-015 D3). Each
/// record carries `min(256, bytes left, max(1, budget - backlog - 12))`
/// bytes and is registered as [`AppItem::FileData`] in append order. The
/// caller only pulls when `app_backlog` holds nothing but DATA, so DATA
/// stays a prefix and `app_backlog_data` counts it.
pub(crate) fn pull_file_data(
    file: &mut OutgoingFile,
    budget: usize,
    app_backlog: &mut VecDeque<u8>,
    app_backlog_data: &mut usize,
    tracker: &mut DeliveryTracker<AppItem>,
) {
    while file.wants_data() && app_backlog.len() < budget {
        let start = file.pulled as usize;
        let left = file.data.len() - start;
        let room = budget
            .saturating_sub(app_backlog.len() + FILE_RECORD_OVERHEAD)
            .max(1);
        let n = FILE_DATA_MAX_BYTES.min(left).min(room);
        let record = FileRecord::Data {
            transfer_id: file.wire_id,
            offset: file.pulled,
            data: file.data[start..start + n].to_vec(),
        }
        .to_record();
        let Ok(record) = record else {
            tracing::error!(n, "File DATA record failed to encode");
            return;
        };
        app_backlog.extend(record.iter().copied());
        *app_backlog_data += record.len();
        file.pulled += n as u32;
        tracker.queue(
            AppItem::FileData {
                transfer: file.local_id,
                end: file.pulled,
            },
            record.len(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use coppa_protocol::app_stream::RecordReader;

    #[test]
    fn next_segment_source_follows_the_table() {
        use DataTurn::{File, Host};
        // Chat or control waiting goes first, whatever else waits.
        assert_eq!(next_segment_source(10, 0, 0, false, File), Source::App);
        assert_eq!(next_segment_source(10, 4, 100, true, Host), Source::App);
        assert_eq!(next_segment_source(10, 4, 100, true, File), Source::App);
        // Host and file both waiting alternate.
        assert_eq!(next_segment_source(0, 0, 100, true, File), Source::Host);
        assert_eq!(next_segment_source(0, 0, 100, true, Host), Source::FileData);
        // A DATA prefix alone counts as file data waiting.
        assert_eq!(
            next_segment_source(30, 30, 100, false, Host),
            Source::FileData
        );
        assert_eq!(next_segment_source(30, 30, 100, false, File), Source::Host);
        assert_eq!(
            next_segment_source(30, 30, 0, false, File),
            Source::FileData
        );
        // Only one waiting.
        assert_eq!(next_segment_source(0, 0, 100, false, Host), Source::Host);
        assert_eq!(next_segment_source(0, 0, 0, true, File), Source::FileData);
        assert_eq!(next_segment_source(0, 0, 0, false, Host), Source::Idle);
        assert_eq!(next_segment_source(0, 0, 0, false, File), Source::Idle);
    }

    #[test]
    fn pulled_data_fills_the_segment_budget() {
        for &budget in &[10usize, 43, 520, 4_075] {
            for &size in &[1usize, 184, 3_000] {
                for &prefix in &[0usize, 30] {
                    let data: Vec<u8> = (0..size).map(|i| (i * 7 + 3) as u8).collect();
                    let mut file = OutgoingFile::accepted(1, 9, data.clone(), "W1AW");
                    let mut backlog = VecDeque::new();
                    let mut tracker = DeliveryTracker::<AppItem>::default();
                    let mut data_len = 0;
                    if prefix > 0 {
                        // An existing DATA prefix: 18 file bytes in one record.
                        pull_file_data(
                            &mut file,
                            prefix,
                            &mut backlog,
                            &mut data_len,
                            &mut tracker,
                        );
                    }
                    let before = backlog.len();
                    let pulled_before = file.pulled;
                    let tracked_before = tracker.pending();
                    pull_file_data(&mut file, budget, &mut backlog, &mut data_len, &mut tracker);
                    assert_eq!(data_len, backlog.len(), "DATA is the whole backlog");
                    let all_pulled = file.pulled as usize == size;
                    assert!(
                        backlog.len() >= budget || all_pulled,
                        "budget {budget} size {size} prefix {prefix}: {} bytes",
                        backlog.len()
                    );
                    if before <= budget {
                        assert!(
                            backlog.len() <= budget + FILE_RECORD_OVERHEAD || before >= budget,
                            "budget {budget} size {size} prefix {prefix}: overshoot {}",
                            backlog.len()
                        );
                    }
                    // Every record parses, has 1..=256 bytes and contiguous
                    // offsets, and is tracked in order.
                    let bytes: Vec<u8> = backlog.iter().copied().collect();
                    let mut reader = RecordReader::default();
                    let mut expected_offset = 0u32;
                    let mut ends = Vec::new();
                    for pdu in reader.push(&bytes) {
                        let pdu = pdu.expect("record parses");
                        match FileRecord::from_payload(&pdu.payload).expect("file record") {
                            FileRecord::Data {
                                transfer_id,
                                offset,
                                data: chunk,
                            } => {
                                assert_eq!(transfer_id, 9);
                                assert_eq!(offset, expected_offset);
                                assert!((1..=FILE_DATA_MAX_BYTES).contains(&chunk.len()));
                                assert_eq!(
                                    chunk,
                                    data[offset as usize..offset as usize + chunk.len()]
                                );
                                expected_offset += chunk.len() as u32;
                                ends.push(expected_offset);
                            }
                            other => panic!("expected DATA, got {other:?}"),
                        }
                    }
                    assert_eq!(expected_offset, file.pulled);
                    let new_ends: Vec<u32> =
                        ends.into_iter().filter(|&e| e > pulled_before).collect();
                    assert_eq!(tracker.pending() - tracked_before, new_ends.len());
                    let tracked: Vec<AppItem> = tracker
                        .pending_ids()
                        .skip(tracked_before)
                        .copied()
                        .collect();
                    let expected: Vec<AppItem> = new_ends
                        .iter()
                        .map(|&end| AppItem::FileData { transfer: 1, end })
                        .collect();
                    assert_eq!(tracked, expected);
                }
            }
        }
    }

    #[test]
    fn an_offered_file_pulls_nothing() {
        let mut file = OutgoingFile::accepted(1, 1, vec![1; 100], "W1AW");
        file.state = OutgoingState::Offered { delivered_at: None };
        let mut backlog = VecDeque::new();
        let mut tracker = DeliveryTracker::<AppItem>::default();
        let mut data_len = 0;
        pull_file_data(&mut file, 500, &mut backlog, &mut data_len, &mut tracker);
        assert!(backlog.is_empty());
        assert_eq!(tracker.pending(), 0);
    }
}
