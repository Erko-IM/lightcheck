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
    /// How far right and down the picture is, in the screen's pixels, from
    /// where it would leave no more background beside it than there has to be.
    /// Zooming near an edge takes it there.
    pub off: [f64; 2],
    /// Turned by hand, on top of how the camera was held.
    pub quarters: u8,
}

impl Default for View {
    fn default() -> View {
        View {
            zoom: Zoom::Fit,
            middle: [0.5; 2],
            off: [0.0; 2],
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

/// One way across the window, and what of the picture lies along it.
struct Way {
    start: f64,
    room: f64,
    shown: f64,
    /// The same with all of the picture in sight.
    whole: f64,
}

impl Way {
    /// Where the picture starts with a point of it, 0 to 1, in the middle.
    fn offset(&self, middle: f64) -> f64 {
        self.start + self.room / 2.0 - middle * self.shown
    }

    fn middle(&self, offset: f64) -> f64 {
        (self.start + self.room / 2.0 - offset) / self.shown
    }

    /// The first and the last place to start at with no more background beside
    /// the picture than there has to be.
    fn close(&self) -> [f64; 2] {
        let spare = self.room - self.shown;
        if spare >= 0.0 {
            [self.start + spare / 2.0; 2]
        } else {
            [self.start + spare, self.start]
        }
    }

    /// The same for a picture that covers what it covers with all of it in
    /// sight, and may leave the background beside that as it is.
    fn loose(&self) -> [f64; 2] {
        let beside = (self.room - self.whole).max(0.0) / 2.0;
        let first = self.start + self.room - beside - self.shown;
        if self.shown > self.whole {
            [first, self.start + beside]
        } else {
            self.close()
        }
    }

    /// As close as that, or off by as much as it was.
    fn near(&self, off: f64) -> [f64; 2] {
        let ([first, last], [least, most]) = (self.close(), self.loose());
        [
            (first + off.min(0.0)).max(least),
            (last + off.max(0.0)).min(most),
        ]
    }
}

fn within(offset: f64, [first, last]: [f64; 2]) -> f64 {
    offset.max(first).min(last)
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
        let ways = View::ways(size, scale, frame);
        // Whole pixels, or 100% would blur by a part of one.
        let offset = self.offsets(&ways).map(f64::round);
        Place {
            scale,
            offset,
            turn,
            size,
        }
    }

    fn ways(size: [f64; 2], scale: f64, frame: Frame) -> [Way; 2] {
        let fit = View::fit(size, frame);
        let way = |start, room, size: f64| Way {
            start,
            room,
            shown: size * scale,
            whole: size * fit,
        };
        [
            way(frame.x, frame.w, size[0]),
            way(frame.y, frame.h, size[1]),
        ]
    }

    /// Where the picture starts, to a part of a pixel.
    fn offsets(&self, ways: &[Way; 2]) -> [f64; 2] {
        [0, 1].map(|i| within(ways[i].offset(self.middle[i]), ways[i].near(self.off[i])))
    }

    fn start_at(&mut self, offsets: [f64; 2], ways: &[Way; 2]) {
        for (i, way) in ways.iter().enumerate() {
            self.middle[i] = way.middle(offsets[i]);
            self.off[i] = offsets[i] - within(offsets[i], way.close());
        }
    }

    /// Zooms to `scale`, the point of the picture under `at` staying there, or
    /// the nearest one where `at` is beside the picture. Only where the picture
    /// would no longer cover what it covers with all of it in sight does it
    /// give way, so zooming out ends with the picture in the middle.
    pub fn zoom_to(&mut self, scale: f64, at: [f64; 2], place: Place, frame: Frame) {
        let fit = View::fit(place.size, frame);
        let scale = scale.clamp(fit.min(0.01), LARGEST);
        let before = View::ways(place.size, place.scale, frame);
        // Not the whole pixels of the place: what they are off by would add up
        // over the many small steps of a touchpad.
        let from = self.offsets(&before);
        let after = View::ways(place.size, scale, frame);
        let to = [0, 1].map(|i| {
            let at = at[i].clamp(from[i], from[i] + before[i].shown);
            let offset = at - (at - from[i]) * scale / place.scale;
            within(offset, after[i].loose())
        });
        self.zoom = Zoom::By(scale);
        self.start_at(to, &after);
    }

    /// Keeps the same part in sight of a picture that has as many pixels across
    /// as `now` after it had `before`.
    pub fn resized(&mut self, before: usize, now: usize) {
        if let Zoom::By(scale) = &mut self.zoom {
            *scale *= before as f64 / now as f64;
        }
    }

    /// Moves the picture, as far as that shows more of it: turning back takes
    /// effect at once.
    pub fn pan(&mut self, by: [f64; 2], place: Place, frame: Frame) {
        let ways = View::ways(place.size, place.scale, frame);
        let from = self.offsets(&ways);
        let to = [0, 1].map(|i| {
            let [first, last] = ways[i].close();
            within(from[i] + by[i], [first.min(from[i]), last.max(from[i])])
        });
        self.start_at(to, &ways);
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
        let ([x, y], [right, down]) = (self.middle, self.off);
        (self.quarters, self.middle, self.off) = if clockwise {
            ((self.quarters + 1) % 4, [1.0 - y, x], [-down, right])
        } else {
            ((self.quarters + 3) % 4, [y, 1.0 - x], [down, -right])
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

    /// A window as large as a screen, with a photo that leaves background to
    /// the left and right of it.
    const SCREEN: Frame = Frame {
        x: 0.0,
        y: 0.0,
        w: 3840.0,
        h: 2094.0,
    };
    const PHOTO: [usize; 2] = [5530, 3610];

    #[test]
    fn the_point_under_the_pointer_stays_put() {
        let none = Turn::default();
        let points: [[f64; 2]; 7] = [
            [3235.0, 875.0],
            // At its very edges and corners.
            [318.0, 1000.0],
            [3520.0, 1000.0],
            [1920.0, 2.0],
            [1920.0, 2092.0],
            [318.0, 2.0],
            [3520.0, 2092.0],
        ];
        for (size, at) in [PHOTO, [3610, 5530], [400, 300]]
            .into_iter()
            .flat_map(|size| points.map(|at| (size, at)))
        {
            let mut view = View::default();
            let mut place = view.place(size, none, SCREEN);
            let [left, top, right, bottom] = place.edges();
            // On the picture, wherever that is.
            let at = [at[0].clamp(left, right), at[1].clamp(top, bottom)];
            let (point, first) = (place.to_picture(at), place.scale);
            // A wheel's steps, and a touchpad's.
            for (factor, steps) in [(1.25, 12), (1.004, 700)] {
                for factor in [factor, 1.0 / factor] {
                    for _ in 0..steps {
                        view.zoom_to(place.scale * factor, at, place, SCREEN);
                        place = view.place(size, none, SCREEN);
                        // Places are whole pixels, the first one too.
                        let least = 0.51 + 0.5 * place.scale / first;
                        for i in 0..2 {
                            let now = point[i] * place.scale + place.offset[i];
                            assert!(
                                (now - at[i]).abs() < least,
                                "{size:?} at {at:?}, {}: {now} on way {i}",
                                place.scale
                            );
                        }
                    }
                }
            }
            // Where it was, all of it in sight again.
            let whole = View::default().place(size, none, SCREEN);
            assert_eq!(place.offset, whole.offset);
        }
    }

    #[test]
    fn beside_the_picture_the_nearest_of_it_stays_put() {
        let mut view = View::default();
        for scale in [0.8, 1.0, 8.0] {
            let place = view.place(PHOTO, Turn::default(), SCREEN);
            view.zoom_to(scale, [100.0, 1000.0], place, SCREEN);
            let now = view.place(PHOTO, Turn::default(), SCREEN);
            assert_eq!(now.offset[0], 316.0);
        }
    }

    /// Zooming near an edge leaves background beside it. Moving the picture and
    /// another size of the window add nothing to that.
    #[test]
    fn only_zooming_leaves_background_beside_an_edge() {
        let none = Turn::default();
        let place = |view: &View, frame| view.place(PHOTO, none, frame);
        let mut view = View::default();
        // Right of it.
        view.zoom_to(2.0, [3600.0, 1000.0], place(&view, SCREEN), SCREEN);
        let right = |view: &View, frame| place(view, frame).edges()[2];
        assert_eq!(right(&view, SCREEN), 3524.0);
        view.pan([-50.0, 0.0], place(&view, SCREEN), SCREEN);
        assert_eq!(right(&view, SCREEN), 3524.0);
        view.pan([100.0, 0.0], place(&view, SCREEN), SCREEN);
        assert_eq!(right(&view, SCREEN), 3624.0);
        view.pan([-100.0, 0.0], place(&view, SCREEN), SCREEN);
        assert_eq!(right(&view, SCREEN), 3624.0, "what is gone stays gone");
        view.pan([1000.0, 0.0], place(&view, SCREEN), SCREEN);
        view.pan([-1e6, 0.0], place(&view, SCREEN), SCREEN);
        assert_eq!(right(&view, SCREEN), 3840.0);
        for w in [5000.0, 2000.0, 3840.0] {
            let frame = Frame { w, ..SCREEN };
            assert!(right(&view, frame) >= w, "{w}: {}", right(&view, frame));
        }
        // All of it is in the middle again, wherever the pointer is.
        let fit = View::fit(PHOTO.map(|v| v as f64), SCREEN);
        for scale in [1.0, 0.7, 0.6, fit] {
            view.zoom_to(scale, [3800.0, 10.0], place(&view, SCREEN), SCREEN);
            let [left, top, right, bottom] = place(&view, SCREEN).edges();
            // It covers what it covers then all the way.
            assert!(left <= 317.0 && right >= 3523.0, "{left} {right}");
            assert!(top <= 0.0 && bottom >= 2093.0, "{top} {bottom}");
        }
        assert_eq!(place(&view, SCREEN), place(&View::default(), SCREEN));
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
            ..View::default()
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
