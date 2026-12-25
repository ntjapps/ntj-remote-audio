//! The receiving side: jitter buffer, hiding of missing sound, and clock correction.
//!
//! Everything runs inside the audio callback: it first hands over all packets that arrived ([`Receiver::on_packet`])
//! and then asks for sound ([`Receiver::pull`]). So there is no second buffer that would add delay. Nothing here
//! allocates after creation. Times are nanoseconds of any clock that never goes back.

use crate::codec::Decoder;
use crate::drift::DriftControl;
use crate::packet::{Codec, FLAG_NO_INPUT, MAX_FRAME_BYTES, MAX_FRAME_SAMPLES, Packet};
use crate::resample::Resampler;
use crate::{CHANNELS, SAMPLE_RATE};

/// Frames that fit in the buffer: 640 ms or more.
const SLOTS: u64 = 256;
/// Missing frames in a row that are hidden while the sound fades out.
const HIDDEN_FRAMES: u32 = 4;
/// Smallest time to spare, in samples (2.5 ms).
const FIRST_MARGIN: u32 = 120;
/// Added each time a packet comes too late (2.5 ms), up to [`MAX_MARGIN`].
const MARGIN_STEP: u32 = 120;
/// Largest step when a repeat shows how much was missing (12.5 ms).
const MAX_STEP: u32 = 600;
/// Largest time to spare (25 ms).
const MAX_MARGIN: u32 = 1200;
/// Extra buffer at every start (20 ms). The clock correction then removes what turns out not to be needed.
const START_EXTRA: u32 = 960;
/// Buffered sound above the start level that is cut away at once instead of slowly (60 ms).
const MAX_EXCESS: u32 = 2880;
/// Length of the fade that hides a jump in the sound (5 ms).
const SMOOTH_SAMPLES: u32 = 240;
/// How fast the old sound comes to rest while it glides out.
const GLIDE: f32 = 11.0 / 12.0;
const WINDOW_NS: u64 = 1_000_000_000;
/// Without packets, or without calls from the sound device, for this long, the link is down.
const TIMEOUT_NS: u64 = 500_000_000;
/// Another sender is accepted when the present one has been silent this long.
const TAKEOVER_NS: u64 = 200_000_000;
/// More missing sound than this in one second (100 ms) is told to the user.
const MANY_MISSING: u32 = SAMPLE_RATE / 10;
/// What one interruption counts for that: about the shortest silence before the sound starts again (40 ms).
const INTERRUPTION_SAMPLES: u32 = 1920;
/// Below this level (-60 dB) the sound counts as silence.
const SILENCE: f32 = 0.001;

/// From 1 at the start of a fade to 0 at its end, flat at both.
fn fade(left: u32) -> f32 {
    let part = left as f32 / SMOOTH_SAMPLES as f32;
    part * part * (3.0 - 2.0 * part)
}

/// What the user must be told. Only [`Link::Sound`] means that sound is played as it should.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Link {
    /// The sound device of this PC does not ask for sound.
    OutputStopped,
    /// No packets arrive.
    NoPackets,
    /// Packets arrive, but there is not enough yet to start.
    Buffering,
    /// The sending PC gets no sound from its sound device.
    NoInput,
    /// All is well, but what arrives is silent.
    Silent,
    /// Sound arrives and is played.
    Sound,
    /// So much is missing that the sound is broken.
    Broken,
}

impl Link {
    pub const ALL: [Self; 7] =
        [Self::OutputStopped, Self::NoPackets, Self::Buffering, Self::NoInput, Self::Silent, Self::Sound, Self::Broken];
}

/// Counters since the start of the program.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Frames whose first packet was lost and that a repeat brought back. Not audible.
    pub recovered: u64,
    /// Frames that were missing when they were needed. May be audible.
    pub missing: u64,
    /// The part of `missing` whose own packet did arrive, but too late: the network or the sender was slow. A late repeat
    /// of a lost packet does not count.
    pub late: u64,
    /// Times that the sound stopped because nothing arrived.
    pub interruptions: u64,
    /// Frames thrown away to get back to a short delay.
    pub skipped: u64,
    /// Times that the sound jumped ahead while playing, because too much was waiting: this PC had stopped taking
    /// sound for a while, or many late packets came at once.
    pub jumps: u64,
    /// Packets that were damaged, or of another version or format.
    pub refused: u64,
    /// Packets from a second sender.
    pub other_sender: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Buffering,
    Playing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Empty,
    Filled,
    Played,
    Missing,
}

#[derive(Clone, Copy)]
struct Slot {
    index: u64,
    state: SlotState,
    length: usize,
}

struct Stream {
    id: u32,
    codec: Codec,
    frame_samples: u32,
    /// How many frames later the first repeat comes.
    repeat_after: u32,
    no_input: bool,
    /// Newest frame that arrived.
    highest: u64,
    /// Next frame to play.
    next: u64,
}

/// Receives one stream and plays it.
pub struct Receiver<D> {
    decoder: D,
    resampler: Resampler,
    drift: DriftControl,
    stream: Option<Stream>,
    state: State,
    slots: Vec<Slot>,
    data: Vec<[u8; MAX_FRAME_BYTES]>,

    frame: [f32; MAX_FRAME_SAMPLES * CHANNELS],
    frame_samples: usize,
    cursor: usize,
    missing_in_row: u32,
    last_sample: [f32; CHANNELS],
    /// Difference between the last two samples.
    last_step: [f32; CHANNELS],
    smooth_next: bool,
    smooth_offset: [f32; CHANNELS],
    smooth_step: [f32; CHANNELS],
    /// True: the old sound glides out while the new one comes in. False: only the step between them is hidden.
    smooth_cross: bool,
    smooth_left: u32,
    /// Samples left of the fade-in after silence.
    fade_left: u32,

    margin: u32,
    margin_raised: bool,
    /// Time and position after the last pull, while playing.
    reference: Option<(u64, u64)>,
    window_start: u64,
    window_slack: Option<f64>,
    window_peak: f32,
    /// Samples that were missing in this window and in the last one.
    window_missing: u32,
    last_missing: u32,

    last_packet: Option<u64>,
    last_pull: Option<u64>,
    slack: f64,
    peak: f32,
    counters: Counters,
}

impl<D: Decoder> Receiver<D> {
    pub fn new(decoder: D) -> Self {
        Self {
            decoder,
            resampler: Resampler::new(),
            drift: DriftControl::default(),
            stream: None,
            state: State::Buffering,
            slots: vec![Slot { index: 0, state: SlotState::Empty, length: 0 }; SLOTS as usize],
            data: vec![[0; MAX_FRAME_BYTES]; SLOTS as usize],
            frame: [0.0; MAX_FRAME_SAMPLES * CHANNELS],
            frame_samples: 120,
            cursor: 120,
            missing_in_row: 0,
            last_sample: [0.0; CHANNELS],
            last_step: [0.0; CHANNELS],
            smooth_next: false,
            smooth_offset: [0.0; CHANNELS],
            smooth_step: [0.0; CHANNELS],
            smooth_cross: false,
            smooth_left: 0,
            fade_left: 0,
            margin: FIRST_MARGIN,
            margin_raised: false,
            reference: None,
            window_start: 0,
            window_slack: None,
            window_peak: 0.0,
            window_missing: 0,
            last_missing: 0,
            last_packet: None,
            last_pull: None,
            slack: 0.0,
            peak: 0.0,
            counters: Counters::default(),
        }
    }

    /// Takes a packet that arrived at `arrival`. Call in the order of arrival.
    pub fn on_packet(&mut self, bytes: &[u8], arrival: u64) {
        let Ok(packet) = Packet::parse(bytes) else {
            self.counters.refused += 1;
            return;
        };
        let samples = u32::from(packet.frame_samples);
        let index = match &self.stream {
            Some(stream) if stream.id == packet.stream => {
                if stream.frame_samples != samples || stream.codec != packet.codec {
                    self.counters.refused += 1;
                    return;
                }
                let step = i64::from(packet.sequence.wrapping_sub(stream.highest as u32) as i32);
                if step > SLOTS as i64 / 2 {
                    // Far ahead, for example after a long break: nothing in the buffer is of use.
                    self.start_stream(&packet)
                } else {
                    stream.highest.saturating_add_signed(step)
                }
            }
            Some(_) if self.last_packet.is_some_and(|last| arrival.saturating_sub(last) < TAKEOVER_NS) => {
                self.counters.other_sender += 1;
                return;
            }
            _ => {
                self.drift = DriftControl::default();
                self.start_stream(&packet)
            }
        };
        self.last_packet = Some(arrival);

        let Some(stream) = &mut self.stream else { return };
        if index >= stream.highest {
            stream.highest = index;
            stream.no_input = packet.flags & FLAG_NO_INPUT != 0;
        }
        if let Some((distance, _)) = packet.frames().get(1) {
            stream.repeat_after = u32::from(*distance);
        }
        // Samples between the arrival of this frame and the moment it is needed at the earliest.
        let slack = self.reference.map(|(time, position)| {
            let ahead = (index * u64::from(samples)) as f64 - position as f64;
            ahead - (arrival as f64 - time as f64) * f64::from(SAMPLE_RATE) / 1e9
        });
        if let Some(slack) = slack {
            self.window_slack = Some(self.window_slack.map_or(slack, |least| least.min(slack)));
        }
        for (distance, frame) in packet.frames() {
            // How much earlier this frame had to come.
            let behind = u32::from(*distance) * samples;
            let short = slack.map_or(0.0, |slack| f64::from(behind) - slack);
            self.store(index - u64::from(*distance), frame, *distance > 0, short.max(0.0) as u32);
        }
    }

    fn start_stream(&mut self, packet: &Packet) -> u64 {
        // Far from zero, so that going back a little is always possible.
        let index = (1 << 32) + u64::from(packet.sequence);
        self.stream = Some(Stream {
            id: packet.stream,
            codec: packet.codec,
            frame_samples: u32::from(packet.frame_samples),
            repeat_after: 0,
            no_input: false,
            highest: index,
            next: index,
        });
        self.slots.fill(Slot { index: 0, state: SlotState::Empty, length: 0 });
        // Without a decoder every frame counts as missing, which the counters then show.
        self.decoder.start(packet.codec);
        self.stop_playing();
        index
    }

    fn stop_playing(&mut self) {
        self.state = State::Buffering;
        self.reference = None;
        self.window_slack = None;
        self.missing_in_row = 0;
        self.smooth_next = true;
    }

    fn store(&mut self, index: u64, frame: &[u8], repeat: bool, short: u32) {
        let target = self.target();
        let Some(stream) = &self.stream else { return };
        let place = (index % SLOTS) as usize;
        let slot = &mut self.slots[place];
        if slot.index == index {
            if slot.state == SlotState::Missing {
                slot.state = SlotState::Played;
                self.counters.late += u64::from(!repeat);
                // Dropouts are worse than delay: raise it and never lower it again. But first let the clock correction
                // reach the present target, or the same shortage would be added again every second.
                let reached = self.slack + f64::from(MARGIN_STEP) >= f64::from(target);
                if !self.margin_raised && reached {
                    let step = if short > 0 { short + MARGIN_STEP / 2 } else { MARGIN_STEP };
                    self.margin = (self.margin + step.clamp(MARGIN_STEP, MAX_STEP)).min(MAX_MARGIN);
                    self.margin_raised = true;
                }
            }
            return;
        }
        if index < stream.next || frame.len() > MAX_FRAME_BYTES {
            return;
        }
        *slot = Slot { index, state: SlotState::Filled, length: frame.len() };
        self.data[place][..frame.len()].copy_from_slice(frame);
        self.counters.recovered += u64::from(repeat);
    }

    /// Fills `out` (interleaved) with sound, or with silence if there is none.
    pub fn pull(&mut self, out: &mut [f32], now: u64) {
        self.last_pull = Some(now);
        self.finish_window(now);
        let block = (out.len() / CHANNELS) as u32;
        let speed = self.drift.speed();
        for sample in out.as_chunks_mut::<CHANNELS>().0 {
            while self.resampler.needs_input() {
                if self.cursor >= self.frame_samples {
                    self.next_frame(block);
                }
                let at = self.cursor * CHANNELS;
                self.resampler.push([self.frame[at], self.frame[at + 1]]);
                self.cursor += 1;
            }
            let value = self.resampler.output(speed);
            for (out, value) in sample.iter_mut().zip(value) {
                self.window_peak = self.window_peak.max(value.abs());
                *out = value.clamp(-1.0, 1.0);
            }
        }
        self.reference = match (&self.stream, self.state) {
            (Some(stream), State::Playing) => {
                let unplayed = (self.frame_samples - self.cursor) as u64;
                Some((now, stream.next * u64::from(stream.frame_samples) - unplayed))
            }
            _ => None,
        };
    }

    /// The sound device had nothing to play for so many samples, although sound was here.
    pub fn output_ran_empty(&mut self, samples: u32) {
        let samples = samples.min(SAMPLE_RATE);
        self.window_missing = self.window_missing.saturating_add(samples);
        self.counters.missing += u64::from(samples.div_ceil(self.frame_samples as u32));
    }

    fn finish_window(&mut self, now: u64) {
        let elapsed = now.saturating_sub(self.window_start);
        if elapsed < WINDOW_NS {
            return;
        }
        if let Some(slack) = self.window_slack.take() {
            self.slack = slack;
            // The first window after a pause can look very long.
            self.drift.update(slack, f64::from(self.target()), (elapsed as f64 / 1e9).min(2.0));
        }
        self.peak = self.window_peak;
        self.window_peak = 0.0;
        self.last_missing = std::mem::take(&mut self.window_missing);
        self.margin_raised = false;
        self.window_start = now;
    }

    /// Wanted slack in samples: the margin, and the time until the first repeat of a lost frame arrives.
    /// Later repeats do not count: they raise the margin when they are needed.
    fn target(&self) -> u32 {
        self.margin + self.stream.as_ref().map_or(0, |stream| stream.repeat_after * stream.frame_samples)
    }

    /// Puts the next frame of sound, or of silence, into `self.frame`.
    fn next_frame(&mut self, block: u32) {
        self.cursor = 0;
        let target = self.target();
        let Some(stream) = &mut self.stream else {
            self.frame.fill(0.0);
            return;
        };
        self.frame_samples = stream.frame_samples as usize;
        let out = &mut self.frame[..self.frame_samples * CHANNELS];
        let start_level = u64::from((target + START_EXTRA + block).div_ceil(stream.frame_samples)).min(SLOTS / 2);
        let level = (stream.highest + 1).saturating_sub(stream.next);

        let too_much = level > start_level + u64::from(MAX_EXCESS / stream.frame_samples);
        if self.state == State::Buffering && level < start_level {
            out.fill(0.0);
            self.last_sample = [0.0; CHANNELS];
            return;
        }
        if self.state == State::Buffering || too_much {
            self.counters.skipped += level - start_level;
            self.counters.jumps += u64::from(self.state == State::Playing);
            stream.next = stream.highest + 1 - start_level;
            if self.state == State::Buffering {
                // Stay silent until the first frame that is really there, instead of an echo of the old sound.
                self.missing_in_row = HIDDEN_FRAMES;
            }
            self.state = State::Playing;
            self.smooth_next = true;
        }

        let place = (stream.next % SLOTS) as usize;
        let slot = &mut self.slots[place];
        let ready = slot.index == stream.next && slot.state == SlotState::Filled;
        if ready && self.decoder.decode(&self.data[place][..slot.length], out).is_ok() {
            slot.state = SlotState::Played;
            stream.next += 1;
            self.missing_in_row = 0;
            self.smooth();
        } else if self.missing_in_row >= HIDDEN_FRAMES && stream.next > stream.highest {
            out.fill(0.0);
            self.last_sample = [0.0; CHANNELS];
            self.counters.interruptions += 1;
            self.window_missing += INTERRUPTION_SAMPLES;
            self.stop_playing();
        } else {
            *slot = Slot { index: stream.next, state: SlotState::Missing, length: 0 };
            stream.next += 1;
            self.counters.missing += 1;
            self.window_missing += stream.frame_samples;
            self.decoder.conceal(out);
            // Full level for one frame, then fade out over the others.
            let level_at =
                |n: u32| 1.0 - n.saturating_sub(1).min(HIDDEN_FRAMES - 1) as f32 / (HIDDEN_FRAMES - 1) as f32;
            let (from, to) = (level_at(self.missing_in_row), level_at(self.missing_in_row + 1));
            let step = (to - from) / self.frame_samples as f32;
            for (n, sample) in out.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
                sample.iter_mut().for_each(|value| *value *= from + step * n as f32);
            }
            self.missing_in_row += 1;
            self.smooth();
            self.smooth_next = true;
        }
    }

    /// Hides the step between the last sample and a frame that does not follow on from it.
    fn smooth(&mut self) {
        let out = &mut self.frame[..self.frame_samples * CHANNELS];
        if self.smooth_next {
            self.smooth_next = false;
            if self.last_sample.iter().all(|value| value.abs() < SILENCE) {
                self.fade_left = SMOOTH_SAMPLES;
                self.smooth_left = 0;
            } else {
                // A fade-in that is under way continues.
                let level = 1.0 - fade(self.fade_left);
                self.smooth_left = SMOOTH_SAMPLES;
                self.smooth_cross = self.missing_in_row == 0;
                self.smooth_step = self.last_step;
                // Go on in the direction of the sound; stopping at the last sample would crackle.
                let old: [f32; CHANNELS] = std::array::from_fn(|n| self.last_sample[n] + self.last_step[n]);
                let new = if self.smooth_cross { 0.0 } else { level };
                self.smooth_offset = std::array::from_fn(|n| old[n] - out[n] * new);
            }
        }
        for sample in out.as_chunks_mut::<CHANNELS>().0 {
            if self.fade_left > 0 || self.smooth_left > 0 {
                let rest = fade(self.smooth_left);
                let mut level = 1.0 - fade(self.fade_left);
                if self.smooth_cross {
                    level *= 1.0 - rest;
                }
                for (n, value) in sample.iter_mut().enumerate() {
                    *value = *value * level + self.smooth_offset[n] * rest;
                    if self.smooth_cross {
                        self.smooth_step[n] *= GLIDE;
                        self.smooth_offset[n] += self.smooth_step[n];
                    }
                }
                self.fade_left = self.fade_left.saturating_sub(1);
                self.smooth_left = self.smooth_left.saturating_sub(1);
            }
            self.last_step = [sample[0] - self.last_sample[0], sample[1] - self.last_sample[1]];
            self.last_sample = *sample;
        }
    }

    /// What to show to the user at the time `now`.
    pub fn link(&self, now: u64) -> Link {
        let stopped = |last: Option<u64>| last.is_none_or(|last| now.saturating_sub(last) > TIMEOUT_NS);
        if stopped(self.last_pull) {
            return Link::OutputStopped;
        }
        match &self.stream {
            None => Link::NoPackets,
            Some(_) if stopped(self.last_packet) => Link::NoPackets,
            Some(_) if self.state == State::Buffering => Link::Buffering,
            Some(stream) if stream.no_input => Link::NoInput,
            Some(_) if self.last_missing.max(self.window_missing) > MANY_MISSING => Link::Broken,
            Some(_) if self.peak.max(self.window_peak) < SILENCE => Link::Silent,
            Some(_) => Link::Sound,
        }
    }

    /// Number of the stream that is played.
    pub fn stream(&self) -> Option<u32> {
        self.stream.as_ref().map(|stream| stream.id)
    }

    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// Highest level in the last full second; 1.0 is full scale.
    pub fn peak(&self) -> f32 {
        self.peak
    }

    /// Time to spare of the latest packet in the last full second, in milliseconds.
    pub fn slack_ms(&self) -> f64 {
        self.slack * 1000.0 / f64::from(SAMPLE_RATE)
    }

    /// How much faster the sender runs than this PC, in millionths.
    pub fn clock_difference_ppm(&self) -> f64 {
        self.drift.clock_difference_ppm()
    }
}
