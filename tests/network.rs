//! Sender and receiver over real UDP on this machine, in real time. Loose limits: test machines can be slow.

use remote_audio::network::{self, Cause, Event, Remote};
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
    let (mut transmitter, mut listener) = network::transmit(to, stream).unwrap();
    assert_eq!(listener.remote(), Remote::NoAnswer);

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
            answers.push(listener.remote());
        }
        if n == 280 {
            assert_eq!(monitor.link(), Link::Sound);
            let Remote::Answer(report) = listener.remote() else { panic!("no answer: {events:?}") };
            assert_eq!((report.link, report.stream), (Link::Sound, stream));
            assert!((0.4..0.6).contains(&report.peak), "{report:?}");
        }
        if n == 500 {
            assert_eq!(monitor.link(), Link::NoPackets);
        }
    });
    device.join().unwrap();
    assert_eq!(monitor.link(), Link::OutputStopped);
    assert_eq!(monitor.latest().unwrap().peak, 0.0, "an old level looks like sound");
    assert!(events.contains(&Event::OtherVersion));
    assert!(events.iter().any(|event| matches!(event, Event::Dropout { stopped: true, .. })), "{events:?}");
}

#[test]
fn a_loss_that_goes_on_is_told_at_once_and_a_new_sender_hears_of_a_stopped_output() {
    let (mut player, mut monitor) = network::receive(0).unwrap();
    // Not the address that the answer comes from.
    let host = if cfg!(target_os = "macos") { Ipv4Addr::LOCALHOST } else { Ipv4Addr::new(127, 0, 0, 2) };
    let to = SocketAddr::from((host, monitor.port()));
    let stream = network::random_stream();
    let mut sender = Sender::new(Settings::default(), stream).unwrap();
    let (mut transmitter, mut listener) = network::transmit(to, stream).unwrap();
    let device = std::thread::spawn(move || {
        let mut out = [0.0; 960];
        every_block(5, |_| player.fill(&mut out));
    });
    let mut events = Vec::new();
    every_block(5, |n| {
        // 30 ms are lost in every 200 ms.
        sender.push(&[0.1; 960], 0, |packet| {
            if n % 20 > 2 {
                transmitter.send(packet);
            }
        });
        if n % 10 == 0 {
            monitor.poll(|event| events.push(event));
        }
        if n == 100 {
            assert_ne!(listener.remote(), Remote::NoAnswer);
        }
    });
    let told = |event: &Event| matches!(event, Event::Dropout { cause: Cause::Lost | Cause::NothingArrived, .. });
    assert!(events.iter().any(told), "{events:?}");
    device.join().unwrap();

    let (mut second, mut listener) = network::transmit(to, 99).unwrap();
    let mut sender = Sender::new(Settings::default(), 99).unwrap();
    every_block(1, |n| {
        sender.push(&[0.1; 960], 0, |packet| second.send(packet));
        if n % 10 == 0 {
            monitor.poll(|_| {});
        }
    });
    let Remote::Answer(report) = listener.remote() else { panic!("no answer") };
    assert_eq!(report.link, Link::OutputStopped);
}

#[test]
fn reports_follow_the_address_of_the_sender() {
    let (mut player, mut monitor) = network::receive(0).unwrap();
    let to = SocketAddr::from((Ipv4Addr::LOCALHOST, monitor.port()));
    let mut sender = Sender::new(Settings::default(), 5).unwrap();
    let mut addresses = [network::transmit(to, 5).unwrap(), network::transmit(to, 5).unwrap()];
    let mut out = [0.0; 960];
    // The second address for two seconds, then the first again. An answer is forgotten after 1.5 seconds.
    every_block(5, |n| {
        let now = usize::from((101..=300).contains(&n));
        sender.push(&[0.1; 960], 0, |packet| addresses[now].0.send(packet));
        player.fill(&mut out);
        if n % 10 == 0 {
            monitor.poll(|_| {});
        }
        if n == 300 || n == 500 {
            assert!(matches!(addresses[now].1.remote(), Remote::Answer(_)));
            assert_eq!(addresses[1 - now].1.remote(), Remote::NoAnswer);
        } else {
            addresses.iter_mut().for_each(|address| _ = address.1.remote());
        }
    });
}

#[test]
fn an_output_that_runs_empty_is_a_dropout_on_both_pcs() {
    let (mut player, mut monitor) = network::receive(0).unwrap();
    let to = SocketAddr::from((Ipv4Addr::LOCALHOST, monitor.port()));
    let mut sender = Sender::new(Settings::default(), 7).unwrap();
    let (mut transmitter, mut listener) = network::transmit(to, 7).unwrap();
    let mut events = Vec::new();
    let mut out = [0.0; 960];
    let mut broken = false;
    every_block(5, |n| {
        sender.push(&[0.1; 960], 0, |packet| transmitter.send(packet));
        // Every 100 ms the device finds 15 ms too little.
        if n > 100 && n % 10 == 0 {
            player.output_ran_empty(720);
        }
        player.fill(&mut out);
        if n % 10 == 0 {
            monitor.poll(|event| events.push(event));
            broken |= matches!(listener.remote(), Remote::Answer(report) if report.link == Link::Broken);
        }
    });
    assert_eq!(monitor.link(), Link::Broken);
    assert!(broken, "the sender does not hear of it");
    let told = |event: &Event| matches!(event, Event::Dropout { cause: Cause::OutputPaused, frames: 2.., .. });
    assert!(events.iter().any(told), "{events:?}");
    assert!(!events.contains(&Event::CameLate), "{events:?}");
}
