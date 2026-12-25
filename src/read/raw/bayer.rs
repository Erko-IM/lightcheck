//! The two colours each pixel of a Bayer sensor didn't count, worked out from
//! the pixels around it: ratio corrected demosaicing, by Luis Sanz Rodríguez.
//!
//! Green comes first, along whichever of row and column changes less, each
//! neighbour's green corrected by how the light around the two pixels
//! compares. Red and blue then follow as their difference from green, which
//! hardly changes from one pixel to the next.

/// How far around a pixel others have a say in it.
pub const EDGE: usize = 10;

/// Added to all light while working, so that dividing by the noise in a
/// black area does no harm.
const LIFT: f32 = 0.03;
const TINY: f32 = 1e-5;

/// Room to work in for a tile, `EDGE` more than the picture's part of it on
/// every side.
#[derive(Default)]
pub struct Tile {
    pub width: usize,
    pub height: usize,
    /// What was counted, in balance, a value per pixel.
    pub counted: Vec<f32>,
    pub red: Vec<f32>,
    pub green: Vec<f32>,
    pub blue: Vec<f32>,
    /// How much more a column changes than a row, 0 to 1, and one diagonal
    /// than the other.
    upright: Vec<f32>,
    slant: Vec<f32>,
    light: Vec<f32>,
    spare: [Vec<f32>; 2],
}

impl Tile {
    /// Makes room for this many pixels, with whatever was there before.
    pub fn fit(&mut self, width: usize, height: usize) {
        (self.width, self.height) = (width, height);
        let [a, b] = &mut self.spare;
        for plane in [
            &mut self.counted,
            &mut self.red,
            &mut self.green,
            &mut self.blue,
            &mut self.upright,
            &mut self.slant,
            &mut self.light,
            a,
            b,
        ] {
            plane.resize(width * height, 0.0);
        }
    }

    /// Fills in all three colours. `red` is where the pattern's red is, as
    /// the parity of x and y.
    pub fn fill(&mut self, red: [usize; 2]) {
        self.counted.iter_mut().for_each(|v| *v += LIFT);
        self.directions();
        self.greens(red);
        self.diagonals();
        self.across(red);
        self.beside(red);
        for plane in [&mut self.red, &mut self.green, &mut self.blue] {
            plane.iter_mut().for_each(|v| *v -= LIFT);
        }
    }

    /// How rows and columns change around each pixel.
    fn directions(&mut self) {
        let (w, h) = (self.width, self.height);
        let [down, along] = &mut self.spare;
        for y in 3..h - 3 {
            let near = Near::new(&self.counted, w, y, 3);
            let c = near.at(0, 0);
            steep(&mut down[y * w + 3..], c, |i| near.at(0, i));
            steep(&mut along[y * w + 3..], c, |i| near.at(i, 0));
        }
        for y in 4..h - 4 {
            let (down, along) = (Near::new(down, w, y, 4), Near::new(along, w, y, 4));
            let (a, b, c) = (down.at(0, -1), down.at(0, 0), down.at(0, 1));
            let (d, e, f) = (along.at(-1, 0), along.at(0, 0), along.at(1, 0));
            let out = &mut self.upright[y * w + 4..][..w - 8];
            for i in 0..out.len() {
                out[i] = share(a[i] + b[i] + c[i], d[i] + e[i] + f[i]);
            }
        }
    }

    fn greens(&mut self, red: [usize; 2]) {
        let (w, h) = (self.width, self.height);
        for y in 1..h - 1 {
            let near = Near::new(&self.counted, w, y, 1);
            let rows = [-1, 0, 1].map(|y| [-1, 0, 1].map(|x| near.at(x, y)));
            let out = &mut self.light[y * w + 1..][..w - 2];
            for i in 0..out.len() {
                let [a, b, c] = rows.map(|row| row[1][i] + 0.5 * (row[0][i] + row[2][i]));
                out[i] = b + 0.5 * (a + c);
            }
        }
        for y in 5..h - 5 {
            let near = Near::new(&self.counted, w, y, 5);
            let light = Near::new(&self.light, w, y, 5);
            let upright = Near::new(&self.upright, w, y, 5);
            let turn = turning(&upright);
            // Up, down, left and right, a step at a time.
            let ways = [(0, -1), (0, 1), (-1, 0), (1, 0)];
            let [up, down, left, right] =
                ways.map(|(x, y)| [1, 2, 3, 4].map(|n| near.at(x * n, y * n)));
            let lights = ways.map(|(x, y)| light.at(x * 2, y * 2));
            let (c, l) = (near.at(0, 0), light.at(0, 0));
            let out = &mut self.green[y * w + 5..][..w - 10];
            let measured = (red[0] + red[1] + y + 5) % 2;
            for i in 0..out.len() {
                let change = |way: &[&[f32]; 4], over: f32| {
                    TINY + over
                        + (c[i] - way[1][i]).abs()
                        + (way[0][i] - way[2][i]).abs()
                        + (way[1][i] - way[3][i]).abs()
                };
                let guess = |way: &[&[f32]; 4], far: &[f32]| {
                    way[0][i] * (l[i] + l[i]) / (TINY + l[i] + far[i])
                };
                let (tall, wide) = (
                    (up[0][i] - down[0][i]).abs(),
                    (left[0][i] - right[0][i]).abs(),
                );
                let (n, s) = (change(&up, tall), change(&down, tall));
                let (e, o) = (change(&right, wide), change(&left, wide));
                let vertical = (s * guess(&up, lights[0]) + n * guess(&down, lights[1])) / (n + s);
                let level = (o * guess(&right, lights[3]) + e * guess(&left, lights[2])) / (e + o);
                let made = mix(vertical, level, turn(i));
                out[i] = if i % 2 == measured { made } else { c[i] };
            }
        }
    }

    /// How the diagonals change around each pixel.
    fn diagonals(&mut self) {
        let (w, h) = (self.width, self.height);
        let [falling, rising] = &mut self.spare;
        for y in 3..h - 3 {
            let near = Near::new(&self.counted, w, y, 3);
            let c = near.at(0, 0);
            steep(&mut falling[y * w + 3..], c, |i| near.at(i, i));
            steep(&mut rising[y * w + 3..], c, |i| near.at(-i, i));
        }
        for y in 4..h - 4 {
            let (falling, rising) = (Near::new(falling, w, y, 4), Near::new(rising, w, y, 4));
            let (a, b, c) = (falling.at(-1, -1), falling.at(0, 0), falling.at(1, 1));
            let (d, e, f) = (rising.at(1, -1), rising.at(0, 0), rising.at(-1, 1));
            let out = &mut self.slant[y * w + 4..][..w - 8];
            for i in 0..out.len() {
                out[i] = share(a[i] + b[i] + c[i], d[i] + e[i] + f[i]);
            }
        }
    }

    /// Red where blue was counted and blue where red was, from the diagonals.
    fn across(&mut self, red: [usize; 2]) {
        let (w, h) = (self.width, self.height);
        for y in 7..h - 7 {
            let near = Near::new(&self.counted, w, y, 7);
            let green = Near::new(&self.green, w, y, 7);
            let slant = Near::new(&self.slant, w, y, 7);
            let turn = turning(&slant);
            let ways = [(-1, -1), (1, 1), (1, -1), (-1, 1)];
            let ones = ways.map(|(x, y)| near.at(x, y));
            let threes = ways.map(|(x, y)| near.at(x * 3, y * 3));
            let greens = ways.map(|(x, y)| green.at(x, y));
            let beyond = ways.map(|(x, y)| green.at(x * 2, y * 2));
            let (c, g) = (near.at(0, 0), green.at(0, 0));
            // This row counts one of the two, and the other is worked out.
            let (own, other) = if y % 2 == red[1] {
                (&mut self.red, &mut self.blue)
            } else {
                (&mut self.blue, &mut self.red)
            };
            let own = &mut own[y * w + 7..][..w - 14];
            let other = &mut other[y * w + 7..][..w - 14];
            for i in 0..own.len() {
                let change = |way: usize, over: f32| {
                    TINY + over
                        + (ones[way][i] - threes[way][i]).abs()
                        + (g[i] - beyond[way][i]).abs()
                };
                let apart = |way: usize| ones[way][i] - greens[way][i];
                let falling = (ones[0][i] - ones[1][i]).abs();
                let rising = (ones[2][i] - ones[3][i]).abs();
                let (a, b) = (change(0, falling), change(1, falling));
                let (d, e) = (change(2, rising), change(3, rising));
                let one = (a * apart(1) + b * apart(0)) / (a + b);
                let two = (d * apart(3) + e * apart(2)) / (d + e);
                own[i] = c[i];
                other[i] = g[i] + mix(one, two, turn(i));
            }
        }
    }

    /// Red and blue where green was counted, from the row and the column.
    fn beside(&mut self, red: [usize; 2]) {
        let (w, h) = (self.width, self.height);
        let [reds, blues] = &mut self.spare;
        reds.copy_from_slice(&self.red);
        blues.copy_from_slice(&self.blue);
        for y in EDGE..h - EDGE {
            let green = Near::new(&self.green, w, y, EDGE);
            let upright = Near::new(&self.upright, w, y, EDGE);
            let turn = turning(&upright);
            let ways = [(0, -1), (0, 1), (-1, 0), (1, 0)];
            let greens = ways.map(|(x, y)| green.at(x, y));
            let beyond = ways.map(|(x, y)| green.at(x * 2, y * 2));
            let g = green.at(0, 0);
            let measured = (red[0] + red[1] + y + EDGE) % 2;
            for (from, to) in [(&*reds, &mut self.red), (&*blues, &mut self.blue)] {
                let near = Near::new(from, w, y, EDGE);
                let ones = ways.map(|(x, y)| near.at(x, y));
                let threes = ways.map(|(x, y)| near.at(x * 3, y * 3));
                let c = near.at(0, 0);
                let out = &mut to[y * w + EDGE..][..w - 2 * EDGE];
                for i in 0..out.len() {
                    let change = |way: usize, over: f32| {
                        TINY + over
                            + (g[i] - beyond[way][i]).abs()
                            + (ones[way][i] - threes[way][i]).abs()
                    };
                    let apart = |way: usize| ones[way][i] - greens[way][i];
                    let tall = (ones[0][i] - ones[1][i]).abs();
                    let wide = (ones[2][i] - ones[3][i]).abs();
                    let (n, s) = (change(0, tall), change(1, tall));
                    let (o, e) = (change(2, wide), change(3, wide));
                    let vertical = (n * apart(1) + s * apart(0)) / (n + s);
                    let level = (e * apart(2) + o * apart(3)) / (e + o);
                    let made = g[i] + mix(vertical, level, turn(i));
                    out[i] = if i % 2 == measured { c[i] } else { made };
                }
            }
        }
    }
}

/// Row `y` of a plane from `edge` pixels in to as far from its end, and the
/// same for the pixels a few steps away from each of those.
struct Near<'a> {
    plane: &'a [f32],
    start: isize,
    width: usize,
    count: usize,
}

impl<'a> Near<'a> {
    fn new(plane: &'a [f32], width: usize, y: usize, edge: usize) -> Near<'a> {
        Near {
            plane,
            start: (y * width + edge) as isize,
            width,
            count: width - 2 * edge,
        }
    }

    fn at(&self, x: isize, y: isize) -> &'a [f32] {
        &self.plane[(self.start + y * self.width as isize + x) as usize..][..self.count]
    }
}

/// How much a line through each pixel bends, without what a plain change of
/// colour adds to it.
fn steep<'a>(out: &mut [f32], c: &[f32], at: impl Fn(isize) -> &'a [f32]) {
    let [a, b, d, e, f, g] = [-3, -2, -1, 1, 2, 3].map(at);
    let out = &mut out[..c.len()];
    for i in 0..c.len() {
        let bend = (a[i] - d[i] - e[i] + g[i]) - 3.0 * (b[i] + f[i]) + 6.0 * c[i];
        out[i] = bend * bend;
    }
}

fn share(a: f32, b: f32) -> f32 {
    let (a, b) = (a.max(1e-10), b.max(1e-10));
    a / (a + b)
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// The direction to go by: a pixel's own, or its neighbours' where theirs is
/// the clearer one.
fn turning<'a>(plane: &Near<'a>) -> impl Fn(usize) -> f32 + use<'a> {
    let own = plane.at(0, 0);
    let [a, b, c, d] = [(-1, -1), (1, -1), (-1, 1), (1, 1)].map(|(x, y)| plane.at(x, y));
    move |i| {
        let around = 0.25 * (a[i] + b[i] + c[i] + d[i]);
        if (0.5 - own[i]).abs() < (0.5 - around).abs() {
            around
        } else {
            own[i]
        }
    }
}
