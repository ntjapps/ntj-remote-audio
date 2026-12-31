# Handover

## Goal

Sound from ProPresenter reaches the sound PC over NDI audio today, and it drops out. Replace that path with a small Rust program:
audio only, directly from the sending PC to one receiving PC, no server, low delay, very low bandwidth. Windows first, then macOS and Linux.

## State

Steps 1 to 3 are done, step 4 is written but not proven on a real sound device. The design, the owner's answers and the research are in [design.md](design.md).

| File | Content |
|---|---|
| `src/packet.rs` | Packet format, building and checking packets, repeats |
| `src/receiver.rs` | Jitter buffer, hiding of missing sound, link state, counters |
| `src/drift.rs`, `src/resample.rs` | Clock correction |
| `src/sender.rs` | Cuts sound into frames, Opus, packets |
| `src/codec.rs` | Decoding: Opus and uncompressed |
| `src/network.rs` | UDP, threads, dropouts with their cause, state of the other PC |
| `src/report.rs` | What the receiver tells the sender |
| `src/device.rs` | Around sound devices, for every system: channels, output buffer level, silence when no sound comes, status values |
| `src/windows_sound.rs` | Windows: playback, and capture of what an output plays; opens a lost device again |
| `src/windows.rs` | Windows: process settings, and the check that measures the sound devices |
| `src/session.rs` | Runs a whole job on its own threads; status and log for window and command line |
| `src/mcp.rs`, `src/mcp/` | Read-only MCP server (`ntj-remote-audio mcp`): messages, settings and simulation for an AI assistant |
| `src/simulation.rs` | Simulated sender, network and sound devices, for the tests and the MCP server |
| `src/settings.rs` | What the window remembers |
| `src/window.rs` | The window (`eframe`); OpenGL first, Direct3D on Windows if that fails |
| `src/main.rs` | Start; command line, and a text menu if no window opens; `--tone` and `--simulate` work without sound devices |
| `tests/simulation.rs` | With the simulation: loss, jitter, stalls, clock drift, delay |
| `tests/mcp.rs` | The MCP server as a program, over its standard input and output |
| `tests/network.rs` | Both sides over real UDP on one machine |
| `tests/no_allocation.rs` | The receiver never allocates |

Without arguments the program opens the window; `--help` lists the commands. Without sound devices (also under "Tests" in the window):
`receive --simulate` and `send ADDRESS --tone 440`; this measures the tone and plays nothing.
Full events of four hours, about a minute: `cargo test --release -- --ignored`.

`mcp` is a command of the same program, not a second one: the pipes that an MCP client gives reach also a program with a window. It is
handled before anything that touches the console or the power settings. Tried with a `x86_64-pc-windows-gnu` build under Wine, not yet on
Windows. The tools must stay read-only; new message texts that they count are in `src/mcp/text.rs`.

`build.yml` makes the Windows program as an artifact.

## CircleCI

`.circleci/config.yml` runs the Windows job of `build.yml` on CircleCI, as a second option: the main run stays on GitHub Actions.
It does the format check, clippy, the tests and the release build, starts the program as `build.yml` does, and keeps it as a job
artifact. There is no Linux or macOS job, and nothing is released. It runs on Windows Server 2025, as `build.yml` does. Never run yet.
There is no `codemagic.yaml` either, as there is no macOS build yet.

Manual only, because it costs credits: a push or a run without a parameter starts no job. Start it in the CircleCI web app: the
project > Trigger Pipeline > choose the branch > parameter `target` = `windows`. A tag is started through the CircleCI API.
About 800 credits a run (20 minutes at 40, estimated, not measured); the Free plan has 30,000 a month for all projects.

## Known and not known

- **The NDI dropouts come from the network** (owner's test): clean on the same PC, dropouts on another PC. NDI itself floods the network with a
  picture that nobody uses. Switch it off when this program takes over.
- Target: 20 to 30 ms. About 10 ms is not realistic with normal Windows sound; see the design. Not known: the smallest loopback block on the real PC.
- Tested under Wine with a virtual sound card: playback works, and the capture code gave a clean tone when it read an input instead of an
  output (Wine cannot capture an output). Playback had a gap about every 20 s there, with any buffer size; probably Wine, not proven.
  When the sound system was stopped and started again, both sides told it and came back alone.
  **Never tested: real Windows devices, capture of an output, small blocks.**
- The window: when it failed on purpose, the sound went on in a console. But it is one process: a crash inside a graphics driver would stop
  the sound too. Not seen; a separate process for the sound would prevent it.
- Repeats cover short losses. No program can cover a network that stays full.

## Order of work

1. ~~Questions and `docs/design.md`.~~
2. ~~Packet format, jitter buffer and drift correction, tested by simulation.~~
3. ~~Opus, then a command line sender and receiver with a test tone. Log every dropout with its cause, outside the audio callback.~~
4. Windows capture and playback, including devices that disappear and come back. Written; the owner now tries it on both PCs
   and measures the devices ("Tests" in the window), and sends back `ntj-remote-audio-log.txt` from both.
5. Trial on the real PCs for the length of a full event, next to the present setup.
6. ~~A native Rust window.~~ Done before the trial, as the owner asked. Tried by mouse under Wine; it opens on the Windows build machine. Left: the user's guide with pictures,
   start together with Windows, a release with a zip.
7. macOS and Linux sound devices.

A cloud session runs on Linux: it cannot test Windows sound devices. Say so, use simulated devices, and leave real tests to the owner.

## Next prompt for the cloud session

> Read CLAUDE.md, docs/handover.md and docs/design.md. Work on a branch from `dev`. The owner sends the log files of step 4: find what is wrong, fix it.
