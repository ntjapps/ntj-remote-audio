# Handover

## Goal

Sound from ProPresenter reaches the sound PC over NDI audio today, and it drops out. Replace that path with a small Rust program:
audio only, directly from the sending PC to one receiving PC, no server, low delay, very low bandwidth. Windows first, then macOS and Linux.

## State

Steps 1 to 3 are done. The design, the owner's answers and the research are in [design.md](design.md).

| File | Content |
|---|---|
| `src/packet.rs` | Packet format, building and checking packets, repeats |
| `src/receiver.rs` | Jitter buffer, hiding of missing sound, link state, counters |
| `src/drift.rs`, `src/resample.rs` | Clock correction |
| `src/sender.rs` | Cuts sound into frames, Opus, packets |
| `src/codec.rs` | Decoding: Opus and uncompressed |
| `src/network.rs` | UDP, threads, dropouts with their cause, state of the other PC |
| `src/report.rs` | What the receiver tells the sender |
| `src/windows.rs` | Windows: process settings, and the check that measures the sound devices |
| `src/main.rs` | Menu and command line for tests, with a tone and a simulated sound device |
| `tests/simulation.rs` | Simulated sender, network and sound devices: loss, jitter, stalls, clock drift, delay |
| `tests/network.rs` | Both sides over real UDP on one machine |
| `tests/no_allocation.rs` | The receiver never allocates |

The program plays and captures no sound yet, and has no window. Try it on two PCs: `receive` on one, `send ADDRESS` on the other. It measures the tone and plays nothing.
Full events of four hours, about a minute: `cargo test --release -- --ignored`.

`build.yml` makes the Windows program as an artifact.

## Known and not known

- **The NDI dropouts come from the network** (owner's test): clean on the same PC, dropouts on another PC. NDI itself floods the network with a
  picture that nobody uses. Switch it off when this program takes over.
- Target: 20 to 30 ms. About 10 ms is not realistic with normal Windows sound; see the design. Not known: the smallest loopback block on the real PC.
- Repeats cover short losses. No program can cover a network that stays full.

## Order of work

1. ~~Questions and `docs/design.md`.~~
2. ~~Packet format, jitter buffer and drift correction, tested by simulation.~~
3. ~~Opus, then a command line sender and receiver with a test tone. Log every dropout with its cause, outside the audio callback.~~
4. Windows capture and playback, including devices that disappear and come back. Measure the block sizes first: the owner runs
   the test program (`check`, or 1 in the menu) on both PCs and sends back `ntj-remote-audio-test.txt`.
5. Trial on the real PCs for the length of a full event, next to the present setup.
6. A native Rust window (`egui` suggested), a zip in `build.yml`, and the user's guide in `README.md`.
7. macOS and Linux sound devices.

A cloud session runs on Linux: it cannot test Windows sound devices. Say so, use simulated devices, and leave real tests to the owner.

## Next prompt for the cloud session

> Read CLAUDE.md, docs/handover.md and docs/design.md. Work on a branch from `dev`. Do step 4.
