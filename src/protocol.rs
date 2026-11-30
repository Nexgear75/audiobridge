//! Wire format: one UDP datagram = 24-byte header + audio payload.
//! Raw PCM is the default: on a direct gigabit link, 48 kHz stereo s16 is only
//! 1.5 Mbit/s and has zero codec delay, which beats any compressed codec on latency.

pub const MAGIC: [u8; 2] = *b"AB";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 24;
pub const DEFAULT_PORT: u16 = 47800;
pub const SERVICE_TYPE: &str = "_audiobridge._udp.local.";
/// Reachability probe sent by the sender to each announced address, answered
/// with PONG + the same 8-byte nonce by the receiver.
pub const PING: &[u8] = b"ABPING";
pub const PONG: &[u8] = b"ABPONG";

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Codec {
    /// 16-bit PCM, CD quality, 2x lighter than f32
    Pcm16,
    /// 32-bit float PCM, lossless relative to the source
    PcmF32,
}

impl Codec {
    fn id(self) -> u8 {
        match self {
            Codec::Pcm16 => 0,
            Codec::PcmF32 => 1,
        }
    }
    fn from_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Codec::Pcm16),
            1 => Some(Codec::PcmF32),
            _ => None,
        }
    }
    pub fn bytes_per_sample(self) -> usize {
        match self {
            Codec::Pcm16 => 2,
            Codec::PcmF32 => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub codec: Codec,
    pub channels: u8,
    pub frames: u16,
    pub sample_rate: u32,
    pub seq: u32,
    /// Index of the first frame in this packet since the sender started.
    pub timestamp: u64,
}

impl Header {
    pub fn write(&self, buf: &mut Vec<u8>) {
        buf.extend_from_slice(&MAGIC);
        buf.push(VERSION);
        buf.push(self.codec.id());
        buf.push(self.channels);
        buf.push(0);
        buf.extend_from_slice(&self.frames.to_le_bytes());
        buf.extend_from_slice(&self.sample_rate.to_le_bytes());
        buf.extend_from_slice(&self.seq.to_le_bytes());
        buf.extend_from_slice(&self.timestamp.to_le_bytes());
    }

    pub fn parse(buf: &[u8]) -> Option<(Header, &[u8])> {
        if buf.len() < HEADER_LEN || buf[0..2] != MAGIC || buf[2] != VERSION {
            return None;
        }
        let h = Header {
            codec: Codec::from_id(buf[3])?,
            channels: buf[4],
            frames: u16::from_le_bytes([buf[6], buf[7]]),
            sample_rate: u32::from_le_bytes(buf[8..12].try_into().ok()?),
            seq: u32::from_le_bytes(buf[12..16].try_into().ok()?),
            timestamp: u64::from_le_bytes(buf[16..24].try_into().ok()?),
        };
        let payload = &buf[HEADER_LEN..];
        let expected = h.frames as usize * h.channels as usize * h.codec.bytes_per_sample();
        if h.channels == 0 || payload.len() != expected {
            return None;
        }
        Some((h, payload))
    }
}

pub fn encode(codec: Codec, samples: &[f32], out: &mut Vec<u8>) {
    match codec {
        Codec::Pcm16 => {
            for &s in samples {
                let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        Codec::PcmF32 => {
            for &s in samples {
                out.extend_from_slice(&s.to_le_bytes());
            }
        }
    }
}

pub fn decode(codec: Codec, payload: &[u8], out: &mut Vec<f32>) {
    match codec {
        Codec::Pcm16 => out.extend(
            payload
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / i16::MAX as f32),
        ),
        Codec::PcmF32 => out.extend(
            payload
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        for codec in [Codec::Pcm16, Codec::PcmF32] {
            let samples = [0.0f32, 0.5, -0.5, 0.25];
            let h = Header {
                codec,
                channels: 2,
                frames: 2,
                sample_rate: 48000,
                seq: 7,
                timestamp: 99,
            };
            let mut buf = Vec::new();
            h.write(&mut buf);
            encode(codec, &samples, &mut buf);
            let (h2, payload) = Header::parse(&buf).unwrap();
            assert_eq!(h, h2);
            let mut out = Vec::new();
            decode(codec, payload, &mut out);
            for (a, b) in samples.iter().zip(&out) {
                assert!((a - b).abs() < 1e-3);
            }
        }
    }
}
