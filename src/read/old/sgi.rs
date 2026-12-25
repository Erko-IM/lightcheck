//! SGI, whole or in runs: channel after channel, each from the bottom row up.

use super::{room_for, sized};
use crate::picture::{About, Alpha, Coded, Picture, Sample};
use crate::read::{Ask, Error, broken, convert};
use rayon::prelude::*;
use std::sync::Arc;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    matches!(bytes, [1, 0xda, 0 | 1, 1 | 2, 0, 1..=3, ..])
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let early = || broken("it ends early");
    let (head, data) = bytes.split_first_chunk::<512>().ok_or_else(early)?;
    let number = |at: usize| usize::from(u16::from_be_bytes([head[at], head[at + 1]]));
    let (runs, each, sides) = (head[2] == 1, usize::from(head[3]), head[5]);
    let size = sized(number(6), if sides > 1 { number(8) } else { 1 })?;
    let stored = if sides > 2 { number(10) } else { 1 };
    // Lists of colours went out of use before the format got around.
    if stored == 0 || head[104..108] != [0; 4] {
        return Err(Error::Unknown);
    }
    let channels = stored.min(4);
    let most = data.len() * if runs { 64 } else { 1 };
    let mut pixels = room_for(size, channels * each, most)?;

    // Where a row is, and in runs how long, stands in two lists in front.
    let word = |i: usize| -> Option<usize> {
        let four = data.get(i * 4..)?.first_chunk()?;
        Some(u32::from_be_bytes(*four) as usize)
    };
    let place = |i: usize| {
        if runs {
            let start = word(i)?;
            Some((start, start.checked_add(word(i + size[1] * stored)?)?))
        } else {
            let row = size[0] * each;
            Some((head.len() + i * row, head.len() + (i + 1) * row))
        }
    };
    let row = |i: usize| -> Option<&[u8]> {
        let (start, end) = place(i)?;
        bytes.get(start..end.min(bytes.len()))
    };
    let there = |i: usize| place(i).is_some_and(|(_, end)| end <= bytes.len());
    let short = !(0..channels * size[1]).all(there);
    let stride = size[0] * channels * each;
    pixels
        .par_chunks_exact_mut(stride)
        .enumerate()
        .try_for_each(|(y, out)| {
            if y % 64 == 0 {
                ask.go_on()?;
            }
            for c in 0..channels {
                let from = row(c * size[1] + size[1] - 1 - y).unwrap_or_default();
                let places = out.chunks_exact_mut(channels * each);
                let places = places.map(|pixel| &mut pixel[c * each..][..each]);
                if runs {
                    unpack(from, each, places);
                } else {
                    let samples = from.chunks_exact(each);
                    places
                        .zip(samples)
                        .for_each(|(to, v)| to.copy_from_slice(v));
                }
            }
            Ok(())
        })?;

    let colors = if channels < 3 { 1 } else { 3 };
    let alpha = if channels > colors {
        Alpha::Straight
    } else {
        Alpha::None
    };
    let coded = Coded::packed(
        pixels,
        size[0],
        if each == 2 {
            Sample::U16Swapped
        } else {
            Sample::U8
        },
        colors,
        alpha,
    );
    let about = About {
        format: "SGI",
        bits: each as u32 * 8,
        short,
        ..About::default()
    };
    convert::picture(size, coded, None, about, ask)
}

/// Each run starts with a sample of its own: how many follow if its lowest
/// eighth bit is set, how often the next one repeats if not, and the end at
/// zero.
fn unpack<'a>(from: &[u8], each: usize, mut out: impl Iterator<Item = &'a mut [u8]>) {
    let mut from = from.chunks_exact(each);
    while let Some(head) = from.next() {
        let head = head[each - 1];
        let count = usize::from(head & 127);
        if count == 0 {
            break;
        }
        let out = out.by_ref().take(count);
        if head & 128 != 0 {
            out.zip(from.by_ref())
                .for_each(|(to, v)| to.copy_from_slice(v));
        } else if let Some(v) = from.next() {
            out.for_each(|to| to.copy_from_slice(v));
        }
    }
}
