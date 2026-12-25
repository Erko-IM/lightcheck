//! Radiance's pictures, which hold light brighter than white: three numbers
//! that share one exponent, each row packed as runs.
//!
//! A header can say by what the light was multiplied since it was measured.
//! That leads back to physical units, not to how the picture is meant to look,
//! so it is left at that, as Radiance's own viewers do.

use super::convert;
use super::{Ask, Error, believable, broken};
use crate::color::{Named, Source};
use crate::exif::Facts;
use crate::picture::{About, Picture, Turn};
use std::sync::Arc;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    // Some programs leave out the first line, but none the format.
    let start = &bytes[..bytes.len().min(1024)];
    bytes.starts_with(b"#?") || start.windows(18).any(|part| part == b"FORMAT=32-bit_rle_")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let head = Head::new(&bytes).ok_or_else(|| broken("its header can't be made out"))?;
    believable(head.size, bytes.len())?;
    let [width, _] = head.size;
    if head.pixels.is_empty() {
        return Err(broken("it ends early"));
    }
    let (rows, short) = split(head.pixels, head.size);
    ask.go_on()?;
    let steps: Vec<f32> = (0..256).map(|e| 2f32.powi(e - 136)).collect();
    let full = convert::rows(head.size, ask, |y, out| {
        let mut pixels = vec![[0; 4]; width];
        unpack(rows.get(y).copied().unwrap_or_default(), &mut pixels);
        for (out, [r, g, b, e]) in out.iter_mut().zip(pixels) {
            // An exponent of zero is black.
            let step = if e == 0 { 0.0 } else { steps[usize::from(e)] };
            *out = [r, g, b, 0].map(|v| f32::from(v) * step);
            out[3] = 1.0;
        }
        Ok(())
    })?;
    let about = About {
        format: "Radiance HDR",
        bits: 16,
        float: true,
        turn: head.turn,
        facts: head.facts,
        short,
        ..Default::default()
    };
    Ok(Picture::new(head.size, head.source, full, about))
}

struct Head<'a> {
    size: [usize; 2],
    turn: Turn,
    source: Source,
    facts: Facts,
    pixels: &'a [u8],
}

impl Head<'_> {
    fn new(bytes: &[u8]) -> Option<Head<'_>> {
        let mut rest = bytes;
        let mut line = || {
            let end = rest.iter().take(1 << 16).position(|&b| b == b'\n')?;
            let line = std::str::from_utf8(&rest[..end]).unwrap_or_default();
            rest = &rest[end + 1..];
            Some(line.trim_end_matches('\r'))
        };
        let mut facts = Facts::default();
        let (mut xyz, mut primaries) = (false, None);
        loop {
            let line = line()?;
            if line.is_empty() {
                break;
            }
            let Some((name, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match name.trim() {
                "FORMAT" => xyz = value == "32-bit_rle_xyze",
                "PRIMARIES" => {
                    let numbers = value.split_whitespace().flat_map(str::parse);
                    let numbers: Vec<f64> = numbers.collect();
                    primaries = numbers.as_chunks().0.try_into().ok();
                }
                "SOFTWARE" => facts.software = Some(value.into()),
                "CAPDATE" => facts.taken = Some(value.replacen(':', "-", 2)),
                _ => {}
            }
        }
        // How the rows lie, then how many there are, and the same for what is
        // in one: "-Y 480 +X 640" from the top down and left to right.
        let mut parts = line()?.split_whitespace();
        let (down, height) = (parts.next()?, parts.next()?.parse().ok()?);
        let (along, width) = (parts.next()?, parts.next()?.parse().ok()?);
        let turn = match (down, along) {
            ("-Y", "+X") => 1,
            ("-Y", "-X") => 2,
            ("+Y", "-X") => 3,
            ("+Y", "+X") => 4,
            ("+X", "-Y") => 5,
            ("-X", "-Y") => 6,
            ("-X", "+Y") => 7,
            ("+X", "+Y") => 8,
            _ => return None,
        };
        let source = if xyz {
            // Radiance's white is as much of each.
            Source::xyz([1.0 / 3.0; 2])
        } else {
            primaries
                .and_then(Source::light)
                .unwrap_or_else(|| Source::linear(Named::Srgb))
        };
        Some(Head {
            size: [width, height],
            turn: Turn::from_exif(turn),
            source,
            facts,
            pixels: rest,
        })
    }
}

/// Whether a row has its channels one after the other, which it says with
/// what can't be a pixel, and its width.
fn apart(row: &[u8], width: usize) -> bool {
    (8..0x8000).contains(&width) && row.starts_with(&[2, 2, (width >> 8) as u8, width as u8])
}

/// The rows, as far as the file goes, and whether that isn't to the last.
fn split(mut pixels: &[u8], [width, height]: [usize; 2]) -> (Vec<&[u8]>, bool) {
    let mut rows = Vec::new();
    while rows.len() < height {
        let size = length(pixels, width).and_then(|size| pixels.split_at_checked(size));
        let Some((row, rest)) = size else {
            rows.push(pixels);
            return (rows, true);
        };
        rows.push(row);
        pixels = rest;
    }
    (rows, false)
}

/// How many bytes the first row takes, `None` if it isn't all there.
fn length(row: &[u8], width: usize) -> Option<usize> {
    let mut at = 0;
    if apart(row, width) {
        at = 4;
        for _ in 0..4 {
            let mut x = 0;
            while x < width {
                let count = usize::from(*row.get(at)?);
                let run = count > 128;
                x += if run { count - 128 } else { count };
                at += if run { 2 } else { 1 + count };
            }
        }
        return Some(at);
    }
    let (mut x, mut shift) = (0, 0);
    while x < width {
        let pixel = row.get(at..at + 4)?;
        at += 4;
        (x, shift) = match pixel {
            &[1, 1, 1, count] if shift < 32 => (x + (usize::from(count) << shift), shift + 8),
            _ => (x + 1, 0),
        };
    }
    Some(at)
}

/// Unpacks one row, as far as it goes.
fn unpack(mut row: &[u8], out: &mut [[u8; 4]]) {
    if apart(row, out.len()) {
        row = &row[4..];
        for c in 0..4 {
            let mut x = 0;
            while x < out.len()
                && let &[count, ref rest @ ..] = row
            {
                let count = usize::from(count);
                if count > 128 {
                    let value = rest.first().copied().unwrap_or(0);
                    out[x..]
                        .iter_mut()
                        .take(count - 128)
                        .for_each(|p| p[c] = value);
                    (x, row) = (x + count - 128, rest.get(1..).unwrap_or_default());
                } else {
                    let (values, rest) = rest.split_at(count.min(rest.len()));
                    out[x..].iter_mut().zip(values).for_each(|(p, &v)| p[c] = v);
                    (x, row) = (x + count, rest);
                }
            }
        }
        return;
    }
    // Pixel by pixel, where one that can't be stands for some more of the
    // last, and another right after it for 256 times as many.
    let (mut x, mut shift) = (0, 0);
    let mut last = [0; 4];
    for &pixel in row.as_chunks().0 {
        let count = match pixel {
            [1, 1, 1, count] if shift < 32 => {
                shift += 8;
                usize::from(count) << (shift - 8)
            }
            _ => {
                (last, shift) = (pixel, 0);
                1
            }
        };
        let Some(rest) = out.get_mut(x..).filter(|rest| !rest.is_empty()) else {
            break;
        };
        rest.iter_mut().take(count).for_each(|p| *p = last);
        x += count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn opened(header: &str, pixels: &[u8]) -> Result<Picture, Error> {
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        read(Arc::new([header.as_bytes(), pixels].concat()), &ask)
    }

    fn row(picture: &Picture, y: usize) -> Vec<[f32; 4]> {
        let mut row = vec![[0f32; 4]; picture.size[0]];
        picture.row(0, y, &mut row);
        row
    }

    #[test]
    fn numbers_and_their_exponent_make_light() {
        let header = "    \nFORMAT=32-bit_rle_rgbe\nEXPOSURE=4\n\n-Y 1 +X 4\n";
        assert!(
            knows(header.as_bytes(), "hdr"),
            "even with a first line of spaces"
        );
        let pixels = [
            128, 64, 0, 129, 128, 128, 128, 135, 9, 9, 9, 0, 255, 255, 255, 255,
        ];
        let picture = opened(header, &pixels).unwrap();
        let light = row(&picture, 0);
        assert_eq!(light[0], [1.0, 0.5, 0.0, 1.0]);
        assert_eq!(light[1], [64.0, 64.0, 64.0, 1.0], "brighter than white");
        assert_eq!(light[2], [0.0, 0.0, 0.0, 1.0], "no exponent is black");
        assert_eq!(light[3][0], 65504.0, "as bright as can be, and finite");
        assert_eq!(picture.source.name, "sRGB linear");
    }

    #[test]
    fn both_ways_of_packing_runs_give_the_same() {
        let header = "#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 2 +X 10\n";
        // The old way: a pixel, 8 more of it, and another.
        let old = [10, 20, 30, 130, 1, 1, 1, 8, 40, 50, 60, 131];
        // The new one: each channel as 9 of one value and 1 of another.
        let mut new = vec![2, 2, 0, 10];
        for [a, b] in [[10, 40], [20, 50], [30, 60], [130, 131]] {
            new.extend([128 + 9, a, 1, b]);
        }
        let picture = opened(header, &[&old[..], &new].concat()).unwrap();
        let (first, second) = (row(&picture, 0), row(&picture, 1));
        assert_eq!(first, second);
        assert_eq!(first[8], first[0]);
        assert_eq!(first[9][2], 60.0 / 32.0);
    }

    #[test]
    fn primaries_and_the_way_rows_lie_are_kept() {
        let head = |line: &str, lie: &str| {
            let header = format!("#?RADIANCE\n{line}\nFORMAT=32-bit_rle_rgbe\n\n{lie}\n");
            opened(&header, &[128, 128, 128, 129].repeat(6)).unwrap()
        };
        let own = "PRIMARIES=0.68 0.32 0.265 0.69 0.15 0.06 0.3127 0.329";
        let picture = head(own, "-X 2 +Y 3");
        assert_eq!(picture.source.name, "Display P3 linear");
        assert_eq!((picture.size, picture.upright()), ([3, 2], [2, 3]));
        assert_eq!(picture.turn, Turn::from_exif(7));
        let none = head("PRIMARIES=0 0 0 0 0 0 0 0", "-Y 2 +X 3");
        assert_eq!(none.source.name, "sRGB linear");
        let xyz = "#?RADIANCE\nFORMAT=32-bit_rle_xyze\n\n-Y 1 +X 1\n";
        let xyz = opened(xyz, &[128, 128, 128, 129]).unwrap();
        let white = crate::color::apply(&xyz.source.to_xyz, [1.0; 3]);
        assert!((white[0] - 0.9642).abs() < 1e-4 && (white[1] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn a_size_too_large_or_nothing_in_it_is_an_error() {
        let header = "#?RADIANCE\n\n-Y 99999999 +X 99999999\n";
        assert!(matches!(opened(header, &[1; 9]), Err(Error::Broken(_))));
        assert!(matches!(
            opened("#?RADIANCE\n\n-Y 1 +X 1\n", &[]),
            Err(Error::Broken(_))
        ));
    }
}
