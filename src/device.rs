//! What sending and playing need around a sound device, for every system: sample formats, gaps, and status values.

use crate::packet::FLAG_NO_INPUT;
use crate::sender::Sender;
use crate::{CHANNELS, SAMPLE_RATE};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Without sound from the device for this long, silence is sent instead.
const PATIENCE: Duration = Duration::from_millis(40);
/// Longest gap that is filled in one piece. After more than that the receiver starts anew anyway.
const LONGEST_FILL: Duration = Duration::from_secs(1);

/// What the sending thread shows to the others.
#[derive(Default)]
pub struct SourceStatus {
    /// Ends the thread.
    pub stop: AtomicBool,
    /// The sound device works.
    pub open: AtomicBool,
    /// Bits of a positive `f32`. These sort like the numbers themselves.
    peak: AtomicU32,
    late_us: AtomicU64,
    /// Times that the device lost sound.
    pub gaps: AtomicU64,
}

impl SourceStatus {
    pub fn add_peak(&self, peak: f32) {
        self.peak.fetch_max(peak.abs().to_bits(), Ordering::Relaxed);
    }

    /// Highest level since the last call.
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Ordering::Relaxed))
    }

    pub fn add_late(&self, late: Duration) {
        self.late_us.fetch_max(late.as_micros() as u64, Ordering::Relaxed);
    }

    /// Longest delay of the sending thread since the last call.
    pub fn take_late(&self) -> Duration {
        Duration::from_micros(self.late_us.swap(0, Ordering::Relaxed))
    }
}

/// Passes captured sound on, and silence when the device gives none, so that the position in the sound stays right.
pub struct Source<S> {
    sender: Sender,
    send: S,
    /// Until this moment, sound or silence was sent.
    covered: Instant,
    silence: Vec<f32>,
    /// Silence is being sent.
    filling: bool,
}

impl<S: FnMut(&[u8])> Source<S> {
    pub fn new(sender: Sender, send: S, now: Instant) -> Self {
        let silence = vec![0.0; SAMPLE_RATE as usize / 100 * CHANNELS];
        Self { sender, send, covered: now, silence, filling: false }
    }

    /// Sound from the device, interleaved stereo.
    pub fn sound(&mut self, sound: &[f32], now: Instant) {
        self.filling = false;
        self.covered = now;
        self.sender.push(sound, 0, &mut self.send);
    }

    /// The device lost this many samples per channel.
    pub fn gap(&mut self, samples: u64) {
        self.push_silence(samples.min(u64::from(SAMPLE_RATE)) as usize, 0);
    }

    /// Call often while no sound comes. `working` tells whether the device is there.
    pub fn idle(&mut self, now: Instant, working: bool) {
        let missing = now.saturating_duration_since(self.covered);
        if !self.filling && missing < PATIENCE {
            return;
        }
        let missing = missing.min(LONGEST_FILL);
        let samples = (missing.as_secs_f64() * f64::from(SAMPLE_RATE)) as usize;
        self.filling = true;
        self.covered = now;
        self.push_silence(samples, if working { 0 } else { FLAG_NO_INPUT });
    }

    fn push_silence(&mut self, mut samples: usize, flags: u8) {
        while samples > 0 {
            let part = samples.min(self.silence.len() / CHANNELS);
            self.sender.push(&self.silence[..part * CHANNELS], flags, &mut self.send);
            samples -= part;
        }
    }
}

/// Reads 32-bit float samples of any number of channels as stereo. Channels after the second are left out.
/// `out` is cleared first. Returns the highest level.
pub fn to_stereo(bytes: &[u8], channels: usize, out: &mut Vec<f32>) -> f32 {
    out.clear();
    let mut peak = 0.0f32;
    for frame in bytes.chunks_exact(channels.max(1) * 4) {
        let read = |channel: usize| {
            let at = channel.min(channels.max(1) - 1) * 4;
            f32::from_le_bytes([frame[at], frame[at + 1], frame[at + 2], frame[at + 3]])
        };
        let sample = [read(0), read(1)];
        peak = peak.max(sample[0].abs()).max(sample[1].abs());
        out.extend_from_slice(&sample);
    }
    peak
}

/// Writes stereo as 32-bit float samples of any number of channels. Channels after the second stay silent; a single one
/// gets the average.
pub fn from_stereo(sound: &[f32], channels: usize, out: &mut [u8]) {
    let channels = channels.max(1);
    for (sample, frame) in sound.as_chunks::<CHANNELS>().0.iter().zip(out.chunks_exact_mut(channels * 4)) {
        for (channel, bytes) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let value = match channel {
                0 if channels == 1 => (sample[0] + sample[1]) / 2.0,
                0 | 1 => sample[channel],
                _ => 0.0,
            };
            *bytes = value.to_le_bytes();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::Packet;
    use crate::sender::Settings;

    #[test]
    fn converts_channels() {
        let sound = [0.5, -0.25, 1.0, 0.0];
        for channels in [2, 6, 8] {
            let mut bytes = vec![0xff; 2 * channels * 4];
            from_stereo(&sound, channels, &mut bytes);
            let mut back = Vec::new();
            assert_eq!(to_stereo(&bytes, channels, &mut back), 1.0);
            assert_eq!(back, sound);
            assert!(bytes[8..channels * 4].iter().all(|byte| *byte == 0));
        }
        let mut bytes = [0; 8];
        from_stereo(&sound, 1, &mut bytes);
        let mut back = Vec::new();
        to_stereo(&bytes, 1, &mut back);
        assert_eq!(back, [0.125, 0.125, 0.5, 0.5]);
    }

    #[test]
    fn fills_the_time_without_sound() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let packets = std::cell::RefCell::new(Vec::new());
        let sender = Sender::new(Settings::default(), 1).unwrap();
        let send = |packet: &[u8]| packets.borrow_mut().push(Packet::parse(packet).unwrap().flags);
        let mut source = Source::new(sender, send, start);
        let count = || packets.borrow().len();
        let block = [0.1; 960];
        source.sound(&block, at(10));
        source.idle(at(20), true);
        assert_eq!(count(), 4, "a normal pause between blocks is not filled");
        source.idle(at(50), true);
        assert_eq!(count(), 4 + 16, "40 ms of silence");
        source.idle(at(60), false);
        assert_eq!(count(), 4 + 20, "then at once");
        source.sound(&block, at(70));
        assert_eq!(count(), 4 + 24);
        source.idle(at(80), true);
        assert_eq!(count(), 4 + 24);
        source.gap(480);
        assert_eq!(count(), 4 + 28);
        assert_eq!(packets.borrow().iter().filter(|flags| **flags == FLAG_NO_INPUT).count(), 4);
        source.idle(at(3_600_000), true);
        assert_eq!(count(), 4 + 28 + 400, "never more than a second");
    }

    #[test]
    fn keeps_the_highest_values() {
        let status = SourceStatus::default();
        [0.1, -0.7, 0.3].iter().for_each(|peak| status.add_peak(*peak));
        assert_eq!((status.take_peak(), status.take_peak()), (0.7, 0.0));
        [3, 9, 1].iter().for_each(|ms| status.add_late(Duration::from_millis(*ms)));
        assert_eq!((status.take_late(), status.take_late()), (Duration::from_millis(9), Duration::ZERO));
    }
}
