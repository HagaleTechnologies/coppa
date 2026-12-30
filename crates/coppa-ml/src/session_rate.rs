//! COP-305: speed-level control for one connected session.
//!
//! [`SessionRateControl`] wraps [`RateLoop`] for a stop-and-wait session. It
//! engages on the first validated ACK that carries the receiver's
//! recommendation and changes nothing before that, so a peer that never sends
//! one (the library `Link`, coppad before 0.22.0) keeps the configured level,
//! timeouts included (Decision D3). Once engaged, a lower recommendation drops
//! the level at once, a higher one raises it one step per `raise_dwell`
//! recommendations, and an unanswered window drops it one step.
//!
//! The caller applies [`SessionRateControl::level`] between segments. A
//! retransmission keeps its segment's codeword count, so it may step down only
//! to a level at or above the controller's level, below the first-send level,
//! whose budget still holds the frame ([`SessionRateControl::retry_level`],
//! Decision D6). A pinned level, the low-rate floor and fade hold all take
//! precedence over this controller; the caller stops feeding it timeouts while
//! the floor or fade hold owns the level (Decision D7).

use crate::rate_loop::{RateLoop, RateLoopError};

/// Per-session speed-level controller (COP-305).
#[derive(Debug)]
pub struct SessionRateControl {
    levels: Vec<u8>,
    raise_dwell: u8,
    inner: RateLoop,
    engaged: bool,
}

impl SessionRateControl {
    /// A controller over `levels` (strictly ascending, non-empty) starting at
    /// `initial_level`, clamped into the ladder.
    ///
    /// # Errors
    /// Returns the [`RateLoop`] error for an empty or non-ascending ladder.
    pub fn new(levels: Vec<u8>, raise_dwell: u8, initial_level: u8) -> Result<Self, RateLoopError> {
        let inner = RateLoop::new(levels.clone(), raise_dwell, initial_level)?;
        Ok(Self {
            levels,
            raise_dwell,
            inner,
            engaged: false,
        })
    }

    /// Whether a recommendation has arrived, so [`Self::level`] is in force.
    pub fn is_engaged(&self) -> bool {
        self.engaged
    }

    /// One validated ACK that newly acknowledges the in-flight segment.
    /// `None` (a bare ACK) changes nothing; `Some(level)` engages the
    /// controller and feeds the recommendation to the rate loop. Out-of-range
    /// values clamp into the ladder.
    pub fn on_ack(&mut self, suggestion: Option<u8>) {
        if let Some(level) = suggestion {
            self.engaged = true;
            self.inner.on_ack(level, true);
        }
    }

    /// One unanswered window. Drops one step once engaged; does nothing
    /// before the first recommendation.
    pub fn on_timeout(&mut self) {
        if self.engaged {
            self.inner.on_timeout();
        }
    }

    /// The level new segments should use, once engaged.
    pub fn level(&self) -> Option<u8> {
        self.engaged.then(|| self.inner.current_level())
    }

    /// The level a retransmission of a segment first sent at `sent_level`
    /// should use: the most robust level at or above the controller's level
    /// and below `sent_level` for which `fits` holds, else `sent_level`. It
    /// never climbs above `sent_level`.
    pub fn retry_level(&self, sent_level: u8, fits: impl Fn(u8) -> bool) -> u8 {
        let Some(floor) = self.level() else {
            return sent_level;
        };
        self.levels
            .iter()
            .copied()
            .filter(|&l| l >= floor && l < sent_level)
            .find(|&l| fits(l))
            .unwrap_or(sent_level)
    }

    /// The same controller over a new ladder, starting from the current
    /// level clamped into it, keeping engagement.
    ///
    /// # Errors
    /// Returns the [`RateLoop`] error for an empty or non-ascending ladder.
    pub fn rebuilt_over(&self, levels: Vec<u8>) -> Result<Self, RateLoopError> {
        let mut rebuilt = Self::new(levels, self.raise_dwell, self.inner.current_level())?;
        rebuilt.engaged = self.engaged;
        Ok(rebuilt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ladder() -> Vec<u8> {
        (1..=8).collect()
    }

    #[test]
    fn cop305_not_engaged_until_a_suggestion() {
        let mut c = SessionRateControl::new(ladder(), 1, 2).unwrap();
        for _ in 0..5 {
            c.on_ack(None);
            c.on_timeout();
        }
        assert!(!c.is_engaged());
        assert_eq!(c.level(), None);
        assert_eq!(c.retry_level(6, |_| true), 6);
    }

    #[test]
    fn cop305_first_suggestion_engages_and_steps() {
        let mut c = SessionRateControl::new(ladder(), 1, 2).unwrap();
        c.on_ack(Some(8));
        assert!(c.is_engaged());
        assert_eq!(c.level(), Some(3));
    }

    #[test]
    fn cop305_lower_suggestion_drops_at_once() {
        let mut c = SessionRateControl::new(ladder(), 1, 6).unwrap();
        c.on_ack(Some(6));
        assert_eq!(c.level(), Some(6));
        c.on_ack(Some(2));
        assert_eq!(c.level(), Some(2));
    }

    #[test]
    fn cop305_timeout_drops_one_step_once_engaged() {
        let mut c = SessionRateControl::new(ladder(), 1, 5).unwrap();
        c.on_ack(Some(5));
        c.on_timeout();
        assert_eq!(c.level(), Some(4));
        c.on_timeout();
        assert_eq!(c.level(), Some(3));
    }

    #[test]
    fn cop305_retry_level_never_climbs_and_must_fit() {
        let mut c = SessionRateControl::new(ladder(), 1, 4).unwrap();
        c.on_ack(Some(4));
        assert_eq!(c.retry_level(6, |l| l >= 5), 5);
        assert_eq!(c.retry_level(6, |_| false), 6);
        let mut high = SessionRateControl::new(ladder(), 1, 7).unwrap();
        high.on_ack(Some(7));
        assert_eq!(high.retry_level(6, |_| true), 6);
    }

    #[test]
    fn cop305_out_of_range_suggestions_clamp() {
        let mut c = SessionRateControl::new(ladder(), 1, 4).unwrap();
        c.on_ack(Some(0));
        assert_eq!(c.level(), Some(1));
        for _ in 0..20 {
            c.on_ack(Some(255));
            assert!(c.level().unwrap() <= 8);
        }
        assert_eq!(c.level(), Some(8));
    }

    #[test]
    fn cop305_rebuilt_over_keeps_engagement_and_clamps() {
        let mut c = SessionRateControl::new((1..=9).collect(), 1, 9).unwrap();
        c.on_ack(Some(9));
        let rebuilt = c.rebuilt_over(ladder()).unwrap();
        assert!(rebuilt.is_engaged());
        assert_eq!(rebuilt.level(), Some(8));
        assert!(SessionRateControl::new(vec![], 1, 1).is_err());
    }
}
