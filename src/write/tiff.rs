//! TIFF: strips packed side by side with deflate, which about everything
//! opens, and the photo's Exif among the file's own tags.

use super::Plan;
use super::sheet::{Samples, Sheet};
use crate::exif::{Block, Value};
use crate::read::joined;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use zenflate::{CompressionLevel, Compressor, Unstoppable};

const STRIP: usize = 512 << 10;

pub fn encode(sheet: &Sheet, _: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    file(sheet, stop, u32::MAX.into())
}

/// `most` bytes are what offsets of 4 bytes can reach.
fn file(sheet: &Sheet, stop: &AtomicBool, most: u64) -> Result<Vec<u8>, String> {
    let row = sheet.row() * sheet.bits as usize / 8;
    let rows = (STRIP / row).clamp(1, sheet.size[1]);
    let mut strips: Vec<Vec<u8>> = sheet
        .samples
        .bytes()
        .par_chunks(row * rows)
        .map_init(Packer::new, |packer, strip| {
            if stop.load(Ordering::Relaxed) {
                return Err("stopped".to_string());
            }
            Ok(packer.strip(sheet, strip, row))
        })
        .collect::<Result<_, String>>()?;
    let sizes: Vec<u64> = strips.iter().map(|strip| strip.len() as u64).collect();
    // Offsets are to even places.
    let step = |size: u64| size.next_multiple_of(2);

    // The tags come first, and take as much room whatever the offsets are.
    let nowhere = vec![0; strips.len()];
    let packed: u64 = sizes.iter().copied().map(step).sum();
    let small = start(sheet, rows, &nowhere, &sizes, false).len() as u64;
    let big = small + packed > most;
    let mut at = if big {
        start(sheet, rows, &nowhere, &sizes, true).len() as u64
    } else {
        small
    };
    let offsets: Vec<u64> = sizes
        .iter()
        .map(|&size| {
            at += step(size);
            at - step(size)
        })
        .collect();
    for strip in &mut strips {
        strip.resize(strip.len().next_multiple_of(2), 0);
    }
    strips.insert(0, start(sheet, rows, &offsets, &sizes, big));
    Ok(joined(&strips))
}

/// All that comes before the strips, `big` for a BigTIFF.
fn start(sheet: &Sheet, rows: usize, offsets: &[u64], sizes: &[u64], big: bool) -> Vec<u8> {
    let float = matches!(sheet.samples, Samples::Float(_));
    let each = |value: u16| shorts(&vec![value; sheet.channels]);
    let far = |values: &[u64]| {
        if big {
            very_longs(values)
        } else {
            longs(values)
        }
    };
    let mut tags = vec![
        (254, longs(&[0])),
        (256, longs(&[sheet.size[0] as u64])),
        (257, longs(&[sheet.size[1] as u64])),
        (258, each(sheet.bits as u16)),
        // Deflate.
        (259, shorts(&[8])),
        (262, shorts(&[if sheet.channels == 1 { 1 } else { 2 }])),
        (273, far(offsets)),
        (274, shorts(&[1])),
        (277, shorts(&[sheet.channels as u16])),
        (278, longs(&[rows as u64])),
        (279, far(sizes)),
        // Each sample is stored as the step from the one before.
        (317, shorts(&[if float { 3 } else { 2 }])),
        (339, each(if float { 3 } else { 1 })),
    ];
    if sheet.channels == 4 {
        // The colours aren't multiplied by it.
        tags.push((338, shorts(&[2])));
    }
    if let Some(xmp) = &sheet.xmp {
        tags.push((700, bytes(1, xmp)));
    }
    if let Some(icc) = &sheet.icc {
        tags.push((34675, bytes(7, icc)));
    }
    let exif = sheet.exif.as_deref().and_then(Block::parse);
    let kept = exif.into_iter().flat_map(|block| block.0);
    tags.extend(kept.filter(|(tag, _)| about_the_photo(*tag)));
    // Every file has to say its resolution, and this says nothing.
    for (tag, value) in [(282, ratio(72)), (283, ratio(72)), (296, shorts(&[2]))] {
        if !tags.iter().any(|(there, _)| *there == tag) {
            tags.push((tag, value));
        }
    }
    let mut out = if big {
        b"II\x2b\0\x08\0\0\0\x10\0\0\0\0\0\0\0".to_vec()
    } else {
        b"II\x2a\0\x08\0\0\0".to_vec()
    };
    Block(tags).write_in(&mut out, big);
    out.resize(out.len().next_multiple_of(2), 0);
    out
}

/// Tags that say something about a photo rather than about the file it was
/// in: who, when, with what, the resolution, Windows' own, Exif and place.
fn about_the_photo(tag: u16) -> bool {
    matches!(
        tag,
        270..=272 | 282 | 283 | 296 | 305 | 306 | 315 | 316 | 18246 | 18249
    ) || matches!(tag, 33432 | 34665 | 34853 | 40091..=40095)
}

fn plain(kind: u16, count: usize, bytes: Vec<u8>) -> Value {
    Value::Plain { kind, count, bytes }
}

fn bytes(kind: u16, from: &[u8]) -> Value {
    plain(kind, from.len(), from.to_vec())
}

fn shorts(from: &[u16]) -> Value {
    let bytes = from.iter().flat_map(|v| v.to_le_bytes()).collect();
    plain(3, from.len(), bytes)
}

fn longs(from: &[u64]) -> Value {
    let bytes = from
        .iter()
        .flat_map(|&v| (v as u32).to_le_bytes())
        .collect();
    plain(4, from.len(), bytes)
}

fn very_longs(from: &[u64]) -> Value {
    let bytes = from.iter().flat_map(|v| v.to_le_bytes()).collect();
    plain(16, from.len(), bytes)
}

fn ratio(value: u32) -> Value {
    plain(5, 1, [value.to_le_bytes(), 1u32.to_le_bytes()].concat())
}

struct Packer {
    steps: Vec<u8>,
    /// Doesn't look for what comes again, of which a photo has next to none.
    photo: Compressor,
    drawing: Compressor,
}

impl Packer {
    fn new() -> Packer {
        Packer {
            steps: Vec::new(),
            photo: Compressor::new(CompressionLevel::png(2)),
            drawing: Compressor::new(CompressionLevel::png(9)),
        }
    }

    fn strip(&mut self, sheet: &Sheet, strip: &[u8], row: usize) -> Vec<u8> {
        self.steps.resize(strip.len(), 0);
        let rows = strip
            .chunks_exact(row)
            .zip(self.steps.chunks_exact_mut(row));
        let channels = sheet.channels;
        for (from, to) in rows {
            match sheet.samples {
                Samples::Eight(_) => steps(from, channels, to, u8::wrapping_sub),
                Samples::Sixteen(_) => {
                    let (from, to) = (bytemuck::cast_slice(from), bytemuck::cast_slice_mut(to));
                    steps(from, channels, to, u16::wrapping_sub);
                }
                Samples::Float(_) => float_steps(from, channels, to),
            }
        }
        // Looking for what comes again is ten times the work, and a part of
        // the strip tells whether it is worth it.
        let part = &self.steps[self.steps.len() / 2..];
        let part = &part[..part.len().min(32 << 10)];
        let photo = pack(&mut self.photo, part).len() as f64 * 0.97;
        let worth = photo >= pack(&mut self.drawing, part).len() as f64;
        let packer = if worth {
            &mut self.drawing
        } else {
            &mut self.photo
        };
        pack(packer, &self.steps)
    }
}

/// Each sample as the step from the one before of its channel.
fn steps<T: Copy>(from: &[T], channels: usize, to: &mut [T], less: impl Fn(T, T) -> T) {
    let (first, rest) = to.split_at_mut(channels);
    first.copy_from_slice(&from[..channels]);
    let pairs = from[channels..].iter().zip(from);
    for (to, (&now, &before)) in rest.iter_mut().zip(pairs) {
        *to = less(now, before);
    }
}

/// Floats go byte by byte: all the highest first, and each as the step from
/// the one before.
fn float_steps(from: &[u8], channels: usize, to: &mut [u8]) {
    let count = from.len() / 4;
    let (floats, _) = from.as_chunks::<4>();
    for (i, float) in floats.iter().enumerate() {
        for (b, &byte) in float.iter().rev().enumerate() {
            to[b * count + i] = byte;
        }
    }
    for i in (channels..to.len()).rev() {
        to[i] = to[i].wrapping_sub(to[i - channels]);
    }
}

fn pack(packer: &mut Compressor, from: &[u8]) -> Vec<u8> {
    let mut out = vec![0; Compressor::zlib_compress_bound(from.len())];
    let size = packer
        .zlib_compress(from, &mut out, Unstoppable)
        .expect("room for the most it can get");
    out.truncate(size);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{Kind, Named};
    use crate::picture::{Full, Picture};
    use crate::read::{Ask, Input};
    use std::sync::Arc;

    fn read(bytes: Vec<u8>) -> Picture {
        let input = Input {
            bytes: Arc::new(bytes),
            end: "tif".into(),
        };
        let stop = AtomicBool::new(false);
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &stop,
        };
        input.read(&ask).unwrap()
    }

    fn held(picture: &Picture) -> Vec<u8> {
        let Full::Coded(coded, _) = picture.full() else {
            panic!("held as light")
        };
        let rows = (0..picture.size[1]).flat_map(|y| coded.raw(0, y, picture.size[0]));
        rows.copied().collect()
    }

    #[test]
    fn whole_numbers_come_back_exactly_in_files_of_both_kinds() {
        let stop = AtomicBool::new(false);
        for most in [0, u32::MAX.into()] {
            for (size, channels) in [([1, 1], 1), ([7, 5], 3), ([901, 700], 4), ([3000, 2], 1)] {
                let count = size[0] * size[1] * channels;
                let eight = Samples::Eight((0..count).map(|i| (i * i / 7) as u8).collect());
                let sixteen = Samples::Sixteen((0..count).map(|i| (i * 40_503) as u16).collect());
                for samples in [eight, sixteen] {
                    let sheet = Sheet::of(size, channels, samples);
                    let picture = read(file(&sheet, &stop, most).unwrap());
                    assert_eq!((picture.size, picture.bits), (size, sheet.bits));
                    assert!(
                        held(&picture) == sheet.samples.bytes(),
                        "{size:?} {channels}"
                    );
                }
            }
        }
    }

    #[test]
    fn floats_keep_what_is_brighter_than_white() {
        let values = [0.0, 0.25, 1.0, 7.5, 0.001, 2.0];
        let sheet = Sheet::of([2, 1], 3, Samples::Float(values.to_vec()));
        let picture = read(file(&sheet, &AtomicBool::new(false), 1 << 30).unwrap());
        assert!(picture.float);
        let Kind::Curves([curve, ..]) = &picture.source.kind else {
            panic!("sRGB has curves")
        };
        let mut row = [[0f32; 4]; 2];
        picture.row(0, 0, &mut row);
        for (i, value) in values.into_iter().enumerate() {
            let light = curve.at(value);
            assert!((row[i / 3][i % 3] - light).abs() <= light * 1e-3, "{row:?}");
        }
    }

    #[test]
    fn what_the_photo_says_goes_along() {
        let exif = Block(vec![
            (0x0110, plain(2, 6, b"Camera".to_vec())),
            (0x0112, shorts(&[6])),
            (0x8769, Value::Block(Block(vec![(0x8827, shorts(&[400]))]))),
        ]);
        let mut sheet = Sheet::of([1, 1], 1, Samples::Eight(vec![9]));
        sheet.exif = Some(exif.file());
        sheet.xmp = Some(b"<x/>".to_vec());
        for most in [0, 1 << 30] {
            let picture = read(file(&sheet, &AtomicBool::new(false), most).unwrap());
            assert_eq!(picture.facts.camera.as_deref(), Some("Camera"));
            assert_eq!(picture.facts.iso.as_deref(), Some("ISO 400"));
            assert_eq!(picture.xmp.as_deref(), Some(&b"<x/>"[..]));
            assert_eq!(picture.turn.exif(), 1, "its pixels are upright already");
        }
    }
}
