//! DirectX's textures, as games have them: plain pixels, or squares of them
//! packed into 8 or 16 bytes each. Every side of a cube, every one of an array
//! and every slice of a volume is a page.

use super::convert;
use super::{Ask, Error, believable, broken, room};
use crate::color::{Named, Source};
use crate::picture::{About, Alpha, Coded, Picture, Sample};
use dds::header::{AlphaMode, ParseOptions};
use dds::{
    Channels, ColorFormat, DataLayout, DecodeOptions, Decoder, Format, ImageViewMut, Offset,
    Precision, Size, decode_rect,
};
use rayon::prelude::*;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{self, AtomicBool};

/// Rows unpacked together: whole squares, whichever of their heights they have.
const ROWS: usize = 120;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(b"DDS ")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let options = ParseOptions::new_permissive(Some(bytes.len() as u64));
    let decoder = Decoder::new_with_options(Cursor::new(&bytes[..]), &options);
    let mut decoder = match decoder {
        Ok(decoder) => decoder,
        Err(why) => return masked(&bytes, ask).unwrap_or(Err(broken(why))),
    };
    let pages = match decoder.layout() {
        DataLayout::Texture(_) => 1,
        DataLayout::Volume(volume) => volume.main().depth() as usize,
        DataLayout::TextureArray(array) => array.len(),
    };
    let page = if ask.page < pages { ask.page } else { 0 };
    for _ in 0..page {
        decoder.skip_surface().map_err(broken)?;
        decoder.skip_mipmaps().map_err(broken)?;
    }
    let (whole, format) = (decoder.main_size(), decoder.format());
    let size = [whole.width as usize, whole.height as usize];
    believable(size, bytes.len())?;
    let header = decoder.header();
    let (marked, mode) = (header.is_srgb(), header.alpha_mode());
    let start = decoder.into_reader().position() as usize;
    let surface = bytes.get(start..).unwrap_or_default();
    let surface = match format {
        Format::BC3_UNORM
        | Format::BC3_UNORM_PREMULTIPLIED_ALPHA
        | Format::BC3_UNORM_RXGB
        | Format::BC3_UNORM_NORMAL => {
            let blocks = size[0].div_ceil(4) * size[1].div_ceil(4);
            Cow::Owned(falling(&surface[..surface.len().min(blocks * 16)]))
        }
        _ => Cow::Borrowed(surface),
    };

    // Of a file cut off, what there is shows.
    let (any, short) = (AtomicBool::new(false), AtomicBool::new(false));
    let unpack = |y: usize, color: ColorFormat, out: &mut [u8]| {
        let row = size[0] * usize::from(color.bytes_per_pixel());
        let part = Size::new(whole.width, (out.len() / row) as u32);
        let to = ImageViewMut::new(out, part, color).ok_or(Error::Unknown)?;
        let from = &mut Cursor::new(&surface[..]);
        let at = Offset::new(0, y as u32);
        let done = decode_rect(from, to, at, whole, format, &DecodeOptions::default());
        let news = if done.is_ok() { &any } else { &short };
        news.store(true, atomic::Ordering::Relaxed);
        Ok(())
    };
    let color = format.color();
    let clear = match (color.channels, mode) {
        // The decoder divides by the alpha itself where a format is made so.
        (Channels::Rgba, AlphaMode::Premultiplied)
            if !matches!(
                format,
                Format::BC2_UNORM_PREMULTIPLIED_ALPHA | Format::BC3_UNORM_PREMULTIPLIED_ALPHA
            ) =>
        {
            Alpha::Multiplied
        }
        // Any fourth number that isn't there to be seen through.
        (Channels::Rgba, AlphaMode::Opaque | AlphaMode::Custom) => Alpha::None,
        (Channels::Rgba, _) => Alpha::Straight,
        _ => Alpha::None,
    };
    let float = color.precision == Precision::F32;
    let long = matches!(
        format,
        Format::R32_FLOAT
            | Format::R32G32_FLOAT
            | Format::R32G32B32_FLOAT
            | Format::R32G32B32A32_FLOAT
    );
    let about = About {
        format: "DDS",
        bits: match color.precision {
            Precision::U8 => 8,
            _ if long => 32,
            _ => 16,
        },
        float,
        pages,
        ..Default::default()
    };
    if float {
        let full = convert::bands(size, ROWS, ask, |y, out| {
            unpack(y, ColorFormat::RGBA_F32, bytemuck::cast_slice_mut(out))?;
            match clear {
                Alpha::None => out.iter_mut().for_each(|p| p[3] = 1.0),
                Alpha::Straight => convert::multiply(out),
                Alpha::Multiplied => {}
            }
            Ok(())
        })?;
        if !any.into_inner() {
            return Err(broken("it ends early"));
        }
        let source = Source::linear(Named::Srgb);
        let short = short.into_inner();
        return Ok(Picture::new(size, source, full, About { short, ..about }));
    }

    let channels = usize::from(color.channels.count());
    let sample = if color.precision == Precision::U8 {
        Sample::U8
    } else {
        Sample::U16
    };
    let pixel = channels * sample.bytes();
    let mut out = room(size[0], size[1], pixel)?;
    out.par_chunks_mut(size[0] * pixel * ROWS)
        .enumerate()
        .try_for_each(|(i, out)| {
            ask.go_on()?;
            unpack(i * ROWS, color, out)
        })?;
    if !any.into_inner() {
        return Err(broken("it ends early"));
    }
    let source = marked.then(|| Source::named(Named::Srgb));
    let short = short.into_inner();
    let about = About { short, ..about };
    whole_numbers(size, out, (sample, channels, clear), source, about, ask)
}

/// BC3 blocks with the larger of their two colours first. The decoder has the
/// other order mean what it does in BC1, that one of the four is a hole.
fn falling(blocks: &[u8]) -> Vec<u8> {
    let mut blocks = blocks.to_vec();
    let all = blocks.as_chunks_mut::<16>().0;
    all.par_iter_mut().with_min_len(1 << 12).for_each(|block| {
        let color = |i: usize| u16::from_le_bytes([block[i], block[i + 1]]);
        match color(8).cmp(&color(10)) {
            Ordering::Greater => {}
            Ordering::Equal => block[12..].fill(0),
            Ordering::Less => {
                block[8..12].rotate_left(2);
                block[12..].iter_mut().for_each(|places| *places ^= 0x55);
            }
        }
    });
    blocks
}

/// Plain pixels of the kinds DirectX 10 has no number for: each colour is
/// where the header has its mask, or the pixel is a place in a palette.
/// `None` if it isn't one.
fn masked(bytes: &[u8], ask: &Ask) -> Option<Result<Picture, Error>> {
    const ALPHA: u32 = 1;
    const PALETTE: u32 = 0x20;
    const COLORS: u32 = 0x40;
    const GRAY: u32 = 0x20000;
    let (header, _) = bytes.get(4..128)?.as_chunks::<4>();
    let number = |i: usize| u32::from_le_bytes(header[i]);
    let size = [number(3), number(2)].map(|side| side as usize);
    let kind = number(19);
    let (palette, each, start) = if kind & PALETTE != 0 {
        (Some(bytes.get(128..1152)?.as_chunks::<4>().0), 1, 1152)
    } else {
        (None, number(21) as usize / 8, 128)
    };
    if kind & (PALETTE | COLORS | GRAY) == 0 || !(1..=4).contains(&each) {
        return None;
    }
    let (mut masks, colors) = if palette.is_some() {
        (vec![0xff, 0xff00, 0xff_0000, 0xff00_0000], 3)
    } else if kind & COLORS != 0 {
        ((22..26).map(number).collect(), 3)
    } else {
        // Some have a mask for grey that is outside the pixel.
        let whole = u32::MAX >> (32 - each * 8);
        let gray = number(22);
        (vec![if gray > whole { whole } else { gray }, number(25)], 1)
    };
    let clear = (palette.is_some() || kind & ALPHA != 0) && masks[colors] != 0;
    masks.truncate(colors + usize::from(clear));

    let most = masks.iter().map(|mask| mask.count_ones()).max()?;
    let (bits, sample) = if most <= 8 {
        (8, Sample::U8)
    } else {
        (most.min(16), Sample::U16)
    };
    let part = |pixel: u32, mask: u32| {
        let top = (1u64 << mask.count_ones()) - 1;
        let v = u64::from(pixel & mask) >> mask.trailing_zeros();
        ((v.min(top) * ((1 << bits) - 1) + top / 2) / top.max(1)) as u16
    };
    let fill = |out: &mut [u8], pixels: &[u8]| {
        let out = out.chunks_exact_mut(masks.len() * sample.bytes());
        for (out, pixel) in out.zip(pixels.chunks_exact(each)) {
            let mut four = [0; 4];
            four[..each].copy_from_slice(pixel);
            let four = palette.map_or(four, |palette| palette[usize::from(pixel[0])]);
            let parts = masks.iter().map(|&m| part(u32::from_le_bytes(four), m));
            for (out, part) in out.chunks_exact_mut(sample.bytes()).zip(parts) {
                out.copy_from_slice(&part.to_le_bytes()[..sample.bytes()]);
            }
        }
    };
    let read = || {
        believable(size, bytes.len())?;
        let pixels = bytes.get(start..).filter(|pixels| !pixels.is_empty());
        let pixels = pixels.ok_or_else(|| broken("it ends early"))?;
        let row = masks.len() * sample.bytes();
        let mut out = room(size[0], size[1], row)?;
        out.par_chunks_exact_mut(size[0] * row)
            .zip(pixels.par_chunks(size[0] * each))
            .for_each(|(out, pixels)| fill(out, pixels));
        let alpha = if clear { Alpha::Straight } else { Alpha::None };
        let about = About {
            format: "DDS",
            bits,
            short: pixels.len() < size[0] * each * size[1],
            ..Default::default()
        };
        whole_numbers(size, out, (sample, masks.len(), alpha), None, about, ask)
    };
    Some(read())
}

/// A picture of whole numbers. `pixel` is what each is made of: samples, how
/// many, and whether the last is an alpha.
fn whole_numbers(
    size: [usize; 2],
    out: Vec<u8>,
    pixel: (Sample, usize, Alpha),
    source: Option<Source>,
    about: About,
    ask: &Ask,
) -> Result<Picture, Error> {
    let (sample, channels, clear) = pixel;
    let each = channels * sample.bytes();
    // With nothing there to see at all, the alpha isn't one.
    let gone = clear != Alpha::None
        && out
            .par_chunks_exact(each)
            .all(|p| p[each - sample.bytes()..].iter().all(|&b| b == 0));
    let colors = if channels < 3 { 1 } else { 3 };
    let coded = Coded {
        channels,
        stride: size[0] * each,
        alpha: if gone { Alpha::None } else { clear },
        ..Coded::packed(out, size[0], sample, colors, Alpha::None)
    };
    convert::picture(size, coded, source, about, ask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Said;
    use crate::picture::Full;

    /// A file of 4 by 4 pixels in a format DirectX 10 has a number for.
    /// `cube` is 4 for one.
    fn file(format: u32, cube: u32, pixels: &[u8]) -> Vec<u8> {
        let mut numbers = vec![124, 0x1007, 4, 4, 0, 0, 1];
        numbers.extend([0; 11]);
        numbers.extend([32, 4, u32::from_le_bytes(*b"DX10"), 0, 0, 0, 0, 0]);
        numbers.extend([0x1000, 0, 0, 0, 0]);
        numbers.extend([format, 3, cube, 1, 0]);
        let mut out = b"DDS ".to_vec();
        out.extend(numbers.iter().flat_map(|v: &u32| v.to_le_bytes()));
        out.extend(pixels);
        out
    }

    fn picture(file: Vec<u8>, page: usize) -> Picture {
        let ask = Ask {
            page,
            untagged: Named::AdobeRgb,
            stop: &AtomicBool::new(false),
        };
        read(Arc::new(file), &ask).unwrap()
    }

    fn bytes(picture: &Picture) -> &[u8] {
        match picture.full() {
            Full::Coded(coded, _) => &coded.bytes,
            Full::Light(_) => panic!("a curve is all there is between these and light"),
        }
    }

    /// Red, blue and two between them, a row of each.
    const BC1: [u8; 8] = [0, 0xf8, 0x1f, 0, 0, 0x55, 0xaa, 0xff];

    #[test]
    fn a_square_has_its_two_colours_and_those_between() {
        const PLAIN: u32 = 71;
        const SRGB: u32 = 72;
        for (format, space) in [(PLAIN, Named::AdobeRgb), (SRGB, Named::Srgb)] {
            let picture = picture(file(format, 0, &BC1), 0);
            assert_eq!((picture.size, picture.bits), ([4, 4], 8));
            let said = match picture.source.said {
                Said::Name(said) => format == SRGB && said == space,
                Said::Nothing(taken) => format == PLAIN && taken == space,
                _ => false,
            };
            assert!(said, "{format}");
            let pixels = bytes(&picture);
            let each = pixels.len() / 16;
            let rows = [[255, 0, 0], [0, 0, 255], [170, 0, 85], [85, 0, 170]];
            for (y, want) in rows.into_iter().enumerate() {
                assert_eq!(pixels[y * 4 * each..][..3], want);
            }
        }
    }

    #[test]
    fn a_square_with_an_alpha_has_no_holes() {
        // Opaque, and the colours in the order that is a hole's in BC1.
        let block = [
            255, 255, 0, 0, 0, 0, 0, 0, 0x1f, 0, 0, 0xf8, 0, 0x55, 0xaa, 0xff,
        ];
        let picture = picture(file(77, 0, &block), 0);
        let rows = [
            [0, 0, 255, 255],
            [255, 0, 0, 255],
            [85, 0, 170, 255],
            [170, 0, 85, 255],
        ];
        for (y, want) in rows.into_iter().enumerate() {
            assert_eq!(bytes(&picture)[y * 16..][..4], want);
        }
    }

    #[test]
    fn the_sides_of_a_cube_are_pages() {
        let sides: Vec<u8> = (0..6u8)
            .flat_map(|side| [0, side, 0, side, 0, 0, 0, 0])
            .collect();
        for side in 0..6 {
            let picture = picture(file(71, 4, &sides), side);
            assert_eq!(picture.pages, 6);
            // Blue has the five lowest bits, green the six above them.
            let green = (side * 8) as f32 * 255.0 / 63.0;
            assert_eq!(bytes(&picture)[1], green.round() as u8);
        }
    }

    #[test]
    fn floating_point_is_light() {
        let pixel = [2.0f32, 0.5, 0.25, 0.5];
        let picture = picture(file(2, 0, &bytemuck::pod_collect_to_vec(&[pixel; 16])), 0);
        assert!(picture.float);
        let mut row = [[0.0; 4]; 4];
        picture.row(0, 3, &mut row);
        assert_eq!(row, [[1.0, 0.25, 0.125, 0.5]; 4]);
    }

    #[test]
    fn an_alpha_of_nothing_at_all_is_none() {
        const RGBA: u32 = 28;
        let hidden = picture(file(RGBA, 0, &[9, 8, 7, 0].repeat(16)), 0);
        assert!(!hidden.has_alpha());
        let mut pixels = [9, 8, 7, 0].repeat(16);
        pixels[3] = 1;
        assert!(picture(file(RGBA, 0, &pixels), 0).has_alpha());
    }

    /// What DirectX 9 had: `kind`, the bits of a pixel and where each colour
    /// and the alpha are in it.
    fn old_file(kind: u32, bits: u32, masks: [u32; 4], pixels: &[u8]) -> Vec<u8> {
        let mut out = file(0, 0, &[]);
        out.truncate(128);
        for (i, v) in [kind, 0, bits].into_iter().chain(masks).enumerate() {
            out[80 + i * 4..][..4].copy_from_slice(&v.to_le_bytes());
        }
        out.extend(pixels);
        out
    }

    #[test]
    fn masks_say_where_the_colours_are() {
        let of = |kind, bits, masks, pixel: &[u8]| {
            let picture = picture(old_file(kind, bits, masks, &pixel.repeat(16)), 0);
            let first = bytes(&picture)[..bytes(&picture).len() / 16].to_vec();
            (picture.bits, first)
        };
        let blue_least = [0x7c00, 0x3e0, 0x1f, 0];
        assert_eq!(
            of(0x40, 16, blue_least, &[0x1f, 0x7c]),
            (8, vec![255, 0, 255])
        );
        let grey_and_alpha = [0xf, 0, 0, 0xf0];
        assert_eq!(of(0x20001, 8, grey_and_alpha, &[0x81]), (8, vec![17, 136]));
        let deep = [0x3ff, 0xffc00, 0x3ff0_0000, 0xc000_0000];
        let pixel = (1023u32 | 1 << 10 | 2 << 20 | 3 << 30).to_le_bytes();
        assert_eq!(
            of(0x41, 32, deep, &pixel),
            (10, vec![255, 3, 1, 0, 2, 0, 255, 3])
        );
    }

    #[test]
    fn pixels_can_be_places_in_a_palette() {
        let mut palette = vec![0; 1024];
        palette[4 * 200..][..3].copy_from_slice(&[1, 2, 3]);
        palette.extend([200; 16]);
        let picture = picture(old_file(0x20, 8, [0; 4], &palette), 0);
        assert_eq!(bytes(&picture), [1, 2, 3, 0].repeat(16));
        assert!(!picture.has_alpha());
    }
}
