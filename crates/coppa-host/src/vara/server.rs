//! VARA TCP server orchestrating command and data ports.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Mutex, Notify, Semaphore};
use tokio::time::Instant;

use super::command::{response_channel, VaraCommandPort};
use super::data::{data_channel, VaraDataPort};
use super::protocol::VaraResponse;
use crate::HostEvent;

/// Maximum number of concurrent client connections accepted per port.
const MAX_CONCURRENT_CONNECTIONS: usize = 16;

/// How long a new data connection waits for a slot on a full data port
/// before it is closed (COP-337). The wait covers a close the server has not
/// read yet when the next connection arrives.
const DATA_SLOT_WAIT: Duration = Duration::from_secs(1);

/// Admission and eviction decisions share one lock. A selected victim stays
/// selected until its handler releases its permit under this lock.
struct DataAdmission {
    permits: Arc<Semaphore>,
    finished: BTreeMap<u32, oneshot::Sender<Instant>>,
    closing: Option<u32>,
}

impl DataAdmission {
    fn new() -> Self {
        Self {
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTIONS)),
            finished: BTreeMap::new(),
            closing: None,
        }
    }
}

const DATA_PENDING_LIMIT: usize = 32;
const DATA_DRAIN: Duration = Duration::from_millis(50);
const DATA_CLEANUP_MARGIN: Duration = Duration::from_millis(100);

/// VARA-style TCP control server (not RF/waveform-compatible with VARA) with
/// command (8300) and data (8301) ports.
pub struct VaraServer {
    command_port: u16,
    data_port: u16,
    bind_addr: String,
    event_tx: mpsc::Sender<HostEvent>,
    event_rx: Option<mpsc::Receiver<HostEvent>>,
    /// E2: Separate counter for command port client IDs (0x0000_xxxx namespace).
    next_cmd_client_id: AtomicU32,
    /// E2: Separate counter for data port client IDs (0x8000_xxxx namespace).
    next_data_client_id: AtomicU32,
    response_senders: Arc<Mutex<HashMap<u32, mpsc::Sender<VaraResponse>>>>,
    data_senders: Arc<Mutex<HashMap<u32, mpsc::Sender<Vec<u8>>>>>,
}

impl VaraServer {
    /// Create a new VARA server on the specified ports.
    pub fn new(command_port: u16, data_port: u16) -> Self {
        Self::with_bind_addr(command_port, data_port, "127.0.0.1".to_string())
    }

    /// Create a new VARA server with a custom bind address.
    pub fn with_bind_addr(command_port: u16, data_port: u16, bind_addr: String) -> Self {
        let (event_tx, event_rx) = mpsc::channel(256);
        Self {
            command_port,
            data_port,
            bind_addr,
            event_tx,
            event_rx: Some(event_rx),
            // E2: Command IDs start at 1, data IDs start at 0x8000_0001
            next_cmd_client_id: AtomicU32::new(1),
            next_data_client_id: AtomicU32::new(0x8000_0001),
            response_senders: Arc::new(Mutex::new(HashMap::new())),
            data_senders: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Create with default VARA ports (8300/8301).
    pub fn default_ports() -> Self {
        Self::new(8300, 8301)
    }

    /// Take the event receiver (can only be called once).
    pub fn take_event_rx(&mut self) -> Option<mpsc::Receiver<HostEvent>> {
        self.event_rx.take()
    }

    /// Get a clone of the event sender for external use.
    pub fn event_sender(&self) -> mpsc::Sender<HostEvent> {
        self.event_tx.clone()
    }

    /// Allocate a new command port client ID (0x0000_xxxx namespace).
    pub fn next_cmd_client_id(&self) -> u32 {
        self.next_cmd_client_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Allocate a new data port client ID (0x8000_xxxx namespace).
    pub fn next_data_client_id(&self) -> u32 {
        self.next_data_client_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Allocate a new client ID (deprecated — use port-specific methods).
    pub fn next_client_id(&self) -> u32 {
        self.next_cmd_client_id()
    }

    /// Get the configured command port.
    pub fn command_port(&self) -> u16 {
        self.command_port
    }

    /// Get the configured data port.
    pub fn data_port(&self) -> u16 {
        self.data_port
    }

    /// Get a clone of the response senders map for sending responses to connected clients.
    pub fn response_senders(&self) -> Arc<Mutex<HashMap<u32, mpsc::Sender<VaraResponse>>>> {
        self.response_senders.clone()
    }

    /// Get a clone of the data senders map for sending data to connected data-port clients.
    pub fn data_senders(&self) -> Arc<Mutex<HashMap<u32, mpsc::Sender<Vec<u8>>>>> {
        self.data_senders.clone()
    }

    /// Start the VARA TCP server, binding to both command and data ports.
    ///
    /// This spawns accept loops on both ports that dispatch incoming
    /// connections to the appropriate handler. Runs until the returned
    /// shutdown sender is dropped or triggered.
    pub async fn run(&self) -> Result<(), crate::HostError> {
        let cmd_addr = format!("{}:{}", self.bind_addr, self.command_port);
        let data_addr = format!("{}:{}", self.bind_addr, self.data_port);

        let cmd_listener = TcpListener::bind(&cmd_addr).await?;
        let data_listener = TcpListener::bind(&data_addr).await?;

        self.run_with_listeners(cmd_listener, data_listener).await
    }

    /// Run the server's accept loops on listeners the caller already bound.
    ///
    /// `run` binds `bind_addr:command_port` / `bind_addr:data_port` and
    /// delegates here. Callers that need OS-assigned ports (tests binding
    /// `127.0.0.1:0`) bind first, read `local_addr()`, and pass the listeners
    /// in, so the addresses they connect to are the ones actually served and
    /// a bind failure surfaces at the caller instead of inside a spawned task.
    /// The configured `command_port`/`data_port` are ignored on this path.
    pub async fn run_with_listeners(
        &self,
        cmd_listener: TcpListener,
        data_listener: TcpListener,
    ) -> Result<(), crate::HostError> {
        let admission = Arc::new(std::sync::Mutex::new(DataAdmission::new()));
        self.run_with_listeners_and_admission(cmd_listener, data_listener, admission)
            .await
    }

    async fn run_with_listeners_and_admission(
        &self,
        cmd_listener: TcpListener,
        data_listener: TcpListener,
        admission: Arc<std::sync::Mutex<DataAdmission>>,
    ) -> Result<(), crate::HostError> {
        let event_tx = self.event_tx.clone();
        let next_cmd_id = &self.next_cmd_client_id;
        let next_data_id = &self.next_data_client_id;
        let response_senders = self.response_senders.clone();

        // Accept loop for command port
        let cmd_event_tx = event_tx.clone();
        let cmd_semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTIONS));
        let cmd_task = async {
            loop {
                match cmd_listener.accept().await {
                    Ok((stream, _addr)) => {
                        // Cap concurrent connections; drop the client if at capacity.
                        let permit = match cmd_semaphore.clone().try_acquire_owned() {
                            Ok(p) => p,
                            Err(_) => {
                                tracing::warn!(
                                    "Command port connection limit reached, dropping client"
                                );
                                drop(stream);
                                continue;
                            }
                        };
                        // E2: Use command-port namespace
                        let client_id = next_cmd_id.fetch_add(1, Ordering::Relaxed);
                        let ev_tx = cmd_event_tx.clone();
                        // Create a response channel for this client
                        let (resp_tx, resp_rx) = response_channel();
                        let resp_senders = response_senders.clone();
                        resp_senders.lock().await.insert(client_id, resp_tx);
                        let resp_senders_cleanup = resp_senders.clone();
                        let cleanup_id = client_id;
                        tokio::spawn(async move {
                            let _permit = permit;
                            if let Err(e) =
                                VaraCommandPort::handle_client(stream, client_id, ev_tx, resp_rx)
                                    .await
                            {
                                tracing::warn!(client_id, error = %e, "Command client error");
                            }
                            resp_senders_cleanup.lock().await.remove(&cleanup_id);
                        });
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "Command port accept error");
                    }
                }
            }
        };

        // Accept loop for data port
        let data_event_tx = event_tx.clone();
        let data_senders = self.data_senders.clone();
        let changed = Arc::new(Notify::new());
        let data_task = async {
            let mut pending: VecDeque<(TcpStream, Instant)> = VecDeque::new();
            loop {
                // Prepare the notice before inspecting state, so a change between
                // inspection and select cannot be lost.
                let notice = changed.notified();
                tokio::pin!(notice);
                notice.as_mut().enable();
                let now = Instant::now();
                while pending
                    .front()
                    .is_some_and(|(_, deadline)| *deadline <= now)
                {
                    pending.pop_front();
                    tracing::warn!("Data port connection limit reached, dropping client");
                }
                while let Some((_, deadline)) = pending.front() {
                    if *deadline <= Instant::now() {
                        break;
                    }
                    let permit = {
                        let state = admission
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.permits.clone().try_acquire_owned().ok()
                    };
                    let Some(permit) = permit else { break };
                    let (stream, _) = pending.pop_front().expect("front exists");
                    let client_id = next_data_id.fetch_add(1, Ordering::Relaxed);
                    let (data_tx, data_rx) = data_channel();
                    let (evict_tx, evict_rx) = oneshot::channel();
                    let ds = data_senders.clone();
                    let ev_tx = data_event_tx.clone();
                    let admission_for_eof = admission.clone();
                    let admission_for_cleanup = admission.clone();
                    let changed_on_eof = changed.clone();
                    let changed_on_cleanup = changed.clone();
                    tokio::spawn(async move {
                        ds.lock().await.insert(client_id, data_tx);
                        let finished_sending = move || {
                            admission_for_eof
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .finished
                                .insert(client_id, evict_tx);
                            changed_on_eof.notify_one();
                        };
                        {
                            let serve = VaraDataPort::serve(
                                stream,
                                client_id,
                                ev_tx,
                                data_rx,
                                finished_sending,
                            );
                            tokio::pin!(serve);
                            tokio::select! {
                                result = &mut serve => {
                                    if let Err(e) = result {
                                        tracing::warn!(client_id, error = %e, "Data client error");
                                    }
                                }
                                Ok(deadline) = evict_rx => {
                                    // Stop daemon fan-out, then give a responsive peer a
                                    // short chance to drain. The absolute deadline includes
                                    // time spent waiting for the sender map.
                                    ds.lock().await.remove(&client_id);
                                    let drain_until = deadline.saturating_duration_since(Instant::now())
                                        .saturating_sub(DATA_CLEANUP_MARGIN)
                                        .min(DATA_DRAIN);
                                    if !drain_until.is_zero() {
                                        let _ = tokio::time::timeout(drain_until, &mut serve).await;
                                    }
                                }
                            }
                        } // Drop serve and both socket halves before releasing the slot.
                        ds.lock().await.remove(&client_id);
                        {
                            let mut state = admission_for_cleanup
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            state.finished.remove(&client_id);
                            if state.closing == Some(client_id) {
                                state.closing = None;
                            }
                            drop(permit);
                        }
                        changed_on_cleanup.notify_one();
                    });
                }
                if let Some((_, deadline)) = pending.front() {
                    let mut state = admission
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if *deadline > Instant::now()
                        && state.permits.available_permits() == 0
                        && state.closing.is_none()
                    {
                        if let Some((client_id, signal)) = state.finished.pop_first() {
                            tracing::info!(client_id, "Data port full; closing its oldest connection whose host has finished sending");
                            state.closing = Some(client_id);
                            let _ = signal.send(*deadline);
                        }
                    }
                }
                let next_deadline = pending.front().map(|(_, deadline)| *deadline);
                tokio::select! {
                    accepted = data_listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            if pending.len() < DATA_PENDING_LIMIT {
                                pending.push_back((stream, Instant::now() + DATA_SLOT_WAIT));
                            } else {
                                tracing::warn!("Data port connection limit reached, dropping client");
                            }
                        }
                        Err(e) => tracing::error!(error = %e, "Data port accept error"),
                    },
                    () = &mut notice => {},
                    () = async {
                        if let Some(deadline) = next_deadline {
                            tokio::time::sleep_until(deadline).await;
                        }
                    }, if next_deadline.is_some() => {},
                }
            }
        };

        tokio::select! {
            _ = cmd_task => {}
            _ = data_task => {}
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vara_server_default() {
        let server = VaraServer::default_ports();
        assert_eq!(server.command_port(), 8300);
        assert_eq!(server.data_port(), 8301);
    }

    #[test]
    fn test_vara_server_custom_ports() {
        let server = VaraServer::new(9300, 9301);
        assert_eq!(server.command_port(), 9300);
        assert_eq!(server.data_port(), 9301);
    }

    #[test]
    fn test_vara_server_client_ids() {
        let server = VaraServer::default_ports();
        // E2: Command IDs are in the 0x0000_xxxx namespace
        assert_eq!(server.next_cmd_client_id(), 1);
        assert_eq!(server.next_cmd_client_id(), 2);
        assert_eq!(server.next_cmd_client_id(), 3);
        // E2: Data IDs are in the 0x8000_xxxx namespace
        assert_eq!(server.next_data_client_id(), 0x8000_0001);
        assert_eq!(server.next_data_client_id(), 0x8000_0002);
        // Legacy method still works (uses cmd namespace)
        assert_eq!(server.next_client_id(), 4);
    }

    #[test]
    fn test_vara_server_event_rx() {
        let mut server = VaraServer::default_ports();
        assert!(server.take_event_rx().is_some());
        assert!(server.take_event_rx().is_none());
    }

    #[tokio::test]
    async fn test_vara_server_binds_and_accepts() {
        use tokio::net::TcpStream;

        // Use high ports that are likely free
        let server = VaraServer::new(18300, 18301);
        let _event_tx = server.event_sender();

        let server_task = tokio::spawn(async move {
            let _ = server.run().await;
        });

        // Give server time to bind
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

        // Connect to command port
        let result = TcpStream::connect("127.0.0.1:18300").await;
        assert!(result.is_ok(), "Should connect to command port");

        // Connect to data port
        let result = TcpStream::connect("127.0.0.1:18301").await;
        assert!(result.is_ok(), "Should connect to data port");

        server_task.abort();
    }

    // COP-337: a data connection whose host has finished sending gives its
    // slot back when a new connection needs it.

    use super::super::data::{queue_data, DataQueued, DATA_QUEUE_DEPTH};
    use std::net::SocketAddr;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    /// The first data-port client id (`VaraServer::with_bind_addr`).
    const FIRST_DATA_ID: u32 = 0x8000_0001;

    type DataSenders = Arc<Mutex<HashMap<u32, mpsc::Sender<Vec<u8>>>>>;

    /// A server on OS-assigned ports: its data address, its data senders and
    /// the task running it.
    async fn start_server() -> (SocketAddr, DataSenders, tokio::task::JoinHandle<()>) {
        let cmd_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let data_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let data_addr = data_listener.local_addr().unwrap();
        let server = VaraServer::new(0, 0);
        let data_senders = server.data_senders();
        let task = tokio::spawn(async move {
            let _ = server.run_with_listeners(cmd_listener, data_listener).await;
        });
        (data_addr, data_senders, task)
    }

    async fn start_server_with_admission() -> (
        SocketAddr,
        DataSenders,
        Arc<std::sync::Mutex<DataAdmission>>,
        tokio::task::JoinHandle<()>,
    ) {
        let cmd_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let data_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let data_addr = data_listener.local_addr().unwrap();
        let server = VaraServer::new(0, 0);
        let data_senders = server.data_senders();
        let admission = Arc::new(std::sync::Mutex::new(DataAdmission::new()));
        let state = admission.clone();
        let task = tokio::spawn(async move {
            let _ = server
                .run_with_listeners_and_admission(cmd_listener, data_listener, state)
                .await;
        });
        (data_addr, data_senders, admission, task)
    }

    /// Wait until the data port registers a client whose id is above `above`,
    /// and return the highest registered id.
    async fn registered_above(data_senders: &DataSenders, above: u32) -> u32 {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let newest = data_senders.lock().await.keys().copied().max();
            if let Some(id) = newest.filter(|&id| id > above) {
                return id;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the data port never registered the new connection"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Queue `data` for the client `client_id` without keeping its sender.
    async fn send_to(data_senders: &DataSenders, client_id: u32, data: &[u8]) {
        let tx = data_senders
            .lock()
            .await
            .get(&client_id)
            .cloned()
            .expect("the client is registered");
        assert_eq!(queue_data(&tx, data.to_vec()), DataQueued::Sent);
    }

    async fn read_payload(stream: &mut TcpStream, expected: &[u8]) {
        let mut buf = vec![0u8; expected.len()];
        tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut buf))
            .await
            .expect("timed out waiting for the payload")
            .expect("the connection should deliver the payload");
        assert_eq!(buf, expected);
    }

    /// The connection is still open: a read finds nothing for 500 ms.
    async fn assert_stays_open(stream: &mut TcpStream) {
        let mut buf = [0u8; 64];
        let read = tokio::time::timeout(Duration::from_millis(500), stream.read(&mut buf)).await;
        assert!(read.is_err(), "the connection should stay open: {read:?}");
    }

    /// The server closes the connection within 5 s.
    async fn assert_closes(stream: &mut TcpStream) {
        let mut buf = [0u8; 64];
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
            .await
            .expect("the server should close the connection");
        match read {
            Ok(0) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("expected the connection to close, read {other:?}"),
        }
    }

    #[tokio::test]
    async fn clean_closes_give_their_data_slots_back() {
        let (data_addr, data_senders, server) = start_server().await;

        for _ in 0..32 {
            let mut stream = TcpStream::connect(data_addr).await.unwrap();
            stream.shutdown().await.unwrap();
            drop(stream);
        }

        let mut stream = TcpStream::connect(data_addr).await.unwrap();
        let client_id = registered_above(&data_senders, 0x8000_0000 + 32).await;
        send_to(&data_senders, client_id, b"hello").await;
        read_payload(&mut stream, b"hello").await;
        assert_stays_open(&mut stream).await;
        assert!(data_senders.lock().await.len() <= MAX_CONCURRENT_CONNECTIONS);

        server.abort();
    }

    #[tokio::test]
    async fn a_half_closed_data_client_still_receives_data() {
        let (data_addr, data_senders, server) = start_server().await;

        let mut stream = TcpStream::connect(data_addr).await.unwrap();
        let client_id = registered_above(&data_senders, FIRST_DATA_ID - 1).await;
        stream.shutdown().await.unwrap();
        // Let the server read the end of stream first.
        tokio::time::sleep(Duration::from_millis(200)).await;

        send_to(&data_senders, client_id, b"hello").await;
        read_payload(&mut stream, b"hello").await;
        assert_stays_open(&mut stream).await;

        server.abort();
    }

    #[tokio::test]
    async fn a_full_data_port_makes_room_only_from_a_finished_connection() {
        let (data_addr, data_senders, server) = start_server().await;

        let mut live = Vec::new();
        let mut newest = FIRST_DATA_ID - 1;
        for _ in 0..MAX_CONCURRENT_CONNECTIONS {
            live.push(TcpStream::connect(data_addr).await.unwrap());
            newest = registered_above(&data_senders, newest).await;
        }

        // Every host is still sending, so a 17th connection is refused.
        let mut refused = TcpStream::connect(data_addr).await.unwrap();
        assert_closes(&mut refused).await;

        // One host finishes sending; the next connection takes its slot.
        let mut finished = live.remove(3);
        finished.shutdown().await.unwrap();
        let mut admitted = TcpStream::connect(data_addr).await.unwrap();
        registered_above(&data_senders, newest).await;
        assert_closes(&mut finished).await;

        let senders: Vec<_> = data_senders.lock().await.values().cloned().collect();
        assert_eq!(senders.len(), MAX_CONCURRENT_CONNECTIONS);
        for tx in &senders {
            assert_eq!(queue_data(tx, b"hello".to_vec()), DataQueued::Sent);
        }
        drop(senders);

        read_payload(&mut admitted, b"hello").await;
        for stream in &mut live {
            read_payload(stream, b"hello").await;
        }
        assert_eq!(data_senders.lock().await.len(), MAX_CONCURRENT_CONNECTIONS);

        server.abort();
    }

    /// A stopped reader cannot keep a finished sender's slot through a
    /// blocked TCP write, even when another copy of its sender survives.
    #[tokio::test]
    async fn stalled_finished_data_client_releases_its_slot() {
        use tokio::net::TcpSocket;
        let (addr, senders, server) = start_server().await;
        let socket = TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(4096).unwrap();
        let mut victim = socket.connect(addr).await.unwrap();
        let mut id = registered_above(&senders, FIRST_DATA_ID - 1).await;
        let victim_id = id;
        let mut live = Vec::new();
        for _ in 1..MAX_CONCURRENT_CONNECTIONS {
            live.push(TcpStream::connect(addr).await.unwrap());
            id = registered_above(&senders, id).await;
        }
        victim.shutdown().await.unwrap();
        let tx = senders.lock().await.get(&victim_id).unwrap().clone();
        let retained = tx.clone();
        assert_eq!(queue_data(&tx, vec![7; 8 * 1024 * 1024]), DataQueued::Sent);
        let deadline = Instant::now() + Duration::from_secs(2);
        while tx.capacity() != DATA_QUEUE_DEPTH {
            assert!(Instant::now() < deadline, "writer did not dequeue payload");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Linux stalls inside the payload. Windows can accept a whole write
        // while its send buffer has room, so the writer may stall on a later
        // write instead. Queue more until one stays queued for 100 ms.
        let mut stalled = false;
        for _ in 0..16 {
            assert_eq!(queue_data(&tx, vec![8; 1024 * 1024]), DataQueued::Sent);
            tokio::time::sleep(Duration::from_millis(100)).await;
            if tx.capacity() < DATA_QUEUE_DEPTH {
                stalled = true;
                break;
            }
        }
        assert!(stalled, "TCP writer did not stall");

        let start = Instant::now();
        let mut newcomer = TcpStream::connect(addr).await.unwrap();
        let admit = async {
            loop {
                let new_id = senders
                    .lock()
                    .await
                    .keys()
                    .copied()
                    .max()
                    .filter(|&x| x > id);
                if let Some(new_id) = new_id {
                    send_to(&senders, new_id, b"ready").await;
                    read_payload(&mut newcomer, b"ready").await;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout_at(start + Duration::from_millis(1500), admit)
            .await
            .expect("newcomer did not take the stalled client's slot");
        assert!(
            retained.is_closed(),
            "eviction must close a retained sender clone"
        );
        let mut discarded = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), victim.read_to_end(&mut discarded))
            .await
            .expect("evicted socket did not close")
            .ok();
        for (i, stream) in live.iter_mut().enumerate() {
            let payload = [i as u8];
            send_to(&senders, victim_id + 1 + i as u32, &payload).await;
            read_payload(stream, &payload).await;
        }
        server.abort();
    }

    #[tokio::test]
    async fn full_data_port_refuses_a_burst_within_one_slot_wait() {
        let (addr, senders, server) = start_server().await;
        let mut live = Vec::new();
        let mut id = FIRST_DATA_ID - 1;
        for _ in 0..MAX_CONCURRENT_CONNECTIONS {
            live.push(TcpStream::connect(addr).await.unwrap());
            id = registered_above(&senders, id).await;
        }
        let barrier = Arc::new(tokio::sync::Barrier::new(11));
        let mut arrivals = Vec::new();
        for _ in 0..10 {
            let barrier = barrier.clone();
            arrivals.push(tokio::spawn(async move {
                barrier.wait().await;
                let start = Instant::now();
                let mut stream = TcpStream::connect(addr).await.unwrap();
                let mut byte = [0u8; 1];
                let result = tokio::time::timeout_at(
                    start + Duration::from_millis(1500),
                    stream.read(&mut byte),
                )
                .await
                .expect("burst client waited behind another deadline");
                assert!(
                    matches!(result, Ok(0) | Err(_)),
                    "burst client received application data"
                );
            }));
        }
        barrier.wait().await;
        for arrival in arrivals {
            arrival.await.unwrap();
        }
        for (i, stream) in live.iter_mut().enumerate() {
            let payload = [i as u8];
            send_to(&senders, FIRST_DATA_ID + i as u32, &payload).await;
            read_payload(stream, &payload).await;
        }
        server.abort();
    }

    #[tokio::test]
    async fn data_port_burst_evicts_only_the_oldest_needed_clients() {
        let (addr, senders, admission, server) = start_server_with_admission().await;
        let mut live = Vec::new();
        let mut id = FIRST_DATA_ID - 1;
        for _ in 0..MAX_CONCURRENT_CONNECTIONS {
            live.push(TcpStream::connect(addr).await.unwrap());
            id = registered_above(&senders, id).await;
        }
        for stream in live.iter_mut().take(3) {
            stream.shutdown().await.unwrap();
        }
        // Observe all three EOF callbacks before asking for slots.
        let eof_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if admission.lock().unwrap().finished.len() == 3 {
                break;
            }
            assert!(
                Instant::now() < eof_deadline,
                "finished senders not observed"
            );
            tokio::task::yield_now().await;
        }
        let (first, second) = tokio::join!(TcpStream::connect(addr), TcpStream::connect(addr));
        let mut newcomers = [first.unwrap(), second.unwrap()];
        let deadline = Instant::now() + Duration::from_millis(1500);
        loop {
            let ids = senders.lock().await.keys().copied().collect::<Vec<_>>();
            if ids.len() == MAX_CONCURRENT_CONNECTIONS
                && ids.iter().filter(|&&x| x > id).count() == 2
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "both newcomers were not admitted"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_closes(&mut live[0]).await;
        assert_closes(&mut live[1]).await;
        for (i, stream) in live.iter_mut().enumerate().skip(2) {
            send_to(&senders, FIRST_DATA_ID + i as u32, b"live").await;
            read_payload(stream, b"live").await;
        }
        for (i, stream) in newcomers.iter_mut().enumerate() {
            send_to(&senders, id + 1 + i as u32, b"new").await;
            read_payload(stream, b"new").await;
        }
        server.abort();
    }
}
