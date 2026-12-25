//! For pictures made of measurements, as scanners and telescopes keep them:
//! what lies between two values becomes the shades from black to white.

use super::{Error, room};
use crate::picture::{Alpha, Coded, Sample};
use rayon::prelude::*;

/// A picture whose pixels are worked out one by one, `N` numbers each, which
/// take a byte or, if `deep`, two.
pub fn drawn<const N: usize>(
    [width, height]: [usize; 2],
    deep: bool,
    pixel: impl Fn(usize, usize) -> [u16; N] + Sync,
) -> Result<Coded, Error> {
    let bytes = if deep { 2 } else { 1 };
    let mut out: Vec<u8> = room(width, height, N * bytes)?;
    out.par_chunks_exact_mut(width * N * bytes)
        .enumerate()
        .for_each(|(y, row)| {
            for (x, out) in row.chunks_exact_mut(N * bytes).enumerate() {
                for (to, v) in out.chunks_exact_mut(bytes).zip(pixel(x, y)) {
                    to.copy_from_slice(&v.to_le_bytes()[..bytes]);
                }
            }
        });
    let sample = if deep { Sample::U16 } else { Sample::U8 };
    Ok(Coded::packed(out, width, sample, N, Alpha::None))
}

/// How far a value is from `low` to `high`, 0 to 1. What isn't a number stays
/// none, and becomes black.
pub fn between(v: f64, [low, high]: [f64; 2]) -> f64 {
    ((v - low) / (high - low)).clamp(0.0, 1.0)
}

/// A part of white in 16 bits.
pub fn shade(part: f64) -> u16 {
    (part * 65535.0 + 0.5) as u16
}
