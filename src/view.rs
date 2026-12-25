//! Where the picture is on the screen.
//!
//! Everything counts in the screen's own pixels, never in points, so that
//! 100% is one pixel of the picture on one of the screen whatever scale the
//! desktop runs at.

use crate::picture::Turn;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Zoom {
    /// All of it in sight, but never larger than it is.
    Fit,
    /// Screen pixels per picture pixel.
    By(f64),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct View {
    pub zoom: Zoom,
    /// The point of the picture in the middle of the window, 0 to 1 across
    /// and down as it is seen.
    pub middle: [f64; 2],
    /// Turned by hand, on top of how the camera was held.
    pub quarters: u8,
}

impl Default for View {
    fn default() -> View {
        View {
            zoom: Zoom::Fit,
            middle: [0.5; 2],
            quarters: 0,
        }
    }
}

/// The part of the window a picture may fill.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// A view worked out for one picture in one window:
/// `screen = picture * scale + offset`, in pixels, the picture upright.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
    pub scale: f64,
    pub offset: [f64; 2],
    pub turn: Turn,
    /// Upright.
    pub size: [f64; 2],
}

const LARGEST: f64 = 64.0;

/// Where zooming stops on its way past: easy to hit, and what one mostly
/// wants.
const STOPS: [f64; 13] = [
    0.05,
    0.1,
    0.25,
    1.0 / 3.0,
    0.5,
    2.0 / 3.0,
    1.0,
    2.0,
    3.0,
    4.0,
    8.0,
    16.0,
    32.0,
];

impl View {
    pub fn turned(&self, turn: Turn) -> Turn {
        turn.then(self.quarters)
    }

    pub fn fit(size: [f64; 2], frame: Frame) -> f64 {
        (frame.w / size[0]).min(frame.h / size[1]).clamp(1e-6, 1.0)
    }

    pub fn place(&self, stored: [usize; 2], turn: Turn, frame: Frame) -> Place {
        let turn = self.turned(turn);
        let size = turn.turned(stored).map(|v| v as f64);
        let scale = match self.zoom {
            Zoom::Fit => View::fit(size, frame),
            Zoom::By(scale) => scale,
        };
        let axis = |size: f64, middle: f64, start: f64, room: f64| {
            let shown = size * scale;
            let offset = if shown <= room {
                start + (room - shown) / 2.0
            } else {
                (start + room / 2.0 - middle * shown).clamp(start + room - shown, start)
            };
            // Whole pixels, or 100% would blur by a part of one.
            offset.round()
        };
        let offset = [
            axis(size[0], self.middle[0], frame.x, frame.w),
            axis(size[1], self.middle[1], frame.y, frame.h),
        ];
        Place {
            scale,
            offset,
            turn,
            size,
        }
    }

    /// Zooms to `scale`, the point of the picture under `at` staying there.
    pub fn zoom_to(&mut self, scale: f64, at: [f64; 2], place: Place, frame: Frame) {
        let fit = View::fit(place.size, frame);
        let scale = scale.clamp(fit.min(0.01), LARGEST);
        let point = place.to_picture(at);
        self.zoom = Zoom::By(scale);
        let window = [frame.x + frame.w / 2.0, frame.y + frame.h / 2.0];
        self.middle = [0, 1].map(|i| {
            let shown = point[i] * scale;
            let middle = (shown + window[i] - at[i]) / (place.size[i] * scale);
            self.held(middle, place.size[i] * scale, [frame.w, frame.h][i])
        });
    }

    /// Keeps the same part in sight of a picture that has as many pixels across
    /// as `now` after it had `before`.
    pub fn resized(&mut self, before: usize, now: usize) {
        if let Zoom::By(scale) = &mut self.zoom {
            *scale *= before as f64 / now as f64;
        }
    }

    /// The same zoom and place for the next picture, turned by hand `quarters`
    /// times. Each is told by how it was held and how large it is. Where one of
    /// them stands and the other lies, only one has been turned, and the place
    /// is the same on the sensor rather than in the window.
    pub fn carried(
        mut self,
        from: Option<(Turn, [usize; 2])>,
        to: (Turn, [usize; 2]),
        quarters: u8,
    ) -> View {
        let seen = |(turn, size): (Turn, [usize; 2]), quarters| {
            let turn = turn.then(quarters);
            let [w, h] = turn.turned(size);
            (turn.parts().1, w > h)
        };
        let (now, lies) = seen(to, quarters);
        if let Some((mut was, lay)) = from.map(|from| seen(from, self.quarters))
            && lay != lies
        {
            while was != now {
                self.rotate(true);
                was = (was + 1) % 4;
            }
        }
        View { quarters, ..self }
    }

    /// Kept to where moving on would still show more of the picture, so that
    /// turning back takes effect at once.
    fn held(&self, middle: f64, shown: f64, room: f64) -> f64 {
        if shown <= room {
            return 0.5;
        }
        let edge = room / 2.0 / shown;
        middle.clamp(edge, 1.0 - edge)
    }

    pub fn pan(&mut self, by: [f64; 2], place: Place, frame: Frame) {
        self.middle = [0, 1].map(|i| {
            let shown = place.size[i] * place.scale;
            self.held(self.middle[i] - by[i] / shown, shown, [frame.w, frame.h][i])
        });
    }

    /// The next stop up or down from `scale`, the whole picture being one.
    pub fn step(scale: f64, up: bool, fit: f64) -> f64 {
        let mut stops = STOPS.to_vec();
        stops.push(fit);
        stops.push(LARGEST);
        let near = 1.0 + 1e-6;
        if up {
            stops
                .into_iter()
                .filter(|&s| s > scale * near)
                .fold(LARGEST, f64::min)
        } else {
            let least = fit.min(STOPS[0]);
            stops
                .into_iter()
                .filter(|&s| s < scale / near)
                .fold(least, f64::max)
        }
    }

    /// Turned a quarter, the same part of the picture staying in the middle.
    pub fn rotate(&mut self, clockwise: bool) {
        let [x, y] = self.middle;
        (self.quarters, self.middle) = if clockwise {
            ((self.quarters + 1) % 4, [1.0 - y, x])
        } else {
            ((self.quarters + 3) % 4, [y, 1.0 - x])
        };
    }
}

impl Place {
    pub fn to_picture(self, at: [f64; 2]) -> [f64; 2] {
        [0, 1].map(|i| (at[i] - self.offset[i]) / self.scale)
    }

    /// Where a smaller copy goes that stands in for the picture: into the
    /// middle of its room, as cameras cut some a little differently.
    pub fn of(self, stored: [usize; 2]) -> Place {
        let size = self.turn.turned(stored).map(|v| v as f64);
        let scale = self.scale * (self.size[0] / size[0]).min(self.size[1] / size[1]);
        let spare = [0, 1].map(|i| self.size[i] * self.scale - size[i] * scale);
        Place {
            scale,
            offset: [0, 1].map(|i| (self.offset[i] + spare[i] / 2.0).round()),
            turn: self.turn,
            size,
        }
    }

    /// Left, top, right and bottom on the screen.
    pub fn edges(&self) -> [f64; 4] {
        let [x, y] = self.offset;
        [
            x,
            y,
            x + self.size[0] * self.scale,
            y + self.size[1] * self.scale,
        ]
    }

    /// The pixel of the file, before any turning, under a point of the
    /// window.
    pub fn stored_pixel(&self, at: [f64; 2]) -> Option<[usize; 2]> {
        let [x, y] = self.to_picture(at);
        if x < 0.0 || y < 0.0 || x >= self.size[0] || y >= self.size[1] {
            return None;
        }
        let stored = self
            .turn
            .turned([self.size[0] as usize, self.size[1] as usize]);
        let (m, t) = self.turn.back(stored.map(|v| v as f64));
        let at = [0, 1].map(|i| m[i][0] * x + m[i][1] * y + t[i]);
        Some([0, 1].map(|i| (at[i].max(0.0) as usize).min(stored[i] - 1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Frame = Frame {
        x: 0.0,
        y: 0.0,
        w: 1000.0,
        h: 800.0,
    };

    #[test]
    fn a_large_picture_fits_and_a_small_one_keeps_its_size() {
        let place = View::default().place([4000, 2000], Turn::default(), WINDOW);
        assert_eq!((place.scale, place.offset), (0.25, [0.0, 150.0]));
        let place = View::default().place([100, 50], Turn::default(), WINDOW);
        assert_eq!((place.scale, place.offset), (1.0, [450.0, 375.0]));
        let place = View::default().place([4000, 2000], Turn::from_exif(6), WINDOW);
        assert_eq!((place.scale, place.size), (0.2, [2000.0, 4000.0]));
    }

    #[test]
    fn the_point_under_the_pointer_stays_put() {
        let mut view = View::default();
        let at = [700.0, 500.0];
        let mut place = view.place([4000, 2000], Turn::default(), WINDOW);
        for scale in [0.5, 1.0, 3.0, 1.0] {
            let before = place.to_picture(at);
            view.zoom_to(scale, at, place, WINDOW);
            place = view.place([4000, 2000], Turn::default(), WINDOW);
            let after = place.to_picture(at);
            for i in 0..2 {
                assert!(
                    (before[i] - after[i]).abs() <= 1.0 / scale,
                    "{scale}: {before:?} {after:?}"
                );
            }
        }
    }

    #[test]
    fn a_picture_never_leaves_a_gap_beside_it() {
        let mut view = View {
            zoom: Zoom::By(1.0),
            ..View::default()
        };
        let place = view.place([4000, 2000], Turn::default(), WINDOW);
        view.pan([1e6, 1e6], place, WINDOW);
        let place = view.place([4000, 2000], Turn::default(), WINDOW);
        assert_eq!(place.offset, [0.0, 0.0]);
        view.pan([-10.0, 0.0], place, WINDOW);
        let place = view.place([4000, 2000], Turn::default(), WINDOW);
        assert_eq!(place.offset, [-10.0, 0.0], "the way back starts at once");
    }

    #[test]
    fn a_copy_that_stands_in_is_where_the_picture_will_be() {
        for (turn, zoom) in [
            (1, Zoom::Fit),
            (6, Zoom::Fit),
            (8, Zoom::By(1.0)),
            (3, Zoom::By(0.3)),
        ] {
            let view = View {
                zoom,
                ..View::default()
            };
            let place = view.place([4000, 3000], Turn::from_exif(turn), WINDOW);
            assert_eq!(place.of([4000, 3000]), place);
            let copy = place.of([160, 120]);
            assert_eq!(
                (copy.edges(), copy.scale),
                (place.edges(), place.scale * 25.0)
            );
        }
        // One that shows less of it above and below.
        let place = View::default().place([4000, 3200], Turn::default(), WINDOW);
        assert_eq!(place.edges(), [0.0, 0.0, 1000.0, 800.0]);
        assert_eq!(place.of([160, 96]).edges(), [0.0, 100.0, 1000.0, 700.0]);
    }

    #[test]
    fn steps_stop_at_the_whole_picture_and_at_its_own_size() {
        assert_eq!(View::step(0.21, true, 0.21), 0.25);
        assert_eq!(View::step(0.25, false, 0.21), 0.21);
        assert_eq!(View::step(0.9, true, 0.21), 1.0);
        assert_eq!(View::step(64.0, true, 0.21), 64.0);
        assert_eq!(View::step(0.05, false, 0.02), 0.02);
        assert_eq!(View::step(0.02, false, 0.02), 0.02);
    }

    #[test]
    fn a_turn_keeps_the_middle_and_finds_the_files_own_pixel() {
        let mut view = View {
            zoom: Zoom::By(1.0),
            middle: [0.25, 0.75],
            quarters: 0,
        };
        let find = |view: &View| {
            view.place([4000, 3000], Turn::default(), WINDOW)
                .stored_pixel([500.0, 400.0])
                .unwrap()
        };
        let before = find(&view);
        for _ in 0..4 {
            view.rotate(true);
            let after = find(&view);
            assert!(
                before.iter().zip(after).all(|(&a, b)| a.abs_diff(b) <= 1),
                "{before:?} {after:?}"
            );
        }
        assert_eq!(view.quarters, 0);
        view.rotate(false);
        assert_eq!(view.quarters, 3);
    }
}
