//! Sends the sound of one PC straight to another on the same network, with little delay and little bandwidth.
//!
//! So far only the parts that need no sound device: packets, jitter buffer and clock correction. The design is in
//! `docs/design.md`, the order of work in `docs/handover.md`.

pub mod codec;
pub mod drift;
pub mod packet;
pub mod receiver;
pub mod resample;

/// Samples per second, everywhere in the program.
pub const SAMPLE_RATE: u32 = 48_000;
/// Stereo. Audio buffers are interleaved: left, right, left, right.
pub const CHANNELS: usize = 2;
