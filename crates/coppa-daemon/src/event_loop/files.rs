//! COP-280: one-file transfers to the session peer (SPEC §23.9, ADR-016).
//!
//! The WebSocket request handlers, the file-record handling, the 120 s offer
//! timers and the pushes. Nothing in this module touches the file system: a
//! finished file goes to the WebSocket clients as base64 and is dropped.

use super::*;
use crate::session_files::{IncomingPhase, OutgoingState};
use coppa_protocol::app_file::{
    self, CancelReason, DeclineReason, FileDataError, FileRecord, FileRole, IncomingFile,
    FILE_MAX_BYTES, FILE_NAME_MAX_BYTES, FILE_OFFER_TIMEOUT_S,
};

/// The state a file push reports, whether or not the WebSocket API is built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FileState {
    Accepted,
    Delivered,
    Complete,
    Declined,
    Unanswered,
    Cancelled,
    Failed,
}

/// One transfer's identity, as every file push carries it.
#[derive(Debug, Clone)]
pub(super) struct FileView {
    id: u64,
    out: bool,
    name: String,
    size: u32,
    sha256: [u8; 32],
    remote: String,
}

impl FileView {
    fn of_out(file: &OutgoingFile) -> Self {
        Self {
            id: file.local_id,
            out: true,
            name: file.name.clone(),
            size: file.size(),
            sha256: file.sha256,
            remote: file.remote.clone(),
        }
    }

    fn of_in(file: &IncomingFileState) -> Self {
        Self {
            id: file.local_id,
            out: false,
            name: file.name.clone(),
            size: file.size,
            sha256: file.sha256,
            remote: file.remote.clone(),
        }
    }
}

/// Append one file record to the link's stream 1 backlog and register it in
/// the tracker at the same moment (ADR-016 D4).
fn queue_file_record(link: &mut SessionLink, record: &FileRecord, item: AppItem) {
    match record.to_record() {
        Ok(bytes) => {
            link.app_backlog.extend(bytes.iter().copied());
            link.app_tx.queue(item, bytes.len());
        }
        Err(error) => tracing::error!(%error, "File record failed to encode"),
    }
}

/// COP-280: drop the outgoing file's DATA records that are queued but not
/// yet started, so a transfer that ended sends no more of its bytes. A
/// record the in-flight segment already cut into stays, to keep stream 1's
/// framing whole.
fn withdraw_unsent_data(link: &mut SessionLink) {
    if link.app_backlog_data == 0 {
        return;
    }
    // After `fail_all` the tracker restarts at 0 and the caller clears the
    // backlog itself.
    let Some(cut) = link
        .app_tx
        .queued_bytes()
        .checked_sub(link.app_backlog.len() as u64)
    else {
        return;
    };
    let end = cut + link.app_backlog_data as u64;
    if let Some((start, stop)) = link
        .app_tx
        .withdraw(cut, end, |item| matches!(item, AppItem::FileData { .. }))
    {
        let from = (start - cut) as usize;
        let to = (stop - cut) as usize;
        link.app_backlog.drain(from..to);
        link.app_backlog_data -= to - from;
    }
}

/// A CANCEL from this station as the file's receiver.
fn receiver_cancel(transfer_id: u8, reason: CancelReason) -> FileRecord {
    FileRecord::Cancel {
        transfer_id,
        role: FileRole::Receiver,
        reason,
    }
}

impl EventLoop {
    fn take_file_id(&mut self) -> u64 {
        let id = self.next_file_id;
        self.next_file_id = self.next_file_id.wrapping_add(1).max(1);
        id
    }

    fn take_file_wire_id(&mut self) -> u8 {
        let id = self.next_file_wire_id;
        self.next_file_wire_id = if id == u8::MAX { 1 } else { id + 1 };
        id
    }

    /// The established session: its id, the peer's callsign and whether it
    /// negotiated application messages.
    fn established_app_session(&self) -> Option<(u8, String, bool)> {
        self.session_mgr.active_sessions().iter().find_map(|&sid| {
            self.session_mgr
                .get(sid)
                .filter(|s| s.is_established())
                .map(|s| {
                    (
                        s.id,
                        s.remote.to_string(),
                        s.negotiated.as_ref().is_some_and(|c| c.app_messages),
                    )
                })
        })
    }

    /// COP-280: a WebSocket client's `file_offer` request. The daemon
    /// re-checks everything the WebSocket task pre-checked; a refusal is
    /// pushed as a `failed` outgoing `file_offer` and queues nothing.
    pub(super) async fn handle_file_offer(
        &mut self,
        client_id: u32,
        request_id: Option<u64>,
        name: String,
        data: Vec<u8>,
    ) {
        let requester = request_id.map(|id| (client_id, id));
        let id = self.take_file_id();
        let name = app_file::sanitize_file_name(name.as_bytes());
        let mut view = FileView {
            id,
            out: true,
            name,
            size: u32::try_from(data.len()).unwrap_or(u32::MAX),
            sha256: app_file::sha256(&data),
            remote: String::new(),
        };
        tracing::debug!(
            client_id,
            transfer_id = id,
            bytes = data.len(),
            name = %view.name,
            "File offer requested"
        );
        if self.pending_disconnect.is_some() {
            view.remote = self.pending_disconnect_remote().unwrap_or_default();
            self.file_offer_publish(&view, requester, Some(file_reason::SESSION_CLOSING));
            return;
        }
        let session_id = match self.established_app_session() {
            None => {
                self.file_offer_publish(&view, requester, Some(file_reason::NO_SESSION));
                return;
            }
            Some((_, remote, false)) => {
                view.remote = remote;
                self.file_offer_publish(&view, requester, Some(file_reason::PEER_WITHOUT_FILES));
                return;
            }
            Some((session_id, remote, true)) => {
                view.remote = remote;
                session_id
            }
        };
        if let Err(error) = app_file::check_file_size(data.len()) {
            self.file_offer_publish(&view, requester, Some(&error.to_string()));
            return;
        }
        self.ensure_session_link(session_id);
        let busy = match self
            .session_link
            .as_ref()
            .filter(|l| l.session_id == session_id)
        {
            None => Some(file_reason::NO_SESSION),
            Some(link) if link.file_out.is_some() => Some(file_reason::OUTGOING_BUSY),
            Some(_) => None,
        };
        if let Some(reason) = busy {
            self.file_offer_publish(&view, requester, Some(reason));
            return;
        }
        let wire_id = self.take_file_wire_id();
        let Some(link) = self.session_link.as_mut() else {
            return;
        };
        let record = FileRecord::Offer {
            transfer_id: wire_id,
            size: view.size,
            sha256: view.sha256,
            name: view.name.as_bytes().to_vec(),
        };
        queue_file_record(link, &record, AppItem::FileOffer { transfer: id });
        link.file_out = Some(OutgoingFile {
            local_id: id,
            wire_id,
            name: view.name.clone(),
            data,
            sha256: view.sha256,
            state: OutgoingState::Offered { delivered_at: None },
            pulled: 0,
            acked: 0,
            remote: view.remote.clone(),
        });
        self.file_offer_publish(&view, requester, None);
        self.drain_session_link().await;
    }

    /// COP-280: accept the waiting incoming offer `transfer_id`.
    pub(super) async fn handle_file_accept(&mut self, client_id: u32, transfer_id: u64) {
        let Some(link) = self.session_link.as_mut() else {
            tracing::debug!(client_id, transfer_id, "File accept without a session");
            return;
        };
        let Some(incoming) = link
            .file_in
            .as_mut()
            .filter(|f| f.local_id == transfer_id)
            .filter(|f| matches!(f.phase, IncomingPhase::Waiting { .. }))
        else {
            tracing::debug!(client_id, transfer_id, "File accept for no waiting offer");
            return;
        };
        incoming.phase =
            IncomingPhase::Receiving(IncomingFile::new(incoming.size, incoming.sha256));
        let record = FileRecord::Accept {
            transfer_id: incoming.wire_id,
        };
        let view = FileView::of_in(incoming);
        queue_file_record(link, &record, AppItem::FileControl);
        self.file_state_publish(&view, FileState::Accepted, None, 0);
        self.drain_session_link().await;
    }

    /// COP-280: decline the waiting incoming offer `transfer_id`.
    pub(super) async fn handle_file_decline(&mut self, client_id: u32, transfer_id: u64) {
        let waiting = self.session_link.as_ref().is_some_and(|l| {
            l.file_in.as_ref().is_some_and(|f| {
                f.local_id == transfer_id && matches!(f.phase, IncomingPhase::Waiting { .. })
            })
        });
        if !waiting {
            tracing::debug!(client_id, transfer_id, "File decline for no waiting offer");
            return;
        }
        self.decline_incoming().await;
    }

    /// Decline the waiting incoming offer: DECLINE 0 to the peer, `declined`
    /// to this station's clients.
    async fn decline_incoming(&mut self) {
        let Some(link) = self.session_link.as_mut() else {
            return;
        };
        let Some(incoming) = link.file_in.take() else {
            return;
        };
        link.file_in_closed[incoming.wire_id as usize] = true;
        let record = FileRecord::Decline {
            transfer_id: incoming.wire_id,
            reason: DeclineReason::Declined,
        };
        queue_file_record(link, &record, AppItem::FileControl);
        let view = FileView::of_in(&incoming);
        self.file_state_publish(
            &view,
            FileState::Declined,
            Some(file_reason::DECLINED_HERE),
            0,
        );
        self.drain_session_link().await;
    }

    /// COP-280: stop live transfer `transfer_id` in either direction. On a
    /// waiting incoming offer it acts as `file_decline`.
    pub(super) async fn handle_file_cancel(&mut self, client_id: u32, transfer_id: u64) {
        let Some(link) = self.session_link.as_mut() else {
            tracing::debug!(client_id, transfer_id, "File cancel without a session");
            return;
        };
        if let Some(incoming) = link.file_in.as_ref().filter(|f| f.local_id == transfer_id) {
            if matches!(incoming.phase, IncomingPhase::Waiting { .. }) {
                self.decline_incoming().await;
                return;
            }
            let Some(incoming) = link.file_in.take() else {
                return;
            };
            link.file_in_closed[incoming.wire_id as usize] = true;
            let record = receiver_cancel(incoming.wire_id, CancelReason::Cancelled);
            queue_file_record(link, &record, AppItem::FileControl);
            let view = FileView::of_in(&incoming);
            let bytes = incoming.received();
            self.file_state_publish(
                &view,
                FileState::Cancelled,
                Some(file_reason::CANCELLED_HERE),
                bytes,
            );
            self.drain_session_link().await;
            return;
        }
        if link
            .file_out
            .as_ref()
            .is_some_and(|f| f.local_id == transfer_id)
        {
            let Some(outgoing) = link.file_out.take() else {
                return;
            };
            withdraw_unsent_data(link);
            let record = FileRecord::Cancel {
                transfer_id: outgoing.wire_id,
                role: FileRole::Sender,
                reason: CancelReason::Cancelled,
            };
            queue_file_record(link, &record, AppItem::FileControl);
            let view = FileView::of_out(&outgoing);
            self.file_state_publish(
                &view,
                FileState::Cancelled,
                Some(file_reason::CANCELLED_HERE),
                outgoing.acked,
            );
            self.drain_session_link().await;
            return;
        }
        tracing::debug!(client_id, transfer_id, "File cancel for no live transfer");
    }

    /// COP-280: the file records of one delivered stream 1 segment, in order
    /// (SPEC §23.9.2). Answers (DECLINE, CANCEL) join the backlog; the next
    /// drain sends them. At most one receiver `file_progress` per segment.
    pub(super) fn deliver_file_records(&mut self, payloads: Vec<Vec<u8>>, remote: &str) {
        let mut progress: Option<(FileView, u32)> = None;
        for payload in payloads {
            match FileRecord::from_payload(&payload) {
                Ok(record) => self.deliver_file_record(record, remote, &mut progress),
                Err(error) => tracing::debug!(%error, "Skipping an unreadable file record"),
            }
        }
        if let Some((view, bytes)) = progress {
            self.file_progress_publish(&view, bytes);
        }
    }

    fn deliver_file_record(
        &mut self,
        record: FileRecord,
        remote: &str,
        progress: &mut Option<(FileView, u32)>,
    ) {
        match record {
            FileRecord::Offer {
                transfer_id,
                size,
                sha256,
                name,
            } => self.receive_offer(transfer_id, size, sha256, &name, remote),
            FileRecord::Accept { transfer_id } => {
                let Some(file) = self
                    .session_link
                    .as_mut()
                    .and_then(|l| l.file_out.as_mut())
                    .filter(|f| f.wire_id == transfer_id)
                    .filter(|f| matches!(f.state, OutgoingState::Offered { .. }))
                else {
                    tracing::debug!(transfer_id, "Ignoring an ACCEPT for no waiting offer");
                    return;
                };
                file.state = OutgoingState::Sending;
                let view = FileView::of_out(file);
                self.file_state_publish(&view, FileState::Accepted, None, 0);
            }
            FileRecord::Decline {
                transfer_id,
                reason,
            } => {
                let Some(link) = self.session_link.as_mut() else {
                    return;
                };
                let offered = link.file_out.as_ref().is_some_and(|f| {
                    f.wire_id == transfer_id && matches!(f.state, OutgoingState::Offered { .. })
                });
                if !offered {
                    tracing::debug!(transfer_id, "Ignoring a DECLINE for no waiting offer");
                    return;
                }
                let Some(file) = link.file_out.take() else {
                    return;
                };
                let reason = match reason {
                    DeclineReason::Declined => file_reason::PEER_DECLINED,
                    DeclineReason::Busy => file_reason::PEER_BUSY,
                    DeclineReason::Refused => file_reason::PEER_REFUSED_OFFER,
                };
                self.file_state_publish(
                    &FileView::of_out(&file),
                    FileState::Declined,
                    Some(reason),
                    0,
                );
            }
            FileRecord::Data {
                transfer_id,
                offset,
                data,
            } => self.receive_data(transfer_id, offset, &data, progress),
            FileRecord::Cancel {
                transfer_id,
                role,
                reason,
            } => self.receive_cancel(transfer_id, role, reason, progress),
        }
    }

    /// An OFFER from the peer (SPEC §23.9.2): outside the limits gets
    /// DECLINE 2, a second offer DECLINE 1, neither pushed; otherwise it
    /// waits for a client's answer.
    fn receive_offer(
        &mut self,
        wire_id: u8,
        size: u32,
        sha256: [u8; 32],
        name: &[u8],
        remote: &str,
    ) {
        let local_id = self.take_file_id();
        let Some(link) = self.session_link.as_mut() else {
            return;
        };
        let refusal =
            if size == 0 || size as usize > FILE_MAX_BYTES || name.len() > FILE_NAME_MAX_BYTES {
                Some(DeclineReason::Refused)
            } else if link.file_in.is_some() {
                Some(DeclineReason::Busy)
            } else {
                None
            };
        if let Some(reason) = refusal {
            tracing::debug!(
                transfer_id = wire_id,
                size,
                ?reason,
                "Declining a file offer"
            );
            let record = FileRecord::Decline {
                transfer_id: wire_id,
                reason,
            };
            queue_file_record(link, &record, AppItem::FileControl);
            return;
        }
        if link.file_in_closed[wire_id as usize] {
            link.file_in_closed[wire_id as usize] = false;
        }
        let incoming = IncomingFileState {
            local_id,
            wire_id,
            name: app_file::sanitize_file_name(name),
            size,
            sha256,
            remote: remote.to_string(),
            phase: IncomingPhase::Waiting { since: clock_now() },
        };
        tracing::debug!(transfer_id = local_id, size, name = %incoming.name, "File offered");
        let view = FileView::of_in(&incoming);
        link.file_in = Some(incoming);
        self.file_offer_publish(&view, None, None);
    }

    /// DATA from the peer (SPEC §23.9.2): accepted only for the accepted
    /// transfer, in order and within the offered size. A refusal fails the
    /// transfer and sends one CANCEL; DATA for an ended transfer is dropped.
    fn receive_data(
        &mut self,
        wire_id: u8,
        offset: u32,
        data: &[u8],
        progress: &mut Option<(FileView, u32)>,
    ) {
        let Some(link) = self.session_link.as_mut() else {
            return;
        };
        let Some(incoming) = link.file_in.as_mut().filter(|f| f.wire_id == wire_id) else {
            if link.file_in_closed[wire_id as usize] {
                tracing::debug!(transfer_id = wire_id, "Dropping DATA for an ended transfer");
            } else {
                tracing::debug!(
                    transfer_id = wire_id,
                    "Refusing DATA for an unknown transfer"
                );
                link.file_in_closed[wire_id as usize] = true;
                let record = receiver_cancel(wire_id, CancelReason::DataRefused);
                queue_file_record(link, &record, AppItem::FileControl);
            }
            return;
        };
        let pushed = match &mut incoming.phase {
            IncomingPhase::Waiting { .. } => Err(FileDataError::OutOfOrder),
            IncomingPhase::Receiving(file) => file.push(offset, data),
        };
        match pushed {
            Ok(None) => {
                *progress = Some((FileView::of_in(incoming), incoming.received()));
            }
            Ok(Some(whole)) => {
                let Some(incoming) = link.file_in.take() else {
                    return;
                };
                link.file_in_closed[wire_id as usize] = true;
                let view = FileView::of_in(&incoming);
                *progress = None;
                self.file_progress_publish(&view, incoming.size);
                self.file_complete_publish(&view, &whole);
                self.file_state_publish(&view, FileState::Complete, None, incoming.size);
            }
            Err(error) => {
                let Some(incoming) = link.file_in.take() else {
                    return;
                };
                link.file_in_closed[wire_id as usize] = true;
                let (reason, cancel) = if error == FileDataError::HashMismatch {
                    (file_reason::HASH_MISMATCH, CancelReason::HashMismatch)
                } else {
                    (file_reason::BAD_DATA, CancelReason::DataRefused)
                };
                tracing::debug!(transfer_id = wire_id, ?error, "Refusing file DATA");
                queue_file_record(
                    link,
                    &receiver_cancel(wire_id, cancel),
                    AppItem::FileControl,
                );
                let view = FileView::of_in(&incoming);
                *progress = None;
                self.file_state_publish(
                    &view,
                    FileState::Failed,
                    Some(reason),
                    incoming.received(),
                );
            }
        }
    }

    /// A CANCEL from the peer (SPEC §23.9.2). Never answered with a CANCEL.
    fn receive_cancel(
        &mut self,
        wire_id: u8,
        role: FileRole,
        reason: CancelReason,
        progress: &mut Option<(FileView, u32)>,
    ) {
        let Some(link) = self.session_link.as_mut() else {
            return;
        };
        match role {
            // The peer is the file's receiver: it ends our outgoing transfer.
            FileRole::Receiver => {
                if !link.file_out.as_ref().is_some_and(|f| f.wire_id == wire_id) {
                    tracing::debug!(transfer_id = wire_id, "Ignoring a CANCEL for no transfer");
                    return;
                }
                let Some(file) = link.file_out.take() else {
                    return;
                };
                withdraw_unsent_data(link);
                let (state, text) = match reason {
                    CancelReason::DataRefused => {
                        (FileState::Failed, file_reason::PEER_REFUSED_DATA)
                    }
                    CancelReason::HashMismatch => {
                        (FileState::Failed, file_reason::PEER_HASH_MISMATCH)
                    }
                    CancelReason::Cancelled | CancelReason::Unanswered => {
                        (FileState::Cancelled, file_reason::PEER_CANCELLED)
                    }
                };
                self.file_state_publish(&FileView::of_out(&file), state, Some(text), file.acked);
            }
            // The peer is the file's sender: it ends our incoming transfer.
            FileRole::Sender => {
                if !link.file_in.as_ref().is_some_and(|f| f.wire_id == wire_id) {
                    tracing::debug!(transfer_id = wire_id, "Ignoring a CANCEL for no transfer");
                    return;
                }
                let Some(file) = link.file_in.take() else {
                    return;
                };
                link.file_in_closed[wire_id as usize] = true;
                let text = if reason == CancelReason::Unanswered {
                    file_reason::PEER_WITHDREW
                } else {
                    file_reason::PEER_CANCELLED
                };
                if progress
                    .as_ref()
                    .is_some_and(|(v, _)| v.id == file.local_id)
                {
                    *progress = None;
                }
                self.file_state_publish(
                    &FileView::of_in(&file),
                    FileState::Cancelled,
                    Some(text),
                    file.received(),
                );
            }
        }
    }

    /// COP-280 (ADR-016 D4): what the peer's ACK released from stream 1.
    /// Chat gets its receipt, an OFFER starts the sender's offer timer, and
    /// DATA advances the acknowledged count: at most one `file_progress`
    /// per ACK, and `delivered` once every byte is acknowledged.
    pub(super) fn release_app_items(&mut self, items: Vec<AppItem>) {
        let mut data_end: Option<(u64, u32)> = None;
        for item in items {
            match item {
                AppItem::Chat(id) => self.chat_receipt(id, ChatOutcome::Delivered),
                AppItem::FileOffer { transfer } => {
                    if let Some(file) = self
                        .session_link
                        .as_mut()
                        .and_then(|l| l.file_out.as_mut())
                        .filter(|f| f.local_id == transfer)
                    {
                        if let OutgoingState::Offered { delivered_at } = &mut file.state {
                            *delivered_at = Some(clock_now());
                        }
                    }
                }
                AppItem::FileData { transfer, end } => {
                    data_end = Some((transfer, end));
                }
                AppItem::FileControl => {}
            }
        }
        let Some((transfer, end)) = data_end else {
            return;
        };
        let Some(link) = self.session_link.as_mut() else {
            return;
        };
        let Some(file) = link.file_out.as_mut().filter(|f| f.local_id == transfer) else {
            return;
        };
        file.acked = file.acked.max(end);
        let view = FileView::of_out(file);
        let acked = file.acked;
        let done = acked >= file.size();
        if done {
            link.file_out = None;
        }
        self.file_progress_publish(&view, acked);
        if done {
            self.file_state_publish(&view, FileState::Delivered, None, acked);
        }
    }

    /// COP-280 (ADR-016 D5): the 120 s offer timers, on the 500 ms poll.
    /// The sender's starts when the peer acknowledged the OFFER; on expiry
    /// it pushes `unanswered` and withdraws the offer with CANCEL 1. The
    /// receiver's starts when the OFFER arrived; on expiry it pushes
    /// `unanswered` to this station's clients and sends nothing.
    pub(super) async fn check_file_timeouts(&mut self) {
        let now = clock_now();
        let timeout = Duration::from_secs(FILE_OFFER_TIMEOUT_S);
        let Some(link) = self.session_link.as_mut() else {
            return;
        };
        let sender_expired = link.file_out.as_ref().is_some_and(|f| {
            matches!(f.state, OutgoingState::Offered { delivered_at: Some(at) }
                if now.saturating_duration_since(at) >= timeout)
        });
        let receiver_expired = link.file_in.as_ref().is_some_and(|f| {
            matches!(f.phase, IncomingPhase::Waiting { since }
                if now.saturating_duration_since(since) >= timeout)
        });
        let mut queued = false;
        if sender_expired {
            if let Some(file) = link.file_out.take() {
                let record = FileRecord::Cancel {
                    transfer_id: file.wire_id,
                    role: FileRole::Sender,
                    reason: CancelReason::Unanswered,
                };
                queue_file_record(link, &record, AppItem::FileControl);
                queued = true;
                self.file_state_publish(
                    &FileView::of_out(&file),
                    FileState::Unanswered,
                    Some(file_reason::SENDER_UNANSWERED),
                    0,
                );
            }
        }
        if receiver_expired {
            if let Some(link) = self.session_link.as_mut() {
                if let Some(file) = link.file_in.take() {
                    link.file_in_closed[file.wire_id as usize] = true;
                    self.file_state_publish(
                        &FileView::of_in(&file),
                        FileState::Unanswered,
                        Some(file_reason::RECEIVER_UNANSWERED),
                        0,
                    );
                }
            }
        }
        if queued {
            self.drain_session_link().await;
        }
    }

    /// COP-280 (ADR-016 D6): a host DISCONNECT is draining the session. Both
    /// directions fail now with `reason`; the DATA pull stops, and late peer
    /// DATA for the incoming transfer is dropped silently.
    pub(super) fn fail_live_files(&mut self, reason: &str) {
        let Some(mut link) = self.session_link.take() else {
            return;
        };
        self.fail_link_files(&mut link, reason);
        self.session_link = Some(link);
    }

    /// Fail `link`'s live transfers in both directions with `reason`.
    pub(super) fn fail_link_files(&mut self, link: &mut SessionLink, reason: &str) {
        if let Some(file) = link.file_out.take() {
            withdraw_unsent_data(link);
            self.file_state_publish(
                &FileView::of_out(&file),
                FileState::Failed,
                Some(reason),
                file.acked,
            );
        }
        if let Some(file) = link.file_in.take() {
            link.file_in_closed[file.wire_id as usize] = true;
            self.file_state_publish(
                &FileView::of_in(&file),
                FileState::Failed,
                Some(reason),
                file.received(),
            );
        }
    }

    /// Push `file_offer`: an offer queued or received (`failed` `None`), or a
    /// refused request. The board learns a live offer first (ADR-016 D8).
    #[cfg(feature = "websocket")]
    fn file_offer_publish(
        &self,
        view: &FileView,
        requester: Option<(u32, u64)>,
        failed: Option<&str>,
    ) {
        use coppa_host::websocket::{FileOfferEntry, FileTransferState};
        let state = if failed.is_some() {
            FileTransferState::Failed
        } else {
            FileTransferState::Offered
        };
        if failed.is_none() {
            self.file_board_upsert(view, FileTransferState::Offered, 0);
        }
        if let Some(push) = &self.ws_push {
            push.push_file_offer(
                FileOfferEntry {
                    request_id: None,
                    transfer_id: view.id,
                    direction: file_direction(view.out),
                    name: view.name.clone(),
                    size: view.size,
                    sha256: app_file::sha256_hex(&view.sha256),
                    remote_call: view.remote.clone(),
                    timestamp_ms: crate::ws_log::timestamp_ms(),
                    state,
                    reason: failed.map(str::to_string),
                },
                requester,
            );
        }
    }

    #[cfg(not(feature = "websocket"))]
    fn file_offer_publish(
        &self,
        view: &FileView,
        _requester: Option<(u32, u64)>,
        failed: Option<&str>,
    ) {
        tracing::debug!(
            transfer_id = view.id,
            out = view.out,
            size = view.size,
            failed,
            "File offer without a WebSocket API"
        );
    }

    /// Push `file_state`; the board drops a transfer in a final state.
    #[cfg(feature = "websocket")]
    fn file_state_publish(
        &self,
        view: &FileView,
        state: FileState,
        reason: Option<&str>,
        bytes: u32,
    ) {
        use coppa_host::websocket::WsServerMessage;
        let state = ws_file_state(state);
        self.file_board_upsert(view, state, bytes);
        self.ws_push_reliable(WsServerMessage::FileState {
            transfer_id: view.id,
            direction: file_direction(view.out),
            state,
            reason: reason.map(str::to_string),
            timestamp_ms: crate::ws_log::timestamp_ms(),
        });
    }

    #[cfg(not(feature = "websocket"))]
    fn file_state_publish(
        &self,
        view: &FileView,
        state: FileState,
        reason: Option<&str>,
        bytes: u32,
    ) {
        tracing::debug!(
            transfer_id = view.id,
            ?state,
            reason,
            bytes,
            "File state without a WebSocket API"
        );
    }

    /// Push `file_progress` and record the byte count on the board.
    #[cfg(feature = "websocket")]
    fn file_progress_publish(&self, view: &FileView, bytes: u32) {
        use coppa_host::websocket::{FileTransferState, WsServerMessage};
        self.file_board_upsert(view, FileTransferState::Accepted, bytes);
        self.ws_push_reliable(WsServerMessage::FileProgress {
            transfer_id: view.id,
            direction: file_direction(view.out),
            bytes,
            size: view.size,
        });
    }

    #[cfg(not(feature = "websocket"))]
    fn file_progress_publish(&self, view: &FileView, bytes: u32) {
        tracing::debug!(
            transfer_id = view.id,
            bytes,
            "File progress without a WebSocket API"
        );
    }

    /// Push `file_complete` with the whole file as base64. coppad keeps no
    /// copy and writes nothing to disk.
    #[cfg(feature = "websocket")]
    fn file_complete_publish(&self, view: &FileView, data: &[u8]) {
        use coppa_host::websocket::WsServerMessage;
        self.ws_push_reliable(WsServerMessage::file_complete(
            view.id,
            view.name.clone(),
            view.size,
            app_file::sha256_hex(&view.sha256),
            data,
            view.remote.clone(),
            crate::ws_log::timestamp_ms(),
        ));
    }

    #[cfg(not(feature = "websocket"))]
    fn file_complete_publish(&self, view: &FileView, data: &[u8]) {
        tracing::debug!(
            transfer_id = view.id,
            bytes = data.len(),
            "Completed file without a WebSocket API"
        );
    }

    #[cfg(feature = "websocket")]
    fn file_board_upsert(
        &self,
        view: &FileView,
        state: coppa_host::websocket::FileTransferState,
        bytes: u32,
    ) {
        use coppa_host::websocket::FileSummary;
        if let Some(board) = &self.ws_file_board {
            board
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .upsert(FileSummary {
                    transfer_id: view.id,
                    direction: file_direction(view.out),
                    name: view.name.clone(),
                    size: view.size,
                    sha256: app_file::sha256_hex(&view.sha256),
                    remote_call: view.remote.clone(),
                    state,
                    bytes,
                });
        }
    }
}

#[cfg(feature = "websocket")]
fn file_direction(out: bool) -> coppa_host::websocket::FileDirection {
    if out {
        coppa_host::websocket::FileDirection::Out
    } else {
        coppa_host::websocket::FileDirection::In
    }
}

#[cfg(feature = "websocket")]
fn ws_file_state(state: FileState) -> coppa_host::websocket::FileTransferState {
    use coppa_host::websocket::FileTransferState as S;
    match state {
        FileState::Accepted => S::Accepted,
        FileState::Delivered => S::Delivered,
        FileState::Complete => S::Complete,
        FileState::Declined => S::Declined,
        FileState::Unanswered => S::Unanswered,
        FileState::Cancelled => S::Cancelled,
        FileState::Failed => S::Failed,
    }
}
