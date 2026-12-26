//! The sending side: cuts sound into frames, encodes them and builds the packets.

use crate::packet::{
    Codec, FRAME_HEADER_BYTES, HEADER_BYTES, MAX_FRAME_BYTES, MAX_FRAME_SAMPLES, MAX_PACKET_BYTES, Packetizer,
};
use crate::{CHANNELS, SAMPLE_RATE};
use std::fmt;

/// How to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub codec: Codec,
    /// Bits per second, for Opus. The repeats come on top.
    pub bit_rate: u32,
    /// Samples per channel in each frame: 120, 240 or 480.
    pub frame_samples: u16,
    /// Which earlier frames each packet repeats; 1 is the one just before. The second one is for a flooded network, which
    /// drops all packets of a 10 ms block together. The receiver adds the delay for it only when it needs it.
    pub repeats: &'static [u8],
}

impl Default for Settings {
    fn default() -> Self {
        Self { codec: Codec::Opus, bit_rate: 192_000, frame_samples: 120, repeats: &[1, 4] }
    }
}

/// The settings cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsError;

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("these sound settings cannot be used")
    }
}

impl std::error::Error for SettingsError {}

/// Encodes one stream. Allocates only when created.
pub struct Sender {
    opus: Option<opusic_c::Encoder>,
    packetizer: Packetizer,
    pending: [f32; MAX_FRAME_SAMPLES * CHANNELS],
    filled: usize,
    /// Length of a frame in `pending`.
    needed: usize,
    /// Most bytes for one frame, so that the repeats always fit too.
    limit: usize,
    failed: u64,
}

impl Sender {
    /// `stream` must be a new random number for every start.
    pub fn new(settings: Settings, stream: u32) -> Result<Self, SettingsError> {
        let packetizer = Packetizer::new(settings.codec, settings.frame_samples, settings.repeats, stream, 0)
            .ok_or(SettingsError)?;
        let needed = usize::from(settings.frame_samples) * CHANNELS;
        let frames = match settings.codec {
            // Uncompressed sound leaves out repeats that do not fit.
            Codec::Pcm16 => 1,
            Codec::Opus => settings.repeats.len() + 1,
        };
        let room = (MAX_PACKET_BYTES - HEADER_BYTES) / frames - FRAME_HEADER_BYTES;
        let limit = room.min(MAX_FRAME_BYTES);
        let opus = match settings.codec {
            Codec::Pcm16 if needed * 2 > limit => return Err(SettingsError),
            Codec::Pcm16 => None,
            Codec::Opus => {
                if !(32_000..=320_000).contains(&settings.bit_rate) {
                    return Err(SettingsError);
                }
                // Longer frames at a high rate may not fit with their repeats.
                let average =
                    u64::from(settings.bit_rate) * u64::from(settings.frame_samples) / u64::from(SAMPLE_RATE) / 8;
                if average as usize * 3 / 2 > limit {
                    return Err(SettingsError);
                }
                Some(opus_encoder(settings.bit_rate).map_err(|_| SettingsError)?)
            }
        };
        Ok(Self { opus, packetizer, pending: [0.0; MAX_FRAME_SAMPLES * CHANNELS], filled: 0, needed, limit, failed: 0 })
    }

    /// Takes interleaved sound of any length and calls `send` for each packet that is ready.
    pub fn push(&mut self, sound: &[f32], flags: u8, mut send: impl FnMut(&[u8])) {
        for sample in sound {
            self.pending[self.filled] = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
            self.filled += 1;
            if self.filled < self.needed {
                continue;
            }
            self.filled = 0;
            let mut frame = [0; MAX_FRAME_BYTES];
            let sound = &self.pending[..self.needed];
            let length = match &mut self.opus {
                Some(opus) => opus.encode_float_to_slice(sound, &mut frame[..self.limit]).unwrap_or(0),
                None => {
                    crate::codec::encode_pcm16(sound, &mut frame);
                    self.needed * 2
                }
            };
            let mut packet = [0; MAX_PACKET_BYTES];
            match self.packetizer.write(&frame[..length], flags, &mut packet) {
                Ok(length) => send(&packet[..length]),
                Err(_) => {
                    self.failed += 1;
                    self.packetizer.skip();
                }
            }
        }
    }

    /// Frames that could not be encoded.
    pub fn failed(&self) -> u64 {
        self.failed
    }
}

fn opus_encoder(bit_rate: u32) -> Result<opusic_c::Encoder, opusic_c::ErrorCode> {
    use opusic_c::{Application, Bitrate, Channels, Encoder, SampleRate, Signal};
    let mut opus = Encoder::new(Channels::Stereo, SampleRate::Hz48000, Application::LowDelay)?;
    opus.set_bitrate(Bitrate::Value(bit_rate))?;
    opus.set_signal(Signal::Music)?;
    opus.set_vbr(true)?;
    opus.set_vbr_constraint(true)?;
    opus.set_complexity(10)?;
    Ok(opus)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{Decoder, SoundDecoder};
    use crate::packet::Packet;

    #[test]
    fn opus_keeps_the_sound_and_adds_two_and_a_half_milliseconds() {
        for frame_samples in [120, 240, 480] {
            let settings = Settings { frame_samples, ..Settings::default() };
            let mut sender = Sender::new(settings, 1).unwrap();
            let mut decoder = SoundDecoder::new().unwrap();
            assert!(decoder.start(Codec::Opus));
            // A mix that does not repeat soon, so that the delay is clear.
            let sound: Vec<f32> = (0..48_000)
                .flat_map(|n| {
                    let t = f64::from(n) / 48_000.0;
                    let tone = |hz: f64| (std::f64::consts::TAU * hz * t).sin();
                    let left = 0.2 * (tone(313.0) + tone(1291.0) + tone(3701.0));
                    [left as f32, (0.5 * left) as f32]
                })
                .collect();
            let (mut decoded, mut bytes) = (Vec::new(), 0);
            // Pieces that do not match the frames.
            for piece in sound.chunks(334) {
                sender.push(piece, 0, |packet| {
                    bytes += packet.len();
                    let packet = Packet::parse(packet).unwrap();
                    let mut out = vec![0.0; usize::from(frame_samples) * CHANNELS];
                    decoder.decode(packet.frames()[0].1, &mut out).unwrap();
                    decoded.extend(out);
                });
            }
            let error = |delay: usize| -> f64 {
                let pairs = sound[9600..60_000].iter().zip(&decoded[9600 + delay * CHANNELS..]);
                pairs.map(|(a, b)| f64::from(a - b).powi(2)).sum()
            };
            let best = (0..480).min_by(|a, b| error(*a).total_cmp(&error(*b))).unwrap();
            assert_eq!(best, 120, "frames of {frame_samples}");
            let power: f64 = sound[9600..60_000].iter().map(|a| f64::from(*a).powi(2)).sum();
            assert!(error(best) < power / 100.0, "frames of {frame_samples}: {}", error(best) / power);
            // One second: three times the bit rate, and the headers.
            assert!((66_000..90_000).contains(&bytes), "{bytes}");
            assert_eq!(sender.failed(), 0);
        }
    }

    #[test]
    fn survives_impossible_sound() {
        let mut sender = Sender::new(Settings::default(), 1).unwrap();
        let mut packets = 0;
        sender.push(&[f32::NAN, f32::INFINITY, -1e30, 1e30].repeat(600), 0, |_| packets += 1);
        assert_eq!((packets, sender.failed()), (10, 0));
    }

    #[test]
    fn refuses_settings_that_do_not_fit() {
        let wrong = [
            Settings { frame_samples: 100, ..Settings::default() },
            Settings { repeats: &[4, 1], ..Settings::default() },
            Settings { bit_rate: 1_000, ..Settings::default() },
            Settings { codec: Codec::Pcm16, frame_samples: 480, ..Settings::default() },
            Settings { bit_rate: 320_000, frame_samples: 480, repeats: &[1, 2, 3], ..Settings::default() },
        ];
        for settings in wrong {
            assert!(Sender::new(settings, 1).is_err(), "{settings:?}");
        }
    }
}
