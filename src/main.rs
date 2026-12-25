//! Menu and command line. The window comes later.

use remote_audio::device::{Source, SourceStatus};
use remote_audio::network::{self, Cause, DEFAULT_PORT, Event, Listener, Monitor, Player, Remote, Transmitter};
use remote_audio::packet::Codec;
use remote_audio::receiver::Link;
use remote_audio::sender::{Sender, Settings};
use remote_audio::{CHANNELS, SAMPLE_RATE};
use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
#[cfg(windows)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
#[cfg(windows)]
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const HELP: &str = "\
Sends the sound of one PC straight to another. Without options it shows a menu.

  ntj-remote-audio receive [options]            on the sound PC: play what arrives
      --port N          listen on this port (default 47810)
      --device N        number of the sound output (default: the standard output)
      --normal-blocks   do not use small blocks: more delay, for a PC that cannot keep up

  ntj-remote-audio send ADDRESS[:PORT] [options]    on the ProPresenter PC: send what an output plays
      --device N        number of the sound output to send
      --rate KBIT       Opus bit rate in kbit/s (default 192)
      --pcm             send without compression
      --small-capture   may shorten the delay, but changes the blocks of all programs on that output

  ntj-remote-audio check [options]              (Windows) measure the sound devices; plays only silence
      --device N

  Tests without sound devices:
      receive --simulate [--block N] [--wav FILE]
      send ADDRESS --tone HZ

  All:
      --seconds N       stop after this time; for check, the time of each part
      --log FILE        add all messages to this file too";

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> ExitCode {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.iter().any(|argument| matches!(argument.as_str(), "-h" | "--help" | "help")) {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    #[cfg(windows)]
    let notes = remote_audio::windows::prepare_process();
    #[cfg(not(windows))]
    let notes: Vec<String> = Vec::new();
    if arguments.is_empty() {
        menu(&notes);
        return ExitCode::SUCCESS;
    }
    notes.iter().for_each(|note| println!("Note: {note}"));
    let result = match arguments.remove(0).as_str() {
        "receive" => receive(Options(arguments)),
        "send" => send(Options(arguments)),
        "check" => check(Options(arguments)),
        other => Err(format!("unknown command: {other}. Try --help").into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// For people who start the program with a double click.
fn menu(notes: &[String]) {
    if runs_from_a_temporary_folder() {
        println!("Please unpack the zip file first. Then start the program from the new folder.");
        ask("Press Enter to close.");
        return;
    }
    // Next to the program, or where the system allows it.
    let beside = std::env::current_exe().ok().and_then(|path| path.parent().map(|folder| folder.join(LOG_NAME)));
    let writable = |path: &PathBuf| File::options().create(true).append(true).open(path).is_ok();
    let log = beside.filter(writable).unwrap_or_else(|| std::env::temp_dir().join(LOG_NAME));
    let log = log.display().to_string();
    println!("Messages are saved in:\n  {log}\n");
    println!("  1  Sound PC: play the sound that arrives. Start this first");
    println!("  2  ProPresenter PC: send the sound of this PC. Start this second\n");
    println!("  3  Check the sound devices of this PC (about 1 minute, plays only silence)");
    println!("  4  Network test without sound devices, sound PC");
    println!("  5  Network test without sound devices, ProPresenter PC\n");
    let write = |line: &str| {
        if let Ok(mut file) = Log::new(Some(log.clone())) {
            file.line(line);
        }
    };
    let choice = ask("Type a number and press Enter: ");
    notes.iter().for_each(|note| write(&format!("Note: {note}")));
    let mut arguments = vec!["--log".to_owned(), log.clone()];
    let result = match choice.as_str() {
        "1" | "4" => {
            if choice == "1" {
                ask_for_device("Output that is connected to the mixer", &mut arguments);
            } else {
                arguments.push("--simulate".to_owned());
            }
            match own_address() {
                Some(address) => println!(
                    "\nType this address on the ProPresenter PC: {address}\nIf this PC has more than one network (cable, \
                     Wi-Fi, VPN), use the address of the cable\nto the other PC. The command ipconfig shows them all."
                ),
                None => {
                    println!("\nType the IPv4 address of this PC on the ProPresenter PC. The command ipconfig shows it")
                }
            }
            println!("If Windows asks, allow access to the network. Close this window to stop.\n");
            receive(Options(arguments))
        }
        "2" | "5" => {
            if choice == "2" {
                ask_for_device("Output that ProPresenter plays to", &mut arguments);
            } else {
                arguments.extend(["--tone".to_owned(), "440".to_owned()]);
            }
            let address = ask("Address that the sound PC shows: ");
            // The message names the address: show it, but keep it out of the file.
            if let Err(error) = resolve(&address) {
                println!("Error: {error}");
                Err("the address of the sound PC could not be used".into())
            } else {
                arguments.push(address);
                println!("Close this window to stop.\n");
                send(Options(arguments))
            }
        }
        "3" => {
            ask_for_device("Output to check", &mut arguments);
            check(Options(arguments))
        }
        _ => Err("nothing chosen".into()),
    };
    if let Err(error) = result {
        write(&format!("Error: {error}"));
    }
    ask(&format!("\nMessages: {log}\nPress Enter to close."));
}

/// Explorer runs a program inside a zip file from such a folder. The messages would be hard to find there.
fn runs_from_a_temporary_folder() -> bool {
    let program = std::env::current_exe().and_then(|path| path.canonicalize());
    let folder = std::env::temp_dir().canonicalize();
    cfg!(windows) && matches!((program, folder), (Ok(program), Ok(folder)) if program.starts_with(&folder))
}

const LOG_NAME: &str = "ntj-remote-audio-log.txt";

/// Shows the sound outputs and adds the chosen one to the arguments.
fn ask_for_device(question: &str, arguments: &mut Vec<String>) {
    #[cfg(windows)]
    match remote_audio::windows::outputs() {
        Ok(outputs) => outputs.iter().enumerate().for_each(|(n, name)| println!("  {}  {name}", n + 1)),
        Err(error) => println!("Cannot list the sound outputs: {error}"),
    }
    let device = ask(&format!("{question} (number, or only Enter for the standard output): "));
    if !device.is_empty() {
        arguments.extend(["--device".to_owned(), device]);
    }
}

fn ask(question: &str) -> String {
    print!("{question}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    line.trim().to_owned()
}

/// Address of this PC on its main network. Shown on the screen only, never logged.
fn own_address() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    // Sends nothing: it only chooses the network. This address is for documentation and belongs to nobody.
    socket.connect("192.0.2.1:9").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

#[cfg(windows)]
fn check(mut options: Options) -> Result<()> {
    let device = options.number::<usize>("--device")?;
    let seconds = options.number::<u64>("--seconds")?.unwrap_or(8).clamp(1, 600);
    let mut log = Log::new(options.text("--log")?)?;
    options.finish()?;
    remote_audio::windows::check(device, Duration::from_secs(seconds), &mut |line| log.line(line));
    Ok(())
}

#[cfg(not(windows))]
fn check(_: Options) -> Result<()> {
    Err("this check is only for Windows".into())
}

/// Arguments that were not used yet.
struct Options(Vec<String>);

impl Options {
    fn flag(&mut self, name: &str) -> bool {
        let found = self.0.iter().position(|argument| argument == name);
        found.map(|at| self.0.remove(at)).is_some()
    }

    fn text(&mut self, name: &str) -> Result<Option<String>> {
        let Some(at) = self.0.iter().position(|argument| argument == name) else { return Ok(None) };
        self.0.remove(at);
        if at >= self.0.len() {
            return Err(format!("{name} needs a value").into());
        }
        Ok(Some(self.0.remove(at)))
    }

    fn number<T: std::str::FromStr>(&mut self, name: &str) -> Result<Option<T>> {
        let Some(text) = self.text(name)? else { return Ok(None) };
        text.parse().map(Some).map_err(|_| format!("{name}: \"{text}\" is not a valid number").into())
    }

    fn finish(self) -> Result<()> {
        self.0.first().map_or(Ok(()), |left| Err(format!("unknown option: {left}. Try --help").into()))
    }
}

/// Writes messages with the time of day. Never called from the audio callback.
struct Log(Option<File>);

impl Log {
    fn new(path: Option<String>) -> Result<Self> {
        let open = |path: String| {
            let file = File::options().create(true).append(true).open(&path);
            file.map_err(|error| format!("cannot write {path}: {error}"))
        };
        Ok(Self(path.map(open).transpose()?))
    }

    fn line(&mut self, text: &str) {
        let line = format!("{}  {text}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
        // A closed window or a full disk must not stop the sound.
        let _ = writeln!(std::io::stdout(), "{line}");
        if let Some(file) = &mut self.0 {
            let _ = writeln!(file, "{line}");
        }
    }
}

fn describe(link: Link) -> &'static str {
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

fn describe_dropout(cause: Cause, frames: u64, stopped: bool) -> String {
    let cause = match cause {
        Cause::OutputPaused => "this PC paused",
        Cause::Late => "packets came too late; the sending PC or the network was slow",
        Cause::NothingArrived => "nothing arrived; the sender closed, or the network was down",
        Cause::Lost => "packets were lost in the network",
    };
    let end = if stopped { ", then the sound stopped" } else { "" };
    let what =
        if frames == 0 { "the sound was interrupted".to_owned() } else { format!("{frames} pieces of sound missing") };
    format!("DROPOUT: {what}{end}. Cause: {cause}")
}

fn receive(mut options: Options) -> Result<()> {
    let port = options.number("--port")?.unwrap_or(DEFAULT_PORT);
    let simulate = options.flag("--simulate");
    let block: usize = options.number("--block")?.unwrap_or(480);
    let wav = options.text("--wav")?;
    let device: Option<usize> = options.number("--device")?;
    let small = !options.flag("--normal-blocks");
    let seconds: Option<u64> = options.number("--seconds")?;
    let mut log = Log::new(options.text("--log")?)?;
    options.finish()?;
    if !(32..=4800).contains(&block) {
        return Err("--block must be from 32 to 4800".into());
    }
    if wav.is_some() && !(simulate && seconds.is_some_and(|seconds| seconds <= 600)) {
        return Err("--wav needs --simulate, and --seconds of at most 600".into());
    }

    let (player, monitor) = network::receive(port).map_err(|error| format!("cannot listen on port {port}: {error}"))?;
    log.line(&format!("Listening on port {}", monitor.port()));
    let end = seconds.map(|seconds| Instant::now() + Duration::from_secs(seconds));
    if simulate {
        log.line("Test without a sound device: the sound is measured, not played");
        // Only a file needs the sound afterwards.
        let keep = if wav.is_some() { seconds.unwrap_or(0) as usize * SAMPLE_RATE as usize * CHANNELS } else { 0 };
        let output = simulate_output(player, block, keep, end)?;
        watch_receiver(monitor, &mut log, end, |_| {});
        let saved = output.join().map_err(|_| "the output thread failed")?;
        if let Some(path) = wav {
            write_wav(&path, &saved).map_err(|error| format!("cannot write {path}: {error}"))?;
        }
        return Ok(());
    }
    play_on_device(player, monitor, device, small, &mut log, end)
}

#[cfg(not(windows))]
fn play_on_device(_: Player, _: Monitor, _: Option<usize>, _: bool, _: &mut Log, _: Option<Instant>) -> Result<()> {
    Err("sound devices work only on Windows so far. Add --simulate for a test".into())
}

#[cfg(windows)]
fn play_on_device(
    player: Player,
    monitor: Monitor,
    device: Option<usize>,
    small: bool,
    log: &mut Log,
    end: Option<Instant>,
) -> Result<()> {
    use remote_audio::{windows, windows_sound};
    let (name, id) = windows::find_output(device).map_err(|error| format!("no sound output found: {error}"))?;
    log.line(&format!("Playing on: {name}"));
    let stop = Arc::new(AtomicBool::new(false));
    let (tell, news) = mpsc::channel();
    let thread = windows_sound::play(id, small, player, stop.clone(), tell)?;
    let mut last = None;
    watch_receiver(monitor, log, end, |log| tell_news(&news, &mut last, log));
    stop.store(true, Ordering::Relaxed);
    thread.join().map_err(|_| "the output thread failed")?;
    Ok(())
}

/// Writes news of a sound device, but not the same failure again and again.
#[cfg(windows)]
fn tell_news(
    news: &mpsc::Receiver<remote_audio::windows_sound::News>,
    last: &mut Option<remote_audio::windows_sound::News>,
    log: &mut Log,
) {
    use remote_audio::windows_sound::News;
    for new in news.try_iter() {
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
fn simulate_output(
    mut player: Player,
    block: usize,
    keep: usize,
    end: Option<Instant>,
) -> std::io::Result<JoinHandle<Vec<f32>>> {
    std::thread::Builder::new().name("output".into()).spawn(move || {
        // As a real sound callback has.
        #[cfg(windows)]
        let _priority = remote_audio::windows::SoundPriority::new();
        let start = Instant::now();
        let mut saved: Vec<f32> = Vec::with_capacity(keep);
        let mut out = vec![0.0; block * CHANNELS];
        for n in 1u32.. {
            if has_ended(end) {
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

fn has_ended(end: Option<Instant>) -> bool {
    end.is_some_and(|end| Instant::now() >= end)
}

/// Shows and logs the state of the receiver until the end. `also` is called about ten times per second.
fn watch_receiver(mut monitor: Monitor, log: &mut Log, end: Option<Instant>, mut also: impl FnMut(&mut Log)) {
    let mut next_status = Instant::now() + STATUS_EVERY;
    let mut least_slack = f64::INFINITY;
    while !has_ended(end) {
        std::thread::sleep(Duration::from_millis(100));
        also(log);
        monitor.poll(|event| {
            log.line(&match event {
                Event::Link(link) => describe(link).to_owned(),
                Event::Dropout { cause, frames, stopped } => describe_dropout(cause, frames, stopped),
                Event::CameLate => {
                    "The missing sound arrived late: the sending PC or the network had paused".to_owned()
                }
                Event::OtherSender => "WARNING: a second PC sends to this one too. It is ignored".to_owned(),
                Event::OtherVersion => "WARNING: the sending PC uses another version of this program".to_owned(),
            });
        });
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

const STATUS_EVERY: Duration = Duration::from_secs(10);

fn send(mut options: Options) -> Result<()> {
    let tone: Option<f64> = options.number("--tone")?;
    let bit_rate = options.number::<u32>("--rate")?.unwrap_or(192).saturating_mul(1000);
    let codec = if options.flag("--pcm") { Codec::Pcm16 } else { Codec::Opus };
    let device: Option<usize> = options.number("--device")?;
    let small = options.flag("--small-capture");
    let seconds: Option<u64> = options.number("--seconds")?;
    let mut log = Log::new(options.text("--log")?)?;
    let address = if options.0.is_empty() { String::new() } else { options.0.remove(0) };
    options.finish()?;
    let to = resolve(&address)?;

    let stream = network::random_stream();
    let sender = Sender::new(Settings { codec, bit_rate, ..Settings::default() }, stream)?;
    let (mut transmitter, listener) = network::transmit(to, stream)?;
    let status = Arc::new(SourceStatus::default());
    let end = seconds.map(|seconds| Instant::now() + Duration::from_secs(seconds));
    if let Some(tone) = tone {
        log.line("Sending a test tone, not the sound of this PC");
        let thread = send_tone(tone, sender, transmitter, status.clone())?;
        watch_sender(listener, &status, &mut log, end, |_| {});
        thread.join().map_err(|_| "the sending thread failed")?;
        return Ok(());
    }
    let source = Source::new(sender, move |packet: &[u8]| transmitter.send(packet), Instant::now());
    send_from_device(source, listener, status, device, small, &mut log, end)
}

#[cfg(not(windows))]
fn send_from_device<S: FnMut(&[u8]) + Send + 'static>(
    _: Source<S>,
    _: Listener,
    _: Arc<SourceStatus>,
    _: Option<usize>,
    _: bool,
    _: &mut Log,
    _: Option<Instant>,
) -> Result<()> {
    Err("sound devices work only on Windows so far. Add --tone 440 for a test".into())
}

#[cfg(windows)]
fn send_from_device<S: FnMut(&[u8]) + Send + 'static>(
    source: Source<S>,
    listener: Listener,
    status: Arc<SourceStatus>,
    device: Option<usize>,
    small: bool,
    log: &mut Log,
    end: Option<Instant>,
) -> Result<()> {
    use remote_audio::{windows, windows_sound};
    let (name, id) = windows::find_output(device).map_err(|error| format!("no sound output found: {error}"))?;
    log.line(&format!("Sending everything that plays on: {name}"));
    let (tell, news) = mpsc::channel();
    let thread = windows_sound::send(id, small, source, status.clone(), tell)?;
    let mut last = None;
    watch_sender(listener, &status, log, end, |log| tell_news(&news, &mut last, log));
    thread.join().map_err(|_| "the sending thread failed")?;
    Ok(())
}

/// Stands in for a sound device that delivers 10 ms at once.
fn send_tone(
    tone: f64,
    mut sender: Sender,
    mut transmitter: Transmitter,
    status: Arc<SourceStatus>,
) -> std::io::Result<JoinHandle<()>> {
    const BLOCK: usize = 480;
    std::thread::Builder::new().name("input".into()).spawn(move || {
        #[cfg(windows)]
        let _priority = remote_audio::windows::SoundPriority::new();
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
    end: Option<Instant>,
    mut also: impl FnMut(&mut Log),
) {
    let start = Instant::now();
    let mut next_status = start + STATUS_EVERY;
    let (mut shown, mut failed) = (None, 0);
    let (mut gaps, mut tell_gaps) = (0, start);
    while !has_ended(end) {
        std::thread::sleep(Duration::from_millis(100));
        also(log);
        let now = match listener.remote() {
            Remote::NoAnswer => None,
            Remote::Answer(report) => Some(report.link),
        };
        // The first answer takes a moment.
        if shown != Some(now) && (now.is_some() || start.elapsed() > Duration::from_secs(1)) {
            shown = Some(now);
            log.line(&match now {
                None => "NO SOUND: the sound PC does not answer".to_owned(),
                Some(link) => format!("Sound PC: {}", describe(link)),
            });
        }
        let new_gaps = status.gaps.load(Ordering::Relaxed);
        if new_gaps > gaps && Instant::now() >= tell_gaps {
            log.line(&format!("DROPOUT: the sound device of this PC lost sound, {} times", new_gaps - gaps));
            gaps = new_gaps;
            tell_gaps = Instant::now() + STATUS_EVERY;
        }
        if Instant::now() >= next_status {
            next_status += STATUS_EVERY;
            let new_failed = listener.failed();
            let device = if status.open.load(Ordering::Relaxed) { "" } else { "NO SOUND DEVICE. " };
            log.line(&format!(
                "{device}Level here {}, longest pause {:.1} ms, sound lost by the device {} times, {} packets could not be sent",
                decibels(status.take_peak()),
                status.take_late().as_secs_f64() * 1000.0,
                status.gaps.load(Ordering::Relaxed),
                new_failed - failed,
            ));
            failed = new_failed;
        }
    }
    status.stop.store(true, Ordering::Relaxed);
}

fn resolve(address: &str) -> Result<SocketAddr> {
    if address.is_empty() {
        return Err("give the address of the sound PC, for example: send 192.0.2.10".into());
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

/// Writes 32-bit float stereo.
fn write_wav(path: &str, samples: &[f32]) -> std::io::Result<()> {
    let bytes = samples.len() as u32 * 4;
    let mut file = std::io::BufWriter::new(File::create(path)?);
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + bytes).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&3u16.to_le_bytes())?;
    file.write_all(&(CHANNELS as u16).to_le_bytes())?;
    file.write_all(&SAMPLE_RATE.to_le_bytes())?;
    file.write_all(&(SAMPLE_RATE * CHANNELS as u32 * 4).to_le_bytes())?;
    file.write_all(&(CHANNELS as u16 * 4).to_le_bytes())?;
    file.write_all(&32u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&bytes.to_le_bytes())?;
    for sample in samples {
        file.write_all(&sample.to_le_bytes())?;
    }
    file.flush()
}
