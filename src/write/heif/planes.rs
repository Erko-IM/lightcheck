//! A picture's colours taken apart for a video codec: how bright each pixel
//! is in one plane, and how blue and how red in two more.

use crate::write::sheet::{Samples, Sheet};
use rayon::prelude::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Colors {
    /// Green, blue and red, as they are.
    Exact,
    /// Each pixel has its own.
    Own,
    /// 2 by 2 pixels share the colour at the first of them.
    First,
    /// They share the one in the middle between them.
    Middle,
}

/// How much red and how much blue make up brightness, as ITU-T H.273 has it.
pub fn weights(matrix: u8) -> [f32; 2] {
    match matrix {
        9 => [0.2627, 0.0593],
        _ => [0.299, 0.114],
    }
}

/// Part of a picture. Beyond its last row and column those go on.
#[derive(Clone, Copy)]
pub struct Part<'a> {
    pub sheet: &'a Sheet,
    pub at: [usize; 2],
    pub size: [usize; 2],
}

impl Part<'_> {
    /// One of its channels alone.
    pub fn channel(&self, channel: usize) -> Result<Vec<u16>, String> {
        match &self.sheet.samples {
            Samples::Eight(samples) => Ok(self.one(samples, channel)),
            Samples::Sixteen(samples) => Ok(self.one(samples, channel)),
            Samples::Float(_) => Err("this format has no floating point".into()),
        }
    }

    /// Brightness, blue and red, all from 0 to the highest value there is.
    pub fn split(&self, colors: Colors, weights: [f32; 2]) -> Result<[Vec<u16>; 3], String> {
        if colors == Colors::Exact {
            return Ok([self.channel(1)?, self.channel(2)?, self.channel(0)?]);
        }
        match &self.sheet.samples {
            Samples::Eight(samples) => Ok(self.mixed(samples, colors, weights)),
            Samples::Sixteen(samples) => Ok(self.mixed(samples, colors, weights)),
            Samples::Float(_) => Err("this format has no floating point".into()),
        }
    }

    /// Row `y` of it, counted from the one before its first.
    fn row<'s, T>(&self, samples: &'s [T], y: usize) -> &'s [T] {
        let y = (self.at[1] + y).saturating_sub(1);
        &samples[y.min(self.sheet.size[1] - 1) * self.sheet.row()..][..self.sheet.row()]
    }

    fn one<T: Copy + Into<u16> + Sync>(&self, samples: &[T], channel: usize) -> Vec<u16> {
        let ([w, h], channels) = (self.size, self.sheet.channels);
        let mut out = vec![0; w * h];
        out.par_chunks_exact_mut(w)
            .enumerate()
            .with_min_len(64)
            .for_each(|(y, out)| {
                let row = &self.row(samples, y + 1)[self.at[0] * channels..];
                let mut last = 0;
                let mut pixels = row.chunks_exact(channels).map(|p| p[channel].into());
                for out in out {
                    last = pixels.next().unwrap_or(last);
                    *out = last;
                }
            });
        out
    }

    fn mixed<T>(&self, samples: &[T], colors: Colors, [red, blue]: [f32; 2]) -> [Vec<u16>; 3]
    where
        T: Copy + Into<f32> + Sync,
    {
        let ([w, h], channels) = (self.size, self.sheet.channels);
        let step = if colors == Colors::Own { 1 } else { 2 };
        // How much a shared colour has of the pixels before, at and after its
        // place, in quarters.
        let parts = match colors {
            Colors::First => [1.0, 2.0, 1.0],
            Colors::Middle => [0.0, 2.0, 2.0],
            _ => [0.0, 4.0, 0.0],
        };
        let top = ((1u32 << self.sheet.bits) - 1) as f32;
        let middle = (1u32 << (self.sheet.bits - 1)) as f32;
        let bright = |[r, g, b]: [f32; 3]| red * r + (1.0 - red - blue) * g + blue * b;
        // From the one before its first pixel to the one after its last.
        let fetch = |y: usize, out: &mut Vec<[f32; 3]>| {
            let row = self.row(samples, y);
            let color = |p: &[T]| [p[0].into(), p[1].into(), p[2].into()];
            let before = self.at[0].saturating_sub(1);
            out.clear();
            if self.at[0] == 0 {
                out.push(color(row));
            }
            let from = row[before * channels..].chunks_exact(channels);
            out.extend(from.take(w + 2 - out.len()).map(color));
            let last = out[out.len() - 1];
            out.resize(w + 2, last);
        };
        let mut light = vec![0u16; w * h];
        let across = w.div_ceil(step);
        let [mut blues, mut reds] = [0, 1].map(|_| vec![0u16; across * h.div_ceil(step)]);
        light
            .par_chunks_mut(w * step)
            .zip(blues.par_chunks_exact_mut(across))
            .zip(reds.par_chunks_exact_mut(across))
            .enumerate()
            .with_min_len(32)
            .for_each_init(
                || [Vec::new(), Vec::new(), Vec::new()],
                |rows, (y, ((light, blues), reds))| {
                    for (i, row) in rows.iter_mut().enumerate() {
                        fetch(y * step + i, row);
                    }
                    for (light, row) in light.chunks_exact_mut(w).zip(&rows[1..]) {
                        for (light, &color) in light.iter_mut().zip(&row[1..]) {
                            *light = (bright(color) + 0.5) as u16;
                        }
                    }
                    for (x, (to_blue, to_red)) in blues.iter_mut().zip(reds).enumerate() {
                        let mut color = [0f32; 3];
                        for (row, down) in rows.iter().zip(parts) {
                            for (pixel, part) in row[x * step..].iter().zip(parts) {
                                for (sum, v) in color.iter_mut().zip(pixel) {
                                    *sum += v * part * down;
                                }
                            }
                        }
                        let [r, g, b] = color.map(|v| v / 16.0);
                        let y = bright([r, g, b]);
                        let far = |v: f32, weight: f32| {
                            let v = (v - y) / (2.0 - 2.0 * weight) + middle + 0.5;
                            v.clamp(0.0, top) as u16
                        };
                        (*to_blue, *to_red) = (far(b, blue), far(r, red));
                    }
                },
            );
        [light, blues, reds]
    }
}
