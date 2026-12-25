//! A picture `flashraw` has made colours of, with what the lens did still to
//! be put right.

use super::afar::Spot;
use super::lens::Lens;
use super::like::{Rows, through};
use super::mosaic::Pixel;
use super::tone::sensors;
use flashraw::FrameInfo;

pub struct Colors<'a> {
    /// All that the sensor saw, in ProPhoto's primaries.
    light: &'a [[f32; 3]],
    size: [usize; 2],
    /// To the sensor's own colours, which are what a lens takes apart, and
    /// back.
    sensors: [Rows; 2],
}

impl<'a> Colors<'a> {
    pub fn new(light: &'a [f32], size: [usize; 2], info: &FrameInfo) -> Colors<'a> {
        Colors {
            light: light.as_chunks().0,
            size,
            sensors: sensors(info),
        }
    }

    /// All the pixels in part of the picture as one, by what the lens is
    /// taken to have done.
    pub fn spot(&self, lens: &Lens, area: [usize; 4]) -> Spot {
        let ([x, y, w, h], gain) = lens.moved(area);
        let start = lens.start();
        let from = |i: usize, at: usize, side: usize| {
            let last = self.size[i].saturating_sub(side);
            at.saturating_add_signed(start[i]).min(last)
        };
        let (x, y) = (from(0, x, w), from(1, y, h));
        let (mut sum, mut most) = ([0f32; 3], 0f32);
        for row in self.light[y * self.size[0]..].chunks(self.size[0]).take(h) {
            for p in &row[x..][..w] {
                for (sum, v) in sum.iter_mut().zip(p) {
                    *sum += v;
                    most = most.max(*v);
                }
            }
        }
        Spot {
            light: sum.map(|v| v / (w * h) as f32 * gain),
            burnt: most > 0.97,
            strong: false,
        }
    }

    /// The colours of part of the picture, and how much brighter each pixel
    /// is to be. `planes` is room for what that takes.
    pub fn tile(
        &self,
        lens: &Lens,
        planes: &mut [Vec<f32>; 3],
        at: [usize; 2],
        size: [usize; 2],
        out: &mut [Pixel],
    ) {
        let first = lens.start();
        let place =
            |i: usize, at: isize| (at + first[i]).clamp(0, self.size[i] as isize - 1) as usize;
        let row = |y: isize| &self.light[place(1, y) * self.size[0]..][..self.size[0]];
        if !lens.moves() {
            for (y, out) in out.chunks_exact_mut(size[0]).enumerate() {
                let from = &row((at[1] + y) as isize)[place(0, at[0] as isize)..];
                for (out, from) in out.iter_mut().zip(from) {
                    *out = (*from, 1.0);
                }
            }
            return;
        }
        let bent = lens.tile(at, size);
        let (start, area) = bent.area();
        let [to_sensor, back] = &self.sensors;
        for plane in planes.iter_mut() {
            plane.clear();
            plane.reserve(area[0] * area[1]);
        }
        for y in 0..area[1] {
            let row = row(start[1] + y as isize);
            for x in 0..area[0] {
                let own = through(to_sensor, row[place(0, start[0] + x as isize)]);
                for (plane, v) in planes.iter_mut().zip(own) {
                    plane.push(v);
                }
            }
        }
        let planes = planes.each_ref().map(|plane| &plane[..]);
        for (y, out) in out.chunks_exact_mut(size[0]).enumerate() {
            bent.row(planes, area[0], start, area, y, out);
            for (color, _) in out {
                *color = through(back, *color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::raw::lens::Lens;

    #[test]
    fn a_picture_is_enlarged_without_a_seam_or_an_empty_edge() {
        // As bright as it is far to the right, and red as far down.
        let from = [60, 40];
        let light: Vec<f32> = (0..from[0] * from[1])
            .flat_map(|i| [(i / from[0]) as f32, (i % from[0]) as f32, 1.0])
            .collect();
        let picture = Colors {
            light: light.as_chunks().0,
            size: from,
            sensors: [[[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]; 2],
        };
        for (size, by) in [([60, 40], 1.0), ([75, 50], 0.8), ([120, 80], 0.5)] {
            let lens = Lens::scaled(from, size);
            assert_eq!(lens.moves(), size != from);
            // In two tiles, one beside the other.
            for (x, w) in [(0, 37), (37, size[0] - 37)] {
                let mut out = vec![Pixel::default(); w * size[1]];
                picture.tile(
                    &lens,
                    &mut Default::default(),
                    [x, 0],
                    [w, size[1]],
                    &mut out,
                );
                for (i, ([r, g, b], gain)) in out.iter().enumerate() {
                    let want = [i / w, x + i % w].map(|at| at as f32 * by);
                    let off = (r - want[0]).abs().max((g - want[1]).abs());
                    assert!(
                        off < 0.6 && (b - 1.0).abs() < 1e-4,
                        "{size:?} {i}: {r} {g} {b}"
                    );
                    assert_eq!(*gain, 1.0);
                }
            }
        }
    }
}
