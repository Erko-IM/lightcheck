//! BMP, not packed, in sRGB. It has room for a profile, but Apple's programs
//! open none that has one, and most others don't look at it.

use super::Plan;
use super::sheet::Sheet;
use rayon::prelude::*;
use std::sync::atomic::AtomicBool;

/// The header every program knows, and the one that can say there is alpha.
pub const SHORT: usize = 40;
const LONG: usize = 124;

pub fn encode(sheet: &Sheet, _: &Plan, _: &AtomicBool) -> Result<Vec<u8>, String> {
    let [w, h] = sheet.size;
    let length = if sheet.channels == 4 { LONG } else { SHORT };
    // Greys are a list of colours.
    let colors = if sheet.channels == 1 { 256 } else { 0 };
    let start = 14 + length + colors * 4;
    let pixels = (w * sheet.channels).next_multiple_of(4) * h;
    let size = u32::try_from(start + pixels).map_err(|_| "BMP can't be larger than 4 GB")?;
    let mut out = Vec::with_capacity(start + pixels);
    out.extend(b"BM");
    out.extend([size, 0, start as u32].map(u32::to_le_bytes).concat());
    out.extend(head(length, sheet.size, sheet.channels * 8, pixels));
    if length == LONG {
        // Where in a pixel red, green, blue and alpha are.
        let masks = [0xff_0000, 0xff00, 0xff, 0xff00_0000u32];
        out.extend(masks.map(u32::to_le_bytes).concat());
        // sRGB, which leaves the rest without a meaning, and that it is a
        // photo.
        out.extend(b"BGRs");
        out.extend([0; 48]);
        out.extend([4, 0, 0, 0].map(u32::to_le_bytes).concat());
    }
    out.extend((0..colors).flat_map(|i| [i as u8, i as u8, i as u8, 0]));
    out.extend(rows(sheet.eight()?, sheet.size, sheet.channels));
    Ok(out)
}

/// What the two headers begin with.
pub fn head(length: usize, [w, h]: [usize; 2], bits: usize, pixels: usize) -> Vec<u8> {
    // Rows as they are, or in the long one as its masks say.
    let packing = if length == LONG { 3 } else { 0 };
    let planes_and_bits = 1 | (bits as u32) << 16;
    // Pixels to a metre, for 72 to an inch.
    let fine = 2835;
    let all = [length as u32, w as u32, h as u32, planes_and_bits, packing];
    let more = [pixels as u32, fine, fine, 0, 0];
    [all, more]
        .concat()
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect()
}

/// Rows from the bottom up, each filled up to four bytes, with blue first.
pub fn rows(samples: &[u8], [w, h]: [usize; 2], channels: usize) -> Vec<u8> {
    let row = (w * channels).next_multiple_of(4);
    let mut out = bytemuck::zeroed_vec(row * h);
    out.par_chunks_exact_mut(row)
        .rev()
        .zip(samples.par_chunks_exact(w * channels))
        .for_each(|(to, from)| {
            to[..from.len()].copy_from_slice(from);
            if channels > 1 {
                to.chunks_exact_mut(channels).for_each(|p| p.swap(0, 2));
            }
        });
    out
}

#[cfg(test)]
mod tests {
    use crate::write::trial::{again, plan, sheet};

    #[test]
    fn every_value_comes_back() {
        for channels in [1, 3, 4] {
            for size in [[1, 1], [5, 3], [130, 70]] {
                let sheet = sheet(size, channels, 8, |i| i * 7 / 3);
                let back = again(&sheet, &plan("bmp", false));
                assert_eq!((back.size, back.channels), (size, channels));
                assert!(back.samples == sheet.samples, "{size:?} {channels}");
            }
        }
    }
}
