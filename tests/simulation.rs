//! Plays a tone through a simulated sender, network and sound device, much faster than real time.

use remote_audio::packet::{Codec, FLAG_NO_INPUT};
use remote_audio::receiver::Link;
use remote_audio::simulation::Simulation;
use std::f64::consts::TAU;

trait NoClick {
    fn assert_no_click(&self, second: f64);
}

impl NoClick for Simulation {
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
