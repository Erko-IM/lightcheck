//! The look of the camera's own picture, found by holding ours against it
//! from afar: a tone curve, how strong the colours are, and how much light
//! the lens took from the corners.

use super::afar::Pair;
use super::tone::Tone;
use crate::color::{Named, Source, apply, lab_of_xyz};

pub type Rows = [[f32; 3]; 3];

pub const SAME: Rows = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// What makes ours look like theirs.
pub struct Likeness {
    pub tone: Tone,
    /// What our colours are multiplied by before the curve.
    pub colors: Rows,
    pub shade: Shade,
}

impl Likeness {
    /// `end` is the brightest there is in ours. Each of the three is found
    /// by what the others leave, over and over.
    pub fn new(pairs: &[Pair], standard: &Tone, end: f32) -> Option<Likeness> {
        if !alike(pairs) {
            return None;
        }
        let (mut colors, mut shade) = (SAME, Shade::default());
        let gray = is_gray(pairs) || is_toned(pairs);
        let (shares, hold) = if gray {
            (vec![1.0; pairs.len()], 2e-4)
        } else {
            (shares(pairs), 5e-3)
        };
        let first = points(pairs, &colors, shade);
        let guess = Curve::guess(&first, standard);
        let mut curve = guess.closer(&first, &guess);
        for _ in 0..4 {
            shade = shade.closer(pairs, &colors, &curve);
            colors = stronger(pairs, &shares, hold, &colors, shade, &curve, gray);
            curve = curve.closer(&points(pairs, &colors, shade), &guess);
        }
        // Most of a photo in one faint colour can have the matrix make others
        // of the few strong ones. No more of it stays than does all good.
        if !gray {
            let with = |part: f32| {
                let colors = partly(&colors, part);
                let curve = curve.closer(&points(pairs, &colors, shade), &guess);
                let off = off(pairs, &colors, shade, &curve.tone(end));
                (off, colors, curve)
            };
            let all = [1.0, 0.75, 0.5, 0.25, 0.0].map(with);
            let nearest = all.into_iter().min_by(|a, b| a.0.total_cmp(&b.0));
            (_, colors, curve) = nearest.expect("one of them");
        }
        Some(Likeness {
            tone: curve.tone(end),
            colors,
            shade,
        })
    }
}

/// A matrix that does part of what this one does.
fn partly(colors: &Rows, part: f32) -> Rows {
    let one = |i: usize, j: usize| SAME[i][j] + (colors[i][j] - SAME[i][j]) * part;
    [0, 1, 2].map(|i| [0, 1, 2].map(|j| one(i, j)))
}

/// How far ours is from theirs, as an eye sees it: over the whole photo, and
/// half as much over each hue in it, however little there is of one.
fn off(pairs: &[Pair], colors: &Rows, shade: Shade, tone: &Tone) -> f64 {
    const HUES: usize = 24;
    let to_xyz = Source::linear(Named::ProPhoto).to_xyz;
    let lab = |c: [f32; 3]| lab_of_xyz(apply(&to_xyz, c.map(|v| f64::from(v.clamp(0.0, 1.0)))));
    // What it adds up to, and of how much, with the photo itself at the end.
    let mut sums = [[0.0; 2]; HUES + 1];
    for p in pairs {
        let gain = shade.gain(p.out);
        let ours = tone.color(through(colors, p.ours.map(|v| v * gain)));
        let (ours, theirs) = (lab(ours), lab(p.theirs));
        let far: f64 = (0..3).map(|i| (ours[i] - theirs[i]).powi(2)).sum();
        let weight = f64::from(p.weight);
        let mut add = |i: usize| {
            sums[i][0] += weight * far.sqrt();
            sums[i][1] += weight;
        };
        add(HUES);
        let [_, a, b] = theirs;
        if a.hypot(b) > 20.0 {
            let turn = (b.atan2(a) / std::f64::consts::TAU).rem_euclid(1.0);
            add((turn * HUES as f64) as usize % HUES);
        }
    }
    let [hues @ .., [far, all]] = &sums;
    // One or two spots of a hue may be of something else.
    let hues = hues.iter().filter(|[_, much]| *much > 2.0);
    let each: Vec<f64> = hues.map(|[far, much]| far / much).collect();
    far / all.max(1e-9) + 0.5 * each.iter().sum::<f64>() / each.len().max(1) as f64
}

/// Whether bright is bright and dark is dark in both. If not they don't show
/// the same, or not the same way up.
fn alike(pairs: &[Pair]) -> bool {
    let level = |c: [f32; 3]| f64::from(c[1].max(1e-4).log2());
    let mut sums = [0.0; 6];
    for p in pairs {
        let (a, b, w) = (level(p.ours), level(p.theirs), f64::from(p.weight));
        let of = [w, w * a, w * b, w * a * a, w * b * b, w * a * b];
        sums.iter_mut().zip(of).for_each(|(sum, v)| *sum += v);
    }
    let [n, a, b, aa, bb, ab] = sums;
    let spread = ((n * aa - a * a) * (n * bb - b * b)).max(0.0).sqrt();
    n > 100.0 && n * ab - a * b > 0.7 * spread
}

/// What each of our colours is to be multiplied by for the greys of theirs
/// to be grey in ours, if the two show the same. `own` makes ours of theirs.
/// A curve doesn't change what is grey, so there need not be one yet.
pub fn balance(pairs: &[Pair], own: &Rows) -> Option<[f32; 3]> {
    if !alike(pairs) || is_gray(pairs) {
        return None;
    }
    let mut out = [0.0; 3];
    for color in [0, 2] {
        let off = |p: &Pair| {
            let theirs = through(own, p.theirs);
            let all = [p.ours[1], p.ours[color], theirs[color], theirs[1]];
            let far = f64::from(all[0] / all[1] * all[2] / all[3]).ln();
            all.iter()
                .all(|v| *v > 1e-3)
                .then(|| (far, p.says_of_light()))
        };
        let offs: Vec<_> = pairs.iter().filter_map(off).collect();
        for near in [2.0, 1.0, 0.5, 0.2, 0.2, 0.2] {
            let (mut sum, mut total) = (0.0, 0.0);
            for (off, weight) in &offs {
                let w = weight / (1.0 + ((off - out[color]) / near).powi(2));
                sum += w * off;
                total += w;
            }
            out[color] = sum / f64::max(total, 1e-9);
        }
    }
    Some(out.map(|v: f64| v.exp() as f32))
}

/// Whether theirs has no colours, as the camera was set to black and white.
fn is_gray(pairs: &[Pair]) -> bool {
    mean_strength(pairs) < 0.02
}

/// Whether theirs is black and white with a faint tone, which is the same all
/// over, whatever colours ours has.
fn is_toned(pairs: &[Pair]) -> bool {
    // How unlike each other the colours are, however bright.
    let spread = |of: fn(&Pair) -> [f32; 3]| {
        let (mut sums, mut total) = ([[0.0; 2]; 3], 1e-9);
        for p in pairs {
            // What is all but black has no colour to go by.
            if ends(p.ours)[1].min(ends(p.theirs)[1]) < 0.01 {
                continue;
            }
            let (c, weight) = (of(p), f64::from(p.weight));
            for (sum, v) in sums.iter_mut().zip(c) {
                let v = f64::from(v / ends(c)[1]);
                *sum = [sum[0] + weight * v, sum[1] + weight * v * v];
            }
            total += weight;
        }
        let each = sums.map(|[v, vv]| vv / total - (v / total).powi(2));
        each.iter().sum::<f64>()
    };
    mean_strength(pairs) < 0.1 && spread(|p| p.theirs) < 0.05 * spread(|p| p.ours)
}

/// Of the colours of theirs.
fn mean_strength(pairs: &[Pair]) -> f32 {
    let (mut sum, mut total) = (0.0, 0.0);
    for p in pairs {
        sum += p.weight * strength(p.theirs);
        total += p.weight;
    }
    sum / total
}

/// The dark a lens leaves towards the corners, as the power of e that lights
/// them. In between it grows with the distance from the middle, squared.
#[derive(Clone, Copy, Default)]
pub struct Shade(f32);

impl Shade {
    fn gain(self, out: f32) -> f32 {
        (self.0 * out).exp()
    }

    /// The gains of pixels next to each other in a picture of this size.
    pub fn row(self, size: [usize; 2], [x, y]: [usize; 2], out: &mut [f32]) {
        const APART: usize = 32;
        let half = size.map(|v| v as f32 / 2.0);
        let corner = half[0] * half[0] + half[1] * half[1];
        let down = (y as f32 + 0.5 - half[1]).powi(2);
        let at = |i: usize| {
            let right = (x + i) as f32 + 0.5 - half[0];
            self.gain((right * right + down) / corner)
        };
        for (i, out) in out.chunks_mut(APART).enumerate() {
            let (a, b) = (at(i * APART), at((i + 1) * APART));
            for (j, out) in out.iter_mut().enumerate() {
                *out = a + (b - a) * (j as f32 / APART as f32);
            }
        }
    }

    /// The light that is missing by the curve, as a line over the distance.
    /// A lens only ever takes light from the corners, and never most of it.
    fn closer(self, pairs: &[Pair], colors: &Rows, curve: &Curve) -> Shade {
        let mut sums = [0.0; 5];
        for p in pairs {
            let ours = through(colors, p.ours)[1];
            let light = curve.back(root(p.theirs[1])).powi(3);
            if ours < 1e-3 || p.theirs[1] < 1e-3 || light < 1e-6 {
                continue;
            }
            let (x, y) = (f64::from(p.out), (light / f64::from(ours)).ln());
            let off = y - f64::from(self.0) * x;
            let w = p.says_of_light() / (1.0 + (off / 0.2).powi(2));
            let of = [w, w * x, w * y, w * x * x, w * x * y];
            sums.iter_mut().zip(of).for_each(|(sum, v)| *sum += v);
        }
        let [n, x, y, xx, xy] = sums;
        let slope = (n * xy - x * y) / (n * xx - x * x + 1e-3 * n * n);
        Shade(if n > 0.0 {
            slope.clamp(0.0, 0.9) as f32
        } else {
            0.0
        })
    }
}

impl Pair {
    /// Greys mostly: what happens to a colour's brightness is as much up to
    /// how strong the camera makes it.
    fn says_of_light(&self) -> f64 {
        f64::from(self.weight * (0.03 + (1.0 - strength(self.theirs)).powi(8)))
    }
}

/// How far a colour is from grey, 0 to 1.
fn strength(c: [f32; 3]) -> f32 {
    let [low, high] = ends(c);
    ((high - low) / high.max(1e-3)).clamp(0.0, 1.0)
}

/// Ours, theirs and how much they say, the first two as their cube roots,
/// which an eye sees evenly. A curve goes through the ends of a colour.
fn points(pairs: &[Pair], colors: &Rows, shade: Shade) -> Vec<[f64; 3]> {
    let mut points = Vec::with_capacity(pairs.len() * 2);
    for p in pairs {
        let gain = shade.gain(p.out);
        let ours = ends(through(colors, p.ours).map(|v| v * gain)).map(root);
        let theirs = ends(p.theirs).map(root);
        let weight = p.says_of_light();
        points.push([ours[1], theirs[1], weight]);
        if !p.strong {
            points.push([ours[0], theirs[0], weight]);
        }
    }
    points
}

const KNOTS: usize = 64;
/// Cube roots of light between two knots.
const STEP: f64 = 1.0 / 32.0;

/// From light to light, held as the cube roots of both.
struct Curve([f64; KNOTS]);

impl Curve {
    /// The standard look, as bright as theirs.
    fn guess(points: &[[f64; 3]], standard: &Tone) -> Curve {
        let of = |stops: f64| {
            let gain = stops.exp2();
            Curve(std::array::from_fn(|i| {
                let light = (i as f64 * STEP).powi(3) * gain;
                f64::from(standard.at(light as f32)).cbrt()
            }))
        };
        let off = |curve: &Curve| -> f64 {
            let off = points.iter().map(|[x, y, w]| w * (curve.at(*x) - y).abs());
            off.sum()
        };
        let all = (-24..=24).map(|i| of(f64::from(i) / 6.0));
        let all = all.map(|curve| (off(&curve), curve));
        let least = all.min_by(|a, b| a.0.total_cmp(&b.0));
        least.expect("a gain").1
    }

    /// Nearer to the points, of which those far off count little, while
    /// staying smooth and, where there are none, near the guess.
    fn closer(&self, points: &[[f64; 3]], guess: &Curve) -> Curve {
        let mut m = [[0.0; KNOTS + 1]; KNOTS];
        let mut total = 0.0;
        for &[x, y, w] in points {
            let off = (self.at(x) - y) / 0.03;
            let w = w / (1.0 + off * off);
            let (i, part) = knot(x);
            let of = [(i, 1.0 - part), (i + 1, part)];
            for (a, by) in of {
                for (b, with) in of {
                    m[a][b] += w * by * with;
                }
                m[a][KNOTS] += w * by * y;
            }
            total += w;
        }
        let smooth = total * 0.02;
        for i in 0..KNOTS - 2 {
            let bend = [1.0, -2.0, 1.0];
            for a in 0..3 {
                for b in 0..3 {
                    m[i + a][i + b] += smooth * bend[a] * bend[b];
                }
            }
        }
        for (i, guess) in guess.0.iter().enumerate() {
            // Black stays black.
            let pull = if i == 0 { total } else { total * 1e-5 };
            m[i][i] += pull;
            m[i][KNOTS] += pull * guess;
        }
        let mut knots = solve(m).unwrap_or(guess.0);
        for i in 1..KNOTS {
            knots[i] = knots[i].max(knots[i - 1] + 1e-5);
        }
        Curve(knots)
    }

    fn at(&self, x: f64) -> f64 {
        let (i, part) = knot(x);
        self.0[i] + (self.0[i + 1] - self.0[i]) * part
    }

    /// What light the curve makes this of.
    fn back(&self, y: f64) -> f64 {
        let i = self.0.partition_point(|v| *v < y).clamp(1, KNOTS - 1);
        let (low, high) = (self.0[i - 1], self.0[i]);
        ((i - 1) as f64 + ((y - low) / (high - low)).clamp(0.0, 1.0)) * STEP
    }

    /// The curve, but with room above for what the sensor counted beyond the
    /// camera's white, up to `end`.
    fn tone(&self, end: f32) -> Tone {
        const FROM: f64 = 0.88;
        let end = f64::from(end);
        let start = self.back(FROM.cbrt()).powi(3).min(end * 0.8);
        let at = |light: f64| self.at(light.cbrt()).powi(3);
        let low = at(start);
        let left = 1.0 - low;
        let slope = (low - at(start * 0.9)) / (start * 0.1);
        let bend = |light: f64| 1.0 - (-(light - start) * slope / left).exp();
        Tone::new(|light| {
            if light < start {
                at(light)
            } else {
                (low + left * bend(light) / bend(end)).min(1.0)
            }
        })
    }
}

fn knot(x: f64) -> (usize, f64) {
    let at = (x / STEP).clamp(0.0, (KNOTS - 1) as f64);
    let i = (at as usize).min(KNOTS - 2);
    (i, at - i as f64)
}

fn root(light: f32) -> f64 {
    f64::from(light.max(0.0)).cbrt()
}

fn ends(c: [f32; 3]) -> [f32; 2] {
    [c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2])]
}

pub fn through(m: &Rows, c: [f32; 3]) -> [f32; 3] {
    m.map(|[r, g, b]| r * c[0] + g * c[1] + b * c[2])
}

/// What each pair counts for, so that a colour that fills most of the photo
/// has no more of a say than one that fills a thirtieth of it. The matrix
/// would fit the wall alone, and make another colour of the door in it.
fn shares(pairs: &[Pair]) -> Vec<f64> {
    const CELLS: usize = 24;
    const MOST: f64 = 0.03;
    let cell = |p: &Pair| {
        let high = ends(p.theirs)[1].max(1e-3);
        let at = |v: f32| ((v / high + 1.0) * 0.5 * CELLS as f32) as usize;
        let [r, g, b] = p.theirs;
        at(r - g).min(CELLS - 1) * CELLS + at(b - g).min(CELLS - 1)
    };
    let (mut held, mut total) = (vec![0.0; CELLS * CELLS], 0.0);
    for p in pairs {
        held[cell(p)] += f64::from(p.weight);
        total += f64::from(p.weight);
    }
    let share = |p: &Pair| (total * MOST / held[cell(p)].max(1e-9)).min(1.0);
    pairs.iter().map(share).collect()
}

/// The matrix that makes our colours theirs before the curve, and leaves
/// greys alone. `had` is one that is close already, `hold` how much there is
/// to say against any that does more than make all colours stronger alike:
/// those the photo has little of are up to it. `gray` is for a picture of
/// theirs without colours.
fn stronger(
    pairs: &[Pair],
    shares: &[f64],
    hold: f64,
    had: &Rows,
    shade: Shade,
    curve: &Curve,
    gray: bool,
) -> Rows {
    let mut sums = [[[0.0; 3]; 2]; 3];
    let mut total = 0.0;
    let used = pairs.iter().zip(shares).filter(|(p, _)| gray || !p.strong);
    for (p, share) in used {
        let [low, high] = ends(p.theirs);
        let [from, to] = [low, high].map(|v| curve.back(root(v)).powi(3) as f32);
        if to < 1e-3 {
            continue;
        }
        // In parts of the brightness, so that shadows count as well.
        let by = (to - from) / (high - low).max(1e-6);
        let theirs = p.theirs.map(|v| (from + (v - low) * by) / to);
        let gain = shade.gain(p.out);
        let ours = p.ours.map(|v| v * gain / to);
        // Greys say nothing of colours, but noise in them would say that
        // there are none.
        let apart = strength(if gray { ours } else { theirs });
        let apart = f64::from(apart).powi(2);
        let weight = share * f64::from(p.weight) * apart / (apart + 0.1);
        let now = through(had, ours);
        for (i, sums) in sums.iter_mut().enumerate() {
            let off = f64::from(theirs[i] - now[i]);
            let w = weight / (1.0 + (off / 0.1).powi(2));
            let [a, b] = [1, 2].map(|j| f64::from(ours[(i + j) % 3] - ours[i]));
            let y = f64::from(theirs[i] - ours[i]);
            for (sums, v) in sums.iter_mut().zip([a, b]) {
                for (sum, by) in sums.iter_mut().zip([a, b, y]) {
                    *sum += w * v * by;
                }
            }
        }
        total += weight;
    }
    // How much stronger all of them are alike, which makes no colour another.
    let hold = total * hold + 1e-3;
    let (mut much, mut all) = (0.0, hold);
    for [[aa, ab, ay], [_, bb, by]] in &sums {
        much += ay + by;
        all += aa + 2.0 * ab + bb;
    }
    let alike = if gray { 0.0 } else { much / all };
    let mut out = SAME;
    for (i, mut sums) in sums.into_iter().enumerate() {
        for (j, row) in sums.iter_mut().enumerate() {
            row[j] += hold;
            row[2] += hold * alike;
        }
        let Some(found) = solve(sums) else {
            return SAME;
        };
        let [a, b] = found.map(|v| v as f32);
        out[i][(i + 1) % 3] = a;
        out[i][(i + 2) % 3] = b;
        out[i][i] = 1.0 - a - b;
    }
    out
}

/// Rows of factors, each with what they add up to at the end.
pub fn solve<const N: usize, const W: usize>(mut m: [[f64; W]; N]) -> Option<[f64; N]> {
    for i in 0..N {
        let top = m[i];
        if top[i].is_nan() || top[i].abs() <= 1e-12 {
            return None;
        }
        for row in &mut m[i + 1..] {
            let by = row[i] / top[i];
            if by != 0.0 {
                for (v, top) in row[i..].iter_mut().zip(&top[i..]) {
                    *v -= by * top;
                }
            }
        }
    }
    let mut out = [0.0; N];
    for i in (0..N).rev() {
        let known: f64 = (i + 1..N).map(|j| m[i][j] * out[j]).sum();
        out[i] = (m[i][N] - known) / m[i][i];
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(ours: [f32; 3], theirs: [f32; 3]) -> Pair {
        Pair {
            ours,
            theirs,
            weight: 1.0,
            strong: false,
            out: 0.0,
        }
    }

    fn light(i: usize) -> f32 {
        0.03 * 1.3f32.powi((i % 12) as i32)
    }

    /// Twelve hues, each as bright as twelve kinds of light make it.
    fn wheel(strength: f32) -> impl Iterator<Item = [f32; 3]> {
        (0..144).map(move |i| {
            let parts = [0.0, 4.0, 2.0].map(|from: f32| {
                let at = ((i / 12) as f32 / 2.0 + from).rem_euclid(6.0);
                ((at - 3.0).abs() - 1.0).clamp(0.0, 1.0)
            });
            parts.map(|v| light(i) * (1.0 - strength * (1.0 - v)))
        })
    }

    /// How far off the farthest is once these are made theirs, a tenth being
    /// a tenth of its brightest part.
    fn most(found: &Likeness, pairs: &[Pair]) -> f32 {
        let far = |p: &Pair| {
            let ours = found.tone.color(through(&found.colors, p.ours));
            let off = [0, 1, 2].map(|i| (ours[i] - p.theirs[i]).abs());
            ends(off)[1] / ends(p.theirs)[1]
        };
        pairs.iter().map(far).fold(0.0, f32::max)
    }

    #[test]
    fn the_cameras_look_is_learned() {
        let standard = Tone::standard(1.0);
        let look: Rows = [[1.3, -0.2, -0.1], [-0.1, 1.2, -0.1], [0.1, -0.4, 1.3]];
        let show = |c| pair(c, standard.color(through(&look, c)));
        let pairs: Vec<Pair> = wheel(0.4).chain(wheel(0.2)).map(show).collect();
        let found = Likeness::new(&pairs, &standard, 1.0).unwrap();
        let off = most(&found, &pairs);
        assert!(off < 0.05, "{off}, {:?}", found.colors);
    }

    #[test]
    fn a_wall_does_not_change_the_door_in_it() {
        let standard = Tone::standard(1.0);
        // The camera makes the wall's faint yellow stronger, and nothing else.
        let wall = |i: usize| {
            let (light, much) = (light(i), 0.1 + 0.03 * (i / 12 % 7) as f32);
            let [ours, theirs] =
                [1.0, 1.5].map(|by| [light, light * (1.0 - 0.4 * much), light * (1.0 - by * much)]);
            pair(ours, standard.color(theirs))
        };
        let door = || wheel(0.8).map(|c| pair(c, standard.color(c)));
        let pairs: Vec<Pair> = (0..9000).map(wall).chain(door()).collect();
        let found = Likeness::new(&pairs, &standard, 1.0).unwrap();
        let off = most(&found, &door().collect::<Vec<_>>());
        assert!(off < 0.1, "{off}, {:?}", found.colors);
    }

    #[test]
    fn black_and_white_with_a_tone_stays_so() {
        let standard = Tone::standard(1.0);
        // As the camera shows it: by brightness alone, a little warm.
        let show = |c: [f32; 3]| {
            let gray = 0.3 * c[0] + 0.6 * c[1] + 0.1 * c[2];
            pair(c, standard.color([gray, gray * 0.98, gray * 0.95]))
        };
        let pairs: Vec<Pair> = wheel(0.8).chain(wheel(0.3)).map(show).collect();
        let found = Likeness::new(&pairs, &standard, 1.0).unwrap();
        let left = |p: &Pair| strength(found.tone.color(through(&found.colors, p.ours)));
        let left = pairs.iter().map(left).fold(0.0, f32::max);
        assert!(left < 0.1, "{left}, {:?}", found.colors);
    }
}
