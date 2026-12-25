//! TGA, also called Targa: any row or column first, whole or in runs, with a
//! list of colours or without.

use super::{room_for, sized};
use crate::picture::{About, Alpha, Coded, Picture, Sample, Turn};
use crate::read::{Ask, Error, broken, convert};
use rayon::prelude::*;
use std::borrow::Cow;
use std::sync::Arc;

/// At the end of files since 1989. Older ones have nothing to tell them by.
const SIGNATURE: &[u8] = b"TRUEVISION-XFILE.\0";

pub fn knows(bytes: &[u8], end: &str) -> bool {
    (matches!(end, "tga" | "icb" | "vda" | "vst") || bytes.ends_with(SIGNATURE))
        && Header::new(bytes).is_some()
}

const LIST: u8 = 1;
const COLORS: u8 = 2;
const GRAYS: u8 = 3;

struct Header {
    size: [usize; 2],
    kind: u8,
    /// Whether pixels that repeat are stored once.
    runs: bool,
    /// Bytes a pixel takes, or its place in the list of colours.
    bytes: usize,
    /// How far into the list the first colour stored is, how many there are,
    /// and bytes for each.
    list: [usize; 3],
    /// Where the list starts, or the pixels if there is none.
    start: usize,
    flags: u8,
}

impl Header {
    fn new(bytes: &[u8]) -> Option<Header> {
        let head: &[u8; 18] = bytes.first_chunk()?;
        let number = |at: usize| usize::from(u16::from_le_bytes([head[at], head[at + 1]]));
        let kind = head[2] & !8;
        let fits = match (kind, head[16]) {
            (LIST, 8 | 15 | 16) => head[1] == 1 && matches!(head[7], 15 | 16 | 24 | 32),
            (COLORS, 15 | 16 | 24 | 32) | (GRAYS, 8 | 16) => head[1] <= 1,
            _ => false,
        };
        let size = [number(12), number(14)];
        (fits && size[0] > 0 && size[1] > 0).then(|| Header {
            size,
            kind,
            runs: head[2] & 8 != 0,
            bytes: usize::from(head[16]).div_ceil(8),
            list: [
                number(3),
                if head[1] == 1 { number(5) } else { 0 },
                usize::from(head[7]).div_ceil(8),
            ],
            start: 18 + usize::from(head[0]),
            flags: head[17],
        })
    }

    /// What the last of its channels is. The end of the file may know more
    /// than the header.
    fn alpha(&self, bytes: &[u8]) -> Alpha {
        let more = bytes
            .strip_suffix(SIGNATURE)
            .and_then(|b| b.last_chunk::<8>())
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
            .filter(|&at| at > 0)
            .and_then(|at| bytes.get(at.checked_add(494)?));
        match more {
            Some(1 | 2) => Alpha::None,
            Some(4) => Alpha::Multiplied,
            // Photoshop says 0, for none, where there is one.
            _ if self.kind == LIST || self.flags & 15 > 0 => Alpha::Straight,
            _ => Alpha::None,
        }
    }
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let head = Header::new(&bytes).ok_or(Error::Unknown)?;
    let size = sized(head.size[0], head.size[1])?;
    let early = || broken("it ends early");
    let rest = bytes.get(head.start..).ok_or_else(early)?;
    let [first, count, each] = head.list;
    let (list, data) = rest.split_at_checked(count * each).ok_or_else(early)?;
    let list: Vec<[u8; 4]> = list.chunks_exact(each.max(1)).map(color).collect();

    let unit = head.bytes;
    let row = size[0] * unit;
    let (data, short) = if head.runs {
        let mut whole = room_for(size, unit, data.len() * 128)?;
        let full = unpack(data, unit, &mut whole);
        (Cow::from(whole), !full)
    } else {
        (Cow::from(data), data.len() < row * size[1])
    };
    ask.go_on()?;

    let gray = head.kind == GRAYS;
    let channels = match head.kind {
        GRAYS => unit,
        LIST if each == 4 => 4,
        COLORS if unit == 4 => 4,
        _ => 3,
    };
    let mut pixels = room_for(size, channels, data.len() / unit * channels)?;
    let rows = pixels.par_chunks_exact_mut(size[0] * channels);
    rows.zip(data.par_chunks(row)).for_each(|(out, from)| {
        if gray {
            out[..from.len()].copy_from_slice(from);
            return;
        }
        for (out, p) in out.chunks_exact_mut(channels).zip(from.chunks_exact(unit)) {
            let p = if head.kind == LIST {
                let at = p.iter().rev().fold(0, |at, &b| at << 8 | usize::from(b));
                let at = at.wrapping_sub(first);
                list.get(at).copied().unwrap_or([0, 0, 0, 255])
            } else {
                color(p)
            };
            out.copy_from_slice(&p[..channels]);
        }
    });

    let mut alpha = head.alpha(&bytes);
    // Many programs say there is one and leave it empty.
    if alpha != Alpha::None {
        let there = |row: &[u8]| row.chunks_exact(channels).any(|p| p[channels - 1] > 0);
        if channels % 2 == 1 || !pixels.par_chunks(size[0] * channels).any(there) {
            alpha = Alpha::None;
        }
    }
    let coded = Coded {
        bytes: Arc::new(pixels),
        start: 0,
        stride: size[0] * channels,
        sample: Sample::U8,
        colors: if gray { 1 } else { 3 },
        channels,
        alpha,
    };
    let about = About {
        format: "TGA",
        bits: 8,
        // Rows go up unless it says otherwise.
        turn: Turn::from_exif([4, 3, 1, 2][usize::from(head.flags >> 4 & 3)]),
        short,
        ..About::default()
    };
    convert::picture(size, coded, None, about, ask)
}

/// A colour as stored, blue first, in two to four bytes. Two hold five bits
/// of each, and one that no two programs agree on.
fn color(from: &[u8]) -> [u8; 4] {
    match *from {
        [b, g, r] => [r, g, b, 255],
        [b, g, r, a] => [r, g, b, a],
        [low, high] => {
            let all = u16::from_le_bytes([low, high]);
            let five = |by: u16| (((all >> by & 31) * 255 + 15) / 31) as u8;
            [five(10), five(5), five(0), 255]
        }
        _ => [0, 0, 0, 255],
    }
}

/// A byte with its top bit set says how often the pixel after it repeats,
/// and one without how many follow. Either may go on into the next row. Says
/// whether there were enough for all of `out`.
fn unpack(mut from: &[u8], unit: usize, mut out: &mut [u8]) -> bool {
    while !out.is_empty() {
        let [head, rest @ ..] = from else {
            return false;
        };
        let count = (usize::from(head & 127) + 1) * unit;
        let count = count.min(out.len());
        let (now, later) = std::mem::take(&mut out).split_at_mut(count);
        if head & 128 == 0 {
            let some = count.min(rest.len());
            now[..some].copy_from_slice(&rest[..some]);
            if some < count {
                return false;
            }
            from = &rest[some..];
        } else {
            let Some((pixel, after)) = rest.split_at_checked(unit) else {
                return false;
            };
            now.chunks_exact_mut(unit)
                .for_each(|p| p.copy_from_slice(pixel));
            from = after;
        }
        out = later;
    }
    true
}
