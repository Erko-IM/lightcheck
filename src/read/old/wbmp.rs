//! WBMP, black and white for the first telephones with a screen.

use super::{picture, room_for, samples, sized};
use crate::picture::Picture;
use crate::read::{Ask, Error, broken};
use std::sync::Arc;

/// There is no signature, only two zeros every file starts with.
pub fn knows(bytes: &[u8], end: &str) -> bool {
    end == "wbmp" && bytes.starts_with(&[0, 0])
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let mut rest = &bytes[2..];
    let (width, height) = (number(&mut rest)?, number(&mut rest)?);
    let size = sized(width, height)?;
    let mut pixels = room_for(size, 1, rest.len() * 8)?;
    let row = width.div_ceil(8);
    let rows = rest.chunks(row);
    for (row, out) in rows.zip(pixels.chunks_exact_mut(width)) {
        for (bit, out) in samples(row, 1).zip(out) {
            *out = bit * 255;
        }
    }
    picture("WBMP", size, 1, pixels, rest.len() < row * height, ask)
}

/// Seven bits a byte, and the top one says whether another follows.
fn number(rest: &mut &[u8]) -> Result<usize, Error> {
    let mut value = 0;
    for _ in 0..4 {
        let (&byte, after) = rest.split_first().ok_or_else(|| broken("it ends early"))?;
        *rest = after;
        value = value << 7 | usize::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(broken("it has no size"))
}
