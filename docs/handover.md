# Handover

## Goal

Sound from ProPresenter reaches the sound PC over NDI audio today, and it drops out. Replace that path with a small Rust program:
audio only, directly from the sending PC to one or more receiving PCs, no server, very low bandwidth.

## State

Project setup only: an empty crate, the manual build workflow and this file. No audio or network code.

## Known and not known

- The owner blames NDI's inefficient way of sending. **The cause of the dropouts has not been measured.** Network loss, two sound cards
  running at slightly different speeds, or a stalling sender would also explain them, and a lower bit rate alone cures none of these for sure.
- Not confirmed: Windows on both PCs (assumed), wired or Wi-Fi, the acceptable delay, the number of receivers, the output device.

## Proposed design (not tested; check each point before relying on it)

| Part | Proposal |
|---|---|
| Capture | WASAPI loopback of the output that ProPresenter plays to |
| Codec | Opus, 48 kHz stereo, about 96 to 128 kbit/s, short frames |
| Network | UDP, one stream per receiver; sequence number and timestamp in each packet |
| Lost packets | Repeat the previous frame in each packet; check whether Opus' own FEC helps for music before relying on it |
| Receiver | Jitter buffer, and slow resampling that follows the buffer level, so that clock differences never empty or fill it |
| Finding PCs | Automatic, with a typed address as fallback |
| Health | Show level, loss, buffer and delay on both ends; log every dropout with its cause |

## Order of work

1. Ask the owner the open questions above. Write `docs/design.md`.
2. Packet format, jitter buffer and drift correction as platform-independent code, tested against simulated loss, jitter and clock drift.
3. Opus, then a command line sender and receiver with a test tone.
4. Windows capture and playback, including devices that disappear and come back.
5. Trial on the real PCs for the length of a full event, next to the present setup.
6. A simple window, a zip in `build.yml`, and the user's guide in `README.md`.

A cloud session runs on Linux: it cannot test Windows sound devices. Say so, use simulated devices, and leave real tests to the owner.

## First prompt for the cloud session

> Read CLAUDE.md and docs/handover.md. Work on a branch from `dev`. Ask me the open questions, then do steps 1 and 2.
