//! What fingers and pens on the screen ask for, and fingers on a touchpad
//! where the system leaves working that out to the app. All in points, so
//! that it takes as long a way on every screen.

use std::time::{Duration, Instant};
use winit::event::TouchPhase;
#[cfg(windows)]
use {
    std::sync::OnceLock,
    windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    windows::Win32::UI::WindowsAndMessaging::*,
};

/// Nobody holds a finger quite still, so one within this of where it came down
/// hasn't moved.
const STILL: f64 = 10.0;
/// How far a swipe goes for the next picture, as on a Mac's touchpad.
pub const SWIPE: f64 = 60.0;
/// A finger that rests for so long opens the menu.
const HOLD: Duration = Duration::from_millis(500);
/// The second tap of two comes within this, about where the first was.
const TWICE: Duration = Duration::from_millis(400);
const NEAR: f64 = 30.0;

type At = [f64; 2];

fn way(from: At, to: At) -> At {
    [to[0] - from[0], to[1] - from[1]]
}

fn length([x, y]: At) -> f64 {
    x.hypot(y)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Does {
    /// Takes the picture along.
    Move(At),
    /// Two fingers further apart or closer by this, with this between them,
    /// which has gone so far.
    Zoom {
        by: f64,
        at: At,
        gone: At,
    },
    /// On to the next picture, or back.
    Go(isize),
    Tap,
    TapTwice(At),
    Hold(At),
}

/// The fingers on the picture, a pen being one of them.
#[derive(Default)]
pub struct Touches {
    fingers: Vec<(u64, At)>,
    /// When and where the only one came down, until it moves.
    still: Option<(Instant, At)>,
    /// Where a swipe started, until it is one.
    swipe: Option<At>,
    tapped: Option<(Instant, At)>,
}

impl Touches {
    /// `fits` is whether all of the picture is in sight, so that a finger has
    /// nothing to move.
    pub fn take(
        &mut self,
        (phase, id, at): (TouchPhase, u64, At),
        fits: bool,
        now: Instant,
    ) -> Option<Does> {
        let known = self.fingers.iter().position(|(finger, _)| *finger == id);
        match phase {
            TouchPhase::Started => {
                self.fingers.retain(|(finger, _)| *finger != id);
                self.fingers.push((id, at));
                let only = self.fingers.len() == 1;
                self.still = only.then_some((now, at));
                self.swipe = only.then_some(at);
                None
            }
            TouchPhase::Moved => self.moved(known?, at, fits),
            TouchPhase::Ended => {
                self.fingers.remove(known?);
                let (_, at) = self.still.take()?;
                let first = self.tapped.take().is_some_and(|(when, before)| {
                    now - when < TWICE && length(way(before, at)) < NEAR
                });
                if first {
                    return Some(Does::TapTwice(at));
                }
                self.tapped = Some((now, at));
                Some(Does::Tap)
            }
            TouchPhase::Cancelled => {
                self.fingers.remove(known?);
                self.still = None;
                None
            }
        }
    }

    fn moved(&mut self, finger: usize, at: At, fits: bool) -> Option<Does> {
        let mut from = self.fingers[finger].1;
        let two = |fingers: &[(u64, At)]| {
            let [(_, a), (_, b), ..] = *fingers else {
                return None;
            };
            let between = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
            Some((length(way(a, b)).max(1.0), between))
        };
        let before = two(&self.fingers);
        self.fingers[finger].1 = at;
        if let (Some((apart, from)), Some((now, at))) = (before, two(&self.fingers)) {
            return Some(Does::Zoom {
                by: now / apart,
                at,
                gone: way(from, at),
            });
        }
        if let Some((_, start)) = self.still {
            if length(way(start, at)) <= STILL {
                return None;
            }
            (self.still, from) = (None, start);
        }
        if !fits {
            self.swipe = None;
            return Some(Does::Move(way(from, at)));
        }
        let [x, y] = way(self.swipe?, at);
        (x.abs() > SWIPE && x.abs() > y.abs()).then(|| {
            self.swipe = None;
            Does::Go(if x < 0.0 { 1 } else { -1 })
        })
    }

    /// When a finger will have rested long enough, unless it moves.
    pub fn rests_until(&self) -> Option<Instant> {
        self.still.map(|(since, _)| since + HOLD)
    }

    /// Once it has. What else it does until it is lifted no longer counts.
    pub fn held(&mut self, now: Instant) -> Option<Does> {
        self.still.take_if(|(since, _)| now - *since >= HOLD)?;
        let (_, at) = self.fingers.pop()?;
        Some(Does::Hold(at))
    }

    /// Something else has the fingers now, and doesn't say when they leave.
    pub fn forget(&mut self) {
        *self = Touches::default();
    }

    pub fn fingers(&self) -> usize {
        self.fingers.len()
    }

    /// Whether fingers have the picture on the move.
    pub fn moving(&self) -> bool {
        !self.fingers.is_empty() && self.still.is_none()
    }
}

/// Tells of each finger that Windows takes away from the window, for a gesture
/// of its own, by its number. winit says nothing, and it would stay for ever.
#[cfg(windows)]
pub fn watch(window: HWND, tell: impl Fn(u64) + Send + Sync + 'static) {
    type Tell = Box<dyn Fn(u64) + Send + Sync>;
    /// What the window did with its messages before. There is one window.
    static BEFORE: OnceLock<(WNDPROC, Tell)> = OnceLock::new();
    unsafe extern "system" fn first(
        window: HWND,
        message: u32,
        about: WPARAM,
        more: LPARAM,
    ) -> LRESULT {
        let Some((before, tell)) = BEFORE.get() else {
            // SAFETY: what it was called with.
            return unsafe { DefWindowProcW(window, message, about, more) };
        };
        if message == WM_POINTERCAPTURECHANGED {
            tell(about.0 as u64 & 0xffff);
        }
        // SAFETY: the one that Windows would have called, with the same.
        unsafe { CallWindowProcW(*before, window, message, about, more) }
    }
    // SAFETY: the window is there and made by this thread, which is the one that
    // gets its messages, so none comes in between.
    unsafe {
        let before = GetWindowLongPtrW(window, GWLP_WNDPROC);
        let before = std::mem::transmute::<isize, WNDPROC>(before);
        if BEFORE.set((before, Box::new(tell))).is_ok() {
            SetWindowLongPtrW(window, GWLP_WNDPROC, first as *const () as isize);
        }
    }
}

/// A wheel turned towards the next picture.
#[derive(Default)]
pub struct Turned(f32);

impl Turned {
    /// Gives how many pictures to go on by. A wheel that is worked fast, or
    /// has small steps, says so in parts of one or in several at a time.
    pub fn take(&mut self, by: f32) -> isize {
        if by * self.0 < 0.0 {
            self.0 = 0.0;
        }
        self.0 += by;
        let whole = self.0 as isize;
        if whole != 0 {
            self.0 = 0.0;
        }
        whole
    }
}

/// A wheel tilted, or a touchpad that acts as if it were many small wheels.
#[derive(Default)]
pub struct Tilts {
    last: Option<Instant>,
    /// How far this swipe has gone across and along.
    gone: [f32; 2],
    /// It comes in parts of a step, as only fingers do.
    parts: bool,
    turned: bool,
    /// How fast it goes, evened out, and the fastest it has.
    pace: f32,
    fastest: f32,
    /// The slowest since, once it has clearly slowed down.
    slowest: Option<f32>,
}

impl Tilts {
    /// Fingers that glide on say so more often than this, also where the next
    /// picture keeps the app busy for a moment.
    const QUIET: Duration = Duration::from_millis(150);

    /// Whether this is the next swipe, into what the one before still glides.
    /// That only ever gets slower.
    fn quickens(&mut self, [across, along]: [f32; 2]) -> bool {
        let step = across.hypot(along);
        self.pace = if self.pace == 0.0 {
            step
        } else {
            (self.pace + step) / 2.0
        };
        self.fastest = self.fastest.max(self.pace);
        if self.slowest.is_some() || self.pace < self.fastest / 2.0 {
            self.slowest = Some(self.slowest.unwrap_or(f32::MAX).min(self.pace));
        }
        // A slow one is so few of the 120 parts Windows has of a step that one
        // more would be a lot.
        self.slowest
            .is_some_and(|slowest| self.pace > slowest * 2.0 + 0.03)
    }

    /// Takes a step or a part of one, as `[across, along]`. Gives whether it
    /// is part of a swipe across, and how many pictures that goes on by: one
    /// for a whole swipe, and one for each step of a wheel.
    pub fn take(&mut self, by: [f32; 2], now: Instant) -> (bool, isize) {
        let new = self.last.is_none_or(|last| now - last > Tilts::QUIET);
        // Nothing glides back.
        if new || by[0] * self.gone[0] < 0.0 {
            *self = Tilts::default();
        }
        if self.quickens(by) {
            *self = Tilts {
                parts: self.parts,
                pace: self.pace,
                ..Tilts::default()
            };
        }
        self.last = Some(now);
        self.parts |= by.iter().any(|by| (by - by.round()).abs() > 0.01);
        self.gone = [self.gone[0] + by[0], self.gone[1] + by[1]];
        let across = self.gone[0].abs() > self.gone[1].abs();
        let go = if !self.parts {
            if by[0].abs() > by[1].abs() {
                by[0].round()
            } else {
                0.0
            }
        } else if across && !self.turned && self.gone[0].abs() >= 1.0 {
            self.gone[0].signum()
        } else {
            0.0
        };
        self.turned |= go != 0.0;
        (go != 0.0 || across && self.parts, go as isize)
    }
}

/// Two fingers that go up or down a touchpad over a picture that fits, which
/// Wayland tells an app about and leaves to it. After a wheel was turned, winit
/// doesn't say that they start, but always that they are lifted.
#[derive(Default)]
pub struct Climb {
    gone: At,
    zooms: bool,
}

impl Climb {
    /// How far to zoom, once it is clear that this isn't a swipe across. It
    /// stays so until the fingers are lifted, also when the picture no longer
    /// fits by then.
    pub fn take(&mut self, by: At, phase: TouchPhase, fits: bool) -> Option<f64> {
        if phase == TouchPhase::Started {
            *self = Climb::default();
        }
        let zoom = self.zoom(by, fits);
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            *self = Climb::default();
        }
        zoom
    }

    fn zoom(&mut self, by: At, fits: bool) -> Option<f64> {
        if self.zooms {
            return Some(by[1]);
        }
        if !fits {
            return None;
        }
        self.gone = [self.gone[0] + by[0], self.gone[1] + by[1]];
        let [x, y] = self.gone;
        self.zooms = y.abs() > STILL && y.abs() > x.abs();
        self.zooms.then_some(y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TouchPhase::{Ended, Moved, Started};

    /// What comes of these, each so many milliseconds after the start.
    fn all(fits: bool, events: &[(u64, TouchPhase, u64, At)]) -> Vec<Does> {
        let (mut touches, start) = (Touches::default(), Instant::now());
        let mut does = Vec::new();
        for &(ms, phase, id, at) in events {
            let now = start + Duration::from_millis(ms);
            does.extend(touches.held(now));
            does.extend(touches.take((phase, id, at), fits, now));
        }
        does
    }

    #[test]
    fn one_finger_moves_what_is_larger_than_the_window() {
        let drag = [
            (0, Started, 7, [100.0, 100.0]),
            (10, Moved, 7, [104.0, 100.0]),
            (20, Moved, 7, [120.0, 90.0]),
            (30, Moved, 7, [220.0, 90.0]),
            (40, Ended, 7, [220.0, 90.0]),
        ];
        // Nothing of the way is lost to finding out that it moves.
        let moves = [Does::Move([20.0, -10.0]), Does::Move([100.0, 0.0])];
        assert_eq!(all(false, &drag), moves);
        assert_eq!(all(true, &drag), [Does::Go(-1)]);
    }

    #[test]
    fn a_swipe_goes_on_by_one_however_long_it_is() {
        let swipe = |x: f64, y: f64| {
            let step = |i: u64| {
                let part = i as f64 / 20.0;
                (i * 10, Moved, 1, [500.0 + x * part, 300.0 + y * part])
            };
            let mut events = vec![(0, Started, 1, [500.0, 300.0])];
            events.extend((1..=20).map(step));
            events.push((210, Ended, 1, [500.0 + x, 300.0 + y]));
            all(true, &events)
        };
        assert_eq!(swipe(-400.0, 30.0), [Does::Go(1)]);
        assert_eq!(swipe(90.0, -30.0), [Does::Go(-1)]);
        assert_eq!(swipe(40.0, 0.0), []);
        assert_eq!(swipe(100.0, 300.0), []);
    }

    #[test]
    fn two_fingers_zoom_between_them_and_none_of_them_taps() {
        let pinch = [
            (0, Started, 1, [100.0, 100.0]),
            (5, Started, 2, [200.0, 100.0]),
            (10, Moved, 2, [300.0, 100.0]),
            (20, Moved, 1, [100.0, 100.0]),
            (30, Ended, 2, [300.0, 100.0]),
            (40, Ended, 1, [100.0, 100.0]),
        ];
        let zoom = |by, x, gone| Does::Zoom {
            by,
            at: [x, 100.0],
            gone: [gone, 0.0],
        };
        for fits in [true, false] {
            let zooms = [zoom(2.0, 200.0, 50.0), zoom(1.0, 200.0, 0.0)];
            assert_eq!(all(fits, &pinch), zooms);
        }
        // One that is taken away is none of two.
        let gone = [
            (0, Started, 1, [100.0, 100.0]),
            (5, TouchPhase::Cancelled, 1, [100.0, 100.0]),
            (900, Started, 2, [200.0, 100.0]),
            (910, Moved, 2, [300.0, 100.0]),
        ];
        assert_eq!(all(true, &gone), [Does::Go(-1)]);
        // The one left moves the picture on, and swipes to no other.
        let left = [&pinch[..5], &[(40, Moved, 1, [0.0, 100.0])]].concat();
        assert_eq!(all(false, &left)[2..], [Does::Move([-100.0, 0.0])]);
        assert_eq!(all(true, &left).len(), 2);
    }

    #[test]
    fn taps_and_a_finger_that_rests_are_told_apart() {
        let tap = |ms: u64, x: f64| {
            let at = [x, 50.0];
            [(ms, Started, ms, at), (ms + 60, Ended, ms, at)]
        };
        let twice = [Does::Tap, Does::TapTwice([55.0, 50.0])];
        assert_eq!(all(true, &[tap(0, 50.0), tap(200, 55.0)].concat()), twice);
        let apart = [
            [tap(0, 50.0), tap(200, 120.0)].concat(),
            [tap(0, 50.0), tap(900, 50.0)].concat(),
        ];
        for taps in apart {
            assert_eq!(all(true, &taps), [Does::Tap; 2]);
        }
        // Three quick ones are two and one.
        let three = [tap(0, 50.0), tap(150, 50.0), tap(300, 50.0)].concat();
        assert_eq!(all(true, &three)[2], Does::Tap);
        let rests = [
            (0, Started, 1, [50.0, 50.0]),
            (100, Moved, 1, [53.0, 50.0]),
            (520, Moved, 1, [53.0, 50.0]),
            (600, Moved, 1, [300.0, 50.0]),
            (700, Ended, 1, [300.0, 50.0]),
        ];
        for fits in [true, false] {
            assert_eq!(all(fits, &rests), [Does::Hold([53.0, 50.0])]);
        }
    }

    /// What comes of these parts of a step, 10 ms apart.
    fn tilts(parts: &[[f32; 2]], apart: u64) -> isize {
        let (mut tilts, start) = (Tilts::default(), Instant::now());
        let step = |(i, &by)| {
            let now = start + Duration::from_millis(i as u64 * apart);
            tilts.take(by, now).1
        };
        parts.iter().enumerate().map(step).sum()
    }

    #[test]
    fn a_swipe_on_a_touchpad_goes_on_by_one_and_a_wheel_by_each_step() {
        let swipe = |x: f32| [vec![[x, 0.02]; 30], vec![[x / 8.0, 0.0]; 60]].concat();
        assert_eq!(tilts(&swipe(0.4), 10), 1);
        assert_eq!(tilts(&swipe(-0.4), 10), -1);
        assert_eq!(tilts(&swipe(0.02), 10), 0);
        // Fast enough to come in whole steps now and then.
        let fast = [[1.0, 0.0], [2.3, 0.0], [2.0, 0.0], [1.0, 0.0], [0.4, 0.0]];
        assert_eq!(tilts(&fast, 10), 1);
        // Another one after a rest, and one back at once.
        assert_eq!(tilts(&[[0.6, 0.0]; 4], 200), 0);
        let there_and_back = [vec![[0.4, 0.0]; 20], vec![[-0.4, 0.0]; 20]].concat();
        assert_eq!(tilts(&there_and_back, 10), 0);
        assert_eq!(tilts(&there_and_back[..20], 10), 1);
        // Up and down with a little to the side is no swipe.
        assert_eq!(tilts(&[[0.1, 0.6]; 40], 10), 0);
        for apart in [10, 400] {
            assert_eq!(tilts(&[[1.0, 0.0]; 5], apart), 5);
            assert_eq!(tilts(&[[-1.0, 0.0]; 5], apart), -5);
        }
        // The next picture holds the app up in the middle of a hard one.
        let hard = hard_swipe(0.8, 200.0);
        let mut held = Tilts::default();
        let start = Instant::now();
        let go = hard.iter().enumerate().map(|(i, &by)| {
            let now = i as u64 * 8 + if i > 6 { 120 } else { 0 };
            held.take(by, start + Duration::from_millis(now)).1
        });
        assert_eq!(go.sum::<isize>(), 1);
        // Tilted in the middle of turning.
        let mut wheel = Tilts::default();
        let now = Instant::now();
        let steps = [[0.0, 1.0], [0.0, 1.0], [1.0, 0.0], [0.0, 1.0]];
        let said = steps.map(|by| wheel.take(by, now));
        assert_eq!(said, [(false, 0), (false, 0), (true, 1), (false, 0)]);
    }

    /// Fingers that get as fast as this many steps at a time, and the glide
    /// that dies down over about so many milliseconds, 8 ms apart and in the
    /// parts of a step that Windows has.
    fn hard_swipe(fastest: f32, dies: f32) -> Vec<[f32; 2]> {
        let fingers = (1..=16).map(|i| fastest * (i as f32 * 0.15).sin());
        let glide = (1..).map(|i| fastest * 0.68 * (i as f32 * -8.0 / dies).exp());
        let parts = fingers.chain(glide).map(|by| (by * 120.0).round() / 120.0);
        parts
            .take_while(|by| *by > 0.0)
            .map(|by| [by, 0.0])
            .collect()
    }

    #[test]
    fn quick_swipes_into_the_glide_of_the_one_before_all_count() {
        for fastest in [0.15, 0.4, 1.3] {
            for dies in [100.0, 200.0, 450.0] {
                let one = hard_swipe(fastest, dies);
                assert_eq!(tilts(&one, 8), 1, "{fastest} {dies}");
                // Some parts say more than others, as they come unevenly.
                let uneven = one.iter().enumerate();
                let uneven = uneven.map(|(i, by)| [by[0] * [1.3, 0.8, 1.0, 0.7][i % 4], 0.0]);
                assert_eq!(tilts(&uneven.collect::<Vec<_>>(), 8), 1, "{fastest} {dies}");
                for glides in [10, 30, 60] {
                    let quick = &one[..one.len().min(16 + glides)];
                    let three = [quick, quick, &one].concat();
                    assert_eq!(tilts(&three, 8), 3, "{fastest} {dies} {glides}");
                }
            }
        }
    }

    #[test]
    fn a_wheel_that_comes_in_parts_goes_on_by_each_whole_step() {
        let turned = |parts: &[f32]| -> Vec<isize> {
            let mut wheel = Turned::default();
            parts.iter().map(|by| wheel.take(*by)).collect()
        };
        assert_eq!(turned(&[0.4, 0.4, 0.4, 0.4]), [0, 0, 1, 0]);
        assert_eq!(turned(&[1.0, 3.2, -1.0]), [1, 3, -1]);
        assert_eq!(turned(&[0.9, -0.2, -0.7, -0.2]), [0, 0, 0, -1]);
    }

    #[cfg(windows)]
    #[test]
    fn a_finger_that_windows_takes_away_is_told_of() {
        let (tell, told) = std::sync::mpsc::channel();
        let class = windows::core::w!("STATIC");
        // SAFETY: a window that is never seen, and messages with no more than
        // numbers in them.
        let length = unsafe {
            let style = WINDOW_STYLE::default();
            let window = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                windows::core::w!("fingers"),
                style,
                0,
                0,
                9,
                9,
                None,
                None,
                None,
                None,
            );
            let window = window.unwrap();
            watch(window, move |finger| tell.send(finger).unwrap());
            for message in [WM_POINTERUPDATE, WM_POINTERCAPTURECHANGED] {
                let about = Some(WPARAM(0x1_0007));
                SendMessageW(window, message, about, None);
            }
            // The window's own work goes on.
            let length = GetWindowTextLengthW(window);
            DestroyWindow(window).unwrap();
            length
        };
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [7]);
        assert_eq!(length, 7);
    }

    #[test]
    fn fingers_that_started_to_zoom_go_on_until_they_are_lifted() {
        let mut climb = Climb::default();
        assert_eq!(climb.take([1.0, 4.0], Started, true), None);
        assert_eq!(climb.take([0.0, 8.0], Moved, true), Some(12.0));
        assert_eq!(climb.take([30.0, 5.0], Moved, false), Some(5.0));
        // The next time they move the picture, which is larger now.
        assert_eq!(climb.take([0.0, 9.0], Started, false), None);
        assert_eq!(climb.take([0.0, 9.0], Moved, false), None);
        assert_eq!(climb.take([30.0, 9.0], Started, true), None);
        assert_eq!(climb.take([30.0, 9.0], Moved, true), None);
        // Nothing says that the last one starts.
        assert_eq!(climb.take([0.0, 20.0], Started, true), Some(20.0));
        assert_eq!(climb.take([0.0, 0.0], Ended, true), Some(0.0));
        assert_eq!(climb.take([30.0, 5.0], Moved, true), None);
    }
}
