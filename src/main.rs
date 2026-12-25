//! Command line for tests. There is no sound device yet: the sender makes a tone, the receiver measures it.

use remote_audio::network::{self, Cause, DEFAULT_PORT, Event, Remote, Transmitter};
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
use std::time::{Duration, Instant};

const HELP: &str = "\
Sends sound from one PC straight to another. Test version: it plays no sound yet.

Without options it shows a menu.

  ntj-remote-audio check [options]     (Windows) measures the sound devices; plays only silence
      --device N     number of the output in the list (default: the standard output)

  ntj-remote-audio receive [options]
      --port N       listen on this port (default 47810)
      --block N      samples that the simulated sound device takes at once (default 480)
      --wav FILE     save the sound that would be played (needs --seconds)

  ntj-remote-audio send ADDRESS[:PORT] [options]
      --tone HZ      test tone (default 440)
      --rate KBIT    Opus bit rate in kbit/s (default 192)
      --pcm          send without compression

  All:
      --seconds N    stop after this time; for check, the time of each part
      --log FILE     add all messages to this file too";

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
    println!("Test version. It plays no sound that you can hear. Results are saved in:\n  {log}\n");
    println!("  1  Check the sound devices of this PC (about 1 minute)");
    println!("  2  Network test, sound PC: start this first");
    println!("  3  Network test, ProPresenter PC: start this second\n");
    let write = |line: &str| {
        if let Ok(mut file) = Log::new(Some(log.clone())) {
            file.line(line);
        }
    };
    let mut arguments = vec!["--log".to_owned(), log.clone()];
    let result = match ask("Type 1, 2 or 3 and press Enter: ").as_str() {
        "1" => {
            notes.iter().for_each(|note| write(&format!("Note: {note}")));
            #[cfg(windows)]
            {
                match remote_audio::windows::outputs() {
                    Ok(outputs) => outputs.iter().enumerate().for_each(|(n, name)| println!("  {}  {name}", n + 1)),
                    Err(error) => println!("Cannot list the sound outputs: {error}"),
                }
                let device = ask("Number of the output to check, or only Enter for the standard output: ");
                if !device.is_empty() {
                    arguments.extend(["--device".to_owned(), device]);
                }
            }
            check(Options(arguments))
        }
        "2" => {
            match own_address() {
                Some(address) => println!(
                    "Type this address on the ProPresenter PC: {address}\nIf this PC has more than one network (cable, Wi-Fi, VPN), \
                     use the address of the cable\nto the other PC. The command ipconfig shows them all."
                ),
                None => {
                    println!("Type the IPv4 address of this PC on the ProPresenter PC. The command ipconfig shows it")
                }
            }
            println!(
                "If Windows asks, allow access to the network.\nClose this window to end the test. Then send this file:\n  {log}\n"
            );
            notes.iter().for_each(|note| write(&format!("Note: {note}")));
            receive(Options(arguments))
        }
        "3" => {
            let address = ask("Address that the sound PC shows: ");
            // The message names the address: show it, but keep it out of the file.
            if let Err(error) = resolve(&address) {
                println!("Error: {error}");
                Err("the address of the sound PC could not be used".into())
            } else {
                arguments.insert(0, address);
                println!("Close this window to end the test. Then send this file:\n  {log}\n");
                notes.iter().for_each(|note| write(&format!("Note: {note}")));
                send(Options(arguments))
            }
        }
        _ => Err("nothing chosen".into()),
    };
    if let Err(error) = result {
        write(&format!("Error: {error}"));
    }
    ask(&format!("\nResults: {log}\nPress Enter to close."));
}

/// Explorer runs a program inside a zip file from such a folder. The results would be hard to find there.
fn runs_from_a_temporary_folder() -> bool {
    let program = std::env::current_exe().and_then(|path| path.canonicalize());
    let folder = std::env::temp_dir().canonicalize();
    cfg!(windows) && matches!((program, folder), (Ok(program), Ok(folder)) if program.starts_with(&folder))
}

const LOG_NAME: &str = "ntj-remote-audio-test.txt";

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
    let block: usize = options.number("--block")?.unwrap_or(480);
    let seconds: Option<u64> = options.number("--seconds")?;
    let wav = options.text("--wav")?;
    let mut log = Log::new(options.text("--log")?)?;
    options.finish()?;
    if !(32..=4800).contains(&block) {
        return Err("--block must be from 32 to 4800".into());
    }
    if wav.is_some() && !seconds.is_some_and(|seconds| seconds <= 600) {
        return Err("--wav needs --seconds of at most 600".into());
    }

    let (mut player, mut monitor) =
        network::receive(port).map_err(|error| format!("cannot listen on port {port}: {error}"))?;
    log.line(&format!("Listening on port {}. Test version: the sound is measured, not played", monitor.port()));
    let start = Instant::now();
    let end = seconds.map(|seconds| start + Duration::from_secs(seconds));
    let running = move || end.is_none_or(|end| Instant::now() < end);

    // Stands in for the callback of a sound device.
    let total = if wav.is_some() { seconds.unwrap_or(0) as usize * SAMPLE_RATE as usize * CHANNELS } else { 0 };
    let device = std::thread::Builder::new().name("output".into()).spawn(move || {
        // As a real sound callback has.
        #[cfg(windows)]
        let _priority = remote_audio::windows::SoundPriority::new();
        let mut saved: Vec<f32> = Vec::with_capacity(total);
        let mut out = vec![0.0; block * CHANNELS];
        for n in 1u32.. {
            if !running() {
                break;
            }
            sleep_until(start + Duration::from_secs(1) * block as u32 / SAMPLE_RATE * n);
            player.fill(&mut out);
            let room = saved.capacity() - saved.len();
            saved.extend_from_slice(&out[..out.len().min(room)]);
        }
        saved
    })?;

    let mut next_status = start + Duration::from_secs(10);
    let mut least_slack = f64::INFINITY;
    while running() {
        std::thread::sleep(Duration::from_millis(100));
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
            next_status += Duration::from_secs(10);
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
    let saved = device.join().map_err(|_| "the output thread failed")?;
    if let Some(path) = wav {
        write_wav(&path, &saved).map_err(|error| format!("cannot write {path}: {error}"))?;
    }
    Ok(())
}

fn send(mut options: Options) -> Result<()> {
    let tone: f64 = options.number("--tone")?.unwrap_or(440.0);
    let bit_rate = options.number::<u32>("--rate")?.unwrap_or(192).saturating_mul(1000);
    let codec = if options.flag("--pcm") { Codec::Pcm16 } else { Codec::Opus };
    let seconds: Option<u64> = options.number("--seconds")?;
    let mut log = Log::new(options.text("--log")?)?;
    let address = if options.0.is_empty() { String::new() } else { options.0.remove(0) };
    options.finish()?;
    let to = resolve(&address)?;

    let stream = network::random_stream();
    let mut sender = Sender::new(Settings { codec, bit_rate, ..Settings::default() }, stream)?;
    let mut transmitter = Transmitter::new(to, stream)?;
    log.line("Sending a test tone");
    #[cfg(windows)]
    let priority = remote_audio::windows::SoundPriority::new();
    #[cfg(windows)]
    log.line(if priority.is_ok() { "Priority for sound: yes" } else { "Priority for sound: no" });

    // Stands in for a sound device that delivers 10 ms at once.
    const BLOCK: usize = 480;
    let block_time = Duration::from_millis(10);
    let mut sound = [0.0; BLOCK * CHANNELS];
    let start = Instant::now();
    let (mut shown, mut failed) = (None, 0);
    let mut latest = Duration::ZERO;
    let (mut most_late, mut told_late) = (Duration::ZERO, None::<Instant>);
    for n in 1u32.. {
        let due = start + block_time * n;
        if seconds.is_some_and(|seconds| due > start + Duration::from_secs(seconds)) {
            break;
        }
        sleep_until(due);
        let late = due.elapsed();
        for (at, sample) in sound.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
            let time = ((n as usize - 1) * BLOCK + at) as f64 / f64::from(SAMPLE_RATE);
            *sample = [(0.25 * (std::f64::consts::TAU * tone * time).sin()) as f32; CHANNELS];
        }
        sender.push(&sound, 0, |packet| transmitter.send(packet));
        latest = latest.max(late);
        if n.is_multiple_of(1000) {
            log.line(&format!(
                "Sent at most {:.1} ms late, {} packets failed",
                latest.as_secs_f64() * 1e3,
                transmitter.failed()
            ));
            latest = Duration::ZERO;
        }
        if late > Duration::from_millis(20) {
            most_late = most_late.max(late);
        } else if !most_late.is_zero() && told_late.is_none_or(|last| last.elapsed() > Duration::from_secs(10)) {
            // One line when it has caught up, not one for each block.
            log.line(&format!("WARNING: this PC was slow; the sound left up to {} ms late", most_late.as_millis()));
            (most_late, told_late) = (Duration::ZERO, Some(Instant::now()));
        }
        if n.is_multiple_of(25) {
            let remote = transmitter.remote();
            let now = match remote {
                Remote::NoAnswer => None,
                Remote::Answer(report) => Some(report.link),
            };
            if shown != Some(now) {
                shown = Some(now);
                log.line(&now.map_or("NO SOUND: the sound PC does not answer".to_owned(), |link| {
                    format!("Sound PC: {}", describe(link))
                }));
            }
            if transmitter.failed() > failed && n.is_multiple_of(500) {
                failed = transmitter.failed();
                log.line(&format!("WARNING: {failed} packets could not be sent. Check the network of this PC"));
            }
        }
    }
    Ok(())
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
