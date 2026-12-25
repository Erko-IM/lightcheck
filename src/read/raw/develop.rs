//! From what the sensor counted to light.
//!
//! A Bayer sensor's counts go through our own demosaicing a tile at a time,
//! straight into the finished picture, so nothing else of the picture's size
//! is held. Other sensors' pictures come out of `flashraw` in colour.

use super::super::{Ask, Error, broken, room};
use super::afar::{Afar, Spot};
use super::arri;
use super::bayer::Tile;
use super::lens;
use super::like::Shade;
use super::mosaic::{Mosaic, Pixel};
use super::preview;
use super::tone::{Look, even};
use crate::picture::{Full, Level, Light, to_half};
use flashraw::{
    ColorSpace, CorruptReason, DecodeOptions, FlashRaw, FrameInfo, Highlights, OutputFormat,
    RawFormat, RawFrame, RawPixelData,
};
use half::f16;
use rayon::prelude::*;

/// Whether some of the counts weren't there and are 0 instead.
fn is_short(frame: &RawFrame) -> bool {
    let mut all = frame.warnings().iter();
    all.any(|why| matches!(why.reason, CorruptReason::Truncated(_)))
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
    // A DNG can ask for its counts to be put right before anything else.
    let output = if raw.opcodes().iter().any(|op| op.list < 3) {
        OutputFormat::NormalizedF32
    } else {
        OutputFormat::RawU16
    };
    let (frame, theirs) = rayon::join(
        || raw.decode(DecodeOptions::new(output)),
        || preview::afar(raw, ask),
    );
    let mut frame = frame.map_err(broken)?;
    let short = is_short(&frame);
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
    if let Some(theirs) = theirs {
        let mut ours = straight(&mut mosaic, &theirs);
        if !mosaic.said
            && let Some(more) = look.balance(&ours, &theirs)
        {
            let had = mosaic.balance;
            mosaic.weigh(even([0, 1, 2].map(|c| had[c] * more[c])));
            look = sensor(&mosaic);
            ours = see(&mosaic, &theirs);
        }
        shade = look.like(ours, &theirs);
    }
    let make = |tile: &mut Tile, at: [usize; 2], size: [usize; 2], out: &mut [Pixel]| {
        mosaic.tile(tile, at, size, out);
    };
    Ok((size, tiles(size, ask, &look, shade, Tile::default, make)?))
}

/// Ours from as far away as theirs.
fn see<T: Copy + Into<f32> + Sync>(mosaic: &Mosaic<T>, theirs: &Afar) -> Afar {
    Afar::new(theirs.size, mosaic.size(), |area| mosaic.spot(area))
}

/// Has our picture lie where theirs does, and gives it from afar.
fn straight<T: Copy + Into<f32> + Sync>(mosaic: &mut Mosaic<T>, theirs: &Afar) -> Afar {
    let mut ours = see(mosaic, theirs);
    if mosaic.lens.moves() {
        // Phones and drones note what their own pictures don't have.
        let plain = mosaic.lens.plain();
        let noted = std::mem::replace(&mut mosaic.lens, plain);
        let without = see(mosaic, theirs);
        let agrees = without.agrees(theirs);
        if agrees > 0.9 && agrees > ours.agrees(theirs) + 0.02 {
            ours = without;
        } else {
            mosaic.lens = noted;
        }
    }
    if let Some(lens) = ours.bend(theirs).and_then(|bend| mosaic.lens.learn(bend)) {
        mosaic.lens = lens;
        ours = see(mosaic, theirs);
    }
    ours
}

/// A picture `flashraw` makes colours of itself.
fn finished(raw: &FlashRaw, ask: &Ask) -> Result<(([usize; 2], Full), bool), Error> {
    let mut options = DecodeOptions::new(OutputFormat::LinearRgbF32);
    options.color_space = ColorSpace::ProPhoto;
    options.highlights = Highlights::Blend;
    options.apply_gain_table_map = true;
    options.lens_correction = Some(lens::wanted());
    let (frame, theirs) = rayon::join(|| raw.decode(options), || preview::afar(raw, ask));
    let frame = frame.map_err(broken)?;
    let short = is_short(&frame);
    ask.go_on()?;
    let size = [frame.width as usize, frame.height as usize];
    let RawPixelData::F32(light) = &frame.data else {
        return Err(broken("it came out as something else"));
    };
    let (light, _) = light.as_chunks::<3>();
    let mut look = Look::finished(raw);
    let mut shade = Shade::default();
    if let Some(theirs) = theirs {
        let spot = |[x, y, w, h]: [usize; 4]| {
            let mut sum = [0f32; 3];
            let mut most = 0f32;
            for y in y..y + h {
                for p in &light[y * size[0] + x..][..w] {
                    for (sum, v) in sum.iter_mut().zip(p) {
                        *sum += v;
                        most = most.max(*v);
                    }
                }
            }
            Spot {
                light: sum.map(|v| v / (w * h) as f32),
                burnt: most > 0.97,
                strong: false,
            }
        };
        shade = look.like(Afar::new(theirs.size, size, spot), &theirs);
    }
    let copy = |(): &mut (), [x, y]: [usize; 2], [w, _]: [usize; 2], out: &mut [Pixel]| {
        for (i, out) in out.chunks_exact_mut(w).enumerate() {
            for (out, from) in out.iter_mut().zip(&light[(y + i) * size[0] + x..]) {
                *out = (*from, 1.0);
            }
        }
    };
    Ok(((size, tiles(size, ask, &look, shade, || (), copy)?), short))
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
    let mut light: Vec<Light> = bytemuck::allocation::try_zeroed_vec(size[0] * size[1])
        .map_err(|()| broken("it doesn't fit in memory"))?;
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
