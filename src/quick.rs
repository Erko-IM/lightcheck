//! The first look at a picture, drawn by the processor.
//!
//! What a graphics card draws with takes longer to be ready than all else about
//! a start, and a window can show what the processor puts in it long before.
//! That is what draw.wgsl makes of the picture too, so that nobody sees the one
//! take over from the other.

use crate::color::{self, CURVE, Screen, tetrahedral};
use crate::draw::{Look, Output, background, best_level, exact, reach, sent, squares, to_level};
use crate::picture::{Area, Light, Part, Picture};
use crate::unpack::does_without_copies;
use crate::view::Place;
use half::f16;
use half::slice::HalfFloatSliceExt;
use rayon::prelude::*;
use std::ops::Range;

/// Blue, green, red and a byte that means nothing, as Windows has them.
pub type Pixel = [u8; 4];

/// Lines drawn at a time, few enough for all they take to stay close at hand.
const BAND: usize = 32;

/// All of a window of this size with a picture in it. Nothing where that takes
/// more than the processor does here.
pub fn drawn(picture: &Picture, place: Place, look: &Look, size: [usize; 2]) -> Option<Vec<Pixel>> {
    let Output::Screen(screen) = &look.output else {
        return None;
    };
    let [width, height] = size;
    if look.proof.is_some() || look.warn || width * height == 0 {
        return None;
    }
    let inks = Inks::new(picture, look, screen);
    let level = best_level(picture, place.scale);
    let (m, t) = to_level(picture, level, place);
    let reach = f64::from(reach(picture, place, level));
    // Which way across the window the picture's rows lie, and its columns.
    let along = usize::from(m[0][0] == 0.0);
    let sides = place.edges();
    let on = [0, 1].map(|i| {
        let ends = [sides[i], sides[i + 2]].map(|v| (v - 0.5).ceil().clamp(0.0, size[i] as f64));
        ends[0] as usize..ends[1] as usize
    });
    let pixels = picture.level_size(level);
    let taps = |of: usize, side: usize| {
        let middle = |i: usize| (i as f64 + 0.5) * m[of][side] + t[of];
        Taps::new(on[side].clone().map(middle), reach, pixels[of])
    };
    let made = Made {
        picture,
        level,
        width: pixels[0],
        across: taps(0, along),
        down: taps(1, 1 - along),
    };
    let first = on.each_ref().map(|on| on.start);
    let [r, g, b] = background(look).map(|v| whole(v as f32));
    let behind = [b, g, r, 255];
    // Each thread is the first to touch what it draws in, as handing out this much
    // memory takes Windows a while.
    let mut all = vec![[0; 4]; width * height];
    if along == 0 {
        let rows = all.par_chunks_mut(width * BAND).enumerate();
        rows.for_each_init(Room::default, |room, (i, rows)| {
            rows.fill(behind);
            let within = |y: usize| y.clamp(on[1].start, on[1].end);
            let (top, end) = (within(i * BAND), within(i * BAND + rows.len() / width));
            made.ready(top - first[1]..end - first[1], room);
            for y in top..end {
                let to = &mut rows[(y - i * BAND) * width..][on[0].clone()];
                let light = made.line(y - first[1], room);
                inks.line(light, [first[0], y], false, to);
            }
        });
        return Some(all);
    }
    let long = on[1].len();
    if long == 0 || on[0].is_empty() {
        all.fill(behind);
        return Some(all);
    }
    let mut turned = vec![[0; 4]; long * on[0].len()];
    let columns = turned.par_chunks_mut(long * BAND).enumerate();
    columns.for_each_init(Room::default, |room, (i, columns)| {
        let left = i * BAND;
        made.ready(left..left + columns.len() / long, room);
        for (x, to) in (left..).zip(columns.chunks_exact_mut(long)) {
            let light = made.line(x, room);
            inks.line(light, [first[0] + x, first[1]], true, to);
        }
    });
    let rows = all.par_chunks_exact_mut(width).enumerate();
    rows.for_each(|(y, row)| {
        row.fill(behind);
        if on[1].contains(&y) {
            let from = turned[y - first[1]..].iter().step_by(long);
            for (to, from) in row[on[0].clone()].iter_mut().zip(from) {
                *to = *from;
            }
        }
    });
    Some(all)
}

/// Fills what of a rectangle is in the window with a colour, by its light in
/// sRGB.
pub fn fill(all: &mut [Pixel], width: usize, look: &Look, sides: [f32; 4], light: [f64; 3]) {
    let Output::Screen(screen) = &look.output else {
        return;
    };
    let [r, g, b] = sent(screen, light).map(whole);
    let [left, top, right, bottom] = sides.map(|v| v as usize);
    let rows = all.chunks_exact_mut(width).take(bottom).skip(top);
    rows.for_each(|row| row[left.min(width)..right.min(width)].fill([b, g, r, 255]));
}

/// How much of which pixels of a line goes into each of the screen's, by the
/// weights of draw.wgsl.
struct Taps {
    each: Vec<Tap>,
    /// As many for each, the last of which may be 0.
    weights: Vec<f32>,
    count: usize,
    /// Nothing is filtered.
    plain: bool,
    last: usize,
    /// How far they reach past either end of the line.
    past: usize,
}

struct Tap {
    /// The first of them, before the line begins if below 0.
    first: isize,
    /// Those the pixel lies between, whose light the result doesn't go past.
    near: Range<usize>,
}

fn weight(distance: f64) -> f64 {
    let x = distance.abs();
    if x < 1.0 {
        (1.5 * x - 2.5) * x * x + 1.0
    } else if x < 2.0 {
        ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0
    } else {
        0.0
    }
}

impl Taps {
    fn new(middles: impl Iterator<Item = f64>, reach: f64, side: usize) -> Taps {
        let last = side - 1;
        let (plain, stretch) = (reach == 0.0, reach.max(1.0));
        let count = if plain {
            1
        } else {
            (4.0 * stretch).floor() as usize + 1
        };
        let mut weights = Vec::new();
        let mut tap = |at: f64| {
            if plain {
                weights.push(1.0);
                return Tap {
                    first: at.floor().clamp(0.0, last as f64) as isize,
                    near: 0..1,
                };
            }
            let middle = at - 0.5;
            let first = (middle - 2.0 * stretch).ceil() as isize;
            let these = first..first + count as isize;
            let away = |i: isize| (i as f64 - middle) / stretch;
            let all: f64 = these.clone().map(|i| weight(away(i))).sum();
            weights.extend(these.clone().map(|i| (weight(away(i)) / all) as f32));
            let near = |i: &isize| away(*i).abs() < 1.0;
            let near_first = these.clone().find(near).unwrap_or(first);
            let near_count = (near_first..these.end).take_while(near).count();
            let near_first = (near_first - first) as usize;
            Tap {
                first,
                near: near_first..near_first + near_count,
            }
        };
        let each: Vec<Tap> = middles.map(&mut tap).collect();
        let past = each.iter().map(|tap| {
            let end = tap.first + count as isize;
            (-tap.first).max(end - side as isize).max(0) as usize
        });
        Taps {
            past: past.max().unwrap_or(0),
            each,
            weights,
            count,
            plain,
            last,
        }
    }

    /// With the weights of each.
    fn iter(&self) -> impl Iterator<Item = (&Tap, &[f32])> {
        self.each.iter().zip(self.weights.chunks_exact(self.count))
    }

    /// Which lines these of the screen's are made of.
    fn needs(&self, lines: Range<usize>) -> Range<usize> {
        let lines = &self.each[lines];
        let within = |i: isize| i.clamp(0, self.last as isize) as usize;
        let first = lines.iter().map(|tap| within(tap.first)).min();
        let end = |tap: &Tap| within(tap.first + self.count as isize - 1) + 1;
        let end = lines.iter().map(end).max();
        first.unwrap_or(0)..end.unwrap_or(0)
    }
}

type Color = [f32; 4];

/// What a thread works in.
#[derive(Default)]
struct Room {
    /// A row as it is filtered, with its ends repeated.
    row: Vec<Color>,
    /// Rows that are filtered across, and which.
    strips: Vec<Color>,
    held: Range<usize>,
    line: Vec<Color>,
    low: Vec<Color>,
    high: Vec<Color>,
}

/// A copy of a picture on its way to the screen's size.
struct Made<'a> {
    picture: &'a Picture,
    level: usize,
    width: usize,
    across: Taps,
    down: Taps,
}

impl Made<'_> {
    /// Filters the rows that these lines take across.
    fn ready(&self, lines: Range<usize>, room: &mut Room) {
        let (long, needs) = (self.across.each.len(), self.down.needs(lines));
        room.strips.resize(needs.len() * long, [0.0; 4]);
        room.held = needs.clone();
        if long == 0 {
            return;
        }
        let past = self.across.past;
        room.row.resize(self.width + 2 * past, [0.0; 4]);
        for (y, to) in needs.zip(room.strips.chunks_exact_mut(long)) {
            let inner = past..past + self.width;
            self.row(y, &mut room.row[inner.clone()]);
            let ends = [room.row[inner.start], room.row[inner.end - 1]];
            room.row[..inner.start].fill(ends[0]);
            room.row[inner.end..].fill(ends[1]);
            // Going by how many there are makes for loops of a length that is
            // known, which take half the time.
            match self.across.count {
                1 => across::<1>(&self.across, &room.row, to),
                5 => across::<5>(&self.across, &room.row, to),
                6 => across::<6>(&self.across, &room.row, to),
                7 => across::<7>(&self.across, &room.row, to),
                8 => across::<8>(&self.across, &room.row, to),
                9 => across::<9>(&self.across, &room.row, to),
                _ => {
                    for (to, (tap, weights)) in to.iter_mut().zip(self.across.iter()) {
                        let from = &room.row[(tap.first + past as isize) as usize..];
                        *to = averaged(&from[..weights.len()], weights, &tap.near);
                    }
                }
            }
        }
    }

    /// One of the lines made ready, filtered down.
    fn line<'r>(&self, line: usize, room: &'r mut Room) -> &'r [Color] {
        let (long, tap) = (self.across.each.len(), &self.down.each[line]);
        let strip = |i: usize| {
            let y = (tap.first + i as isize).clamp(0, self.down.last as isize) as usize;
            &room.strips[(y - room.held.start) * long..][..long]
        };
        if self.down.plain {
            return strip(0);
        }
        room.line.clear();
        room.line.resize(long, [0.0; 4]);
        let count = self.down.count;
        let weights = &self.down.weights[line * count..][..count];
        for (i, weight) in weights.iter().enumerate() {
            for (to, from) in room.line.iter_mut().zip(strip(i)) {
                for c in 0..4 {
                    to[c] += from[c] * weight;
                }
            }
        }
        let mut near = tap.near.clone().map(strip);
        let first = near.next().unwrap_or(&[]);
        room.low.clear();
        room.low.extend_from_slice(first);
        room.high.clear();
        room.high.extend_from_slice(first);
        for strip in near {
            let ends = room.low.iter_mut().zip(&mut room.high);
            for ((low, high), from) in ends.zip(strip) {
                for c in 0..4 {
                    low[c] = low[c].min(from[c]);
                    high[c] = high[c].max(from[c]);
                }
            }
        }
        for (to, (low, high)) in room.line.iter_mut().zip(room.low.iter().zip(&room.high)) {
            for c in 0..4 {
                to[c] = to[c].max(low[c]).min(high[c]);
            }
        }
        &room.line
    }

    /// Row `y` of the copy, which is made here where nobody has made it yet.
    fn row(&self, y: usize, to: &mut [Color]) {
        let picture = self.picture;
        if self.level == 0 {
            return picture.row(0, y, to);
        }
        if !does_without_copies(picture) {
            let area = Area {
                x: 0,
                y,
                w: self.width,
                h: 1,
            };
            if let Part::Half(light, _) = picture.part(self.level, area) {
                bytemuck::cast_slice::<Light, f16>(&light)
                    .convert_to_f32_slice(bytemuck::cast_slice_mut(to));
            }
            return;
        }
        // One missing at the end has the last one in its place, at each halving
        // the last of what that made.
        let (level, [w, h]) = (self.level, picture.size);
        let place = |i: usize, part: usize, side: usize| {
            (0..level)
                .rev()
                .fold(i, |at, n| (at * 2 + (part >> n & 1)).min((side - 1) >> n))
        };
        let each = 1 << level;
        to.fill([0.0; 4]);
        for part in 0..each {
            let y = place(y, part, h);
            let whole = w >> level;
            picture.add_up(y, each, &mut to[..whole]);
            for (x, to) in to.iter_mut().enumerate().skip(whole) {
                for part in 0..each {
                    let mut from = [[0.0; 4]];
                    picture.row(place(x, part, w), y, &mut from);
                    for c in 0..4 {
                        to[c] += from[0][c];
                    }
                }
            }
        }
        let share = 1.0 / (each * each) as f32;
        for to in to.as_flattened_mut() {
            *to *= share;
        }
    }
}

/// Filters a row, of which each of the screen's pixels takes `N`.
fn across<const N: usize>(taps: &Taps, row: &[Color], to: &mut [Color]) {
    let (weights, _) = taps.weights.as_chunks::<N>();
    for ((to, tap), weights) in to.iter_mut().zip(&taps.each).zip(weights) {
        let from = &row[(tap.first + taps.past as isize) as usize..];
        *to = match from.first_chunk::<N>() {
            Some(from) if N > 1 => averaged(from, weights, &tap.near),
            _ => from[0],
        };
    }
}

#[inline(always)]
fn averaged(from: &[Color], weights: &[f32], near: &Range<usize>) -> Color {
    let mut sum = [0.0; 4];
    for (from, weight) in from.iter().zip(weights) {
        for c in 0..4 {
            sum[c] += from[c] * weight;
        }
    }
    let near = &from[near.clone()];
    let (mut low, mut high) = (near[0], near[0]);
    for from in &near[1..] {
        for c in 0..4 {
            low[c] = low[c].min(from[c]);
            high[c] = high[c].max(from[c]);
        }
    }
    for c in 0..4 {
        sum[c] = sum[c].max(low[c]).min(high[c]);
    }
    sum
}

/// Pixels that go through each step of `Inks` together, for the processor to do
/// several at once.
const FEW: usize = 16;

/// From a picture's light to what the screen is sent.
struct Inks<'a> {
    to_screen: [[f32; 3]; 3],
    peak: f32,
    /// The light behind the picture, and that of the squares seen through it.
    behind: [f32; 2],
    step: f32,
    /// The screen's curves: a value, and how much further the next one is.
    curves: [Box<[[f32; 2]; CURVE]>; 3],
    cube: Option<&'a Vec<Color>>,
}

impl Inks<'_> {
    fn new<'a>(picture: &Picture, look: &Look, screen: &'a Screen) -> Inks<'a> {
        let to_screen = color::multiply(&screen.from_xyz, &picture.source.to_xyz);
        let levels = look.levels.filter(|_| !exact(picture, look));
        let curves = [0, 1, 2].map(|c| {
            let mut curve = Box::new([[0.0; 2]; CURVE]);
            for (i, to) in curve.iter_mut().enumerate() {
                let next = screen.curve[(i + 1).min(CURVE - 1)][c];
                *to = [screen.curve[i][c], next - screen.curve[i][c]];
            }
            curve
        });
        Inks {
            to_screen: to_screen.map(|row| row.map(|v| v as f32)),
            peak: picture.peak,
            behind: [look.behind, squares(look.behind)],
            step: levels.map_or(0.0, |levels| 1.0 / (levels - 1) as f32),
            curves,
            cube: screen.cube.as_ref(),
        }
    }

    /// Pixels in a line, the first of which is here on the screen, and the next
    /// one to the right of it or below.
    fn line(&self, light: &[Color], [x, y]: [usize; 2], down: bool, to: &mut [Pixel]) {
        let mut few = [[0.0; 4]; FEW];
        for (i, (to, light)) in to.chunks_mut(FEW).zip(light.chunks(FEW)).enumerate() {
            few[..light.len()].copy_from_slice(light);
            let past = i * FEW;
            let at = if down { [x, y + past] } else { [x + past, y] };
            let made = self.few(&few, at, down);
            to.copy_from_slice(&made[..to.len()]);
        }
    }

    fn few(&self, light: &[Color; FEW], [x, y]: [usize; 2], down: bool) -> [Pixel; FEW] {
        let (right, below) = if down { (0, 1) } else { (1, 0) };
        let mut light = *light;
        if light.iter().any(|pixel| pixel[3] < 1.0) {
            for (i, pixel) in light.iter_mut().enumerate() {
                let square = ((x + i * right) / 12 + (y + i * below) / 12) & 1;
                let behind = self.behind[square] * (1.0 - pixel[3].clamp(0.0, 1.0));
                (0..3).for_each(|c| pixel[c] += behind);
            }
        }
        let mut sent = [[0f32; FEW]; 3];
        for (to, m) in sent.iter_mut().zip(&self.to_screen) {
            for (to, pixel) in to.iter_mut().zip(&light) {
                *to = m[0] * pixel[0] + m[1] * pixel[1] + m[2] * pixel[2];
            }
        }
        if self.peak > 1.0 {
            each(&mut sent, |mut light| {
                color::roll_off(&mut light, self.peak);
                light
            });
        }
        for (values, curve) in sent.iter_mut().zip(&self.curves) {
            for value in values.iter_mut() {
                *value = value.clamp(0.0, 1.0).sqrt() * (CURVE - 1) as f32;
            }
            for value in values.iter_mut() {
                let low = *value as i32;
                let [this, further] = curve[low as usize % CURVE];
                *value = this + further * (*value - low as f32);
            }
        }
        if let Some(cube) = self.cube {
            each(&mut sent, |value| tetrahedral(cube, value));
        }
        if self.step > 0.0 {
            // The noise of draw.wgsl, none of which is below 0 on its way.
            let fract = |v: f32| v - (v as i32) as f32;
            let shifts = [(0.5, 0.5), (47.5, 17.5), (113.5, 71.5)];
            for (values, (more_x, more_y)) in sent.iter_mut().zip(shifts) {
                for (i, value) in values.iter_mut().enumerate() {
                    let (x, y) = ((x + i * right) as f32, (y + i * below) as f32);
                    let shifted = (x + more_x) * 0.067_110_56 + (y + more_y) * 0.005_837_15;
                    *value += (fract(52.982_918 * fract(shifted)) - 0.5) * self.step;
                }
            }
        }
        let [red, green, blue] = &sent;
        let mut made = [[255; 4]; FEW];
        for (((to, r), g), b) in made.iter_mut().zip(red).zip(green).zip(blue) {
            *to = [whole(*b), whole(*g), whole(*r), 255];
        }
        made
    }
}

/// Changes the three colours of a pixel together.
fn each(sent: &mut [[f32; FEW]; 3], change: impl Fn([f32; 3]) -> [f32; 3]) {
    let [red, green, blue] = sent;
    for ((r, g), b) in red.iter_mut().zip(green).zip(blue) {
        [*r, *g, *b] = change([*r, *g, *b]);
    }
}

/// The nearest of the values there are.
#[inline(always)]
fn whole(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0 + 0.5) as i32 as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;
    use std::sync::Arc;

    #[test]
    fn what_is_filled_ends_where_the_window_does() {
        let look = Look {
            output: Output::Screen(Arc::new(Screen::named(Named::Srgb))),
            gamut: None,
            proof: None,
            warn: false,
            levels: None,
            behind: 0.0,
        };
        let filled = |sides| {
            let mut all = vec![[0; 4]; 12];
            fill(&mut all, 4, &look, sides, [1.0, 0.5, 0.0]);
            let of = |(i, pixel): (usize, &Pixel)| {
                assert!([[0; 4], [0, 188, 255, 255]].contains(pixel), "{pixel:?}");
                (pixel[3] > 0).then_some(i)
            };
            all.iter().enumerate().filter_map(of).collect::<Vec<_>>()
        };
        assert_eq!(filled([1.0, 1.0, 3.0, 2.0]), [5, 6]);
        assert_eq!(filled([-2.0, 2.0, 9.0, 9.0]), [8, 9, 10, 11]);
        assert_eq!(filled([3.0, -5.0, 5.0, 1.0]), [3]);
        assert!(filled([-9.0, -9.0, -7.0, 0.0]).is_empty());
        assert!(filled([5.0, 0.0, 7.0, 3.0]).is_empty());
    }
}
