//! Finds the playing speed that keeps the buffer from slowly running empty or full.
//!
//! Two sound cards never run at exactly the same speed. The controller sees, once per second, how early the latest
//! packet of that second arrived (the *slack*) and moves the speed so that this stays at a small fixed target.

use crate::SAMPLE_RATE;

/// Largest speed change: 0.1 %, less than 2 cents, not audible as pitch.
pub const MAX_CORRECTION: f64 = 0.001;
/// Response in radians per second. Slow, so that network jitter does not become wobble.
const RESPONSE: f64 = 0.05;
/// Used when there is less time to spare than wanted: before the clock difference is learned, the slack settles too low by
/// the clock difference divided by the response, and that must not use up the margin.
const URGENT_RESPONSE: f64 = 0.2;

/// Slow proportional-integral controller.
#[derive(Clone, Debug, Default)]
pub struct DriftControl {
    clock_difference: f64,
    correction: f64,
}

impl DriftControl {
    /// `slack` and `target` in samples, `seconds` since the last call.
    pub fn update(&mut self, slack: f64, target: f64, seconds: f64) {
        let error = (slack - target) / f64::from(SAMPLE_RATE);
        let response = if error < 0.0 { URGENT_RESPONSE } else { RESPONSE };
        let wanted = self.clock_difference + response * error;
        self.correction = wanted.clamp(-MAX_CORRECTION, MAX_CORRECTION);
        // While limited, do not learn: the error then says nothing about the clocks.
        if self.correction == wanted {
            let learned = self.clock_difference + response * response / 4.0 * error * seconds;
            self.clock_difference = learned.clamp(-MAX_CORRECTION, MAX_CORRECTION);
        }
    }

    /// Input samples to use for each output sample.
    pub fn speed(&self) -> f64 {
        1.0 + self.correction
    }

    /// How much faster the sender runs than the receiver, in millionths.
    pub fn clock_difference_ppm(&self) -> f64 {
        self.clock_difference * 1e6
    }
}
