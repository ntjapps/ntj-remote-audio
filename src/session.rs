//! Runs a whole job (play, send, or check) on threads of its own, and tells the window or the command line about it.
//!
//! The lock on [`Status`] is shared by the watching thread and the window only. No sound thread ever waits for it.

#[cfg(windows)]
use crate::device::Source;
use crate::device::SourceStatus;
use crate::network::{self, Cause, DEFAULT_PORT, Event, Listener, Monitor, Player, Remote, Transmitter};
use crate::receiver::Link;
use crate::sender::{Sender, Settings};
#[cfg(windows)]
use crate::windows_sound::{self, News};
use crate::{CHANNELS, SAMPLE_RATE};
use std::collections::VecDeque;
use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// Name of the file for messages.
pub const LOG_NAME: &str = "ntj-remote-audio-log.txt";

const STATUS_EVERY: Duration = Duration::from_secs(10);
/// Without news from the watching thread for this long, nothing is known any more.
const STALE: Duration = Duration::from_secs(2);
/// A dropout stays in the large state for this long.
const RECENT: Duration = Duration::from_secs(5);
const LINES: usize = 300;
const REMOTE_TEST: &str = "ONLY A TEST on the sound PC: nothing is played";

/// A sound output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub name: String,
    pub id: String,
}

/// Which sound a job uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sound {
    /// The standard output.
    Standard,
    Output(Output),
    /// No sound device: a test tone, or a simulated output.
    Test,
}

/// What this PC does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    /// Plays what arrives.
    Play(Sound),
    /// Sends what an output plays to an address.
    Send(Sound, String),
    /// Measures the sound devices.
    Check(Sound),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Play,
    Send,
    Check,
}

/// Colour of the large state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Good,
    /// Neither good nor bad: starting, silent, or something to look at.
    Attention,
    Bad,
}

/// What is known about a job.
#[derive(Clone, Debug)]
pub struct Status {
    pub role: Role,
    /// Without the sound devices of this PC.
    pub test: bool,
    /// The sound PC only runs a test and plays nothing.
    pub remote_test: bool,
    /// The address of the sound PC is not found yet.
    pub looking: bool,
    pub started: Instant,
    /// Last sign of life of the watching thread.
    pub updated: Instant,
    /// State of the receiver. On the sending PC: as the sound PC reports it. None: not known, or no answer.
    pub link: Option<Link>,
    /// The sound device works. None: not known yet.
    pub device: Option<std::result::Result<(), String>>,
    /// Highest level of the last moment on this PC. 1.0 is full scale.
    pub peak: f32,
    pub dropouts: u64,
    /// Time of day, moment and text of the last one.
    pub last_dropout: Option<(String, Instant, String)>,
    /// Numbers for people who look for the cause.
    pub details: String,
    pub lines: VecDeque<String>,
    /// The job has ended, with an error or without.
    pub ended: Option<std::result::Result<(), String>>,
}

impl Status {
    pub fn new(role: Role) -> Self {
        let now = Instant::now();
        Self {
            role,
            test: false,
            remote_test: false,
            looking: false,
            started: now,
            updated: now,
            link: None,
            device: None,
            peak: 0.0,
            dropouts: 0,
            last_dropout: None,
            details: String::new(),
            lines: VecDeque::new(),
            ended: None,
        }
    }

    /// The large state. It says that all is well only when sound arrives now.
    pub fn state(&self, now: Instant) -> (Mood, String) {
        match (&self.ended, self.role) {
            (Some(Err(error)), _) => return (Mood::Bad, format!("STOPPED: {error}")),
            (Some(Ok(())), Role::Check) => {
                return (Mood::Attention, "The check is finished. See the messages below".to_owned());
            }
            (Some(Ok(())), _) => return (Mood::Attention, "Stopped".to_owned()),
            (None, Role::Check) => return (Mood::Attention, "Checking. This takes about a minute".to_owned()),
            (None, _) => {}
        }
        let after = |moment: Instant| now.saturating_duration_since(moment);
        if self.looking {
            return if after(self.started) < STALE {
                (Mood::Attention, "Looking for the sound PC".to_owned())
            } else {
                (Mood::Bad, "NO SOUND: the address of the sound PC cannot be found. Check it".to_owned())
            };
        }
        if after(self.updated) > STALE {
            return (Mood::Bad, "NO SOUND: this program hangs. Start it again".to_owned());
        }
        // The log tells the error.
        if let Some(Err(_)) = &self.device {
            return (Mood::Bad, "NO SOUND: the sound device of this PC failed. Trying again".to_owned());
        }
        let Some(link) = self.link else {
            return if after(self.started) < STALE {
                (Mood::Attention, "Starting".to_owned())
            } else if self.role == Role::Send {
                (Mood::Bad, "NO SOUND: the sound PC does not answer".to_owned())
            } else {
                (Mood::Bad, describe(Link::OutputStopped).to_owned())
            };
        };
        let text = if self.role == Role::Send { describe_remote(link) } else { describe(link) };
        let mood = match link {
            Link::Sound => Mood::Good,
            Link::Silent | Link::Buffering => Mood::Attention,
            Link::OutputStopped | Link::NoPackets | Link::NoInput | Link::Broken => Mood::Bad,
        };
        let dropped = self.last_dropout.as_ref().is_some_and(|(_, moment, _)| after(*moment) < RECENT);
        if mood == Mood::Good && self.remote_test {
            return (Mood::Attention, REMOTE_TEST.to_owned());
        }
        if mood == Mood::Good && self.test {
            // This must never look like the real sound.
            let what = if self.role == Role::Send { "a test tone is sent" } else { "nothing is played" };
            return (Mood::Attention, format!("ONLY A TEST, the network works: {what}"));
        }
        if mood == Mood::Good && dropped {
            return (Mood::Attention, "Sound arrives again, after a dropout".to_owned());
        }
        (mood, text.to_owned())
    }
}

/// When a job ends.
#[derive(Clone, Default)]
pub struct End {
    pub at: Option<Instant>,
    pub stop: Arc<AtomicBool>,
}

impl End {
    pub fn reached(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.at.is_some_and(|at| Instant::now() >= at)
    }
}

/// A job that runs. Dropping it tells it to stop, but does not wait.
pub struct Session {
    end: End,
    status: Arc<Mutex<Status>>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    /// Starts at once and never waits. Problems appear in the status. `path` is the file for messages.
    pub fn start(job: Job, path: Option<String>) -> Self {
        let role = match job {
            Job::Play(_) => Role::Play,
            Job::Send(..) => Role::Send,
            Job::Check(_) => Role::Check,
        };
        let test = matches!(job, Job::Play(Sound::Test) | Job::Send(Sound::Test, _));
        let status = Arc::new(Mutex::new(Status { test, ..Status::new(role) }));
        let end = End::default();
        let thread = std::thread::Builder::new().name("watch".into()).spawn({
            let (status, end) = (status.clone(), end.clone());
            move || {
                let mut log = Log::new(None, false, status.clone());
                if let Err(error) = log.write_to(path) {
                    log.line(&error);
                }
                let result = run(job, &mut log, &end);
                // The check has told it already.
                if let Err(error) = &result
                    && role != Role::Check
                {
                    log.line(&format!("STOPPED: {error}"));
                }
                lock(&status).ended = Some(result.map_err(|error| error.to_string()));
            }
        });
        if let Err(error) = &thread {
            lock(&status).ended = Some(Err(format!("cannot start: {error}")));
        }
        Self { end, status, thread: thread.ok() }
    }

    /// Tells the job to stop. That can take a moment.
    pub fn stop(&self) {
        self.end.stop.store(true, Ordering::Relaxed);
    }

    pub fn is_stopping(&self) -> bool {
        self.end.stop.load(Ordering::Relaxed)
    }

    /// All its threads have ended, so that the sound device and the port are free.
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn status(&self) -> Status {
        let finished = self.is_finished();
        let mut status = lock(&self.status).clone();
        if finished && status.ended.is_none() {
            status.ended = Some(Err("the program has a fault".to_owned()));
        }
        status
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

fn lock(status: &Mutex<Status>) -> MutexGuard<'_, Status> {
    status.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Does a job on this thread until it ends.
fn run(job: Job, log: &mut Log, end: &End) -> Result<()> {
    match job {
        Job::Play(sound) => {
            let (player, mut monitor) = listen(DEFAULT_PORT, log)?;
            if sound == Sound::Test {
                return play_simulated(player, monitor, 480, 0, log, end).map(drop);
            }
            // Tells the sending PC that nothing is played yet.
            let output = output(sound, log, end, || monitor.poll(|_| {}))?;
            output.map_or(Ok(()), |output| play_on_device(player, monitor, &output, true, log, end))
        }
        Job::Send(sound, address) => {
            let Some(to) = resolve_patiently(&address, log, end) else { return Ok(()) };
            if sound == Sound::Test {
                return send_tone(to, 440.0, Settings::default(), log, end);
            }
            let output = output(sound, log, end, || {})?;
            output.map_or(Ok(()), |output| send_from_device(to, &output, false, Settings::default(), log, end))
        }
        Job::Check(sound) => {
            let id = if let Sound::Output(output) = sound { Some(output.id) } else { None };
            check(id, Duration::from_secs(8), log, end)
        }
    }
}

/// The name may be known only later, for example while the network starts together with the PC.
fn resolve_patiently(address: &str, log: &mut Log, end: &End) -> Option<SocketAddr> {
    let mut told = false;
    log.status().looking = true;
    while !end.reached() {
        if let Ok(to) = resolve(address) {
            let mut status = log.status();
            status.looking = false;
            status.started = Instant::now();
            status.updated = Instant::now();
            return Some(to);
        }
        if !told {
            // The address stays out of the file.
            log.line("NO SOUND: the address of the sound PC cannot be found. Trying again");
            told = true;
        }
        wait_a_second(log, end, || {});
    }
    None
}

/// Calls `also` about ten times.
fn wait_a_second(log: &mut Log, end: &End, mut also: impl FnMut()) {
    let next = Instant::now() + Duration::from_secs(1);
    while Instant::now() < next && !end.reached() {
        log.status().updated = Instant::now();
        also();
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The output for a job. Waits until there is a standard output, for example while the PC starts. Then it stays the same.
/// None: the job was stopped.
#[cfg(windows)]
fn output(sound: Sound, log: &mut Log, end: &End, mut also: impl FnMut()) -> Result<Option<Output>> {
    if let Sound::Output(output) = sound {
        return Ok(Some(output));
    }
    let mut told = false;
    while !end.reached() {
        let error = match find_output(None) {
            Ok(output) => return Ok(Some(output)),
            Err(error) => error.to_string(),
        };
        if !told {
            log.line(&format!("SOUND DEVICE FAILED, trying again: {error}"));
            log.status().device = Some(Err(error));
            told = true;
        }
        wait_a_second(log, end, &mut also);
    }
    Ok(None)
}

#[cfg(not(windows))]
fn output(_: Sound, _: &mut Log, _: &End, _: impl FnMut()) -> Result<Option<Output>> {
    Err(ONLY_WINDOWS.into())
}

#[cfg(not(windows))]
const ONLY_WINDOWS: &str = "sound devices work only on Windows so far. The test without sound devices works";

/// An output by its number in the list, from 1. None is the standard output.
#[cfg(windows)]
pub fn find_output(number: Option<usize>) -> Result<Output> {
    let found = crate::windows::find_output(number).map_err(|error| format!("no sound output found: {error}"))?;
    Ok(Output { name: found.0, id: found.1 })
}

#[cfg(not(windows))]
pub fn find_output(_: Option<usize>) -> Result<Output> {
    Err(ONLY_WINDOWS.into())
}

/// The sound outputs of this PC. Can take a moment.
#[cfg(windows)]
pub fn outputs() -> Result<Vec<Output>> {
    Ok(crate::windows::outputs()?.into_iter().map(|(name, id)| Output { name, id }).collect())
}

#[cfg(not(windows))]
pub fn outputs() -> Result<Vec<Output>> {
    Err(ONLY_WINDOWS.into())
}

/// Measures an output, by its identity. None is the standard output. `time` is for each part.
#[cfg(windows)]
pub fn check(id: Option<String>, time: Duration, log: &mut Log, end: &End) -> Result<()> {
    crate::windows::check(id, time, &end.stop, &mut |line| log.line(line))
}

#[cfg(not(windows))]
pub fn check(_: Option<String>, _: Duration, _: &mut Log, _: &End) -> Result<()> {
    Err("this check is only for Windows".into())
}

/// Writes messages with the time of day, and keeps the status. Never used by a sound thread.
pub struct Log {
    file: Option<File>,
    /// Also to the console.
    print: bool,
    status: Arc<Mutex<Status>>,
}

impl Log {
    pub fn new(file: Option<File>, print: bool, status: Arc<Mutex<Status>>) -> Self {
        Self { file, print, status }
    }

    /// Adds all messages to this file from now on.
    pub fn write_to(&mut self, path: Option<String>) -> std::result::Result<(), String> {
        if let Some(path) = path {
            let file = File::options().create(true).append(true).open(&path);
            self.file = Some(file.map_err(|error| format!("cannot write {path}: {error}"))?);
        }
        Ok(())
    }

    pub fn line(&mut self, text: &str) {
        let line = format!("{}  {text}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
        // A closed window or a full disk must not stop the sound.
        if self.print {
            let _ = writeln!(std::io::stdout(), "{line}");
        }
        if let Some(file) = &mut self.file {
            let _ = writeln!(file, "{line}");
        }
        let mut status = self.status();
        if status.lines.len() >= LINES {
            status.lines.pop_front();
        }
        status.lines.push_back(line);
    }

    fn dropout(&mut self, text: &str) {
        self.line(&format!("DROPOUT: {text}"));
        let mut status = self.status();
        status.dropouts += 1;
        status.last_dropout = Some((chrono::Local::now().format("%H:%M:%S").to_string(), Instant::now(), text.into()));
    }

    fn status(&self) -> MutexGuard<'_, Status> {
        lock(&self.status)
    }
}

/// State of the receiver, for the PC that plays.
pub(crate) fn describe(link: Link) -> &'static str {
    match link {
        Link::OutputStopped => "NO SOUND: the sound output has stopped",
        Link::NoPackets => "NO SOUND: nothing arrives from the sending PC",
        Link::Buffering => "Starting",
        Link::NoInput => "NO SOUND: the sending PC gets no sound from its sound device",
        Link::Silent => "Connected, but it is silent",
        Link::Sound => "Sound arrives",
        Link::Broken => "BAD SOUND: much of the sound is missing",
    }
}

/// The same for the PC that sends.
fn describe_remote(link: Link) -> &'static str {
    match link {
        Link::OutputStopped => "NO SOUND: the sound output of the sound PC has stopped",
        Link::NoPackets => "NO SOUND: nothing arrives at the sound PC",
        Link::Buffering => "Starting",
        Link::NoInput => "NO SOUND: this PC gets no sound from its sound device",
        Link::Silent => "Connected, but nothing plays",
        Link::Sound => "The sound PC plays the sound",
        Link::Broken => "BAD SOUND: much of the sound does not reach the mixer",
    }
}

fn pieces(count: u64) -> String {
    if count == 1 { "1 piece".to_owned() } else { format!("{count} pieces") }
}

pub(crate) fn describe_dropout(cause: Cause, frames: u64, stopped: bool) -> String {
    let cause = match cause {
        Cause::OutputPaused => "this PC paused",
        Cause::Late => "packets came too late; the sending PC or the network was slow",
        Cause::NothingArrived => "nothing arrived; the sender closed, or the network was down",
        Cause::Lost => "packets were lost in the network",
    };
    let end = if stopped { ", then the sound stopped" } else { "" };
    let what = if frames == 0 {
        "the sound was interrupted".to_owned()
    } else {
        format!("{} of sound missing", pieces(frames))
    };
    format!("{what}{end}. Cause: {cause}")
}

/// Opens the port.
pub fn listen(port: u16, log: &mut Log) -> Result<(Player, Monitor)> {
    let opened = network::receive(port).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AddrInUse {
            format!("this program is open already, or another one uses port {port}")
        } else {
            format!("cannot listen on port {port}: {error}")
        }
    })?;
    log.line(&format!("Listening on port {}", opened.1.port()));
    Ok(opened)
}

#[cfg(not(windows))]
pub fn play_on_device(_: Player, _: Monitor, _: &Output, _: bool, _: &mut Log, _: &End) -> Result<()> {
    Err(ONLY_WINDOWS.into())
}

#[cfg(windows)]
pub fn play_on_device(
    player: Player,
    monitor: Monitor,
    output: &Output,
    small: bool,
    log: &mut Log,
    end: &End,
) -> Result<()> {
    log.line(&format!("Playing on: {}", output.name));
    let stop = Arc::new(AtomicBool::new(false));
    let (tell, news) = mpsc::channel();
    let thread = windows_sound::play(output.id.clone(), small, player, stop.clone(), tell)?;
    let mut last = None;
    watch_receiver(monitor, log, end, |log| tell_news(&news, &mut last, log));
    stop.store(true, Ordering::Relaxed);
    thread.join().map_err(|_| "the output thread failed")?;
    Ok(())
}

/// Receives without a sound device. Returns the first samples, at most `keep`.
pub fn play_simulated(
    player: Player,
    mut monitor: Monitor,
    block: usize,
    keep: usize,
    log: &mut Log,
    end: &End,
) -> Result<Vec<f32>> {
    log.line("Test without a sound device: the sound is measured, not played");
    monitor.only_test();
    let output = simulate_output(player, block, keep, end.clone())?;
    watch_receiver(monitor, log, end, |_| {});
    output.join().map_err(|_| "the output thread failed".into())
}

/// Writes news of a sound device, but not the same failure again and again.
#[cfg(windows)]
fn tell_news(news: &mpsc::Receiver<News>, last: &mut Option<News>, log: &mut Log) {
    for new in news.try_iter() {
        match &new {
            News::Opened { .. } => log.status().device = Some(Ok(())),
            News::Failed(error) => log.status().device = Some(Err(error.clone())),
            News::SmallBlocksFailed => {}
        }
        if last.as_ref() == Some(&new) {
            continue;
        }
        log.line(&match &new {
            News::Opened { block_ms } => format!("The sound device works, with blocks of {block_ms:.1} ms"),
            News::Failed(error) => format!("SOUND DEVICE FAILED, trying again: {error}"),
            News::SmallBlocksFailed => "Small blocks do not work well on this PC; using normal ones".to_owned(),
        });
        *last = Some(new);
    }
}

/// Stands in for the callback of a sound device. Keeps so many of the samples.
fn simulate_output(mut player: Player, block: usize, keep: usize, end: End) -> std::io::Result<JoinHandle<Vec<f32>>> {
    std::thread::Builder::new().name("output".into()).spawn(move || {
        // As a real sound callback has.
        #[cfg(windows)]
        let _priority = crate::windows::SoundPriority::new();
        let start = Instant::now();
        let mut saved: Vec<f32> = Vec::with_capacity(keep);
        let mut out = vec![0.0; block * CHANNELS];
        for n in 1u32.. {
            if end.reached() {
                break;
            }
            sleep_until(start + Duration::from_secs(1) * block as u32 / SAMPLE_RATE * n);
            player.fill(&mut out);
            let room = saved.capacity() - saved.len();
            saved.extend_from_slice(&out[..out.len().min(room)]);
        }
        saved
    })
}

/// Shows and logs the state of the receiver until the end. `also` is called about ten times per second.
fn watch_receiver(mut monitor: Monitor, log: &mut Log, end: &End, mut also: impl FnMut(&mut Log)) {
    let mut next_status = Instant::now() + STATUS_EVERY;
    let mut least_slack = f64::INFINITY;
    while !end.reached() {
        std::thread::sleep(Duration::from_millis(100));
        also(log);
        monitor.poll(|event| match event {
            Event::Link(link) => log.line(describe(link)),
            Event::Dropout { cause, frames, stopped } => log.dropout(&describe_dropout(cause, frames, stopped)),
            Event::CameLate => {
                log.line("The missing sound arrived late: the sending PC or the network had paused");
            }
            Event::OtherSender => log.line("WARNING: a second PC sends to this one too. It is ignored"),
            Event::OtherVersion => log.line("WARNING: the sending PC uses another version of this program"),
        });
        {
            let mut status = log.status();
            status.updated = Instant::now();
            if let Some(now) = monitor.latest() {
                status.link = Some(monitor.link());
                status.peak = now.peak;
                status.details = format!(
                    "{:.1} ms to spare, clocks differ by {:.0} ppm, {} packets repaired, {} pieces missing, {} stops",
                    now.slack_ms,
                    now.clock_difference_ppm,
                    now.counters.recovered,
                    now.counters.missing,
                    now.counters.interruptions,
                );
            }
        }
        // The worst moment since the last status line, not only the latest second. Zero: nothing measured yet.
        if let Some(slack) = monitor.latest().map(|now| now.slack_ms).filter(|slack| *slack != 0.0) {
            least_slack = least_slack.min(slack);
        }
        if Instant::now() >= next_status
            && let Some(now) = monitor.latest()
        {
            next_status += STATUS_EVERY;
            log.line(&format!(
                "{}. Level {}, at least {} ms to spare, clocks differ by {:.0} ppm, repaired {}, missing {}, stops {}",
                describe(monitor.link()),
                decibels(now.peak),
                if least_slack.is_finite() { format!("{least_slack:.1}") } else { "?".to_owned() },
                now.clock_difference_ppm,
                now.counters.recovered,
                now.counters.missing,
                now.counters.interruptions,
            ));
            least_slack = f64::INFINITY;
        }
    }
}

#[cfg(not(windows))]
pub fn send_from_device(_: SocketAddr, _: &Output, _: bool, _: Settings, _: &mut Log, _: &End) -> Result<()> {
    Err(ONLY_WINDOWS.into())
}

/// Sends what an output plays. `small` asks for small blocks.
#[cfg(windows)]
pub fn send_from_device(
    to: SocketAddr,
    output: &Output,
    small: bool,
    settings: Settings,
    log: &mut Log,
    end: &End,
) -> Result<()> {
    let stream = network::random_stream();
    let sender = Sender::new(settings, stream)?;
    let (mut transmitter, listener) = network::transmit(to, stream)?;
    log.line(&format!("Sending everything that plays on: {}", output.name));
    let status = Arc::new(SourceStatus::default());
    let source = Source::new(sender, move |packet: &[u8]| transmitter.send(packet), Instant::now());
    let (tell, news) = mpsc::channel();
    let thread = windows_sound::send(output.id.clone(), small, source, status.clone(), tell)?;
    let mut last = None;
    watch_sender(listener, &status, log, end, |log| tell_news(&news, &mut last, log));
    thread.join().map_err(|_| "the sending thread failed")?;
    Ok(())
}

/// Sends a test tone instead of the sound of this PC.
pub fn send_tone(to: SocketAddr, tone: f64, settings: Settings, log: &mut Log, end: &End) -> Result<()> {
    let stream = network::random_stream();
    let sender = Sender::new(settings, stream)?;
    let (transmitter, listener) = network::transmit(to, stream)?;
    log.line("Sending a test tone, not the sound of this PC");
    let status = Arc::new(SourceStatus::default());
    let thread = simulate_input(tone, sender, transmitter, status.clone())?;
    watch_sender(listener, &status, log, end, |_| {});
    thread.join().map_err(|_| "the sending thread failed")?;
    Ok(())
}

/// Stands in for a sound device that delivers 10 ms at once.
fn simulate_input(
    tone: f64,
    mut sender: Sender,
    mut transmitter: Transmitter,
    status: Arc<SourceStatus>,
) -> std::io::Result<JoinHandle<()>> {
    const BLOCK: usize = 480;
    std::thread::Builder::new().name("input".into()).spawn(move || {
        #[cfg(windows)]
        let _priority = crate::windows::SoundPriority::new();
        status.open.store(true, Ordering::Relaxed);
        let start = Instant::now();
        let mut sound = [0.0; BLOCK * CHANNELS];
        for n in 1u32.. {
            if status.stop.load(Ordering::Relaxed) {
                break;
            }
            let due = start + Duration::from_millis(10) * n;
            sleep_until(due);
            status.add_late(due.elapsed());
            for (at, sample) in sound.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
                let time = ((n as usize - 1) * BLOCK + at) as f64 / f64::from(SAMPLE_RATE);
                *sample = [(0.25 * (std::f64::consts::TAU * tone * time).sin()) as f32; CHANNELS];
            }
            status.add_peak(0.25);
            sender.push(&sound, 0, |packet| transmitter.send(packet));
        }
    })
}

/// Shows and logs what the sound PC reports until the end, and then stops the sending thread.
fn watch_sender(
    mut listener: Listener,
    status: &SourceStatus,
    log: &mut Log,
    end: &End,
    mut also: impl FnMut(&mut Log),
) {
    let start = Instant::now();
    let mut next_status = start + STATUS_EVERY;
    let (mut shown, mut failed) = (None, 0);
    let (mut gaps, mut tell_gaps) = (0, start);
    let (mut lost, mut tell_lost) = (None, start);
    let mut peak = 0.0f32;
    while !end.reached() {
        std::thread::sleep(Duration::from_millis(100));
        also(log);
        let report = match listener.remote() {
            Remote::NoAnswer => None,
            Remote::Answer(report) => Some(report),
        };
        let now = report.map(|report| report.link);
        let test = report.is_some_and(|report| report.test);
        let level = status.take_peak();
        peak = peak.max(level);
        {
            let mut shared = log.status();
            shared.updated = Instant::now();
            shared.link = now;
            shared.remote_test = test;
            // Falls slowly, so that it can be read.
            shared.peak = level.max(shared.peak * 0.8);
            shared.details = report.map_or_else(String::new, |report| {
                format!(
                    "Sound PC: {:.1} ms to spare, {} pieces missing, {} stops",
                    report.slack_ms, report.missing, report.interruptions
                )
            });
        }
        if let Some(report) = report {
            // The counters of the sound PC may be older than this program.
            let (missing, stops) = *lost.get_or_insert((report.missing, report.interruptions));
            if report.missing < missing || report.interruptions < stops {
                lost = Some((report.missing, report.interruptions));
            } else if (report.missing, report.interruptions) != (missing, stops) && Instant::now() >= tell_lost {
                let pieces = pieces(u64::from(report.missing - missing));
                log.dropout(&format!("the sound PC missed {pieces} of sound. Its log tells the cause"));
                lost = Some((report.missing, report.interruptions));
                tell_lost = Instant::now() + STATUS_EVERY;
            }
        }
        // The first answer takes a moment.
        if shown != Some((now, test)) && (now.is_some() || start.elapsed() > Duration::from_secs(1)) {
            shown = Some((now, test));
            log.line(&match now {
                None => "NO SOUND: the sound PC does not answer".to_owned(),
                Some(Link::Sound) if test => REMOTE_TEST.to_owned(),
                Some(link) => format!("Sound PC: {}", describe(link)),
            });
        }
        let new_gaps = status.gaps.load(Ordering::Relaxed);
        if new_gaps > gaps && Instant::now() >= tell_gaps {
            log.dropout(&format!("the sound device of this PC lost sound, {} times", new_gaps - gaps));
            gaps = new_gaps;
            tell_gaps = Instant::now() + STATUS_EVERY;
        }
        if Instant::now() >= next_status {
            next_status += STATUS_EVERY;
            let new_failed = listener.failed();
            let device = if status.open.load(Ordering::Relaxed) { "" } else { "NO SOUND DEVICE. " };
            log.line(&format!(
                "{device}Level here {}, longest pause {:.1} ms, sound lost by the device {} times, {} packets could not be sent",
                decibels(std::mem::take(&mut peak)),
                status.take_late().as_secs_f64() * 1000.0,
                status.gaps.load(Ordering::Relaxed),
                new_failed - failed,
            ));
            failed = new_failed;
        }
    }
    status.stop.store(true, Ordering::Relaxed);
}

/// Finds the address of the sound PC. The error names what was typed: show it, but keep it out of the file.
pub fn resolve(address: &str) -> Result<SocketAddr> {
    if address.is_empty() {
        return Err("type the address of the sound PC, for example 192.0.2.10".into());
    }
    let found =
        if address.contains(':') { address.to_socket_addrs() } else { (address, DEFAULT_PORT).to_socket_addrs() };
    let found = found.map_err(|error| format!("cannot find {address}: {error}"))?.find(SocketAddr::is_ipv4);
    found.ok_or_else(|| format!("{address} has no IPv4 address").into())
}

fn sleep_until(time: Instant) {
    std::thread::sleep(time.saturating_duration_since(Instant::now()));
}

fn decibels(level: f32) -> String {
    if level < 0.001 { "below -60 dB".to_owned() } else { format!("{:.0} dB", 20.0 * level.log10()) }
}

/// IPv4 addresses of this PC, the one of its main network first. Shown on the screen only, never logged. Can take a moment.
pub fn own_addresses() -> Vec<IpAddr> {
    let mut addresses = Vec::new();
    // Sends nothing: it only chooses the network. This address is for documentation and belongs to nobody.
    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0")
        && socket.connect("192.0.2.1:9").is_ok()
        && let Ok(address) = socket.local_addr()
    {
        addresses.push(address.ip());
    }
    // A cable straight to the other PC has no way to other networks, so the above does not find it. This name is
    // Windows' own for all addresses of this PC.
    if cfg!(windows)
        && let Ok(all) = ("..localmachine", 0).to_socket_addrs()
    {
        for address in all.map(|address| address.ip()) {
            if address.is_ipv4() && !address.is_loopback() && !addresses.contains(&address) {
                addresses.push(address);
            }
        }
    }
    addresses
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_looks_good_without_sound() {
        let status = Status::new(Role::Play);
        let now = status.updated;
        let mood = |status: &Status, now: Instant| status.state(now).0;
        assert_eq!(mood(&status, now), Mood::Attention);
        for role in [Role::Play, Role::Send] {
            let links = [Link::OutputStopped, Link::NoPackets, Link::NoInput, Link::Broken];
            for link in links {
                assert_eq!(mood(&Status { role, link: Some(link), ..status.clone() }, now), Mood::Bad);
            }
            let good = Status { role, link: Some(Link::Sound), device: Some(Ok(())), ..status.clone() };
            assert_eq!(mood(&good, now), Mood::Good);
            assert_eq!(mood(&good, now + Duration::from_secs(3)), Mood::Bad, "the watching thread hangs");
            assert_eq!(mood(&Status { device: Some(Err("gone".into())), ..good.clone() }, now), Mood::Bad);
            assert_eq!(mood(&Status { ended: Some(Err("fault".into())), ..good.clone() }, now), Mood::Bad);
            assert_eq!(mood(&Status { ended: Some(Ok(())), ..good.clone() }, now), Mood::Attention);
            assert_eq!(mood(&Status { test: true, ..good.clone() }, now), Mood::Attention, "only a test");
            assert_eq!(mood(&Status { remote_test: true, ..good.clone() }, now), Mood::Attention, "nothing is played");
            assert_eq!(mood(&Status { looking: true, ..good.clone() }, now + STALE), Mood::Bad, "wrong address");
            let dropped = Some((String::new(), now, String::new()));
            assert_eq!(mood(&Status { last_dropout: dropped, ..good.clone() }, now), Mood::Attention);
            let checked = Status { role: Role::Check, ended: Some(Ok(())), ..good.clone() };
            assert_eq!(mood(&checked, now), Mood::Attention, "green is only for sound");
            let started = now - Duration::from_secs(3);
            assert_eq!(mood(&Status { link: None, started, ..good }, now), Mood::Bad, "no answer");
        }
    }
}
