//! Starts the window, or the command line when there are arguments. The text menu is for PCs where no window opens.

// Without this, Windows opens a console next to the window.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod window;

use remote_audio::network::DEFAULT_PORT;
use remote_audio::packet::Codec;
use remote_audio::sender::Settings;
use remote_audio::session::{self, End, LOG_NAME, Log, Result, Role, Session, Status, listen, resolve};
use remote_audio::{CHANNELS, SAMPLE_RATE, mcp};
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const HELP: &str = "\
Sends the sound of one PC straight to another. Without options it opens a window.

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

  ntj-remote-audio menu                         the same in text, for a PC where no window opens
  ntj-remote-audio window [--seconds N]         only opens the window, for tests

  ntj-remote-audio mcp [--log FILE]             for debugging with an AI assistant: an MCP server on standard
                                                input and output that only reads. See README.md

  Tests without sound devices:
      receive --simulate [--block N] [--wav FILE]
      send ADDRESS --tone HZ

  All:
      --seconds N       stop after this time; for check, the time of each part
      --log FILE        add all messages to this file too

In a command prompt of Windows, put \"start /wait\" before it to wait for the end";

fn main() -> ExitCode {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    // Before everything else: standard output carries only the protocol, and the console, the power settings and the
    // sound of this PC must stay untouched. The pipes of the caller work also for a program with a window.
    if arguments.first().is_some_and(|command| command == "mcp") {
        return match serve_mcp(Options(arguments.split_off(1))) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                // Not eprintln, which panics when nobody can hear it.
                let _ = writeln!(std::io::stderr(), "Error: {error}");
                ExitCode::FAILURE
            }
        };
    }
    // A console that this program opened closes with it, so its last text needs a pause.
    let mut own_console = false;
    #[cfg(windows)]
    if let Some(command) = arguments.first() {
        // The shell does not wait for a program with a window: both would read the same keyboard.
        if command == "menu" {
            remote_audio::windows::open_console();
        } else {
            own_console = remote_audio::windows::find_console();
        }
        remote_audio::windows::ignore_clicks_into_console();
    }
    #[cfg(not(windows))]
    let _ = &mut own_console;
    let result = run(&mut arguments);
    if own_console {
        ask("\nPress Enter to close.");
    }
    result
}

fn run(arguments: &mut Vec<String>) -> ExitCode {
    if arguments.iter().any(|argument| matches!(argument.as_str(), "-h" | "--help" | "help")) {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    #[cfg(windows)]
    let notes = remote_audio::windows::prepare_process();
    #[cfg(not(windows))]
    let notes: Vec<String> = Vec::new();
    if arguments.is_empty() {
        open_window(notes);
        return ExitCode::SUCCESS;
    }
    notes.iter().for_each(|note| println!("Note: {note}"));
    let result = match arguments.remove(0).as_str() {
        "receive" => receive(Options(std::mem::take(arguments))),
        "send" => send(Options(std::mem::take(arguments))),
        "check" => check(Options(std::mem::take(arguments))),
        "window" => test_window(Options(std::mem::take(arguments))),
        "menu" => {
            menu(&notes);
            Ok(())
        }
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

fn serve_mcp(mut options: Options) -> Result<()> {
    let log = options.text("--log")?.map(PathBuf::from);
    options.finish()?;
    #[cfg(windows)]
    remote_audio::windows::yield_to_sound();
    mcp::Server::new(log).serve(std::io::stdin().lock(), std::io::stdout().lock())?;
    Ok(())
}

/// Shows the window. If it cannot open or fails, the sound goes on, with text in a console.
fn open_window(mut notes: Vec<String>) {
    let log = log_path();
    if runs_from_a_temporary_folder() {
        notes.push("Please unpack the zip file first, and start the program from the new folder.".to_owned());
    }
    note_faults(log.clone());
    // Two of them would disturb each other. Kept until the end.
    let claim = remote_audio::settings::claim();
    let running = window::Running::default();
    let settings = remote_audio::settings::Settings::load();
    // Before the window, so that no trouble with the window holds up the sound.
    if claim.is_some()
        && settings.running
        && let Some(job) = settings.job(false)
    {
        *running.lock().unwrap_or_else(PoisonError::into_inner) = Some(Session::start(job, Some(log.clone())));
    }
    let mode = if claim.is_some() { window::Mode::Normal } else { window::Mode::AlreadyOpen };
    let result = window::show(&running, &log, &notes, mode);
    let session = running.lock().unwrap_or_else(PoisonError::into_inner).take();
    let Err(error) = result else {
        if let Some(session) = session {
            session.stop();
            // The sound device ends properly, but a driver that hangs does not keep the program.
            let end = Instant::now() + Duration::from_secs(2);
            while !session.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        return;
    };
    #[cfg(windows)]
    {
        remote_audio::windows::open_console();
        remote_audio::windows::ignore_clicks_into_console();
    }
    if let Ok(mut file) = open_log(&log) {
        file.line(&format!("The window does not work: {error}"));
    }
    if let Some(session) = session.filter(|session| !session.is_finished()) {
        println!("The sound goes on. Close this window to stop it.\n");
        while !session.is_finished() {
            println!("{}", session.status().state(Instant::now()).1);
            std::thread::sleep(Duration::from_secs(5));
        }
        return;
    }
    if claim.is_none() {
        println!("This program is open already.");
        ask("Press Enter to close.");
        return;
    }
    // The window may have changed how this thread uses Windows, so the menu gets a new one.
    let _ = std::thread::spawn(move || menu(&notes)).join();
}

/// Writes the place of a fault in the program to the log. There is no console that could show it.
fn note_faults(log: String) {
    std::panic::set_hook(Box::new(move |fault| {
        let thread = std::thread::current().name().unwrap_or("?").to_owned();
        let place = fault.location().map(|place| format!("{}:{}", place.file(), place.line())).unwrap_or_default();
        if let Ok(mut file) = open_log(&log) {
            file.line(&format!("FAULT in the program: thread {thread}, {place}"));
        }
    }));
}

fn test_window(mut options: Options) -> Result<()> {
    let seconds = options.number::<u64>("--seconds")?.unwrap_or(3);
    options.finish()?;
    let drawn_by =
        window::show(&window::Running::default(), &log_path(), &[], window::Mode::Test(Duration::from_secs(seconds)))?;
    println!("The window works. {drawn_by}");
    Ok(())
}

/// File for messages: next to the program, or where the system allows it.
fn log_path() -> String {
    let beside = std::env::current_exe().ok().and_then(|path| path.parent().map(|folder| folder.join(LOG_NAME)));
    let writable = |path: &PathBuf| File::options().create(true).append(true).open(path).is_ok();
    beside.filter(writable).unwrap_or_else(|| std::env::temp_dir().join(LOG_NAME)).display().to_string()
}

fn open_log(path: &str) -> Result<Log> {
    new_log(Some(path.to_owned()))
}

/// Writes to the console, and to a file if there is one.
fn new_log(path: Option<String>) -> Result<Log> {
    let mut log = Log::new(None, true, Arc::new(Mutex::new(Status::new(Role::Check))));
    log.write_to(path)?;
    Ok(log)
}

/// The same as the window, in text.
fn menu(notes: &[String]) {
    if runs_from_a_temporary_folder() {
        println!("Please unpack the zip file first. Then start the program from the new folder.");
        ask("Press Enter to close.");
        return;
    }
    let log = log_path();
    println!("Messages are saved in:\n  {log}\n");
    println!("  1  Sound PC: play the sound that arrives. Start this first");
    println!("  2  ProPresenter PC: send the sound of this PC. Start this second\n");
    println!("  3  Check the sound devices of this PC (about 1 minute, plays only silence)");
    println!("  4  Network test without sound devices, sound PC");
    println!("  5  Network test without sound devices, ProPresenter PC\n");
    let write = |line: &str| {
        if let Ok(mut file) = open_log(&log) {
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
            println!("\nType this address on the ProPresenter PC:");
            session::own_addresses().iter().for_each(|address| println!("  {address}"));
            println!(
                "If there are several, use the one of the cable to the other PC. The command ipconfig shows them too."
            );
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

/// Shows the sound outputs and adds the chosen one to the arguments.
fn ask_for_device(question: &str, arguments: &mut Vec<String>) {
    match session::outputs() {
        Ok(outputs) => outputs.iter().enumerate().for_each(|(n, output)| println!("  {}  {}", n + 1, output.name)),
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

fn check(mut options: Options) -> Result<()> {
    let device = options.number::<usize>("--device")?;
    let seconds = options.number::<u64>("--seconds")?.unwrap_or(8).clamp(1, 600);
    let mut log = new_log(options.text("--log")?)?;
    options.finish()?;
    let id = device.map(|number| session::find_output(Some(number))).transpose()?.map(|output| output.id);
    // The log tells what went wrong. A PC without a sound device is a result, not a fault of the check.
    if let Err(error) = session::check(id, Duration::from_secs(seconds), &mut log, &End::default())
        && !cfg!(windows)
    {
        return Err(error);
    }
    Ok(())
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

fn receive(mut options: Options) -> Result<()> {
    let port = options.number("--port")?.unwrap_or(DEFAULT_PORT);
    let simulate = options.flag("--simulate");
    let block: usize = options.number("--block")?.unwrap_or(480);
    let wav = options.text("--wav")?;
    let device: Option<usize> = options.number("--device")?;
    let small = !options.flag("--normal-blocks");
    let seconds: Option<u64> = options.number("--seconds")?;
    let mut log = new_log(options.text("--log")?)?;
    options.finish()?;
    if !(32..=4800).contains(&block) {
        return Err("--block must be from 32 to 4800".into());
    }
    if wav.is_some() && !(simulate && seconds.is_some_and(|seconds| seconds <= 600)) {
        return Err("--wav needs --simulate, and --seconds of at most 600".into());
    }

    let (player, monitor) = listen(port, &mut log)?;
    let end = end_after(seconds);
    if simulate {
        // Only a file needs the sound afterwards.
        let keep = if wav.is_some() { seconds.unwrap_or(0) as usize * SAMPLE_RATE as usize * CHANNELS } else { 0 };
        let saved = session::play_simulated(player, monitor, block, keep, &mut log, &end)?;
        if let Some(path) = wav {
            write_wav(&path, &saved).map_err(|error| format!("cannot write {path}: {error}"))?;
        }
        return Ok(());
    }
    session::play_on_device(player, monitor, &session::find_output(device)?, small, &mut log, &end)
}

fn end_after(seconds: Option<u64>) -> End {
    End { at: seconds.map(|seconds| Instant::now() + Duration::from_secs(seconds)), ..End::default() }
}

fn send(mut options: Options) -> Result<()> {
    let tone: Option<f64> = options.number("--tone")?;
    let bit_rate = options.number::<u32>("--rate")?.unwrap_or(192).saturating_mul(1000);
    let codec = if options.flag("--pcm") { Codec::Pcm16 } else { Codec::Opus };
    let device: Option<usize> = options.number("--device")?;
    let small = options.flag("--small-capture");
    let seconds: Option<u64> = options.number("--seconds")?;
    let mut log = new_log(options.text("--log")?)?;
    let address = if options.0.is_empty() { String::new() } else { options.0.remove(0) };
    options.finish()?;
    let to = resolve(&address)?;
    let settings = Settings { codec, bit_rate, ..Settings::default() };
    let end = end_after(seconds);
    match tone {
        Some(tone) => session::send_tone(to, tone, settings, &mut log, &end),
        None => session::send_from_device(to, &session::find_output(device)?, small, settings, &mut log, &end),
    }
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
