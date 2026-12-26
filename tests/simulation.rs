//! Plays a tone through a simulated sender, network and sound device, much faster than real time.

use remote_audio::codec::{SoundDecoder, encode_pcm16};
use remote_audio::packet::{Codec, FLAG_NO_INPUT, MAX_PACKET_BYTES, Packetizer};
use remote_audio::receiver::{Link, Receiver};
use remote_audio::sender::{Sender, Settings};
use std::collections::BTreeMap;
use std::f64::consts::TAU;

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

struct Simulation {
    /// Clock errors in millionths.
    sender_ppm: f64,
    receiver_ppm: f64,
    /// Samples that the sound devices handle at once.
    capture: usize,
    playback: usize,
    jitter_ms: f64,
    loss: f64,
    /// Chance that a whole capture block is lost, as in a flooded network.
    block_loss: f64,
    codec: Codec,
    repeats: &'static [u8],
    first_sequence: u32,
    /// Nothing gets through between these seconds: held back and then delivered at once, or lost.
    hold: Option<(f64, f64)>,
    /// Between these seconds, the first milliseconds of each second are held back.
    hiccups: Option<(f64, f64, f64)>,
    cut: Option<(f64, f64)>,
    /// The sender starts again at this second.
    restart: Option<f64>,
    flags: u8,
    amplitude: f64,
    tone: f64,

    receiver: Receiver<SoundDecoder>,
    now: f64,
    packets: u64,
    lost: u64,
    /// Strongest bend in the sound since the last check. A click gives a high value.
    bend: f32,
    /// Highest level since the last check.
    top: f32,
    /// Time from capture until the sound device takes the sound, in ms. Exact up to one period of the tone.
    delay_ms: f64,
}

impl Simulation {
    fn new() -> Self {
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
        }
    }

    /// Runs for `seconds`. `check` is called about every second, with the time in seconds.
    fn run(&mut self, seconds: f64, mut check: impl FnMut(&mut Self, f64)) {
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
            if now > seconds * 1e9 {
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

    fn assert_no_click(&self, second: f64) {
        // Strongest bend of the tone itself, some for 16-bit rounding, and some for fades.
        let tone = self.amplitude * (TAU * self.tone / 48_000.0).powi(2);
        assert!(f64::from(self.bend) < tone * 1.2 + 3e-4, "click at {second} s: {}", self.bend);
    }
}

fn assert_undisturbed(simulation: &Simulation) {
    let counters = simulation.receiver.counters();
    assert_eq!((counters.missing, counters.interruptions), (0, 0), "{counters:?}");
}

fn runs_without_dropout(sender_ppm: f64, receiver_ppm: f64, seconds: f64) {
    let mut simulation = Simulation { sender_ppm, receiver_ppm, ..Simulation::new() };
    simulation.run(seconds, |simulation, second| {
        simulation.assert_no_click(second);
        assert_eq!(simulation.receiver.link(simulation.now as u64), Link::Sound);
        if second > 180.0 {
            let slack = simulation.receiver.slack_ms();
            assert!((3.5..6.5).contains(&slack), "slack {slack:.2} ms at {second} s");
        }
    });
    assert_undisturbed(&simulation);
    assert!(simulation.receiver.counters().skipped <= 4);
    let found = simulation.receiver.clock_difference_ppm();
    let real = sender_ppm - receiver_ppm;
    assert!((found - real).abs() < 20.0, "found {found:.0} ppm, really {real} ppm");
}

#[test]
fn follows_a_faster_sender() {
    runs_without_dropout(150.0, -100.0, 600.0);
}

#[test]
fn follows_a_slower_sender() {
    runs_without_dropout(-150.0, 100.0, 600.0);
}

#[test]
#[ignore = "a full event of four hours; run with: cargo test --release -- --ignored"]
fn four_hours_with_different_clocks() {
    runs_without_dropout(60.0, -40.0, 4.0 * 3600.0);
}

#[test]
#[ignore = "a full event of four hours; run with: cargo test --release -- --ignored"]
fn four_hours_with_nearly_equal_clocks() {
    runs_without_dropout(-3.0, 2.0, 4.0 * 3600.0);
}

#[test]
fn keeps_its_margin_while_it_learns_the_clocks() {
    for ppm in [-400.0, -300.0, -200.0, -100.0, -50.0, 50.0, 100.0, 200.0, 300.0, 400.0] {
        let mut simulation = Simulation { sender_ppm: ppm, ..Simulation::new() };
        let mut least = f64::MAX;
        simulation.run(240.0, |simulation, second| {
            if second > 3.0 {
                least = least.min(simulation.receiver.slack_ms());
            }
        });
        assert_undisturbed(&simulation);
        // 5 ms is the target: 2.5 ms margin and one repeat.
        assert!(least > 2.5, "only {least:.2} ms to spare at {ppm} ppm");
    }
}

#[test]
fn repeats_hide_single_losses() {
    let mut simulation = Simulation { loss: 0.01, ..Simulation::new() };
    simulation.run(300.0, |_, _| {});
    let counters = simulation.receiver.counters();
    assert!(simulation.lost > 1000);
    // Only two losses in a row cannot be repaired: about one in ten thousand packets.
    assert!(counters.missing < simulation.packets / 4000, "{counters:?}");
    assert!(counters.recovered + counters.missing + 5 >= simulation.lost, "{counters:?}");
    assert_eq!((counters.late, counters.interruptions), (0, 0));
}

#[test]
fn recovers_after_a_stall_and_returns_to_a_short_delay() {
    let mut simulation = Simulation { hold: Some((10.0, 10.15)), ..Simulation::new() };
    simulation.run(200.0, |simulation, second| {
        if second != 11.0 {
            simulation.assert_no_click(second);
        }
    });
    let counters = simulation.receiver.counters();
    assert_eq!(counters.interruptions, 1);
    assert!((1..=4).contains(&counters.late) && counters.missing == counters.late, "{counters:?}");
    // One step more to spare than before.
    let slack = simulation.receiver.slack_ms();
    assert!((6.0..9.0).contains(&slack), "{slack}");
}

#[test]
fn says_when_no_sound_arrives() {
    let mut simulation = Simulation { cut: Some((10.0, 20.0)), ..Simulation::new() };
    simulation.run(30.0, |simulation, second| {
        let expected = if (11.0..20.0).contains(&second) { Link::NoPackets } else { Link::Sound };
        if second != 20.0 {
            assert_eq!(simulation.receiver.link(simulation.now as u64), expected, "at {second} s");
        }
    });
    assert_eq!(simulation.receiver.counters().interruptions, 1);
    let later = simulation.now as u64 + 1_000_000_000;
    assert_eq!(simulation.receiver.link(later), Link::OutputStopped);

    let mut silent = Simulation { amplitude: 0.0, ..Simulation::new() };
    silent.run(5.0, |_, _| {});
    assert_eq!(silent.receiver.link(silent.now as u64), Link::Silent);

    let mut no_input = Simulation { flags: FLAG_NO_INPUT, amplitude: 0.0, ..Simulation::new() };
    no_input.run(5.0, |_, _| {});
    assert_eq!(no_input.receiver.link(no_input.now as u64), Link::NoInput);
}

#[test]
fn sequence_numbers_wrap_around() {
    let mut simulation = Simulation { first_sequence: u32::MAX - 1000, ..Simulation::new() };
    simulation.run(20.0, |simulation, second| simulation.assert_no_click(second));
    assert_undisturbed(&simulation);
}

#[test]
fn follows_a_restarted_sender() {
    let mut simulation = Simulation { cut: Some((9.7, 10.0)), restart: Some(9.9), ..Simulation::new() };
    simulation.run(20.0, |_, _| {});
    assert_eq!(simulation.receiver.link(simulation.now as u64), Link::Sound);
    let counters = simulation.receiver.counters();
    assert_eq!((counters.interruptions, counters.other_sender), (1, 0));
}

#[test]
fn small_device_blocks_work_too() {
    let mut simulation = Simulation { capture: 128, playback: 128, jitter_ms: 1.0, ..Simulation::new() };
    simulation.run(120.0, |simulation, second| simulation.assert_no_click(second));
    assert_undisturbed(&simulation);
}

#[test]
fn a_slow_network_raises_the_margin() {
    let mut simulation = Simulation { jitter_ms: 12.0, ..Simulation::new() };
    simulation.run(120.0, |_, _| {});
    let early = simulation.receiver.counters();
    let mut longer = Simulation { jitter_ms: 12.0, ..Simulation::new() };
    longer.run(360.0, |_, _| {});
    // Once the delay fits the network, nothing more goes missing.
    assert_eq!(longer.receiver.counters().missing, early.missing, "{early:?}");
}

#[test]
fn delay_is_short() {
    // Blocks of the sound devices in samples, and the longest allowed delay without the devices' own buffers.
    for (capture, playback, limit) in [(480, 480, 27.0), (480, 128, 20.0), (128, 128, 14.5)] {
        // A tone of 4 Hz makes delays up to 250 ms clear.
        let mut simulation = Simulation { capture, playback, tone: 4.0, sender_ppm: 80.0, ..Simulation::new() };
        let (mut least, mut most) = (f64::MAX, 0.0f64);
        simulation.run(600.0, |simulation, second| {
            if second > 180.0 {
                least = least.min(simulation.delay_ms);
                most = most.max(simulation.delay_ms);
            }
        });
        println!("capture {capture}, playback {playback}: {least:.1} to {most:.1} ms");
        assert!(most < limit, "capture {capture}, playback {playback}: {most:.1} ms");
        assert_undisturbed(&simulation);
    }
}

#[test]
fn opus_plays_cleanly_and_hides_losses() {
    let mut simulation = Simulation { codec: Codec::Opus, repeats: &[1, 4], sender_ppm: 90.0, ..Simulation::new() };
    simulation.run(60.0, |simulation, second| {
        simulation.assert_no_click(second);
        assert_eq!(simulation.receiver.link(simulation.now as u64), Link::Sound);
        assert!((0.4..0.6).contains(&simulation.receiver.peak()) || second < 3.0);
    });
    assert_undisturbed(&simulation);

    let mut lossy = Simulation { codec: Codec::Opus, repeats: &[1], loss: 0.2, ..Simulation::new() };
    let mut worst = 0.0f32;
    lossy.run(60.0, |simulation, _| worst = worst.max(simulation.bend));
    println!("strongest bend with 20 % loss: {worst}");
    // Hiding cannot be perfect, but it must not crack: a tone that starts at once would give 0.029.
    assert!(worst < 0.02, "crack: {worst}");
    assert!(lossy.receiver.counters().missing > 500);
}

#[test]
fn a_flooded_network_that_drops_whole_blocks() {
    let flooded = |repeats, seconds| {
        let mut simulation = Simulation { codec: Codec::Opus, block_loss: 0.01, repeats, ..Simulation::new() };
        simulation.run(seconds, |_, _| {});
        (simulation.receiver.counters(), simulation.lost)
    };
    let (without, lost) = flooded(&[1], 300.0);
    let (with, _) = flooded(&[1, 4], 300.0);
    println!("{lost} packets lost; missing without the second repeat {}, with it {}", without.missing, with.missing);
    // The repeat in the next packet saves only the last frame of each block.
    assert!(without.missing > lost / 2);
    assert!(with.missing < without.missing / 10, "{with:?}");
}

#[test]
fn says_when_the_sound_is_broken() {
    let mut simulation = Simulation { codec: Codec::Opus, repeats: &[1, 4], loss: 0.8, ..Simulation::new() };
    simulation.run(30.0, |simulation, second| {
        if second > 2.0 {
            assert_ne!(simulation.receiver.link(simulation.now as u64), Link::Sound, "at {second} s");
        }
    });
}

#[test]
fn a_short_disturbance_adds_only_the_delay_that_it_needs() {
    let mut simulation = Simulation { hiccups: Some((150.0, 153.0, 18.0)), ..Simulation::new() };
    let mut first = 0;
    simulation.run(400.0, |simulation, second| {
        if second == 200.0 {
            first = simulation.receiver.counters().missing;
            simulation.hiccups = Some((300.0, 303.0, 18.0));
        }
    });
    let slack = simulation.receiver.slack_ms();
    // The second time it is prepared.
    assert_eq!(simulation.receiver.counters().missing, first);
    assert!(slack < 22.0, "{slack}");
}

#[test]
fn no_echo_and_no_thump_after_a_loss() {
    for codec in [Codec::Pcm16, Codec::Opus] {
        for ms in [5.0, 10.0, 20.0, 30.0, 60.0, 100.0] {
            for phase in 0..5 {
                let start = 10.0 + f64::from(phase) * 0.0107;
                let cut = Some((start, start + ms / 1000.0));
                let mut simulation = Simulation { codec, cut, ..Simulation::new() };
                let mut top = 0.0f32;
                simulation.run(12.5, |simulation, _| top = top.max(simulation.top));
                assert!(top < 0.56, "{codec:?}, {ms} ms: level {top} instead of 0.5");
            }
        }
    }
}
