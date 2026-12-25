//! PIZ, the packing of OpenEXR's that keeps noise small: 16 bit numbers turned
//! into sums and differences at one scale after another, and those written in
//! codes that are the shorter the more often one comes.

use super::bytes::Bytes;
use super::exr::Plane;

/// Unpacks `planes`, which lie one after the other in `out`. `None` if it is
/// damaged.
pub fn unpack(data: &[u8], planes: &[Plane], out: &mut [u16]) -> Option<()> {
    let mut data = Bytes(data);
    // Which numbers there are at all: a bit each, without the empty ends.
    let low = usize::from(u16::from_le_bytes(data.array()?));
    let high = usize::from(u16::from_le_bytes(data.array()?));
    let mut there = [0; 8192];
    if low <= high {
        there
            .get_mut(low..=high)?
            .copy_from_slice(data.take(high - low + 1)?);
    }
    let numbers = (0..=u16::MAX).filter(|&n| {
        let n = usize::from(n);
        n == 0 || there[n / 8] >> (n % 8) & 1 == 1
    });
    let mut number: Vec<u16> = numbers.collect();
    let most = number.len() - 1;
    number.resize(1 << 16, 0);

    let size = u32::from_le_bytes(data.array()?) as usize;
    decode(data.take(size)?, out)?;
    let mut rest = &mut *out;
    for plane in planes {
        let (own, after) = rest.split_at_mut_checked(plane.size())?;
        for word in 0..plane.channel.kind.words() {
            let from = own.get_mut(word..).unwrap_or_default();
            if most < 1 << 14 {
                join(from, plane, small);
            } else {
                join(from, plane, large);
            }
        }
        rest = after;
    }
    out.iter_mut().for_each(|n| *n = number[usize::from(*n)]);
    Some(())
}

/// Two numbers out of their average and difference, where neither takes more
/// than 14 bits.
fn small(average: u16, step: u16) -> (u16, u16) {
    let (average, step) = (i32::from(average as i16), i32::from(step as i16));
    let first = average + (step & 1) + (step >> 1);
    (first as u16, (first - step) as u16)
}

/// The same for all 16 bits, going around at the ends.
fn large(average: u16, step: u16) -> (u16, u16) {
    let second = average.wrapping_sub(step >> 1);
    let first = step.wrapping_add(second).wrapping_sub(1 << 15);
    (first, second)
}

/// Undoes the averages, from the largest squares down to single numbers.
fn join(out: &mut [u16], plane: &Plane, pair: impl Fn(u16, u16) -> (u16, u16)) {
    let (width, height) = (plane.width, plane.height);
    let (dx, dy) = (plane.channel.kind.words(), plane.row());
    let mut both = |a: usize, b: usize| {
        let (first, second) = pair(out[a], out[b]);
        (out[a], out[b]) = (first, second);
    };
    let mut step = width.min(height).checked_ilog2().map_or(0, |n| 1 << n) / 2;
    while step > 0 {
        let whole = |size: usize| size / (step * 2) * (step * 2);
        for y in (0..whole(height)).step_by(step * 2) {
            for x in (0..whole(width)).step_by(step * 2) {
                let at = y * dy + x * dx;
                let (right, below) = (at + step * dx, at + step * dy);
                both(at, below);
                both(right, below + step * dx);
                both(at, right);
                both(below, below + step * dx);
            }
            if width & step != 0 {
                let at = y * dy + whole(width) * dx;
                both(at, at + step * dy);
            }
        }
        if height & step != 0 {
            for x in (0..whole(width)).step_by(step * 2) {
                let at = whole(height) * dy + x * dx;
                both(at, at + step * dx);
            }
        }
        step /= 2;
    }
}

const SYMBOLS: usize = (1 << 16) + 1;
/// Codes up to so many bits are looked up at once.
const QUICK: u32 = 12;
const LONGEST: usize = 58;

/// Bits from the highest of each byte down.
struct Bits<'a> {
    /// With some zeros after the end, so that eight bytes can always be read.
    bytes: &'a [u8],
    at: usize,
    end: usize,
}

impl Bits<'_> {
    /// The next 57 bits or more, at the top.
    fn next(&self) -> u64 {
        let bytes = self.bytes.get(self.at / 8..).unwrap_or_default();
        match bytes.first_chunk() {
            Some(bytes) => u64::from_be_bytes(*bytes) << (self.at % 8),
            None => 0,
        }
    }

    fn take(&mut self, count: u32) -> Option<usize> {
        let bits = self.next() >> (64 - count);
        self.at += count as usize;
        (self.at <= self.end).then_some(bits as usize)
    }
}

/// Undoes the codes: Huffman's, whose lengths come first, with one more
/// symbol that stands for repeats of the last.
pub fn decode(data: &[u8], out: &mut [u16]) -> Option<()> {
    if out.is_empty() {
        return Some(());
    }
    let mut head = Bytes(data);
    let mut whole = || Some(u32::from_le_bytes(head.array()?) as usize);
    let (first, last) = (whole()?, whole()?);
    let (_, bits, _) = (whole()?, whole()?, whole()?);
    if first >= SYMBOLS || last >= SYMBOLS {
        return None;
    }
    let mut padded = head.0.to_vec();
    padded.extend([0; 16]);
    let mut from = Bits {
        bytes: &padded,
        at: 0,
        end: head.0.len() * 8,
    };

    // Six bits a length, the last of which stand for stretches of none.
    let mut lengths = vec![0u8; SYMBOLS];
    let mut at = first;
    while at <= last {
        let length = from.take(6)?;
        at += match length {
            63 => from.take(8)? + 6,
            59..=62 => length - 59 + 2,
            _ => {
                lengths[at] = length as u8;
                1
            }
        };
    }
    let codes = Codes::new(&lengths)?;

    from.at = from.at.next_multiple_of(8);
    from.end = from.end.min(from.at + bits);
    let mut filled = 0;
    while filled < out.len() {
        let (symbol, length) = codes.find(from.next())?;
        from.at += length;
        if from.at > from.end {
            return None;
        }
        if symbol == last {
            let count = from.take(8)?;
            let value = *out.get(filled.checked_sub(1)?)?;
            out.get_mut(filled..filled + count)?.fill(value);
            filled += count;
        } else {
            out[filled] = symbol as u16;
            filled += 1;
        }
    }
    Some(())
}

struct Codes {
    /// By the next few bits: a symbol, and its code's length or 0 if that is
    /// longer.
    quick: Vec<(u32, u8)>,
    /// By length: the first code, and where its symbol is in the list.
    first: [u64; LONGEST + 1],
    start: [usize; LONGEST + 2],
    symbols: Vec<u32>,
}

impl Codes {
    /// The longest codes come first in value, and those of one length are in
    /// the order of their symbols.
    fn new(lengths: &[u8]) -> Option<Codes> {
        let mut count = [0usize; LONGEST + 2];
        for &length in lengths.iter().filter(|&&l| l > 0) {
            count[usize::from(length)] += 1;
        }
        let mut first = [0; LONGEST + 1];
        let mut code = 0u64;
        for length in (1..=LONGEST).rev() {
            first[length] = code;
            code = (code + count[length] as u64) >> 1;
        }
        let mut start = [0; LONGEST + 2];
        for length in 1..=LONGEST {
            start[length + 1] = start[length] + count[length];
        }
        let mut symbols = vec![0; start[LONGEST + 1]];
        let mut next = start;
        for (symbol, &length) in lengths.iter().enumerate().filter(|(_, l)| **l > 0) {
            let next = &mut next[usize::from(length)];
            symbols[*next] = symbol as u32;
            *next += 1;
        }
        let mut quick = vec![(0, 0); 1 << QUICK];
        for length in 1..=QUICK {
            let spread = 1 << (QUICK - length);
            let of = length as usize;
            for (i, &symbol) in symbols[start[of]..start[of + 1]].iter().enumerate() {
                let at = (first[of] as usize + i) * spread;
                quick.get_mut(at..at + spread)?.fill((symbol, length as u8));
            }
        }
        Some(Codes {
            quick,
            first,
            start,
            symbols,
        })
    }

    /// The symbol whose code `bits` begin with, and how long that is.
    fn find(&self, bits: u64) -> Option<(usize, usize)> {
        let (symbol, length) = self.quick[(bits >> (64 - QUICK)) as usize];
        if length > 0 {
            return Some((symbol as usize, length.into()));
        }
        for length in QUICK as usize + 1..=LONGEST {
            let Some(i) = (bits >> (64 - length)).checked_sub(self.first[length]) else {
                continue;
            };
            let symbols = &self.symbols[self.start[length]..self.start[length + 1]];
            if let Some(&symbol) = symbols.get(i as usize) {
                return Some((symbol as usize, length));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn averages_and_differences_come_apart_again() {
        for (a, b) in [(0u16, 0u16), (1, 0), (5, 9), (16383, 0), (0, 16383)] {
            let (a, b) = (a as i16, b as i16);
            let average = (a + b) >> 1;
            assert_eq!(small(average as u16, (a - b) as u16), (a as u16, b as u16));
        }
        for (a, b) in [(0u16, 0u16), (65535, 0), (0, 65535), (40000, 40001)] {
            // As the packing side does it.
            let moved = a.wrapping_add(1 << 15);
            let mut average = ((u32::from(moved) + u32::from(b)) >> 1) as u16;
            let step = i32::from(moved) - i32::from(b);
            if step < 0 {
                average = average.wrapping_add(1 << 15);
            }
            assert_eq!(large(average, step as u16), (a, b));
        }
    }

    #[test]
    fn codes_are_told_apart_by_their_length() {
        // Three symbols: one of a bit, and two of two bits, which come first.
        let mut lengths = vec![0; SYMBOLS];
        (lengths[7], lengths[9], lengths[500]) = (2, 1, 2);
        let codes = Codes::new(&lengths).unwrap();
        assert_eq!(codes.find(0b00 << 62), Some((7, 2)));
        assert_eq!(codes.find(0b01 << 62), Some((500, 2)));
        assert_eq!(codes.find(0b1 << 63), Some((9, 1)));
        // And one too long to look up at once.
        let mut lengths = vec![0; SYMBOLS];
        for (i, length) in lengths.iter_mut().enumerate().take(21) {
            *length = i as u8;
        }
        lengths[21] = 20;
        let codes = Codes::new(&lengths).unwrap();
        assert_eq!(codes.find(0), Some((20, 20)));
        assert_eq!(codes.find(1 << 44), Some((21, 20)));
        assert_eq!(codes.find(1 << 45), Some((19, 19)));
        assert_eq!(codes.find(u64::MAX), Some((1, 1)));
    }
}
