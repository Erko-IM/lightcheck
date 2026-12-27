//! BMP of every age, and the same without the first 14 bytes: as a DIB file
//! has it, and as it is inside icons.

use super::{Ask, Error, believable, broken, convert, jpeg, png, room};
use crate::color::{Named, Source};
use crate::picture::{About, Alpha, Coded, Picture, Sample};
use rayon::prelude::*;
use std::sync::Arc;

pub fn knows(bytes: &[u8], end: &str) -> bool {
    bytes.starts_with(b"BM") || end == "dib" && Head::new(bytes, 0, None).is_some()
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let (at, start) = if bytes.starts_with(b"BM") {
        (14, little::<4>(&bytes, 10))
    } else {
        (0, None)
    };
    let head =
        Head::new(&bytes, at, start).ok_or_else(|| broken("what it starts with makes no sense"))?;
    let body = bytes.get(head.start..).unwrap_or_default();
    if head.packing == Packing::Whole {
        let read = if png::knows(body, "") {
            png::read
        } else {
            jpeg::read
        };
        let mut picture = read(Arc::new(body.to_vec()), ask)?;
        picture.format = "BMP";
        return Ok(picture);
    }
    let (coded, about) = head.pixels(body, ask)?;
    let about = About {
        format: "BMP",
        ..about
    };
    convert::picture(head.size, coded, head.source, about, ask)
}

/// A number, its lowest byte first.
pub fn little<const N: usize>(bytes: &[u8], at: usize) -> Option<usize> {
    let some: &[u8; N] = bytes.get(at..)?.first_chunk()?;
    Some(some.iter().rev().fold(0, |v, &b| v << 8 | usize::from(b)))
}

/// How the pixels are stored.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Packing {
    Rows,
    /// Runs of pixels, each a number of 4 or 8 bits or a colour of 24.
    Runs,
    /// A JPEG or a PNG.
    Whole,
}

/// What stands in front of the pixels.
pub struct Head {
    pub size: [usize; 2],
    /// Of a pixel.
    pub bits: usize,
    /// Whether the first row is the top one.
    down: bool,
    packing: Packing,
    /// Where in a pixel of 16 or 32 bits red, green, blue and alpha are.
    masks: [u32; 4],
    palette: Vec<[u8; 3]>,
    pub source: Option<Source>,
    /// Where the pixels are.
    pub start: usize,
}

impl Head {
    /// The one at `at`, whose pixels are said to start at `start`.
    pub fn new(bytes: &[u8], at: usize, start: Option<usize>) -> Option<Head> {
        let length = little::<4>(bytes, at)?;
        let old = length == 12;
        if !old && !(16..=124).contains(&length) {
            return None;
        }
        // Shorter headers are the longer ones cut off.
        let field = |i: usize| {
            let there = i + 4 <= length;
            there
                .then(|| little::<4>(bytes, at + i))
                .flatten()
                .unwrap_or(0)
        };
        let (w, h, bits) = if old {
            let short = |i: usize| little::<2>(bytes, at + i);
            (short(4)? as i32, short(6)? as i32, short(10)?)
        } else {
            let bits = little::<2>(bytes, at + 14)?;
            (field(4) as i32, field(8) as i32, bits)
        };
        // IBM's long header has ways to pack of its own.
        let packing = match (field(16), length == 64) {
            (0, _) => Packing::Rows,
            (1, _) if bits == 8 => Packing::Runs,
            (2, _) if bits == 4 => Packing::Runs,
            (4, true) if bits == 24 => Packing::Runs,
            (3 | 6, false) if matches!(bits, 16 | 32) => Packing::Rows,
            (4 | 5, false) => Packing::Whole,
            _ => return None,
        };
        let known = matches!(bits, 1 | 2 | 4 | 8 | 16 | 24 | 32) || packing == Packing::Whole;
        if w <= 0 || h == 0 || !known {
            return None;
        }

        let mut end = at + length;
        let mut masks = if bits == 16 {
            [0x7c00, 0x3e0, 0x1f, 0]
        } else {
            [0xff_0000, 0xff00, 0xff, 0]
        };
        if matches!(field(16), 3 | 6) {
            let count = if length >= 56 || field(16) == 6 { 4 } else { 3 };
            for (i, mask) in masks.iter_mut().take(count).enumerate() {
                *mask = little::<4>(bytes, at + 40 + i * 4)? as u32;
            }
            end = end.max(at + 40 + count * 4);
        } else if bits == 32 && length >= 56 && field(52) > 0 {
            // The others don't count here, but this one says there is alpha.
            masks[3] = 0xff00_0000;
        }
        let each = if old { 3 } else { 4 };
        let most = if (1..=8).contains(&bits) {
            1 << bits
        } else {
            0
        };
        let count = match field(32) {
            0 => most,
            count => count.min(1 << 16),
        };
        // A place for the pixels that leaves none for colours can't be right.
        let least = if most > 0 { end + each } else { end };
        let start = start.filter(|start| (least..bytes.len()).contains(start));
        let colors = bytes.get(end..start.unwrap_or(bytes.len()))?;
        let palette = colors.chunks_exact(each).take(count.min(most));
        Some(Head {
            size: [w as usize, h.unsigned_abs() as usize],
            bits,
            down: h < 0,
            packing,
            masks,
            palette: palette.map(|c| [c[2], c[1], c[0]]).collect(),
            source: source(bytes, at, length),
            start: start.unwrap_or(end + count * each),
        })
    }

    /// One in an icon, where the picture and its mask count as one, and the
    /// last byte of four is always the alpha.
    pub fn of_an_icon(bytes: &[u8]) -> Option<Head> {
        let mut head = Head::new(bytes, 0, None).filter(|head| head.packing == Packing::Rows)?;
        head.size[1] = (head.size[1] / 2).max(1);
        if head.bits == 32 {
            head.masks[3] = 0xff00_0000;
        }
        Some(head)
    }

    /// Bytes from one row to the next.
    fn stride(&self, bits: usize) -> usize {
        (self.size[0] * bits).div_ceil(32) * 4
    }

    /// Row `y` of those `from` starts with, as much of it as there is. Each
    /// is filled up to four bytes.
    fn row<'a>(&self, from: &'a [u8], bits: usize, y: usize) -> &'a [u8] {
        let row = self.stride(bits);
        let y = if self.down { y } else { self.size[1] - 1 - y };
        let rest = from.get(y * row..).unwrap_or_default();
        &rest[..row.min(rest.len())]
    }

    /// Row `y` of the mask after the rows of an icon, a bit for each pixel
    /// that is clear.
    pub fn mask<'a>(&self, from: &'a [u8], y: usize) -> &'a [u8] {
        let rows = self.stride(self.bits) * self.size[1];
        self.row(from.get(rows..).unwrap_or_default(), 1, y)
    }

    /// The pixels, how many bits their samples have, and whether they are all
    /// there.
    pub fn pixels(&self, from: &[u8], ask: &Ask) -> Result<(Coded, About), Error> {
        let [w, h] = self.size;
        believable(self.size, from.len())?;
        ask.go_on()?;
        if from.is_empty() {
            return Err(broken("it ends early"));
        }
        let about = |bits, short| About {
            bits,
            short,
            ..About::default()
        };
        if self.packing == Packing::Runs {
            let (coded, short) = self.runs(from)?;
            return Ok((coded, about(8, short)));
        }
        // The last row needn't be filled up.
        let all = self.stride(self.bits) * (h - 1) + (w * self.bits).div_ceil(8);
        let short = from.len() < all;
        if !matches!(self.bits, 16 | 32) {
            let gray = self.bits < 24 && self.palette.iter().all(|[r, g, b]| r == g && g == b);
            let colors = if gray { 1 } else { 3 };
            let mut out = room(w, h, colors)?;
            let rows = out.par_chunks_exact_mut(w * colors).enumerate();
            rows.for_each(|(y, out)| self.narrow(self.row(from, self.bits, y), colors, out));
            let coded = Coded::packed(out, w, Sample::U8, colors, Alpha::None);
            return Ok((coded, about(8, short)));
        }

        let parts = self.masks.map(Part::new);
        let widest = parts.iter().map(|part| part.top).max().unwrap_or(0);
        let bits = (32 - widest.leading_zeros()).clamp(8, 16);
        let sample = if bits > 8 { Sample::U16 } else { Sample::U8 };
        let alpha = if self.masks[3] == 0 {
            Alpha::None
        } else {
            Alpha::Straight
        };
        let pixel = if alpha == Alpha::None { 3 } else { 4 } * sample.bytes();
        let mut out = room(w, h, pixel)?;
        let rows = out.par_chunks_exact_mut(w * pixel).enumerate();
        rows.for_each(|(y, out)| {
            let from = self.row(from, self.bits, y).chunks_exact(self.bits / 8);
            for (to, from) in out.chunks_exact_mut(pixel).zip(from) {
                let from = from.iter().rev().fold(0, |v, &b| v << 8 | u32::from(b));
                for (to, part) in to.chunks_exact_mut(sample.bytes()).zip(&parts) {
                    let value = part.of(from, (1 << bits) - 1).to_le_bytes();
                    to.copy_from_slice(&value[..to.len()]);
                }
            }
        });
        let mut coded = Coded::packed(out, w, sample, 3, alpha);
        // Many say there is alpha and leave it empty.
        let there = |p: &[u8]| p[3 * sample.bytes()..].iter().any(|&a| a > 0);
        if alpha != Alpha::None && !coded.bytes.par_chunks_exact(pixel).any(there) {
            coded.alpha = Alpha::None;
        }
        Ok((coded, about(bits, short)))
    }

    fn color(&self, i: usize) -> [u8; 3] {
        self.palette.get(i).copied().unwrap_or_default()
    }

    /// A row of up to 8 bits a pixel, or of 24.
    fn narrow(&self, from: &[u8], colors: usize, out: &mut [u8]) {
        if self.bits == 24 {
            let (out, from) = (out.as_chunks_mut().0, from.as_chunks().0);
            for (to, &[b, g, r]) in out.iter_mut().zip(from) {
                *to = [r, g, b];
            }
            return;
        }
        for (some, &byte) in out.chunks_mut(8 / self.bits * colors).zip(from) {
            for (i, to) in some.chunks_exact_mut(colors).enumerate() {
                let value = usize::from(byte) >> (8 - self.bits * (i + 1));
                to.copy_from_slice(&self.color(value & ((1 << self.bits) - 1))[..colors]);
            }
        }
    }

    /// Pixels in runs, which can also jump over some. Those stay clear. And
    /// whether the file is over before them all.
    fn runs(&self, from: &[u8]) -> Result<(Coded, bool), Error> {
        let [w, h] = self.size;
        let mut out = room(w, h, 4)?;
        let (mut x, mut y) = (0, 0);
        let mut put = |x: usize, y: usize, [r, g, b]: [u8; 3]| {
            let y = if self.down { y } else { h - 1 - y };
            if x < w {
                out[(y * w + x) * 4..][..4].copy_from_slice(&[r, g, b, 255]);
            }
        };
        // The pixel `i` of some that are stored one after the other.
        let pixel = |some: &[u8], i: usize| match self.bits {
            4 => self.color(usize::from(some[i / 2]) >> (4 - i % 2 * 4) & 15),
            8 => self.color(some[i].into()),
            _ => [some[i * 3 + 2], some[i * 3 + 1], some[i * 3]],
        };
        let mut rest = from;
        let mut short = true;
        while let (true, [count, how, after @ ..]) = (y < h, rest) {
            let (count, how) = (usize::from(*count), usize::from(*how));
            rest = after;
            match (count, how) {
                (0, 0) => (x, y) = (0, y + 1),
                (0, 1) => {
                    short = false;
                    break;
                }
                (0, 2) => {
                    let [right, down, after @ ..] = rest else {
                        break;
                    };
                    (x, y) = (x + usize::from(*right), y + usize::from(*down));
                    rest = after;
                }
                (0, count) => {
                    let size = (count * self.bits).div_ceil(8);
                    let Some(some) = rest.get(..size) else {
                        break;
                    };
                    (0..count).for_each(|i| put(x + i, y, pixel(some, i)));
                    x += count;
                    rest = rest.get(size.next_multiple_of(2)..).unwrap_or_default();
                }
                (count, value) => {
                    // The one that repeats, or of 4 bits the two.
                    let mut some = [value as u8, 0, 0];
                    if self.bits == 24 {
                        let Some((more, after)) = rest.split_at_checked(2) else {
                            break;
                        };
                        some[1..].copy_from_slice(more);
                        rest = after;
                    }
                    let every = if self.bits == 4 { 2 } else { 1 };
                    (0..count).for_each(|i| put(x + i, y, pixel(&some, i % every)));
                    x += count;
                }
            }
        }
        let mut coded = Coded::packed(out, w, Sample::U8, 3, Alpha::Straight);
        if coded.bytes.par_chunks_exact(4).all(|p| p[3] == 255) {
            coded.alpha = Alpha::None;
        }
        // Some leave out the mark at the end.
        Ok((coded, short && (y + 1 < h || y < h && x < w)))
    }
}

/// Where a channel is in a pixel, and the most it can be.
struct Part {
    shift: u32,
    top: u32,
}

impl Part {
    fn new(mask: u32) -> Part {
        let shift = mask.trailing_zeros() % 32;
        Part {
            shift,
            top: mask >> shift,
        }
    }

    /// Its value in a pixel, as a part of `full`.
    fn of(&self, pixel: u32, full: u32) -> u32 {
        let value = pixel >> self.shift & self.top;
        if self.top == full || self.top == 0 {
            return value;
        }
        let (value, top) = (u64::from(value), u64::from(self.top));
        ((value * u64::from(full) + top / 2) / top) as u32
    }
}

/// The colour space, in the headers that have a place for it.
fn source(bytes: &[u8], at: usize, length: usize) -> Option<Source> {
    if length < 108 {
        return None;
    }
    let field = |i: usize| little::<4>(bytes, at + i);
    match &(field(56)? as u32).to_be_bytes() {
        b"sRGB" => Some(Source::named(Named::Srgb)),
        b"MBED" if length >= 124 => {
            let profile = bytes.get(at + field(112)?..)?;
            convert::profile(profile.get(..field(116)?)?, 3)
        }
        [0, 0, 0, 0] => {
            // The primaries as x, y and z, and a white it takes for granted.
            let part = |i: usize| field(60 + i * 4).map(|v| v as f64);
            let xy = |i: usize| {
                let [x, y, z] = [part(i)?, part(i + 1)?, part(i + 2)?];
                let sum = x + y + z;
                (sum > 0.0).then_some([x / sum, y / sum])
            };
            let [_, _, _, white] = Named::Srgb.primaries();
            // Some say it as what light was raised to, not values.
            let gamma = field(100)? as f32 / 65536.0;
            let gamma = if gamma < 1.0 { 1.0 / gamma } else { gamma };
            Source::from_gamma(gamma, Some([xy(0)?, xy(3)?, xy(6)?, white]))
        }
        // Windows' own, or in a file somewhere, which isn't looked for.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::Full;
    use std::sync::atomic::AtomicBool;

    fn file(head: &[u8], rest: &[u8]) -> Vec<u8> {
        let start = 14 + head.len() as u32;
        [b"BM\0\0\0\0\0\0\0\0", &start.to_le_bytes()[..], head, rest].concat()
    }

    fn head(w: i32, h: i32, bits: u16, packing: u32, colors: u32) -> Vec<u8> {
        let mut out = 40u32.to_le_bytes().to_vec();
        out.extend([w.to_le_bytes(), h.to_le_bytes()].concat());
        out.extend([1u16.to_le_bytes(), bits.to_le_bytes()].concat());
        for v in [packing, 0, 0, 0, colors, 0] {
            out.extend(v.to_le_bytes());
        }
        out
    }

    fn open(file: Vec<u8>) -> Result<(Vec<u8>, Alpha), Error> {
        let stop = AtomicBool::new(false);
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &stop,
        };
        let picture = read(Arc::new(file), &ask)?;
        let Full::Coded(coded, _) = picture.full() else {
            panic!("held as light")
        };
        let rows = (0..picture.size[1]).flat_map(|y| coded.raw(0, y, picture.size[0]));
        Ok((rows.copied().collect(), coded.alpha))
    }

    #[test]
    fn rows_go_up_or_down_and_are_filled_up() {
        let body = [[1, 2, 3, 4, 5, 6, 0, 0], [7, 8, 9, 10, 11, 12, 0, 0]].concat();
        let up = open(file(&head(2, 2, 24, 0, 0), &body)).unwrap().0;
        assert_eq!(up, [9, 8, 7, 12, 11, 10, 3, 2, 1, 6, 5, 4]);
        let down = open(file(&head(2, -2, 24, 0, 0), &body)).unwrap().0;
        assert_eq!(down, [3, 2, 1, 6, 5, 4, 9, 8, 7, 12, 11, 10]);
        // Cut off, the rows that are there are shown.
        let cut = open(file(&head(2, 2, 24, 0, 0), &body[..8])).unwrap().0;
        assert_eq!(cut, [0, 0, 0, 0, 0, 0, 3, 2, 1, 6, 5, 4]);
    }

    #[test]
    fn samples_of_any_width_fill_their_range() {
        let pixels = [0x7fffu16, 0x001f, 0x4210, 0]
            .map(u16::to_le_bytes)
            .concat();
        let (got, _) = open(file(&head(4, 1, 16, 0, 0), &pixels)).unwrap();
        assert_eq!(got, [255, 255, 255, 0, 0, 255, 132, 132, 132, 0, 0, 0]);
        let masks = [0x3ff0_0000u32, 0xf_fc00, 0x3ff]
            .map(u32::to_le_bytes)
            .concat();
        let pixel = (1023u32 << 20 | 512 << 10 | 3).to_le_bytes();
        let head = [head(1, 1, 32, 3, 0), masks].concat();
        let (got, _) = open(file(&head, &pixel)).unwrap();
        assert_eq!(got, [1023u16, 512, 3].map(u16::to_le_bytes).concat());
    }

    #[test]
    fn runs_can_jump() {
        let colors = [[1, 2, 3, 0], [4, 5, 6, 0]].concat();
        // Two of the second, one jumped over, then one of each.
        let runs = [2, 1, 0, 2, 1, 0, 0, 3, 0, 1, 0, 0, 0, 0, 6, 1, 0, 1];
        let head = [head(6, 2, 8, 1, 2), colors].concat();
        let (got, alpha) = open(file(&head, &runs)).unwrap();
        assert_eq!(alpha, Alpha::Straight);
        let place = |x: usize, y: usize| &got[(y * 6 + x) * 4..][..4];
        assert!((0..6).all(|x| place(x, 0) == [6, 5, 4, 255]));
        assert_eq!(place(1, 1), [6, 5, 4, 255]);
        assert_eq!(place(2, 1), [0; 4]);
        assert_eq!([place(3, 1), place(4, 1)], [[3, 2, 1, 255], [6, 5, 4, 255]]);
    }
}
