//! The packet format. All numbers are big endian.
//!
//! | Bytes | Content |
//! |---|---|
//! | 0..2 | `NA` |
//! | 2 | Version |
//! | 3 | Codec |
//! | 4 | Flags |
//! | 5 | Number of frames in this packet, 1 to [`MAX_FRAMES`] |
//! | 6..8 | Samples per channel in each frame |
//! | 8..12 | Stream number, new for every start of the sender |
//! | 12..16 | Sequence number of the newest frame; wraps around |
//! | 16.. | The frames, newest first: length (2 bytes), then the data |
//!
//! There is no separate timestamp: every frame has the same length and the sender fills gaps with silence, so the
//! sequence number gives the exact position in the sound.

/// Version of the packet format.
pub const VERSION: u8 = 1;
/// Largest packet. Fits in one Ethernet frame, so the network never splits it.
pub const MAX_PACKET_BYTES: usize = 1400;
/// Largest encoded frame.
pub const MAX_FRAME_BYTES: usize = 1000;
/// Most frames in one packet: the new one and up to three repeated ones.
pub const MAX_FRAMES: usize = 4;
/// Longest frame, in samples per channel (10 ms).
pub const MAX_FRAME_SAMPLES: usize = 480;
/// Flag: the sender gets no sound from its sound device and sends silence instead.
pub const FLAG_NO_INPUT: u8 = 1;

const MAGIC: [u8; 2] = *b"NA";
const HEADER_BYTES: usize = 16;

/// How the sound in a frame is encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Codec {
    /// 16-bit samples, not compressed.
    Pcm16 = 0,
    /// Opus.
    Opus = 1,
}

/// Why a packet was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketError {
    /// Not from this program, or damaged.
    Malformed,
    /// From another version of this program.
    WrongVersion(u8),
    /// The frame does not fit in a packet, or the buffer is too small.
    TooLarge,
}

/// A checked packet. Borrows the received bytes.
#[derive(Clone, Copy, Debug)]
pub struct Packet<'a> {
    pub codec: Codec,
    pub flags: u8,
    pub frame_samples: u16,
    pub stream: u32,
    pub sequence: u32,
    frames: [&'a [u8]; MAX_FRAMES],
    count: usize,
}

impl<'a> Packet<'a> {
    /// Checks and reads a packet. Never panics, whatever the bytes are.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, PacketError> {
        let (header, mut rest) = bytes.split_first_chunk::<HEADER_BYTES>().ok_or(PacketError::Malformed)?;
        let [m0, m1, version, codec, flags, count, f0, f1, s0, s1, s2, s3, q0, q1, q2, q3] = *header;
        if [m0, m1] != MAGIC {
            return Err(PacketError::Malformed);
        }
        if version != VERSION {
            return Err(PacketError::WrongVersion(version));
        }
        let codec = match codec {
            0 => Codec::Pcm16,
            1 => Codec::Opus,
            _ => return Err(PacketError::Malformed),
        };
        let frame_samples = u16::from_be_bytes([f0, f1]);
        let count = usize::from(count);
        if !valid_frame_samples(frame_samples) || !(1..=MAX_FRAMES).contains(&count) {
            return Err(PacketError::Malformed);
        }
        let mut frames: [&[u8]; MAX_FRAMES] = [&[]; MAX_FRAMES];
        for frame in frames.iter_mut().take(count) {
            let (length, after) = rest.split_first_chunk::<2>().ok_or(PacketError::Malformed)?;
            let length = usize::from(u16::from_be_bytes(*length));
            if length == 0 || length > MAX_FRAME_BYTES {
                return Err(PacketError::Malformed);
            }
            (*frame, rest) = after.split_at_checked(length).ok_or(PacketError::Malformed)?;
        }
        if !rest.is_empty() {
            return Err(PacketError::Malformed);
        }
        Ok(Self {
            codec,
            flags,
            frame_samples,
            stream: u32::from_be_bytes([s0, s1, s2, s3]),
            sequence: u32::from_be_bytes([q0, q1, q2, q3]),
            frames,
            count,
        })
    }

    /// The frames, newest first. Frame `n` has the sequence number `sequence - n`.
    pub fn frames(&self) -> &[&'a [u8]] {
        &self.frames[..self.count]
    }
}

fn valid_frame_samples(samples: u16) -> bool {
    matches!(samples, 120 | 240 | 480)
}

/// Builds packets and repeats earlier frames in them. Allocates only when created.
pub struct Packetizer {
    codec: Codec,
    frame_samples: u16,
    stream: u32,
    sequence: u32,
    repeats: usize,
    /// Earlier frames, newest first.
    history: [(usize, Box<[u8; MAX_FRAME_BYTES]>); MAX_FRAMES - 1],
}

impl Packetizer {
    /// `stream` must be a new random number for every start. `repeats` is how many earlier frames each packet carries.
    /// Returns `None` for a frame length or number of repeats that the format does not allow.
    pub fn new(codec: Codec, frame_samples: u16, repeats: usize, stream: u32, first_sequence: u32) -> Option<Self> {
        if !valid_frame_samples(frame_samples) || repeats >= MAX_FRAMES {
            return None;
        }
        Some(Self {
            codec,
            frame_samples,
            stream,
            sequence: first_sequence,
            repeats,
            history: std::array::from_fn(|_| (0, Box::new([0; MAX_FRAME_BYTES]))),
        })
    }

    /// Writes the packet for the next frame into `out` and returns its length. Repeats that do not fit are left out.
    pub fn write(&mut self, frame: &[u8], flags: u8, out: &mut [u8]) -> Result<usize, PacketError> {
        let limit = out.len().min(MAX_PACKET_BYTES);
        if frame.is_empty() || frame.len() > MAX_FRAME_BYTES || HEADER_BYTES + 2 + frame.len() > limit {
            return Err(PacketError::TooLarge);
        }
        out[..2].copy_from_slice(&MAGIC);
        out[2] = VERSION;
        out[3] = self.codec as u8;
        out[4] = flags;
        out[6..8].copy_from_slice(&self.frame_samples.to_be_bytes());
        out[8..12].copy_from_slice(&self.stream.to_be_bytes());
        out[12..16].copy_from_slice(&self.sequence.to_be_bytes());
        let mut end = HEADER_BYTES;
        let mut count = 0;
        let earlier = self.history.iter().take(self.repeats).map(|(length, data)| &data[..*length]);
        for data in std::iter::once(frame).chain(earlier) {
            if data.is_empty() || end + 2 + data.len() > limit {
                break;
            }
            out[end..end + 2].copy_from_slice(&(data.len() as u16).to_be_bytes());
            out[end + 2..end + 2 + data.len()].copy_from_slice(data);
            end += 2 + data.len();
            count += 1;
        }
        out[5] = count;

        self.history.rotate_right(1);
        let (length, data) = &mut self.history[0];
        *length = frame.len();
        data[..frame.len()].copy_from_slice(frame);
        self.sequence = self.sequence.wrapping_add(1);
        Ok(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_earlier_frames_and_wraps() {
        let mut packetizer = Packetizer::new(Codec::Opus, 120, 2, 7, u32::MAX).unwrap();
        let mut out = [0; MAX_PACKET_BYTES];
        packetizer.write(b"one", 0, &mut out).unwrap();
        packetizer.write(b"two", 0, &mut out).unwrap();
        let length = packetizer.write(b"three", FLAG_NO_INPUT, &mut out).unwrap();
        let packet = Packet::parse(&out[..length]).unwrap();
        assert_eq!(packet.frames(), [&b"three"[..], b"two", b"one"]);
        assert_eq!((packet.stream, packet.sequence, packet.flags), (7, 1, FLAG_NO_INPUT));
        assert_eq!((packet.codec, packet.frame_samples), (Codec::Opus, 120));
    }

    #[test]
    fn leaves_out_repeats_that_do_not_fit() {
        let mut packetizer = Packetizer::new(Codec::Pcm16, 240, 1, 7, 0).unwrap();
        let mut out = [0; 2000];
        packetizer.write(&[1; 960], 0, &mut out).unwrap();
        let length = packetizer.write(&[2; 960], 0, &mut out).unwrap();
        assert!(length <= MAX_PACKET_BYTES);
        assert_eq!(Packet::parse(&out[..length]).unwrap().frames().len(), 1);
        assert_eq!(packetizer.write(&[0; MAX_FRAME_BYTES + 1], 0, &mut out), Err(PacketError::TooLarge));
    }

    #[test]
    fn refuses_damaged_packets_without_panic() {
        let mut packetizer = Packetizer::new(Codec::Opus, 120, 1, 7, 0).unwrap();
        let mut out = [0; MAX_PACKET_BYTES];
        packetizer.write(b"abc", 0, &mut out).unwrap();
        let length = packetizer.write(b"defg", 0, &mut out).unwrap();
        for end in 0..length {
            assert!(Packet::parse(&out[..end]).is_err());
        }
        assert!(Packet::parse(&out[..length + 1]).is_err());
        for at in 0..length {
            for value in 0..=255 {
                let mut bytes = out;
                bytes[at] = value;
                let _ = Packet::parse(&bytes[..length]);
            }
        }
        out[2] = 9;
        assert_eq!(Packet::parse(&out[..length]).unwrap_err(), PacketError::WrongVersion(9));
    }
}
