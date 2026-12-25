//! OpenEXR: light as half floats, which is what everything opens, packed as
//! zlib does sixteen rows at a time.

use super::Plan;
use super::sheet::{Samples, Sheet};
use crate::color::Named;
use flate2::{Compress, Compression, FlushCompress};
use half::f16;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

const ROWS: usize = 16;

pub fn encode(sheet: &Sheet, _: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let Samples::Float(samples) = &sheet.samples else {
        return Err("OpenEXR takes floating point".into());
    };
    let blocks = samples.par_chunks(sheet.row() * ROWS).map(|rows| {
        if stop.load(Ordering::Relaxed) {
            return Err("stopped".to_string());
        }
        Ok(block(rows, sheet.channels, sheet.row()))
    });
    let blocks: Vec<Vec<u8>> = blocks.collect::<Result<_, _>>()?;

    let mut out = header(sheet);
    let mut at = out.len() + blocks.len() * 8;
    for block in &blocks {
        out.extend((at as u64).to_le_bytes());
        at += block.len() + 8;
    }
    out.reserve(at - out.len());
    for (i, block) in blocks.iter().enumerate() {
        out.extend(((i * ROWS) as i32).to_le_bytes());
        out.extend((block.len() as i32).to_le_bytes());
        out.extend(block);
    }
    Ok(out)
}

fn header(sheet: &Sheet) -> Vec<u8> {
    let mut out = vec![0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0];
    let mut say = |name: &str, kind: &str, value: &[u8]| {
        for text in [name, kind] {
            out.extend(text.as_bytes());
            out.push(0);
        }
        out.extend((value.len() as i32).to_le_bytes());
        out.extend(value);
    };
    let mut channels = Vec::new();
    for name in &b"ABGR"[4 - sheet.channels..] {
        // A half float for every pixel.
        channels.extend([*name, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
    }
    channels.push(0);
    say("channels", "chlist", &channels);
    let xy = Named::Srgb.primaries();
    let xy = xy.as_flattened().iter().map(|&v| (v as f32).to_le_bytes());
    let xy: Vec<u8> = xy.flatten().collect();
    say("chromaticities", "chromaticities", &xy);
    say("compression", "compression", &[3]);
    let corner = sheet.size.map(|side| (side as i32 - 1).to_le_bytes());
    let window = [[0; 4], [0; 4], corner[0], corner[1]].concat();
    say("dataWindow", "box2i", &window);
    say("displayWindow", "box2i", &window);
    say("lineOrder", "lineOrder", &[0]);
    say("pixelAspectRatio", "float", &1f32.to_le_bytes());
    say("screenWindowCenter", "v2f", &[0; 8]);
    say("screenWindowWidth", "float", &1f32.to_le_bytes());
    if let Some(xmp) = &sheet.xmp {
        say("xmp", "string", xmp);
    }
    out.push(0);
    out
}

/// Some rows, each a channel after the other in the order of their names.
fn block(rows: &[f32], channels: usize, row: usize) -> Vec<u8> {
    let size = rows.len() * 2;
    let mut raw = Vec::with_capacity(size);
    for row in rows.chunks_exact(row) {
        for c in (0..channels).rev() {
            for pixel in row.chunks_exact(channels) {
                // The colour is multiplied by the alpha.
                let by = if c < 3 && channels == 4 {
                    pixel[3]
                } else {
                    1.0
                };
                raw.extend(f16::from_f32(pixel[c] * by).to_le_bytes());
            }
        }
    }
    // Even bytes and odd ones apart, and of each only the step to it.
    let mut steps = vec![0; size];
    let (even, odd) = steps.split_at_mut(size / 2);
    for ((pair, even), odd) in raw.as_chunks().0.iter().zip(even).zip(odd) {
        [*even, *odd] = *pair;
    }
    let mut last = 128u8;
    for step in &mut steps {
        let value = *step;
        *step = value.wrapping_sub(last).wrapping_add(128);
        last = value;
    }
    let mut packed = Vec::with_capacity(size);
    let done = Compress::new(Compression::new(4), true).compress_vec(
        &steps,
        &mut packed,
        FlushCompress::Finish,
    );
    // What doesn't get smaller is left as it is.
    match done {
        Ok(flate2::Status::StreamEnd) if packed.len() < size => packed,
        _ => raw,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::picture::Picture;
    use crate::read::{Ask, Input};
    use crate::write::{Plan, find};
    use std::path::Path;
    use std::sync::Arc;

    /// A sample, and what comes out of the file it is written to.
    pub fn there_and_back(name: &str, format: &str) -> [Picture; 2] {
        let stop = AtomicBool::new(false);
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &stop,
        };
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        let picture = Input::open(&folder.join(name), ask.stop)
            .unwrap()
            .read(&ask)
            .unwrap();
        let (plan, kind) = (Plan::new(format), find(format).unwrap());
        let sheet = Sheet::new(&picture, &plan, kind, 0, &stop).unwrap();
        let bytes = Arc::new((kind.encode)(&sheet, &plan, &stop).unwrap());
        let end = kind.end.to_string();
        let back = Input { bytes, end }.read(&ask).unwrap();
        assert_eq!(back.size, picture.size);
        [picture, back]
    }

    pub fn rows(picture: &Picture) -> Vec<Vec<[f32; 4]>> {
        let row = |y| {
            let mut row = vec![[0f32; 4]; picture.size[0]];
            picture.row(0, y, &mut row);
            row
        };
        (0..picture.size[1]).map(row).collect()
    }

    #[test]
    fn light_is_written_as_it_is() {
        // Brighter than white, half and all see-through, and more rows than
        // are packed together.
        let [picture, back] = there_and_back("exr-piz-windows.exr", "exr");
        assert_eq!(rows(&picture), rows(&back));
        assert_eq!((back.bits, back.float), (16, true));
        assert_eq!(back.source.name, "sRGB linear");
    }

    #[test]
    fn other_primaries_become_rec_709s() {
        let [picture, back] = there_and_back("exr-pxr24-tiles.exr", "exr");
        assert_eq!(picture.source.name, "Display P3 linear");
        let xyz = |picture: &Picture| {
            let light = rows(picture)[20][20].map(f64::from);
            crate::color::apply(&picture.source.to_xyz, [light[0], light[1], light[2]])
        };
        for (a, b) in xyz(&picture).into_iter().zip(xyz(&back)) {
            assert!((a - b).abs() < 1e-3 * a.abs().max(1.0), "{a} {b}");
        }
    }
}
