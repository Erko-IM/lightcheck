//! Scanned film: DPX, and Cineon's files, which came before it. Most of them
//! say how dense the film was, in 10 bits, three to a word of 32.

use super::convert;
use super::{Ask, Error, believable, broken, room};
use crate::color::{Named, Source};
use crate::picture::{About, Alpha, Coded, Picture, Sample, Turn};
use rayon::prelude::*;
use std::sync::Arc;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    matches!(
        bytes.first_chunk(),
        Some(b"SDPX" | b"XPDS" | &CINEON | &NOEINC)
    )
}

const CINEON: [u8; 4] = [0x80, 0x2a, 0x5f, 0xd7];
/// The same with the lowest byte first.
const NOEINC: [u8; 4] = [0xd7, 0x5f, 0x2a, 0x80];

struct Head {
    size: [usize; 2],
    /// 1 for grey, 3, or 4 with alpha.
    channels: usize,
    bits: u32,
    packing: Packing,
    /// Where the pixels start.
    start: usize,
    turn: Turn,
    format: &'static str,
    source: Source,
}

/// Where in their words samples of 10 and 12 bits are.
#[derive(Clone, Copy, PartialEq)]
enum Packing {
    /// One right after the other, across the words' borders.
    Tight,
    /// The spare bits of a word below them.
    High,
    /// Above them.
    Low,
}

/// Numbers out of a header.
struct Numbers<'a> {
    bytes: &'a [u8],
    big: bool,
}

impl Numbers<'_> {
    fn u8(&self, at: usize) -> Option<u8> {
        self.bytes.get(at).copied()
    }

    fn u16(&self, at: usize) -> Option<u16> {
        let two = *self.bytes.get(at..)?.first_chunk()?;
        Some(if self.big {
            u16::from_be_bytes(two)
        } else {
            u16::from_le_bytes(two)
        })
    }

    fn u32(&self, at: usize) -> Option<u32> {
        let four = *self.bytes.get(at..)?.first_chunk()?;
        Some(if self.big {
            u32::from_be_bytes(four)
        } else {
            u32::from_le_bytes(four)
        })
    }
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let numbers = Numbers {
        bytes: &bytes,
        big: matches!(bytes.first(), Some(b'S' | 0x80)),
    };
    let head = if matches!(bytes.first(), Some(b'S' | b'X')) {
        dpx(&numbers)
    } else {
        cineon(&numbers)
    };
    let head = head.ok_or_else(|| broken("it ends early"))??;
    let [width, height] = head.size;
    believable(head.size, bytes.len())?;
    let samples = width * head.channels;
    let row = match (head.bits, head.packing) {
        (8, _) => samples,
        (10, Packing::High | Packing::Low) => samples.div_ceil(3) * 4,
        (bits, Packing::Tight) if bits < 16 => (samples * bits as usize).div_ceil(32) * 4,
        _ => samples * 2,
    };
    // Rows end with a word, but some programs leave that out.
    let words = row.next_multiple_of(4);
    let there = bytes.len().saturating_sub(head.start);
    let stride = if there >= words * height { words } else { row };
    // One cut off is shown as far as it goes, but not from next to nothing.
    if there < row * height / 16 {
        return Err(broken("it ends early"));
    }

    let colors = head.channels.min(3);
    let alpha = if head.channels > 3 {
        Alpha::Straight
    } else {
        Alpha::None
    };
    let about = About {
        format: head.format,
        bits: head.bits,
        turn: head.turn,
        short: there < row * height,
        ..About::default()
    };
    let coded = if matches!(head.bits, 8 | 16) {
        Coded {
            start: head.start,
            stride,
            sample: if head.bits == 8 {
                Sample::U8
            } else {
                Sample::u16(numbers.big)
            },
            colors,
            channels: head.channels,
            alpha,
            bytes: Arc::clone(&bytes),
        }
    } else {
        let mut out: Vec<u8> = room(width, height, head.channels * 2)?;
        out.par_chunks_exact_mut(samples * 2)
            .enumerate()
            .try_for_each(|(y, out)| {
                if y % 64 == 0 {
                    ask.go_on()?;
                }
                let row = numbers.bytes.get(head.start + y * stride..);
                let row = Numbers {
                    bytes: row.unwrap_or_default(),
                    big: numbers.big,
                };
                for (i, out) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    *out = head.sample(&row, i).unwrap_or_default().to_le_bytes();
                }
                Ok(())
            })?;
        Coded::packed(out, width, Sample::U16, colors, alpha)
    };
    convert::picture(head.size, coded, Some(head.source), about, ask)
}

impl Head {
    /// Sample `i` of a row, which has 10 or 12 bits.
    fn sample(&self, row: &Numbers, i: usize) -> Option<u16> {
        let spare = if self.packing == Packing::High { 2 } else { 0 };
        let value = match (self.packing, self.bits) {
            (Packing::Tight, bits) => {
                let at = i * bits as usize;
                let low = u64::from(row.u32(at / 32 * 4)?);
                let high = u64::from(row.u32(at / 32 * 4 + 4).unwrap_or_default());
                ((high << 32 | low) >> (at % 32)) as u32
            }
            (_, 10) => {
                // From the top down, but greys from the bottom up.
                let place = if self.channels == 1 { i % 3 } else { 2 - i % 3 };
                row.u32(i / 3 * 4)? >> (place * 10 + spare)
            }
            _ => u32::from(row.u16(i * 2)?) >> (spare * 2),
        };
        Some(value as u16 & ((1 << self.bits) - 1))
    }
}

type Found = Option<Result<Head, Error>>;

fn dpx(numbers: &Numbers) -> Found {
    let channels = match numbers.u8(800)? {
        6 => 1,
        50 => 3,
        51 => 4,
        _ => return Some(Err(broken("it has colours other than RGB and grey"))),
    };
    let bits = numbers.u8(803)?;
    if !matches!(bits, 8 | 10 | 12 | 16) {
        return Some(Err(broken(format!("it has {bits} bits a colour"))));
    }
    if numbers.u16(806)? == 1 {
        return Some(Err(broken("it is packed in runs")));
    }
    let start = match numbers.u32(808)? {
        0 | u32::MAX => numbers.u32(4)?,
        start => start,
    };
    Some(Ok(Head {
        size: [772, 776].map(|at| numbers.u32(at).unwrap_or_default() as usize),
        channels,
        bits: bits.into(),
        packing: match numbers.u16(804)? {
            0 => Packing::Tight,
            1 => Packing::High,
            _ => Packing::Low,
        },
        start: start as usize,
        turn: turn(numbers.u16(768)?),
        format: "DPX",
        source: match numbers.u8(801)? {
            1 | 3 => Source::film(),
            // With fewer bits it is said of video as well, by mistake.
            2 if bits == 16 => Source::linear(Named::Srgb),
            _ => Source::from_cicp(1, 1)?,
        },
    }))
}

fn cineon(numbers: &Numbers) -> Found {
    let channels = numbers.u8(193)?.into();
    let (bits, one_after_other) = (numbers.u8(198)?, numbers.u8(680)? == 0);
    let packing = match numbers.u8(681)? {
        5 => Packing::High,
        6 => Packing::Low,
        _ => Packing::Tight,
    };
    if !matches!(channels, 1 | 3) || bits != 10 || !one_after_other || packing == Packing::Tight {
        return Some(Err(broken("its pixels aren't laid out as usual")));
    }
    Some(Ok(Head {
        size: [200, 204].map(|at| numbers.u32(at).unwrap_or_default() as usize),
        channels,
        bits: 10,
        packing,
        start: numbers.u32(4)? as usize,
        turn: turn(numbers.u8(192)?.into()),
        format: "Cineon",
        source: Source::film(),
    }))
}

/// Which way lines run and follow each other.
fn turn(how: u16) -> Turn {
    let exif = [1, 2, 4, 3, 5, 6, 8, 7];
    Turn::from_exif(exif.get(usize::from(how)).copied().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::Full;
    use std::sync::atomic::AtomicBool;

    fn file(channels: u8, bits: u8, packing: u16, big: bool, pixels: &[u8]) -> Vec<u8> {
        let mut file = vec![0; 2048];
        let words = [(4, 2048u32), (772, 2), (776, 1), (808, 2048)];
        file[..4].copy_from_slice(if big { b"SDPX" } else { b"XPDS" });
        for (at, word) in words {
            let word = if big {
                word.to_be_bytes()
            } else {
                word.to_le_bytes()
            };
            file[at..at + 4].copy_from_slice(&word);
        }
        file[800] = channels;
        file[801] = 1;
        file[803] = bits;
        file[804 + usize::from(big)] = packing as u8;
        file.extend(pixels);
        file
    }

    fn samples(file: Vec<u8>) -> Vec<u16> {
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        let picture = read(Arc::new(file), &ask).unwrap();
        let Full::Coded(coded, _) = picture.full() else {
            panic!("whole numbers stay as they are")
        };
        let raw = coded.raw(0, 0, picture.size[0]);
        let (pairs, _) = raw.as_chunks();
        pairs.iter().map(|&two| u16::from_le_bytes(two)).collect()
    }

    #[test]
    fn samples_are_where_the_packing_says() {
        let want = [1u16, 2, 1023, 512, 7, 300];
        let word = |v: &[u16], shift: [u32; 3]| -> u32 {
            v.iter().zip(shift).map(|(&v, by)| u32::from(v) << by).sum()
        };
        for (packing, shift) in [(1, [22, 12, 2]), (2, [20, 10, 0])] {
            for big in [true, false] {
                let bytes = [&want[..3], &want[3..]].map(|v| {
                    if big {
                        word(v, shift).to_be_bytes()
                    } else {
                        word(v, shift).to_le_bytes()
                    }
                });
                assert_eq!(
                    samples(file(50, 10, packing, big, bytes.as_flattened())),
                    want
                );
            }
        }
        // 12 bits, lowest first across the words.
        let want = [0xabcu16, 0x123, 0xfff, 0, 0x456, 0x789];
        let all = want
            .iter()
            .rev()
            .fold(0u128, |all, &v| all << 12 | u128::from(v));
        let bytes: Vec<u8> = (0..3)
            .flat_map(|i| ((all >> (32 * i)) as u32).to_be_bytes())
            .collect();
        assert_eq!(samples(file(50, 12, 0, true, &bytes)), want);
    }

    #[test]
    fn a_white_card_on_film_is_white() {
        let film = Source::film();
        let crate::color::Kind::Curves([curve, ..]) = &film.kind else {
            panic!("a curve is all there is to it")
        };
        let light = |code: f32| curve.at(code / 1023.0);
        assert!(light(95.0).abs() < 1e-3 && (light(685.0) - 1.0).abs() < 1e-3);
        // A grey card, which gives back 18 percent, and the sun in a window.
        assert!((0.17..0.19).contains(&light(470.0)));
        assert!((13.0..14.0).contains(&light(1023.0)));
    }
}
