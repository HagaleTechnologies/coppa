//! COP-304: the audio input worker loop shared by `coppad` and the KISS TNC,
//! and the failure report both of coppad's audio workers send.
//!
//! [`pump_input`] moves captured audio into the input ring until shutdown,
//! until the ring's consumer is gone, or until the source fails, and says
//! which of the three ended it. A source read error is a lost device
//! (`CpalSource::read` fails after a terminal stream error), so the loop stops
//! on the first one instead of retrying a dead stream forever.
//! [`run_input_worker`] is coppad's worker body once its device is open: it
//! runs the pump and turns a failure into one [`DaemonEvent::AudioFailed`]
//! through [`report_audio_failure`], which the output worker uses as well.
//! The event loop then stops and `coppad` exits with status 1, so its
//! service manager restarts it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use coppa_audio::{AudioRingProducer, AudioSource, Direction};
use tokio::sync::mpsc;

use crate::event_loop::DaemonEvent;

/// How long the input loop sleeps after a read that returned no samples.
pub const INPUT_IDLE: Duration = Duration::from_millis(10);

/// How long [`report_audio_failure`] waits between attempts on a full
/// event channel.
const REPORT_RETRY: Duration = Duration::from_millis(10);

/// Why an input pump stopped.
#[derive(Debug)]
pub enum WorkerStop {
    /// The shared shutdown flag was set.
    Shutdown,
    /// The input ring's consumer was dropped; nobody reads the audio.
    Abandoned,
    /// The source returned an error: the capture device is lost.
    Failed(anyhow::Error),
}

/// Move captured audio from `source` into `producer` until shutdown, until
/// the ring's consumer is gone, or until the first read error. A read that
/// returns no samples sleeps [`INPUT_IDLE`] and tries again.
pub fn pump_input<S: AudioSource + ?Sized>(
    source: &mut S,
    producer: &mut AudioRingProducer,
    shutdown: &AtomicBool,
) -> WorkerStop {
    let mut buf = vec![0.0f32; 1024];
    loop {
        if shutdown.load(Ordering::Acquire) {
            return WorkerStop::Shutdown;
        }
        if producer.is_abandoned() {
            return WorkerStop::Abandoned;
        }
        match source.read(&mut buf) {
            Ok(n) if n > 0 => {
                producer.write(&buf[..n]);
            }
            Ok(_) => std::thread::sleep(INPUT_IDLE),
            Err(error) => return WorkerStop::Failed(error),
        }
    }
}

/// coppad's input worker after its device opened: run [`pump_input`] and,
/// when the source fails, report it to the event loop once as
/// `AudioFailed { direction: Input, .. }`. Returns why the pump stopped.
pub fn run_input_worker<S: AudioSource + ?Sized>(
    source: &mut S,
    producer: &mut AudioRingProducer,
    shutdown: &AtomicBool,
    event_tx: &mpsc::Sender<DaemonEvent>,
) -> WorkerStop {
    let stop = pump_input(source, producer, shutdown);
    if let WorkerStop::Failed(error) = &stop {
        report_audio_failure(event_tx, shutdown, Direction::Input, error);
    }
    stop
}

/// Tell the event loop an audio stream failed after startup. Called from a
/// blocking worker thread. A full channel is retried every 10 ms until the
/// shutdown flag is set, and a closed one (the loop is gone) is given up at
/// once, so this never blocks a worker forever: the runtime waits for every
/// blocking worker when the process exits.
pub fn report_audio_failure(
    event_tx: &mpsc::Sender<DaemonEvent>,
    shutdown: &AtomicBool,
    direction: Direction,
    error: &anyhow::Error,
) {
    let mut event = DaemonEvent::AudioFailed {
        direction,
        reason: format!("{error:#}"),
    };
    loop {
        match event_tx.try_send(event) {
            Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => return,
            Err(mpsc::error::TrySendError::Full(returned)) => {
                if shutdown.load(Ordering::Acquire) {
                    return;
                }
                event = returned;
                std::thread::sleep(REPORT_RETRY);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use anyhow::Result;
    use coppa_audio::AudioSource;

    /// A capture source that fills the whole buffer for `ok_reads` reads
    /// and then fails every read, like a device unplugged mid-stream.
    /// `reads` counts every call, failing ones included.
    pub struct FailingSource {
        pub ok_reads: usize,
        pub reads: Arc<AtomicUsize>,
    }

    impl FailingSource {
        pub fn new(ok_reads: usize) -> Self {
            Self {
                ok_reads,
                reads: Arc::default(),
            }
        }
    }

    impl AudioSource for FailingSource {
        fn read(&mut self, buf: &mut [f32]) -> Result<usize> {
            let done = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if done >= self.ok_reads {
                anyhow::bail!("simulated input failure");
            }
            buf.fill(0.25);
            Ok(buf.len())
        }
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn start(&mut self) -> Result<()> {
            Ok(())
        }
        fn stop(&mut self) -> Result<()> {
            Ok(())
        }
    }

    /// A live capture source that never has audio.
    pub struct QuietSource;

    impl AudioSource for QuietSource {
        fn read(&mut self, _buf: &mut [f32]) -> Result<usize> {
            Ok(0)
        }
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn start(&mut self) -> Result<()> {
            Ok(())
        }
        fn stop(&mut self) -> Result<()> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{FailingSource, QuietSource};
    use super::*;
    use coppa_audio::audio_ring;
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::Instant;

    /// Join `handle` once it finishes, failing the test after `limit`.
    fn join_within<T>(handle: JoinHandle<T>, limit: Duration) -> T {
        let deadline = Instant::now() + limit;
        while !handle.is_finished() {
            assert!(
                Instant::now() < deadline,
                "the worker did not stop within {limit:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        handle.join().expect("worker thread panicked")
    }

    /// AC3: three good reads are forwarded, the first failing read stops
    /// the pump with its error, and no further read is attempted.
    #[test]
    fn pump_input_forwards_audio_then_stops_on_a_read_error() {
        let (mut producer, consumer) = audio_ring(1 << 16);
        let source = FailingSource::new(3);
        let reads = source.reads.clone();
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = shutdown.clone();
        let handle = std::thread::spawn(move || {
            let mut source = source;
            pump_input(&mut source, &mut producer, &flag)
        });
        let stop = join_within(handle, Duration::from_secs(1));
        match stop {
            WorkerStop::Failed(e) => assert_eq!(e.to_string(), "simulated input failure"),
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(consumer.available(), 3 * 1024);
        assert_eq!(reads.load(Ordering::SeqCst), 4, "no read after the error");
        assert!(!shutdown.load(Ordering::Acquire));
    }

    /// AC3: a live but quiet source is not a failure: the pump keeps
    /// waiting until the shutdown flag is set.
    #[test]
    fn pump_input_keeps_waiting_on_a_quiet_source_until_shutdown() {
        let (mut producer, _consumer) = audio_ring(1024);
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = shutdown.clone();
        let handle = std::thread::spawn(move || pump_input(&mut QuietSource, &mut producer, &flag));
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !handle.is_finished(),
            "a quiet source must not end the pump"
        );
        shutdown.store(true, Ordering::Release);
        let stop = join_within(handle, Duration::from_secs(1));
        assert!(matches!(stop, WorkerStop::Shutdown), "got {stop:?}");
    }

    /// AC3: with nobody reading the ring, the pump stops as before.
    #[test]
    fn pump_input_stops_when_the_ring_consumer_is_gone() {
        let (mut producer, consumer) = audio_ring(1024);
        drop(consumer);
        let stop = pump_input(&mut QuietSource, &mut producer, &AtomicBool::new(false));
        assert!(matches!(stop, WorkerStop::Abandoned), "got {stop:?}");
    }

    /// AC4: a read error reaches the event loop exactly once, as an input
    /// `AudioFailed` carrying the source's error text.
    #[test]
    fn run_input_worker_reports_a_read_error_once() {
        let (event_tx, mut event_rx) = mpsc::channel(4);
        let (mut producer, _consumer) = audio_ring(1 << 16);
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = shutdown.clone();
        let handle = std::thread::spawn(move || {
            let mut source = FailingSource::new(3);
            run_input_worker(&mut source, &mut producer, &flag, &event_tx)
        });
        let stop = join_within(handle, Duration::from_secs(1));
        assert!(matches!(stop, WorkerStop::Failed(_)), "got {stop:?}");
        match event_rx.try_recv() {
            Ok(DaemonEvent::AudioFailed { direction, reason }) => {
                assert_eq!(direction, Direction::Input);
                assert!(
                    reason.contains("simulated input failure"),
                    "reason: {reason}"
                );
            }
            other => panic!("expected one AudioFailed, got {other:?}"),
        }
        assert!(event_rx.try_recv().is_err(), "reported more than once");
    }

    /// AC4: a worker stopped by the shutdown flag reports nothing.
    #[test]
    fn run_input_worker_reports_nothing_on_shutdown() {
        let (event_tx, mut event_rx) = mpsc::channel(4);
        let (mut producer, _consumer) = audio_ring(1024);
        let stop = run_input_worker(
            &mut QuietSource,
            &mut producer,
            &AtomicBool::new(true),
            &event_tx,
        );
        assert!(matches!(stop, WorkerStop::Shutdown), "got {stop:?}");
        assert!(event_rx.try_recv().is_err());
    }

    /// AC4: on a full channel whose loop has stopped, the report gives up
    /// once the shutdown flag is set instead of blocking the worker.
    #[test]
    fn report_audio_failure_gives_up_on_a_full_channel_after_shutdown() {
        let (event_tx, mut event_rx) = mpsc::channel(1);
        event_tx.try_send(DaemonEvent::Shutdown).unwrap();
        let shutdown = Arc::new(AtomicBool::new(true));
        let flag = shutdown.clone();
        let handle = std::thread::spawn(move || {
            report_audio_failure(
                &event_tx,
                &flag,
                Direction::Output,
                &anyhow::anyhow!("output stream failed"),
            );
        });
        join_within(handle, Duration::from_secs(1));
        // The receiver stayed alive throughout; only the pre-filled event
        // is there.
        assert!(matches!(event_rx.try_recv(), Ok(DaemonEvent::Shutdown)));
        assert!(event_rx.try_recv().is_err());
    }
}
