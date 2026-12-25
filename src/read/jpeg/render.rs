//! From coefficients to pixels, a strip of the picture at a time, bit for bit
//! as libjpeg-turbo has them.

use super::header::{Color, Header};
use libjpeg_turbo_rs::decode::idct::idct_8x8_12bit;
use libjpeg_turbo_rs::simd::{SimdRoutines, detect};
use std::ops::Range;

/// About how many rows a strip has.
const STRIP: usize = 128;

/// Where a strip's coefficients come from.
pub trait Blocks {
    /// Fills in a block, and says whether more than its brightness is other
    /// than 0. `None` where the file has nothing for it.
    fn block(&mut self, spot: Spot, out: &mut [i16; 64]) -> Option<bool>;
}

/// A block's place: its MCU, which of the MCU's blocks it is, and where it is
/// in its component, in blocks.
#[derive(Clone, Copy)]
pub struct Spot {
    pub mcu: usize,
    pub index: usize,
    pub component: usize,
    pub x: usize,
    pub y: usize,
}

/// A sample of 8 bits, or one of 12 in the low end of 16.
pub trait Sample: Copy + Default + Into<u16> + Send + Sync {
    const TOP: i32;

    /// The nearest one there is.
    fn new(value: i32) -> Self;

    /// One known to be in range.
    fn of(value: u16) -> Self;

    /// From coefficients to samples.
    fn transform(simd: &SimdRoutines, block: &[i16; 64], steps: &[u16; 64]) -> [Self; 64];

    /// A row of RGB from one of each of YCbCr.
    fn rgb(simd: &SimdRoutines, from: [&[Self]; 3], out: &mut [Self]);
}

impl Sample for u8 {
    const TOP: i32 = 255;

    fn new(value: i32) -> u8 {
        value.clamp(0, Self::TOP) as u8
    }

    fn of(value: u16) -> u8 {
        value as u8
    }

    #[inline]
    fn transform(simd: &SimdRoutines, block: &[i16; 64], steps: &[u16; 64]) -> [u8; 64] {
        let mut out = [0; 64];
        (simd.idct_islow)(block, steps, &mut out);
        out
    }

    fn rgb(simd: &SimdRoutines, [y, cb, cr]: [&[u8]; 3], out: &mut [u8]) {
        simd.ycbcr_to_rgb_row(y, cb, cr, out, y.len());
    }
}

impl Sample for u16 {
    const TOP: i32 = 4095;

    fn new(value: i32) -> u16 {
        value.clamp(0, Self::TOP) as u16
    }

    fn of(value: u16) -> u16 {
        value
    }

    fn transform(_: &SimdRoutines, block: &[i16; 64], steps: &[u16; 64]) -> [u16; 64] {
        let product = |i: usize| block[i].wrapping_mul(steps[i] as i16);
        idct_8x8_12bit(&std::array::from_fn(product)).map(|v| u16::new(i32::from(v) + 2048))
    }

    fn rgb(_: &SimdRoutines, [y, cb, cr]: [&[u16]; 3], out: &mut [u16]) {
        let from = y.iter().zip(cb).zip(cr);
        for (out, ((&y, &cb), &cr)) in out.as_chunks_mut().0.iter_mut().zip(from) {
            *out = to_rgb([y, cb, cr].map(i32::from), 12).map(|v| v as u16);
        }
    }
}

/// From YCbCr of so many bits.
pub fn to_rgb([y, cb, cr]: [i32; 3], bits: u32) -> [i32; 3] {
    let middle = 1 << (bits - 1);
    // BT.601's numbers in 65536ths.
    let color = |blue: i64, red: i64| {
        let sum = blue * i64::from(cb - middle) + red * i64::from(cr - middle);
        (y + ((sum + (1 << 15)) >> 16) as i32).clamp(0, 2 * middle - 1)
    };
    [color(0, 91881), color(-22554, -46802), color(116130, 0)]
}

struct Component {
    /// Blocks per MCU.
    h: usize,
    v: usize,
    /// Samples in a row, those past the picture's edge included.
    stride: usize,
    /// Samples that belong to the picture.
    size: [usize; 2],
    spread: Spread,
    steps: [u16; 64],
}

/// How a component gets from its own samples to one for every pixel.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Spread {
    /// It has them.
    None,
    /// Each pixel is three parts the nearest sample and one part the next,
    /// with half as many samples across, down, or both ways.
    Across,
    Down,
    Both,
    /// The sample a pixel falls in, for everything unusual.
    Nearest,
}

impl Spread {
    /// `most` is the largest number of blocks per MCU, of any component.
    fn of([h, v]: [usize; 2], most: [usize; 2], width: usize) -> Spread {
        match [h * 2 == most[0], v * 2 == most[1]] {
            _ if [h, v] == most => Spread::None,
            [true, false] if v == most[1] && width > 2 => Spread::Across,
            [false, true] if h == most[0] => Spread::Down,
            [true, true] if width > 2 => Spread::Both,
            _ => Spread::Nearest,
        }
    }

    /// Whether it takes two rows of samples to make one of pixels.
    fn looks_around(self) -> bool {
        matches!(self, Spread::Down | Spread::Both)
    }
}

pub struct Renderer {
    size: [usize; 2],
    color: Color,
    components: Vec<Component>,
    /// Blocks per MCU, of whichever component has the most.
    most: [usize; 2],
    /// Across and down.
    pub mcus: [usize; 2],
    /// Rows of MCUs in a strip.
    pub tall: usize,
    simd: SimdRoutines,
}

/// Memory to draw in.
#[derive(Default)]
pub struct Canvas<S> {
    planes: [Vec<S>; 4],
    wide: [Vec<S>; 4],
    sums: Vec<u16>,
    rgb: Vec<S>,
}

impl Renderer {
    pub fn new(header: &Header) -> Renderer {
        let (most, mcus) = (header.most(), header.mcus());
        let components = header.components.iter().map(|c| Component {
            h: c.h,
            v: c.v,
            stride: mcus[0] * c.h * 8,
            size: c.size,
            spread: Spread::of([c.h, c.v], most, c.size[0]),
            steps: c.steps.unwrap_or([1; 64]),
        });
        Renderer {
            size: header.size,
            color: header.color,
            components: components.collect(),
            most,
            mcus,
            tall: STRIP.div_ceil(most[1] * 8),
            simd: detect(),
        }
    }

    /// Samples per pixel in what it draws.
    pub fn channels(&self) -> usize {
        self.components.len()
    }

    /// Samples in a strip, but for the last one, which may have fewer.
    pub fn strip_samples(&self) -> usize {
        self.tall * self.most[1] * 8 * self.row_samples()
    }

    fn row_samples(&self) -> usize {
        self.size[0] * self.channels()
    }

    pub fn strips(&self) -> usize {
        self.mcus[1].div_ceil(self.tall)
    }

    /// The rows of MCUs it takes to draw a strip: its own, and one more on
    /// either side where samples there show in it.
    pub fn rows(&self, strip: usize) -> Range<usize> {
        let around = usize::from(self.components.iter().any(|c| c.spread.looks_around()));
        let last = self.mcus[1];
        (strip * self.tall).saturating_sub(around).min(last)
            ..((strip + 1) * self.tall + around).min(last)
    }

    pub fn draw<S: Sample>(
        &self,
        strip: usize,
        blocks: &mut impl Blocks,
        out: &mut [S],
        on: &mut Canvas<S>,
    ) {
        let own = strip * self.tall..(strip + 1) * self.tall;
        let rows = self.rows(strip);
        for (c, plane) in self.components.iter().zip(&mut on.planes) {
            plane.resize(rows.len() * c.v * 8 * c.stride, S::default());
        }
        let mut block = [0; 64];
        for row in rows.clone() {
            for across in 0..self.mcus[0] {
                let mut index = 0;
                for (component, c) in self.components.iter().enumerate() {
                    for down in 0..c.v {
                        // Of the rows around only the nearest samples show.
                        let nearest = if row < own.start { c.v - 1 } else { 0 };
                        let shows =
                            own.contains(&row) || c.spread.looks_around() && down == nearest;
                        for right in 0..c.h {
                            let spot = Spot {
                                mcu: row * self.mcus[0] + across,
                                index,
                                component,
                                x: across * c.h + right,
                                y: row * c.v + down,
                            };
                            index += 1;
                            if shows {
                                let more = blocks.block(spot, &mut block);
                                let top = (spot.y - rows.start * c.v) * 8;
                                let plane = &mut on.planes[component];
                                self.samples(
                                    c,
                                    &block,
                                    more,
                                    &mut plane[top * c.stride + spot.x * 8..],
                                );
                            }
                        }
                    }
                }
            }
        }
        let first = own.start * self.most[1] * 8;
        for (i, line) in out.chunks_exact_mut(self.row_samples()).enumerate() {
            self.line(first + i, rows.start, on, line);
        }
    }

    #[inline]
    fn samples<S: Sample>(
        &self,
        c: &Component,
        block: &[i16; 64],
        more: Option<bool>,
        out: &mut [S],
    ) {
        if more != Some(true) {
            let brightness = if more.is_some() { block[0] } else { 0 };
            let mean = (i32::from(brightness.wrapping_mul(c.steps[0] as i16)) + 4) >> 3;
            let mean = S::new(mean + (S::TOP + 1) / 2);
            for line in out.chunks_mut(c.stride).take(8) {
                line[..8].fill(mean);
            }
            return;
        }
        let samples = S::transform(&self.simd, block, &c.steps);
        for (line, from) in out.chunks_mut(c.stride).zip(samples.as_chunks::<8>().0) {
            line[..8].copy_from_slice(from);
        }
    }

    /// One row of pixels. `top` is the row of MCUs the planes begin with.
    fn line<S: Sample>(&self, y: usize, top: usize, on: &mut Canvas<S>, out: &mut [S]) {
        let Canvas {
            planes,
            wide,
            sums,
            rgb,
        } = on;
        let row = |n: usize, y: usize| {
            let c = &self.components[n];
            &planes[n][(y - top * c.v * 8) * c.stride..][..c.size[0]]
        };
        for (n, (c, wide)) in self.components.iter().zip(wide.iter_mut()).enumerate() {
            let near = y * c.v / self.most[1];
            // The other row a pixel lies between.
            let far = if y.is_multiple_of(2) {
                near.saturating_sub(1)
            } else {
                (near + 1).min(c.size[1] - 1)
            };
            match c.spread {
                Spread::None => {}
                Spread::Across => {
                    sums.clear();
                    sums.extend(row(n, near).iter().map(|&v| v.into()));
                    wide.resize(c.size[0] * 2, S::default());
                    spread_across(sums, 2, [1, 2], wide);
                }
                Spread::Down => {
                    let round = 1 + (y % 2) as u16;
                    let sums = sum(row(n, near), row(n, far));
                    wide.clear();
                    wide.extend(sums.map(|v| S::of((v + round) >> 2)));
                }
                Spread::Both => {
                    sums.clear();
                    sums.extend(sum(row(n, near), row(n, far)));
                    wide.resize(c.size[0] * 2, S::default());
                    spread_across(sums, 4, [8, 7], wide);
                }
                Spread::Nearest => {
                    let near = row(n, near);
                    wide.clear();
                    wide.extend((0..self.size[0]).map(|x| near[x * c.h / self.most[0]]));
                }
            }
        }
        let width = self.size[0];
        let full = |n: usize| match self.components[n].spread {
            Spread::None => &row(n, y)[..width],
            _ => &wide[n][..width],
        };
        match self.color {
            Color::Gray => out.copy_from_slice(full(0)),
            Color::YCbCr => S::rgb(&self.simd, [full(0), full(1), full(2)], out),
            Color::Rgb => together([full(0), full(1), full(2)], out),
            Color::Cmyk => together([full(0), full(1), full(2), full(3)], out),
            Color::Ycck => {
                rgb.resize(width * 3, S::default());
                S::rgb(&self.simd, [full(0), full(1), full(2)], rgb);
                let out = out.as_chunks_mut::<4>().0.iter_mut();
                let pixels = out.zip(rgb.as_chunks::<3>().0);
                for ((out, rgb), &k) in pixels.zip(full(3)) {
                    for (out, &v) in out.iter_mut().zip(rgb) {
                        *out = S::new(S::TOP - i32::from(v.into()));
                    }
                    out[3] = k;
                }
            }
        }
    }
}

/// Puts the channels of each pixel next to each other.
fn together<S: Sample, const N: usize>(from: [&[S]; N], out: &mut [S]) {
    for (x, out) in out.as_chunks_mut::<N>().0.iter_mut().enumerate() {
        *out = from.map(|channel| channel[x]);
    }
}

/// Three parts of one row and one part of the other.
fn sum<S: Sample>(near: &[S], far: &[S]) -> impl Iterator<Item = u16> {
    near.iter().zip(far).map(|(&a, &b)| 3 * a.into() + b.into())
}

/// Twice the samples across, each three parts the nearest and one part the
/// next. libjpeg rounds the left and the right one of two differently, and
/// both ways are needed to come out where it does.
#[inline(always)]
fn spread_across<S: Sample>(from: &[u16], shift: u32, [left, right]: [u16; 2], out: &mut [S]) {
    let last = from.len() - 1;
    out[0] = S::of((from[0] * 4 + left) >> shift);
    out[2 * last + 1] = S::of((from[last] * 4 + right) >> shift);
    let pairs = from[..last].iter().zip(&from[1..]);
    for (out, (&a, &b)) in out[1..].as_chunks_mut().0.iter_mut().zip(pairs) {
        *out = [3 * a + b + right, 3 * b + a + left].map(|v| S::of(v >> shift));
    }
}
