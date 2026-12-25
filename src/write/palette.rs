//! At most 256 colours in the place of many: which ones, and how to mix them
//! so that from a step back every spot has the colour it had.

use rayon::prelude::*;
use std::ops::Range;

/// A pixel's red, green and blue in one number, or one of the two below.
pub type Color = u32;
/// Nothing is there.
pub const CLEAR: Color = 1 << 24;
/// What was there before is still right.
pub const KEEP: Color = 2 << 24;

pub fn color([r, g, b]: [u8; 3]) -> Color {
    u32::from_be_bytes([0, r, g, b])
}

/// What an equal step of red, green and blue is to the eye, squared.
const EYE: [f32; 3] = [0.35, 1.0, 0.3];

type Point = [f32; 3];

fn point(color: Color) -> Point {
    let [_, r, g, b] = color.to_be_bytes();
    [r, g, b].map(f32::from)
}

fn apart(a: Point, b: Point) -> f32 {
    (0..3).map(|c| (a[c] - b[c]) * (a[c] - b[c]) * EYE[c]).sum()
}

/// Whether two colours are no further apart than that.
pub fn close(a: Color, b: Color, near: f32) -> bool {
    apart(point(a), point(b)) <= near * near
}

/// The colours of some pixels, unless there are more than `most`.
pub fn few(pixels: &[Color], most: usize) -> Option<Vec<Color>> {
    // Found again by their lowest bits, or one of the places after.
    let mut table = [CLEAR; 1024];
    let mut found = Vec::new();
    let mut last = CLEAR;
    for &pixel in pixels {
        if pixel == last || pixel >= CLEAR {
            continue;
        }
        last = pixel;
        let mut at = (pixel.wrapping_mul(0x9e37_79b1) >> 22) as usize;
        while table[at] != pixel {
            if table[at] == CLEAR {
                if found.len() == most {
                    return None;
                }
                table[at] = pixel;
                found.push(pixel);
            } else {
                at = (at + 1) % table.len();
            }
        }
    }
    Some(found)
}

/// How often colours come up, those together that share the highest 6 bits
/// of each channel.
pub struct Counts(Vec<[u32; 4]>);

impl Counts {
    pub fn of(pixels: &[Color]) -> Counts {
        let one = |pixels: &[Color]| {
            let mut cells = vec![[0; 4]; 1 << 18];
            for pixel in pixels.iter().filter(|&&pixel| pixel < CLEAR) {
                let [_, r, g, b] = pixel.to_be_bytes().map(u32::from);
                let cell = &mut cells[((r >> 2) << 12 | (g >> 2) << 6 | b >> 2) as usize];
                cell[0] += 1;
                for (sum, v) in cell[1..].iter_mut().zip([r, g, b]) {
                    *sum += v & 3;
                }
            }
            Counts(cells)
        };
        pixels
            .par_chunks(4 << 20)
            .map(one)
            .reduce_with(Counts::and)
            .unwrap_or(Counts(Vec::new()))
    }

    pub fn and(mut self, other: Counts) -> Counts {
        for (a, b) in self.0.iter_mut().zip(other.0) {
            for (a, b) in a.iter_mut().zip(b) {
                *a = a.saturating_add(b);
            }
        }
        self
    }

    /// Colours with what each weighs.
    fn points(&self) -> Vec<(Point, f32)> {
        let cells = self.0.iter().enumerate().filter(|(_, cell)| cell[0] > 0);
        cells
            .map(|(i, cell)| {
                let count = cell[0] as f32;
                let place = |shift: usize, c: usize| {
                    ((i >> shift & 63) << 2) as f32 + cell[c] as f32 / count
                };
                // A large sky needs more than its share of colours less than
                // a small flower needs one at all.
                ([place(12, 1), place(6, 2), place(0, 3)], count.powf(0.7))
            })
            .collect()
    }

    /// The colours that come nearest to all of them.
    pub fn chosen(&self, most: usize) -> Vec<Color> {
        let mut points = self.points();
        let mut centres = split(&mut points, most);
        for _ in 0..4 {
            centres = settled(&points, &centres);
        }
        let mut colors: Vec<Color> = centres
            .iter()
            .map(|c| color(c.map(|v| v.round() as u8)))
            .collect();
        colors.sort_unstable();
        colors.dedup();
        colors
    }
}

/// Some of the points, and what they are like.
struct Group {
    range: Range<usize>,
    middle: Point,
    /// The channel they differ most in.
    axis: usize,
    /// How far they are from the middle, all together.
    spread: f32,
}

impl Group {
    fn new(points: &[(Point, f32)], range: Range<usize>) -> Group {
        let some = &points[range.clone()];
        let weight: f64 = some.iter().map(|(_, w)| f64::from(*w)).sum();
        let mean = |of: &dyn Fn(&Point) -> f32| {
            let sum: f64 = some.iter().map(|(p, w)| f64::from(of(p) * w)).sum();
            (sum / weight.max(1e-9)) as f32
        };
        let middle = [0, 1, 2].map(|c| mean(&|p| p[c]));
        let far = [0, 1, 2].map(|c| mean(&|p| (p[c] - middle[c]).powi(2)) * EYE[c]);
        let axis = (0..3)
            .max_by(|&a, &b| far[a].total_cmp(&far[b]))
            .unwrap_or(0);
        Group {
            range,
            middle,
            axis,
            spread: far.iter().sum::<f32>() * weight as f32,
        }
    }
}

/// Cuts the points in two again and again where they differ most, and gives
/// the middle of each part.
fn split(points: &mut [(Point, f32)], most: usize) -> Vec<Point> {
    let mut groups = vec![Group::new(points, 0..points.len())];
    while groups.len() < most {
        let widest = (0..groups.len())
            .max_by(|&a, &b| groups[a].spread.total_cmp(&groups[b].spread))
            .unwrap_or(0);
        let Group {
            range,
            middle,
            axis,
            spread,
        } = &groups[widest];
        if *spread <= 0.0 {
            break;
        }
        let some = &mut points[range.clone()];
        let mut low = 0;
        for i in 0..some.len() {
            if some[i].0[*axis] < middle[*axis] {
                some.swap(i, low);
                low += 1;
            }
        }
        if low == 0 {
            groups[widest].spread = 0.0;
            continue;
        }
        let (start, end) = (range.start, range.end);
        groups[widest] = Group::new(points, start..start + low);
        groups.push(Group::new(points, start + low..end));
    }
    groups.iter().map(|group| group.middle).collect()
}

/// The middles of the points each of the centres is the nearest to.
fn settled(points: &[(Point, f32)], centres: &[Point]) -> Vec<Point> {
    let sums = points
        .par_chunks(2048)
        .map(|points| {
            let mut sums = vec![[0f64; 4]; centres.len()];
            for (point, weight) in points {
                let sum = &mut sums[nearest(centres, *point)];
                for c in 0..3 {
                    sum[c] += f64::from(point[c] * weight);
                }
                sum[3] += f64::from(*weight);
            }
            sums
        })
        .reduce_with(|mut a, b| {
            for (a, b) in a.iter_mut().zip(b) {
                (0..4).for_each(|i| a[i] += b[i]);
            }
            a
        });
    let sums = sums.unwrap_or_default();
    let moved = sums.iter().zip(centres).map(|(sum, centre)| {
        if sum[3] > 0.0 {
            [0, 1, 2].map(|c| (sum[c] / sum[3]) as f32)
        } else {
            *centre
        }
    });
    moved.collect()
}

fn nearest(centres: &[Point], point: Point) -> usize {
    let mut best = (f32::MAX, 0);
    for (i, centre) in centres.iter().enumerate() {
        let far = apart(*centre, point);
        if far < best.0 {
            best = (far, i);
        }
    }
    best.1
}

/// Finds the nearest colour, among only the few that can be it for any point
/// of a small cube, each cube's found the first time one asks.
struct Finder<'a> {
    points: &'a [Point],
    /// Where each cube's are, and how many.
    cubes: Vec<(u32, u32)>,
    lists: Vec<u8>,
}

impl Finder<'_> {
    fn new(points: &[Point]) -> Finder<'_> {
        Finder {
            points,
            cubes: vec![(0, 0); 1 << 15],
            lists: Vec::new(),
        }
    }

    fn nearest(&mut self, point: Point) -> usize {
        let point = point.map(|v| v.clamp(0.0, 255.0));
        let [r, g, b] = point.map(|v| v as usize >> 3);
        let cube = r << 10 | g << 5 | b;
        if self.cubes[cube].1 == 0 {
            let middle = [r, g, b].map(|v| (v * 8 + 4) as f32);
            // To a corner, and what is nearest to it can be that much
            // farther from the middle, and the middle from its own.
            let corner = apart([0.0; 3], [4.0; 3]).sqrt();
            let far = |p: &Point| apart(*p, middle).sqrt();
            let least = self.points.iter().map(far).fold(f32::MAX, f32::min);
            let start = self.lists.len();
            let near = self.points.iter().enumerate();
            let near = near.filter(|(_, p)| far(p) <= least + corner * 2.0);
            self.lists.extend(near.map(|(i, _)| i as u8));
            self.cubes[cube] = (start as u32, (self.lists.len() - start) as u32);
        }
        let (start, count) = self.cubes[cube];
        let list = &self.lists[start as usize..][..count as usize];
        let mut best = (f32::MAX, 0);
        for &i in list {
            let far = apart(self.points[usize::from(i)], point);
            if far < best.0 {
                best = (far, usize::from(i));
            }
        }
        best.1
    }
}

/// Pixels to say with a palette.
pub struct Mix<'a> {
    pub width: usize,
    pub pixels: &'a [Color],
    /// What each spot shows until then, `CLEAR` for nothing.
    pub shown: &'a [Color],
    pub palette: &'a [Color],
    /// How much worse than the best a colour can be to stay where it is,
    /// which keeps still what only flickers.
    pub slack: f32,
}

impl Mix<'_> {
    /// Each pixel's place in the palette, or `None` for what stays as it is.
    /// What a colour is off by goes on to the pixels around it that come
    /// later (Floyd and Steinberg), and rows go left and right in turn.
    pub fn run(&self) -> Vec<Option<u8>> {
        /// Rows for one core, and those before them that lead up to the
        /// error they begin with, so that no seam shows.
        const BAND: usize = 256;
        const LEAD: usize = 16;
        let points: Vec<Point> = self.palette.iter().map(|&c| point(c)).collect();
        let mut out = vec![None; self.pixels.len()];
        let bands = out.par_chunks_mut(self.width * BAND).enumerate();
        bands.for_each(|(i, out)| {
            let mut finder = Finder::new(&points);
            let start = i * BAND;
            let lead = start.min(LEAD);
            let mut scratch = vec![None; self.width];
            let mut now = vec![[0f32; 3]; self.width + 2];
            let mut below = now.clone();
            for y in start - lead..start + out.len() / self.width {
                let row = match y.checked_sub(start) {
                    Some(y) => &mut out[y * self.width..][..self.width],
                    None => &mut scratch[..],
                };
                self.row(y, &mut finder, &mut now, &mut below, row);
                std::mem::swap(&mut now, &mut below);
                below.fill([0.0; 3]);
            }
        });
        out
    }

    /// `now` and `below` are the errors for this row and the next, with one
    /// more place at either end.
    fn row(
        &self,
        y: usize,
        finder: &mut Finder,
        now: &mut [Point],
        below: &mut [Point],
        out: &mut [Option<u8>],
    ) {
        let start = y * self.width;
        for i in 0..self.width {
            let back = y % 2 == 1;
            let x = if back { self.width - 1 - i } else { i };
            let pixel = self.pixels[start + x];
            if pixel >= CLEAR {
                continue;
            }
            let (own, error) = (point(pixel), now[x + 1]);
            // A little past the ends, or errors would get lost there.
            let wanted = [0, 1, 2].map(|c| (own[c] + error[c]).clamp(-25.0, 280.0));
            let best = finder.nearest(wanted);
            let mut got = finder.points[best];
            let before = self.shown[start + x];
            let stays = self.slack > 0.0 && before < CLEAR && {
                let least = apart(got, wanted).sqrt();
                apart(point(before), wanted).sqrt() <= least + self.slack
            };
            if stays {
                got = point(before);
            } else {
                out[x] = Some(best as u8);
            }
            // A step too small to see isn't worth a speck.
            let left = [0, 1, 2].map(|c| wanted[c] - got[c]);
            if left.iter().all(|v| v.abs() < 1.0) {
                continue;
            }
            let (ahead, behind) = if back { (x, x + 2) } else { (x + 2, x) };
            for c in 0..3 {
                // All of it would build up into specks. Without a tenth, a
                // mix is off by a twentieth of the step between its colours
                // at most.
                let part = left[c] * 0.9 / 16.0;
                now[ahead][c] += part * 7.0;
                below[behind][c] += part * 3.0;
                below[x + 1][c] += part * 5.0;
                below[ahead][c] += part;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn few_colours_are_all_found_and_many_are_too_many() {
        let pixels: Vec<Color> = (0..5000).map(|i| i % 256 * 65_793).collect();
        let mut found = few(&pixels, 256).unwrap();
        found.sort_unstable();
        assert_eq!(found, (0..256).map(|i| i * 65_793).collect::<Vec<_>>());
        assert_eq!(few(&pixels, 255), None);
        assert_eq!(few(&[CLEAR, KEEP, 5, CLEAR, 5], 1), Some(vec![5]));
    }

    #[test]
    fn the_finder_finds_the_nearest() {
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            [seed >> 24, seed >> 16 & 255, seed >> 8 & 255].map(|v| v as f32)
        };
        let points: Vec<Point> = (0..200).map(|_| next()).collect();
        let mut finder = Finder::new(&points);
        for _ in 0..20_000 {
            let point = next();
            let found = finder.nearest(point);
            assert_eq!(found, nearest(&points, point));
        }
    }

    #[test]
    fn from_a_step_back_a_mix_has_the_colour() {
        const STEP: u8 = 85;
        let step = |i: u8| i % 4 * STEP;
        let palette: Vec<Color> = (0..64)
            .map(|i| color([step(i / 16), step(i / 4), step(i)]))
            .collect();
        let [w, h] = [400, 300];
        let wanted = [120, 90, 90];
        let mix = Mix {
            width: w,
            pixels: &vec![color(wanted); w * h],
            shown: &vec![CLEAR; w * h],
            palette: &palette,
            slack: 0.0,
        };
        let out = mix.run();
        for top in [0, 236, 270] {
            for (c, &wanted) in wanted.iter().enumerate() {
                let rows = out[top * w..(top + 30) * w].iter();
                let sum: f32 = rows
                    .map(|i| point(palette[usize::from(i.unwrap())])[c])
                    .sum();
                let mean = sum / (30 * w) as f32;
                let off = (mean - f32::from(wanted)).abs();
                assert!(off <= f32::from(STEP) / 20.0, "{top} {c} {mean}");
            }
        }
    }

    #[test]
    fn chosen_colours_are_near_what_there_is() {
        let pixels: Vec<Color> = (0..100_000u32)
            .map(|i| {
                let v = (i % 500 / 2) as u8;
                color(if i % 10 == 0 {
                    [250, 10, 20]
                } else {
                    [v / 2, v, 255 - v]
                })
            })
            .collect();
        let palette = Counts::of(&pixels).chosen(100);
        assert!((50..=100).contains(&palette.len()), "{}", palette.len());
        let points: Vec<Point> = palette.iter().map(|&c| point(c)).collect();
        for &pixel in &pixels {
            let near = points[nearest(&points, point(pixel))];
            assert!(apart(near, point(pixel)) < 9.0);
        }
    }
}
