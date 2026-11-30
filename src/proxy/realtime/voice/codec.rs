use opusic_c::SampleRate;
use serde_json::Value;

pub(super) const INPUT_FORMAT: &str = "/audio/input/format";
pub(super) const OUTPUT_FORMAT: &str = "/audio/output/format";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Format {
    #[default]
    Pcm16,
    G711(Law),
}

impl Format {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        let format = match value["type"].as_str()? {
            "audio/pcm" => Self::Pcm16,
            "audio/pcmu" => Self::G711(Law::Mu),
            "audio/pcma" => Self::G711(Law::A),
            _ => return None,
        };
        value
            .get("rate")
            .is_none_or(|rate| rate.as_u64() == Some(format.sample_rate() as u64))
            .then_some(format)
    }

    pub(super) fn sample_rate(self) -> SampleRate {
        match self {
            Self::Pcm16 => SampleRate::Hz24000,
            Self::G711(_) => SampleRate::Hz8000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Law {
    Mu,
    A,
}

impl Law {
    const MU_BIAS: i32 = 132;

    pub(super) fn decode(self, byte: u8) -> i16 {
        match self {
            Self::Mu => {
                let code = !byte;
                let segment = (code >> 4) & 7;
                let quantization = i32::from(code & 15) << 3;
                let magnitude = ((quantization + Self::MU_BIAS) << segment) - Self::MU_BIAS;
                (if code & 128 == 0 {
                    magnitude
                } else {
                    -magnitude
                }) as i16
            }
            Self::A => {
                let code = byte ^ 0x55;
                let segment = (code >> 4) & 7;
                let quantization = (i32::from(code & 15) << 4) + 8;
                let magnitude = if segment == 0 {
                    quantization
                } else {
                    (quantization + 256) << (segment - 1)
                };
                (if code & 128 != 0 {
                    magnitude
                } else {
                    -magnitude
                }) as i16
            }
        }
    }

    fn encode(self, pcm: i16) -> u8 {
        let pcm = i32::from(pcm);
        let negative = pcm < 0;
        let magnitude = (if negative { -pcm - 1 } else { pcm }) as u32;
        let (magnitude, mask) = match self {
            Self::Mu => (
                (magnitude + Self::MU_BIAS as u32).min(i16::MAX as u32),
                if negative { 0x7f } else { 0xff },
            ),
            Self::A => (magnitude, if negative { 0x55 } else { 0xd5 }),
        };
        let segment = (magnitude | 0xff).ilog2() - 7;
        let shift = match self {
            Self::Mu => segment + 3,
            Self::A => (segment + 3).max(4),
        };
        let quantization = (magnitude >> shift) & 15;
        ((segment << 4 | quantization) as u8) ^ mask
    }
}

// A Hamming-windowed 3.8 kHz low-pass filter at 24 kHz. The coefficients
// sum to 32768 so that decimation maintains the level of the speech signal.
const LOW_PASS: [i32; 33] = [
    -11, 44, 84, 45, -110, -269, -189, 236, 699, 589, -384, -1600, -1674, 501, 4589, 8654, 10360,
    8654, 4589, 501, -1674, -1600, -384, 589, 699, 236, -189, -269, -110, 45, 84, 44, -11,
];

pub(super) struct G711Output {
    law: Law,
    history: [i16; LOW_PASS.len()],
}

impl G711Output {
    pub(super) fn new(law: Law) -> Self {
        Self {
            law,
            history: [0; LOW_PASS.len()],
        }
    }

    pub(super) fn encode(&mut self, pcm: &[u8]) -> Vec<u8> {
        // Opus decodes whole frames of at least 2.5 ms. At 24 kHz that is
        // a multiple of three PCM16 samples for each output sample at 8 kHz.
        let (groups, rest) = pcm.as_chunks::<6>();
        debug_assert!(rest.is_empty());
        let mut encoded = Vec::with_capacity(groups.len());
        for &[a, b, c, d, e, f] in groups {
            let end = self.history.len();
            self.history.copy_within(3.., 0);
            self.history[end - 3..].copy_from_slice(&[
                i16::from_le_bytes([a, b]),
                i16::from_le_bytes([c, d]),
                i16::from_le_bytes([e, f]),
            ]);
            let filtered: i32 = self
                .history
                .iter()
                .zip(LOW_PASS)
                .map(|(&sample, weight)| i32::from(sample) * weight)
                .sum();
            let sample = ((filtered + 16384) >> 15).clamp(i16::MIN.into(), i16::MAX.into()) as i16;
            encoded.push(self.law.encode(sample));
        }
        encoded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g711_codewords_decode_with_the_correct_sign_and_scale() {
        for (law, samples) in [
            (
                Law::Mu,
                [(0xff, 0), (0xce, 988), (0x4e, -988), (0x00, -32124)],
            ),
            (
                Law::A,
                [(0xd5, 8), (0xfa, 1008), (0x7a, -1008), (0x2a, -32256)],
            ),
        ] {
            for (code, pcm) in samples {
                assert_eq!(law.decode(code), pcm);
            }
            for code in 0..=255 {
                let expected = if law == Law::Mu && code == 0x7f {
                    0xff
                } else {
                    code
                };
                assert_eq!(law.encode(law.decode(code)), expected);
            }
        }
    }

    #[test]
    fn output_resampling_preserves_rate_and_filter_state_across_packets() {
        let pcm = 1000_i16.to_le_bytes().repeat(960);
        for law in [Law::Mu, Law::A] {
            let full = G711Output::new(law).encode(&pcm);
            let mut streamed = G711Output::new(law);
            let half = pcm.len() / 2;
            let mut chunks = streamed.encode(&pcm[..half]);
            chunks.extend(streamed.encode(&pcm[half..]));
            assert_eq!(chunks, full);
            assert_eq!(full.len(), 320);
            assert_eq!(full.last().copied(), Some(law.encode(1000)));
        }
    }
}
