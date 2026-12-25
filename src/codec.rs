//! Turns frames of bytes into sound. Opus comes in the next step; uncompressed sound is here for tests and comparison.

use crate::CHANNELS;
use crate::packet::{Codec, MAX_FRAME_SAMPLES};

/// The frame could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError;

/// Decodes one stream. Runs in the audio callback: `decode`, `conceal` and `reset` must not allocate, lock or panic.
pub trait Decoder {
    /// The codec that this decoder understands.
    fn codec(&self) -> Codec;
    /// Decodes a frame. `out` has exactly the length of one frame, interleaved.
    fn decode(&mut self, frame: &[u8], out: &mut [f32]) -> Result<(), DecodeError>;
    /// Fills `out` with something that hides a missing frame.
    fn conceal(&mut self, out: &mut [f32]);
    /// Forgets the previous stream.
    fn reset(&mut self);
}

/// Writes interleaved samples as 16-bit bytes. `out` needs two bytes for each sample.
pub fn encode_pcm16(samples: &[f32], out: &mut [u8]) {
    for (sample, bytes) in samples.iter().zip(out.as_chunks_mut::<2>().0) {
        *bytes = ((sample * 32767.0).round() as i16).to_be_bytes();
    }
}

/// Decoder for [`Codec::Pcm16`].
pub struct Pcm16Decoder {
    last: [f32; MAX_FRAME_SAMPLES * CHANNELS],
}

impl Pcm16Decoder {
    pub fn new() -> Self {
        Self { last: [0.0; MAX_FRAME_SAMPLES * CHANNELS] }
    }
}

impl Default for Pcm16Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder for Pcm16Decoder {
    fn codec(&self) -> Codec {
        Codec::Pcm16
    }

    fn decode(&mut self, frame: &[u8], out: &mut [f32]) -> Result<(), DecodeError> {
        if frame.len() != out.len() * 2 || out.len() > self.last.len() {
            return Err(DecodeError);
        }
        for (bytes, sample) in frame.as_chunks::<2>().0.iter().zip(out.iter_mut()) {
            *sample = f32::from(i16::from_be_bytes(*bytes)) / 32767.0;
        }
        self.last[..out.len()].copy_from_slice(out);
        Ok(())
    }

    /// Plays the last frame backwards: it starts exactly where the sound stopped, so there is no click.
    fn conceal(&mut self, out: &mut [f32]) {
        let length = out.len().min(self.last.len());
        let last = &mut self.last[..length];
        for (to, from) in out.as_chunks_mut::<CHANNELS>().0.iter_mut().zip(last.as_chunks::<CHANNELS>().0.iter().rev())
        {
            to.copy_from_slice(from);
        }
        last.copy_from_slice(&out[..length]);
    }

    fn reset(&mut self) {
        self.last.fill(0.0);
    }
}
