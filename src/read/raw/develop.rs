//! From what the sensor counted to light.
//!
//! A Bayer sensor's counts go through our own demosaicing a tile at a time,
//! straight into the finished picture, so nothing else of the picture's size
//! is held. Other sensors' pictures come out of `flashraw` in colour.

use super::super::{Ask, Error, broken, room};
use super::afar::Afar;
use super::arri;
use super::bayer::Tile;
use super::colors::Colors;
use super::lens::{self, Lens};
use super::like::Shade;
use super::mosaic::{Mosaic, Pixel, areas};
use super::preview;
use super::tone::{Look, even};
use crate::memory;
use crate::picture::{Full, Level, Light, to_half};
use flashraw::lens::{LensCorrectionOptions, LensCrop, LensSource};
use flashraw::{
    ColorSpace, CorruptReason, DecodeOptions, FlashRaw, FrameInfo, Highlights, OutputFormat,
    RawFormat, RawFrame, RawPixelData, Rect, SampleFormat,
};
use half::f16;
use rayon::prelude::*;

/// Whether some of the counts weren't there and are 0 instead. Where all of
/// them are, the camera's own picture has more to show than ours.
fn is_short(frame: &RawFrame) -> Result<bool, Error> {
    let mut all = frame.warnings().iter();
    let short = all.any(|why| matches!(why.reason, CorruptReason::Truncated(_)));
    let empty = match &frame.data {
        RawPixelData::U16(counts) => short && counts.iter().all(|v| *v == 0),
        RawPixelData::F32(counts) => short && counts.iter().all(|v| *v <= 0.0),
        _ => false,
    };
    if empty {
        return Err(broken("none of its picture is there, as it ends early"));
    }
    Ok(short)
}

/// The picture, and whether the file ends before all of it.
pub fn develop(
    raw: &FlashRaw,
    bytes: &[u8],
    ask: &Ask,
) -> Result<(([usize; 2], Full), bool), Error> {
    let mut info = raw.frame_info().clone();
    if !info.cfa.is_some_and(|cfa| cfa.is_bayer()) {
        return finished(raw, ask);
    }
    // A DNG can ask for its counts to be put right before anything else, have
    // them finer than whole numbers, and have a black for each row or column.
    let black = &info.black_level;
    let asks = raw.opcodes().iter().any(|op| op.list < 3)
        || info.sample_format == SampleFormat::F32
        || !(black.row_deltas.is_empty() && black.col_deltas.is_empty());
    let output = if asks {
        OutputFormat::NormalizedF32
    } else {
        OutputFormat::RawU16
    };
    let (frame, theirs) = rayon::join(
        || raw.decode(DecodeOptions::new(output)),
        || preview::afar(raw, ask),
    );
    let mut frame = frame.map_err(broken)?;
    let short = is_short(&frame)?;
    ask.go_on()?;
    let stops = match raw.format() {
        RawFormat::Ari => arri::light(bytes, &mut info, &mut frame),
        _ => None,
    };
    let stops = stops.unwrap_or(raw.tone_exposure());
    let done = match &frame.data {
        RawPixelData::U16(counts) => {
            let mosaic = Mosaic::new(raw, &info, &frame, counts, 1.0)?;
            colored(mosaic, &info, stops, theirs, ask)
        }
        RawPixelData::F32(counts) => {
            let mosaic = Mosaic::new(raw, &info, &frame, counts, 65535.0)?;
            colored(mosaic, &info, stops, theirs, ask)
        }
        _ => Err(broken("its counts came out as something else")),
    };
    Ok((done?, short))
}

fn colored<T: Copy + Into<f32> + Sync>(
    mut mosaic: Mosaic<T>,
    info: &FrameInfo,
    stops: f64,
    theirs: Option<Afar>,
    ask: &Ask,
) -> Result<([usize; 2], Full), Error> {
    let size = mosaic.size();
    let sensor = |mosaic: &Mosaic<T>| Look::sensor(info, mosaic.balance, mosaic.full, stops);
    let mut look = sensor(&mosaic);
    let mut shade = Shade::default();
    let mut lens = mosaic.lens.clone();
    if let Some(theirs) = theirs {
        let see = |mosaic: &Mosaic<T>, lens: &Lens| {
            Afar::new(theirs.size, size, |area| mosaic.spot(lens, area))
        };
        let mut ours = straight(&mut lens, &theirs, |lens| see(&mosaic, lens));
        if !mosaic.said
            && let Some(more) = look.balance(&ours, &theirs)
        {
            let had = mosaic.balance;
            mosaic.weigh(even([0, 1, 2].map(|c| had[c] * more[c])));
            look = sensor(&mosaic);
            ours = see(&mosaic, &lens);
        }
        shade = look.like(ours, &theirs);
    } else if let Some(filled) = lens.filled() {
        lens = filled;
    }
    mosaic.lens = lens;
    let make = |tile: &mut Tile, at: [usize; 2], size: [usize; 2], out: &mut [Pixel]| {
        mosaic.tile(tile, at, size, out);
    };
    Ok((size, tiles(size, ask, &look, shade, Tile::default, make)?))
}

/// Has our picture lie where theirs does, and gives it from afar. `see` is how
/// ours looks by what a lens is taken to have done.
fn straight(lens: &mut Lens, theirs: &Afar, see: impl Fn(&Lens) -> Afar) -> Afar {
    let mut ours = see(lens);
    if lens.moves() {
        // Phones and drones note what their own pictures don't have.
        let plain = lens.plain();
        let without = see(&plain);
        let agrees = without.agrees(theirs);
        if agrees > 0.9 && agrees > ours.agrees(theirs) + 0.02 {
            (*lens, ours) = (plain, without);
        }
    }
    let learnt = ours.bend(theirs).and_then(|bend| lens.learn(bend));
    if let Some(more) = learnt.or_else(|| lens.filled()) {
        ours = see(&more);
        *lens = more;
    }
    ours
}

/// A picture `flashraw` makes colours of itself.
fn finished(raw: &FlashRaw, ask: &Ask) -> Result<(([usize; 2], Full), bool), Error> {
    let info = raw.frame_info();
    let [active, crop] = areas(info, Rect::full(info.width, info.height));
    let mut lens = Lens::new(raw, active, crop);
    let mut options = DecodeOptions::new(OutputFormat::LinearRgbF32);
    options.color_space = ColorSpace::ProPhoto;
    options.highlights = Highlights::Blend;
    options.apply_gain_table_map = true;
    // What a DNG asks for has its place among all else it has done to the
    // picture, so that is left to `flashraw`. What a maker noted is put right
    // here, where it can go by the camera's own picture as well.
    let source = raw.lens_corrections(&lens::wanted()).source;
    let asks = source == Some(LensSource::DngOpcodes);
    let bends = lens.moves() && !asks;
    let fits = lens.filled().is_none();
    if bends {
        options.region = Some(active);
        options.crop = false;
    } else if asks {
        options.lens_correction = Some(LensCorrectionOptions {
            crop: if fits {
                LensCrop::PreserveCanvas
            } else {
                LensCrop::AutoCrop
            },
            ..lens::wanted()
        });
    }
    let (frame, theirs) = rayon::join(|| raw.decode(options), || preview::afar(raw, ask));
    let frame = frame.map_err(broken)?;
    let short = is_short(&frame)?;
    ask.go_on()?;
    let RawPixelData::F32(light) = &frame.data else {
        return Err(broken("it came out as something else"));
    };
    let got = [frame.width as usize, frame.height as usize];
    let mut size = [crop.width as usize, crop.height as usize];
    if !bends {
        size = if fits { got } else { size };
        lens = Lens::scaled(got, size);
    }
    let picture = Colors::new(light, got, info);
    let mut look = Look::finished(raw);
    let mut shade = Shade::default();
    if let Some(theirs) = theirs {
        let see = |lens: &Lens| Afar::new(theirs.size, size, |area| picture.spot(lens, area));
        let ours = if bends {
            straight(&mut lens, &theirs, see)
        } else {
            see(&lens)
        };
        shade = look.like(ours, &theirs);
    } else if bends && let Some(filled) = lens.filled() {
        lens = filled;
    }
    let make = |planes: &mut _, at: [usize; 2], size: [usize; 2], out: &mut [Pixel]| {
        picture.tile(&lens, planes, at, size, out);
    };
    let full = tiles(size, ask, &look, shade, Default::default, make)?;
    Ok(((size, full), short))
}

/// The size of a picture in square pixels that is `by` times as wide and high.
pub fn square(size: [usize; 2], by: [f64; 2]) -> [usize; 2] {
    [0, 1].map(|i| (size[i] as f64 * by[i]).round() as usize)
}

/// The picture itself in those.
pub fn squared(size: [usize; 2], full: Full, by: [f64; 2]) -> Result<([usize; 2], Full), Error> {
    let to = square(size, by);
    let Full::Light(from) = &full else {
        return Ok((size, full));
    };
    if to == size {
        return Ok((size, full));
    }
    // The two pixels a new one lies between, and how far it is from the first.
    let between = |axis: usize, i: usize| {
        let at = ((i as f64 + 0.5) / by[axis] - 0.5).clamp(0.0, (size[axis] - 1) as f64);
        let first = at as usize;
        let next = (first + 1).min(size[axis] - 1);
        (first, next, (at - first as f64) as f32)
    };
    let across: Vec<_> = (0..to[0]).map(|x| between(0, x)).collect();
    let mut light: Vec<Light> = room(to[0], to[1], 1)?;
    light
        .par_chunks_mut(to[0])
        .enumerate()
        .for_each_init(Vec::new, |row, (y, out)| {
            let (above, below, part) = between(1, y);
            let [above, below] = [above, below].map(|y| &from.light[y * size[0]..][..size[0]]);
            let mix = |a: [f32; 4], b: [f32; 4], part: f32| {
                [0, 1, 2, 3].map(|i| a[i] + (b[i] - a[i]) * part)
            };
            let at = |x: usize| {
                let [a, b] = [above[x], below[x]].map(|p| p.map(f16::to_f32));
                mix(a, b, part)
            };
            row.clear();
            row.extend(across.iter().map(|&(left, right, part)| {
                if left == right || part == 0.0 {
                    at(left)
                } else {
                    mix(at(left), at(right), part)
                }
            }));
            to_half(row, out);
        });
    Ok((to, Full::Light(Level { size: to, light })))
}

/// The picture's pixels made together, few enough to stay in a core's cache.
const TILE: [usize; 2] = [512, 128];

/// The whole picture out of tiles, on every core. `make` gives a tile's
/// pixels, from a place on and of a size, in the colours `look` starts from.
fn tiles<S>(
    size: [usize; 2],
    ask: &Ask,
    look: &Look,
    shade: Shade,
    start: impl Fn() -> S + Sync + Send,
    make: impl Fn(&mut S, [usize; 2], [usize; 2], &mut [Pixel]) + Sync,
) -> Result<Full, Error> {
    let mut light: Vec<Light> =
        memory::zeros(size[0] * size[1]).ok_or_else(|| broken("it doesn't fit in memory"))?;
    light
        .par_chunks_mut(size[0] * TILE[1])
        .enumerate()
        .try_for_each_init(
            || {
                (
                    start(),
                    vec![Pixel::default(); TILE[0] * TILE[1]],
                    vec![[0f32; 4]; TILE[0]],
                    vec![0f32; TILE[0]],
                )
            },
            |(state, tile, row, gains), (band, out)| {
                ask.go_on()?;
                let h = out.len() / size[0];
                for x in (0..size[0]).step_by(TILE[0]) {
                    let w = TILE[0].min(size[0] - x);
                    let tile = &mut tile[..w * h];
                    make(state, [x, band * TILE[1]], [w, h], tile);
                    let rows = out.chunks_exact_mut(size[0]).zip(tile.chunks_exact(w));
                    for (i, (out, from)) in rows.enumerate() {
                        shade.row(size, [x, band * TILE[1] + i], &mut gains[..w]);
                        for ((row, (color, own)), gain) in row.iter_mut().zip(from).zip(&*gains) {
                            let [r, g, b] = look.color(*color, own * gain);
                            *row = [r, g, b, 1.0];
                        }
                        to_half(&row[..w], &mut out[x..x + w]);
                    }
                }
                Ok(())
            },
        )?;
    Ok(Full::Light(Level { size, light }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;
    use crate::exif::{Block, Value};
    use std::sync::atomic::AtomicBool;

    const SIZE: [u16; 2] = [300, 200];

    /// A DNG, brighter to the right, whose lens is to be corrected with light
    /// from a twentieth further out than the sensor saw any.
    fn bent(mosaic: bool) -> Vec<u8> {
        let [w, h] = SIZE;
        let colors = if mosaic { 1 } else { 3 };
        let light = |i: usize| (4000 + i / colors % usize::from(w) * 100) as u16;
        let count = usize::from(w) * usize::from(h) * colors;
        let light: Vec<u8> = (0..count).flat_map(|i| light(i).to_le_bytes()).collect();
        let numbers = [1.05, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5];
        let mut warp = [1u32, 1, 0x0103_0000, 0, 68, 1]
            .map(u32::to_be_bytes)
            .concat();
        warp.extend(numbers.iter().flat_map(|v| f64::to_be_bytes(*v)));
        let file = |start: usize| {
            let plain = |kind: u16, count: usize, bytes: &[u8]| Value::Plain {
                kind,
                count,
                bytes: bytes.to_vec(),
            };
            let long = |value: usize| plain(4, 1, &(value as u32).to_le_bytes());
            let mut tags = vec![
                (256, Value::short(w)),
                (257, Value::short(h)),
                (258, plain(3, colors, &[16, 0, 16, 0, 16, 0][..2 * colors])),
                (259, Value::short(1)),
                (262, Value::short(if mosaic { 32803 } else { 34892 })),
                (273, long(start)),
                (277, Value::short(colors as u16)),
                (278, Value::short(h)),
                (279, long(light.len())),
                (50706, plain(1, 4, &[1, 4, 0, 0])),
                (51022, plain(7, warp.len(), &warp)),
            ];
            if mosaic {
                tags.push((33421, plain(3, 2, &[2, 0, 2, 0])));
                tags.push((33422, plain(1, 4, &[0, 1, 1, 2])));
            }
            Block(tags).file()
        };
        let start = file(0).len();
        [file(start), light].concat()
    }

    #[test]
    fn one_that_ends_before_its_picture_gives_none() {
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        for (mosaic, colors) in [(true, 1), (false, 3)] {
            let whole = bent(mosaic);
            let counts = usize::from(SIZE[0]) * usize::from(SIZE[1]) * colors * 2;
            let cut = |left: usize| {
                let bytes = &whole[..whole.len() - counts + left];
                develop(&FlashRaw::open(bytes).unwrap(), bytes, &ask)
            };
            assert!(cut(0).is_err());
            assert!(cut(counts / 2).unwrap().1);
            assert!(!cut(counts).unwrap().1);
        }
    }

    #[test]
    fn a_lens_leaves_no_edge_empty() {
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        for mosaic in [true, false] {
            let bytes = bent(mosaic);
            let raw = FlashRaw::open(&bytes).unwrap();
            let ((size, full), _) = develop(&raw, &bytes, &ask).unwrap();
            assert_eq!(size, SIZE.map(usize::from));
            let Full::Light(level) = full else { panic!() };
            for row in level.light.chunks(size[0]) {
                // Neither repeated nor mirrored.
                let rises = |two: &[Light]| two[0][1].to_f32() < two[1][1].to_f32();
                let [first, last] = [&row[..20], &row[size[0] - 20..]];
                assert!([first, last].iter().all(|part| part.windows(2).all(rises)));
            }
        }
    }

    #[test]
    fn a_dng_keeps_what_whole_counts_have_no_room_for() {
        let [w, h] = SIZE.map(usize::from);
        // Twice as much every 16 pixels.
        let uneven = |y: usize| (y % 8) as i32 * 40;
        let floats = (0..w * h).flat_map(|i| 2f32.powf((i % w) as f32 / 16.0 - 20.0).to_le_bytes());
        let counts = (0..w * h).flat_map(|i| {
            let count = 100 * (i % w) as i32 + uneven(i / w);
            (count as u16).to_le_bytes()
        });
        let levels: Vec<u8> = (0..h)
            .flat_map(|y| [uneven(y), 1])
            .flat_map(i32::to_le_bytes)
            .collect();
        let plain = |kind: u16, count: usize, bytes: &[u8]| Value::Plain {
            kind,
            count,
            bytes: bytes.to_vec(),
        };
        let long = |value: usize| plain(4, 1, &(value as u32).to_le_bytes());
        let file = |bits: u16, data: Vec<u8>, own: &dyn Fn() -> (u16, Value)| {
            let whole = |start: usize| {
                let mut tags = vec![
                    (256, Value::short(SIZE[0])),
                    (257, Value::short(SIZE[1])),
                    (258, Value::short(bits)),
                    (259, Value::short(1)),
                    (262, Value::short(32803)),
                    (273, long(start)),
                    (277, Value::short(1)),
                    (278, Value::short(SIZE[1])),
                    (279, long(data.len())),
                    (33421, plain(3, 2, &[2, 0, 2, 0])),
                    (33422, plain(1, 4, &[0, 1, 1, 2])),
                    (50706, plain(1, 4, &[1, 4, 0, 0])),
                    own(),
                ];
                tags.sort_by_key(|(tag, _)| *tag);
                Block(tags).file()
            };
            [whole(whole(0).len()), data].concat()
        };
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        let greens = |bytes: Vec<u8>| -> Vec<f32> {
            let raw = FlashRaw::open(&bytes).unwrap();
            let ((_, full), _) = develop(&raw, &bytes, &ask).unwrap();
            let Full::Light(level) = full else { panic!() };
            level.light.iter().map(|p| p[1].to_f32()).collect()
        };
        // Floating point.
        let light = greens(file(32, floats.collect(), &|| (339, Value::short(3))));
        // A few times what the last of 14 bits stands for.
        let dark = &light[h / 2 * w..][128..192];
        assert!(dark.windows(3).all(|v| v[0] < v[2]), "{dark:?}");
        // A black for each row.
        let light = greens(file(16, counts.collect(), &|| {
            (50716, plain(10, h, &levels))
        }));
        let across = |y: usize| light[(h / 2 + y) * w + w / 2];
        assert!((1..8).all(|y| (across(y) / across(0) - 1.0).abs() < 0.01));
    }

    #[test]
    fn pixels_are_made_square() {
        let light = [0.0, 1.0, 3.0, 5.0].map(|v| [v, v, v, 1.0].map(f16::from_f32));
        let size = [2, 2];
        let full = || {
            let light = light.to_vec();
            Full::Light(Level { size, light })
        };
        let of = |by: [f64; 2]| {
            let (size, full) = squared(size, full(), by).unwrap();
            let Full::Light(level) = full else { panic!() };
            assert_eq!(level.size, size);
            let light: Vec<f32> = level.light.iter().map(|p| p[0].to_f32()).collect();
            (size, light)
        };
        assert_eq!(of([1.0, 1.0]), (size, vec![0.0, 1.0, 3.0, 5.0]));
        assert_eq!(
            of([1.0, 2.0]),
            ([2, 4], vec![0.0, 1.0, 0.75, 2.0, 2.25, 4.0, 3.0, 5.0])
        );
        assert_eq!(
            of([2.0, 1.0]),
            ([4, 2], vec![0.0, 0.25, 0.75, 1.0, 3.0, 3.5, 4.5, 5.0])
        );
    }
}
