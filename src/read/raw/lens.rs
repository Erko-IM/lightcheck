//! Lines a lens bent made straight, its colours laid over each other and its
//! dark corners lit, all by what the camera noted about the lens.

use flashraw::lens::{LensCorrectionOptions, LensPolicy, LensStep};
use flashraw::{FlashRaw, Rect};

/// Pixels from one place that is worked out to the next. What lies between
/// is close to a straight line.
const APART: usize = 32;
/// Pixels past an edge that a picture may come from. So few of them mirrored
/// or repeated are not to be seen.
const SLACK: f64 = 2.0;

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

    /// The same of the middle of the picture alone, `part` of it along each
    /// side, made as large as all of it.
    fn enlarged(self, part: f64) -> Bend {
        let [right, down, a, b, c] = self.0;
        let a = (1.0 + a) * part - 1.0;
        Bend([right, down, a, b * part.powi(3), c * part.powi(5)])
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
        // No camera has a lens that leaves half of the picture empty.
        if !lens.is_sane() || lens.seen() < 0.5 {
            lens.steps.clear();
        }
        lens
    }

    /// What makes all of one picture as large as another.
    pub fn scaled(from: [usize; 2], to: [usize; 2]) -> Lens {
        let [from, to] = [from, to].map(|size| size.map(|side| side as f64));
        let part = (from[0] / to[0]).min(from[1] / to[1]);
        Lens {
            steps: Vec::new(),
            bend: Bend::default().enlarged(part),
            size: to,
            start: [0, 1].map(|i| ((from[i] - to[i]) / 2.0).floor()),
            active: from,
        }
    }

    /// Whether there is anything to do.
    pub fn moves(&self) -> bool {
        !self.steps.is_empty() || self.bend.0 != [0.0; 5]
    }

    /// Where the picture starts in all that the sensor saw.
    pub fn start(&self) -> [isize; 2] {
        self.start.map(|v| v as isize)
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
        (lens.is_sane() && lens.is_inside(self.start, self.active, SLACK)).then_some(lens)
    }

    /// Enlarged around its middle until no edge of it came from outside of the
    /// crop, if one did: lines made straight can leave the edges with nothing
    /// in them. Cameras end theirs at the crop as well, and a sensor's last
    /// rows can be dark.
    pub fn filled(&self) -> Option<Lens> {
        let seen = self.seen();
        (seen < 1.0).then(|| Lens {
            bend: self.bend.enlarged(seen),
            ..self.clone()
        })
    }

    /// How much of the picture along each side, around its middle, came from
    /// inside of the crop.
    fn seen(&self) -> f64 {
        if self.is_inside([0.0; 2], self.size, SLACK) {
            return 1.0;
        }
        let mut lens = self.clone();
        let (mut all, mut some) = (0.0, 1.0);
        while some - all > 1e-5 {
            let part = (all + some) / 2.0;
            lens.bend = self.bend.enlarged(part);
            if lens.is_inside([0.0; 2], self.size, 0.0) {
                all = part;
            } else {
                some = part;
            }
        }
        all
    }

    /// Whether the edge of the picture, and with it all of it, came from no
    /// more than `far` pixels outside of an area of this size that starts so
    /// far before the crop.
    fn is_inside(&self, before: [f64; 2], size: [f64; 2], far: f64) -> bool {
        const PARTS: usize = 64;
        let last = self.size.map(|side| side - 1.0);
        (0..=PARTS).all(|i| {
            let [x, y] = last.map(|last| last * i as f64 / PARTS as f64);
            let four = [[x, 0.0], [x, last[1]], [0.0, y], [last[0], y]];
            four.into_iter().all(|at| {
                self.place(at).from.into_iter().all(|from| {
                    (0..2).all(|k| {
                        let at = f64::from(from[k]) + before[k];
                        (-far..=size[k] - 1.0 + far).contains(&at)
                    })
                })
            })
        })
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
            let part = |j: usize| j as f32 / APART as f32;
            for (j, (_, gain)) in out.iter_mut().enumerate() {
                *gain = mix(a.gain, b.gain, part(j));
            }
            let mut spots = [Between::default(); APART];
            for (c, plane) in planes.iter().enumerate() {
                let ends = |c: usize| [a.from[c], b.from[c]];
                // Many a lens bends all the colours alike.
                if c == 0 || ends(c) != ends(c - 1) {
                    let [from, to] = ends(c);
                    let at =
                        |k: usize| std::array::from_fn(|j| mix(from[k], to[k], part(j)) - start[k]);
                    spots = Between::all([at(0), at(1)], stride, area);
                }
                for ((color, _), spot) in out.iter_mut().zip(&spots) {
                    color[c] = spot.of(plane, stride);
                }
            }
        }
    }
}

/// A place between four by four pixels: the first of them, and how much each
/// column and each row has to say, along a curve through each (Catmull and
/// Rom's).
#[derive(Clone, Copy, Default)]
struct Between {
    first: usize,
    across: [f32; 4],
    down: [f32; 4],
}

impl Between {
    fn all(at: [[f32; APART]; 2], stride: usize, area: [usize; 2]) -> [Between; APART] {
        // Of all the places first one thing and then the next, which a
        // processor does for several at once.
        let [across, down] = [0, 1].map(|i| {
            let last = (area[i] - 3) as f32;
            let whole = at[i].map(|at| at.max(1.0).min(last) as i32);
            let part: [f32; APART] =
                std::array::from_fn(|j| (at[i][j] - whole[j] as f32).clamp(0.0, 1.0));
            (whole, part)
        });
        std::array::from_fn(|j| Between {
            first: (down.0[j] - 1) as usize * stride + (across.0[j] - 1) as usize,
            across: shares(across.1[j]),
            down: shares(down.1[j]),
        })
    }

    /// Four at a time, which a processor does at once: raw files spend most
    /// of their time here.
    #[inline]
    fn of(&self, plane: &[f32], stride: usize) -> f32 {
        let from = &plane[self.first..][..3 * stride + 4];
        let mut sum = [0f32; 4];
        for (j, down) in self.down.iter().enumerate() {
            for (sum, v) in sum.iter_mut().zip(&from[j * stride..][..4]) {
                *sum += v * down;
            }
        }
        let [a, b, c, d] = [0, 1, 2, 3].map(|i| sum[i] * self.across[i]);
        (a + b) + (c + d)
    }
}

/// How much each of four in a row has to say about what is `t` of the way
/// from the second to the third.
#[inline]
fn shares(t: f32) -> [f32; 4] {
    let mut all = [-0.5, 1.5, -1.5, 0.5];
    for more in [
        [1.0, -2.5, 2.0, -0.5],
        [-0.5, 0.0, 0.5, 0.0],
        [0.0, 1.0, 0.0, 0.0],
    ] {
        for (all, more) in all.iter_mut().zip(more) {
            *all = *all * t + more;
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One that bent a picture of 600 by 400, of which the sensor saw a few
    /// pixels more on each side.
    fn lens(bend: [f64; 5]) -> Lens {
        Lens {
            steps: Vec::new(),
            bend: Bend(bend),
            size: [600.0, 400.0],
            start: [6.0, 7.0],
            active: [612.0, 412.0],
        }
    }

    #[test]
    fn a_picture_is_enlarged_until_no_edge_is_empty() {
        // Empty all around, at the corners, at the middle of the sides, on
        // the right and below.
        let bends = [
            [0.0, 0.0, 0.05, 0.0, 0.0],
            [0.0, 0.0, -0.02, 0.09, 0.0],
            [0.0, 0.0, 0.1, -0.12, 0.0],
            [0.03, 0.0, 0.0, 0.0, 0.0],
            [0.0, 0.02, 0.0, 0.01, -0.01],
        ];
        for bend in bends {
            let lens = lens(bend);
            assert!(lens.is_sane());
            let filled = lens.filled().expect("something to fill");
            assert!(filled.is_inside([0.0; 2], lens.size, 0.0), "{bend:?}");
            let less = Lens {
                bend: lens.bend.enlarged(lens.seen() + 0.001),
                ..lens.clone()
            };
            let more = less.is_inside([0.0; 2], lens.size, 0.0);
            assert!(!more, "{bend:?} by more than it takes");
            assert!(filled.filled().is_none());
        }
    }

    #[test]
    fn a_picture_without_an_empty_edge_stays_as_it_is() {
        for bend in [
            [0.0; 5],
            [0.0, 0.0, 0.005, 0.0, 0.0],
            [0.0, 0.0, -0.1, 0.0, 0.0],
        ] {
            assert!(lens(bend).filled().is_none(), "{bend:?}");
        }
    }

    #[test]
    fn a_bend_past_what_the_sensor_saw_is_not_learnt() {
        let plain = lens([0.0; 5]);
        // Outside of the crop, but no further than there is light.
        assert!(plain.learn(Bend([0.0, 0.0, 0.02, 0.0, 0.0])).is_some());
        assert!(plain.learn(Bend([0.0, 0.0, 0.05, 0.0, 0.0])).is_none());
        // Inside at the corners, but not between them.
        assert!(plain.learn(Bend([0.0, 0.0, 0.1, -0.12, 0.0])).is_none());
    }

    #[test]
    fn the_middle_enlarged_is_bent_as_it_was() {
        let bend = Bend([0.01, -0.02, 0.05, 0.03, -0.04]);
        for at in [[0.0, 0.0], [0.5, -0.3], [-0.8, 0.6]] {
            let from = bend.enlarged(0.9).from(at);
            let was = bend.from(at.map(|v| v * 0.9));
            let off = (from[0] - was[0]).hypot(from[1] - was[1]);
            assert!(off < 1e-12, "{at:?}");
        }
    }
}
