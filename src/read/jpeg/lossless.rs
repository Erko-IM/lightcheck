//! Lossless JPEG (T.81, annex H), which scanners in hospitals and in museums
//! write: each sample as how far it is from what those around it foretell.

use super::header::{Color, Header, Scan, intervals};
use super::huffman::{Bits, HALF, spent, unstuff};
use super::render::to_rgb;
use crate::read::Error;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// Reads the picture into `out` and says how many rows of it the file has.
pub fn read(
    file: &[u8],
    header: &mut Header,
    first: Scan,
    out: &mut [u16],
    stop: &AtomicBool,
) -> Result<usize, Error> {
    let ([width, height], channels) = (header.size, header.components.len());
    if header.most() != [1, 1] {
        return Err(Error::Unknown);
    }
    out.fill(1 << (header.bits - 1));
    let (mut next, mut found, row) = (Some(first), 0, width * channels);
    // One for all of its components, or one for each.
    for _ in 0..channels {
        let Some(scan) = next else { break };
        let (cuts, end) = intervals(file, &scan);
        let mut clean = Vec::new();
        for cut in cuts {
            clean.clear();
            unstuff(&file[cut.data], &mut clean);
            let end = clean.len() * 8;
            clean.extend_from_slice(&[0; 8]);
            let mut bits = Bits::new(&clean);
            let start = cut.first / width;
            let rows = if scan.restart > 0 {
                scan.restart / width
            } else {
                height
            };
            for y in start..height.min(start + rows) {
                if spent(&clean, bits.position(), end) || stop.load(Ordering::Relaxed) {
                    break;
                }
                let (before, rest) = out.split_at_mut(y * row);
                let above = (y > start).then(|| &before[(y - 1) * row..]);
                line(&mut bits, &scan, header, above, &mut rest[..row]);
                found += 1;
            }
        }
        for part in scan.parts.iter().filter(|_| scan.low > 0) {
            let samples = out.iter_mut().skip(part.component).step_by(channels);
            samples.for_each(|v| *v <<= scan.low);
        }
        next = header.next(end);
    }
    if header.color == Color::YCbCr {
        out.par_chunks_exact_mut(3).for_each(|p| {
            let rgb = to_rgb([p[0], p[1], p[2]].map(i32::from), header.bits);
            p.copy_from_slice(&rgb.map(|v| v as u16));
        });
    }
    Ok(found)
}

/// Reads a row, `above` being the one before it unless the foretelling starts
/// anew.
fn line(bits: &mut Bits, scan: &Scan, header: &Header, above: Option<&[u16]>, out: &mut [u16]) {
    let channels = header.components.len();
    for x in (0..out.len()).step_by(channels) {
        for part in &scan.parts {
            let at = x + part.component;
            let left = at.checked_sub(channels);
            let foretold = match (left, above) {
                (None, None) => 1 << (header.bits - scan.low - 1),
                (Some(left), None) => out[left].into(),
                (None, Some(above)) => above[at].into(),
                (Some(left), Some(above)) => {
                    let [a, b, c] = [out[left], above[at], above[left]].map(i32::from);
                    match scan.band[0] {
                        1 => a,
                        2 => b,
                        3 => c,
                        4 => a + b - c,
                        5 => a + ((b - c) >> 1),
                        6 => b + ((a - c) >> 1),
                        _ => (a + b) >> 1,
                    }
                }
            };
            bits.refill();
            let (value, step) = bits.symbol(&part.dc);
            let change = if step == HALF { 1 << 15 } else { value.into() };
            out[at] = ((foretold + change) & ((1 << header.bits) - 1)) as u16;
        }
    }
}
