//! Ours and the camera's own picture seen from afar, a few hundred pixels
//! wide, to hold one against the other.

use super::lens::Bend;
use super::like::solve;
use rayon::prelude::*;

/// The most pixels along a side.
const SIDE: usize = 256;

/// Light in ProPhoto's primaries, as stored.
pub struct Afar {
    pub size: [usize; 2],
    pub spots: Vec<Spot>,
}

#[derive(Clone, Copy, Default)]
pub struct Spot {
    pub light: [f32; 3],
    /// Whether some of it was too bright to say how bright, or a colour was
    /// too strong for the picture's space.
    pub burnt: bool,
    pub strong: bool,
}

/// The same spot in both pictures.
pub struct Pair {
    pub ours: [f32; 3],
    pub theirs: [f32; 3],
    /// How much it has to say, 0 to 1.
    pub weight: f32,
    pub strong: bool,
    /// How far from the middle it is, squared, a corner being 1.
    pub out: f32,
}

impl Afar {
    /// The size to see a picture in: of its shape, and even.
    pub fn size([w, h]: [usize; 2]) -> [usize; 2] {
        let most = w.max(h);
        [w, h].map(|side| (side * SIDE.min(most) / most / 2 * 2).max(2))
    }

    /// `spot` makes one of all the pixels in part of a picture.
    pub fn new(
        size: [usize; 2],
        full: [usize; 2],
        spot: impl Fn([usize; 4]) -> Spot + Sync,
    ) -> Afar {
        let part = |i: usize, axis: usize| {
            let start = i * full[axis] / size[axis];
            let end = ((i + 1) * full[axis]).div_ceil(size[axis]);
            [start, end - start]
        };
        let spots = (0..size[0] * size[1]).into_par_iter().with_min_len(size[0]);
        let spots = spots.map(|i| {
            let ([x, w], [y, h]) = (part(i % size[0], 0), part(i / size[0], 1));
            spot([x, y, w, h])
        });
        Afar {
            size,
            spots: spots.collect(),
        }
    }

    pub fn half(&self) -> Afar {
        let [w, h] = self.size.map(|v| v / 2);
        let spot = |i: usize| {
            let at = i / w * 2 * self.size[0] + i % w * 2;
            let four = [0, 1, self.size[0], self.size[0] + 1].map(|next| self.spots[at + next]);
            Spot {
                light: [0, 1, 2].map(|c| four.iter().map(|s| s.light[c]).sum::<f32>() * 0.25),
                burnt: four.iter().any(|s| s.burnt),
                strong: four.iter().any(|s| s.strong),
            }
        };
        Afar {
            size: [w, h],
            spots: (0..w * h).map(spot).collect(),
        }
    }

    /// Every spot that says something in both pictures, which are of one
    /// size.
    pub fn pairs(&self, theirs: &Afar) -> Vec<Pair> {
        let [w, h] = self.size;
        let half = [w as f32 / 2.0, h as f32 / 2.0];
        let corner = half[0] * half[0] + half[1] * half[1];
        let level = |i: usize| (theirs.spots[i].light[1].max(0.0) + 1e-3).log2();
        let pair = |i: usize| {
            let (x, y) = (i % w, i / w);
            let (a, b) = (self.spots[i], theirs.spots[i]);
            if a.burnt || b.burnt || x == 0 || y == 0 || x + 1 == w || y + 1 == h {
                return None;
            }
            // Beside an edge the two pictures may not be of the same thing.
            let own = level(i);
            let edge = [i - 1, i + 1, i - w, i + w]
                .into_iter()
                .fold(0.0f32, |edge, i| edge.max((level(i) - own).abs()));
            let [x, y] = [x as f32 + 0.5 - half[0], y as f32 + 0.5 - half[1]];
            Some(Pair {
                ours: a.light,
                theirs: b.light,
                weight: 1.0 / (1.0 + (edge / 0.3).powi(2)),
                strong: b.strong,
                out: (x * x + y * y) / corner,
            })
        };
        (0..w * h).filter_map(pair).collect()
    }

    /// Whether the same is in the same place in both: 1 if it is, and about 0
    /// if nothing is.
    pub fn agrees(&self, theirs: &Afar) -> f64 {
        let [ours, theirs] = [self, theirs].map(|afar| afar.plane().even());
        ours.agrees(&theirs, Bend::default())
    }

    /// How the camera bent its picture for lines to be straight in it, where
    /// it did and that is beyond doubt.
    pub fn bend(&self, theirs: &Afar) -> Option<Bend> {
        let mut levels = vec![[self.plane(), theirs.plane()]];
        while let Some([ours, theirs]) = levels.last()
            && ours.size[0].max(ours.size[1]) > 90
        {
            levels.push([ours.half(), theirs.half()]);
        }
        let mut bend = Bend::default();
        let mut agreed = [0.0; 2];
        // What is far apart is near in the smallest.
        for level in levels.iter().rev() {
            let [ours, theirs] = level.each_ref().map(Plane::even);
            for _ in 0..10 {
                let (next, moved) = ours.closer(&theirs, bend);
                bend = next;
                if moved < 0.02 {
                    break;
                }
            }
            agreed = [Bend::default(), bend].map(|bend| ours.agrees(&theirs, bend));
        }
        let [was, is] = agreed;
        // Half a percent off can't be seen, and isn't worth the sharpness
        // that moving pixels costs.
        let sure = is > 0.8 && 1.0 - is < 0.6 * (1.0 - was);
        (sure && bend.most(self.size) > 0.005).then_some(bend)
    }

    fn plane(&self) -> Plane {
        let level = |s: &Spot| s.light[1].max(0.0).cbrt();
        Plane {
            size: self.size,
            values: self.spots.iter().map(level).collect(),
        }
    }
}

/// How bright a picture is, as an eye sees it.
struct Plane {
    size: [usize; 2],
    values: Vec<f32>,
}

impl Plane {
    fn half(&self) -> Plane {
        let [w, h] = self.size.map(|v| v / 2);
        let mean = |i: usize| {
            let at = i / w * 2 * self.size[0] + i % w * 2;
            let four = [0, 1, self.size[0], self.size[0] + 1].map(|next| self.values[at + next]);
            0.25 * four.iter().sum::<f32>()
        };
        Plane {
            size: [w, h],
            values: (0..w * h).map(mean).collect(),
        }
    }

    /// The pattern alone, with as much light and contrast everywhere: that
    /// doesn't change with a tone curve, however different it is from one
    /// part of the picture to another.
    fn even(&self) -> Plane {
        let mean = self.around(|v| v);
        let mut plane = Plane {
            size: self.size,
            values: self.values.iter().zip(&mean).map(|(v, m)| v - m).collect(),
        };
        let spread = plane.around(|v| v * v);
        for (v, spread) in plane.values.iter_mut().zip(spread) {
            *v /= (spread + 0.02 * 0.02).sqrt();
        }
        plane
    }

    /// The mean of what `of` makes of the values around each.
    fn around(&self, of: impl Fn(f32) -> f32) -> Vec<f32> {
        const FAR: usize = 6;
        let [w, h] = self.size;
        // Of all that is above and to the left.
        let mut sums = vec![0f64; (w + 1) * (h + 1)];
        for y in 0..h {
            let mut row = 0.0;
            for x in 0..w {
                row += f64::from(of(self.values[y * w + x]));
                sums[(y + 1) * (w + 1) + x + 1] = sums[y * (w + 1) + x + 1] + row;
            }
        }
        let mean = |i: usize| {
            let (x, y) = (i % w, i / w);
            let (left, right) = (x.saturating_sub(FAR), (x + FAR + 1).min(w));
            let (top, bottom) = (y.saturating_sub(FAR), (y + FAR + 1).min(h));
            let at = |x: usize, y: usize| sums[y * (w + 1) + x];
            let sum = at(right, bottom) - at(left, bottom) - at(right, top) + at(left, top);
            (sum / ((right - left) * (bottom - top)) as f64) as f32
        };
        (0..w * h).map(mean).collect()
    }

    /// Half the diagonal, and the middle.
    fn frame(&self) -> (f64, [f64; 2]) {
        let half = self.size.map(|v| v as f64 / 2.0);
        (half[0].hypot(half[1]), half)
    }

    /// The value at a place, and how it changes to the right and down from
    /// there.
    fn at(&self, [x, y]: [f64; 2]) -> Option<[f64; 3]> {
        let [w, h] = self.size.map(|v| v as f64);
        let (x, y) = (x - 0.5, y - 0.5);
        if !(1.0..w - 3.0).contains(&x) || !(1.0..h - 3.0).contains(&y) {
            return None;
        }
        let (i, j) = (x as usize, y as usize);
        let (s, t) = (x - i as f64, y - j as f64);
        let row = |j: usize| {
            let from = &self.values[j * self.size[0] + i - 1..][..4];
            let [a, b, c, d] = [0, 1, 2, 3].map(|k| f64::from(from[k]));
            let slope = [(c - a) * 0.5, (d - b) * 0.5];
            (b + (c - b) * s, slope[0] + (slope[1] - slope[0]) * s)
        };
        let [a, b, c, d] = [j - 1, j, j + 1, j + 2].map(row);
        let slope = [(c.0 - a.0) * 0.5, (d.0 - b.0) * 0.5];
        Some([
            b.0 + (c.0 - b.0) * t,
            b.1 + (c.1 - b.1) * t,
            slope[0] + (slope[1] - slope[0]) * t,
        ])
    }

    /// A bend that makes this one more like theirs, and by how many pixels
    /// at most that moves any.
    fn closer(&self, theirs: &Plane, bend: Bend) -> (Bend, f64) {
        const N: usize = 5;
        type Sums = [[f64; N + 1]; N];
        let (radius, middle) = theirs.frame();
        let add = |mut sums: Sums, y: usize| {
            for x in 0..theirs.size[0] {
                let at = [x as f64 + 0.5, y as f64 + 0.5];
                let p = [0, 1].map(|i| (at[i] - middle[i]) / radius);
                let from = bend.from(p);
                let place = [0, 1].map(|i| from[i] * radius + middle[i]);
                let Some([value, right, down]) = self.at(place) else {
                    continue;
                };
                let off = f64::from(theirs.values[y * theirs.size[0] + x]) - value;
                // What is not the same thing in both has little to say.
                let w = 1.0 / (1.0 + (off / 0.6).powi(2));
                let out = p[0] * p[0] + p[1] * p[1];
                let along = right * p[0] + down * p[1];
                let of = [right, down, along, along * out, along * out * out];
                for (row, a) in sums.iter_mut().zip(of) {
                    for (sum, b) in row.iter_mut().zip(of) {
                        *sum += w * a * b;
                    }
                    row[N] += w * a * off;
                }
            }
            sums
        };
        let mut sums = (0..theirs.size[1])
            .into_par_iter()
            .with_min_len(16)
            .fold(Sums::default, add)
            .reduce(Sums::default, |mut a, b| {
                let both = a.as_flattened_mut().iter_mut().zip(b.as_flattened());
                both.for_each(|(a, b)| *a += b);
                a
            });
        // Little of a pattern to go by must not send it anywhere.
        let hold = 1e-4 * (0..N).map(|i| sums[i][i]).sum::<f64>() + 1e-9;
        for (i, row) in sums.iter_mut().enumerate() {
            row[i] += hold;
        }
        let Some(step) = solve(sums) else {
            return (bend, 0.0);
        };
        // The step is in pixels, and a bend in parts of half the diagonal.
        let next = Bend(std::array::from_fn(|i| bend.0[i] + step[i] / radius));
        (next, step.iter().map(|v| v.abs()).sum())
    }

    /// How well this one once bent goes with theirs, as a correlation.
    fn agrees(&self, theirs: &Plane, bend: Bend) -> f64 {
        let (radius, middle) = theirs.frame();
        let [mut aa, mut bb, mut ab] = [0.0; 3];
        for (i, b) in theirs.values.iter().enumerate() {
            let at = [i % theirs.size[0], i / theirs.size[0]].map(|v| v as f64 + 0.5);
            let from = bend.from([0, 1].map(|i| (at[i] - middle[i]) / radius));
            if let Some([a, ..]) = self.at([0, 1].map(|i| from[i] * radius + middle[i])) {
                let b = f64::from(*b);
                aa += a * a;
                bb += b * b;
                ab += a * b;
            }
        }
        ab / (aa * bb).sqrt().max(1e-9)
    }
}
