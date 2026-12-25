//! Connects sender and receiver to UDP.
//!
//! Receiving uses three threads: one waits for packets, the sound device's callback plays them ([`Player`]), and one
//! watches and reports ([`Monitor`]). They share only lock-free rings, so the callback never waits for the others.

use crate::codec::SoundDecoder;
use crate::packet::{MAX_PACKET_BYTES, Packet, PacketError};
use crate::receiver::{Counters, Link, Receiver};
use crate::report::Report;
use crate::{CHANNELS, SAMPLE_RATE};
use rtrb::{Consumer, Producer, RingBuffer};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// UDP port of the receiver, unless the user chooses another.
pub const DEFAULT_PORT: u16 = 47_810;
/// Packets between the network thread and the callback: more than one second.
const PACKET_RING: usize = 512;
const SNAPSHOT_EVERY: Duration = Duration::from_millis(50);
const REPORT_EVERY: Duration = Duration::from_millis(250);
/// The callback counts as stopped after this time.
const OUTPUT_TIMEOUT: Duration = Duration::from_millis(500);
/// The receiver counts as gone when it has not reported for this time.
const REPORT_TIMEOUT: Duration = Duration::from_millis(1500);
/// A pause of the sound device that is longer than this, beyond its normal block, is a dropout.
const OUTPUT_GAP: Duration = Duration::from_millis(30);
/// Snapshots that can wait for the monitor.
const SNAPSHOT_RING: usize = 64;
/// A dropout is over, and its cause known, when nothing more went wrong for this time.
const DROPOUT_SETTLES: Duration = Duration::from_millis(300);
/// When it does not end, it is told after this time, and then again after each [`DROPOUT_AGAIN`].
const DROPOUT_LONGEST: Duration = Duration::from_secs(2);
const DROPOUT_AGAIN: Duration = Duration::from_secs(10);

struct Arrived {
    time: u64,
    length: usize,
    bytes: [u8; MAX_PACKET_BYTES],
}

/// State of the player at one moment.
#[derive(Clone, Copy, Debug)]
pub struct Snapshot {
    pub time: Instant,
    pub link: Link,
    pub stream: Option<u32>,
    pub counters: Counters,
    /// Times that the sound device stopped asking for sound for a moment.
    pub output_gaps: u64,
    pub peak: f32,
    pub slack_ms: f64,
    pub clock_difference_ppm: f64,
}

/// A new random number for a stream.
pub fn random_stream() -> u32 {
    RandomState::new().hash_one(0u8) as u32
}

/// Starts to receive on a port. The player goes into the callback of the sound device, the monitor stays outside.
pub fn receive(port: u16) -> io::Result<(Player, Monitor)> {
    let decoder = SoundDecoder::new().ok_or(ErrorKind::OutOfMemory)?;
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?;
    // Only so that the thread notices when it must stop.
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
    let port = socket.local_addr()?.port();
    let answer = socket.try_clone()?;
    let (packets_in, packets) = RingBuffer::new(PACKET_RING);
    let (snapshots_in, snapshots) = RingBuffer::new(SNAPSHOT_RING);
    let shared = Arc::new(Shared::default());
    let epoch = Instant::now();
    let thread = std::thread::Builder::new().name("network".into()).spawn({
        let shared = shared.clone();
        move || receive_packets(&socket, packets_in, epoch, &shared)
    })?;
    let player = Player {
        receiver: Receiver::new(decoder),
        packets,
        snapshots: snapshots_in,
        epoch,
        last_fill: None,
        last_snapshot: None,
        output_gaps: 0,
    };
    let monitor = Monitor {
        socket: answer,
        port,
        shared,
        thread: Some(thread),
        snapshots,
        latest: None,
        test: false,
        reported: None,
        link: Link::OutputStopped,
        first: true,
        settled: (Counters::default(), 0),
        seen: (Counters::default(), 0),
        changed: None,
        began: None,
        ongoing: false,
        warned: (0, 0),
        warned_at: None,
    };
    Ok((player, monitor))
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    other_version: AtomicU64,
    /// Where the packets come from, with their stream. Not used by the callback.
    sources: Mutex<[Option<(SocketAddr, u32)>; 4]>,
}

fn receive_packets(socket: &UdpSocket, mut packets: Producer<Arrived>, epoch: Instant, shared: &Shared) {
    // Without it only the arrival times are less exact.
    #[cfg(windows)]
    let _priority = crate::windows::SoundPriority::new();
    // One byte more than allowed, to notice packets that are too long.
    let mut buffer = [0; MAX_PACKET_BYTES + 1];
    let mut last = None;
    while !shared.stop.load(Ordering::Relaxed) {
        let (length, from) = match socket.recv_from(&mut buffer) {
            Ok(received) => received,
            Err(error) => {
                // Windows also reports here that an earlier answer found nobody, and packets that are too long.
                if !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                continue;
            }
        };
        let time = epoch.elapsed().as_nanos() as u64;
        match Packet::parse(&buffer[..length]) {
            Ok(packet) => {
                let source = (from, packet.stream);
                if last != Some(source) {
                    last = Some(source);
                    let mut sources = shared.sources.lock().unwrap_or_else(PoisonError::into_inner);
                    // One entry for each stream, with its latest address: that changes with cable and Wi-Fi.
                    let same = |old: &Option<(SocketAddr, u32)>| old.is_some_and(|(_, stream)| stream == packet.stream);
                    let at = sources.iter().position(same).unwrap_or(sources.len() - 1);
                    sources[..=at].rotate_right(1);
                    sources[0] = last;
                }
            }
            Err(PacketError::WrongVersion(_)) => {
                shared.other_version.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            Err(_) => continue,
        }
        let mut bytes = [0; MAX_PACKET_BYTES];
        bytes[..length].copy_from_slice(&buffer[..length]);
        // When the ring is full, the sound device has stopped. The player notices that itself.
        let _ = packets.push(Arrived { time, length, bytes });
    }
}

/// Plays what arrives. Belongs in the callback of the sound device: it never allocates, locks or waits.
pub struct Player {
    receiver: Receiver<SoundDecoder>,
    packets: Consumer<Arrived>,
    snapshots: Producer<Snapshot>,
    epoch: Instant,
    last_fill: Option<Instant>,
    last_snapshot: Option<Instant>,
    output_gaps: u64,
}

impl Player {
    /// The sound device had nothing to play for about so many samples: an audible gap. It counts like missing sound.
    pub fn output_ran_empty(&mut self, samples: u32) {
        self.output_gaps += 1;
        self.receiver.output_ran_empty(samples);
    }

    /// Fills one block of the sound device, interleaved stereo at 48 kHz.
    pub fn fill(&mut self, out: &mut [f32]) {
        let now = Instant::now();
        let block = Duration::from_secs(1) * (out.len() / CHANNELS) as u32 / SAMPLE_RATE;
        if self.last_fill.is_some_and(|last| now.duration_since(last) > block + OUTPUT_GAP) {
            self.output_gaps += 1;
        }
        self.last_fill = Some(now);

        let waiting = self.packets.slots();
        if waiting == PACKET_RING {
            // The device had stopped for long: all this is old, and newer packets found no room.
            if let Ok(old) = self.packets.read_chunk(waiting) {
                old.commit_all();
            }
        }
        while let Ok(packet) = self.packets.pop() {
            self.receiver.on_packet(&packet.bytes[..packet.length], packet.time);
        }
        let time = now.duration_since(self.epoch).as_nanos() as u64;
        self.receiver.pull(out, time);

        if self.last_snapshot.is_none_or(|last| now.duration_since(last) >= SNAPSHOT_EVERY) {
            self.last_snapshot = Some(now);
            // If nobody reads them, they are of no use.
            let _ = self.snapshots.push(Snapshot {
                time: now,
                link: self.receiver.link(time),
                stream: self.receiver.stream(),
                counters: self.receiver.counters(),
                output_gaps: self.output_gaps,
                peak: self.receiver.peak(),
                slack_ms: self.receiver.slack_ms(),
                clock_difference_ppm: self.receiver.clock_difference_ppm(),
            });
        }
    }
}

/// Why sound was missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// The sound device of this PC paused.
    OutputPaused,
    /// Packets came too late: the sending PC or the network was slow.
    Late,
    /// Nothing arrived at all: sender closed, cable, or network down.
    NothingArrived,
    /// Some packets never arrived.
    Lost,
}

/// Something to show and to log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Link(Link),
    /// Sound was missing. `frames` were hidden or silent; `stopped` tells whether the sound stopped completely.
    Dropout {
        cause: Cause,
        frames: u64,
        stopped: bool,
    },
    /// Sound that was told as missing arrived after all: the sending PC or the network had paused.
    CameLate,
    /// Another PC sends to this one too. It is ignored.
    OtherSender,
    /// Packets of another version of the program arrive.
    OtherVersion,
}

/// Watches the player and reports to the sender. Stops the network thread when dropped.
pub struct Monitor {
    socket: UdpSocket,
    port: u16,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    snapshots: Consumer<Snapshot>,
    latest: Option<Snapshot>,
    test: bool,
    reported: Option<Instant>,
    link: Link,
    first: bool,
    /// Counters, and output gaps, up to the last dropout that was told.
    settled: (Counters, u64),
    seen: (Counters, u64),
    changed: Option<Instant>,
    /// First change that was not told.
    began: Option<Instant>,
    /// The last dropout was told before it ended.
    ongoing: bool,
    /// Packets of other senders and versions that were told.
    warned: (u64, u64),
    warned_at: Option<Instant>,
}

impl Monitor {
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Tells the sender that this is only a test and nothing is played.
    pub fn only_test(&mut self) {
        self.test = true;
    }

    pub fn link(&self) -> Link {
        self.link
    }

    pub fn latest(&self) -> Option<Snapshot> {
        self.latest
    }

    /// Call about ten times per second. Calls `tell` for everything new.
    pub fn poll(&mut self, mut tell: impl FnMut(Event)) {
        let now = Instant::now();
        // After a long pause of the monitor the ring holds only old snapshots: judge at the next call.
        let missed_some = self.snapshots.slots() == SNAPSHOT_RING;
        while let Ok(snapshot) = self.snapshots.pop() {
            self.latest = Some(snapshot);
        }
        if missed_some {
            return;
        }
        let link = match self.latest {
            Some(snapshot) if now.saturating_duration_since(snapshot.time) < OUTPUT_TIMEOUT => snapshot.link,
            _ => {
                // An old level would look like sound.
                if let Some(old) = &mut self.latest {
                    old.peak = 0.0;
                }
                Link::OutputStopped
            }
        };
        if link != self.link || self.first {
            self.first = false;
            self.link = link;
            tell(Event::Link(link));
        }
        if let Some(snapshot) = self.latest {
            self.find_dropouts(now, snapshot, &mut tell);
            self.warn(now, snapshot, &mut tell);
        }
        if self.reported.is_none_or(|last| now.duration_since(last) >= REPORT_EVERY) {
            self.reported = Some(now);
            self.report();
        }
    }

    fn find_dropouts(&mut self, now: Instant, snapshot: Snapshot, tell: &mut impl FnMut(Event)) {
        let (counters, gaps) = (snapshot.counters, snapshot.output_gaps);
        let audible = |(c, gaps): &(Counters, u64)| (c.missing, c.late, c.interruptions, c.jumps, *gaps);
        if audible(&(counters, gaps)) != audible(&self.seen) {
            self.changed = Some(now);
            self.began.get_or_insert(now);
        }
        self.seen = (counters, gaps);
        // Late packets show the cause only after the dropout, so wait a little.
        let quiet = self.changed.is_some_and(|changed| now.duration_since(changed) >= DROPOUT_SETTLES);
        let longest = if self.ongoing { DROPOUT_AGAIN } else { DROPOUT_LONGEST };
        if quiet || self.began.is_some_and(|began| now.duration_since(began) >= longest) {
            (self.changed, self.began) = (None, None);
            self.ongoing = !quiet;
            let (before, gaps_before) = std::mem::replace(&mut self.settled, self.seen);
            let missing = counters.missing - before.missing;
            let late = counters.late - before.late;
            let stops = counters.interruptions - before.interruptions;
            let stopped = stops > 0;
            let paused = gaps > gaps_before;
            if missing == 0 && !stopped && !paused {
                // What was told as missing before has come after all.
                tell(Event::CameLate);
                return;
            }
            let cause = if paused {
                Cause::OutputPaused
            } else if late * 2 >= missing || counters.jumps > before.jumps {
                Cause::Late
            } else if stops * 8 >= missing {
                // Each stop begins with 4 hidden frames. Many more than that means that single packets were lost.
                Cause::NothingArrived
            } else {
                Cause::Lost
            };
            tell(Event::Dropout { cause, frames: missing, stopped });
        }
    }

    fn warn(&mut self, now: Instant, snapshot: Snapshot, tell: &mut impl FnMut(Event)) {
        let counts = (snapshot.counters.other_sender, self.shared.other_version.load(Ordering::Relaxed));
        let before = std::mem::replace(&mut self.warned, counts);
        // At most once per 10 seconds: this can go on for hours.
        if counts == before || self.warned_at.is_some_and(|last| now.duration_since(last) < Duration::from_secs(10)) {
            return;
        }
        self.warned_at = Some(now);
        if counts.0 > before.0 {
            tell(Event::OtherSender);
        }
        if counts.1 > before.1 {
            tell(Event::OtherVersion);
        }
    }

    fn report(&self) {
        let sources = *self.shared.sources.lock().unwrap_or_else(PoisonError::into_inner);
        let playing = self.latest.and_then(|snapshot| snapshot.stream);
        let counters = self.latest.map(|snapshot| snapshot.counters).unwrap_or_default();
        for (to, stream) in sources.into_iter().flatten() {
            // A stopped output does not know of new senders, but it concerns them all.
            if Some(stream) != playing && self.link != Link::OutputStopped {
                continue;
            }
            let report = Report {
                link: self.link,
                stream,
                missing: counters.missing as u32,
                interruptions: counters.interruptions as u32,
                slack_ms: self.latest.map_or(0.0, |snapshot| snapshot.slack_ms as f32),
                peak: self.latest.map_or(0.0, |snapshot| snapshot.peak),
                test: self.test,
            };
            // If it does not arrive, the sender notices.
            let _ = self.socket.send_to(&report.write(), to);
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// What the sending PC knows about the receiver.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Remote {
    /// The receiver does not answer.
    NoAnswer,
    /// The receiver answers with this.
    Answer(Report),
}

/// Sends packets to one receiver.
pub struct Transmitter {
    socket: UdpSocket,
    to: SocketAddr,
    failed: Arc<AtomicU64>,
}

/// Listens to the reports of the receiver.
pub struct Listener {
    socket: UdpSocket,
    to: SocketAddr,
    stream: u32,
    last_report: Option<(Instant, Report)>,
    failed: Arc<AtomicU64>,
}

/// Prepares to send a stream. The transmitter goes into the thread that captures the sound, the listener stays outside.
/// `to` must be an IPv4 address.
pub fn transmit(to: SocketAddr, stream: u32) -> io::Result<(Transmitter, Listener)> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    // Sending must never hold up the sound.
    socket.set_nonblocking(true)?;
    let failed = Arc::new(AtomicU64::new(0));
    let listener = Listener { socket: socket.try_clone()?, to, stream, last_report: None, failed: failed.clone() };
    Ok((Transmitter { socket, to, failed }, listener))
}

impl Transmitter {
    /// Sends a packet. A failure is counted and not fatal: the network may come back.
    pub fn send(&mut self, packet: &[u8]) {
        // Not connected to the address, so that a change of the network does not end it.
        let failed = match self.socket.send_to(packet, self.to) {
            Ok(_) => false,
            // This tells about an earlier packet; try this one again.
            Err(error) if matches!(error.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused) => {
                self.socket.send_to(packet, self.to).is_err()
            }
            Err(_) => true,
        };
        if failed {
            self.failed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Listener {
    /// Packets that this PC could not send.
    pub fn failed(&self) -> u64 {
        self.failed.load(Ordering::Relaxed)
    }

    /// The latest state of the receiver. Call a few times per second. Does not wait.
    pub fn remote(&mut self) -> Remote {
        let mut buffer = [0; 64];
        // Limited, so that strange traffic cannot hold up the caller.
        for _ in 0..32 {
            match self.socket.recv_from(&mut buffer) {
                Ok((length, from)) => {
                    // A PC with two addresses may answer from the other one. The random stream number is enough.
                    if let Ok(report) = Report::parse(&buffer[..length])
                        && from.port() == self.to.port()
                        && report.stream == self.stream
                    {
                        self.last_report = Some((Instant::now(), report));
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(_) => {}
            }
        }
        match self.last_report {
            Some((time, report)) if time.elapsed() < REPORT_TIMEOUT => Remote::Answer(report),
            _ => Remote::NoAnswer,
        }
    }
}
