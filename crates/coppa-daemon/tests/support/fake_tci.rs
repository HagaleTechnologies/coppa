//! Independent TCI 2.1 loopback server for coppad process tests.
use std::io;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::{accept, Error, Message, WebSocket};

#[derive(Clone, Debug)]
pub struct TxHeader {
    pub rate: u32,
    pub format: u32,
    pub length: u32,
    pub kind: u32,
    pub channels: u32,
    pub count: u32,
}
#[derive(Clone, Debug)]
pub enum Event {
    Text(String),
    TxBlock(TxHeader, Vec<f32>),
    ChronoSent(u32),
    Dropped,
    /// A connection closed at once while reconnects are refused (COP-395).
    Refused,
    /// A connection accepted while upgrades are held, before its upgrade.
    Accepted,
    /// The client's Close, which the server answers.
    Closed,
}
#[derive(Clone, Debug)]
pub struct Record {
    pub at: Instant,
    pub connection: usize,
    pub event: Event,
}
pub struct FakeTci {
    addr: String,
    events: Arc<Mutex<Vec<Record>>>,
    rx: Arc<Mutex<Vec<f32>>>,
    rx_enabled: Arc<AtomicBool>,
    vfo: Arc<AtomicU64>,
    drop_after: Arc<AtomicU64>,
    period_ms: Arc<AtomicU64>,
    rate: Arc<AtomicU64>,
    tx_enable: Arc<AtomicBool>,
    refuse: Arc<AtomicBool>,
    hold: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl FakeTci {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        listener.set_nonblocking(true).unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let rx = Arc::new(Mutex::new(Vec::new()));
        let vfo = Arc::new(AtomicU64::new(14_105_000));
        let rx_enabled = Arc::new(AtomicBool::new(false));
        let drop_after = Arc::new(AtomicU64::new(u64::MAX));
        let period_ms = Arc::new(AtomicU64::new(43));
        let rate = Arc::new(AtomicU64::new(48_000));
        let tx_enable = Arc::new(AtomicBool::new(true));
        let refuse = Arc::new(AtomicBool::new(false));
        let hold = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (f, h, l) = (refuse.clone(), hold.clone(), release.clone());
        let (e, r, x, v, d, p, a, t, s) = (
            events.clone(),
            rx.clone(),
            rx_enabled.clone(),
            vfo.clone(),
            drop_after.clone(),
            period_ms.clone(),
            rate.clone(),
            tx_enable.clone(),
            stop.clone(),
        );
        let thread = thread::spawn(move || {
            let mut connection = 0;
            while !s.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        connection += 1;
                        if f.load(Ordering::Relaxed) {
                            record(&e, connection, Event::Refused);
                            drop(stream);
                            continue;
                        }
                        if h.load(Ordering::Relaxed) {
                            record(&e, connection, Event::Accepted);
                            // A finite gate, so a failed test cannot strand
                            // this thread.
                            let gate = Instant::now() + Duration::from_secs(10);
                            while !l.load(Ordering::Relaxed)
                                && !s.load(Ordering::Relaxed)
                                && Instant::now() < gate
                            {
                                thread::sleep(Duration::from_millis(5));
                            }
                        }
                        serve(
                            stream,
                            connection,
                            ServeState {
                                events: &e,
                                rx: &r,
                                rx_enabled: &x,
                                vfo: &v,
                                drop_after: &d,
                                period_ms: &p,
                                rate: &a,
                                tx_enable: &t,
                                stop: &s,
                            },
                        );
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("fake TCI accept: {error}"),
                }
            }
        });
        Self {
            addr,
            events,
            rx,
            rx_enabled,
            vfo,
            drop_after,
            period_ms,
            rate,
            tx_enable,
            refuse,
            hold,
            release,
            stop,
            thread: Some(thread),
        }
    }
    pub fn address(&self) -> &str {
        &self.addr
    }
    pub fn events(&self) -> Vec<Record> {
        self.events.lock().unwrap().clone()
    }
    pub fn set_rx_audio(&self, samples: Vec<f32>) {
        *self.rx.lock().unwrap() = samples;
    }
    pub fn start_rx(&self) {
        self.rx_enabled.store(true, Ordering::Relaxed);
    }
    pub fn set_vfo(&self, hz: u64) {
        self.vfo.store(hz, Ordering::Relaxed);
    }
    pub fn drop_after_tx_blocks(&self, n: u64) {
        self.drop_after.store(n, Ordering::Relaxed);
    }
    pub fn set_chrono_period(&self, period: Duration) {
        self.period_ms
            .store(period.as_millis() as u64, Ordering::Relaxed);
    }
    /// The rate the next connection answers to `AUDIO_SAMPLERATE` and writes
    /// in its `TX_CHRONO` headers (default 48,000 Hz).
    pub fn set_audio_rate(&self, hz: u32) {
        self.rate.store(u64::from(hz), Ordering::Relaxed);
    }
    /// The `TX_ENABLE:0,{}` value the next connection greets with (default true).
    pub fn set_tx_enable(&self, enabled: bool) {
        self.tx_enable.store(enabled, Ordering::Relaxed);
    }
    /// While set, each new connection is recorded as `Refused` and closed
    /// before its WebSocket upgrade (COP-395).
    pub fn refuse_connections(&self, refuse: bool) {
        self.refuse.store(refuse, Ordering::Relaxed);
    }
    /// While set, each new connection is recorded as `Accepted` and its
    /// WebSocket upgrade waits for `release_upgrades`, or 10 s (COP-395).
    pub fn hold_upgrades(&self) {
        self.release.store(false, Ordering::Relaxed);
        self.hold.store(true, Ordering::Relaxed);
    }
    /// Lets held upgrades complete.
    pub fn release_upgrades(&self) {
        self.release.store(true, Ordering::Relaxed);
    }
}
impl Drop for FakeTci {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
fn record(events: &Arc<Mutex<Vec<Record>>>, connection: usize, event: Event) {
    events.lock().unwrap().push(Record {
        at: Instant::now(),
        connection,
        event,
    });
}
fn header(rate: u32, length: u32, kind: u32, count: u32) -> Vec<u8> {
    let mut b = vec![0; 64];
    for (i, v) in [0, rate, 3, 0, 0, length, kind, 1, count]
        .iter()
        .enumerate()
    {
        b[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    b
}
fn send_rx(ws: &mut WebSocket<TcpStream>, samples: &[f32], count: u32) -> bool {
    let mut b = header(48_000, samples.len() as u32, 1, count);
    for value in samples {
        b.extend_from_slice(&value.to_le_bytes());
    }
    ws.send(Message::Binary(b.into())).is_ok()
}
struct ServeState<'a> {
    events: &'a Arc<Mutex<Vec<Record>>>,
    rx: &'a Arc<Mutex<Vec<f32>>>,
    rx_enabled: &'a AtomicBool,
    vfo: &'a AtomicU64,
    drop_after: &'a AtomicU64,
    period_ms: &'a AtomicU64,
    rate: &'a AtomicU64,
    tx_enable: &'a AtomicBool,
    stop: &'a AtomicBool,
}
fn serve(stream: TcpStream, connection: usize, state: ServeState<'_>) {
    let ServeState {
        events,
        rx,
        rx_enabled,
        vfo,
        drop_after,
        period_ms,
        rate,
        tx_enable,
        stop,
    } = state;
    // Read once per connection, like a real server's settings.
    let rate = rate.load(Ordering::Relaxed) as u32;
    let tx_enable = tx_enable.load(Ordering::Relaxed);
    let Ok(mut ws) = accept(stream) else {
        return;
    };
    ws.get_mut()
        .set_read_timeout(Some(Duration::from_millis(5)))
        .unwrap();
    let initial = format!(
        "PROTOCOL:FakeTci,2.1;TX_ENABLE:0,{tx_enable};VFO:0,0,{};READY;",
        vfo.load(Ordering::Relaxed)
    );
    if ws.send(Message::Text(initial.into())).is_err() {
        return;
    }
    let mut keyed = false;
    let mut audio = false;
    let mut rx_index = 0;
    let mut tx_blocks = 0u64;
    let mut chrono_count = 0u32;
    let mut next_chrono = Instant::now();
    let mut next_rx = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        match ws.read() {
            Ok(Message::Text(text)) => {
                for command in text.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                    let lower = command.to_ascii_lowercase();
                    record(events, connection, Event::Text(lower.clone()));
                    let reply = if lower == "audio_samplerate" {
                        Some(format!("AUDIO_SAMPLERATE:{rate};"))
                    } else if lower == "audio_stream_sample_type" {
                        Some("AUDIO_STREAM_SAMPLE_TYPE:float32;".to_string())
                    } else if lower == "audio_stream_channels" {
                        Some("AUDIO_STREAM_CHANNELS:1;".to_string())
                    } else if lower == "trx:0" {
                        Some(format!("TRX:0,{};", keyed))
                    } else if lower == "vfo:0,0" {
                        Some(format!("VFO:0,0,{};", vfo.load(Ordering::Relaxed)))
                    } else {
                        None
                    };
                    if lower.starts_with("trx:0,true") {
                        keyed = true;
                        let _ = ws.send(Message::Text("TRX:0,true;".into()));
                    }
                    if lower == "trx:0,false" {
                        keyed = false;
                        let _ = ws.send(Message::Text("TRX:0,false;".into()));
                    }
                    if lower == "audio_start:0" {
                        audio = true;
                    }
                    if let Some(reply) = reply {
                        let _ = ws.send(Message::Text(reply.into()));
                    }
                }
            }
            Ok(Message::Binary(bytes)) => {
                if bytes.len() >= 64 {
                    let field =
                        |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
                    if field(6) == 2
                        && field(5) <= 4096
                        && bytes.len() == 64 + field(5) as usize * 4
                    {
                        let samples = bytes[64..]
                            .chunks_exact(4)
                            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                            .collect();
                        record(
                            events,
                            connection,
                            Event::TxBlock(
                                TxHeader {
                                    rate: field(1),
                                    format: field(2),
                                    length: field(5),
                                    kind: field(6),
                                    channels: field(7),
                                    count: field(8),
                                },
                                samples,
                            ),
                        );
                        tx_blocks += 1;
                    }
                }
            }
            Ok(Message::Close(_)) => {
                record(events, connection, Event::Closed);
                // Send the Close reply tungstenite queued.
                let _ = ws.flush();
                break;
            }
            Ok(_) => {}
            Err(Error::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
        if tx_blocks >= drop_after.load(Ordering::Relaxed) {
            record(events, connection, Event::Dropped);
            break;
        }
        if keyed && Instant::now() >= next_chrono {
            let b = header(rate, 2048, 3, chrono_count);
            if ws.send(Message::Binary(b.into())).is_err() {
                break;
            }
            record(events, connection, Event::ChronoSent(2048));
            chrono_count += 1;
            next_chrono = Instant::now() + Duration::from_millis(period_ms.load(Ordering::Relaxed));
        }
        if audio && rx_enabled.load(Ordering::Relaxed) && Instant::now() >= next_rx {
            let data = rx.lock().unwrap();
            if rx_index < data.len() {
                let end = (rx_index + 2048).min(data.len());
                if !send_rx(&mut ws, &data[rx_index..end], (rx_index / 2048) as u32) {
                    break;
                }
                rx_index = end;
            }
            next_rx = Instant::now() + Duration::from_millis(43);
        }
    }
}
