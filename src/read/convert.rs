//! Pixels whose space isn't a curve away from light, turned into light once
//! as they are read: CMYK, Lab, RGB through a table, and floating point.

use super::{Ask, Error, MOST, broken};
use crate::color::{Convert, Curve, Kind, Named, Source, Table, on_screen};
use crate::picture::{About, Alpha, Coded, Full, Level, Light, Picture, Sample, to_half};
use rayon::prelude::*;

/// The most a half float holds.
const MAX: f32 = 65504.0;

/// A file's profile, if it is one for pictures of so many colours.
pub fn profile(icc: &[u8], colors: usize) -> Option<Source> {
    let fits = match icc.get(16..20)? {
        b"CMYK" => colors == 4,
        // One for greys in an RGB picture is common, and its curve still says
        // what a grey is. So does RGB's for a picture of greys.
        b"GRAY" | b"RGB " => colors < 4,
        _ => false,
    };
    Source::from_icc(icc).filter(|_| fits)
}

/// What the whole numbers in a file mean, made ready once for all of its
/// pictures.
pub struct Space {
    source: Source,
    bits: u32,
    way: ToLight,
}

enum ToLight {
    /// A curve is all there is between them, so the numbers stay as they are.
    Curve(Table),
    Each(Way),
}

impl Space {
    /// `colors` is how many a pixel has: 1, 3 or, as ink, 4.
    pub fn new(
        source: Option<Source>,
        colors: usize,
        bits: u32,
        untagged: Named,
    ) -> Result<Space, Error> {
        let curves = source
            .as_ref()
            .is_none_or(|s| matches!(s.kind, Kind::Curves(_)));
        let (way, source) = if curves && colors < 4 {
            let source = source.unwrap_or_else(|| Source::assumed(untagged));
            (ToLight::Curve(Table::of_bits(&source, bits)), source)
        } else {
            // A table takes greys as RGB.
            let (way, source) = Way::new(source, colors.max(3), untagged)?;
            (ToLight::Each(way), source)
        };
        Ok(Space { source, bits, way })
    }

    pub fn picture(
        &self,
        size: [usize; 2],
        coded: Coded,
        about: About,
        ask: &Ask,
    ) -> Result<Picture, Error> {
        if !coded.holds(size) {
            return Err(broken("it ends early"));
        }
        let full = match &self.way {
            ToLight::Curve(table) => Full::Coded(coded, table.clone()),
            ToLight::Each(way) => rows(size, ask, |y, out| light(&coded, y, self.bits, way, out))?,
        };
        let about = About {
            bits: self.bits,
            ..about
        };
        Ok(Picture::new(size, self.source.clone(), full, about))
    }
}

/// The only picture in a file, of `about.bits` a sample.
pub fn picture(
    size: [usize; 2],
    coded: Coded,
    source: Option<Source>,
    about: About,
    ask: &Ask,
) -> Result<Picture, Error> {
    Space::new(source, coded.colors, about.bits, ask.untagged)?.picture(size, coded, about, ask)
}

/// A row of whole numbers as light.
fn light(coded: &Coded, y: usize, bits: u32, way: &Way, out: &mut [[f32; 4]]) -> Result<(), Error> {
    let raw = coded.raw(0, y, out.len());
    let top = ((1u32 << bits) - 1) as f32;
    let value = |i: usize| {
        let v = match coded.sample {
            Sample::U8 => raw[i].into(),
            Sample::U16 => u16::from_le_bytes([raw[i * 2], raw[i * 2 + 1]]),
            Sample::U16Swapped => u16::from_be_bytes([raw[i * 2], raw[i * 2 + 1]]),
        };
        (f32::from(v) / top).min(1.0)
    };
    let inks = coded.colors.max(3);
    let mut from = Vec::with_capacity(out.len() * inks);
    for (x, out) in out.iter_mut().enumerate() {
        let at = x * coded.channels;
        out[3] = match coded.alpha {
            Alpha::None => 1.0,
            _ => value(at + coded.colors),
        };
        // What the numbers mean goes for a colour not multiplied yet.
        let by = match coded.alpha {
            Alpha::Multiplied if out[3] > 0.0 => 1.0 / out[3],
            _ => 1.0,
        };
        from.extend((0..inks).map(|c| (value(at + c.min(coded.colors - 1)) * by).min(1.0)));
    }
    way.run(inks, &from, out)?;
    multiply(out);
    Ok(())
}

/// Multiplies colours by their alpha, as light is kept.
pub fn multiply(row: &mut [[f32; 4]]) {
    for p in row.iter_mut().filter(|p| p[3] < 1.0) {
        for c in 0..3 {
            p[c] *= p[3];
        }
    }
}

/// Room for a picture in light, black and see-through as yet.
pub fn dark([width, height]: [usize; 2]) -> Result<Vec<Light>, Error> {
    let bytes = width.checked_mul(height).and_then(|n| n.checked_mul(8));
    bytes
        .filter(|&bytes| bytes > 0 && bytes <= MOST)
        .and_then(|bytes| bytemuck::allocation::try_zeroed_vec(bytes / 8).ok())
        .ok_or_else(|| broken(format!("{width} by {height} pixels don't fit in memory")))
}

/// Builds a picture in light, `make` filling in one row at a time.
pub fn rows(
    size: [usize; 2],
    ask: &Ask,
    make: impl Fn(usize, &mut [[f32; 4]]) -> Result<(), Error> + Sync,
) -> Result<Full, Error> {
    bands(size, 1, ask, make)
}

/// The same with `high` rows at a time, or what is left of them at the end.
pub fn bands(
    size: [usize; 2],
    high: usize,
    ask: &Ask,
    make: impl Fn(usize, &mut [[f32; 4]]) -> Result<(), Error> + Sync,
) -> Result<Full, Error> {
    let mut light = dark(size)?;
    let high = high.min(size[1]);
    light
        .par_chunks_mut(size[0] * high)
        .enumerate()
        .with_min_len(4usize.div_ceil(high))
        .try_for_each_init(
            || vec![[0f32; 4]; size[0] * high],
            |band, (i, out)| {
                if i % 64usize.div_ceil(high) == 0 {
                    ask.go_on()?;
                }
                let band = &mut band[..out.len()];
                make(i * high, band)?;
                keep(band, out);
                Ok(())
            },
        )?;
    Ok(Full::Light(Level { size, light }))
}

/// Light as a picture keeps it. What isn't a number is black, and what is
/// brighter than a half float goes is as bright as can be: left alone, either
/// spreads when the picture is made smaller.
pub fn keep(row: &mut [[f32; 4]], out: &mut [Light]) {
    for v in row.as_flattened_mut() {
        *v = if v.is_nan() { 0.0 } else { v.clamp(-MAX, MAX) };
    }
    to_half(row, out);
}

/// What a row of samples, 0 to 1, needs to become light. The alpha is not a
/// colour and stays out of it.
pub enum Way {
    Curves([Curve; 3]),
    Table(Convert),
    /// Without a profile: the least wrong guess, as ink on white paper.
    Ink([Curve; 3]),
    Lab,
}

impl Way {
    /// The way, and the space it ends up in.
    pub fn new(
        source: Option<Source>,
        colors: usize,
        untagged: Named,
    ) -> Result<(Way, Source), Error> {
        let plain = || {
            let source = Source::assumed(untagged);
            let Kind::Curves(curves) = &source.kind else {
                unreachable!("built-in spaces have curves")
            };
            (curves.clone(), source.clone())
        };
        match (source, colors) {
            (Some(source), _) => match &source.kind {
                Kind::Curves(curves) if colors != 4 => {
                    Ok((Way::Curves(curves.clone()), source.clone()))
                }
                Kind::Curves(_) => Err(broken("its profile is for other colours than it has")),
                Kind::Table(profile) => {
                    let convert = Convert::new(profile, colors)
                        .ok_or_else(|| broken("its colour profile can't be used"))?;
                    Ok((Way::Table(convert), source))
                }
            },
            (None, 4) => {
                let (curves, source) = plain();
                Ok((
                    Way::Ink(curves),
                    Source {
                        name: "CMYK without a profile".into(),
                        ..source
                    },
                ))
            }
            (None, _) => {
                let (curves, source) = plain();
                Ok((Way::Curves(curves), source))
            }
        }
    }

    /// `from` has `colors` samples a pixel, 0 to 1. `out`'s colour gets the
    /// light and its alpha is left as it is.
    pub fn run(&self, colors: usize, from: &[f32], out: &mut [[f32; 4]]) -> Result<(), Error> {
        let pixels = out.iter_mut().zip(from.chunks_exact(colors));
        match self {
            Way::Curves([r, g, b]) => {
                for (out, p) in pixels {
                    let [red, green, blue] = if colors >= 3 {
                        [p[0], p[1], p[2]]
                    } else {
                        [p[0]; 3]
                    };
                    let mut light = [r.at(red), g.at(green), b.at(blue)];
                    if r.hlg {
                        light = on_screen(light);
                    }
                    out[..3].copy_from_slice(&light);
                }
            }
            Way::Ink([r, g, b]) => {
                for (out, p) in pixels {
                    let paper = 1.0 - p[3];
                    out[0] = r.at((1.0 - p[0]) * paper);
                    out[1] = g.at((1.0 - p[1]) * paper);
                    out[2] = b.at((1.0 - p[2]) * paper);
                }
            }
            Way::Table(convert) => {
                let mut light = vec![0f32; out.len() * 3];
                convert.run(from, &mut light);
                for (out, light) in out.iter_mut().zip(light.as_chunks::<3>().0) {
                    out[..3].copy_from_slice(light);
                }
            }
            Way::Lab => {
                for (out, p) in pixels {
                    let light = crate::color::lab([p[0], p[1], p[2]]);
                    out[..3].copy_from_slice(&light);
                }
            }
        }
        Ok(())
    }
}
