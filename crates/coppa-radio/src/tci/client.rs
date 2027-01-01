//! One socket task owns commands, PTT, frequency and both audio directions.
use super::queue::{RxQueue, TxQueue};
use crate::tci_protocol::{
    encode_tx_block, format_command, parse_bool, parse_rx_block, parse_text, parse_tx_chrono,
    StreamHeader, HEADER_LEN, MAX_DATA_BYTES,
};
use crate::{PttControl, PttState};
use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::{mpsc as std_mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::protocol::{Message, WebSocketConfig};

/// How often the client pings an otherwise quiet server.
const HEARTBEAT_PERIOD: Duration = Duration::from_secs(2);
/// Silence after which a connection is treated as lost.
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(8);
/// How long a closing client waits for the server's Close (COP-378).
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
/// The longest a stop-time unkey connection may take to open (COP-395).
const STOP_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a stop-time unkey connection sends and waits for `READY;`
/// before it closes (COP-395).
const STOP_COMMAND_TIMEOUT: Duration = Duration::from_millis(750);
/// How long `TciClient::shutdown` waits for the socket task (COP-395).
const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

type TciSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Debug, Clone)]
pub struct TciOptions {
    pub audio: bool,
    pub connect_timeout: Duration,
    pub ready_timeout: Duration,
    pub reply_timeout: Duration,
    pub rx_queue_seconds: u32,
    pub tx_queue_seconds: u32,
}
impl Default for TciOptions {
    fn default() -> Self {
        Self {
            audio: true,
            connect_timeout: Duration::from_secs(2),
            ready_timeout: Duration::from_secs(5),
            reply_timeout: Duration::from_secs(1),
            rx_queue_seconds: 1,
            tx_queue_seconds: 2,
        }
    }
}
#[derive(Debug, Clone, Default)]
pub struct TciLink {
    pub connected: bool,
    pub losses: u64,
    pub last_error: Option<String>,
}
#[derive(Debug, Clone, Copy)]
pub struct TciTxProgress {
    pub consumed: u64,
    pub remaining: Duration,
}

enum Outbound {
    Text(String),
    Reconnect { session: u64, reason: &'static str },
}
struct RadioState {
    connected: bool,
    losses: u64,
    ptt: Option<bool>,
    ptt_epoch: u64,
    may_be_keyed: bool,
    want_tx: bool,
    tx_enable: bool,
    frequency: Option<u64>,
    frequency_epoch: u64,
    server: Option<String>,
    stopped: bool,
}
struct Shared {
    radio: Mutex<RadioState>,
    changed: Condvar,
    frequency_query: Mutex<()>,
    rx: Mutex<RxQueue>,
    rx_changed: Condvar,
    tx: Mutex<TxQueue>,
    rate: u32,
    address: String,
    audio: bool,
    reply_timeout: Duration,
    link: watch::Sender<TciLink>,
}
/// Dropping the last `Handle` closes `send` and `stop`, which the socket
/// task also takes as a stop (COP-395).
struct Handle {
    shared: Arc<Shared>,
    send: mpsc::UnboundedSender<Outbound>,
    /// Set once to ask the socket task to stop, even while adapters still
    /// hold this handle.
    stop: watch::Sender<bool>,
    /// Closes when the socket thread finishes.
    done: watch::Receiver<()>,
}
#[derive(Clone)]
pub struct TciClient {
    handle: Arc<Handle>,
    rx_taken: Arc<Mutex<bool>>,
    tx_taken: Arc<Mutex<bool>>,
}
impl TciClient {
    pub fn connect(address: &str, options: TciOptions) -> Result<Self> {
        let address = if address.starts_with("ws://") {
            address.to_owned()
        } else {
            format!("ws://{address}")
        };
        let (send, receive) = mpsc::unbounded_channel();
        let (startup_tx, startup_rx) = std_mpsc::sync_channel(1);
        let (link, _) = watch::channel(TciLink::default());
        let (stop, stop_rx) = watch::channel(false);
        let (done_tx, done) = watch::channel(());
        let thread_address = address.clone();
        let thread_options = options.clone();
        std::thread::Builder::new()
            .name("coppa-tci".into())
            .spawn(move || {
                // Dropped when this thread ends, which wakes `shutdown`.
                let _done = done_tx;
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => runtime.block_on(run(
                        thread_address,
                        thread_options,
                        send,
                        receive,
                        stop_rx,
                        startup_tx,
                        link,
                    )),
                    Err(error) => {
                        let _ = startup_tx.send(Err(anyhow!("TCI runtime: {error}")));
                    }
                }
            })?;
        let (shared, send) = startup_rx
            .recv_timeout(
                options.connect_timeout
                    + options.ready_timeout
                    + options.reply_timeout * 3
                    + Duration::from_secs(2),
            )
            .context("TCI startup timed out")??;
        Ok(Self {
            handle: Arc::new(Handle {
                shared,
                send,
                stop,
                done,
            }),
            rx_taken: Arc::new(Mutex::new(false)),
            tx_taken: Arc::new(Mutex::new(false)),
        })
    }
    pub fn address(&self) -> &str {
        &self.handle.shared.address
    }
    pub fn audio_rate(&self) -> Option<u32> {
        self.handle.shared.audio.then_some(self.handle.shared.rate)
    }
    pub fn server(&self) -> Option<String> {
        self.handle.shared.radio.lock().unwrap().server.clone()
    }
    pub fn ptt(&self) -> TciPtt {
        TciPtt {
            handle: self.handle.clone(),
        }
    }
    pub fn rx_audio(&self) -> Option<TciRxAudio> {
        if !self.handle.shared.audio {
            return None;
        }
        let mut taken = self.rx_taken.lock().unwrap();
        if *taken {
            None
        } else {
            *taken = true;
            Some(TciRxAudio {
                handle: self.handle.clone(),
            })
        }
    }
    pub fn tx_audio(&self) -> Option<TciTxAudio> {
        if !self.handle.shared.audio {
            return None;
        }
        let mut taken = self.tx_taken.lock().unwrap();
        if *taken {
            None
        } else {
            *taken = true;
            Some(TciTxAudio {
                handle: self.handle.clone(),
            })
        }
    }
    pub fn link(&self) -> watch::Receiver<TciLink> {
        self.handle.shared.link.subscribe()
    }
    /// Stops the session this client, its clones and its adapters share,
    /// and waits up to 5 s for the socket task to finish (COP-395).
    ///
    /// A connected session unkeys if it may have keyed, stops audio and
    /// closes. A session stopped while the link is down and that may have
    /// keyed the radio makes one bounded connection to send `TRX:0,false;`.
    /// The return gives no PTT confirmation: an unreachable server, or a
    /// wait that runs out, can still leave the radio keyed. Later and
    /// concurrent calls share the same stop. Needs a Tokio runtime with
    /// the time driver enabled.
    pub async fn shutdown(&self) {
        self.handle.stop.send_replace(true);
        let mut done = self.handle.done.clone();
        let _ = tokio::time::timeout(SHUTDOWN_WAIT, async move {
            while done.changed().await.is_ok() {}
        })
        .await;
    }
}

pub struct TciPtt {
    handle: Arc<Handle>,
}
impl TciPtt {
    fn request(&self, text: &str) -> Result<()> {
        if !self.handle.shared.radio.lock().unwrap().connected {
            bail!(
                "TCI connection to {} is down; transmit off goes first when it reconnects",
                self.handle.shared.address
            );
        }
        self.handle
            .send
            .send(Outbound::Text(text.into()))
            .map_err(|_| anyhow!("TCI client stopped"))
    }
    fn wait_for_ptt(&self, expected: bool, epoch: u64) -> Result<()> {
        let shared = &self.handle.shared;
        let deadline = Instant::now() + shared.reply_timeout;
        let mut state = shared.radio.lock().unwrap();
        let mut resent = false;
        loop {
            if !state.connected {
                bail!(
                    "TCI connection to {} is down; transmit off goes first when it reconnects",
                    shared.address
                );
            }
            if state.ptt_epoch > epoch && state.ptt == Some(expected) {
                if !expected {
                    state.may_be_keyed = false;
                }
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                bail!("TCI server did not confirm TRX:0,{}", expected);
            }
            if !resent
                && now.duration_since(deadline - shared.reply_timeout) >= Duration::from_millis(250)
            {
                let text = if expected && shared.audio {
                    "TRX:0,true,tci;"
                } else if expected {
                    "TRX:0,true;"
                } else {
                    "TRX:0,false;"
                };
                let _ = self.handle.send.send(Outbound::Text(text.into()));
                resent = true;
            }
            let (next, _) = shared
                .changed
                .wait_timeout(state, (deadline - now).min(Duration::from_millis(100)))
                .unwrap();
            state = next;
            if state.ptt_epoch <= epoch {
                let _ = self.handle.send.send(Outbound::Text("TRX:0;".into()));
            }
        }
    }
}
impl PttControl for TciPtt {
    fn set_ptt(&mut self, value: PttState) -> Result<()> {
        let tx = value == PttState::Tx;
        let epoch = {
            let mut state = self.handle.shared.radio.lock().unwrap();
            if !state.connected {
                bail!(
                    "TCI connection to {} is down; transmit off goes first when it reconnects",
                    self.handle.shared.address
                );
            }
            if tx && !state.tx_enable {
                bail!("the radio does not allow transmit (TX_ENABLE:0,false)");
            }
            if tx {
                state.may_be_keyed = true;
                self.handle.shared.tx.lock().unwrap().on_key();
            }
            state.want_tx = tx;
            state.ptt_epoch
        };
        let command = if tx && self.handle.shared.audio {
            format_command("TRX", &["0", "true", "tci"])
        } else if tx {
            format_command("TRX", &["0", "true"])
        } else {
            format_command("TRX", &["0", "false"])
        };
        self.request(&command)?;
        self.request(&format_command("TRX", &["0"]))?;
        self.wait_for_ptt(tx, epoch)
    }
    fn get_ptt(&mut self) -> Result<PttState> {
        let state = self.handle.shared.radio.lock().unwrap();
        if !state.connected {
            bail!("TCI connection is down");
        }
        match state.ptt {
            Some(true) => Ok(PttState::Tx),
            Some(false) => Ok(PttState::Rx),
            None => bail!("TCI PTT state is unknown"),
        }
    }
    fn query_frequency(&mut self) -> Result<u64> {
        let shared = &self.handle.shared;
        let _query = shared
            .frequency_query
            .try_lock()
            .map_err(|_| anyhow!("a TCI VFO query is already pending"))?;
        let mut state = shared.radio.lock().unwrap();
        if !state.connected {
            bail!("TCI connection is down");
        }
        let epoch = state.frequency_epoch;
        let session = state.losses;
        self.handle
            .send
            .send(Outbound::Text(format_command("VFO", &["0", "0"])))
            .map_err(|_| anyhow!("TCI client stopped"))?;
        let deadline = Instant::now() + shared.reply_timeout;
        loop {
            if !state.connected || state.losses != session {
                bail!("TCI connection is down");
            }
            if state.frequency_epoch > epoch {
                return state
                    .frequency
                    .ok_or_else(|| anyhow!("TCI frequency is unknown"));
            }
            let now = Instant::now();
            if now >= deadline {
                let reason = "TCI server did not answer VFO:0,0;";
                // VFO replies have no request ID. Block new queries before
                // releasing the lock and discard this socket with its late reply.
                state.connected = false;
                shared.changed.notify_all();
                let _ = self
                    .handle
                    .send
                    .send(Outbound::Reconnect { session, reason });
                bail!("{reason}");
            }
            let (next, _) = shared.changed.wait_timeout(state, deadline - now).unwrap();
            state = next;
        }
    }
}

pub struct TciRxAudio {
    handle: Arc<Handle>,
}
impl TciRxAudio {
    pub fn sample_rate(&self) -> u32 {
        self.handle.shared.rate
    }
    pub fn read(&mut self, out: &mut [f32]) -> Result<usize> {
        let shared = &self.handle.shared;
        let mut rx = shared.rx.lock().unwrap();
        let n = rx.read(out);
        if n > 0 {
            return Ok(n);
        }
        let (mut rx, _) = shared
            .rx_changed
            .wait_timeout(rx, Duration::from_millis(20))
            .unwrap();
        let n = rx.read(out);
        if n == 0 && shared.radio.lock().unwrap().stopped {
            bail!("TCI client stopped");
        }
        Ok(n)
    }
}
pub struct TciTxAudio {
    handle: Arc<Handle>,
}
impl TciTxAudio {
    pub fn sample_rate(&self) -> u32 {
        self.handle.shared.rate
    }
    pub fn write(&mut self, samples: &[f32]) -> Result<usize> {
        if self.handle.shared.radio.lock().unwrap().stopped {
            bail!("TCI client stopped");
        }
        let (connected, keyed) = {
            let state = self.handle.shared.radio.lock().unwrap();
            (state.connected, state.want_tx)
        };
        Ok(self
            .handle
            .shared
            .tx
            .lock()
            .unwrap()
            .write(samples, connected, keyed))
    }
    pub fn progress(&self) -> Result<TciTxProgress> {
        if self.handle.shared.radio.lock().unwrap().stopped {
            bail!("TCI client stopped");
        }
        let tx = self.handle.shared.tx.lock().unwrap();
        Ok(TciTxProgress {
            consumed: tx.consumed,
            remaining: tx.remaining(),
        })
    }
    pub fn discard(&mut self) -> Result<u64> {
        Ok(self.handle.shared.tx.lock().unwrap().discard())
    }
}

fn update_text(shared: &Shared, text: &str) {
    for command in parse_text(text) {
        let mut state = shared.radio.lock().unwrap();
        match command.name.as_str() {
            "protocol" => state.server = Some(command.args.join(",")),
            // coppad drives transceiver 0 and its VFO A only; state for any
            // other transceiver or VFO must not be taken as its own.
            "tx_enable" if command.args.len() >= 2 && command.args[0] == "0" => {
                if let Some(value) = parse_bool(command.args[1]) {
                    state.tx_enable = value;
                }
            }
            "trx" if command.args.len() >= 2 && command.args[0] == "0" => {
                if let Some(value) = parse_bool(command.args[1]) {
                    state.ptt = Some(value);
                    state.ptt_epoch += 1;
                    shared.changed.notify_all();
                }
            }
            "vfo"
                if command.args.len() >= 3 && command.args[0] == "0" && command.args[1] == "0" =>
            {
                if let Ok(hz) = command.args[2].parse() {
                    state.frequency = Some(hz);
                    state.frequency_epoch += 1;
                    shared.changed.notify_all();
                }
            }
            _ => {}
        }
    }
}

async fn send_text<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>, text: &str) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    ws.send(Message::Text(text.to_owned().into())).await?;
    Ok(())
}

/// Sends Close, then reads until the server's Close, the end of the
/// connection or `CLOSE_TIMEOUT`. Closing a socket with unread data makes the
/// kernel reset the connection and drop what it has not sent yet, which can
/// be a `TRX:0,false;` that `send` already reported as written (COP-378).
pub(super) async fn close_gracefully<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let _ = tokio::time::timeout(Duration::from_secs(1), ws.close(None)).await;
    let deadline = tokio::time::Instant::now() + CLOSE_TIMEOUT;
    while let Ok(Some(Ok(message))) = tokio::time::timeout_at(deadline, ws.next()).await {
        if matches!(message, Message::Close(_)) {
            break;
        }
    }
}

fn capture_initial(initial: &mut Vec<String>, text: &str) -> Result<()> {
    if initial.len() >= 256
        || initial.iter().map(String::len).sum::<usize>() + text.len() > 64 * 1024
    {
        bail!("TCI initialization exceeded 64 KiB or 256 messages");
    }
    initial.push(text.to_owned());
    Ok(())
}

/// Opens the WebSocket with the 64 KiB frame and message caps.
async fn open_socket(address: &str, timeout: Duration) -> Result<TciSocket> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(64 * 1024))
        .max_frame_size(Some(64 * 1024));
    let (ws, _) = tokio::time::timeout(
        timeout,
        tokio_tungstenite::connect_async_with_config(address, Some(config), false),
    )
    .await
    .context("TCI connect timed out")??;
    Ok(ws)
}

async fn negotiate(
    address: &str,
    options: &TciOptions,
    may_be_keyed: bool,
) -> Result<(TciSocket, u32, Vec<String>)> {
    let mut ws = open_socket(address, options.connect_timeout).await?;
    match setup_session(&mut ws, options, may_be_keyed).await {
        Ok((rate, initial)) => Ok((ws, rate, initial)),
        Err(error) => {
            if may_be_keyed {
                // COP-395: this socket carries a `TRX:0,false;` and may hold
                // server data it has not read. Dropping it could reset the
                // connection before the server reads the unkey.
                close_gracefully(&mut ws).await;
            }
            Err(error)
        }
    }
}

/// Everything after the WebSocket opens: the keyed-session unkey, `READY;`,
/// the audio settings and the first PTT query.
async fn setup_session(
    ws: &mut TciSocket,
    options: &TciOptions,
    may_be_keyed: bool,
) -> Result<(u32, Vec<String>)> {
    if may_be_keyed {
        send_text(ws, "TRX:0,false;").await?;
    }
    let deadline = tokio::time::Instant::now() + options.ready_timeout;
    let mut initial = Vec::new();
    loop {
        let message = tokio::time::timeout_at(deadline, ws.next())
            .await
            .map_err(|_| {
                anyhow!(
                    "the server sent no READY; within {} s",
                    options.ready_timeout.as_secs()
                )
            })?
            .ok_or_else(|| anyhow!("TCI server closed before READY;"))??;
        if let Message::Text(text) = message {
            let ready = parse_text(&text).iter().any(|c| c.name == "ready");
            capture_initial(&mut initial, &text)?;
            if ready {
                break;
            }
        }
    }
    if may_be_keyed {
        // A server may ignore commands sent before its READY; say it again.
        send_text(ws, "TRX:0,false;").await?;
    }
    let mut rate = 48_000;
    if options.audio {
        for text in [
            "AUDIO_SAMPLERATE:48000;",
            "AUDIO_STREAM_SAMPLE_TYPE:float32;",
            "AUDIO_STREAM_CHANNELS:1;",
            "TX_STREAM_AUDIO_BUFFERING:50;",
        ] {
            send_text(ws, text).await?;
        }
        for (name, expected) in [
            ("AUDIO_SAMPLERATE", "48000"),
            ("AUDIO_STREAM_SAMPLE_TYPE", "float32"),
            ("AUDIO_STREAM_CHANNELS", "1"),
        ] {
            send_text(ws, &format!("{name};")).await?;
            let mut value = expected.to_owned();
            let deadline = tokio::time::Instant::now() + options.reply_timeout;
            loop {
                match tokio::time::timeout_at(deadline, ws.next()).await {
                    Ok(Some(Ok(Message::Text(text)))) => {
                        if let Some(command) = parse_text(&text)
                            .into_iter()
                            .find(|c| c.name.eq_ignore_ascii_case(name))
                        {
                            if let Some(last) = command.args.last() {
                                value = (*last).to_owned();
                            }
                            capture_initial(&mut initial, &text)?;
                            break;
                        }
                        capture_initial(&mut initial, &text)?;
                    }
                    Ok(Some(Ok(_))) => continue,
                    Ok(Some(Err(error))) => return Err(error.into()),
                    Ok(None) => bail!("TCI server closed during audio negotiation"),
                    Err(_) => {
                        tracing::warn!(
                            setting = name,
                            assumed = expected,
                            "TCI server did not answer audio setting"
                        );
                        break;
                    }
                }
            }
            match name {
                "AUDIO_SAMPLERATE" => {
                    rate = value.parse().with_context(|| {
                        format!("the server answered AUDIO_SAMPLERATE:{value};")
                    })?;
                    if ![8_000, 12_000, 24_000, 48_000].contains(&rate) {
                        bail!("the server answered AUDIO_SAMPLERATE:{value}; unsupported rate");
                    }
                }
                "AUDIO_STREAM_SAMPLE_TYPE" if !value.eq_ignore_ascii_case("float32") => bail!(
                    "the server answered AUDIO_STREAM_SAMPLE_TYPE:{value}; coppad needs float32"
                ),
                "AUDIO_STREAM_CHANNELS" if value != "1" => {
                    bail!("the server answered AUDIO_STREAM_CHANNELS:{value}; coppad needs 1")
                }
                _ => {}
            }
        }
        send_text(ws, "AUDIO_START:0;").await?;
    }
    send_text(ws, "TRX:0;").await?;
    // Frequency reads must be fresh. An unsolicited startup VFO read can
    // produce a delayed reply after a host query, which TCI cannot correlate.
    Ok((rate, initial))
}

/// COP-395: a session that may have keyed the radio stopped while its link
/// was down. Make one bounded connection that sends `TRX:0,false;` at once,
/// repeats it if `READY;` arrives in time, then closes. It never negotiates
/// audio or becomes a live session.
async fn unkey_on_stop(address: &str, options: &TciOptions) {
    let timeout = options.connect_timeout.min(STOP_CONNECT_TIMEOUT);
    let mut ws = match open_socket(address, timeout).await {
        Ok(ws) => ws,
        Err(error) => {
            tracing::error!(address = %address, error = %format!("{error:#}"), "TCI stopped while disconnected and could not send transmit off; the radio may still be keyed");
            return;
        }
    };
    let deadline = tokio::time::Instant::now() + STOP_COMMAND_TIMEOUT;
    let sent = matches!(
        tokio::time::timeout_at(deadline, send_text(&mut ws, "TRX:0,false;")).await,
        Ok(Ok(()))
    );
    if sent {
        // A server may ignore commands sent before its READY; say it again.
        while let Ok(Some(Ok(message))) = tokio::time::timeout_at(deadline, ws.next()).await {
            if let Message::Text(text) = message {
                if parse_text(&text).iter().any(|c| c.name == "ready") {
                    let _ =
                        tokio::time::timeout_at(deadline, send_text(&mut ws, "TRX:0,false;")).await;
                    break;
                }
            }
        }
    }
    close_gracefully(&mut ws).await;
    if sent {
        tracing::info!(address = %address, "TCI stopped while disconnected; sent transmit off on a final connection");
    } else {
        tracing::error!(address = %address, "TCI stopped while disconnected and could not send transmit off; the radio may still be keyed");
    }
}

/// Resolves once a stop is requested or every handle is gone (COP-395).
async fn stop_requested(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

/// Publishes a stopped, disconnected session to the adapters and link
/// watchers that may still hold it.
fn finish(shared: &Shared, link: &watch::Sender<TciLink>) {
    {
        let mut state = shared.radio.lock().unwrap();
        state.stopped = true;
        state.connected = false;
    }
    shared.changed.notify_all();
    shared.rx_changed.notify_all();
    link.send_modify(|link| link.connected = false);
}

/// Unkeys if the session may have keyed, stops audio and closes.
async fn stop_connected(ws: &mut TciSocket, shared: &Shared, options: &TciOptions) {
    let keyed = shared.radio.lock().unwrap().may_be_keyed;
    if keyed {
        let _ = tokio::time::timeout(Duration::from_secs(1), send_text(ws, "TRX:0,false;")).await;
    }
    if options.audio {
        let _ = tokio::time::timeout(Duration::from_secs(1), send_text(ws, "AUDIO_STOP:0;")).await;
    }
    close_gracefully(ws).await;
}

fn warn_limited(warnings: &mut HashMap<String, (Option<Instant>, u64)>, reason: &str) {
    let (last, count) = warnings.entry(reason.to_owned()).or_insert((None, 0));
    *count = count.saturating_add(1);
    if last.is_none_or(|at| at.elapsed() >= Duration::from_secs(10)) {
        tracing::warn!(reason, count = *count, "TCI block dropped");
        *count = 0;
        *last = Some(Instant::now());
    }
}

async fn run(
    address: String,
    options: TciOptions,
    send: mpsc::UnboundedSender<Outbound>,
    mut receive: mpsc::UnboundedReceiver<Outbound>,
    mut stop: watch::Receiver<bool>,
    startup: std_mpsc::SyncSender<Result<(Arc<Shared>, mpsc::UnboundedSender<Outbound>)>>,
    link: watch::Sender<TciLink>,
) {
    let (mut ws, rate, initial) = match negotiate(&address, &options, false).await {
        Ok(session) => session,
        Err(error) => {
            let _ = startup.send(Err(error));
            return;
        }
    };
    let shared = Arc::new(Shared {
        radio: Mutex::new(RadioState {
            connected: true,
            losses: 0,
            ptt: None,
            ptt_epoch: 0,
            may_be_keyed: false,
            want_tx: false,
            tx_enable: true,
            frequency: None,
            frequency_epoch: 0,
            server: None,
            stopped: false,
        }),
        changed: Condvar::new(),
        frequency_query: Mutex::new(()),
        rx: Mutex::new(RxQueue::new(rate, options.rx_queue_seconds)),
        rx_changed: Condvar::new(),
        tx: Mutex::new(TxQueue::new(rate, options.tx_queue_seconds)),
        rate,
        address: address.clone(),
        audio: options.audio,
        reply_timeout: options.reply_timeout,
        link: link.clone(),
    });
    for text in &initial {
        update_text(&shared, text);
    }
    tracing::info!(address = %address, server = ?shared.radio.lock().unwrap().server, audio_rate = ?options.audio.then_some(rate), "TCI connected");
    link.send_replace(TciLink {
        connected: true,
        losses: 0,
        last_error: None,
    });
    if startup.send(Ok((shared.clone(), send))).is_err() {
        // `connect` gave up waiting; nobody can use or stop this session.
        if options.audio {
            let _ =
                tokio::time::timeout(Duration::from_secs(1), send_text(&mut ws, "AUDIO_STOP:0;"))
                    .await;
        }
        close_gracefully(&mut ws).await;
        return;
    }
    let mut losses = 0;
    let mut count = 0u32;
    let mut key_command_active = false;
    let mut tx_samples = [0.0f32; 4096];
    let mut encoded = Vec::with_capacity(HEADER_LEN + MAX_DATA_BYTES);
    let mut backoff = Duration::from_millis(250);
    let mut warnings = HashMap::new();
    loop {
        // A peer that vanishes without closing (power loss, a dropped
        // network) never errors the read. Ping it and treat silence as loss.
        let mut heartbeat = tokio::time::interval(HEARTBEAT_PERIOD);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_heard = tokio::time::Instant::now();
        let reason: String = loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    if last_heard.elapsed() >= HEARTBEAT_TIMEOUT {
                        break format!("no data from the TCI server for {} s", HEARTBEAT_TIMEOUT.as_secs());
                    }
                    if let Err(error) = ws.send(Message::Ping(Vec::new().into())).await { break format!("{error:#}"); }
                },
                () = stop_requested(&mut stop) => {
                    stop_connected(&mut ws, &shared, &options).await;
                    finish(&shared, &link);
                    return;
                },
                command = receive.recv() => match command {
                    Some(Outbound::Text(text)) => {
                        if text.starts_with("TRX:0,true") && !key_command_active {
                            count = 0;
                            key_command_active = true;
                        } else if text == "TRX:0,false;" {
                            key_command_active = false;
                        }
                        if let Err(error) = send_text(&mut ws, &text).await { break format!("{error:#}"); }
                    },
                    Some(Outbound::Reconnect { session, reason }) => {
                        if session == losses {
                            // This socket still works: unkey on it before closing,
                            // so the server sees the old session end unkeyed.
                            let keyed = shared.radio.lock().unwrap().may_be_keyed;
                            if keyed { let _ = tokio::time::timeout(Duration::from_secs(1), send_text(&mut ws, "TRX:0,false;")).await; }
                            close_gracefully(&mut ws).await;
                            break reason.into();
                        }
                    }
                    None => {
                        stop_connected(&mut ws, &shared, &options).await;
                        finish(&shared, &link);
                        return;
                    }
                },
                message = ws.next() => { last_heard = tokio::time::Instant::now(); match message {
                    Some(Ok(Message::Text(text))) => update_text(&shared, &text),
                    Some(Ok(Message::Binary(bytes))) => {
                        if let Ok(header) = StreamHeader::parse(&bytes) {
                            if header.stream_type == 3 && header.receiver == 0 {
                                if let Ok(len) = parse_tx_chrono(&bytes) {
                                    let keyed = { let state = shared.radio.lock().unwrap(); state.ptt == Some(true) && state.want_tx };
                                    shared.tx.lock().unwrap().pop_into(&mut tx_samples[..len as usize], keyed, rate);
                                    if encode_tx_block(&mut encoded, rate, count, &tx_samples[..len as usize]).is_ok() {
                                        count = count.wrapping_add(1);
                                        if let Err(error) = ws.send(Message::Binary(encoded.clone().into())).await { break format!("{error:#}"); }
                                    }
                                } else { warn_limited(&mut warnings, "invalid TX_CHRONO"); }
                            } else if header.stream_type == 1 && options.audio {
                                match parse_rx_block(&bytes, rate) {
                                    Ok(block) => { let dropped = shared.rx.lock().unwrap().push_iter(block.samples()); shared.rx_changed.notify_all(); if dropped > 0 { warn_limited(&mut warnings, "RX queue overflow"); } },
                                    Err(error) => warn_limited(&mut warnings, &format!("invalid RX block: {error:?}")),
                                }
                            }
                        }
                    },
                    Some(Ok(Message::Ping(data))) => { if let Err(error) = ws.send(Message::Pong(data)).await { break format!("{error:#}"); } },
                    Some(Ok(Message::Close(_))) | None => break "server closed the TCI connection".into(),
                    Some(Err(error)) => break format!("{error:#}"),
                    _ => {}
                }}
            }
        };
        losses += 1;
        let keyed = {
            let mut state = shared.radio.lock().unwrap();
            state.connected = false;
            state.losses = losses;
            state.ptt = None;
            state.frequency = None;
            state.tx_enable = false;
            state.may_be_keyed
        };
        shared.changed.notify_all();
        link.send_replace(TciLink {
            connected: false,
            losses,
            last_error: Some(reason.clone()),
        });
        tracing::error!(address = %address, keyed, error = %reason, "TCI connection lost; reconnecting");
        loop {
            // Commands queued while the link is down are dropped (PTT calls
            // already fail while disconnected), but they must not restart
            // the backoff wait.
            let wait = tokio::time::sleep(backoff);
            tokio::pin!(wait);
            let stopping = loop {
                tokio::select! {
                    // A stop wins over a backoff that is also ready.
                    biased;
                    () = stop_requested(&mut stop) => break true,
                    command = receive.recv() => {
                        if command.is_none() {
                            break true;
                        }
                    }
                    _ = &mut wait => break false,
                }
            };
            if stopping {
                // COP-395: no socket is left to carry an unkey, so open one.
                if keyed {
                    unkey_on_stop(&address, &options).await;
                }
                finish(&shared, &link);
                return;
            }
            match negotiate(&address, &options, keyed).await {
                Ok((next_ws, next_rate, initial)) if next_rate == rate => {
                    ws = next_ws;
                    {
                        let mut state = shared.radio.lock().unwrap();
                        state.ptt = None;
                        state.frequency = None;
                        state.tx_enable = true;
                        state.want_tx = false;
                    }
                    for text in &initial {
                        update_text(&shared, text);
                    }
                    shared.radio.lock().unwrap().connected = true;
                    shared.changed.notify_all();
                    link.send_replace(TciLink {
                        connected: true,
                        losses,
                        last_error: None,
                    });
                    if keyed {
                        tracing::info!(address = %address, "TCI reconnected; sent transmit off first");
                    } else {
                        tracing::info!(address = %address, "TCI reconnected");
                    }
                    backoff = Duration::from_millis(250);
                    count = 0;
                    key_command_active = false;
                    break;
                }
                Ok((mut next_ws, next_rate, _)) => {
                    tracing::error!(
                        old_rate = rate,
                        new_rate = next_rate,
                        "TCI reconnect changed audio rate"
                    );
                    close_gracefully(&mut next_ws).await;
                }
                Err(error) => tracing::debug!(error = %error, "TCI reconnect failed"),
            }
            // A stop that came during this attempt is seen first by the
            // next wait, which then unkeys if needed.
            backoff = (backoff * 2).min(Duration::from_secs(5));
        }
    }
}
