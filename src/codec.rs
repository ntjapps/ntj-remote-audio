//! Turns frames of bytes into sound: Opus, and uncompressed sound for tests and comparison.

use crate::CHANNELS;
use crate::packet::{Codec, MAX_FRAME_SAMPLES};

/// The frame could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError;

/// Decodes one stream. Runs in the audio callback: nothing here may allocate, lock or panic.
pub trait Decoder {
    /// Forgets the previous stream and prepares for a new one. Returns false if it does not understand the codec.
    fn start(&mut self, codec: Codec) -> bool;
    /// Decodes a frame. `out` has exactly the length of one frame, interleaved.
    fn decode(&mut self, frame: &[u8], out: &mut [f32]) -> Result<(), DecodeError>;
    /// Fills `out` with something that hides a missing frame.
    fn conceal(&mut self, out: &mut [f32]);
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
    fn start(&mut self, codec: Codec) -> bool {
        self.last.fill(0.0);
        codec == Codec::Pcm16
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
}

/// Decoder for both codecs.
pub struct SoundDecoder {
    codec: Codec,
    pcm16: Pcm16Decoder,
    opus: opusic_c::Decoder,
}

impl SoundDecoder {
    /// Returns `None` if there is not enough memory.
    pub fn new() -> Option<Self> {
        let opus = opusic_c::Decoder::new(opusic_c::Channels::Stereo, opusic_c::SampleRate::Hz48000).ok()?;
        Some(Self { codec: Codec::Opus, pcm16: Pcm16Decoder::new(), opus })
    }

    fn opus(&mut self, frame: &[u8], out: &mut [f32]) -> Result<(), DecodeError> {
        match self.opus.decode_float_to_slice(frame, out, false) {
            Ok(samples) if samples * CHANNELS == out.len() => Ok(()),
            _ => Err(DecodeError),
        }
    }
}

impl Decoder for SoundDecoder {
    fn start(&mut self, codec: Codec) -> bool {
        self.codec = codec;
        match codec {
            Codec::Pcm16 => self.pcm16.start(codec),
            Codec::Opus => self.opus.reset().is_ok(),
        }
    }

    fn decode(&mut self, frame: &[u8], out: &mut [f32]) -> Result<(), DecodeError> {
        match self.codec {
            Codec::Pcm16 => self.pcm16.decode(frame, out),
            Codec::Opus if frame.is_empty() => Err(DecodeError),
            Codec::Opus => self.opus(frame, out),
        }
    }

    fn conceal(&mut self, out: &mut [f32]) {
        match self.codec {
            Codec::Pcm16 => self.pcm16.conceal(out),
            // Opus hides a missing frame itself when it gets no data.
            Codec::Opus => {
                if self.opus(&[], out).is_err() {
                    out.fill(0.0);
                }
            }
        }
    }
}
