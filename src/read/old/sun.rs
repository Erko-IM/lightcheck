//! Sun raster.

use super::{picture, room_for, samples, sized};
use crate::picture::Picture;
use crate::read::{Ask, Error, broken};
use std::borrow::Cow;
use std::sync::Arc;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(&[0x59, 0xa6, 0x6a, 0x95])
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let early = || broken("it ends early");
    let (head, rest) = bytes.split_first_chunk::<32>().ok_or_else(early)?;
    let number = |i: usize| u32::from_be_bytes([0, 1, 2, 3].map(|b| head[i * 4 + b])) as usize;
    let size = sized(number(1), number(2))?;
    let (depth, kind, listed) = (number(3), number(5), number(6));
    if !matches!(depth, 1 | 8 | 24 | 32) || !matches!(kind, 0..=3) {
        return Err(Error::Unknown);
    }
    let (list, data) = rest.split_at_checked(number(7)).ok_or_else(early)?;
    // Rows end on an even byte.
    let row = (size[0] * depth).div_ceil(16) * 2;
    let (data, short) = if kind == 2 {
        let mut whole = room_for([row, size[1]], 1, data.len() * 86)?;
        let full = unpack(data, &mut whole);
        (Cow::from(whole), !full)
    } else {
        // Some don't fill up the last row.
        let last = (size[0] * depth).div_ceil(8);
        (Cow::from(data), data.len() < row * (size[1] - 1) + last)
    };
    ask.go_on()?;

    // All reds of the list come first, then all greens.
    let count = list.len() / 3;
    let color = |v: u8| {
        let i = usize::from(v);
        [0, 1, 2].map(|c| if i < count { list[c * count + i] } else { 0 })
    };
    let listed = listed == 1 && count > 0 && depth <= 8;
    let channels = if listed || depth > 8 { 3 } else { 1 };
    let mut pixels = room_for(size, channels, data.len() / row * size[0] * channels)?;
    let rows = pixels.chunks_exact_mut(size[0] * channels);
    for (out, from) in rows.zip(data.chunks(row)) {
        let out = out.chunks_exact_mut(channels);
        if depth > 8 {
            for (out, p) in out.zip(from.chunks_exact(depth / 8)) {
                let p = &p[p.len() - 3..];
                out.copy_from_slice(&if kind == 3 {
                    [p[0], p[1], p[2]]
                } else {
                    [p[2], p[1], p[0]]
                });
            }
        } else if listed {
            for (out, v) in out.zip(samples(from, depth)) {
                out.copy_from_slice(&color(v));
            }
        } else {
            for (out, v) in out.zip(samples(from, depth)) {
                // Ones are ink.
                out[0] = if depth == 1 { 255 - v * 255 } else { v };
            }
        }
    }
    picture("Sun raster", size, channels, pixels, short, ask)
}

/// 128 starts a run: how many more there are than one, and of what. Nothing
/// more makes it a 128 of its own. Says whether there were enough for all of
/// `out`.
fn unpack(mut from: &[u8], mut out: &mut [u8]) -> bool {
    while !out.is_empty() {
        let (count, value, rest) = match from {
            [128, 0, rest @ ..] => (1, 128, rest),
            [128, more, value, rest @ ..] => (usize::from(*more) + 1, *value, rest),
            [value, rest @ ..] => (1, *value, rest),
            [] => return false,
        };
        let count = count.min(out.len());
        out[..count].fill(value);
        (from, out) = (rest, &mut out[count..]);
    }
    true
}
