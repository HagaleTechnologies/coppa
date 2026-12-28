//! Channel access for host frames (COP-276): wait for a clear channel, then
//! the KISS p-persistence procedure.
//!
//! The stage holds one modulated host frame. At each poll it tests the
//! channel only at slot boundaries; on a clear channel it draws a random
//! 0-255 value and keys when the draw is at or below the KISS persistence
//! value, otherwise it waits one slot time and tests again. Full duplex skips
//! the busy test and the draw. A frame that has not keyed
//! [`MAX_CHANNEL_WAIT`] after the stage took it is dropped with one warning.
//!
//! Time comes from the caller and draws from an injected source, so tests
//! drive the procedure on a virtual clock.

// Time comes from the caller's `now`; never read the clock here.
#![deny(clippy::disallowed_methods)]

use std::time::{Duration, Instant};

use coppa_host::kiss::KissChannelParams;

/// The longest a host frame waits for the channel before it is dropped.
pub(super) const MAX_CHANNEL_WAIT: Duration = Duration::from_secs(60);

/// The KISS values one channel test reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AccessParams {
    pub(super) persistence: u8,
    /// Slot time in 10 ms units.
    pub(super) slot_time: u8,
    pub(super) full_duplex: bool,
}

impl AccessParams {
    pub(super) fn from_kiss(params: &KissChannelParams) -> Self {
        Self {
            persistence: params.persistence(),
            slot_time: params.slot_time(),
            full_duplex: params.full_duplex(),
        }
    }
}

/// What a poll decided for the waiting frame.
#[derive(Debug, PartialEq)]
pub(super) enum Access {
    /// Nothing to send yet (or nothing waiting).
    Wait,
    /// Key PTT and send this audio now.
    Key(Vec<f32>),
    /// The frame waited [`MAX_CHANNEL_WAIT`] and was dropped.
    Dropped,
}

struct Waiting {
    audio: Vec<f32>,
    /// When the frame is dropped if it has not keyed.
    deadline: Instant,
    /// The next slot boundary at which the channel may be tested.
    next_test: Instant,
}

/// One host frame waiting for channel access.
pub(super) struct ChannelAccess {
    waiting: Option<Waiting>,
    draw: Box<dyn FnMut() -> u8 + Send>,
}

impl ChannelAccess {
    /// `draw` returns a uniformly random 0-255 value per channel test.
    pub(super) fn new(draw: Box<dyn FnMut() -> u8 + Send>) -> Self {
        Self {
            waiting: None,
            draw,
        }
    }

    /// True while the stage can take another frame.
    pub(super) fn has_room(&self) -> bool {
        self.waiting.is_none()
    }

    /// True while a frame waits for the channel.
    pub(super) fn is_waiting(&self) -> bool {
        self.waiting.is_some()
    }

    /// Frames waiting: this stage's share of an AGWPE `y` reply.
    pub(super) fn pending_frames(&self) -> usize {
        usize::from(self.waiting.is_some())
    }

    /// Take a modulated frame. Empty audio is ignored, as `TncTx::submit`
    /// ignores it. Callers check [`has_room`](Self::has_room) first; a frame
    /// offered while another waits replaces nothing and is ignored.
    pub(super) fn accept(&mut self, audio: Vec<f32>, now: Instant) {
        if audio.is_empty() || self.waiting.is_some() {
            return;
        }
        self.waiting = Some(Waiting {
            audio,
            deadline: now + MAX_CHANNEL_WAIT,
            next_test: now,
        });
    }

    /// Run one step of the procedure. `transmitter_idle` is false while this
    /// TNC's own previous frame is still keyed or queued.
    pub(super) fn poll(
        &mut self,
        now: Instant,
        channel_busy: bool,
        transmitter_idle: bool,
        params: AccessParams,
    ) -> Access {
        let Some(waiting) = self.waiting.as_mut() else {
            return Access::Wait;
        };
        if now >= waiting.deadline {
            self.waiting = None;
            tracing::warn!(
                busy = channel_busy,
                "TNC dropped a host frame after waiting 60 s for the channel"
            );
            return Access::Dropped;
        }
        if !transmitter_idle {
            return Access::Wait;
        }
        if !params.full_duplex {
            // The channel is not sampled between slot boundaries. A busy
            // channel leaves `next_test` in the past, so the first clear
            // poll draws.
            if now < waiting.next_test || channel_busy {
                return Access::Wait;
            }
            if (self.draw)() > params.persistence {
                waiting.next_test = now + Duration::from_millis(u64::from(params.slot_time) * 10);
                return Access::Wait;
            }
        }
        match self.waiting.take() {
            Some(waiting) => Access::Key(waiting.audio),
            None => Access::Wait,
        }
    }
}

#[cfg(test)]
// Tests need one real `Instant` as the virtual clock's origin.
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    const TICK: Duration = Duration::from_millis(5);

    /// A draw source returning scripted values and counting the draws taken.
    fn scripted(values: &[u8]) -> (Box<dyn FnMut() -> u8 + Send>, Arc<Mutex<usize>>) {
        let queue = Arc::new(Mutex::new(values.iter().copied().collect::<VecDeque<_>>()));
        let taken = Arc::new(Mutex::new(0));
        let counter = taken.clone();
        let draw = Box::new(move || {
            *counter.lock().unwrap() += 1;
            queue.lock().unwrap().pop_front().expect("unscripted draw")
        });
        (draw, taken)
    }

    fn params(persistence: u8, slot_time: u8) -> AccessParams {
        AccessParams {
            persistence,
            slot_time,
            full_duplex: false,
        }
    }

    #[test]
    fn draw_at_p_keys_and_above_p_waits_one_slot() {
        let t0 = Instant::now();
        let (draw, taken) = scripted(&[64, 63]);
        let mut access = ChannelAccess::new(draw);
        access.accept(vec![0.5; 10], t0);
        assert!(!access.has_room());
        assert_eq!(access.poll(t0, false, true, params(63, 10)), Access::Wait);
        assert_eq!(*taken.lock().unwrap(), 1);
        let slot = t0 + Duration::from_millis(100);
        assert_eq!(
            access.poll(slot - TICK, false, true, params(63, 10)),
            Access::Wait
        );
        assert_eq!(*taken.lock().unwrap(), 1);
        assert_eq!(
            access.poll(slot, false, true, params(63, 10)),
            Access::Key(vec![0.5; 10])
        );
        assert_eq!(*taken.lock().unwrap(), 2);
        assert!(access.has_room());
        assert_eq!(access.pending_frames(), 0);
    }

    #[test]
    fn draws_only_at_slot_boundaries() {
        let t0 = Instant::now();
        let (draw, taken) = scripted(&[200; 4]);
        let mut access = ChannelAccess::new(draw);
        access.accept(vec![1.0], t0);
        let mut now = t0;
        let mut draws_at = Vec::new();
        while now <= t0 + Duration::from_millis(300) {
            let before = *taken.lock().unwrap();
            assert_eq!(access.poll(now, false, true, params(10, 10)), Access::Wait);
            if *taken.lock().unwrap() > before {
                draws_at.push(now - t0);
            }
            now += TICK;
        }
        assert_eq!(
            draws_at,
            [0, 100, 200, 300].map(Duration::from_millis).to_vec()
        );
    }

    #[test]
    fn busy_at_a_slot_boundary_draws_when_clear() {
        let t0 = Instant::now();
        let (draw, taken) = scripted(&[200, 0]);
        let mut access = ChannelAccess::new(draw);
        access.accept(vec![1.0], t0);
        assert_eq!(access.poll(t0, false, true, params(10, 10)), Access::Wait);
        let slot = t0 + Duration::from_millis(100);
        // Busy at and after the slot boundary: no draw.
        for i in 0..5 {
            assert_eq!(
                access.poll(slot + TICK * i, true, true, params(10, 10)),
                Access::Wait
            );
        }
        assert_eq!(*taken.lock().unwrap(), 1);
        // First clear poll draws, off the slot grid.
        assert_eq!(
            access.poll(slot + TICK * 5, false, true, params(10, 10)),
            Access::Key(vec![1.0])
        );
        assert_eq!(*taken.lock().unwrap(), 2);
    }

    #[test]
    fn slot_time_zero_draws_every_poll() {
        let t0 = Instant::now();
        let (draw, taken) = scripted(&[255, 255, 255, 0]);
        let mut access = ChannelAccess::new(draw);
        access.accept(vec![1.0], t0);
        for i in 0..3 {
            assert_eq!(
                access.poll(t0 + TICK * i, false, true, params(0, 0)),
                Access::Wait
            );
            assert_eq!(*taken.lock().unwrap(), i as usize + 1);
        }
        assert_eq!(
            access.poll(t0 + TICK * 3, false, true, params(0, 0)),
            Access::Key(vec![1.0])
        );
    }

    #[test]
    fn waits_for_the_own_transmitter() {
        let t0 = Instant::now();
        let (draw, taken) = scripted(&[0]);
        let mut access = ChannelAccess::new(draw);
        access.accept(vec![1.0], t0);
        let full = AccessParams {
            full_duplex: true,
            ..params(255, 10)
        };
        for p in [params(255, 10), full] {
            assert_eq!(access.poll(t0, false, false, p), Access::Wait);
        }
        assert_eq!(*taken.lock().unwrap(), 0);
        assert_eq!(
            access.poll(t0 + TICK, false, true, params(255, 10)),
            Access::Key(vec![1.0])
        );
        assert_eq!(*taken.lock().unwrap(), 1);
    }

    #[test]
    fn deadline_drops_once() {
        let t0 = Instant::now();
        let (draw, taken) = scripted(&[]);
        let mut access = ChannelAccess::new(draw);
        access.accept(vec![1.0], t0);
        assert!(access.is_waiting());
        assert_eq!(
            access.poll(t0 + MAX_CHANNEL_WAIT - TICK, true, true, params(255, 10)),
            Access::Wait
        );
        assert_eq!(
            access.poll(t0 + MAX_CHANNEL_WAIT, true, true, params(255, 10)),
            Access::Dropped
        );
        assert_eq!(
            access.poll(t0 + MAX_CHANNEL_WAIT + TICK, true, true, params(255, 10)),
            Access::Wait
        );
        assert!(access.has_room());
        assert_eq!(*taken.lock().unwrap(), 0);
        // Empty audio is ignored, like `TncTx::submit`.
        access.accept(Vec::new(), t0);
        assert!(access.has_room());
    }
}
