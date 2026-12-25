//! ILBM and its kin, the pictures of the Amiga: a bit of each pixel in each
//! of up to eight planes, or of 24. They sit in IFF, a file of chunks.

use super::{picture, room_for, samples, sized};
use crate::picture::Picture;
use crate::read::{Ask, Error, broken, tiff};
use std::sync::Arc;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    kind(bytes).is_some()
}

/// Planes row by row, whole bytes, or planes one after another.
fn kind(bytes: &[u8]) -> Option<&[u8]> {
    let kind = bytes.strip_prefix(b"FORM")?.get(4..8)?;
    matches!(kind, b"ILBM" | b"PBM " | b"ACBM").then_some(kind)
}

/// The first chunk of a name.
fn chunk<'a>(mut file: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    file = file.get(12..)?;
    loop {
        let (head, rest) = file.split_first_chunk::<8>()?;
        let length = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;
        if head.starts_with(name) {
            return Some(&rest[..length.min(rest.len())]);
        }
        file = rest.get(length.checked_next_multiple_of(2)?..)?;
    }
}

/// The old hardware's ways to more colours than there are planes for.
const HOLD: u32 = 0x800;
const HALF: u32 = 0x80;

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let kind = kind(&bytes).ok_or(Error::Unknown)?;
    let head = chunk(&bytes, b"BMHD").and_then(|head| head.first_chunk::<20>());
    let head = head.ok_or_else(|| broken("it doesn't say how large it is"))?;
    let number = |at: usize| usize::from(u16::from_be_bytes([head[at], head[at + 1]]));
    let size = sized(number(0), number(2))?;
    let (planes, mask, packed) = (usize::from(head[8]), head[9] == 1, head[10]);
    let bytewise = kind == b"PBM ";
    let supported = if bytewise {
        planes == 8
    } else {
        matches!(planes, 1..=8 | 24 | 32)
    };
    // Colours that change from row to row are lost on a reader that doesn't
    // know of them.
    let shifting = [b"PCHG", b"SHAM", b"CTBL"]
        .iter()
        .any(|name| chunk(&bytes, name).is_some());
    if !supported || packed > 1 || shifting {
        return Err(Error::Unknown);
    }
    let body = chunk(&bytes, if kind == b"ACBM" { b"ABIT" } else { b"BODY" });
    let body = body.ok_or_else(|| broken("there is no picture in it"))?;

    let plane = size[0].div_ceil(16) * 2;
    let row = if bytewise {
        size[0].next_multiple_of(2)
    } else {
        plane * (planes + usize::from(mask))
    };
    let mut raw = room_for([row, size[1]], 1, body.len() * 64)?;
    let full = if packed == 1 {
        tiff::unpack_bits(body, &mut raw)
    } else {
        let some = body.len().min(raw.len());
        raw[..some].copy_from_slice(&body[..some]);
        some == raw.len()
    };
    ask.go_on()?;

    let mode = chunk(&bytes, b"CAMG").and_then(|mode| mode.first_chunk());
    let mode = mode.map_or(0, |mode| u32::from_be_bytes(*mode));
    let list = list(
        chunk(&bytes, b"CMAP").unwrap_or_default(),
        planes.min(8),
        mode,
    );
    let channels = if planes == 32 { 4 } else { 3 };
    let mut pixels = room_for(size, channels, usize::MAX)?;
    let mut values = vec![0u32; size[0]];
    for (y, out) in pixels.chunks_exact_mut(size[0] * channels).enumerate() {
        values.fill(0);
        if bytewise {
            let from = &raw[y * row..][..row];
            values
                .iter_mut()
                .zip(from)
                .for_each(|(to, &v)| *to = v.into());
        } else {
            for p in 0..planes {
                let at = if kind == b"ACBM" {
                    (p * size[1] + y) * plane
                } else {
                    y * row + p * plane
                };
                let bits = samples(raw.get(at..at + plane).unwrap_or_default(), 1);
                values
                    .iter_mut()
                    .zip(bits)
                    .for_each(|(to, bit)| *to |= u32::from(bit) << p);
            }
        }
        let out = out.chunks_exact_mut(channels).zip(&values);
        if planes > 8 {
            out.for_each(|(out, v)| out.copy_from_slice(&v.to_le_bytes()[..channels]));
        } else if mode & HOLD != 0 && planes > 4 {
            hold(out, &list, planes);
        } else {
            out.for_each(|(out, &v)| out.copy_from_slice(&list[v as usize]));
        }
    }
    picture("ILBM", size, channels, pixels, !full, ask)
}

/// Hold and modify: a pixel is a colour of the list, or the one to its left
/// with its red, green or blue set anew.
fn hold<'a>(
    pixels: impl Iterator<Item = (&'a mut [u8], &'a u32)>,
    list: &[[u8; 3]],
    planes: usize,
) {
    let bits = if planes > 6 { 6 } else { 4 };
    let top = (1 << bits) - 1;
    let mut color = list[0];
    for (out, &v) in pixels {
        let value = v & top;
        let new = (value * 255 / top) as u8;
        match v >> bits {
            0 => color = list[value as usize],
            1 => color[2] = new,
            2 => color[0] = new,
            _ => color[1] = new,
        }
        out.copy_from_slice(&color);
    }
}

/// 256 colours, whatever the file has.
fn list(stored: &[u8], planes: usize, mode: u32) -> Vec<[u8; 3]> {
    let mut list = stored.as_chunks().0.to_vec();
    if list.is_empty() {
        let top = (1 << planes) - 1;
        list = (0..=top).map(|i| [(i * 255 / top) as u8; 3]).collect();
    }
    // Colours were of four bits each, and early programs left the lower half
    // of the byte empty.
    if list.iter().flatten().all(|v| v & 15 == 0) {
        list.iter_mut().flatten().for_each(|v| *v |= *v >> 4);
    }
    if mode & HALF != 0 && planes == 6 {
        list.resize(32, [0; 3]);
        list.extend_from_within(..);
        list[32..].iter_mut().flatten().for_each(|v| *v /= 2);
    }
    list.resize(256, [0; 3]);
    list
}
