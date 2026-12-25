//! Radiance HDR: a byte for each colour and one for the exponent they share.

use super::Plan;
use super::sheet::{Samples, Sheet};
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

pub fn encode(sheet: &Sheet, _: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let Samples::Float(samples) = &sheet.samples else {
        return Err("Radiance HDR takes floating point".into());
    };
    let [width, height] = sheet.size;
    let rows = samples.par_chunks_exact(sheet.row()).map(|row| {
        if stop.load(Ordering::Relaxed) {
            return Err("stopped".to_string());
        }
        let pixels: Vec<[u8; 4]> = row
            .chunks_exact(sheet.channels)
            .map(|p| shared([p[0], p[1], p[2]]))
            .collect();
        Ok(packed(&pixels))
    });
    let rows: Vec<Vec<u8>> = rows.collect::<Result<_, _>>()?;
    let mut out = format!(
        "#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\
         PRIMARIES=0.64 0.33 0.3 0.6 0.15 0.06 0.3127 0.329\n\n-Y {height} +X {width}\n"
    )
    .into_bytes();
    out.reserve(rows.iter().map(Vec::len).sum());
    rows.iter().for_each(|row| out.extend(row));
    Ok(out)
}

/// Three numbers as whole ones out of 256, and the exponent that fits the
/// largest.
fn shared(light: [f32; 3]) -> [u8; 4] {
    let light = light.map(|v| if v > 0.0 { v.min(1e37) } else { 0.0 });
    let largest = light[0].max(light[1]).max(light[2]);
    if largest < 1e-37 {
        return [0; 4];
    }
    let mut exponent = largest.log2().floor() as i32 + 1;
    // Rounding, here or in the logarithm, can take it one too far.
    if (largest * 2f32.powi(8 - exponent)).round() > 255.0 {
        exponent += 1;
    }
    let by = 2f32.powi(8 - exponent);
    let [r, g, b] = light.map(|v| (v * by).round() as u8);
    [r, g, b, (exponent + 128) as u8]
}

/// A row with its channels one after the other, in runs.
fn packed(pixels: &[[u8; 4]]) -> Vec<u8> {
    let width = pixels.len();
    if !(8..0x8000).contains(&width) {
        return pixels.as_flattened().to_vec();
    }
    let mut out = vec![2, 2, (width >> 8) as u8, width as u8];
    for c in 0..4 {
        let row: Vec<u8> = pixels.iter().map(|p| p[c]).collect();
        let (mut at, mut plain) = (0, 0);
        while at < width {
            let next = row[at..].iter().take(127);
            let run = next.take_while(|&&v| v == row[at]).count();
            if run >= 4 || at + run == width {
                for some in row[plain..at].chunks(128) {
                    out.push(some.len() as u8);
                    out.extend(some);
                }
                out.extend([128 + run as u8, row[at]]);
                plain = at + run;
            }
            at += run;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::write::exr::tests::{rows, there_and_back};

    #[test]
    fn light_is_as_near_as_a_byte_gets() {
        for name in ["exr-piz-windows.exr", "exr-zip-chroma.exr"] {
            let [picture, back] = there_and_back(name, "hdr");
            for (row, back) in rows(&picture).iter().zip(rows(&back)) {
                for (p, back) in row.iter().zip(back) {
                    // On white, where it was see-through.
                    let p = [p[0], p[1], p[2]].map(|v| v + 1.0 - p[3]);
                    let near = p[0].max(p[1]).max(p[2]) / 255.0;
                    let far = p.iter().zip(back).any(|(a, b)| (a - b).abs() > near);
                    assert!(!far, "{name}: {back:?} for {p:?}");
                }
            }
        }
    }

    #[test]
    fn runs_and_what_is_between_them_add_up_to_the_row() {
        // Each value again and again, longer than a run can be, and then
        // more different ones than fit together.
        let value = |x: usize| {
            if x < 300 {
                (x / 150) as u8
            } else {
                (x * 7) as u8
            }
        };
        let row: Vec<[u8; 4]> = (0..600).map(|x| [value(x), 5, 0, 129]).collect();
        let packed = packed(&row);
        assert_eq!(packed[..4], [2, 2, 2, 88]);
        let (mut at, mut reds) = (4, Vec::new());
        while reds.len() < 600 {
            let count = usize::from(packed[at]);
            if count > 128 {
                reds.extend(vec![packed[at + 1]; count - 128]);
                at += 2;
            } else {
                reds.extend(&packed[at + 1..][..count]);
                at += 1 + count;
            }
        }
        assert_eq!(reds, row.iter().map(|p| p[0]).collect::<Vec<_>>());
        // The other three are one value each, at most 127 of it at a time.
        assert_eq!(packed.len() - at, 3 * 2 * 5);
        assert_eq!(super::packed(&row[..7]).len(), 28, "too short for runs");
    }

    #[test]
    fn the_largest_number_sets_the_exponent() {
        assert_eq!(shared([1.0, 0.5, 0.0]), [128, 64, 0, 129]);
        assert_eq!(
            shared([0.999, -3.0, 0.25]),
            [128, 0, 32, 129],
            "one too far"
        );
        assert_eq!(shared([1000.0, f32::NAN, 1e-9]), [250, 0, 0, 138]);
        assert_eq!(shared([0.0; 3]), [0; 4]);
    }
}
