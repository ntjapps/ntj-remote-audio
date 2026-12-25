# Handover

## Goal

Sound from ProPresenter reaches the sound PC over NDI audio today, and it drops out. Replace that path with a small Rust program:
audio only, directly from the sending PC to one receiving PC, no server, low delay, very low bandwidth. Windows first, then macOS and Linux.

## State

Steps 1 and 2 are done. The design, the owner's answers and the research are in [design.md](design.md).

| File | Content |
|---|---|
| `src/packet.rs` | Packet format, building and checking packets, repeats |
| `src/receiver.rs` | Jitter buffer, hiding of missing sound, link state, counters |
| `src/drift.rs`, `src/resample.rs` | Clock correction |
| `src/codec.rs` | `Decoder` trait; uncompressed sound only |
| `tests/simulation.rs` | Simulated sender, network and sound devices: loss, jitter, stalls, clock drift, delay |
| `tests/no_allocation.rs` | The receiver never allocates |

No Opus, sockets, sound devices or window yet. The program itself does nothing.
Full events of four hours, about a minute: `cargo test --release -- --ignored`.

## Known and not known

- **The cause of the NDI dropouts has not been measured.** Network loss, two sound cards running at slightly different speeds, or a
  stalling sender would all explain them. This program is built for all three, except a sender PC that stalls for longer than the buffer.
- About 10 ms in total is not realistic with normal Windows sound; see the design. Not known: the smallest loopback block on the real PC.

## Order of work

1. ~~Questions and `docs/design.md`.~~
2. ~~Packet format, jitter buffer and drift correction, tested by simulation.~~
3. Opus, then a command line sender and receiver with a test tone. Log every dropout with its cause, outside the audio callback.
4. Windows capture and playback, including devices that disappear and come back. Measure the block sizes first.
5. Trial on the real PCs for the length of a full event, next to the present setup.
6. A native Rust window (`egui` suggested), a zip in `build.yml`, and the user's guide in `README.md`.
7. macOS and Linux sound devices.

A cloud session runs on Linux: it cannot test Windows sound devices. Say so, use simulated devices, and leave real tests to the owner.

## Next prompt for the cloud session

> Read CLAUDE.md, docs/handover.md and docs/design.md. Work on a branch from `dev`. Do step 3.
