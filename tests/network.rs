//! Sender and receiver over real UDP on this machine, in real time. Loose limits: test machines can be slow.

use remote_audio::network::{self, Event, Remote, Transmitter};
use remote_audio::receiver::Link;
use remote_audio::sender::{Sender, Settings};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const BLOCK: Duration = Duration::from_millis(10);

fn every_block(seconds: u32, mut work: impl FnMut(u32)) {
    let start = Instant::now();
    for n in 1..=seconds * 100 {
        std::thread::sleep((start + BLOCK * n).saturating_duration_since(Instant::now()));
        work(n);
    }
}

#[test]
fn sound_and_reports_go_both_ways() {
    let (mut player, mut monitor) = network::receive(0).unwrap();
    let to = SocketAddr::from((Ipv4Addr::LOCALHOST, monitor.port()));
    let stream = network::random_stream();
    let mut sender = Sender::new(Settings::default(), stream).unwrap();
    let mut transmitter = Transmitter::new(to, stream).unwrap();
    assert_eq!(transmitter.remote(), Remote::NoAnswer);

    let device = std::thread::spawn(move || {
        let mut out = [0.0; 960];
        every_block(6, |_| player.fill(&mut out));
    });
    let sound: Vec<f32> = (0..960).map(|n| ((n / 2) as f32 * std::f32::consts::TAU / 48.0).sin() * 0.5).collect();
    let mut events = Vec::new();
    let mut answers = Vec::new();
    let stranger = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    // The sender stops after 3 seconds, the device after 6.
    every_block(7, |n| {
        if n <= 300 {
            sender.push(&sound, 0, |packet| transmitter.send(packet));
        }
        if n % 10 == 0 {
            stranger.send_to(b"NA\x09 another version", to).unwrap();
            monitor.poll(|event| events.push(event));
            answers.push(transmitter.remote());
        }
        if n == 280 {
            assert_eq!(monitor.link(), Link::Sound);
            let Remote::Answer(report) = transmitter.remote() else { panic!("no answer: {events:?}") };
            assert_eq!((report.link, report.stream), (Link::Sound, stream));
            assert!((0.4..0.6).contains(&report.peak), "{report:?}");
        }
        if n == 500 {
            assert_eq!(monitor.link(), Link::NoPackets);
        }
    });
    device.join().unwrap();
    assert_eq!(monitor.link(), Link::OutputStopped);
    assert!(events.contains(&Event::OtherVersion));
    assert!(events.iter().any(|event| matches!(event, Event::Dropout { stopped: true, .. })), "{events:?}");
}
