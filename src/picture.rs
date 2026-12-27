//! A decoded picture: its pixels at full size as the file has them, and
//! copies in light, each half the size of the one before, to draw it small
//! from.
//!
//! The full size stays in the file's own numbers because that is the least
//! memory it fits in, and for most TIFFs it is the file itself, not even
//! copied. Halving happens in light, where an average of two pixels is what
//! an eye would see from afar; averaging the file's numbers darkens fine
//! detail.

use crate::color::{Source, Table, on_screen};
use crate::exif::Facts;
use crate::gain::Gain;
use half::f16;
use half::slice::HalfFloatSliceExt;
use rayon::prelude::*;
use std::borrow::Cow;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Red, green, blue and alpha as light, the colour already multiplied by the
/// alpha.
pub type Light = [f16; 4];

/// Frames of a moving picture that take more memory than this together aren't
/// added to.
pub const FRAMES: usize = 2 << 30;

pub struct Picture {
    /// As stored, before `turn`.
    pub size: [usize; 2],
    pub turn: Turn,
    pub source: Source,
    /// Of each sample as it is held: `Coded` has them in the low end.
    pub bits: u32,
    /// How many the file says it has, if they are held in more.
    pub said_bits: Option<u32>,
    pub float: bool,
    pub format: &'static str,
    pub facts: Facts,
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<Vec<u8>>,
    /// How many pictures the file holds, this being one of them.
    pub pages: usize,
    /// Whether the file ends before the picture does, or some of it is damaged.
    pub short: bool,
    /// In a moving picture, how long this one stays.
    pub stays: Duration,
    /// How often a moving picture is meant to play, 0 being for ever.
    pub plays: u32,
    /// Those that come after it in a moving picture, over and over.
    pub next: Vec<Picture>,
    /// Whether the file has still more of them.
    pub cut: bool,
    /// How bright its brightest part is, white being 1, which it is for any
    /// picture that doesn't go past white.
    pub peak: f32,
    /// How much brighter it is meant to be on a screen that goes past white.
    pub gain: Option<Arc<Gain>>,
    /// How large the real one is, of which this is a smaller one to look at
    /// until that is there.
    pub real: Option<[usize; 2]>,
    full: Full,
    /// Made when first asked for, as one that is only converted needs none.
    smaller: OnceLock<Vec<Level>>,
}

/// What a file says about itself besides its pixels.
#[derive(Default)]
pub struct About {
    pub format: &'static str,
    pub bits: u32,
    pub said_bits: Option<u32>,
    pub float: bool,
    pub turn: Turn,
    pub facts: Facts,
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<Vec<u8>>,
    pub pages: usize,
    pub short: bool,
    pub stays: Duration,
    pub plays: u32,
    pub gain: Option<Arc<Gain>>,
}

pub enum Full {
    Coded(Coded, Table),
    Light(Level),
}

pub struct Level {
    pub size: [usize; 2],
    pub light: Vec<Light>,
}

/// Pixels cut out of a level.
pub enum Part<'a> {
    /// And how many pixels apart their rows are.
    Half(Cow<'a, [Light]>, usize),
    Whole(Vec<[f32; 4]>),
}

/// Pixels as a file holds them.
pub struct Coded {
    pub bytes: Arc<Vec<u8>>,
    /// Where the first pixel is.
    pub start: usize,
    /// Bytes from one row to the next.
    pub stride: usize,
    pub sample: Sample,
    /// 1 or 3.
    pub colors: usize,
    /// Samples per pixel, of which the colours come first and the alpha next.
    pub channels: usize,
    pub alpha: Alpha,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sample {
    U8,
    /// Lowest byte first, as every machine this runs on has them.
    U16,
    /// Highest byte first.
    U16Swapped,
}

impl Sample {
    pub fn bytes(self) -> usize {
        if self == Sample::U8 { 1 } else { 2 }
    }

    /// 16 bits in the order given.
    pub fn u16(big_endian: bool) -> Sample {
        if big_endian {
            Sample::U16Swapped
        } else {
            Sample::U16
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Alpha {
    None,
    Straight,
    Multiplied,
}

/// How a camera was held, as Exif counts it: 1 is upright.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Turn(u8);

impl Default for Turn {
    fn default() -> Turn {
        Turn(1)
    }
}

impl Turn {
    pub fn from_exif(value: u32) -> Turn {
        Turn(if (1..=8).contains(&value) {
            value as u8
        } else {
            1
        })
    }

    #[cfg(any(test, feature = "lab"))]
    pub fn exif(self) -> u8 {
        self.0
    }

    /// Mirrored left to right first, then turned clockwise this many quarters.
    pub fn parts(self) -> (bool, u8) {
        match self.0 {
            2 => (true, 0),
            3 => (false, 2),
            4 => (true, 2),
            5 => (true, 3),
            6 => (false, 1),
            7 => (true, 1),
            8 => (false, 3),
            _ => (false, 0),
        }
    }

    pub fn from_parts(mirrored: bool, quarters: u8) -> Turn {
        Turn(match (mirrored, quarters % 4) {
            (false, 0) => 1,
            (true, 0) => 2,
            (false, 2) => 3,
            (true, 2) => 4,
            (true, 3) => 5,
            (false, 1) => 6,
            (true, 1) => 7,
            _ => 8,
        })
    }

    /// Turned a further quarter clockwise, as many times as given.
    pub fn then(self, quarters: u8) -> Turn {
        let (mirrored, had) = self.parts();
        Turn::from_parts(mirrored, had + quarters)
    }

    pub fn swaps_sides(self) -> bool {
        self.0 >= 5
    }

    /// The size once turned.
    pub fn turned(self, [w, h]: [usize; 2]) -> [usize; 2] {
        if self.swaps_sides() { [h, w] } else { [w, h] }
    }

    /// Where a point of the turned picture is in the stored one, whose size
    /// is given: `[x, y] = m * [x, y] + t`.
    pub fn back(self, [w, h]: [f64; 2]) -> ([[f64; 2]; 2], [f64; 2]) {
        match self.0 {
            2 => ([[-1.0, 0.0], [0.0, 1.0]], [w, 0.0]),
            3 => ([[-1.0, 0.0], [0.0, -1.0]], [w, h]),
            4 => ([[1.0, 0.0], [0.0, -1.0]], [0.0, h]),
            5 => ([[0.0, 1.0], [1.0, 0.0]], [0.0, 0.0]),
            6 => ([[0.0, 1.0], [-1.0, 0.0]], [0.0, h]),
            7 => ([[0.0, -1.0], [-1.0, 0.0]], [w, h]),
            8 => ([[0.0, -1.0], [1.0, 0.0]], [w, 0.0]),
            _ => ([[1.0, 0.0], [0.0, 1.0]], [0.0, 0.0]),
        }
    }
}

/// The top, bottom, left and right of part of a picture.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Picture {
    pub fn new(size: [usize; 2], source: Source, full: Full, about: About) -> Picture {
        let mut picture = Picture {
            size,
            turn: about.turn,
            source,
            bits: about.bits,
            said_bits: about.said_bits,
            float: about.float,
            format: about.format,
            facts: about.facts,
            exif: about.exif,
            xmp: about.xmp,
            pages: about.pages.max(1),
            short: about.short,
            stays: about.stays,
            plays: about.plays,
            next: Vec::new(),
            cut: false,
            peak: 1.0,
            gain: about.gain,
            real: None,
            full,
            smaller: OnceLock::new(),
        };
        picture.peak = picture.brightest();
        picture
    }

    /// Has all that move past here go by the brightest among them. Each by its
    /// own would flicker.
    pub fn share_peak(mut self) -> Picture {
        let peak = self.next.iter().map(|frame| frame.peak);
        self.peak = peak.fold(self.peak, f32::max);
        for frame in &mut self.next {
            frame.peak = self.peak;
        }
        self
    }

    /// How many pictures move past here, one if nothing moves.
    pub fn frames(&self) -> usize {
        1 + self.next.len()
    }

    pub fn frame(&self, i: usize) -> &Picture {
        if i == 0 { self } else { &self.next[i - 1] }
    }

    /// The size as it is meant to be seen.
    pub fn upright(&self) -> [usize; 2] {
        self.turn.turned(self.size)
    }

    pub fn has_alpha(&self) -> bool {
        match &self.full {
            Full::Coded(coded, _) => coded.alpha != Alpha::None,
            Full::Light(level) => level.light.par_iter().any(|p| p[3] < f16::ONE),
        }
    }

    pub fn full(&self) -> &Full {
        &self.full
    }

    /// Memory held, for the cache to stay within bounds. The smaller copies
    /// count once they are there.
    pub fn weight(&self) -> usize {
        let full = match &self.full {
            Full::Coded(coded, _) => coded.bytes.len(),
            Full::Light(level) => size_of_val(&level.light[..]),
        };
        let smaller = self.smaller.get().into_iter().flatten();
        let smaller: usize = smaller.map(|l| size_of_val(&l.light[..])).sum();
        let gain = self.gain.as_ref().map_or(0, |gain| gain.bytes);
        let next: usize = self.next.iter().map(Picture::weight).sum();
        // Of a frame of a few pixels, most is what is known about it.
        size_of::<Picture>() + full + smaller + gain + next
    }

    /// Full size counts as level 0, and each one after is half the one before.
    pub fn levels(&self) -> usize {
        1 + halves(self.size).count()
    }

    pub fn level_size(&self, level: usize) -> [usize; 2] {
        match level.checked_sub(1) {
            None => self.size,
            Some(i) => halves(self.size).nth(i).expect("a level there is"),
        }
    }

    /// Part of a level.
    pub fn part(&self, level: usize, area: Area) -> Part<'_> {
        let held = match (level, &self.full) {
            (0, Full::Light(level)) => level,
            (0, Full::Coded(..)) => {
                let read = |to: &mut [[f32; 4]], y: usize| self.row(area.x, area.y + y, to);
                // Half the precision would show in more than 8 bits: a dark
                // channel of a strong colour is a small difference between
                // large numbers once it is in another space.
                if self.bits > 8 {
                    let mut out = bytemuck::zeroed_vec::<[f32; 4]>(area.w * area.h);
                    out.chunks_exact_mut(area.w)
                        .enumerate()
                        .for_each(|(y, out)| read(out, y));
                    return Part::Whole(out);
                }
                let mut out = bytemuck::zeroed_vec::<Light>(area.w * area.h);
                let mut row = vec![[0f32; 4]; area.w];
                for (y, out) in out.chunks_exact_mut(area.w).enumerate() {
                    read(&mut row, y);
                    to_half(&row, out);
                }
                return Part::Half(Cow::Owned(out), area.w);
            }
            _ => &self.smaller()[level - 1],
        };
        let start = area.y * held.size[0] + area.x;
        let end = start + (area.h - 1) * held.size[0] + area.w;
        Part::Half(Cow::Borrowed(&held.light[start..end]), held.size[0])
    }

    /// Full-size pixels of row `y` from `x` on, as light, as many as fit.
    pub fn row(&self, x: usize, y: usize, out: &mut [[f32; 4]]) {
        match &self.full {
            Full::Coded(coded, table) => coded.row(table, x, y, out),
            Full::Light(level) => {
                let start = y * level.size[0] + x;
                let from: &[f16] = bytemuck::cast_slice(&level.light[start..start + out.len()]);
                from.convert_to_f32_slice(bytemuck::cast_slice_mut(out));
            }
        }
    }

    /// The light of so many of row `y`'s pixels together for each of `sums`, on top
    /// of what they have. Only for pixels in a file's own numbers without alpha.
    #[cfg(any(windows, test))]
    pub fn add_up(&self, y: usize, each: usize, sums: &mut [[f32; 4]]) {
        if let Full::Coded(coded, table) = &self.full {
            coded.add_up(table, y, each, sums);
        }
    }

    /// Row `y` of a level.
    fn level_row(&self, smaller: &[Level], level: usize, y: usize, out: &mut [[f32; 4]]) {
        match level.checked_sub(1) {
            None => self.row(0, y, out),
            Some(i) => {
                let from = &smaller[i].light[y * out.len()..][..out.len()];
                bytemuck::cast_slice::<Light, f16>(from)
                    .convert_to_f32_slice(bytemuck::cast_slice_mut(out));
            }
        }
    }

    /// Goes by the smallest copy, as a few pixels of glare are no reason to
    /// darken the rest.
    fn brightest(&self) -> f32 {
        if matches!(&self.full, Full::Coded(_, table) if !table.goes_past_white()) {
            return 1.0;
        }
        let level = self.smaller().len();
        let [width, height] = self.level_size(level);
        let mut row = vec![[0f32; 4]; width];
        // Colours other primaries have no room for are above 1 as well, in one
        // channel, and only this tells them from what is brighter than white.
        let parts = self.source.to_xyz[1].map(|v| v as f32);
        let (mut bright, mut peak) = (0f32, 1f32);
        for y in 0..height {
            self.level_row(self.smaller(), level, y, &mut row);
            for [r, g, b, _] in &row {
                bright = bright.max(r * parts[0] + g * parts[1] + b * parts[2]);
                peak = peak.max(*r).max(*g).max(*b);
            }
        }
        if bright > 1.01 { peak } else { 1.0 }
    }

    /// Has the smaller copies ready, for a picture about to be shown. They take
    /// room as well, for which the last of very many frames make way.
    pub fn ready(self) -> Picture {
        self.ready_within(FRAMES)
    }

    fn ready_within(mut self, most: usize) -> Picture {
        let mut held = 0;
        let fits = |frame: &&Picture| {
            let copies = halves(frame.size).map(|[w, h]| w * h * size_of::<Light>());
            held += frame.weight() + copies.sum::<usize>();
            held <= most
        };
        let fit = self.next.iter().take_while(fits).count();
        self.cut |= fit < self.next.len();
        self.next.truncate(fit);
        (0..self.frames()).into_par_iter().for_each(|i| {
            self.frame(i).smaller();
        });
        self
    }

    /// Has the smaller copies made, unless they are there. It goes before many
    /// threads ask for parts of one, as each of those would make them all.
    pub fn copied(&self) {
        self.smaller();
    }

    fn smaller(&self) -> &[Level] {
        if let Some(smaller) = self.smaller.get() {
            return smaller;
        }
        // Nobody is kept waiting for this. A thread that has others do some of
        // it takes on other work in the meantime, and that may want the copies
        // too.
        let made = self.shrunk();
        self.smaller.get_or_init(|| made)
    }

    fn shrunk(&self) -> Vec<Level> {
        let mut smaller: Vec<Level> = Vec::new();
        let mut size = self.size;
        for next in halves(self.size) {
            let mut light = bytemuck::zeroed_vec::<Light>(next[0] * next[1]);
            let level = smaller.len();
            light
                .par_chunks_exact_mut(next[0])
                .enumerate()
                .with_min_len(8)
                .for_each_init(
                    || {
                        (
                            vec![[0f32; 4]; size[0]],
                            vec![[0f32; 4]; size[0]],
                            vec![[0f32; 4]; next[0]],
                        )
                    },
                    |(top, bottom, half), (y, out)| {
                        self.level_row(&smaller, level, y * 2, top);
                        // An odd row or column out at the end stands in for its
                        // missing neighbour.
                        if y * 2 + 1 < size[1] {
                            self.level_row(&smaller, level, y * 2 + 1, bottom);
                        } else {
                            bottom.copy_from_slice(top);
                        }
                        let pairs = top.as_chunks::<2>().0.iter().zip(bottom.as_chunks::<2>().0);
                        for (out, (a, b)) in half.iter_mut().zip(pairs) {
                            for c in 0..4 {
                                out[c] = (a[0][c] + a[1][c] + b[0][c] + b[1][c]) * 0.25;
                            }
                        }
                        if size[0] % 2 == 1 {
                            let (a, b) = (top[size[0] - 1], bottom[size[0] - 1]);
                            half[next[0] - 1] = [0, 1, 2, 3].map(|c| (a[c] + b[c]) * 0.5);
                        }
                        to_half(half, out);
                    },
                );
            smaller.push(Level { size: next, light });
            size = next;
        }
        smaller
    }
}

/// The sizes of the smaller copies, down to one that has room for no more than
/// a thumbnail.
fn halves(size: [usize; 2]) -> impl Iterator<Item = [usize; 2]> {
    let half = |size: &[usize; 2]| {
        let large = size[0].max(size[1]) > 512;
        large.then(|| size.map(|side| side.div_ceil(2)))
    };
    std::iter::successors(half(&size), half)
}

pub fn to_half(from: &[[f32; 4]], to: &mut [Light]) {
    bytemuck::cast_slice_mut::<Light, f16>(to).convert_from_f32_slice(bytemuck::cast_slice(from));
}

impl Coded {
    /// Pixels packed tight, one row right after the other.
    pub fn packed(
        bytes: Vec<u8>,
        width: usize,
        sample: Sample,
        colors: usize,
        alpha: Alpha,
    ) -> Coded {
        let channels = colors + usize::from(alpha != Alpha::None);
        let stride = width * channels * sample.bytes();
        Coded {
            bytes: Arc::new(bytes),
            start: 0,
            stride,
            sample,
            colors,
            channels,
            alpha,
        }
    }

    /// Whether there are bytes for all of it.
    pub fn holds(&self, [w, h]: [usize; 2]) -> bool {
        let row = w * self.channels * self.sample.bytes();
        h > 0 && self.stride >= row && self.start + (h - 1) * self.stride + row <= self.bytes.len()
    }

    /// The bytes of row `y` from `x` on.
    pub fn raw(&self, x: usize, y: usize, width: usize) -> &[u8] {
        let pixel = self.channels * self.sample.bytes();
        &self.bytes[self.start + y * self.stride + x * pixel..][..width * pixel]
    }

    fn row(&self, table: &Table, x: usize, y: usize, out: &mut [[f32; 4]]) {
        let raw = self.raw(x, y, out.len());
        match self.sample {
            Sample::U8 => self.pixels::<1, 256>(raw, table, out, |b| b[0].into()),
            Sample::U16 => {
                self.pixels::<2, 65536>(raw, table, out, |b| u16::from_le_bytes(b).into())
            }
            Sample::U16Swapped => {
                self.pixels::<2, 65536>(raw, table, out, |b| u16::from_be_bytes(b).into())
            }
        }
    }

    #[cfg(any(windows, test))]
    fn add_up(&self, table: &Table, y: usize, each: usize, sums: &mut [[f32; 4]]) {
        let raw = self.raw(0, y, sums.len() * each);
        let (low, high) = (u16::from_le_bytes, u16::from_be_bytes);
        // What comes after a grey is not a green.
        let channels = if self.colors == 3 { self.channels } else { 0 };
        match (self.sample, channels) {
            (Sample::U8, 3) => added::<1, 256, 3>(raw, table, each, sums, |b| b[0].into()),
            (Sample::U8, 4) => added::<1, 256, 4>(raw, table, each, sums, |b| b[0].into()),
            (Sample::U16, 3) => added::<2, 65536, 3>(raw, table, each, sums, |b| low(b).into()),
            (Sample::U16Swapped, 3) => {
                added::<2, 65536, 3>(raw, table, each, sums, |b| high(b).into());
            }
            _ => {
                let mut row = vec![[0.0; 4]; sums.len() * each];
                self.row(table, 0, y, &mut row);
                for (sum, some) in sums.iter_mut().zip(row.chunks_exact(each)) {
                    for pixel in some {
                        (0..4).for_each(|c| sum[c] += pixel[c]);
                    }
                }
            }
        }
    }

    /// `B` bytes a sample, with `N` values.
    fn pixels<const B: usize, const N: usize>(
        &self,
        raw: &[u8],
        table: &Table,
        out: &mut [[f32; 4]],
        value: impl Fn([u8; B]) -> usize,
    ) {
        let [r, g, b] = table.values::<N>();
        let at = |pixel: &[[u8; B]], c: usize| value(pixel[c]);
        let (raw, _) = raw.as_chunks::<B>();
        let pixels = raw.chunks_exact(self.channels);
        match (self.colors, self.alpha) {
            (3, Alpha::None) => {
                for (out, p) in out.iter_mut().zip(pixels) {
                    *out = [r[at(p, 0) % N], g[at(p, 1) % N], b[at(p, 2) % N], 1.0];
                }
            }
            (_, Alpha::None) => {
                for (out, p) in out.iter_mut().zip(pixels) {
                    let v = r[at(p, 0) % N];
                    *out = [v, v, v, 1.0];
                }
            }
            (colors, alpha) => {
                let top = table.top as f32;
                let (second, third) = if colors == 3 { (1, 2) } else { (0, 0) };
                for (out, p) in out.iter_mut().zip(pixels) {
                    let a = (at(p, colors) as f32 / top).min(1.0);
                    if a <= 0.0 {
                        *out = [0.0; 4];
                        continue;
                    }
                    let index = |c: usize| {
                        let v = at(p, c);
                        if alpha == Alpha::Multiplied {
                            ((v as f32 / a + 0.5) as usize).min(table.top)
                        } else {
                            v % N
                        }
                    };
                    *out = [
                        r[index(0)] * a,
                        g[index(second)] * a,
                        b[index(third)] * a,
                        a,
                    ];
                }
            }
        }
        if table.hlg {
            for [r, g, b, a] in out.iter_mut().filter(|p| p[3] > 0.0) {
                [*r, *g, *b] = on_screen([*r / *a, *g / *a, *b / *a]).map(|v| v * *a);
            }
        }
    }
}

/// For pixels of `C` samples of `B` bytes, with `N` values.
#[cfg(any(windows, test))]
fn added<const B: usize, const N: usize, const C: usize>(
    raw: &[u8],
    table: &Table,
    each: usize,
    sums: &mut [[f32; 4]],
    value: impl Fn([u8; B]) -> usize,
) {
    let [r, g, b] = table.values::<N>();
    let (pixels, _) = raw.as_chunks::<B>().0.as_chunks::<C>();
    // Mostly it is two, which goes faster by itself.
    if each == 2 {
        for (sum, [one, other]) in sums.iter_mut().zip(pixels.as_chunks().0) {
            sum[0] += r[value(one[0]) % N] + r[value(other[0]) % N];
            sum[1] += g[value(one[1]) % N] + g[value(other[1]) % N];
            sum[2] += b[value(one[2]) % N] + b[value(other[2]) % N];
            sum[3] += 2.0;
        }
        return;
    }
    for (sum, some) in sums.iter_mut().zip(pixels.chunks_exact(each)) {
        for pixel in some {
            sum[0] += r[value(pixel[0]) % N];
            sum[1] += g[value(pixel[1]) % N];
            sum[2] += b[value(pixel[2]) % N];
        }
        sum[3] += each as f32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;

    fn gray(size: [usize; 2], value: impl Fn(usize, usize) -> u8) -> Picture {
        let bytes = (0..size[1]).flat_map(|y| (0..size[0]).map(move |x| (x, y)));
        let bytes: Vec<u8> = bytes.map(|(x, y)| value(x, y)).collect();
        let source = Source::linear(Named::Srgb);
        let table = Table::of_bits(&source, 8);
        let coded = Coded::packed(bytes, size[0], Sample::U8, 1, Alpha::None);
        assert!(coded.holds(size));
        Picture::new(size, source, Full::Coded(coded, table), About::default())
    }

    #[test]
    fn halves_are_averages_of_light_even_at_an_odd_edge() {
        let picture = gray([1025, 3], |x, _| if x % 2 == 0 { 255 } else { 0 });
        assert_eq!(picture.levels(), 3);
        assert_eq!(picture.level_size(1), [513, 2]);
        let Part::Half(part, 513) = picture.part(
            1,
            Area {
                x: 0,
                y: 0,
                w: 513,
                h: 2,
            },
        ) else {
            panic!("a smaller copy is in halves, whole rows apart");
        };
        assert!((part[0][0].to_f32() - 0.5).abs() < 1e-3);
        assert!(
            (part[512][0].to_f32() - 1.0).abs() < 1e-3,
            "the odd column keeps its own light"
        );
        assert!((part[513][0].to_f32() - 0.5).abs() < 1e-3);
    }

    #[test]
    fn many_threads_get_the_smaller_copies_at_once() {
        for _ in 0..20 {
            let picture = gray([2048, 512], |x, _| x as u8);
            let light = |i: usize| {
                let area = Area {
                    x: i % 512,
                    y: i / 512,
                    w: 1,
                    h: 1,
                };
                match picture.part(2, area) {
                    Part::Half(part, _) => part[0][0].to_f32(),
                    Part::Whole(part) => part[0][0],
                }
            };
            let all = (0..64).into_par_iter().map(light);
            let all: Vec<f32> = all.collect();
            assert!((0..64).all(|i| all[i] == light(i)));
        }
    }

    #[test]
    fn frames_make_way_for_the_smaller_copies_of_those_before_them() {
        let film = || {
            let mut first = gray([1024, 4], |x, _| x as u8);
            first.next = (0..9).map(|_| gray([1024, 4], |x, _| x as u8)).collect();
            first
        };
        let own = size_of::<Picture>();
        assert_eq!(film().weight(), 10 * (own + 1024 * 4), "none are made yet");
        // 4096 bytes each, and half as wide and high at 8 a pixel once more.
        let each = own + 1024 * 4 + 512 * 2 * 8;
        let ready = film().ready_within(each * 5 + 1);
        assert_eq!((ready.frames(), ready.cut), (6, true));
        assert_eq!(ready.weight(), each * 6);
        let ready = film().ready();
        assert_eq!((ready.frames(), ready.cut), (10, false));
    }

    #[test]
    fn frames_of_a_single_pixel_take_room_as_well() {
        let mut first = gray([1, 1], |_, _| 0);
        first.next = (0..999).map(|_| gray([1, 1], |_, _| 0)).collect();
        let ready = first.ready_within(100 * size_of::<Picture>());
        assert!(
            ready.cut && ready.frames() <= 100,
            "{} frames",
            ready.frames()
        );
    }

    #[test]
    fn an_alpha_is_fully_there_at_the_top_of_its_own_bits() {
        let pixels = [[600u16, 1023], [300, 512], [0, 0]];
        let bytes: Vec<u8> = pixels
            .concat()
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let source = Source::linear(Named::Srgb);
        let light = |alpha| {
            let table = Table::of_bits(&source, 10);
            let coded = Coded::packed(bytes.clone(), 3, Sample::U16, 1, alpha);
            let about = About {
                bits: 10,
                ..About::default()
            };
            let picture = Picture::new([3, 1], source.clone(), Full::Coded(coded, table), about);
            let mut row = [[0f32; 4]; 3];
            picture.row(0, 0, &mut row);
            row.map(|p| [p[0], p[3]].map(|v| (v * 1023.0).round() as u32))
        };
        assert_eq!(light(Alpha::Straight), [[600, 1023], [150, 512], [0, 0]]);
        assert_eq!(light(Alpha::Multiplied), [[600, 1023], [300, 512], [0, 0]]);
    }

    #[test]
    fn turning_back_lands_inside_the_stored_picture() {
        let (w, h) = (30.0, 20.0);
        for value in 1..=8 {
            let turn = Turn::from_exif(value);
            let [tw, th] = turn.turned([30, 20]);
            let (m, t) = turn.back([w, h]);
            for (x, y) in [(0.5, 0.5), (tw as f64 - 0.5, th as f64 - 0.5)] {
                let bx = m[0][0] * x + m[0][1] * y + t[0];
                let by = m[1][0] * x + m[1][1] * y + t[1];
                assert!(
                    bx > 0.0 && bx < w && by > 0.0 && by < h,
                    "{value}: {bx} {by}"
                );
            }
            let (mirrored, quarters) = turn.parts();
            assert_eq!(Turn::from_parts(mirrored, quarters), turn);
        }
    }

    #[test]
    fn four_quarters_come_back_around() {
        for value in 1..=8 {
            let turn = Turn::from_exif(value);
            assert_eq!(turn.then(1).then(1).then(1).then(1), turn);
            assert_eq!(turn.then(1).swaps_sides(), !turn.swaps_sides());
        }
    }
}
