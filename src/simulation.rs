//! A sender, a network and a sound device, all simulated, much faster than real time. Used by the tests, and to try
//! out what a network does to the sound. Opens no device and no socket. The same settings always give the same result.

use crate::codec::{SoundDecoder, encode_pcm16};
use crate::packet::{Codec, MAX_PACKET_BYTES, Packetizer};
use crate::receiver::Receiver;
use crate::sender::{Sender, Settings};
use std::collections::BTreeMap;
use std::f64::consts::TAU;
use std::time::Instant;

const MS: f64 = 1e6;
const FRAME: usize = 120;

/// Small repeatable random numbers.
struct Random(u64);

impl Random {
    /// From 0 to 1.
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Set the fields, then call [`Simulation::run`].
pub struct Simulation {
    /// Clock errors in millionths.
    pub sender_ppm: f64,
    pub receiver_ppm: f64,
    /// Samples that the sound devices handle at once.
    pub capture: usize,
    pub playback: usize,
    pub jitter_ms: f64,
    pub loss: f64,
    /// Chance that a whole capture block is lost, as in a flooded network.
    pub block_loss: f64,
    pub codec: Codec,
    pub repeats: &'static [u8],
    pub first_sequence: u32,
    /// Nothing gets through between these seconds: held back and then delivered at once, or lost.
    pub hold: Option<(f64, f64)>,
    /// Between these seconds, the first milliseconds of each second are held back.
    pub hiccups: Option<(f64, f64, f64)>,
    pub cut: Option<(f64, f64)>,
    /// The sender starts again at this second.
    pub restart: Option<f64>,
    pub flags: u8,
    pub amplitude: f64,
    pub tone: f64,

    pub receiver: Receiver<SoundDecoder>,
    pub now: f64,
    pub packets: u64,
    pub lost: u64,
    /// Strongest bend in the sound since the last check. A click gives a high value.
    pub bend: f32,
    /// Highest level since the last check.
    pub top: f32,
    /// Time from capture until the sound device takes the sound, in ms. Exact up to one period of the tone.
    pub delay_ms: f64,
    /// Gives up at this moment of the real clock, if the PC is too slow.
    pub deadline: Option<Instant>,
}

impl Simulation {
    pub fn new() -> Self {
        Self {
            sender_ppm: 0.0,
            receiver_ppm: 0.0,
            capture: 480,
            playback: 480,
            jitter_ms: 0.3,
            loss: 0.0,
            block_loss: 0.0,
            codec: Codec::Pcm16,
            repeats: &[1],
            first_sequence: 0,
            hold: None,
            hiccups: None,
            cut: None,
            restart: None,
            flags: 0,
            amplitude: 0.5,
            tone: 440.0,
            receiver: Receiver::new(SoundDecoder::new().unwrap()),
            now: 0.0,
            packets: 0,
            lost: 0,
            bend: 0.0,
            top: 0.0,
            delay_ms: 0.0,
            deadline: None,
        }
    }

    /// Runs for `seconds`. `check` is called about every second, with the time in seconds.
    pub fn run(&mut self, seconds: f64, mut check: impl FnMut(&mut Self, f64)) {
        let mut random = Random(0x1234_5678_9abc_def1);
        let sender_rate = 48_000.0 * (1.0 + self.sender_ppm / 1e6);
        let receiver_rate = 48_000.0 * (1.0 + self.receiver_ppm / 1e6);
        let mut packetizer = Packetizer::new(Codec::Pcm16, FRAME as u16, self.repeats, 1, self.first_sequence).unwrap();
        let mut opus = Sender::new(Settings { repeats: self.repeats, ..Settings::default() }, 1).unwrap();
        let mut network: BTreeMap<(u64, u64), Vec<u8>> = BTreeMap::new();
        let (mut captured, mut sent) = (0usize, 0usize);
        let mut out = vec![0.0f32; self.playback * 2];
        let (mut before, mut before_that) = (0.0f32, 0.0f32);
        let mut next_check = 1.0;
        let mut restarted = false;

        for block in 1u64.. {
            // 5 ms later than the sender, so that the two devices do not start in step.
            let ideal = 5.0 * MS + block as f64 * self.playback as f64 / receiver_rate * 1e9;
            let now = ideal + random.next() * 0.3 * MS;
            self.now = now;
            if now > seconds * 1e9 || self.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break;
            }
            // Everything that the sender captured until now.
            loop {
                let time = (captured + self.capture) as f64 / sender_rate * 1e9;
                if time > now {
                    break;
                }
                captured += self.capture;
                let block_lost = random.next() < self.block_loss;
                if self.restart.is_some_and(|at| time > at * 1e9) && !restarted {
                    restarted = true;
                    packetizer = Packetizer::new(Codec::Pcm16, FRAME as u16, self.repeats, 2, 77).unwrap();
                }
                while sent + FRAME <= captured {
                    let mut samples = [[0.0f32; 2]; FRAME];
                    for (n, sample) in samples.iter_mut().enumerate() {
                        let position = (sent + n) as f64 / 48_000.0;
                        // Left and right together tell which moment of the tone this is.
                        let (sin, cos) = (TAU * self.tone * position).sin_cos();
                        *sample = [(self.amplitude * sin) as f32, (self.amplitude * cos) as f32];
                    }
                    sent += FRAME;
                    let mut packet = [0; MAX_PACKET_BYTES];
                    let mut length = 0;
                    if self.codec == Codec::Opus {
                        opus.push(samples.as_flattened(), self.flags, |bytes| {
                            length = bytes.len();
                            packet[..length].copy_from_slice(bytes);
                        });
                    } else {
                        let mut frame = [0; FRAME * 4];
                        encode_pcm16(samples.as_flattened(), &mut frame);
                        length = packetizer.write(&frame, self.flags, &mut packet).unwrap();
                    }
                    self.packets += 1;
                    let during = |span: Option<(f64, f64)>| span.filter(|s| time >= s.0 * 1e9 && time < s.1 * 1e9);
                    if random.next() < self.loss || block_lost || during(self.cut).is_some() {
                        self.lost += 1;
                        continue;
                    }
                    let mut arrival = time + 0.1 * MS + random.next() * self.jitter_ms * MS;
                    if let Some((_, end)) = during(self.hold) {
                        arrival = end * 1e9;
                    }
                    if let Some((from, to, ms)) = self.hiccups {
                        let (second, part) = (time / 1e9, time % 1e9);
                        if second >= from && second < to && part < ms * MS {
                            arrival = arrival.max(time - part + ms * MS);
                        }
                    }
                    network.insert((arrival as u64, self.packets), packet[..length].to_vec());
                }
            }
            while let Some(entry) = network.first_entry() {
                if entry.key().0 as f64 > now {
                    break;
                }
                let ((arrival, _), packet) = entry.remove_entry();
                self.receiver.on_packet(&packet, arrival);
            }
            self.receiver.pull(&mut out, now as u64);
            let turn = f64::from(out[0]).atan2(f64::from(out[1])) / TAU;
            let played = now / 1e9 * sender_rate / 48_000.0 * self.tone;
            self.delay_ms = (played - turn).rem_euclid(1.0) / self.tone * 1000.0;
            for sample in out.as_chunks::<2>().0 {
                self.bend = self.bend.max((sample[0] - 2.0 * before + before_that).abs());
                self.top = self.top.max(sample[0].abs());
                (before_that, before) = (before, sample[0]);
            }
            if now > next_check * 1e9 {
                check(self, next_check);
                (self.bend, self.top) = (0.0, 0.0);
                next_check += 1.0;
            }
        }
    }
}

impl Default for Simulation {
    fn default() -> Self {
        Self::new()
    }
}
