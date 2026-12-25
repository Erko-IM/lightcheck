//! PCX, from PC Paintbrush, and DCX, several of them in one file. Each row
//! is a row of every plane in turn, and a pixel its bits from all of them.

use super::{picture, room_for, samples, sized};
use crate::picture::Picture;
use crate::read::{Ask, Error, broken};
use std::sync::Arc;

const MANY: &[u8] = &[0xb1, 0x68, 0xde, 0x3a];

pub fn knows(bytes: &[u8], end: &str) -> bool {
    let packed = |by: &u8| *by == 1 || *by == 0 && end == "pcx";
    bytes.starts_with(MANY) || matches!(bytes, [10, 0 | 2..=5, by, 1 | 2 | 4 | 8, ..] if packed(by))
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let mut starts = vec![0];
    if let Some(list) = bytes.strip_prefix(MANY) {
        let all = list.as_chunks().0.iter().take(1024);
        let all = all.map(|&four| u32::from_le_bytes(four) as usize);
        starts = all.take_while(|&start| start > 0).collect();
    }
    let page = starts.get(ask.page).or(starts.first());
    let start = *page.ok_or_else(|| broken("there is no picture in it"))?;
    let later = starts.iter().copied().filter(|&other| other > start);
    let end = later.min().unwrap_or(bytes.len()).min(bytes.len());
    let file = bytes.get(start..end).unwrap_or_default();
    let mut picture = one(file, ask)?;
    picture.pages = starts.len();
    Ok(picture)
}

fn one(file: &[u8], ask: &Ask) -> Result<Picture, Error> {
    let (head, data) = file
        .split_first_chunk::<128>()
        .ok_or_else(|| broken("it ends early"))?;
    let number = |at: usize| usize::from(u16::from_le_bytes([head[at], head[at + 1]]));
    let size = sized(
        (number(8) + 1).saturating_sub(number(4)),
        (number(10) + 1).saturating_sub(number(6)),
    )?;
    let (bits, planes) = (usize::from(head[3]), usize::from(head[65]));
    let deep = bits == 8 && matches!(planes, 3 | 4);
    if !matches!(bits, 1 | 2 | 4 | 8) || planes == 0 || !deep && bits * planes > 8 {
        return Err(Error::Unknown);
    }
    let mut stride = number(66);
    if stride * 8 < size[0] * bits {
        // It has been seen wrong, and then this is what it should be.
        stride = (size[0] * bits).div_ceil(16) * 2;
    }
    let row = stride * planes;
    let mut raw = room_for([row, size[1]], 1, data.len() * 32)?;
    let mut left = data.iter();
    let full = if head[2] == 0 {
        let some = data.len().min(raw.len());
        raw[..some].copy_from_slice(&data[..some]);
        left = data[some..].iter();
        some == raw.len()
    } else {
        unpack(&mut left, &mut raw)
    };
    // The list of colours comes last.
    let listed = !deep && bits * planes > 4;
    let cut = listed && matches!(left.as_slice(), [12, list @ ..] if list.len() < 768);
    ask.go_on()?;

    let list = list(file, head, bits * planes);
    let channels = if deep { planes } else { 3 };
    let mut pixels = room_for(size, channels, usize::MAX)?;
    let rows = pixels.chunks_exact_mut(size[0] * channels);
    let mut places = vec![0u8; size[0]];
    for (out, from) in rows.zip(raw.chunks_exact(row)) {
        if deep {
            for (c, plane) in from.chunks_exact(stride).enumerate() {
                for (out, &v) in out.chunks_exact_mut(channels).zip(plane) {
                    out[c] = v;
                }
            }
            continue;
        }
        places.fill(0);
        for (p, plane) in from.chunks_exact(stride).enumerate() {
            for (place, v) in places.iter_mut().zip(samples(plane, bits)) {
                *place |= v << (p * bits);
            }
        }
        for (out, &place) in out.as_chunks_mut().0.iter_mut().zip(&places) {
            *out = list[usize::from(place)];
        }
    }
    picture("PCX", size, channels, pixels, !full || cut, ask)
}

/// The colours that the pixels are places in a list of.
fn list(file: &[u8], head: &[u8; 128], bits: usize) -> Vec<[u8; 3]> {
    let gray = |count: usize| (0..count).map(move |i| [(i * 255 / (count - 1)) as u8; 3]);
    if bits == 1 {
        return gray(2).collect();
    }
    if bits > 4 {
        // At the very end, after a 12.
        let list = file.last_chunk::<769>().filter(|list| list[0] == 12);
        return list.map_or_else(
            || gray(256).collect(),
            |list| list[1..].as_chunks().0.to_vec(),
        );
    }
    let own = head[16..64].as_chunks().0;
    let none = head[1] == 3 || own.iter().all(|color| *color == own[0]);
    if none {
        STANDARD.to_vec()
    } else {
        own.to_vec()
    }
}

/// What a PC showed where a file doesn't say otherwise.
const STANDARD: [[u8; 3]; 16] = [
    [0, 0, 0],
    [0, 0, 170],
    [0, 170, 0],
    [0, 170, 170],
    [170, 0, 0],
    [170, 0, 170],
    [170, 85, 0],
    [170, 170, 170],
    [85, 85, 85],
    [85, 85, 255],
    [85, 255, 85],
    [85, 255, 255],
    [255, 85, 85],
    [255, 85, 255],
    [255, 255, 85],
    [255, 255, 255],
];

/// A byte with its top two bits set says how often the one after it repeats.
/// Says whether there were enough for all of `out`.
fn unpack(from: &mut std::slice::Iter<u8>, mut out: &mut [u8]) -> bool {
    while !out.is_empty()
        && let Some(&byte) = from.next()
    {
        let (count, value) = if byte < 0xc0 {
            (1, byte)
        } else {
            (usize::from(byte & 0x3f), from.next().copied().unwrap_or(0))
        };
        let count = count.min(out.len());
        out[..count].fill(value);
        out = &mut out[count..];
    }
    out.is_empty()
}
