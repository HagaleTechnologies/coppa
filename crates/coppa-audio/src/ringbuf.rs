//! SPSC ring buffer for audio sample transfer. Reads and writes are
//! lock-free; a write takes a mutex only to wake a parked reader whose
//! wanted sample count it has just reached (COP-292).

use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

struct Wake {
    /// Samples the parked synchronous reader waits for; 0 when none is
    /// parked. Written only under `mutex`.
    wanted: AtomicUsize,
    /// Set by the producer's drop before it wakes the reader, so a reader
    /// cannot park in the moment before the inner producer is gone.
    producer_gone: AtomicBool,
    mutex: Mutex<()>,
    condvar: Condvar,
    async_notify: Arc<Notify>,
}

impl Wake {
    fn wake_reader(&self) {
        let _guard = self
            .mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.condvar.notify_one();
    }

    /// After a write that left `occupied` samples in the ring: wake the
    /// parked reader once it holds what that reader waits for, and the
    /// asynchronous owner on every write.
    fn after_write(&self, occupied: usize) {
        // Pairs with the fence in `wait_for_samples`: either this load sees
        // the reader's `wanted`, or the reader's check sees this write.
        fence(Ordering::SeqCst);
        let wanted = self.wanted.load(Ordering::Relaxed);
        if wanted != 0 && occupied >= wanted {
            self.wake_reader();
        }
        self.async_notify.notify_one();
    }
}

/// Producer side of an audio ring buffer.
pub struct AudioRingProducer {
    inner: Producer<f32>,
    overflow_count: Arc<AtomicU64>,
    wake: Arc<Wake>,
}

/// Consumer side of an audio ring buffer.
pub struct AudioRingConsumer {
    inner: Consumer<f32>,
    /// Shared with the producer, so the consuming side (e.g. the daemon's
    /// `audio_in`, which only ever holds the consumer half) can also observe
    /// overflow on the producer side that's writing into this ring — added for
    /// Task 7's streaming migration, which checks this each poll and logs a
    /// warning when it grows (silent RX sample loss was a Phase-0-era finding).
    overflow_count: Arc<AtomicU64>,
    wake: Arc<Wake>,
}

/// Create a split audio ring buffer with the given capacity in samples.
pub fn audio_ring(capacity: usize) -> (AudioRingProducer, AudioRingConsumer) {
    let (producer, consumer) = RingBuffer::new(capacity);
    let overflow_count = Arc::new(AtomicU64::new(0));
    let wake = Arc::new(Wake {
        wanted: AtomicUsize::new(0),
        producer_gone: AtomicBool::new(false),
        mutex: Mutex::new(()),
        condvar: Condvar::new(),
        async_notify: Arc::new(Notify::new()),
    });
    (
        AudioRingProducer {
            inner: producer,
            overflow_count: overflow_count.clone(),
            wake: wake.clone(),
        },
        AudioRingConsumer {
            inner: consumer,
            overflow_count,
            wake,
        },
    )
}

impl AudioRingProducer {
    /// Write samples into the ring buffer, returning how many were written.
    /// Non-blocking: drops samples if buffer is full.
    pub fn write(&mut self, samples: &[f32]) -> usize {
        let available = self.inner.slots();
        let to_write = samples.len().min(available);
        let dropped = samples.len() - to_write;
        if dropped > 0 {
            self.overflow_count
                .fetch_add(dropped as u64, Ordering::Relaxed);
        }
        for &sample in &samples[..to_write] {
            let _ = self.inner.push(sample);
        }
        if to_write > 0 {
            let occupied = self.inner.buffer().capacity() - self.inner.slots();
            self.wake.after_write(occupied);
        }
        to_write
    }

    /// Returns the total number of samples dropped due to buffer overflow.
    pub fn overflow_count(&self) -> u64 {
        self.overflow_count.load(Ordering::Relaxed)
    }

    /// Number of slots available for writing.
    pub fn available(&self) -> usize {
        self.inner.slots()
    }

    /// Returns true if the consumer has been dropped.
    pub fn is_abandoned(&self) -> bool {
        self.inner.is_abandoned()
    }
}

impl Drop for AudioRingProducer {
    fn drop(&mut self) {
        self.wake.producer_gone.store(true, Ordering::Release);
        self.wake.wake_reader();
        self.wake.async_notify.notify_one();
    }
}

impl AudioRingConsumer {
    /// Sleep until samples arrive, the producer leaves, or the timeout expires.
    pub fn wait_for_data(&self, timeout: Duration) {
        self.wait_for_samples(1, timeout);
    }

    /// Sleep until the ring holds at least `min` samples (clamped to
    /// 1..=capacity), the producer leaves, or the timeout (capped at one
    /// hour) expires. Writes
    /// below `min` do not wake this reader, so a producer that writes one
    /// period in several pieces wakes it once (COP-292). It returns with
    /// fewer than `min` samples only on timeout.
    pub fn wait_for_samples(&self, min: usize, timeout: Duration) {
        let min = min.clamp(1, self.capacity().max(1));
        if self.available() >= min || self.is_abandoned() {
            return;
        }
        let mut guard = self
            .wake
            .mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.wake.wanted.store(min, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        let deadline = Instant::now() + timeout.min(Duration::from_secs(3600));
        while self.available() < min && !self.is_abandoned() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if left.is_zero() {
                break;
            }
            guard = match self.wake.condvar.wait_timeout(guard, left) {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        self.wake.wanted.store(0, Ordering::Relaxed);
        drop(guard);
    }

    /// The ring's capacity in samples.
    pub fn capacity(&self) -> usize {
        self.inner.buffer().capacity()
    }

    /// Notification for an asynchronous owner of this ring. Every write
    /// calls `notify_one`, and when no task is waiting tokio keeps one
    /// permit, so a later `notified()` can complete for samples the owner
    /// has already read. An owner that reads between waits should drop that
    /// permit before it checks `available()`, not after (COP-344).
    pub fn notifier(&self) -> Arc<Notify> {
        self.wake.async_notify.clone()
    }

    /// Read samples from the ring buffer into the provided slice.
    /// Returns the number of samples actually read (may be less than buf.len()).
    pub fn read(&mut self, buf: &mut [f32]) -> usize {
        let available = self.inner.slots();
        let to_read = buf.len().min(available);
        for sample in &mut buf[..to_read] {
            *sample = self.inner.pop().unwrap_or_default();
        }
        to_read
    }

    /// Number of samples available for reading.
    pub fn available(&self) -> usize {
        self.inner.slots()
    }

    /// Discard all buffered samples; returns how many were dropped.
    pub fn drain(&mut self) -> usize {
        let mut dropped = 0;
        while self.inner.pop().is_ok() {
            dropped += 1;
        }
        dropped
    }

    /// Returns true if the producer has been dropped.
    pub fn is_abandoned(&self) -> bool {
        self.inner.is_abandoned() || self.wake.producer_gone.load(Ordering::Acquire)
    }

    /// Returns the total number of samples dropped on the producer side of this
    /// ring due to buffer overflow (see `AudioRingProducer::overflow_count`).
    pub fn overflow_count(&self) -> u64 {
        self.overflow_count.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_halves_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<AudioRingProducer>();
        assert_send::<AudioRingConsumer>();
    }

    #[test]
    fn test_ring_write_read() {
        let (mut tx, mut rx) = audio_ring(1024);
        let data = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        let written = tx.write(&data);
        assert_eq!(written, 5);

        let mut buf = vec![0.0f32; 5];
        let read = rx.read(&mut buf);
        assert_eq!(read, 5);
        assert_eq!(buf, data);
    }

    #[test]
    fn sleeping_consumer_wakes_on_write() {
        let (mut producer, consumer) = audio_ring(8);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            ready_tx.send(()).unwrap();
            consumer.wait_for_data(Duration::from_secs(2));
            done_tx.send(consumer.available()).unwrap();
        });
        ready_rx.recv().unwrap();
        producer.write(&[0.5]);
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 1);
        worker.join().unwrap();
    }

    #[test]
    fn sleeping_consumer_ignores_writes_below_its_wanted_count() {
        let (mut producer, consumer) = audio_ring(64);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            consumer.wait_for_samples(8, Duration::from_secs(5));
            done_tx.send(consumer.available()).unwrap();
        });
        producer.write(&[0.5; 3]);
        assert!(done_rx.recv_timeout(Duration::from_millis(200)).is_err());
        producer.write(&[0.5; 5]);
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(2)).unwrap(), 8);
        worker.join().unwrap();
    }

    #[test]
    fn wait_for_samples_times_out_with_a_partial_ring() {
        let (mut producer, consumer) = audio_ring(64);
        producer.write(&[0.5; 3]);
        let start = Instant::now();
        consumer.wait_for_samples(8, Duration::from_millis(30));
        assert!(start.elapsed() >= Duration::from_millis(30));
        assert_eq!(consumer.available(), 3);
    }

    #[test]
    fn sleeping_consumer_wakes_when_producer_goes_away() {
        let (producer, consumer) = audio_ring(8);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            consumer.wait_for_data(Duration::from_secs(2));
            done_tx.send(consumer.is_abandoned()).unwrap();
        });
        drop(producer);
        assert!(done_rx.recv_timeout(Duration::from_secs(1)).unwrap());
        worker.join().unwrap();
    }

    #[test]
    fn test_ring_partial_read() {
        let (mut tx, mut rx) = audio_ring(1024);
        tx.write(&[1.0, 2.0, 3.0]);

        let mut buf = vec![0.0f32; 10];
        let read = rx.read(&mut buf);
        assert_eq!(read, 3);
        assert_eq!(&buf[..3], &[1.0, 2.0, 3.0]);
    }

    #[test]
    fn test_ring_overflow() {
        let (mut tx, _rx) = audio_ring(4);
        let data = vec![1.0; 10];
        let written = tx.write(&data);
        assert!(written <= 4);
        // G1: overflow counter should track dropped samples
        let dropped = 10 - written;
        assert_eq!(tx.overflow_count(), dropped as u64);
    }

    #[test]
    fn test_ring_overflow_counter_accumulates() {
        let (mut tx, _rx) = audio_ring(4);
        tx.write(&[1.0; 10]);
        let first = tx.overflow_count();
        assert!(first > 0);
        tx.write(&[1.0; 10]);
        assert!(
            tx.overflow_count() > first,
            "overflow counter should accumulate"
        );
    }

    #[test]
    fn test_ring_no_overflow() {
        let (mut tx, _rx) = audio_ring(1024);
        tx.write(&[1.0, 2.0, 3.0]);
        assert_eq!(tx.overflow_count(), 0, "no overflow should mean count is 0");
    }

    #[test]
    fn test_ring_drain() {
        let (mut tx, mut rx) = audio_ring(1024);
        tx.write(&[1.0, 2.0, 3.0]);
        assert_eq!(rx.drain(), 3);
        assert_eq!(rx.available(), 0);
    }

    #[test]
    fn test_ring_abandoned() {
        let (tx, rx) = audio_ring(1024);
        drop(rx);
        assert!(tx.is_abandoned());
    }
}
