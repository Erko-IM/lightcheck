//! Photoshop's PSD, and PSB, the same for more than it can hold: one picture
//! in runs, which about everything opens.
//!
//! Other programs than Photoshop mostly show the picture that comes last in
//! the file, which is the layers put together, on white. What shows through
//! can't be told from it exactly, so a picture with an alpha is in the file
//! once more, as its only layer.

use super::Plan;
use super::sheet::{Samples, Sheet};
use crate::read::joined;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// The most pixels a side of a PSD has, and of a PSB.
const MOST: usize = 30_000;
const MOST_WIDE: usize = 300_000;
/// Bytes of a file whose sizes all fit in a PSD.
const LARGE: usize = 2 << 30;

pub fn encode(sheet: &Sheet, _: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let longer = sheet.size[0].max(sheet.size[1]);
    if longer > MOST_WIDE {
        return Err(format!(
            "a Photoshop file can't be wider or higher than {MOST_WIDE} pixels"
        ));
    }
    let whole = sheet.samples.bytes().len();
    let times = if sheet.channels == 4 { 2 } else { 1 };
    file(sheet, longer > MOST || whole * times > LARGE, stop)
}

/// `wide` for a PSB, where sizes take twice the bytes.
fn file(sheet: &Sheet, wide: bool, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let [width, height] = sheet.size;
    let channels = sheet.channels;
    let mut start = b"8BPS".to_vec();
    start.extend(if wide { [0, 2] } else { [0, 1] });
    start.extend([0; 6]);
    start.extend((channels as u16).to_be_bytes());
    start.extend((height as u32).to_be_bytes());
    start.extend((width as u32).to_be_bytes());
    start.extend((sheet.bits as u16).to_be_bytes());
    // Grey or RGB, and no list of colours.
    start.extend(if channels == 1 { [0, 1] } else { [0, 3] });
    start.extend([0; 4]);

    let about = [(1039, &sheet.icc), (1058, &sheet.exif), (1060, &sheet.xmp)];
    let mut resources = Vec::new();
    for (id, data) in about {
        if let Some(data) = data {
            resources.extend(b"8BIM");
            resources.extend(u16::to_be_bytes(id));
            // It has no name.
            resources.extend([0; 2]);
            resources.extend((data.len() as u32).to_be_bytes());
            resources.extend(data);
            resources.resize(resources.len().next_multiple_of(2), 0);
        }
    }
    start.extend((resources.len() as u32).to_be_bytes());
    start.extend(resources);

    let mut parts = Vec::new();
    if channels == 4 {
        let planes = (0..channels)
            .map(|c| packed(sheet, c, false, wide, stop))
            .collect::<Result<Vec<_>, _>>()?;
        layer(sheet, wide, planes, &mut start, &mut parts);
    } else {
        size(&mut start, 0, wide);
    }

    // In the merged picture the sizes of all rows come before all of them.
    let planes = (0..channels)
        .map(|c| packed(sheet, c, channels == 4, wide, stop))
        .collect::<Result<Vec<_>, _>>()?;
    parts.push(vec![0, 1]);
    let (sizes, rows): (Vec<_>, Vec<_>) = planes.into_iter().unzip();
    parts.extend(sizes);
    parts.extend(rows);
    parts.insert(0, start);
    Ok(joined(&parts))
}

/// The picture as a layer: what there is to say of it goes at the end of
/// `start`, and its pixels are the first of `parts`.
fn layer(
    sheet: &Sheet,
    wide: bool,
    planes: Vec<(Vec<u8>, Vec<u8>)>,
    start: &mut Vec<u8>,
    parts: &mut Vec<Vec<u8>>,
) {
    let mut about = Vec::new();
    // Below zero, as the picture merged from it has an alpha as well.
    about.extend((-1i16).to_be_bytes());
    let [width, height] = sheet.size.map(|v| (v as u32).to_be_bytes());
    about.extend([[0; 4], [0; 4], height, width].as_flattened());
    about.extend((planes.len() as u16).to_be_bytes());
    // The alpha goes first, by the number -1.
    let order = [3, 0, 1, 2];
    for c in order {
        let id = if c == 3 { -1 } else { c as i16 };
        about.extend(id.to_be_bytes());
        size(&mut about, 2 + planes[c].0.len() + planes[c].1.len(), wide);
    }
    // Normal, fully there, on its own and in sight.
    about.extend(b"8BIMnorm\xff\0\0\0");
    // No mask, no ranges it blends in, and a name.
    about.extend(16u32.to_be_bytes());
    about.extend([0; 8]);
    about.extend(b"\x07Layer 0");
    let mut planes: Vec<_> = planes.into_iter().map(Some).collect();
    for (sizes, rows) in order.into_iter().filter_map(|c| planes[c].take()) {
        parts.extend([vec![0, 1], sizes, rows]);
    }
    let pixels: usize = parts.iter().map(Vec::len).sum();
    let even = (about.len() + pixels).next_multiple_of(2);
    parts.push(vec![0; even - about.len() - pixels]);

    if sheet.bits == 8 {
        // No mask for all layers comes after them.
        let more = if wide { 8 } else { 4 };
        size(start, more + even + 4, wide);
        size(start, even, wide);
        start.extend(about);
        parts.push(vec![0; 4]);
    } else {
        // Those of 16 bits have a place of their own after the usual one,
        // which stays empty, and so has the word on the alpha.
        let layers = even.next_multiple_of(4);
        let more = if wide {
            8 + 4 + 16 + 16
        } else {
            4 + 4 + 12 + 12
        };
        size(start, more + layers, wide);
        size(start, 0, wide);
        start.extend([0; 4]);
        start.extend(b"8BIMMt16");
        size(start, 0, wide);
        start.extend(b"8BIMLr16");
        size(start, layers, wide);
        start.extend(about);
        parts.push(vec![0; layers - even]);
    }
}

fn size(out: &mut Vec<u8>, size: usize, wide: bool) {
    if wide {
        out.extend((size as u64).to_be_bytes());
    } else {
        out.extend((size as u32).to_be_bytes());
    }
}

/// The rows of a channel in runs: the size of each, and then they. Colours
/// `on_white` show it as far as the alpha lets them.
fn packed(
    sheet: &Sheet,
    channel: usize,
    on_white: bool,
    wide: bool,
    stop: &AtomicBool,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let all = sheet.channels;
    let on_white = on_white && channel < 3;
    let rows = (0..sheet.size[1]).into_par_iter().map_init(
        Vec::new,
        |bytes, y| -> Result<Vec<u8>, String> {
            if y % 64 == 0 && stop.load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            bytes.clear();
            let row = y * sheet.row()..(y + 1) * sheet.row();
            match &sheet.samples {
                Samples::Eight(samples) => {
                    let pixels = samples[row].chunks_exact(all);
                    bytes.extend(pixels.map(|p| {
                        if on_white {
                            blended(p[channel].into(), p[3].into(), 255) as u8
                        } else {
                            p[channel]
                        }
                    }));
                }
                Samples::Sixteen(samples) => {
                    let pixels = samples[row].chunks_exact(all);
                    bytes.extend(pixels.flat_map(|p| {
                        let v = if on_white {
                            blended(p[channel].into(), p[3].into(), 65535) as u16
                        } else {
                            p[channel]
                        };
                        v.to_be_bytes()
                    }));
                }
                Samples::Float(_) => return Err("this format takes 8 or 16 bits".into()),
            }
            Ok(runs(bytes))
        },
    );
    let rows = rows.collect::<Result<Vec<_>, _>>()?;
    let mut sizes = Vec::with_capacity(rows.len() * 4);
    for row in &rows {
        if wide {
            sizes.extend((row.len() as u32).to_be_bytes());
        } else {
            sizes.extend((row.len() as u16).to_be_bytes());
        }
    }
    Ok((sizes, joined(&rows)))
}

/// A colour on white, there as much as `alpha` says.
fn blended(v: u64, alpha: u64, top: u64) -> u64 {
    top - ((top - v) * alpha + top / 2) / top
}

/// Apple's PackBits: a count and a byte that comes so many times, or a count
/// and so many bytes as they are.
fn runs(from: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(from.len() + from.len() / 128 + 1);
    let plain = |out: &mut Vec<u8>, bytes: &[u8]| {
        for part in bytes.chunks(128) {
            out.push(part.len() as u8 - 1);
            out.extend(part);
        }
    };
    let (mut at, mut kept) = (0, 0);
    while at < from.len() {
        let value = from[at];
        let same = from[at..].iter().take(128);
        let count = same.take_while(|&&v| v == value).count();
        // Two take as much either way.
        if count > 2 {
            plain(&mut out, &from[kept..at]);
            out.extend([(257 - count) as u8, value]);
            kept = at + count;
        }
        at += count;
    }
    plain(&mut out, &from[kept..]);
    out
}

#[cfg(test)]
mod tests {
    use super::super::trial::{again, plan, sheet};
    use super::*;

    #[test]
    fn runs_are_apples() {
        // The example in Apple's own technical note.
        let from = b"\xaa\xaa\xaa\x80\x00\x2a\xaa\xaa\xaa\xaa\x80\x00\x2a\x22\xaa\xaa\xaa\xaa\xaa\xaa\xaa\xaa\xaa\xaa";
        let to = b"\xfe\xaa\x02\x80\x00\x2a\xfd\xaa\x03\x80\x00\x2a\x22\xf7\xaa";
        assert_eq!(runs(from), to);
        assert_eq!(runs(&[7; 300]), [129, 7, 129, 7, 213, 7]);
        let mixed: Vec<u8> = (0..200).collect();
        let long = runs(&mixed);
        assert_eq!((long.len(), long[0], long[129]), (202, 127, 71));
    }

    #[test]
    fn every_value_comes_back_whatever_shows_through() {
        for wide in [false, true] {
            for (channels, bits) in [(1, 8), (3, 8), (4, 8), (1, 16), (3, 16), (4, 16)] {
                for size in [[1, 1], [7, 5], [260, 3]] {
                    let made = sheet(size, channels, bits, |i| i * i / 7 * 40_503);
                    let bytes = file(&made, wide, &AtomicBool::new(false)).unwrap();
                    assert_eq!(bytes[5], if wide { 2 } else { 1 });
                    let back = crate::write::trial::read(bytes, &plan("psd", false));
                    assert!(back.samples == made.samples, "{size:?} {channels} {bits}");
                }
            }
        }
    }

    #[test]
    fn what_the_photo_says_goes_along() {
        let mut made = sheet([3, 2], 3, 8, |i| i * 9);
        made.icc = crate::color::Source::named(crate::color::Named::DisplayP3).rgb_icc();
        made.exif = Some(b"II\x2a\0\x08\0\0\0\0\0\0\0\0\0".to_vec());
        made.xmp = Some(b"<x/>".to_vec());
        let back = again(&made, &plan("psd", false));
        assert_eq!(back.icc, made.icc);
        assert_eq!(back.xmp, made.xmp);
        assert!(back.exif.is_some());
    }
}
