# Design

One PC plays sound (for example from ProPresenter). One other PC plays the same sound into the mixer. Researched December 2026.
**Tested** means tested by simulation in this repository. Nothing here has run on real sound devices yet.

## What the owner needs

| Question | Answer |
|---|---|
| Systems | Both PCs run Windows today; the program must also work on macOS and Linux |
| Network | Cable preferred |
| Delay | As low as possible; about 10 ms or less would be great |
| Receivers | One |
| Output | Analogue output of the sound PC, into a stereo line input of the mixer |
| Window | Native Rust, no web view |

## Delay: what is possible

The sound devices decide most of the delay, not the network. Between capture and handing over to the sound device, simulated with
2.5 ms frames, one repeat, 0.3 ms network jitter and different clocks:

| Capture block | Playback block | Delay (tested) |
|---|---|---|
| 10 ms | 10 ms | about 26 ms |
| 10 ms | 2.7 ms | about 19 ms |
| 2.7 ms | 2.7 ms | about 13 ms |

Opus adds 2.5 ms, and the sound devices add their own buffers. **So 10 ms in total is not realistic with normal Windows sound.** Aim for
20 to 30 ms on Windows first, measure, then reduce. The owner agreed. The delay stays nearly constant, so the picture can be delayed to match if needed.

- Shared Windows streams run in 10 ms blocks by default. `IAudioClient3` allows smaller ones for playback if the driver does.
- Loopback cannot ask for smaller blocks: `IAudioClient3` does not accept the loopback flag. But a small period of one stream applies to all
  shared streams of that output, so a silent playback stream with a small period may shrink the loopback blocks too. **Not confirmed. Measure
  this first in step 4;** it is the largest single part.
- With losses that need the second repeat, the delay grows by about 10 ms.

## Decisions

| Part | Decision | Why |
|---|---|---|
| Capture, Windows | `wasapi` crate, loopback, event driven, with a silent playback stream open on the same output | `cpal` 0.18.2 always uses the default device period, whatever size is asked for. Events for loopback need Windows 10 1703 or later |
| Playback, Windows | `wasapi` crate or `windows` directly, `IAudioClient3`, fall back to 10 ms | Same |
| macOS, Linux | `cpal` | One interface for both. Loopback needs macOS 14.6; on Linux capture the PipeWire monitor |
| Codec | Opus, `RESTRICTED_LOWDELAY`, 2.5 ms frames, 192 kbit/s; compare with 128 by ear | Only 2.5 ms look-ahead in this mode. Short frames need more bits for the same quality |
| Uncompressed | In the packet format as a second codec | About 3.3 Mbit/s with one repeat, 2.5 ms less delay; useful for comparison on a cable |
| Lost packets | Each packet repeats two earlier frames: the previous one, and the one 10 ms before | A flooded switch drops all packets of a 10 ms capture block together, and the previous frame with them. In the simulation 23 frames were missing instead of 977. Opus' own FEC works only in its speech layer, so not for music in this mode |
| Network | UDP to one address, at most 1400 bytes, about 0.7 Mbit/s with everything | Never split by the network |
| Between threads | `rtrb` ring from the network thread to the audio callback | No locks |
| Finding PCs | `mdns-sd`, with a typed address as fallback | Common standard. Later step |
| Window | `eframe`/`egui`, see below | |

## Receiver (tested)

The audio callback owns the receiver: it takes the packets that arrived, then decodes and plays. There is no second buffer.

- **Slack** is how long before it is needed a frame arrives. It is worked out from arrival times, not from the number of buffered frames, so
  it covers the worst position of the two sound devices to each other, which slides slowly during an event.
- **Clock correction:** once per second the lowest slack is compared with a target (2.5 ms plus the first repeat). The playing speed changes by at
  most 0.1 %, which nobody hears.
- **Start:** 20 ms more than needed, which the clock correction then removes.
- **Late packets** raise the target by what was missing, 2.5 to 12.5 ms at a time, up to 25 ms. The same happens when the second repeat is needed,
  so a healthy network keeps the short delay. It is never lowered until the program restarts: a dropout is worse than delay.
- **Missing frames** are hidden and faded out within 4 frames. If nothing at all arrives, it stops, waits, and starts again at a short delay.
- **What the user sees** (`Link`): "sound" only while sound is really played. No packets, no input, silence, a stopped output
  and sound with many gaps each have their own state. The receiver reports four times per second to the sender, which shows the same.

## Sender: rules for step 4

- Windows loopback may deliver nothing while no program plays; it depends on the sound card. The silent playback stream should avoid that, but
  still wait with a timeout. The sender must then keep sending silence at the right speed, with the
  "no input" flag only if the device itself has gone, and go back to the device's clock without a jump.
- Position in the sound comes from the sequence number alone. If capture skips samples, fill them with silence.
- Loopback takes all sound of that output, also notifications. Tell the user to give ProPresenter an output of its own.

- Ignore the data of packets with the silent flag. Read all packets at each wake-up.
- When the device disappears, open the same device again and again. Do not follow the default device silently.

## Windows: more rules for step 4 (from documentation, not tested)

- Audio threads: `AvSetMmThreadCharacteristicsW` with "Pro Audio". If it fails, log it and go on.
- `SetThreadExecutionState` against sleep, and `SetProcessInformation` with `ProcessPowerThrottling` against slowing down in the background.
- Priority in the network: qWAVE (`QOSAddSocketToFlow`, voice, non-adaptive). Windows is reported to ignore `IP_TOS`. It helps only with a switch
  that has priority queues; the repeats stay necessary.
- Use `windows` 0.62, the version that `wasapi` 0.28 uses.
- Type check from Linux: `rustup target add x86_64-pc-windows-msvc`, then
  `cargo clippy --all-targets --target x86_64-pc-windows-msvc -- -D warnings`.

## Window

**`eframe`/`egui`.** Checked: active (0.38.1, December 2026), MIT or Apache-2.0 like this project, needs Rust 1.95 as we do, runs on all three systems,
pure Rust code without a second language, and well suited to live meters.

| Other option | Why not first |
|---|---|
| Slint | Good, looks more polished. Own markup language, and a licence choice (GPL, royalty-free with conditions, or paid) |
| iced | MIT. Last release a year ago; weak screen reader support reported |
| gpui, xilem, floem | Young or little documented |

Rules for the window:

- One program and one file for sender and receiver. First choice at start: "Send sound" or "Play sound". Remember it, and start again by itself.
- One large state in words and colour, level meter, and the last dropout with its time and cause. Everything else under "Details". The delay is
  not shown: the program cannot measure what the sound devices add.
- Green only while sound arrives. A test without sound devices is never green.
- The window shares a lock only with the watching thread, never with a sound thread. It may freeze or fail without stopping the sound; when it
  fails, the program goes on in a console.
- Repaint about 10 times per second, not without limit. OpenGL (`glow`) first. PCs without it, also over remote desktop, get Direct3D 12 (`wgpu`).
- Closing it while it works asks first.

## Try first, without this program

- **The cause is known** (owner's test): NDI is clean on the ProPresenter PC itself and drops out on another PC. NDI also sends the picture, which
  nobody uses here, and floods the network. **Switch the NDI output off once this program carries the sound;** otherwise the flood stays.
- Until then, a cable or switch only for these two PCs is the best protection.
- **Is the sending PC near the mixer?** Then a direct cable, or the mixer's USB audio input if it has one, needs no network and no second PC.
- **USB from the sound PC to the mixer** instead of the analogue output avoids hum and a weak signal. Whether it is also faster depends on the driver.

## Sources

[WASAPI loopback](https://learn.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording) ·
[Windows low latency audio](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/low-latency-audio) (search extract only) ·
[cpal](https://github.com/RustAudio/cpal/blob/v0.18.2/src/host/wasapi/device.rs) ·
[wasapi crate](https://github.com/HEnquist/wasapi-rs) ·
[Opus options](https://github.com/xiph/opus/blob/main/include/opus_defines.h) ·
[Opus for music](https://arxiv.org/abs/1602.04845) ·
[egui](https://github.com/emilk/egui) ·
[Slint](https://github.com/slint-ui/slint) ·
[NDI troubleshooting in ProPresenter](https://support.renewedvision.com/hc/en-us/articles/4403014667283-NDI-Troubleshooting)
