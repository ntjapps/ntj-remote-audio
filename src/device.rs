//! What sending and playing need around a sound device, for every system: sample formats, gaps, and status values.

use crate::packet::FLAG_NO_INPUT;
use crate::sender::Sender;
use crate::{CHANNELS, SAMPLE_RATE};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Without sound from the device for this long, silence is sent instead.
const PATIENCE: Duration = Duration::from_millis(40);
/// Sound kept in the output beyond one block (3 ms), for wake-ups that come late.
const RESERVE: u32 = SAMPLE_RATE * 3 / 1000;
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
    /// Silence sent since the last sound, in samples per channel.
    filled: u64,
}

impl<S: FnMut(&[u8])> Source<S> {
    pub fn new(sender: Sender, send: S, now: Instant) -> Self {
        let silence = vec![0.0; SAMPLE_RATE as usize / 100 * CHANNELS];
        Self { sender, send, covered: now, silence, filled: 0 }
    }

    /// Sound from the device, interleaved stereo.
    pub fn sound(&mut self, sound: &[f32], now: Instant) {
        self.filled = 0;
        self.covered = now;
        self.sender.push(sound, 0, &mut self.send);
    }

    /// The device lost this many samples per channel. Call it before the sound that came after them.
    pub fn gap(&mut self, samples: u64) {
        // A part may have been replaced already.
        let missing = samples.saturating_sub(self.filled);
        self.push_silence(missing.min(u64::from(SAMPLE_RATE)) as usize);
    }

    /// Call often while no sound comes from the device, not even silence. Returns true when it begins to fill the gap.
    pub fn idle(&mut self, now: Instant) -> bool {
        let missing = now.saturating_duration_since(self.covered);
        let begins = self.filled == 0;
        if begins && missing < PATIENCE {
            return false;
        }
        let missing = missing.min(LONGEST_FILL);
        let samples = (missing.as_secs_f64() * f64::from(SAMPLE_RATE)) as usize;
        self.filled += samples as u64;
        self.covered = now;
        self.push_silence(samples);
        begins
    }

    /// Marked, so that the other PC does not show it as working sound.
    fn push_silence(&mut self, mut samples: usize) {
        while samples > 0 {
            let part = samples.min(self.silence.len() / CHANNELS);
            self.sender.push(&self.silence[..part * CHANNELS], FLAG_NO_INPUT, &mut self.send);
            samples -= part;
        }
    }
}

/// Decides how much sound waits in an output buffer, and notices when the device found too little there.
///
/// The device takes whole blocks. All values are in samples per channel.
pub struct OutputLevel {
    block: u32,
    size: u32,
    wanted: u32,
    /// Gaps that came although the buffer was full.
    gaps_when_full: u32,
}

impl OutputLevel {
    pub fn new(block: u32, size: u32) -> Self {
        // Less than the whole buffer, which is often two blocks and more: every sample in it is delay.
        Self { block: block.max(1), size, wanted: (block + RESERVE).min(size), gaps_when_full: 0 }
    }

    /// So much should wait after each write.
    pub fn wanted(&self) -> u32 {
        self.wanted
    }

    pub fn gaps_when_full(&self) -> u32 {
        self.gaps_when_full
    }

    /// `queued` samples waited `elapsed` samples ago, and `waiting` wait now. Returns about how many were missing.
    pub fn check(&mut self, queued: u32, waiting: u32, elapsed: f64) -> u32 {
        if waiting > 0 {
            return 0;
        }
        // An exact number of blocks may have been used up without a gap; then only the time tells: the device comes
        // again, and finds nothing, one block after it took the last one.
        let blocks = f64::from(queued / self.block);
        let gap = !queued.is_multiple_of(self.block) || elapsed > (blocks + 0.95) * f64::from(self.block);
        self.gaps_when_full += u32::from(gap && self.wanted == self.size);
        // Woken too late, or nearly. Keep one whole block more from now on, as only whole blocks help. The receiver never
        // lowers its delay again either.
        self.wanted = ((self.wanted / self.block + 1) * self.block + RESERVE).min(self.size);
        if gap { (elapsed - f64::from(queued)).max(1.0) as u32 } else { 0 }
    }
}

/// Samples lost between two packets of a capture, from their time stamps in 100 ns.
pub fn lost_by_time(earlier: u64, frames: u32, later: u64) -> u64 {
    let lost = (later.saturating_sub(earlier) * u64::from(SAMPLE_RATE) / 10_000_000).saturating_sub(u64::from(frames));
    // Less than 1 ms is only inexact time.
    if lost < u64::from(SAMPLE_RATE / 1000) { 0 } else { lost }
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
        assert!(!source.idle(at(20)));
        assert_eq!(count(), 4, "a normal pause between blocks is not filled");
        assert!(source.idle(at(50)));
        assert_eq!(count(), 4 + 16, "40 ms of silence");
        assert!(!source.idle(at(60)), "still the same gap");
        assert_eq!(count(), 4 + 20, "then at once");
        source.gap(480 * 7);
        assert_eq!(count(), 4 + 28, "20 ms more were lost than already filled");
        source.sound(&block, at(80));
        assert!(!source.idle(at(90)));
        assert_eq!(count(), 4 + 28 + 4);
        assert_eq!(packets.borrow().iter().filter(|flags| **flags == FLAG_NO_INPUT).count(), 28);
        source.idle(at(3_600_000));
        assert_eq!(count(), 4 + 28 + 4 + 400, "never more than a second");
    }

    #[test]
    fn notices_an_empty_output() {
        // Blocks of 10 ms: 3 ms remain when all is well.
        let mut level = OutputLevel::new(480, 1440);
        assert_eq!(level.wanted(), 624);
        assert_eq!(level.check(624, 144, 480.0), 0);
        assert_eq!(level.wanted(), 624);
        assert_eq!(level.check(624, 0, 1000.0), 376, "the second block found only 3 ms");
        assert_eq!(level.wanted(), 1104);
        assert_eq!(level.check(144, 0, 100.0), 1, "held up between looking and writing");
        assert_eq!((level.wanted(), level.gaps_when_full()), (1440, 0));
        // Exactly two blocks: used up without a gap, and with one.
        let mut level = OutputLevel::new(128, 256);
        assert_eq!(level.check(256, 0, 270.0), 0);
        assert_eq!(level.check(256, 0, 370.0), 0, "late, but still in time");
        assert_eq!((level.wanted(), level.gaps_when_full()), (256, 0));
        assert_eq!(level.check(256, 0, 400.0), 144);
        assert_eq!(level.gaps_when_full(), 1);
        // Room for one block only: always empty, and still right.
        let mut level = OutputLevel::new(480, 480);
        assert_eq!(level.check(480, 0, 490.0), 0);
        assert_eq!(level.check(480, 0, 960.0), 480);
    }

    #[test]
    fn finds_lost_sound_by_time() {
        assert_eq!(lost_by_time(1_000_000, 480, 1_100_000), 0);
        assert_eq!(lost_by_time(1_000_000, 480, 1_105_000), 0, "half a millisecond is only inexact");
        assert_eq!(lost_by_time(1_000_000, 480, 1_300_000), 960);
        assert_eq!(lost_by_time(1_000_000, 480, 0), 0);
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
