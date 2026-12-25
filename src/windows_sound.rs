//! Plays to and captures from the sound devices of Windows, on threads of their own.
//!
//! When a device disappears or fails, the same device is opened again and again. Another one is never chosen silently.

use crate::device::{Source, SourceStatus, from_stereo, to_stereo};
use crate::network::Player;
use crate::windows::{Result, SoundPriority, milliseconds, open};
use crate::{CHANNELS, SAMPLE_RATE};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wasapi::{AudioClient, Direction, SampleType, StreamMode, TimingMode, WaveFormat, initialize_mta};

/// Pause before a device is opened again.
const RETRY: Duration = Duration::from_millis(500);
/// Sound kept in the output beyond one block (3 ms), for wake-ups that come late.
const RESERVE: u32 = SAMPLE_RATE * 3 / 1000;
/// At most one message about empty buffers in this time.
const TELL_EMPTY_EVERY: Duration = Duration::from_secs(10);
/// So many empty buffers in one minute are too many.
const MANY_EMPTY: u32 = 5;
/// The device must answer within this time.
const ANSWER_MS: u32 = 200;
/// The buffer for capture (200 ms). It does not add delay: all sound is read at once.
const CAPTURE_BUFFER_HNS: i64 = 2_000_000;

/// News of a device, for the log.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// The device runs, with blocks of so many milliseconds.
    Opened { block_ms: f64 },
    /// It failed. It will be tried again.
    Failed(String),
    /// The output had no sound left, so there was an audible gap. The number of times since it was opened.
    RanEmpty(u32),
    /// It could not keep up with small blocks and changes to normal ones.
    SmallBlocksFailed,
}

/// Format of a stream of our own.
struct Opened {
    client: AudioClient,
    format: WaveFormat,
    block: u32,
}

/// True if the format of the device can be used as it is.
fn usable(format: &WaveFormat) -> bool {
    format.get_samplespersec() == SAMPLE_RATE
        && format.get_bitspersample() == 32
        && matches!(format.get_subformat(), Ok(SampleType::Float))
}

fn stereo() -> WaveFormat {
    WaveFormat::new(32, 32, SampleType::Float, SAMPLE_RATE as usize, CHANNELS, None)
}

/// Opens an output for playing, with small blocks if wanted and possible.
fn open_output(id: &str, small: bool) -> Result<Opened> {
    if small && let Ok(opened) = open_small_output(id) {
        return Ok(opened);
    }
    let (mut client, format) = open(id)?;
    let (normal, _) = client.get_device_period()?;
    // Windows converts what the device cannot take as it is.
    let convert = !usable(&format);
    let format = if convert { stereo() } else { format };
    let mode = StreamMode::EventsShared { autoconvert: convert, buffer_duration_hns: normal };
    client.initialize_client(&format, Direction::Render, mode, None)?;
    let block = (normal * i64::from(SAMPLE_RATE) / 10_000_000).clamp(1, 48_000) as u32;
    Ok(Opened { client, format, block })
}

fn open_small_output(id: &str) -> Result<Opened> {
    let (mut client, format) = open(id)?;
    if !usable(&format) {
        return Err("only with a device at 48000 Hz".into());
    }
    let period = client.get_shared_mode_engine_period(&format)?;
    client.initialize_shared_audio_stream(&format, TimingMode::Events, period.min)?;
    Ok(Opened { client, format, block: period.min })
}

/// Plays on its own thread until `stop` is set.
pub fn play(
    id: String,
    small: bool,
    mut player: Player,
    stop: Arc<AtomicBool>,
    news: mpsc::Sender<News>,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("output".into()).spawn(move || {
        let _ = initialize_mta();
        let _priority = SoundPriority::new();
        let mut small = small;
        while !stop.load(Ordering::Relaxed) {
            match play_device(&id, small, &mut player, &stop, &news) {
                Ok(Ended::Stopped) => break,
                Ok(Ended::TooSlow) => {
                    small = false;
                    let _ = news.send(News::SmallBlocksFailed);
                }
                Err(error) => {
                    let _ = news.send(News::Failed(error.to_string()));
                    std::thread::sleep(RETRY);
                }
            }
        }
    })
}

enum Ended {
    Stopped,
    TooSlow,
}

fn play_device(
    id: &str,
    small: bool,
    player: &mut Player,
    stop: &AtomicBool,
    news: &mpsc::Sender<News>,
) -> Result<Ended> {
    let Opened { client, format, block } = open_output(id, small)?;
    let ready = client.set_get_eventhandle()?;
    let buffer = client.get_buffer_size()?;
    let render = client.get_audiorenderclient()?;
    let channels = usize::from(format.get_nchannels());
    let frame_bytes = format.get_blockalign() as usize;
    let mut sound = vec![0.0f32; buffer as usize * CHANNELS];
    let mut bytes = vec![0u8; buffer as usize * frame_bytes];
    // Less than the whole buffer, which is often two blocks and more: every sample in it is delay.
    let mut wanted = (block + RESERVE).min(buffer);
    // Starts with silence, so that the first blocks do not hurry.
    render.write_to_device(&bytes[..wanted as usize * frame_bytes], None)?;
    client.start_stream()?;
    let _ = news.send(News::Opened { block_ms: milliseconds(block, &format) });
    let (mut empty, mut minute) = (0, Instant::now());
    let (mut all_empty, mut told_empty) = (0, 0);
    let mut next_tell = Instant::now();
    let mut no_answer = 0;
    let mut last = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if ready.wait_for_event(ANSWER_MS).is_err() {
            no_answer += 1;
            // Tells an error of the device, if it has one.
            client.get_current_padding()?;
            if no_answer >= 3 {
                return Err("the output does not ask for sound".into());
            }
            continue;
        }
        no_answer = 0;
        let waiting = client.get_current_padding()?;
        let since_last = last.elapsed().as_secs_f64() * f64::from(SAMPLE_RATE);
        last = Instant::now();
        // If the buffer holds only one block, it is always empty here; then only the time tells.
        if waiting == 0 && (wanted > block || since_last > 1.5 * f64::from(block)) {
            // Woken too late. Keep more from now on; the receiver never lowers its delay again either.
            empty += 1;
            all_empty += 1;
            wanted = (wanted + block / 2).min(buffer);
            if minute.elapsed() > Duration::from_secs(60) {
                (empty, minute) = (1, Instant::now());
            }
            if small && block < SAMPLE_RATE / 100 && wanted == buffer && empty >= MANY_EMPTY {
                return Ok(Ended::TooSlow);
            }
        }
        if all_empty > told_empty && Instant::now() >= next_tell {
            let _ = news.send(News::RanEmpty(all_empty));
            told_empty = all_empty;
            next_tell = Instant::now() + TELL_EMPTY_EVERY;
        }
        let frames = wanted.saturating_sub(waiting) as usize;
        if frames == 0 {
            continue;
        }
        let sound = &mut sound[..frames * CHANNELS];
        let bytes = &mut bytes[..frames * frame_bytes];
        player.fill(sound);
        from_stereo(sound, channels, bytes);
        render.write_to_device(bytes, None)?;
    }
    client.stop_stream()?;
    Ok(Ended::Stopped)
}

/// Captures what an output plays, on its own thread, until `status.stop` is set. Sends silence when there is none.
///
/// A silent stream stays open on the output, because some devices give no loopback sound while nothing plays. With
/// `small` it asks for small blocks, which may shorten the delay but changes the blocks of all programs on that output.
pub fn send<S: FnMut(&[u8]) + Send + 'static>(
    id: String,
    small: bool,
    mut source: Source<S>,
    status: Arc<SourceStatus>,
    news: mpsc::Sender<News>,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("input".into()).spawn(move || {
        let _ = initialize_mta();
        let _priority = SoundPriority::new();
        while !status.stop.load(Ordering::Relaxed) {
            let result = capture_device(&id, small, &mut source, &status, &news);
            status.open.store(false, Ordering::Relaxed);
            let Err(error) = result else { break };
            let _ = news.send(News::Failed(error.to_string()));
            let failed = Instant::now();
            while failed.elapsed() < RETRY && !status.stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(10));
                source.idle(Instant::now(), false);
            }
        }
    })
}

fn capture_device<S: FnMut(&[u8])>(
    id: &str,
    small: bool,
    source: &mut Source<S>,
    status: &SourceStatus,
    news: &mpsc::Sender<News>,
) -> Result<()> {
    let _silence = Silence::start(id.to_owned(), small)?;
    let (mut client, format) = open(id)?;
    let convert = !usable(&format);
    let format = if convert { stereo() } else { format };
    let mode = StreamMode::EventsShared { autoconvert: convert, buffer_duration_hns: CAPTURE_BUFFER_HNS };
    client
        .initialize_client(&format, Direction::Capture, mode, None)
        .map_err(|error| format!("{error}. Setting this output to 48000 Hz in the Windows sound settings may help"))?;
    let ready = client.set_get_eventhandle()?;
    let reader = client.get_audiocaptureclient()?;
    let channels = usize::from(format.get_nchannels());
    let mut bytes = vec![0u8; SAMPLE_RATE as usize * format.get_blockalign() as usize];
    let mut sound = Vec::with_capacity(SAMPLE_RATE as usize * CHANNELS);
    client.start_stream()?;
    let (block, _) = client.get_device_period()?;
    let _ = news.send(News::Opened { block_ms: block as f64 / 1e4 });
    status.open.store(true, Ordering::Relaxed);
    let mut expected = None;
    let mut last = Instant::now();
    while !status.stop.load(Ordering::Relaxed) {
        // Short, so that silence follows quickly when nothing comes.
        let _ = ready.wait_for_event(10);
        let mut any = false;
        // Also reports when the device has gone.
        while reader.get_next_packet_size()?.is_some_and(|frames| frames > 0) {
            let (frames, info) = reader.read_from_device(&mut bytes)?;
            if frames == 0 {
                break;
            }
            let now = Instant::now();
            // Positions count samples of the device, so they fit only without conversion.
            if info.flags.data_discontinuity
                && !convert
                && let Some(expected) = expected
            {
                let lost = info.index.saturating_sub(expected);
                if (1..=u64::from(SAMPLE_RATE)).contains(&lost) {
                    status.gaps.fetch_add(1, Ordering::Relaxed);
                    source.gap(lost);
                }
            }
            expected = Some(info.index + u64::from(frames));
            let used = frames as usize * format.get_blockalign() as usize;
            status.add_peak(to_stereo(&bytes[..used], channels, &mut sound));
            source.sound(&sound, now);
            if !any {
                status.add_late(now - last);
                last = now;
            }
            any = true;
        }
        if !any {
            source.idle(Instant::now(), true);
        }
    }
    client.stop_stream()?;
    Ok(())
}

/// Plays silence on an output, on its own thread, until it is dropped.
struct Silence {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Silence {
    fn start(id: String, small: bool) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tell, started) = mpsc::channel();
        let thread = std::thread::Builder::new().name("silence".into()).spawn({
            let stop = stop.clone();
            move || {
                let _ = initialize_mta();
                let _priority = SoundPriority::new();
                // If it fails later, the device fails too, and the capture notices.
                let _ = tell.send(play_silence(&id, small, &stop, &tell).err());
            }
        })?;
        let silence = Self { stop, thread: Some(thread) };
        match started.recv_timeout(Duration::from_secs(10)) {
            Ok(None) => Ok(silence),
            Ok(Some(error)) => Err(error),
            Err(_) => Err("the output did not start".into()),
        }
    }
}

type Started = mpsc::Sender<Option<Box<dyn std::error::Error + Send + Sync>>>;

fn play_silence(id: &str, small: bool, stop: &AtomicBool, started: &Started) -> Result<()> {
    let Opened { client, format, .. } = open_output(id, small)?;
    let ready = client.set_get_eventhandle()?;
    let render = client.get_audiorenderclient()?;
    let silence = vec![0u8; client.get_buffer_size()? as usize * format.get_blockalign() as usize];
    render.write_to_device(&silence, None)?;
    client.start_stream()?;
    let _ = started.send(None);
    while !stop.load(Ordering::Relaxed) {
        let _ = ready.wait_for_event(ANSWER_MS);
        let free = client.get_available_space_in_frames()? as usize * format.get_blockalign() as usize;
        render.write_to_device(&silence[..free.min(silence.len())], None)?;
    }
    client.stop_stream()?;
    Ok(())
}

impl Drop for Silence {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
