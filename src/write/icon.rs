//! A Windows icon: the picture in each usual size it is large enough for, in
//! the middle of a clear square.

use super::sheet::{Samples, Sheet};
use super::{Plan, bmp, find, png};
use crate::color::{Named, Source, Table};
use crate::picture::{About, Alpha, Coded, Full, Picture, Sample};
use std::sync::atomic::AtomicBool;

const SIDES: [usize; 7] = [256, 128, 64, 48, 32, 24, 16];

pub fn encode(sheet: &Sheet, _: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let alpha = if sheet.channels == 4 {
        Alpha::Straight
    } else {
        Alpha::None
    };
    let source = Source::named(Named::Srgb);
    let table = Table::of_bits(&source, 8);
    let coded = Coded::packed(sheet.eight()?.to_vec(), sheet.size[0], Sample::U8, 3, alpha);
    let about = About {
        bits: 8,
        ..About::default()
    };
    let picture = Picture::new(sheet.size, source, Full::Coded(coded, table), about);

    let longest = sheet.size[0].max(sheet.size[1]).max(16);
    let bodies: Vec<(usize, Vec<u8>)> = SIDES
        .into_iter()
        .filter(|&side| side <= longest)
        .map(|side| Ok((side, body(&picture, side, stop)?)))
        .collect::<Result<_, String>>()?;
    let mut out = vec![0, 0, 1, 0, bodies.len() as u8, 0];
    let mut start = 6 + bodies.len() * 16;
    for (side, body) in &bodies {
        // A side of 256 is said as 0. Then one plane of 32 bits.
        out.extend([*side as u8, *side as u8, 0, 0, 1, 0, 32, 0]);
        out.extend((body.len() as u32).to_le_bytes());
        out.extend((start as u32).to_le_bytes());
        start += body.len();
    }
    out.extend(bodies.into_iter().flat_map(|(_, body)| body));
    Ok(out)
}

/// The picture in one size. Old programs know only bitmaps, except of the
/// largest, which was a PNG from the start.
fn body(picture: &Picture, side: usize, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let plan = Plan {
        longest: Some(side as u32),
        ..Plan::new("png")
    };
    let kind = find("png").ok_or("PNG is missing")?;
    let small = Sheet::new(picture, &plan, kind, 0, stop)?;
    let square = squared(&small, side)?;
    if side == 256 {
        let sheet = Sheet {
            size: [side; 2],
            channels: 4,
            samples: Samples::Eight(square),
            ..small
        };
        return png::encode(&sheet, &plan, stop);
    }
    let pixels = bmp::rows(&square, [side; 2], 4);
    // Its height is that of the picture and the mask together.
    let mut out = bmp::head(bmp::SHORT, [side, side * 2], 32, pixels.len());
    out.extend(pixels);
    // The mask has a bit for each pixel that is clear, for programs that
    // don't know alpha.
    for row in square.chunks_exact(side * 4).rev() {
        let clear = |bits: u8, p: &[u8; 4]| bits << 1 | u8::from(p[3] < 128);
        let eights = row.as_chunks::<32>().0.iter();
        out.extend(eights.map(|eight| eight.as_chunks().0.iter().fold(0, clear)));
        out.resize(out.len().next_multiple_of(4), 0);
    }
    Ok(out)
}

/// Its pixels in the middle of a clear square.
fn squared(small: &Sheet, side: usize) -> Result<Vec<u8>, String> {
    let [left, top] = small.size.map(|length| (side - length) / 2);
    let mut out = vec![0; side * side * 4];
    let rows = out.chunks_exact_mut(side * 4).skip(top);
    for (to, from) in rows.zip(small.eight()?.chunks_exact(small.row())) {
        let to = to[left * 4..].as_chunks_mut::<4>().0;
        for (to, from) in to.iter_mut().zip(from.chunks_exact(small.channels)) {
            to[3] = 255;
            to[..from.len()].copy_from_slice(from);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::{Ask, Input};
    use std::sync::Arc;

    /// Each size's pixels, red, green, blue and alpha.
    fn sizes(sheet: &Sheet) -> Vec<(usize, Vec<[u8; 4]>)> {
        let stop = AtomicBool::new(false);
        let bytes = Arc::new(encode(sheet, &Plan::new("ico"), &stop).unwrap());
        let read = |page: usize| {
            let input = Input {
                bytes: Arc::clone(&bytes),
                end: "ico".into(),
            };
            let ask = Ask {
                page,
                untagged: Named::Srgb,
                stop: &stop,
            };
            input.read(&ask).unwrap()
        };
        let one = |page: usize| {
            let picture = read(page);
            let Full::Coded(coded, _) = picture.full() else {
                panic!("held as light")
            };
            let rows = (0..picture.size[1]).flat_map(|y| coded.raw(0, y, picture.size[0]));
            let bytes: Vec<u8> = rows.copied().collect();
            (picture.size[0], bytes.as_chunks().0.to_vec())
        };
        (0..read(0).pages).map(one).collect()
    }

    #[test]
    fn a_large_picture_comes_in_every_size() {
        let red = [200, 20, 10].repeat(300 * 150);
        let sizes = sizes(&Sheet::of([300, 150], 3, Samples::Eight(red)));
        let sides: Vec<usize> = sizes.iter().map(|(side, _)| *side).collect();
        assert_eq!(sides, SIDES);
        for (side, pixels) in sizes {
            for (i, p) in pixels.into_iter().enumerate() {
                let there = (side / 4..side * 3 / 4).contains(&(i / side));
                let wanted = if there { [200, 20, 10, 255] } else { [0; 4] };
                assert_eq!(p, wanted, "{side} {i}");
            }
        }
    }

    #[test]
    fn a_small_one_sits_in_the_middle_as_it_is() {
        let samples: Vec<u8> = (1..=6 * 4 * 4).collect();
        let sizes = sizes(&Sheet::of([6, 4], 4, Samples::Eight(samples.clone())));
        let [(16, pixels)] = &sizes[..] else {
            panic!("{} sizes", sizes.len())
        };
        for (y, row) in samples.as_chunks::<24>().0.iter().enumerate() {
            assert_eq!(pixels[(6 + y) * 16 + 5..][..6].concat(), row);
        }
        assert_eq!(pixels.iter().filter(|p| p[3] > 0).count(), 24);
    }
}
