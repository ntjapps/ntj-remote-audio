//! Windows: settings for a program that must not be interrupted, and a check that measures the sound devices.
//!
//! The check plays only silence. It answers the open questions of `docs/design.md`: how small the blocks of playback and
//! loopback capture can be on a real PC, and how much delay they add.

use crate::statistics::Values;
use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use wasapi::{AudioClient, DeviceEnumerator, Direction, StreamMode, TimingMode, WaveFormat, initialize_mta};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole, CONSOLE_MODE, ENABLE_EXTENDED_FLAGS, ENABLE_QUICK_EDIT_MODE,
    GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling,
    SetPriorityClass, SetProcessInformation,
};
use windows::core::w;

pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// Connects to the console that started this program: a program with a window has none of its own. Opens one if there is
/// none and the output does not go to a file or another program either. Returns whether it opened one.
pub fn find_console() -> bool {
    // SAFETY: takes only a number. It fails without harm when there is no such console or one is already there.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok() {
        return false;
    }
    // SAFETY: takes only a number, and the handle is not used.
    let output = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if output.is_ok_and(|handle| !handle.is_invalid()) {
        return false;
    }
    open_console();
    true
}

/// Opens a console window.
pub fn open_console() {
    // SAFETY: takes nothing. It fails without harm when there is a console already.
    let _ = unsafe { AllocConsole() };
}

/// Keeps the PC awake and at full speed while the program runs. Call on the main thread. Returns what did not work.
pub fn prepare_process() -> Vec<String> {
    let mut problems = Vec::new();
    // SAFETY: takes only flags. The state belongs to the calling thread, which lives as long as the program.
    if unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) }.0 == 0 {
        problems.push("Windows may put this PC to sleep".to_owned());
    }
    // Windows 10 refuses the timer setting, and then all of them; so try again without it.
    let speed = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    let result = forbid_throttling(speed | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION);
    if let Err(error) = result.or_else(|_| forbid_throttling(speed)) {
        problems.push(format!("Windows may slow this program down: {error}"));
    }
    problems
}

/// For work beside the sound, like the MCP server: a copy of this program that sends or plays goes first.
pub fn yield_to_sound() {
    // SAFETY: takes the handle of this process, which needs no closing, and a number. It fails without harm.
    let _ = unsafe { SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS) };
}

/// A click into a console window stops a program until a key is pressed, unless this is called.
pub fn ignore_clicks_into_console() {
    // SAFETY: `mode` is valid during the calls, and a wrong handle only makes them fail.
    unsafe {
        let mut mode = CONSOLE_MODE::default();
        if let Ok(console) = GetStdHandle(STD_INPUT_HANDLE)
            && GetConsoleMode(console, &mut mode).is_ok()
        {
            let _ = SetConsoleMode(console, (mode & !ENABLE_QUICK_EDIT_MODE) | ENABLE_EXTENDED_FLAGS);
        }
    }
}

fn forbid_throttling(kinds: u32) -> windows::core::Result<()> {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: kinds,
        StateMask: 0,
    };
    // SAFETY: `state` has the type that this class of information needs, lives during the call, and its size is given.
    unsafe {
        let size = size_of_val(&state) as u32;
        SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, (&raw const state).cast(), size)
    }
}

/// Priority for sound, for the present thread, until it is dropped.
pub struct SoundPriority(HANDLE);

impl SoundPriority {
    pub fn new() -> windows::core::Result<Self> {
        let mut task = 0;
        // SAFETY: the name is a constant string that ends with zero, and `task` is valid during the call.
        unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) }.map(Self)
    }
}

impl Drop for SoundPriority {
    fn drop(&mut self) {
        // SAFETY: the handle came from `AvSetMmThreadCharacteristicsW` on this thread and is given back once: the type
        // cannot leave its thread, because `HANDLE` is not `Send`.
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}

/// The clock of the sound timestamps, in units of 100 ns.
fn clock() -> u64 {
    let (mut count, mut frequency) = (0i64, 0i64);
    // SAFETY: both pointers are valid during the calls. They cannot fail since Windows XP.
    unsafe {
        let _ = QueryPerformanceCounter(&mut count);
        let _ = QueryPerformanceFrequency(&mut frequency);
    }
    (count as i128 * 10_000_000 / i128::from(frequency.max(1))) as u64
}

/// Names and permanent identities of the sound outputs. Outputs that do not tell them are left out.
pub fn outputs() -> Result<Vec<(String, String)>> {
    initialize_mta().ok()?;
    let mut outputs = Vec::new();
    for device in &DeviceEnumerator::new()?.get_device_collection(Direction::Render)? {
        let Ok(device) = device else { continue };
        if let (Ok(name), Ok(id)) = (device.get_friendlyname(), device.get_id()) {
            outputs.push((name, id));
        }
    }
    Ok(outputs)
}

pub(crate) fn milliseconds(frames: u32, format: &WaveFormat) -> f64 {
    f64::from(frames) * 1000.0 / f64::from(format.get_samplespersec().max(1))
}

/// Block size of a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    /// What Windows uses normally.
    Normal,
    /// The smallest that the driver allows.
    Smallest,
}

pub(crate) fn open(id: &str) -> Result<(AudioClient, WaveFormat)> {
    let client = DeviceEnumerator::new()?.get_device(id)?.get_iaudioclient()?;
    let format = client.get_mixformat()?;
    Ok((client, format))
}

struct Playback {
    block: f64,
    buffer: f64,
    wait: Values,
    delay: Values,
    /// Wake-ups that found the buffer empty: a dropout.
    empty: u32,
    timeouts: u32,
}

/// Plays silence until `stop` is set. Tells when it runs.
fn play_silence(id: &str, block: Block, stop: &AtomicBool, running: &mpsc::Sender<()>) -> Result<Playback> {
    initialize_mta().ok()?;
    let _priority = SoundPriority::new();
    let (mut client, format) = open(id)?;
    match block {
        Block::Smallest => {
            let period = client.get_shared_mode_engine_period(&format)?;
            client.initialize_shared_audio_stream(&format, TimingMode::Events, period.min)?;
        }
        Block::Normal => {
            let (normal, _) = client.get_device_period()?;
            let mode = StreamMode::EventsShared { autoconvert: false, buffer_duration_hns: normal };
            client.initialize_client(&format, Direction::Render, mode, None)?;
        }
    }
    let ready = client.set_get_eventhandle()?;
    let buffer = client.get_buffer_size()?;
    let render = client.get_audiorenderclient()?;
    let position_clock = client.get_audioclock()?;
    let frequency = position_clock.get_frequency()?.max(1) as f64;
    let frame_bytes = format.get_blockalign() as usize;
    let silence = vec![0u8; buffer as usize * frame_bytes];
    let block = match client.get_current_shared_mode_engine_period() {
        Ok((_, frames)) => milliseconds(frames, &format),
        Err(_) => client.get_device_period()?.0 as f64 / 1e4,
    };
    let mut result = Playback {
        block,
        buffer: milliseconds(buffer, &format),
        wait: Values::default(),
        delay: Values::default(),
        empty: 0,
        timeouts: 0,
    };
    render.write_to_device(&silence, None)?;
    let mut written = u64::from(buffer);
    client.start_stream()?;
    let _ = running.send(());
    let start = Instant::now();
    let mut last = start;
    while !stop.load(Ordering::Relaxed) {
        if ready.wait_for_event(200).is_err() {
            result.timeouts += 1;
            if result.timeouts > 20 {
                return Err("the output does not ask for sound".into());
            }
            continue;
        }
        let now = Instant::now();
        let free = client.get_available_space_in_frames()?;
        render.write_to_device(&silence[..free as usize * frame_bytes], None)?;
        written += u64::from(free);
        // The start is not typical.
        if start.elapsed() > Duration::from_millis(500) {
            result.wait.add((now - last).as_secs_f64() * 1000.0);
            result.empty += u32::from(free >= buffer);
            // The position may be old: it was right at the time `at`.
            let (position, at) = position_clock.get_position()?;
            let age = if at == 0 { 0.0 } else { (clock() as f64 - at as f64).max(0.0) / 1e4 };
            let played = position as f64 / frequency * 1000.0 + age;
            result.delay.add(written as f64 * 1000.0 / f64::from(format.get_samplespersec()) - played);
        }
        last = now;
    }
    client.stop_stream()?;
    Ok(result)
}

#[derive(Default)]
struct Capture {
    /// Block of the Windows sound engine, if it tells.
    engine_block: Option<f64>,
    packets: u32,
    block: Values,
    wait: Values,
    /// Age of the first sample of a packet when it was read.
    age: Values,
    silent: u32,
    gaps: u32,
    timeouts: u32,
    empty_events: u32,
}

/// Captures what an output plays, for the given time.
/// Measures for some time, or until `stop` is set.
fn capture(id: &str, time: Duration, stop: &AtomicBool) -> Result<Capture> {
    initialize_mta().ok()?;
    let _priority = SoundPriority::new();
    let (mut client, format) = open(id)?;
    let (normal, _) = client.get_device_period()?;
    let mode = StreamMode::EventsShared { autoconvert: false, buffer_duration_hns: normal };
    client.initialize_client(&format, Direction::Capture, mode, None)?;
    let ready = client.set_get_eventhandle()?;
    let reader = client.get_audiocaptureclient()?;
    // One second: more than any packet.
    let mut data = vec![0u8; (format.get_samplespersec() * format.get_blockalign()) as usize];
    let mut result = Capture::default();
    client.start_stream()?;
    result.engine_block =
        client.get_current_shared_mode_engine_period().ok().map(|(_, frames)| milliseconds(frames, &format));
    let start = Instant::now();
    let mut last = start;
    while start.elapsed() < time && !stop.load(Ordering::Relaxed) {
        if ready.wait_for_event(100).is_err() {
            result.timeouts += 1;
        }
        let mut read_any = false;
        while reader.get_next_packet_size()?.is_some_and(|frames| frames > 0) {
            let (frames, info) = reader.read_from_device(&mut data)?;
            if frames == 0 {
                break;
            }
            let (now, now_clock) = (Instant::now(), clock());
            // The start is not typical.
            if start.elapsed() > Duration::from_millis(500) {
                result.packets += 1;
                result.block.add(milliseconds(frames, &format));
                if !read_any {
                    result.wait.add((now - last).as_secs_f64() * 1000.0);
                }
                result.silent += u32::from(info.flags.silent);
                result.gaps += u32::from(info.flags.data_discontinuity);
                if !info.flags.timestamp_error && info.timestamp != 0 {
                    result.age.add((now_clock as f64 - info.timestamp as f64) / 1e4);
                }
            }
            read_any = true;
            last = now;
        }
        result.empty_events += u32::from(!read_any);
    }
    client.stop_stream()?;
    Ok(result)
}

/// Plays silence on its own thread while `work` runs.
fn with_silence<T>(id: &str, block: Block, work: impl FnOnce() -> T) -> Result<(T, Playback)> {
    let stop = AtomicBool::new(false);
    let (tell, running) = mpsc::channel();
    std::thread::scope(|scope| {
        let playback = scope.spawn(|| play_silence(id, block, &stop, &{ tell }));
        // An error ends the thread and closes the channel, so this cannot wait for long.
        let started = running.recv_timeout(Duration::from_secs(10)).is_ok();
        let done = started.then(work);
        stop.store(true, Ordering::Relaxed);
        let playback = playback.join().map_err(|_| "the playback thread failed")??;
        Ok((done.ok_or("the output did not start")?, playback))
    })
}

/// Name and permanent identity of an output, by its number in the list from 1. None is the standard output.
pub fn find_output(number: Option<usize>) -> Result<(String, String)> {
    initialize_mta().ok()?;
    if let Some(number) = number {
        let index = number.checked_sub(1).ok_or("the first output has number 1")?;
        return outputs()?.into_iter().nth(index).ok_or_else(|| format!("there is no output number {number}").into());
    }
    let device = DeviceEnumerator::new()?.get_default_device(Direction::Render)?;
    Ok((device.get_friendlyname()?, device.get_id()?))
}

/// Measures an output and writes the result with `tell`, until the end or until `stop` is set. None is the standard
/// output.
pub fn check(id: Option<String>, time: Duration, stop: &AtomicBool, tell: &mut dyn FnMut(&str)) -> Result<()> {
    tell(&format!("Sound check, version {}. It plays only silence", env!("CARGO_PKG_VERSION")));
    let result = check_device(id, time, stop, tell);
    if let Err(error) = &result {
        tell(&format!("The check stopped: {error}"));
    }
    tell("End of the sound check");
    result
}

fn check_device(id: Option<String>, time: Duration, stop: &AtomicBool, tell: &mut dyn FnMut(&str)) -> Result<()> {
    initialize_mta().ok()?;
    let id = match id {
        Some(id) => id,
        None => find_output(None).map_err(|error| format!("no sound output found ({error})"))?.1,
    };
    tell(&format!("Output: {}", DeviceEnumerator::new()?.get_device(&id)?.get_friendlyname()?));
    match SoundPriority::new() {
        Ok(_) => tell("Priority for sound: yes"),
        Err(error) => tell(&format!("Priority for sound: no ({error})")),
    }
    let (client, format) = open(&id)?;
    tell(&format!(
        "Format: {} Hz, {} channels, {} bits",
        format.get_samplespersec(),
        format.get_nchannels(),
        format.get_bitspersample()
    ));
    let (normal, least) = client.get_device_period()?;
    tell(&format!("Block of the driver: normal {:.2} ms, least {:.2} ms", normal as f64 / 1e4, least as f64 / 1e4));
    match client.get_shared_mode_engine_period(&format) {
        Ok(period) => tell(&format!(
            "Shared blocks: normal {:.2} ms, smallest {:.2} ms, largest {:.2} ms",
            milliseconds(period.default, &format),
            milliseconds(period.min, &format),
            milliseconds(period.max, &format)
        )),
        Err(error) => tell(&format!("Small shared blocks: not possible ({error})")),
    }
    drop(client);

    // The smallest blocks come last, in case they have an effect that stays for a while.
    tell("CAPTURE of this output, nothing else open");
    tell_capture(capture(&id, time, stop), tell);
    let wait = || {
        let start = Instant::now();
        while start.elapsed() < time && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    for (name, block) in [("normal", Block::Normal), ("smallest", Block::Smallest)] {
        if stop.load(Ordering::Relaxed) {
            return Err("ended early".into());
        }
        tell(&format!("PLAYBACK, {name} blocks"));
        match with_silence(&id, block, wait) {
            Ok(((), playback)) => tell_playback(&playback, tell),
            Err(error) => tell(&format!("  does not work: {error}")),
        }
        tell(&format!("CAPTURE of this output, while it plays silence in {name} blocks"));
        // The capture has its own thread too, as in the real program.
        let work = || std::thread::scope(|scope| scope.spawn(|| capture(&id, time, stop)).join());
        match with_silence(&id, block, work) {
            Ok((captured, playback)) => {
                tell_capture(captured.unwrap_or_else(|_| Err("the capture thread failed".into())), tell);
                tell(&format!("  playback meanwhile: block {:.2} ms, empty {} times", playback.block, playback.empty));
            }
            Err(error) => tell(&format!("  does not work: {error}")),
        }
    }
    Ok(())
}

fn tell_playback(playback: &Playback, tell: &mut dyn FnMut(&str)) {
    tell(&format!("  block {:.2} ms, buffer {:.2} ms", playback.block, playback.buffer));
    tell(&format!("  time between blocks: {}", playback.wait));
    tell(&format!("  delay to the output: {}", playback.delay));
    tell(&format!("  buffer empty {} times, no answer {} times", playback.empty, playback.timeouts));
}

fn tell_capture(captured: Result<Capture>, tell: &mut dyn FnMut(&str)) {
    let captured = match captured {
        Ok(captured) => captured,
        Err(error) => return tell(&format!("  does not work: {error}")),
    };
    tell(&format!(
        "  {} packets, {} silent, {} gaps, {} waits without answer, {} empty answers",
        captured.packets, captured.silent, captured.gaps, captured.timeouts, captured.empty_events
    ));
    if let Some(block) = captured.engine_block {
        tell(&format!("  block of the Windows sound engine: {block:.2} ms"));
    }
    if !captured.block.is_empty() {
        tell(&format!("  packet length: {}", captured.block));
        tell(&format!("  time between packets: {}", captured.wait));
        tell(&format!("  age when read: {}", captured.age));
    }
}
