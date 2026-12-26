//! Plays sound very slightly faster or slower, to follow the clock of the sending PC.

use crate::CHANNELS;

/// Samples used for each output sample. The delay is half of this: a third of a millisecond.
pub const TAPS: usize = 32;
const PHASES: usize = 256;
/// Kaiser window shape: a balance between flat treble and low distortion.
const BETA: f64 = 7.0;

/// Resampler for speeds very close to 1. Allocates only when created.
pub struct Resampler {
    /// `PHASES + 1` rows of `TAPS` values.
    table: Vec<[f32; TAPS]>,
    /// The last `TAPS` inputs, written twice so that they are always available in one piece.
    history: [[f32; CHANNELS]; TAPS * 2],
    position: usize,
    phase: f64,
}

impl Resampler {
    pub fn new() -> Self {
        let table = (0..=PHASES)
            .map(|row| {
                let centre = (TAPS / 2 - 1) as f64 + row as f64 / PHASES as f64;
                let values: [f64; TAPS] = std::array::from_fn(|tap| windowed_sinc(tap as f64 - centre));
                let sum: f64 = values.iter().sum();
                values.map(|value| (value / sum) as f32)
            })
            .collect();
        Self { table, history: [[0.0; CHANNELS]; TAPS * 2], position: 0, phase: 1.0 }
    }

    /// True while [`Self::push`] must be called before the next [`Self::output`].
    pub fn needs_input(&self) -> bool {
        self.phase >= 1.0
    }

    /// Adds one input sample.
    pub fn push(&mut self, sample: [f32; CHANNELS]) {
        self.history[self.position] = sample;
        self.history[self.position + TAPS] = sample;
        self.position = (self.position + 1) % TAPS;
        self.phase -= 1.0;
    }

    /// Returns one output sample and moves on by `speed` input samples.
    pub fn output(&mut self, speed: f64) -> [f32; CHANNELS] {
        let place = self.phase.clamp(0.0, 1.0) * PHASES as f64;
        let row = (place as usize).min(PHASES - 1);
        let blend = (place - row as f64) as f32;
        let mut sum = [0.0; CHANNELS];
        let inputs = &self.history[self.position..self.position + TAPS];
        for ((input, a), b) in inputs.iter().zip(&self.table[row]).zip(&self.table[row + 1]) {
            let weight = a + (b - a) * blend;
            for (sum, input) in sum.iter_mut().zip(input) {
                *sum += input * weight;
            }
        }
        self.phase += speed;
        sum
    }
}

impl Default for Resampler {
    fn default() -> Self {
        Self::new()
    }
}

fn windowed_sinc(x: f64) -> f64 {
    let half = (TAPS / 2) as f64;
    if x.abs() >= half {
        return 0.0;
    }
    let sinc = if x == 0.0 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
    sinc * bessel_i0(BETA * (1.0 - (x / half).powi(2)).sqrt()) / bessel_i0(BETA)
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..40 {
        term *= (x / (2.0 * f64::from(k))).powi(2);
        sum += term;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Resamples a tone and returns its level change and the largest error, both in decibels.
    fn measure(frequency: f64, speed: f64) -> (f64, f64) {
        let mut resampler = Resampler::new();
        let step = std::f64::consts::TAU * frequency / 48_000.0;
        let mut read = 0;
        let mut samples = Vec::new();
        for n in 0..96_000 {
            while resampler.needs_input() {
                let value = (step * f64::from(read)).sin() as f32;
                resampler.push([value, -value]);
                read += 1;
            }
            let [left, right] = resampler.output(speed);
            assert_eq!(left, -right);
            // The first input is read at time 0 and leaves the filter half its length later.
            let time = f64::from(n) * speed - (TAPS / 2) as f64;
            if n > 100 {
                samples.push((f64::from(left), (step * time).sin()));
            }
        }
        let gain = samples.iter().map(|(a, b)| a * b).sum::<f64>() / samples.iter().map(|(_, b)| b * b).sum::<f64>();
        let error = samples.iter().map(|(a, b)| (a - gain * b).abs()).fold(0.0, f64::max);
        (20.0 * gain.log10(), 20.0 * error.log10())
    }

    #[test]
    fn keeps_level_and_adds_little_distortion() {
        for speed in [0.999, 1.0, 1.0003, 1.001] {
            for (frequency, most_error) in [(100.0, -75.0), (1_000.0, -75.0), (10_000.0, -65.0), (16_000.0, -60.0)] {
                let (gain, error) = measure(frequency, speed);
                assert!(gain.abs() < 0.05, "{frequency} Hz at {speed}: level {gain:.3} dB");
                assert!(error < most_error, "{frequency} Hz at {speed}: error {error:.1} dB");
            }
        }
    }
}
