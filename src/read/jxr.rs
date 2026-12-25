//! JPEG XR: what Windows, Xbox and graphics drivers save of an HDR screen, and
//! here and there a photo.
//!
//! Its numbers are those of any picture, or they are light, in floating or
//! fixed point, of which 1.0 is a white of 80 nits (scRGB). An HDR screen's
//! white is brighter, and none of these files says by how much. So white is
//! where PQ has it, at 203 nits, and a picture with nothing that bright has
//! its own brightest as white, but never less than 1.0, which is what the
//! number means in every other file.

use super::convert::{self, Way};
use super::{Ask, Error, believable, broken, room};
use crate::color::{HDR_WHITE, Named, Source};
use crate::exif;
use crate::picture::{About, Alpha, Coded, Picture, Sample, Turn};
use crate::tags::Tags;
use half::f16;
use jxr::{ChannelLayout as Layout, DecodeIntoSample, DecodeRequest, JxrView, PixelFormat};
use rayon::prelude::*;
use std::borrow::Cow;
use std::sync::Arc;

/// What Xbox writes for PQ where Exif has a colour space.
const PQ: u64 = 2084;

/// The names of the pixel formats whose colours are multiplied by their alpha:
/// the standard's end in one of three numbers, and Windows has two more.
const MULTIPLIED: ([u8; 15], [u8; 3], [[u8; 16]; 2]) = (
    *b"\x24\xc3\xdd\x6f\x03\x4e\xfe\x4b\xb1\x85\x3d\x77\x76\x8d\xc9",
    [0x10, 0x17, 0x1a],
    [
        *b"\x50\xa6\xc4\x3c\x27\xa5\x37\x4d\xa9\x16\x31\x42\xc7\xeb\xed\xba",
        *b"\xc2\x26\xad\x58\x23\xc6\x9d\x4d\xb3\x20\x38\x7e\x49\xf8\xc4\x42",
    ],
);

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(b"II\xbc\x01")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let (tags, first) = Tags::new(&bytes).ok_or(Error::Unknown)?;
    let ask = &ask.told(Some(&bytes));
    let directory = tags.directory(first);
    let stream = |start, size| {
        let rest = bytes.get(directory.whole(start)? as usize..)?;
        // Microsoft's library says where an alpha ends and not how long it is.
        rest.get(..rest.len().min(directory.whole(size)? as usize))
    };
    let image = stream(0xbcc0, 0xbcc1).ok_or_else(|| broken("it ends early"))?;
    let image = Plane::new(image)?;
    ask.go_on()?;
    // An alpha can be a picture of its own.
    let apart = stream(0xbcc2, 0xbcc3).and_then(|alpha| Plane::new(alpha).ok());
    let apart = apart.filter(|alpha| alpha.goes_with(&image));
    ask.go_on()?;

    let colors = image.colors;
    let name = directory.raw(0xbc01).and_then(|name| name.first_chunk());
    let alpha = if apart.is_none() && !image.alpha {
        Alpha::None
    } else if image.multiplied || name.is_some_and(is_multiplied) {
        Alpha::Multiplied
    } else {
        Alpha::Straight
    };
    let source = if directory.whole(0xa001) == Some(PQ) {
        // The profile beside it has too few steps for the dark shades.
        Source::from_cicp(9, 16)
    } else {
        let icc = directory.raw(0x8773);
        icc.and_then(|icc| convert::profile(icc, colors))
    };
    let turn = directory.whole_or(0xbc02, image.turn.into()) as usize;
    let about = About {
        format: "JPEG XR",
        turn: Turn::from_exif([1, 4, 2, 3, 6, 7, 5, 8].get(turn).copied().unwrap_or(1)),
        facts: exif::read(&bytes).0,
        exif: exif::out_of_tiff(&directory),
        xmp: directory.raw(700).map(<[u8]>::to_vec),
        // An alpha comes last. Colours that end early can't be unpacked.
        short: directory.whole(0xbcc3).is_some_and(|said| {
            // Either where it ends or how long it is.
            let start = directory.whole_or(0xbcc2, 0);
            let end = if said > start { said } else { start + said };
            end > bytes.len() as u64
        }),
        ..Default::default()
    };

    type Number = fn(&[u8], usize) -> f32;
    let number: Option<(Number, u32)> = match image.format {
        PixelFormat::I16(_) => Some((|p, c| f32::from(i16::from_ne_bytes(at(p, c))) / 8192.0, 16)),
        PixelFormat::I32(_) => Some((
            |p, c| i32::from_ne_bytes(at(p, c)) as f32 / 16_777_216.0,
            32,
        )),
        PixelFormat::F16(_) => Some((|p, c| f16::from_ne_bytes(at(p, c)).to_f32(), 16)),
        PixelFormat::F32(_) => Some((|p, c| f32::from_ne_bytes(at(p, c)), 32)),
        _ => None,
    };
    if let Some((number, bits)) = number {
        let each = image.raw.len() / (image.size[0] * image.size[1]);
        let pixel = |i: usize| {
            let p = &image.raw[i * each..][..each];
            let a = match &apart {
                Some(alpha) => number(&alpha.raw, i),
                None if image.alpha => number(p, colors),
                None => 1.0,
            };
            let a = a.clamp(0.0, 1.0);
            // What the numbers mean goes for a colour not multiplied yet.
            let by = if alpha == Alpha::Multiplied && a > 0.0 {
                1.0 / a
            } else {
                1.0
            };
            let [r, g, b] = [0, 1, 2].map(|c| number(p, c.min(colors - 1)) * by);
            [r, g, b, a]
        };
        let about = About {
            bits,
            float: true,
            ..about
        };
        return light(image.size, pixel, source, about, ask);
    }

    let (raw, sample, bits) = match image.format {
        PixelFormat::BitPacked(_) => {
            let pixel = |row: &[u8], x: usize| [255 * (row[x / 8] >> (7 - x % 8) & 1)];
            (spread(&image, pixel)?, Sample::U8, 8)
        }
        PixelFormat::Rgb101010 => {
            let pixel = |row: &[u8], x: usize| {
                let v = u32::from_ne_bytes(at(row, x));
                let [r, g, b] = [v >> 20, v >> 10, v].map(|v| (v as u16 & 1023).to_le_bytes());
                [r[0], r[1], g[0], g[1], b[0], b[1]]
            };
            (spread(&image, pixel)?, Sample::U16, 10)
        }
        PixelFormat::U8(_) => (image.raw, Sample::U8, 8),
        _ => (image.raw, Sample::U16, 16),
    };
    let raw = match apart {
        Some(alpha) => woven(&raw, &alpha.raw, colors * sample.bytes(), sample.bytes())?,
        None => raw,
    };
    let coded = Coded::packed(raw, image.size[0], sample, colors, alpha);
    convert::picture(image.size, coded, source, About { bits, ..about }, ask)
}

fn is_multiplied(name: &[u8; 16]) -> bool {
    let (standard, numbers, others) = &MULTIPLIED;
    name.starts_with(standard) && numbers.contains(&name[15]) || others.contains(name)
}

/// One coded picture with all its numbers unpacked.
struct Plane {
    size: [usize; 2],
    format: PixelFormat,
    colors: usize,
    /// Whether an alpha comes after the colours.
    alpha: bool,
    /// Whether the colours are multiplied by it, or by one that is apart.
    multiplied: bool,
    turn: u8,
    raw: Vec<u8>,
}

impl Plane {
    fn new(stream: &[u8]) -> Result<Plane, Error> {
        let mut stream = Cow::Borrowed(stream);
        let Some(&[ways, more, kind]) = stream.get(9..).and_then(|s| s.first_chunk()) else {
            return Err(broken("it ends early"));
        };
        let (turn, multiplied, alpha) = (ways >> 3 & 7, more & 2 != 0, more & 1 != 0);
        // The decoder refuses colours multiplied by an alpha it can't see.
        if multiplied && !alpha {
            stream.to_mut()[10] &= !2;
        }
        let kind = [kind >> 4, kind & 15];
        let view = JxrView::parse(&stream).map_err(broken)?;
        let size = [view.info().width, view.info().height].map(|side| side as usize);
        believable(size, stream.len())?;
        // Of ink that gave up detail the decoder makes other colours.
        let ink = matches!(kind[0], 4 | 5) && view.info().primary.scaled;
        let (colors, layout) = match (kind[0], alpha) {
            _ if ink => return Err(broken("a kind of JPEG XR that isn't read")),
            (0, false) => (1, Layout::Luma),
            (7, false) => (3, Layout::Rgb),
            (7, true) => (3, Layout::Rgba),
            (4 | 5, false) => (4, Layout::Cmyk),
            (4 | 5, true) => (4, Layout::Cmyka),
            _ => return Err(broken("a kind of JPEG XR that isn't read")),
        };
        let format = match kind {
            [_, 0 | 15] => PixelFormat::BitPacked(layout),
            [_, 1] => PixelFormat::U8(layout),
            [_, 2] => PixelFormat::U16(layout),
            [_, 3] => PixelFormat::I16(layout),
            [_, 4] => PixelFormat::F16(layout),
            [_, 6] => PixelFormat::I32(layout),
            [_, 7] => PixelFormat::F32(layout),
            [7, 9] => PixelFormat::Rgb101010,
            _ => return Err(broken("a kind of JPEG XR that isn't read")),
        };
        let row = format.row_bytes(view.info().width).map_err(broken)?;
        let mut raw = room(row, size[1], 1)?;
        match format {
            PixelFormat::BitPacked(_) | PixelFormat::U8(_) => fill::<u8>(&view, format, &mut raw),
            PixelFormat::U16(_) | PixelFormat::F16(_) => fill::<u16>(&view, format, &mut raw),
            PixelFormat::I16(_) => fill::<i16>(&view, format, &mut raw),
            PixelFormat::I32(_) => fill::<i32>(&view, format, &mut raw),
            PixelFormat::F32(_) => fill::<f32>(&view, format, &mut raw),
            _ => fill::<u32>(&view, format, &mut raw),
        }?;
        Ok(Plane {
            size,
            format,
            colors,
            alpha,
            multiplied,
            turn,
            raw,
        })
    }

    /// Whether it can be the alpha of a picture.
    fn goes_with(&self, image: &Plane) -> bool {
        self.size == image.size
            && (self.colors, self.alpha, image.alpha) == (1, false, false)
            && self.format.storage_kind() == image.format.storage_kind()
            && !matches!(self.format, PixelFormat::BitPacked(_))
    }
}

/// Number `i` of those in `bytes`, `N` bytes each.
fn at<const N: usize>(bytes: &[u8], i: usize) -> [u8; N] {
    bytes.as_chunks().0[i]
}

fn fill<T: DecodeIntoSample + bytemuck::Pod>(
    view: &JxrView,
    format: PixelFormat,
    raw: &mut [u8],
) -> Result<(), Error> {
    let to: &mut [T] = bytemuck::try_cast_slice_mut(raw).map_err(broken)?;
    let request = DecodeRequest::new(format);
    let done = view.decoder().decode_into(&request, to);
    done.map(|_| ()).map_err(broken)
}

/// Every pixel in `N` bytes of its own.
fn spread<const N: usize>(
    image: &Plane,
    pixel: impl Fn(&[u8], usize) -> [u8; N] + Sync,
) -> Result<Vec<u8>, Error> {
    let [w, h] = image.size;
    let mut out = room(w, h, N)?;
    let rows = image.raw.par_chunks_exact(image.raw.len() / h);
    out.par_chunks_exact_mut(w * N)
        .zip(rows)
        .for_each(|(out, row)| {
            for (x, out) in out.as_chunks_mut().0.iter_mut().enumerate() {
                *out = pixel(row, x);
            }
        });
    Ok(out)
}

/// Every pixel's colours, so many bytes, with its alpha after them.
fn woven(colors: &[u8], alpha: &[u8], color: usize, sample: usize) -> Result<Vec<u8>, Error> {
    let mut out = room(alpha.len() / sample, 1, color + sample)?;
    out.par_chunks_exact_mut(color + sample)
        .zip(colors.par_chunks_exact(color))
        .zip(alpha.par_chunks_exact(sample))
        .with_min_len(1 << 14)
        .for_each(|((out, colors), alpha)| {
            out[..color].copy_from_slice(colors);
            out[color..].copy_from_slice(alpha);
        });
    Ok(out)
}

/// A picture of light. `pixel` gives a colour, not multiplied by its alpha
/// yet, and the alpha.
fn light(
    size: [usize; 2],
    pixel: impl Fn(usize) -> [f32; 4] + Sync,
    source: Option<Source>,
    about: About,
    ask: &Ask,
) -> Result<Picture, Error> {
    // A million of its pixels are enough to tell. One in a thousand may be
    // brighter, a sparkle or what the compression left along an edge.
    let count = size[0] * size[1];
    let some = (0..count).into_par_iter().step_by(count.div_ceil(1 << 20));
    let mut some: Vec<f32> = some
        .map(|i| pixel(i)[..3].iter().fold(0.0, |most, v| v.max(most)))
        .collect();
    let near_top = some.len() * 999 / 1000;
    let (_, brightest, _) = some.select_nth_unstable_by(near_top, f32::total_cmp);
    let white = brightest.clamp(1.0, HDR_WHITE / 80.0);

    let source = source.unwrap_or_else(|| Source::linear(Named::Srgb));
    let (way, source) = Way::new(Some(source), 3, ask.untagged)?;
    let full = convert::rows(size, ask, |y, out| {
        let mut from = Vec::with_capacity(size[0] * 3);
        for (x, out) in out.iter_mut().enumerate() {
            *out = pixel(y * size[0] + x);
            from.extend(&out[..3]);
        }
        way.run(3, &from, out)?;
        for p in out.iter_mut() {
            for c in &mut p[..3] {
                *c /= white;
            }
        }
        convert::multiply(out);
        Ok(())
    })?;
    Ok(Picture::new(size, source, full, about))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::Full;
    use std::sync::atomic::AtomicBool;

    fn picture(file: &[u8]) -> Picture {
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        read(Arc::new(file.to_vec()), &ask).unwrap()
    }

    fn pixel(picture: &Picture, x: usize, y: usize) -> [f32; 4] {
        let mut row = [[0.0; 4]];
        picture.row(x, y, &mut row);
        row[0]
    }

    /// The files are made of slopes: red grows to the right and blue to the
    /// left, green down.
    #[test]
    fn light_has_its_white_where_pq_has_it() {
        let picture = picture(include_bytes!("../../testdata/jxr-light.jxr"));
        assert!(picture.float && picture.has_alpha());
        let got = pixel(&picture, 20, 2);
        let nits = [20.0 / 39.0, 2.0 / 29.0, 19.0 / 39.0].map(|v| v * 4.0 * 80.0);
        for (got, nits) in got.into_iter().zip(nits) {
            assert!((got - nits / 203.0).abs() < 0.03, "{got} for {nits} nits");
        }
        assert!((got[3] - 1.0).abs() < 0.01);
    }

    #[test]
    fn dimmer_light_has_its_white_where_it_is_brightest() {
        let picture = picture(include_bytes!("../../testdata/jxr-dim-light.jxr"));
        assert_eq!(picture.bits, 32);
        let all = (0..20).flat_map(|y| (0..30).map(move |x| (x, y)));
        let brightest = all.flat_map(|(x, y)| pixel(&picture, x, y)[..3].to_vec());
        let brightest = brightest.fold(0.0, f32::max);
        assert!((brightest - 1.0).abs() < 0.01, "{brightest}");
    }

    #[test]
    fn whole_numbers_stay_as_they_are() {
        let picture = picture(include_bytes!("../../testdata/jxr-gray-16-bit.jxr"));
        assert_eq!((picture.size, picture.bits), ([33, 29], 16));
        let Full::Coded(coded, _) = picture.full() else {
            panic!("a curve is all there is between these and light")
        };
        assert_eq!(coded.raw(20, 1, 1), 40959u16.to_ne_bytes());
        assert_eq!(coded.raw(32, 28, 1), 65535u16.to_ne_bytes());
    }
}
