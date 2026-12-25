//! GIF. Each frame has up to 256 colours of its own, picked for what changes
//! in it. What doesn't change is left as it is, and so can't flicker.

use super::Plan;
use super::palette::{CLEAR, Color, Counts, KEEP, Mix, close, color, few};
use super::sheet::Sheet;
use crate::picture::Area;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use weezl::{BitOrder, encode::Encoder};

pub fn encode(sheet: &Sheet, plan: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let [w, h] = sheet.size;
    if w.max(h) > u16::MAX.into() {
        return Err("GIF can't be wider or higher than 65535 pixels".into());
    }
    let sheets: Vec<&Sheet> = sheet.frames().collect();
    let quality = usize::from(plan.quality.clamp(1, 100));
    let most = (256 * quality / 60).clamp(16, 256);
    let slack = 1.0 + (100 - quality) as f32 / 4.0;
    let way = Way::new(&sheets, most)?;

    let mut out = b"GIF89a".to_vec();
    out.extend([short(w), short(h)].concat());
    out.extend([0x70, 0, 0]);
    if sheets.len() > 1 && sheet.plays != 1 {
        // How often again after the first time, 0 being for ever.
        out.extend(b"\x21\xff\x0bNETSCAPE2.0\x03\x01");
        out.extend(short(sheet.plays.saturating_sub(1).min(0xffff) as usize));
        out.push(0);
    }
    let mut screen = Screen {
        width: w,
        wanted: vec![CLEAR; w * h],
        shown: vec![CLEAR; w * h],
    };
    let mut clock = Clock::default();
    for some in sheets.chunks(rayon::current_num_threads()) {
        let all: Vec<Vec<Color>> = some.par_iter().map(|sheet| pixels(sheet)).collect();
        let mut cuts: Vec<Cut> = all.iter().map(|now| screen.cut(now, &way, slack)).collect();
        cuts.par_iter_mut().for_each(|cut| cut.choose(most));
        for cut in &mut cuts {
            if stop.load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            screen.draw(cut, &way, slack);
        }
        let packed: Vec<Vec<u8>> = cuts.par_iter().map(Cut::packed).collect();
        for ((sheet, cut), packed) in some.iter().zip(&cuts).zip(packed) {
            let stays = clock.tick(sheet.stays.as_secs_f64());
            // The frame stays when its time is over, or goes.
            let after = if way == Way::Over { 1 } else { 2 };
            let clear = cut.clear();
            out.extend([0x21, 0xf9, 4, after << 2 | u8::from(clear.is_some())]);
            out.extend(short(stays));
            out.extend([clear.unwrap_or(0), 0]);
            out.extend(packed);
        }
    }
    out.push(b';');
    Ok(out)
}

fn short(value: usize) -> [u8; 2] {
    (value as u16).to_le_bytes()
}

/// Half see-through counts as there, and less as not.
fn pixels(sheet: &Sheet) -> Vec<Color> {
    let all = sheet.samples.bytes().par_chunks_exact(sheet.channels);
    let one = |p: &[u8]| {
        if p.get(3).is_some_and(|&alpha| alpha < 128) {
            CLEAR
        } else {
            color([p[0], p[1], p[2]])
        }
    };
    all.map(one).collect()
}

/// Times in hundredths of a second that together come out right. Less than
/// two of them is taken for ten.
#[derive(Default)]
struct Clock {
    time: f64,
    told: usize,
}

impl Clock {
    fn tick(&mut self, seconds: f64) -> usize {
        self.time += seconds * 100.0;
        let stays = (self.time.round() as usize).saturating_sub(self.told);
        let stays = stays.clamp(2, u16::MAX.into());
        self.told += stays;
        stays
    }
}

/// How a frame follows the one before.
#[derive(PartialEq)]
enum Way {
    /// Over it, only where something changes.
    Over,
    /// In its place, which is the only way a spot gets clear again. All have
    /// the same colours, so that a spot that stays the same can.
    Anew(Vec<Color>),
    /// In its place, with colours of its own, as few as it has.
    AnewFew,
}

impl Way {
    fn new(sheets: &[&Sheet], most: usize) -> Result<Way, String> {
        let clears = |two: &[&Sheet]| {
            let [before, now] = [0, 1].map(|i| two[i].samples.bytes().par_chunks_exact(4));
            let pairs = before.zip(now);
            two[0].channels == 4 && pairs.any(|(before, now)| before[3] > 127 && now[3] < 128)
        };
        if !sheets.windows(2).any(clears) {
            return Ok(Way::Over);
        }
        if sheets
            .par_iter()
            .all(|sheet| few(&pixels(sheet), 255).is_some())
        {
            return Ok(Way::AnewFew);
        }
        let counts = sheets.par_iter().map(|sheet| Counts::of(&pixels(sheet)));
        let counts = counts.reduce_with(Counts::and).ok_or("it has no frames")?;
        Ok(Way::Anew(counts.chosen(most.min(255))))
    }
}

/// What can be seen once a frame is drawn.
struct Screen {
    width: usize,
    /// The colour each spot was meant to have when it was last drawn.
    wanted: Vec<Color>,
    /// And the one it got.
    shown: Vec<Color>,
}

/// The part of a frame that is written.
struct Cut {
    area: Area,
    /// `KEEP` where there is nothing to draw.
    pixels: Vec<Color>,
    /// For how many colours.
    room: usize,
    /// Empty until they are chosen.
    palette: Vec<Color>,
    /// Whether they are all there are.
    exact: bool,
    /// Each pixel's place in the palette, one past its end for clear.
    places: Vec<u8>,
}

impl Screen {
    /// What of a frame has to be drawn over those before it.
    fn cut(&mut self, now: &[Color], way: &Way, slack: f32) -> Cut {
        if *way == Way::AnewFew {
            self.wanted.fill(CLEAR);
        }
        // If all that differs takes few colours, it is drawn exactly.
        let common = match way {
            Way::Anew(colors) => Some(colors),
            _ => None,
        };
        let mut near = if common.is_some() { slack / 2.0 } else { 0.0 };
        loop {
            let pixels = self.changed(now, near);
            let area = match way {
                Way::Anew(_) => around(now, self.width, |pixel| pixel != CLEAR),
                _ => around(&pixels, self.width, |pixel| pixel != KEEP),
            };
            let part = cropped(&pixels, self.width, area);
            let solid = part.iter().all(|&pixel| pixel < CLEAR);
            let room = if solid { 256 } else { 255 };
            let all = few(&part, room).filter(|_| common.is_none());
            if all.is_none() && near == 0.0 {
                near = slack / 2.0;
                continue;
            }
            for (wanted, &pixel) in self.wanted.iter_mut().zip(&pixels) {
                if pixel != KEEP {
                    *wanted = pixel;
                }
            }
            return Cut {
                area,
                pixels: part,
                room,
                exact: all.is_some(),
                palette: all.or(common.cloned()).unwrap_or_default(),
                places: Vec::new(),
            };
        }
    }

    /// A frame's pixels, `KEEP` where it is close to what was wanted before.
    fn changed(&self, now: &[Color], near: f32) -> Vec<Color> {
        let pairs = now.par_iter().zip(&self.wanted);
        let one = |(&now, &before): (&Color, &Color)| {
            if now == before || now.max(before) < CLEAR && close(now, before, near) {
                KEEP
            } else {
                now
            }
        };
        pairs.map(one).collect()
    }

    fn draw(&mut self, cut: &mut Cut, way: &Way, slack: f32) {
        if *way == Way::AnewFew {
            self.shown.fill(CLEAR);
        }
        let mut shown = cropped(&self.shown, self.width, cut.area);
        let mix = Mix {
            width: cut.area.w,
            pixels: &cut.pixels,
            shown: &shown,
            palette: &cut.palette,
            slack: if cut.exact { 0.0 } else { slack },
        };
        let places = mix.run();
        let clear = cut.palette.len() as u8;
        let all = places.into_iter().zip(&mut shown).zip(&cut.pixels);
        cut.places = all
            .map(|((place, shown), &pixel)| {
                if let Some(place) = place {
                    *shown = cut.palette[usize::from(place)];
                    return place;
                }
                if pixel == CLEAR {
                    *shown = CLEAR;
                }
                // Drawn anew, what stays the same has to be drawn too.
                match cut.palette.binary_search(shown) {
                    Ok(place) if *way != Way::Over => place as u8,
                    _ => clear,
                }
            })
            .collect();
        let rows = self.shown.chunks_exact_mut(self.width).skip(cut.area.y);
        for (to, from) in rows.zip(shown.chunks_exact(cut.area.w)) {
            to[cut.area.x..][..cut.area.w].copy_from_slice(from);
        }
    }
}

/// The smallest part with all pixels that count, and never nothing.
fn around(pixels: &[Color], width: usize, counts: impl Fn(Color) -> bool) -> Area {
    let (mut left, mut right, mut top, mut bottom) = (width, 0, None, 0);
    for (y, row) in pixels.chunks_exact(width).enumerate() {
        let Some(first) = row.iter().position(|&pixel| counts(pixel)) else {
            continue;
        };
        let last = row.iter().rposition(|&pixel| counts(pixel));
        left = left.min(first);
        right = right.max(last.unwrap_or(first) + 1);
        top = top.or(Some(y));
        bottom = y + 1;
    }
    let (x, w) = if right > left {
        (left, right - left)
    } else {
        (0, 1)
    };
    let y = top.unwrap_or(0);
    Area {
        x,
        y,
        w,
        h: bottom.max(y + 1) - y,
    }
}

fn cropped(pixels: &[Color], width: usize, area: Area) -> Vec<Color> {
    let rows = pixels.chunks_exact(width).skip(area.y).take(area.h);
    rows.flat_map(|row| &row[area.x..][..area.w])
        .copied()
        .collect()
}

impl Cut {
    /// Whether some of its pixels are clear, and as which value.
    fn clear(&self) -> Option<u8> {
        let clear = self.palette.len();
        (clear < 256 && self.places.contains(&(clear as u8))).then_some(clear as u8)
    }

    fn choose(&mut self, most: usize) {
        if self.palette.is_empty() {
            self.palette = Counts::of(&self.pixels).chosen(most.min(self.room));
        }
        self.palette.sort_unstable();
    }

    /// Where it goes, its colours and its pixels.
    fn packed(&self) -> Vec<u8> {
        let count = self.palette.len() + usize::from(self.clear().is_some());
        let bits = (count.max(2) - 1).ilog2() as u8 + 1;
        let mut out = vec![b','];
        let Area { x, y, w, h } = self.area;
        out.extend([x, y, w, h].map(short).concat());
        out.push(0x80 | (bits - 1));
        let start = out.len();
        out.extend(
            self.palette
                .iter()
                .flat_map(|c| c.to_be_bytes()[1..].to_vec()),
        );
        out.resize(start + (3 << bits), 0);
        let bits = bits.max(2);
        out.push(bits);
        let packed = Encoder::new(BitOrder::Lsb, bits)
            .encode(&self.places)
            .expect("every value fits its bits");
        for block in packed.chunks(255) {
            out.push(block.len() as u8);
            out.extend(block);
        }
        out.push(0);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::sheet::Samples;
    use super::*;
    use crate::color::Named;
    use crate::picture::{Full, Picture};
    use crate::read::{Ask, Input};
    use std::sync::Arc;
    use std::time::Duration;

    fn again(sheet: &Sheet) -> Picture {
        let stop = AtomicBool::new(false);
        let input = Input {
            bytes: Arc::new(encode(sheet, &Plan::new("gif"), &stop).unwrap()),
            end: "gif".into(),
        };
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &stop,
        };
        input.read(&ask).unwrap()
    }

    /// Red, green, blue and alpha of a frame's pixels.
    fn held(picture: &Picture, i: usize) -> Vec<[u8; 4]> {
        let Full::Coded(coded, _) = picture.frame(i).full() else {
            panic!("held as light")
        };
        let rows = (0..picture.size[1]).flat_map(|y| coded.raw(0, y, picture.size[0]));
        let bytes: Vec<u8> = rows.copied().collect();
        let pixel = |p: &[u8]| [p[0], p[1], p[2], p.get(3).copied().unwrap_or(255)];
        bytes.chunks_exact(coded.channels).map(pixel).collect()
    }

    fn moving(size: [usize; 2], frames: Vec<Vec<[u8; 4]>>) -> Sheet {
        let mut sheets = frames.into_iter().map(|pixels| {
            let mut sheet = Sheet::of(size, 4, Samples::Eight(pixels.concat()));
            sheet.stays = Duration::from_millis(70);
            sheet
        });
        let mut first = sheets.next().unwrap();
        first.next = sheets.collect();
        first
    }

    #[test]
    fn frames_of_few_colours_come_back_exactly() {
        // More than 256 in all, a square that moves and, in the second round,
        // leaves nothing behind.
        for back in [[9, 9, 9, 255], [0, 0, 0, 0]] {
            let frame = |i: usize| -> Vec<[u8; 4]> {
                let spot = move |x: usize, y: usize| {
                    if (i..i + 20).contains(&x) && y > 10 {
                        [x as u8 * 6, y as u8 / 3, i as u8 * 40, 255]
                    } else {
                        back
                    }
                };
                (0..30)
                    .flat_map(|y| (0..40).map(move |x| spot(x, y)))
                    .collect()
            };
            let frames: Vec<_> = [0, 1, 1, 6, 3].map(frame).to_vec();
            let picture = again(&moving([40, 30], frames.clone()));
            assert_eq!(picture.frames(), 5);
            for (i, frame) in frames.iter().enumerate() {
                assert!(held(&picture, i) == *frame, "{i}");
            }
            assert_eq!(picture.next[2].stays, Duration::from_millis(70));
        }
    }

    #[test]
    fn what_stands_still_stays_the_same() {
        // A photo's worth of colours with a spot that moves, on a ground that
        // is there and on one that isn't.
        for clear in [false, true] {
            let frame = |i: usize| -> Vec<[u8; 4]> {
                let spot = move |x: usize, y: usize| match (x, y) {
                    _ if x / 10 == i && y < 9 => [250, 0, 9, 255],
                    (_, 0..9) if clear => [0; 4],
                    _ => [x as u8 * 2, y as u8 * 3, (x * y / 40) as u8, 255],
                };
                (0..80)
                    .flat_map(|y| (0..120).map(move |x| spot(x, y)))
                    .collect()
            };
            let picture = again(&moving([120, 80], (0..4).map(frame).collect()));
            let first = held(&picture, 0);
            for i in 1..4 {
                let (now, wanted) = (held(&picture, i), frame(i));
                assert!(now[9 * 120..] == first[9 * 120..], "{clear} {i}");
                assert_eq!(now[i * 10][3], 255);
                assert!(now[i * 10][0] > 200 && now[i * 10][1] < 60);
                let there = |p: &[u8; 4]| p[3] > 0;
                assert!(now.iter().map(there).eq(wanted.iter().map(there)));
            }
        }
    }

    #[test]
    fn times_add_up() {
        let mut clock = Clock::default();
        let told: usize = (0..300).map(|_| clock.tick(1.0 / 30.0)).sum();
        assert_eq!(told, 1000);
        assert_eq!(clock.tick(0.0), 2);
        assert_eq!(clock.tick(2000.0), 65535);
    }
}
