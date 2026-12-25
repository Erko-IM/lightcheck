//! JPEG XL, with libjxl's own decoder in Rust. Whole numbers kept without
//! loss come out as they went in. Those turned into the format's own colours
//! come out in the space the file names, or as light where only a profile
//! can say which that is.

use super::convert::{self, Space};
use super::{Ask, Error, broken, room};
use crate::color::{Named, Source};
use crate::exif;
use crate::picture::{About, Alpha, Coded, FRAMES, Full, Level, Light, Picture, Sample, Turn};
use half::f16;
use jxl::api::{
    Endianness, Event, ExtraChannel, JxlBasicInfo, JxlBitDepth, JxlColorEncoding, JxlColorProfile,
    JxlColorType, JxlDataFormat, JxlDecoder, JxlDecoderOptions, JxlOutputBuffer, JxlParallelRunner,
    JxlParallelRunnerFun, JxlPixelFormat, JxlPrimaries, JxlTransferFunction, JxlWhitePoint,
    ProfileLevel,
};
use rayon::prelude::*;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// The start of a file made of boxes. One without any is the picture alone.
const BOXES: &[u8] = b"\0\0\0\x0cJXL \r\n\x87\n";

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(&[0xff, 0x0a]) || bytes.starts_with(BOXES)
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    pictures(File::open(&bytes, ask)?, &bytes, usize::MAX)
}

/// The first frame of a moving picture, as it may have many.
pub fn early(bytes: &[u8], ask: &Ask) -> Option<Picture> {
    let file = File::open(bytes, ask).ok()?;
    file.info.animation.as_ref()?;
    pictures(file, bytes, 1).ok()
}

/// The picture, and as many as `most` frames if it moves.
fn pictures(mut file: File, bytes: &[u8], most: usize) -> Result<Picture, Error> {
    let (exif, xmp) = details(bytes);
    let mut picture: Option<Picture> = None;
    let mut weight = 0;
    let mut frames = 0;
    let ask = file.ask.told(exif.as_deref());
    let shape = Shape::new(&file.info, &file.profile, &ask)?;
    file.decoder
        .set_pixel_format(shape.format(&file.info))
        .map_err(broken)?;
    let (mut cut, mut short) = (false, false);
    while frames < most {
        let new = match file.frame(&shape) {
            Ok(Some(new)) => new,
            Ok(None) => break,
            Err(Error::Broken(_)) if picture.is_some() => {
                short = true;
                break;
            }
            Err(e) => return Err(e),
        };
        if weight >= FRAMES {
            cut = true;
            break;
        }
        weight += new.weight();
        frames += 1;
        match &mut picture {
            None => picture = Some(new),
            Some(first) => first.next.push(new),
        }
    }
    let mut picture = picture.ok_or_else(|| broken("there is no picture in it"))?;
    // The turn Exif names as well has been the picture's own since it was
    // written, which is the one that counts.
    picture.facts = exif.as_deref().map(exif::read).unwrap_or_default().0;
    picture.exif = exif;
    picture.xmp = xmp;
    (picture.cut, picture.short) = (cut, short);
    Ok(picture)
}

/// A file being decoded, its header read.
struct File<'a> {
    decoder: JxlDecoder,
    left: &'a [u8],
    ask: &'a Ask<'a>,
    info: JxlBasicInfo,
    profile: JxlColorProfile,
}

impl File<'_> {
    fn open<'a>(bytes: &'a [u8], ask: &'a Ask<'a>) -> Result<File<'a>, Error> {
        let mut options = JxlDecoderOptions::default();
        // Turned when drawn, as every other picture.
        options.adjust_orientation = false;
        // Ink and 32 bits need the higher of the format's two levels.
        options.max_profile_level = ProfileLevel::Main10;
        // 16 GB at up to 4 bytes each, as much as any picture may take.
        options.sample_limit = Some(4 << 30);
        let mut decoder = JxlDecoder::new(options);
        let mut left = bytes;
        while next(&mut decoder, &mut left, None, ask)? != Event::BasicInfo {}
        let info = decoder.basic_info().cloned();
        let profile = decoder.embedded_color_profile().cloned();
        let (Some(info), Some(profile)) = (info, profile) else {
            return Err(broken("its header is missing"));
        };
        Ok(File {
            decoder,
            left,
            ask,
            info,
            profile,
        })
    }

    fn next(&mut self, to: Option<&mut [JxlOutputBuffer]>) -> Result<Event, Error> {
        next(&mut self.decoder, &mut self.left, to, self.ask)
    }

    fn frame(&mut self, shape: &Shape) -> Result<Option<Picture>, Error> {
        loop {
            match self.next(None)? {
                Event::FrameHeader => break,
                Event::Complete => return Ok(None),
                _ => {}
            }
        }
        let stays = if self.info.animation.is_some() {
            let header = self.decoder.frame_header();
            let pause = header.and_then(|header| header.duration);
            // No pause to speak of is a mistake, and browsers make it this.
            let pause = pause.filter(|ms| *ms > 10.0).unwrap_or(100.0);
            Duration::try_from_secs_f64(pause / 1000.0).unwrap_or(Duration::MAX)
        } else {
            Duration::ZERO
        };
        let about = About {
            format: "JPEG XL",
            bits: shape.bits,
            said_bits: shape.said_bits,
            float: shape.float,
            turn: Turn::from_exif(self.info.orientation as u32),
            stays,
            plays: self.info.animation.as_ref().map_or(0, |a| a.num_loops),
            ..About::default()
        };
        let size = shape.size;
        let [w, h] = size;
        let picture = match &shape.way {
            Way::Coded(space) => {
                let sample = if shape.bits > 8 {
                    Sample::U16
                } else {
                    Sample::U8
                };
                let channels = shape.colors + usize::from(shape.alpha != Alpha::None);
                let row = w * channels * sample.bytes();
                let mut pixels = room(w, h, channels * sample.bytes())?;
                self.draw(&mut [JxlOutputBuffer::new(&mut pixels, h, row)])?;
                let coded = Coded::packed(pixels, w, sample, shape.colors, shape.alpha);
                space.picture(size, coded, about, self.ask)?
            }
            Way::Light(source) => {
                let mut light = values::<Light>(w, h, 1)?;
                let bytes = bytemuck::cast_slice_mut(&mut light);
                self.draw(&mut [JxlOutputBuffer::new(bytes, h, w * size_of::<Light>())])?;
                if shape.alpha == Alpha::Straight {
                    light.par_iter_mut().for_each(|[r, g, b, a]| {
                        for c in [r, g, b] {
                            *c = f16::from_f32(c.to_f32() * a.to_f32());
                        }
                    });
                }
                let full = Full::Light(Level { size, light });
                Picture::new(size, source.clone(), full, about)
            }
            Way::Float(way, source) => {
                let colors = shape.colors;
                let mut color = values::<f32>(w, h, colors)?;
                let see_through = shape.alpha != Alpha::None;
                let mut alpha = values::<f32>(w, h, usize::from(see_through))?;
                let row = w * colors * 4;
                let mut to = vec![JxlOutputBuffer::new(
                    bytemuck::cast_slice_mut(&mut color),
                    h,
                    row,
                )];
                if see_through {
                    let bytes = bytemuck::cast_slice_mut(&mut alpha);
                    to.push(JxlOutputBuffer::new(bytes, h, w * 4));
                }
                self.draw(&mut to)?;
                drop(to);
                let wide = colors.max(3);
                let full = convert::rows(size, self.ask, |y, out| {
                    let mut from = Vec::with_capacity(w * wide);
                    for (x, out) in out.iter_mut().enumerate() {
                        let pixel = &color[(y * w + x) * colors..][..colors];
                        out[3] = if see_through { alpha[y * w + x] } else { 1.0 };
                        // What the values mean goes for a colour not
                        // multiplied yet.
                        let by = match shape.alpha {
                            Alpha::Multiplied if out[3] > 0.0 => 1.0 / out[3],
                            _ => 1.0,
                        };
                        from.extend((0..wide).map(|c| {
                            let v = pixel[c.min(colors - 1)];
                            // Here 1 is paper, and in a profile it is all ink.
                            (if colors == 4 { 1.0 - v } else { v }) * by
                        }));
                    }
                    way.run(wide, &from, out)?;
                    convert::multiply(out);
                    Ok(())
                })?;
                Picture::new(size, source.clone(), full, about)
            }
        };
        Ok(Some(picture))
    }

    fn draw(&mut self, to: &mut [JxlOutputBuffer]) -> Result<(), Error> {
        while !matches!(self.next(Some(&mut *to))?, Event::FrameComplete { .. }) {}
        Ok(())
    }
}

/// Room for `count` values a pixel, zero.
fn values<T: bytemuck::Zeroable>(w: usize, h: usize, count: usize) -> Result<Vec<T>, Error> {
    let size = w.checked_mul(h).and_then(|n| n.checked_mul(count));
    size.and_then(|size| bytemuck::allocation::try_zeroed_vec(size).ok())
        .ok_or_else(|| broken(format!("{w} by {h} pixels don't fit in memory")))
}

/// Decodes up to the next thing there is to know.
fn next(
    decoder: &mut JxlDecoder,
    left: &mut &[u8],
    to: Option<&mut [JxlOutputBuffer]>,
    ask: &Ask,
) -> Result<Event, Error> {
    let event = decoder.process(left, to, Some(&mut Pool(ask)));
    // Stopped is an error to the decoder like any other.
    ask.go_on()?;
    match event.map_err(broken)? {
        Event::NeedMoreInput { .. } => Err(broken("it ends early")),
        event => Ok(event),
    }
}

/// Has rayon do the decoder's work, while the picture is wanted.
struct Pool<'a>(&'a Ask<'a>);

impl JxlParallelRunner for Pool<'_> {
    fn run(&mut self, count: usize, work: &JxlParallelRunnerFun) -> jxl::error::Result<()> {
        self.run_ordered(count, None, work)
    }

    fn num_threads(&self) -> usize {
        rayon::current_num_threads()
    }

    /// Each thread takes the next piece there is, so they are done about in
    /// order, which takes the least memory.
    fn run_ordered(
        &mut self,
        count: usize,
        most: Option<usize>,
        work: &JxlParallelRunnerFun,
    ) -> jxl::error::Result<()> {
        let threads = most
            .unwrap_or(usize::MAX)
            .min(self.num_threads())
            .min(count);
        let (taken, ask) = (AtomicUsize::new(0), self.0);
        (0..threads).into_par_iter().try_for_each(|_| {
            loop {
                let i = taken.fetch_add(1, Ordering::Relaxed);
                if i >= count {
                    return Ok(());
                }
                if ask.go_on().is_err() {
                    return Err(jxl::error::Error::ApiUsageError("stopped"));
                }
                work(i)?;
            }
        })
    }
}

/// What the decoder is asked for, and what becomes of it.
struct Shape {
    size: [usize; 2],
    /// 1, 3, or 4 for ink.
    colors: usize,
    alpha: Alpha,
    bits: u32,
    said_bits: Option<u32>,
    float: bool,
    way: Way,
}

enum Way {
    /// Whole numbers, 8 or 16 bits each.
    Coded(Space),
    /// Light, in sRGB's primaries.
    Light(Source),
    /// Floating point that still has to become light, in this space.
    Float(convert::Way, Source),
}

impl Shape {
    fn new(info: &JxlBasicInfo, profile: &JxlColorProfile, ask: &Ask) -> Result<Shape, Error> {
        let alpha = info
            .extra_channels
            .iter()
            .find(|channel| channel.ec_type == ExtraChannel::Alpha);
        let alpha = match alpha {
            None => Alpha::None,
            Some(channel) if channel.alpha_associated => Alpha::Multiplied,
            Some(_) => Alpha::Straight,
        };
        let (bits, float) = match info.bit_depth {
            JxlBitDepth::Int { bits_per_sample } => (bits_per_sample, false),
            JxlBitDepth::Float {
                bits_per_sample, ..
            } => (bits_per_sample, true),
        };
        let own_colors = !info.uses_original_profile;
        let source = source(profile);
        let (size, colors) = ([info.size.0, info.size.1], profile.channels());
        if own_colors && !profile.can_output_to() {
            // The decoder can't make the profile's own values, and light holds
            // colours that sRGB's whole numbers would cut off.
            let own = source.unwrap_or_else(|| Source::assumed(ask.untagged));
            return Ok(Shape {
                size,
                colors: 3,
                alpha,
                bits,
                said_bits: None,
                float,
                way: Way::Light(Source {
                    name: own.name,
                    said: own.said,
                    ..Source::linear(Named::Srgb)
                }),
            });
        }
        let whole = !float && bits <= 16 && colors < 4;
        let said = bits;
        let bits = match bits {
            // Fewer are spread over all 8.
            ..=8 => 8,
            // Without loss they are what they were. With some, there is more
            // to them than the bits they had.
            9..16 if whole && own_colors => 16,
            bits => bits,
        };
        let way = if whole {
            Way::Coded(Space::new(source, colors, bits, ask.untagged)?)
        } else {
            let (way, source) = convert::Way::new(source, colors.max(3), ask.untagged)?;
            Way::Float(way, source)
        };
        Ok(Shape {
            size,
            colors,
            alpha,
            bits,
            said_bits: (said > 8 && said != bits).then_some(said),
            float,
            way,
        })
    }

    fn format(&self, info: &JxlBasicInfo) -> JxlPixelFormat {
        let endianness = Endianness::native();
        let float = JxlDataFormat::F32 { endianness };
        let mut extra = vec![None; info.extra_channels.len()];
        let together = self.alpha != Alpha::None;
        let (color, format) = match &self.way {
            Way::Coded(_) => {
                let color = match (self.colors, together) {
                    (1, false) => JxlColorType::Grayscale,
                    (1, true) => JxlColorType::GrayscaleAlpha,
                    (_, false) => JxlColorType::Rgb,
                    (_, true) => JxlColorType::Rgba,
                };
                let bit_depth = self.bits as u8;
                let format = if self.bits > 8 {
                    JxlDataFormat::U16 {
                        endianness,
                        bit_depth,
                    }
                } else {
                    JxlDataFormat::U8 { bit_depth }
                };
                (color, format)
            }
            Way::Light(_) => (JxlColorType::Rgba, JxlDataFormat::F16 { endianness }),
            Way::Float(..) => {
                let mut alpha = info.extra_channels.iter().zip(&mut extra);
                let alpha = alpha.find(|(channel, _)| channel.ec_type == ExtraChannel::Alpha);
                if let Some((_, format)) = alpha {
                    *format = Some(float);
                }
                let color = match self.colors {
                    1 => JxlColorType::Grayscale,
                    4 => JxlColorType::Cmyk,
                    _ => JxlColorType::Rgb,
                };
                (color, float)
            }
        };
        JxlPixelFormat {
            color_type: color,
            color_data_format: Some(format),
            extra_channel_format: extra,
        }
    }
}

/// The space a file says it is in.
fn source(profile: &JxlColorProfile) -> Option<Source> {
    let JxlColorProfile::Simple(encoding) = profile else {
        return Source::from_icc(&profile.as_icc());
    };
    let (white, primaries, curve) = match encoding {
        JxlColorEncoding::RgbColorSpace {
            white_point,
            primaries,
            transfer_function,
            ..
        } => (white_point, primaries, transfer_function),
        JxlColorEncoding::GrayscaleColorSpace {
            white_point,
            transfer_function,
            ..
        } => (white_point, &JxlPrimaries::SRGB, transfer_function),
        JxlColorEncoding::XYB { .. } => return None,
    };
    // By the numbers ITU-T H.273 has for them, where it has.
    let space = match (white, primaries) {
        (JxlWhitePoint::D65, JxlPrimaries::SRGB) => Some(1),
        (JxlWhitePoint::D65, JxlPrimaries::BT2100) => Some(9),
        (JxlWhitePoint::DCI, JxlPrimaries::P3) => Some(11),
        (JxlWhitePoint::D65, JxlPrimaries::P3) => Some(12),
        _ => None,
    };
    let how = match curve {
        JxlTransferFunction::BT709 => Some(1),
        JxlTransferFunction::Linear => Some(8),
        JxlTransferFunction::SRGB => Some(13),
        JxlTransferFunction::PQ => Some(16),
        JxlTransferFunction::HLG => Some(18),
        JxlTransferFunction::DCI | JxlTransferFunction::Gamma(_) => None,
    };
    let power = match curve {
        JxlTransferFunction::DCI => Some(2.6),
        JxlTransferFunction::Gamma(gamma) => Some(1.0 / gamma),
        _ => None,
    };
    match (space, how, power) {
        (Some(1), Some(13), _) => Some(Source::named(Named::Srgb)),
        (Some(space), Some(how), _) => Source::from_cicp(space, how),
        (_, _, Some(power)) => {
            let [r, g, b] = primaries.to_xy_coords();
            let xy = [r, g, b, white.to_xy_coords()].map(|(x, y)| [x.into(), y.into()]);
            Source::from_gamma(power, Some(xy))
        }
        _ => Source::from_icc(&profile.try_as_icc()?),
    }
}

/// The Exif and the XMP a file has boxes for.
fn details(bytes: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let (mut exif, mut xmp) = (None, None);
    let mut left = if bytes.starts_with(BOXES) { bytes } else { &[] };
    while let Some((name, data, rest)) = cut(left) {
        left = rest;
        // One in a brob box is compressed, with its real name in front.
        let (name, data) = match (name, data.split_at_checked(4)) {
            (b"brob", Some((name, data))) if matches!(name, b"Exif" | b"xml ") => {
                (name, unpacked(data))
            }
            (b"Exif" | b"xml ", _) => (name, Some(data.to_vec())),
            _ => continue,
        };
        if name == b"xml " {
            xmp = xmp.or(data);
        } else if exif.is_none() {
            // It says first how far on it starts.
            exif = data.and_then(|data| {
                let (skip, rest) = data.split_first_chunk()?;
                let skip = u32::from_be_bytes(*skip) as usize;
                let rest = rest.get(skip..)?;
                // Some writers keep what JPEG has in front of it.
                Some(rest.strip_prefix(b"Exif\0\0").unwrap_or(rest).to_vec())
            });
        }
    }
    (exif, xmp)
}

/// The first box: its name, what is in it, and what comes after.
fn cut(bytes: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let size = u32::from_be_bytes(*bytes.first_chunk()?);
    let name = bytes.get(4..8)?;
    let (start, end) = match size {
        0 => (8, bytes.len()),
        1 => {
            let size = u64::from_be_bytes(*bytes.get(8..)?.first_chunk()?);
            (16, usize::try_from(size).ok()?)
        }
        size => (8, size as usize),
    };
    Some((name, bytes.get(start..end)?, &bytes[end..]))
}

fn unpacked(data: &[u8]) -> Option<Vec<u8>> {
    // Larger than any real one, so that a small file can't fill the memory.
    const MOST: u64 = 64 << 20;
    let mut out = Vec::new();
    let decoder = brotli_decompressor::Decompressor::new(data, 4096);
    decoder.take(MOST).read_to_end(&mut out).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{Kind, Said};
    use std::sync::atomic::AtomicBool;

    fn sample(name: &str) -> Picture {
        let path = format!("{}/testdata/jxl-{name}.jxl", env!("CARGO_MANIFEST_DIR"));
        picture(std::fs::read(path).unwrap())
    }

    fn picture(bytes: Vec<u8>) -> Picture {
        assert!(knows(&bytes, ""));
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        read(Arc::new(bytes), &ask).unwrap()
    }

    fn coded(picture: &Picture) -> &Coded {
        match picture.full() {
            Full::Coded(coded, _) => coded,
            Full::Light(_) => panic!("there is a curve for each colour"),
        }
    }

    /// Libjxl wrote both, from values that go by a rule.
    #[test]
    fn without_loss_values_are_what_they_were() {
        let picture = sample("16-bits");
        assert_eq!((picture.size, picture.bits), ([23, 17], 16));
        let mut at = coded(&picture).bytes.as_chunks().0.iter();
        for (y, x) in (0..17).flat_map(|y| (0..23).map(move |x| (y, x))) {
            for c in 0..3 {
                let value = u16::from_le_bytes(*at.next().unwrap());
                let want = (x * 2621 + y * 1777 + c * 9973) % 65536;
                assert_eq!(usize::from(value), want, "at {x} {y}");
            }
        }
        let picture = sample("gray");
        assert_eq!((picture.bits, coded(&picture).channels), (12, 1));
        let last = coded(&picture).raw(22, 16, 1);
        assert_eq!(last, u16::to_le_bytes((22 * 97 + 16 * 131) % 4096));
    }

    #[test]
    fn light_goes_past_white() {
        let picture = sample("light");
        let mut row = [[0f32; 4]; 17];
        picture.row(0, 16, &mut row);
        assert!(picture.float);
        assert_eq!(row[16], [4.0, 4.0, 2.0, 1.0]);
        assert_eq!(row[1], [0.25, 4.0, 17.0 / 16.0, 1.0]);
    }

    /// With loss, colours come out in the space the file names.
    #[test]
    fn the_formats_own_colours_become_the_files() {
        let picture = sample("lossy");
        assert!(matches!(picture.source.said, Said::Cicp([12, 13])));
        let values = coded(&picture);
        assert_eq!((picture.bits, values.alpha), (8, Alpha::Straight));
        let four = [
            ([12, 12], [250, 30, 20, 255]),
            ([36, 12], [20, 240, 30, 255]),
            ([12, 36], [30, 40, 230, 128]),
            ([36, 36], [128, 128, 128, 128]),
        ];
        for ([x, y], want) in four {
            let near = values.raw(x, y, 1).iter().zip(want);
            let near = near.map(|(a, b): (&u8, u8)| a.abs_diff(b)).max();
            assert!(near <= Some(8), "{:?} for {want:?}", values.raw(x, y, 1));
        }

        let picture = sample("pq");
        assert!(matches!(picture.source.said, Said::Cicp([9, 16])));
        let gray = coded(&picture).raw(4, 16, 1).as_chunks().0;
        for value in gray.iter().map(|v| u16::from_le_bytes(*v)) {
            assert!(value.abs_diff(38000) < 300, "{value}");
        }
    }

    /// The decoder has no values to give in a space only a profile tells of.
    #[test]
    fn a_profile_that_has_no_name_gives_light() {
        let pixel = |x: usize, y: usize| [60 + x as u8, 200 - y as u8, 120 + (x * y % 40) as u8];
        let pixels = (0..64).flat_map(|y| (0..64).flat_map(move |x| pixel(x, y)));
        let config = jixel::EncodeConfig::default()
            .with_distance(0.3)
            .with_icc_profile(Named::AdobeRgb.profile().encode().unwrap());
        let bytes = jixel::encode_image(&pixels.collect::<Vec<_>>(), 64, 64, &config);
        let picture = picture(bytes.unwrap());
        assert_eq!(picture.source.name, "Adobe RGB");
        assert!(matches!(picture.source.said, Said::Icc(_)));
        assert!(matches!(picture.full(), Full::Light(_)));
        let mut got = [[0f32; 4]];
        picture.row(20, 30, &mut got);
        let Kind::Curves([curve, ..]) = Source::named(Named::Srgb).kind else {
            unreachable!()
        };
        for (got, value) in got[0].into_iter().zip(pixel(20, 30)) {
            let want = curve.at(f32::from(value) / 255.0);
            assert!((got - want).abs() < 0.03, "{got} for {want}");
        }
    }

    #[test]
    fn frames_come_whole() {
        let picture = sample("moving");
        assert_eq!((picture.size, picture.frames()), ([30, 20], 4));
        for i in 0..4 {
            let frame = picture.frame(i);
            let values = coded(frame);
            assert!(frame.stays >= Duration::from_millis(11));
            let i = i as u8;
            let at = 4 + 5 * usize::from(i);
            let want = [240 - 40 * i, 60 * i, 90, 255 - 30 * i];
            assert_eq!(values.raw(at, 4 + 3 * usize::from(i), 1), want);
            assert_eq!(values.raw(0, 0, 1), [0; 4]);
        }
        assert_eq!(sample("jpeg").stays, Duration::ZERO);
    }

    /// The Exif in it says upside down.
    #[test]
    fn the_header_has_the_say_on_the_turn() {
        let picture = sample("boxes");
        assert_eq!(picture.turn, Turn::from_exif(6));
        assert_eq!((picture.size, picture.upright()), ([12, 8], [8, 12]));
        assert!(picture.exif.unwrap().starts_with(b"MM"));
        assert!(picture.xmp.unwrap().starts_with(b"<x:xmpmeta"));
    }
}
