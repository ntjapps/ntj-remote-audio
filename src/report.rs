//! What the receiver tells the sender, a few times per second, so that the sending PC never shows a working link when no
//! sound arrives.
//!
//! 24 bytes, big endian: `NR`, version, link state, stream number, missing frames, interruptions, slack in tenths of a
//! millisecond, highest level (32767 is full scale), 1 for a test that plays nothing, and 3 zero bytes for later use.

use crate::packet::{PacketError, VERSION};
use crate::receiver::Link;

pub const REPORT_BYTES: usize = 24;
const MAGIC: [u8; 2] = *b"NR";

/// State of the receiver.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Report {
    pub link: Link,
    /// The stream that is played.
    pub stream: u32,
    pub missing: u32,
    pub interruptions: u32,
    pub slack_ms: f32,
    /// 1.0 is full scale.
    pub peak: f32,
    /// The sound is only measured: nothing is played.
    pub test: bool,
}

impl Report {
    pub fn write(&self) -> [u8; REPORT_BYTES] {
        let mut out = [0; REPORT_BYTES];
        out[..2].copy_from_slice(&MAGIC);
        out[2] = VERSION;
        out[3] = self.link as u8;
        out[4..8].copy_from_slice(&self.stream.to_be_bytes());
        out[8..12].copy_from_slice(&self.missing.to_be_bytes());
        out[12..16].copy_from_slice(&self.interruptions.to_be_bytes());
        out[16..18].copy_from_slice(&((self.slack_ms * 10.0).round() as i16).to_be_bytes());
        out[18..20].copy_from_slice(&((self.peak.clamp(0.0, 1.0) * 32767.0).round() as u16).to_be_bytes());
        out[20] = u8::from(self.test);
        out
    }

    /// Checks and reads a report. Never panics, whatever the bytes are.
    pub fn parse(bytes: &[u8]) -> Result<Self, PacketError> {
        let (head, rest) = bytes.split_first_chunk::<4>().ok_or(PacketError::Malformed)?;
        let [m0, m1, version, link] = *head;
        if [m0, m1] != MAGIC {
            return Err(PacketError::Malformed);
        }
        if version != VERSION {
            return Err(PacketError::WrongVersion(version));
        }
        let rest: &[u8; REPORT_BYTES - 4] = rest.try_into().map_err(|_| PacketError::Malformed)?;
        let number = |at: usize| u32::from_be_bytes([rest[at], rest[at + 1], rest[at + 2], rest[at + 3]]);
        let link = Link::ALL.into_iter().find(|known| *known as u8 == link).ok_or(PacketError::Malformed)?;
        Ok(Self {
            link,
            stream: number(0),
            missing: number(4),
            interruptions: number(8),
            slack_ms: f32::from(i16::from_be_bytes([rest[12], rest[13]])) / 10.0,
            peak: f32::from(u16::from_be_bytes([rest[14], rest[15]])) / 32767.0,
            test: rest[16] != 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_it_writes() {
        for link in Link::ALL {
            let test = link == Link::Sound;
            let report = Report { link, stream: 9, missing: 3, interruptions: 2, slack_ms: -1.5, peak: 1.0, test };
            let bytes = report.write();
            assert_eq!(Report::parse(&bytes), Ok(report));
            for end in 0..bytes.len() {
                assert!(Report::parse(&bytes[..end]).is_err());
            }
        }
        let mut bytes = [0xff; REPORT_BYTES];
        bytes[..3].copy_from_slice(b"NR\x01");
        assert!(Report::parse(&bytes).is_err());
    }
}
