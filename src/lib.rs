//! Sends the sound of one PC straight to another on the same network, with little delay and little bandwidth.
//!
//! [`sender`] and [`receiver`] know nothing of sockets or sound devices. [`network`] connects them to UDP, and
//! `windows_sound` to the sound devices of Windows. The window, macOS and Linux are still missing. The design is in `docs/design.md`, the order of work in `docs/handover.md`.

pub mod codec;
pub mod device;
pub mod drift;
pub mod network;
pub mod packet;
pub mod receiver;
pub mod report;
pub mod resample;
pub mod sender;
pub mod statistics;
#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub mod windows_sound;

/// Samples per second, everywhere in the program.
pub const SAMPLE_RATE: u32 = 48_000;
/// Stereo. Audio buffers are interleaved: left, right, left, right.
pub const CHANNELS: usize = 2;
