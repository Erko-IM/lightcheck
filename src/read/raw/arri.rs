//! Frames of ARRI's film cameras: 12 bits a pixel, which are a logarithm.

use flashraw::{BlackLevel, CfaPattern, FrameInfo, RawFrame, RawPixelData, WhiteLevel};

/// Makes light of a frame's counts, and gives how many stops brighter the
/// picture is meant to be.
pub fn light(bytes: &[u8], info: &mut FrameInfo, frame: &mut RawFrame) -> Option<f64> {
    let number = |at: usize| {
        let four = bytes.get(at..at + 4)?;
        Some(u32::from_le_bytes(four.try_into().ok()?))
    };
    let RawPixelData::U16(counts) = &mut frame.data else {
        return None;
    };
    let width = frame.width as usize;
    // The Alexa Mini and those after it fill bytes from their lowest bit up.
    // The ones before go by words of 32 bits from the highest down, and that
    // is how `flashraw` reads them all.
    let start = number(8).filter(|at| *at > 0).unwrap_or(4096) as usize;
    let packed = bytes
        .get(start..)
        .and_then(|b| b.get(..counts.len() / 2 * 3));
    if let Some(packed) = packed {
        let (packed, _) = packed.as_chunks::<3>();
        let middle = counts.len() / width / 2 * width / 2;
        let some = packed.get(middle..(middle + width * 8).min(packed.len()))?;
        let other: Vec<u16> = some.iter().flat_map(|three| pair(*three)).collect();
        if rough(&other) < rough(&counts[middle * 2..][..other.len()]) {
            for (counts, three) in counts.as_chunks_mut::<2>().0.iter_mut().zip(packed) {
                *counts = pair(*three);
            }
            info.cfa = Some(CfaPattern::BGGR);
        }
    }
    counts.iter_mut().for_each(|count| *count = linear(*count));
    let black = number(120).filter(|v| (1..4096).contains(v)).unwrap_or(256);
    frame.black_level = BlackLevel::uniform(black as f32);
    frame.white_level = WhiteLevel::uniform(65535);
    // A full sensor is 55 times as bright as white at an exposure index of
    // 800, and as many times more as the index is higher.
    let index = number(116).filter(|v| (50..20_000).contains(v));
    Some((55.1 * f64::from(index.unwrap_or(800)) / 800.0).log2())
}

fn pair([a, b, c]: [u8; 3]) -> [u16; 2] {
    let [a, b, c] = [a, b, c].map(u16::from);
    [a | (b & 15) << 8, b >> 4 | c << 4]
}

/// Up to 1024 as it was counted, and from there on 512 steps for each
/// doubling.
fn linear(code: u16) -> u16 {
    match code.min(4095) {
        code if code < 1024 => code,
        code => (1025 + (code - 1024) % 512 * 2) << ((code - 1024) / 512),
    }
}

/// How much pixels differ from the next of their colour.
fn rough(counts: &[u16]) -> u64 {
    let pairs = counts.iter().zip(&counts[2.min(counts.len())..]);
    pairs.map(|(a, b)| u64::from(a.abs_diff(*b))).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_light() {
        // Each step is as far from the next as both are from their own.
        let light: Vec<u16> = (0..4096).map(linear).collect();
        assert_eq!(light[..1024], *(0..1024).collect::<Vec<u16>>());
        assert_eq!(
            [1024, 1535, 1536, 4095].map(|i| light[i]),
            [1025, 2047, 2050, 65504]
        );
        assert!(light.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(pair([0xbc, 0x3a, 0x12]), [0xabc, 0x123]);
    }
}
