//! Bounded TCI audio queues and playout accounting.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub(super) struct TxQueue {
    samples: VecDeque<f32>,
    capacity: usize,
    pub consumed: u64,
    dropped: u64,
    last_real_send: Option<Instant>,
    remaining_until: Option<Instant>,
}

impl TxQueue {
    pub fn new(rate: u32, seconds: u32) -> Self {
        let capacity = (rate as usize).saturating_mul(seconds as usize);
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity,
            consumed: 0,
            dropped: 0,
            last_real_send: None,
            remaining_until: None,
        }
    }
    /// Return the accepted prefix. A healthy full queue applies backpressure
    /// through the caller's retained output chunk instead of losing audio.
    /// A full queue is starved, and accepts and drops the write, when coppad
    /// holds no accepted key (`keyed` false: never keyed, released, or refused
    /// under `TX_ENABLE:0,false`) or when it has sent no real sample for 1 s.
    pub fn write(&mut self, samples: &[f32], connected: bool, keyed: bool) -> usize {
        let starved = self.samples.len() == self.capacity
            && (!keyed
                || self
                    .last_real_send
                    .is_some_and(|t| t.elapsed() > Duration::from_secs(1)));
        if !connected || starved {
            self.dropped += samples.len() as u64;
            return samples.len();
        }
        let accepted = samples
            .len()
            .min(self.capacity.saturating_sub(self.samples.len()));
        self.samples.extend(samples[..accepted].iter().copied());
        accepted
    }

    /// A new keyed interval must not inherit the prior interval's idle time.
    pub fn on_key(&mut self) {
        self.last_real_send = Some(Instant::now());
        self.remaining_until = None;
    }
    pub fn pop_into(&mut self, out: &mut [f32], transmitting: bool, rate: u32) {
        out.fill(0.0);
        if transmitting {
            let mut real = 0;
            for sample in out.iter_mut() {
                if let Some(next) = self.samples.pop_front() {
                    *sample = next;
                    real += 1;
                } else {
                    break;
                }
            }
            if real > 0 {
                self.consumed += real as u64;
                let now = Instant::now();
                self.last_real_send = Some(now);
                self.remaining_until = Some(
                    now + Duration::from_secs_f64(out.len() as f64 / rate as f64)
                        + Duration::from_millis(50),
                );
            }
        }
    }
    pub fn remaining(&self) -> Duration {
        self.remaining_until.map_or(Duration::ZERO, |t| {
            t.saturating_duration_since(Instant::now())
        })
    }
    pub fn discard(&mut self) -> u64 {
        let n = self.samples.len() as u64 + self.dropped;
        self.samples.clear();
        self.dropped = 0;
        self.remaining_until = None;
        self.last_real_send = None;
        n
    }
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.samples.len()
    }
}

pub(super) struct RxQueue {
    samples: VecDeque<f32>,
    capacity: usize,
}
impl RxQueue {
    pub fn new(rate: u32, seconds: u32) -> Self {
        let capacity = (rate as usize).saturating_mul(seconds as usize);
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity,
        }
    }
    pub fn push_iter(&mut self, samples: impl Iterator<Item = f32>) -> usize {
        let mut dropped = 0;
        for sample in samples {
            if self.samples.len() < self.capacity {
                self.samples.push_back(sample);
            } else {
                dropped += 1;
            }
        }
        dropped
    }
    pub fn read(&mut self, out: &mut [f32]) -> usize {
        let n = out.len().min(self.samples.len());
        for item in out.iter_mut().take(n) {
            *item = self.samples.pop_front().expect("length checked");
        }
        n
    }
}
