//! Lines a lens bent made straight, its colours laid over each other and its
//! dark corners lit, all by what the camera noted about the lens.

use flashraw::lens::{LensCorrectionOptions, LensPolicy, LensStep};
use flashraw::{FlashRaw, Rect};

/// Pixels from one place that is worked out to the next. What lies between
/// is close to a straight line.
const APART: usize = 32;

#[derive(Clone)]
pub struct Lens {
    /// What the file says is to be done to the sensor's picture, in order.
    steps: Vec<LensStep>,
    /// What the camera's own picture shows was done besides.
    bend: Bend,
    size: [f64; 2],
    /// Where our picture starts in the one the steps are about, and the size
    /// of that.
    start: [f64; 2],
    active: [f64; 2],
}

/// Where a place in a picture with straight lines is in the one the lens
/// made. Places count from the middle, in parts of half the diagonal. The
/// first two move all of it to the right and down, and the others outwards:
/// by its distance, by the third power of that, and by the fifth.
#[derive(Clone, Copy, Default)]
pub struct Bend(pub [f64; 5]);

impl Bend {
    pub fn from(self, [x, y]: [f64; 2]) -> [f64; 2] {
        let [right, down, a, b, c] = self.0;
        let out = x * x + y * y;
        let by = 1.0 + a + (b + c * out) * out;
        [x * by + right, y * by + down]
    }

    /// The furthest it moves anything in a picture of this shape.
    pub fn most(self, size: [usize; 2]) -> f64 {
        let half = size.map(|v| v as f64 / 2.0);
        let radius = half[0].hypot(half[1]);
        let moved = |i: usize| {
            let p = [i % 9, i / 9].map(|v| v as f64 / 4.0 - 1.0);
            let p = [0, 1].map(|axis| p[axis] * half[axis] / radius);
            let from = self.from(p);
            (from[0] - p[0]).hypot(from[1] - p[1])
        };
        (0..81).map(moved).fold(0.0, f64::max)
    }
}

/// Where the light of a pixel came from, for each colour, and how much more
/// of it there should have been.
#[derive(Clone, Copy, Default)]
struct Place {
    from: [[f32; 2]; 3],
    gain: f32,
}

/// What of the camera's own corrections to make: those it made itself.
pub fn wanted() -> LensCorrectionOptions {
    LensCorrectionOptions {
        policy: LensPolicy::Camera,
        ..Default::default()
    }
}

impl Lens {
    pub fn new(raw: &FlashRaw, active: Rect, crop: Rect) -> Lens {
        let start = [(crop.x, active.x), (crop.y, active.y)];
        let mut lens = Lens {
            steps: raw.lens_corrections(&wanted()).model.steps,
            bend: Bend::default(),
            size: [crop.width, crop.height].map(f64::from),
            start: start.map(|(crop, active)| f64::from(crop) - f64::from(active)),
            active: [active.width, active.height].map(f64::from),
        };
        if !lens.is_sane() {
            lens.steps.clear();
        }
        lens
    }

    /// Whether there is anything to do.
    pub fn moves(&self) -> bool {
        !self.steps.is_empty() || self.bend.0 != [0.0; 5]
    }

    /// Without what the file says.
    pub fn plain(&self) -> Lens {
        Lens {
            steps: Vec::new(),
            ..self.clone()
        }
    }

    /// Goes by what the camera's own picture shows as well, unless that asks
    /// for more than the sensor saw.
    pub fn learn(&self, bend: Bend) -> Option<Lens> {
        let lens = Lens {
            bend,
            ..self.clone()
        };
        // Its corners, the middles of its sides, and its own.
        let inside = (0..9).all(|i| {
            let part = [i % 3, i / 3].map(|v| f64::from(v) / 2.0);
            let [from, ..] = lens.place([0, 1].map(|i| part[i] * lens.size[i])).from;
            (0..2).all(|i| {
                let at = f64::from(from[i]) + lens.start[i];
                (-2.0..lens.active[i] + 2.0).contains(&at)
            })
        });
        (inside && lens.is_sane()).then_some(lens)
    }

    /// Whether what is side by side stays so, and about as far apart. A
    /// damaged file can say anything.
    fn is_sane(&self) -> bool {
        const PARTS: usize = 32;
        let at = |x: usize, y: usize| {
            let part = |i: usize, side: f64| i as f64 / PARTS as f64 * side;
            self.place([part(x, self.size[0]), part(y, self.size[1])])
        };
        let step = self.size.map(|side| (side / PARTS as f64) as f32);
        (0..PARTS).all(|y| {
            (0..PARTS).all(|x| {
                let (here, right, below) = (at(x, y), at(x + 1, y), at(x, y + 1));
                let fits = |a: [f32; 2], b: [f32; 2], along: usize| {
                    let [d, off] = [b[along] - a[along], b[1 - along] - a[1 - along]];
                    (0.4..2.5).contains(&(d / step[along])) && off.abs() < step[along]
                };
                let gain = (0.2..16.0).contains(&here.gain);
                gain && (0..3).all(|c| {
                    fits(here.from[c], right.from[c], 0) && fits(here.from[c], below.from[c], 1)
                })
            })
        })
    }

    fn place(&self, at: [f64; 2]) -> Place {
        let half = self.size.map(|side| side / 2.0);
        let radius = half[0].hypot(half[1]);
        let bent = self.bend.from([0, 1].map(|i| (at[i] - half[i]) / radius));
        let mut from = [[0, 1].map(|i| bent[i] * radius + half[i] + self.start[i]); 3];
        let mut gain = 1.0;
        // From the finished picture back to the sensor's.
        for step in self.steps.iter().rev() {
            match step {
                LensStep::Warp(warp) => {
                    from = [0, 1, 2].map(|c| warp.source(c, from[c]));
                }
                LensStep::Gain(radial) => gain *= radial.at(from[1]),
                _ => {}
            }
        }
        Place {
            from: from.map(|p| [(p[0] - self.start[0]) as f32, (p[1] - self.start[1]) as f32]),
            gain: gain as f32,
        }
    }

    /// Where part of the picture came from as a whole, and its gain.
    pub fn moved(&self, [x, y, w, h]: [usize; 4]) -> ([usize; 4], f32) {
        let middle = [x as f64 + w as f64 / 2.0, y as f64 + h as f64 / 2.0];
        let place = self.place(middle);
        let move_by = |i: usize, at: usize, side: usize| {
            let at = at as f32 + place.from[1][i] - middle[i] as f32;
            (at.max(0.0) as usize).min(self.size[i] as usize - side)
        };
        ([move_by(0, x, w), move_by(1, y, h), w, h], place.gain)
    }

    pub fn tile(&self, [x, y]: [usize; 2], [w, h]: [usize; 2]) -> Bent {
        let wide = w.div_ceil(APART) + 1;
        let places: Vec<Place> = (0..h.div_ceil(APART) + 1)
            .flat_map(|j| (0..wide).map(move |i| [i, j]))
            .map(|[i, j]| self.place([(x + i * APART) as f64, (y + j * APART) as f64]))
            .collect();
        Bent { wide, places }
    }
}

/// The places of a tile's pixels, a few of them worked out.
pub struct Bent {
    wide: usize,
    places: Vec<Place>,
}

impl Bent {
    /// The part of the sensor's picture that has all of it and what mixing
    /// pixels takes around it: where it starts and its size.
    pub fn area(&self) -> ([isize; 2], [usize; 2]) {
        let all = || self.places.iter().flat_map(|p| p.from);
        let bounds = [0, 1].map(|i| {
            let low = all().fold(f32::MAX, |low, p| low.min(p[i]));
            let high = all().fold(f32::MIN, |high, p| high.max(p[i]));
            [low.floor() as isize - 1, high.floor() as isize + 3]
        });
        // What is_sane didn't see is cut off, for the size to have an end.
        let side = |i: usize| (bounds[i][1] - bounds[i][0]).clamp(4, 4096) as usize;
        (bounds.map(|b| b[0]), [side(0), side(1)])
    }

    /// Row `y` of the tile out of three planes, which have the area above in
    /// them from `start` on. The rows of a plane are `stride` apart.
    pub fn row(
        &self,
        planes: [&[f32]; 3],
        stride: usize,
        start: [isize; 2],
        area: [usize; 2],
        y: usize,
        out: &mut [([f32; 3], f32)],
    ) {
        let (above, part) = (y / APART, (y % APART) as f32 / APART as f32);
        let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
        let place = |i: usize| {
            let [a, b] = [above, above + 1].map(|row| self.places[row * self.wide + i]);
            Place {
                from: [0, 1, 2].map(|c| [0, 1].map(|k| mix(a.from[c][k], b.from[c][k], part))),
                gain: mix(a.gain, b.gain, part),
            }
        };
        let start = start.map(|v| v as f32);
        for (i, out) in out.chunks_mut(APART).enumerate() {
            let (a, b) = (place(i), place(i + 1));
            for (j, out) in out.iter_mut().enumerate() {
                let t = j as f32 / APART as f32;
                out.1 = mix(a.gain, b.gain, t);
                for (c, plane) in planes.iter().enumerate() {
                    let at = [0, 1].map(|k| mix(a.from[c][k], b.from[c][k], t) - start[k]);
                    out.0[c] = between(plane, stride, area, at);
                }
            }
        }
    }
}

/// A value between four by four pixels, along a curve through each (Catmull
/// and Rom's).
fn between(plane: &[f32], stride: usize, area: [usize; 2], at: [f32; 2]) -> f32 {
    let [(x, across), (y, down)] = [0, 1].map(|i| {
        let whole = (at[i].max(1.0) as usize).min(area[i] - 3);
        let t = (at[i] - whole as f32).clamp(0.0, 1.0);
        let (tt, ttt) = (t * t, t * t * t);
        let share = [
            0.5 * (2.0 * tt - t - ttt),
            0.5 * (2.0 - 5.0 * tt + 3.0 * ttt),
            0.5 * (t + 4.0 * tt - 3.0 * ttt),
            0.5 * (ttt - tt),
        ];
        (whole - 1, share)
    });
    let mut sum = 0.0;
    for (j, down) in down.into_iter().enumerate() {
        let row = &plane[(y + j) * stride + x..][..4];
        sum += down
            * (row[0] * across[0] + row[1] * across[1] + row[2] * across[2] + row[3] * across[3]);
    }
    sum
}
