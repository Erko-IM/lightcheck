//! A picture as video codecs keep it, brightness in one plane and colour in
//! two more that are often smaller, and its way to RGB.

use super::mix::{Whole, fourths};
use crate::picture::Area;
use crate::read::{Ask, Error, broken, room};
use rayon::prelude::*;
use std::borrow::Cow;

/// What a picture's planes hold.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Form {
    /// Brightness alone.
    pub gray: bool,
    /// Of brightness, and of colour.
    pub bits: [u32; 2],
    /// How many pixels share a colour, across and down: 1 or 2.
    pub shared: [usize; 2],
    /// Whether a shared colour belongs to the first of its pixels, across and
    /// down, or in between them.
    pub first: [bool; 2],
    /// What brightness and colour were made with, as ITU-T H.273 numbers it.
    pub matrix: u16,
    /// Whether samples use all the values there are.
    pub full: bool,
}

impl Form {
    /// Bits of each sample once it is RGB.
    pub fn depth(&self) -> u32 {
        self.bits[0].max(self.bits[1])
    }

    /// Bytes a sample takes.
    fn wide(&self) -> usize {
        if self.depth() > 8 { 2 } else { 1 }
    }

    fn plane(&self, plane: usize, size: [usize; 2]) -> [usize; 2] {
        match plane {
            0 => size,
            _ if self.gray => [0, 0],
            _ => [0, 1].map(|i| size[i].div_ceil(self.shared[i])),
        }
    }
}

/// Planes a decoder lends, each with the bytes from one row to the next.
pub struct Frame<'a> {
    pub form: Form,
    pub size: [usize; 2],
    pub planes: [(Cow<'a, [u8]>, usize); 3],
}

pub struct Planes {
    pub form: Form,
    pub size: [usize; 2],
    /// Without gaps, and samples of two bytes with the lowest first.
    bytes: [Vec<u8>; 3],
}

impl Planes {
    pub fn new(form: Form, size: [usize; 2]) -> Result<Planes, Error> {
        let plane = |c: usize| match form.plane(c, size) {
            [0, 0] => Ok(Vec::new()),
            [w, h] => room(w, h, form.wide()),
        };
        Ok(Planes {
            form,
            size,
            bytes: [plane(0)?, plane(1)?, plane(2)?],
        })
    }

    /// Puts a tile, of which `each` is meant to show, where it belongs.
    pub fn put(&mut self, frame: &Frame, each: [usize; 2], at: [usize; 2]) -> Result<(), Error> {
        let form = self.form;
        let part = [0, 1].map(|i| each[i].min(self.size[i].saturating_sub(at[i])));
        let split = !form.gray && (0..2).any(|i| !at[i].is_multiple_of(form.shared[i]));
        if frame.form != form || split || (0..2).any(|i| frame.size[i] < part[i]) {
            return Err(broken("its tiles don't fit together"));
        }
        let wide = form.wide();
        for (c, (from, stride)) in frame.planes.iter().enumerate() {
            let ([w, h], [across, _]) = (form.plane(c, part), form.plane(c, self.size));
            if w == 0 {
                continue;
            }
            let at = if c == 0 {
                at
            } else {
                [0, 1].map(|i| at[i] / form.shared[i])
            };
            let rows = self.bytes[c].chunks_exact_mut(across * wide).skip(at[1]);
            for (to, from) in rows.zip(from.chunks(*stride)).take(h) {
                to[at[0] * wide..][..w * wide].copy_from_slice(&from[..w * wide]);
            }
        }
        Ok(())
    }

    /// Its brightness as large as another picture, with what is in `from` over
    /// what is in `to` there.
    pub fn fitted(&self, from: Area, to: Area, size: [usize; 2]) -> Result<Planes, Error> {
        let form = Form {
            gray: true,
            ..self.form
        };
        let mut out = Planes::new(form, size)?;
        let wide = form.wide();
        let rows = out.bytes[0].chunks_exact_mut(size[0] * wide);
        for (y, row) in rows.skip(to.y).take(to.h).enumerate() {
            let old = self.row(0, from.y + y * from.h / to.h);
            let pixels = row.chunks_exact_mut(wide);
            for (x, out) in pixels.skip(to.x).take(to.w).enumerate() {
                let x = from.x + x * from.w / to.w;
                out.copy_from_slice(&old[x * wide..][..wide]);
            }
        }
        Ok(out)
    }

    fn row(&self, plane: usize, y: usize) -> &[u8] {
        let row = self.form.plane(plane, self.size)[0] * self.form.wide();
        &self.bytes[plane][y * row..][..row]
    }

    /// Whether `colors` can make RGB of it.
    pub fn mixes(&self) -> bool {
        self.form.gray || Mix::new(&self.form).is_some()
    }

    /// Its colours as the first three of `channels` samples a pixel, of as
    /// many bits as it has itself.
    pub fn colors(&self, channels: usize, out: &mut [u8], ask: &Ask) -> Result<(), Error> {
        let mix = Mix::new(&self.form).ok_or(Error::Unknown)?;
        if let Some(whole) = Whole::new(&mix, &self.form) {
            return match (self.form.wide(), channels) {
                (1, 3) => self.whole::<1, 3>(&whole, out, ask),
                (1, _) => self.whole::<1, 4>(&whole, out, ask),
                (_, 3) => self.whole::<2, 3>(&whole, out, ask),
                _ => self.whole::<2, 4>(&whole, out, ask),
            };
        }
        let top = ((1u32 << self.form.depth()) - 1) as f32;
        let one = |[v]: [u8; 1]| f32::from(v);
        let two = |v: [u8; 2]| f32::from(u16::from_le_bytes(v));
        let to_two = |v: f32| (v.min(top) as u16).to_le_bytes();
        match (self.form.wide(), channels) {
            (1, 3) => self.rgb::<1, 3>(&mix, out, one, |v| [v as u8], ask),
            (1, _) => self.rgb::<1, 4>(&mix, out, one, |v| [v as u8], ask),
            (_, 3) => self.rgb::<2, 3>(&mix, out, two, to_two, ask),
            _ => self.rgb::<2, 4>(&mix, out, two, to_two, ask),
        }
    }

    /// `B` bytes a sample and `C` samples a pixel, in whole numbers.
    fn whole<const B: usize, const C: usize>(
        &self,
        mix: &Whole,
        out: &mut [u8],
        ask: &Ask,
    ) -> Result<(), Error> {
        let width = self.size[0];
        out.par_chunks_exact_mut(width * C * B)
            .enumerate()
            .with_min_len(8)
            .try_for_each_init(
                || (Vec::new(), [vec![0; width], vec![0; width]]),
                |(line, colors), (y, out)| {
                    if y % 64 == 0 {
                        ask.go_on()?;
                    }
                    let ([here, other], part) = self.rows_of_colors(y);
                    for (color, spread) in (1..).zip(&mut *colors) {
                        let rows = [here, other].map(|y| self.row(color, y).as_chunks::<B>().0);
                        mix.spread(color, rows, fourths(part), line, spread);
                    }
                    let light = self.row(0, y).as_chunks::<B>().0;
                    let pixels = out.as_chunks_mut::<B>().0.as_chunks_mut::<C>().0;
                    mix.row(light, [&colors[0], &colors[1]], pixels);
                    Ok(())
                },
            )
    }

    /// The row of colours that a row of pixels has, the one next to it that is
    /// nearest, and how much of it the pixels have of that one.
    fn rows_of_colors(&self, y: usize) -> ([usize; 2], f32) {
        let Form { shared, first, .. } = self.form;
        let here = y / shared[1];
        let last = (self.size[1] - 1) / shared[1];
        let [before, after] = beside(first[1]);
        let (other, part) = match (shared[1], y % 2) {
            (1, _) => (here, 0.0),
            (_, 0) => (here.saturating_sub(1), before),
            _ => ((here + 1).min(last), after),
        };
        ([here, other], part)
    }

    /// `B` bytes a sample and `C` samples a pixel.
    fn rgb<const B: usize, const C: usize>(
        &self,
        mix: &Mix,
        out: &mut [u8],
        value: impl Fn([u8; B]) -> f32 + Sync,
        put: impl Fn(f32) -> [u8; B] + Sync,
        ask: &Ask,
    ) -> Result<(), Error> {
        let width = self.size[0];
        out.par_chunks_exact_mut(width * C * B)
            .enumerate()
            .with_min_len(8)
            .try_for_each_init(
                || (Vec::new(), vec![0f32; width], vec![0f32; width]),
                |(line, blue, red), (y, out)| {
                    if y % 64 == 0 {
                        ask.go_on()?;
                    }
                    self.spread(1, y, &value, line, blue);
                    self.spread(2, y, &value, line, red);
                    let light = self.row(0, y).as_chunks::<B>().0;
                    let pixels = out.as_chunks_mut::<B>().0.as_chunks_mut::<C>().0;
                    let ([zero, zero_blue, zero_red], m) = (mix.zero, mix.rows);
                    for ((out, light), (blue, red)) in
                        pixels.iter_mut().zip(light).zip(blue.iter().zip(&*red))
                    {
                        let v = [value(*light) - zero, blue - zero_blue, red - zero_red];
                        for (out, m) in out.iter_mut().zip(&m) {
                            *out = put(m[0] * v[0] + m[1] * v[1] + m[2] * v[2] + 0.5);
                        }
                    }
                    Ok(())
                },
            )
    }

    /// One row of a colour plane, spread over the pixels that share it.
    fn spread<const B: usize>(
        &self,
        plane: usize,
        y: usize,
        value: impl Fn([u8; B]) -> f32,
        line: &mut Vec<f32>,
        out: &mut [f32],
    ) {
        let Form { shared, first, .. } = self.form;
        let row = |y: usize| {
            let row = self.row(plane, y).as_chunks::<B>().0;
            row.iter().map(|&v| value(v))
        };
        let ([here, other], part) = self.rows_of_colors(y);
        line.clear();
        if part == 0.0 {
            line.extend(row(here));
        } else {
            line.extend(row(here).zip(row(other)).map(|(a, b)| a + (b - a) * part));
        }
        if shared[0] == 1 {
            out.copy_from_slice(line);
            return;
        }
        // Beyond the last colour there is only itself.
        line.extend(line.last().copied());
        let [before, after] = beside(first[0]);
        let mut left = line[0];
        for (pair, line) in out.chunks_mut(2).zip(line.windows(2)) {
            let (own, right) = (line[0], line[1]);
            pair[0] = own + (left - own) * before;
            if let Some(second) = pair.get_mut(1) {
                *second = own + (right - own) * after;
            }
            left = own;
        }
    }

    /// Its brightness as sample `at` of `channels` a pixel, of `bits` each.
    pub fn grays(
        &self,
        at: usize,
        channels: usize,
        bits: u32,
        out: &mut [u8],
        ask: &Ask,
    ) -> Result<(), Error> {
        let (zero, span) = light(self.form.bits[0], self.form.full);
        let top = ((1u32 << bits) - 1) as f32;
        let scale = top / span;
        // Few enough values to have them all ready.
        let table: Vec<u16> = (0..1u32 << self.form.bits[0])
            .map(|v| ((v as f32 - zero) * scale + 0.5).clamp(0.0, top) as u16)
            .collect();
        let (wide, to_wide) = (self.form.wide(), if bits > 8 { 2 } else { 1 });
        out.par_chunks_exact_mut(self.size[0] * channels * to_wide)
            .enumerate()
            .with_min_len(8)
            .try_for_each(|(y, out)| {
                if y % 64 == 0 {
                    ask.go_on()?;
                }
                let from = self.row(0, y).chunks_exact(wide);
                for (out, from) in out.chunks_exact_mut(channels * to_wide).zip(from) {
                    let v = match *from {
                        [low, high] => u16::from_le_bytes([low, high]).into(),
                        _ => usize::from(from[0]),
                    };
                    let v = table[v % table.len()].to_le_bytes();
                    out[at * to_wide..][..to_wide].copy_from_slice(&v[..to_wide]);
                }
                Ok(())
            })
    }
}

/// Of two pixels that share a colour, how much the first has of the colour
/// before theirs, and the second of the one after: as near as they lie to
/// where each was measured.
pub fn beside(first: bool) -> [f32; 2] {
    if first { [0.0, 0.5] } else { [0.25; 2] }
}

/// Where samples of brightness start, and how far it is from there to white.
fn light(bits: u32, full: bool) -> (f32, f32) {
    if full {
        (0.0, ((1u32 << bits) - 1) as f32)
    } else {
        ((16u32 << (bits - 8)) as f32, (219u32 << (bits - 8)) as f32)
    }
}

/// What makes red, green and blue of a pixel's three samples.
pub struct Mix {
    pub zero: [f32; 3],
    pub rows: [[f32; 3]; 3],
}

impl Mix {
    /// `None` for one of the rare ways that this isn't a matrix for.
    pub fn new(form: &Form) -> Option<Mix> {
        let top = ((1u32 << form.depth()) - 1) as f64;
        let (zero, span) = light(form.bits[0], form.full);
        let y = top / f64::from(span);
        let bits = form.bits[1];
        let middle = (1u32 << (bits - 1)) as f32;
        let colors = if form.full {
            (1u32 << bits) - 1
        } else {
            224 << (bits - 8)
        };
        let c = top / f64::from(colors);
        let (red, blue) = match form.matrix {
            // Not mixed at all: green, blue and red.
            0 if form.shared == [1, 1] => {
                let y = y as f32;
                return Some(Mix {
                    zero: [zero; 3],
                    rows: [[0.0, 0.0, y], [y, 0.0, 0.0], [0.0, y, 0.0]],
                });
            }
            8 => {
                let (y, c) = (y as f32, c as f32);
                return Some(Mix {
                    zero: [zero, middle, middle],
                    rows: [[y, -c, c], [y, c, 0.0], [y, -c, -c]],
                });
            }
            1 => (0.2126, 0.0722),
            4 => (0.30, 0.11),
            // Said nowhere, it is the one JPEG has.
            0 | 2 | 5 | 6 => (0.299, 0.114),
            7 => (0.212, 0.087),
            9 | 10 => (0.2627, 0.0593),
            _ => return None,
        };
        let green = 1.0 - red - blue;
        let rows = [
            [y, 0.0, 2.0 * (1.0 - red) * c],
            [
                y,
                -2.0 * blue * (1.0 - blue) / green * c,
                -2.0 * red * (1.0 - red) / green * c,
            ],
            [y, 2.0 * (1.0 - blue) * c, 0.0],
        ];
        Some(Mix {
            zero: [zero, middle, middle],
            rows: rows.map(|row| row.map(|v| v as f32)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;
    use std::sync::atomic::AtomicBool;

    fn planes(form: Form, size: [usize; 2], planes: [&[u8]; 3]) -> Planes {
        let wide = form.wide();
        let strides = [0, 1, 2].map(|c| (form.plane(c, size)[0] * wide).max(1));
        let mut all = Planes::new(form, size).unwrap();
        let frame = Frame {
            form,
            size,
            planes: [0, 1, 2].map(|c| (planes[c].into(), strides[c])),
        };
        all.put(&frame, size, [0, 0]).unwrap();
        all
    }

    fn rgb(planes: &Planes) -> Vec<u8> {
        let stop = AtomicBool::new(false);
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &stop,
        };
        let mut out = vec![0; planes.size[0] * planes.size[1] * 3 * planes.form.wide()];
        planes.colors(3, &mut out, &ask).unwrap();
        out
    }

    const EIGHT: Form = Form {
        gray: false,
        bits: [8, 8],
        shared: [1, 1],
        first: [true, true],
        matrix: 6,
        full: true,
    };

    #[test]
    fn colors_come_out_as_the_standard_has_them() {
        // Red, green and blue at their fullest, then white and black.
        let all = [
            [76, 150, 29, 255, 0].as_slice(),
            &[85, 44, 255, 128, 128],
            &[255, 21, 107, 128, 128],
        ];
        let want = [254, 0, 0, 0, 255, 1, 0, 0, 254, 255, 255, 255, 0, 0, 0];
        assert_eq!(rgb(&planes(EIGHT, [5, 1], all)), want);
        let limited = Form {
            full: false,
            matrix: 1,
            ..EIGHT
        };
        let all = [[235, 16, 63].as_slice(), &[128, 128, 102], &[128, 128, 240]];
        assert_eq!(
            rgb(&planes(limited, [3, 1], all)),
            [255, 255, 255, 0, 0, 0, 255, 1, 0]
        );
    }

    #[test]
    fn a_picture_that_was_never_mixed_comes_out_exact() {
        let form = Form {
            bits: [10, 10],
            matrix: 0,
            ..EIGHT
        };
        let bytes = |values: [u16; 3]| values.map(u16::to_le_bytes).concat();
        let (g, b, r) = ([0, 1023, 511], [1, 2, 3], [1022, 700, 0]);
        let got = rgb(&planes(form, [3, 1], [&bytes(g), &bytes(b), &bytes(r)]));
        let want = [1022u16, 0, 1, 700, 1023, 2, 0, 511, 3].map(u16::to_le_bytes);
        assert_eq!(got, want.concat());
    }

    #[test]
    fn shared_colors_spread_from_where_they_were_measured() {
        let gray = [100u8; 15];
        let (blue, red) = ([128, 228, 128, 128, 128, 128], [128u8; 6]);
        let blues = |first| {
            let form = Form {
                shared: [2, 2],
                first,
                ..EIGHT
            };
            // Five by three pixels, three by two colours.
            let all = rgb(&planes(form, [5, 3], [&gray, &blue, &red]));
            let blues: Vec<i32> = all.chunks(3).map(|p| i32::from(p[2]) - 100).collect();
            [blues[..5].to_vec(), blues[5..10].to_vec()]
        };
        // A step of 100 is worth 177 of blue, of which 155 fit.
        assert_eq!(
            blues([true, true]),
            [[0, 89, 155, 89, 0], [0, 44, 89, 44, 0]]
        );
        assert_eq!(
            blues([false, false]),
            [[0, 44, 133, 133, 44], [0, 33, 100, 100, 33]]
        );
    }
}
