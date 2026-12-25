//! What a Bayer sensor counted, one colour a pixel, and what makes light of
//! it.

use super::super::{Error, broken};
use super::afar::{Afar, Spot};
use super::bayer::{EDGE, Tile};
use super::counts::{Levels, Spread};
use super::lens::Lens;
use super::tone::{balance, daylight, even, first};
use flashraw::{FlashRaw, FrameInfo, RawFrame, RawPixelData, Rect};
use rayon::prelude::*;

pub struct Mosaic<'a, T> {
    counts: &'a [T],
    /// How many whole numbers there are to a count.
    fine: f32,
    width: usize,
    /// The part that light fell on, and the part that is the picture.
    active: Rect,
    crop: Rect,
    pub lens: Lens,
    /// Where red is, as the parity of x and y.
    red: [usize; 2],
    levels: Levels,
    /// What each colour is multiplied by for greys to be grey, and whether
    /// that is what the file says.
    pub balance: [f32; 3],
    pub said: bool,
    /// What a count above black is worth at each place in the pattern, in
    /// balance and with white as 1.
    worth: [[f32; 2]; 2],
    /// The colour the sensor is full of first.
    first: usize,
    /// How much light it has counted then, in balance.
    pub full: f32,
    spread: Spread,
}

/// The part of a sensor's picture that light fell on, and the part of that
/// which is the photo.
pub fn areas(info: &FrameInfo, whole: Rect) -> [Rect; 2] {
    let active = info.active_area.intersect(&whole).unwrap_or(whole);
    [active, info.crop.intersect(&active).unwrap_or(active)]
}

const PLACES: [[usize; 2]; 4] = [[0, 0], [1, 0], [0, 1], [1, 1]];

impl<'a, T: Copy + Into<f32> + Sync> Mosaic<'a, T> {
    pub fn new(
        raw: &FlashRaw,
        info: &FrameInfo,
        frame: &RawFrame,
        counts: &'a [T],
        fine: f32,
    ) -> Result<Mosaic<'a, T>, Error> {
        let [active, crop] = areas(info, Rect::full(frame.width, frame.height));
        let cfa = info.cfa.ok_or(Error::Unknown)?;
        let width = frame.width as usize;
        if counts.len() < width * frame.height as usize || crop.width < 4 || crop.height < 4 {
            return Err(broken("it has too few pixels"));
        }
        let red = PLACES
            .into_iter()
            .find(|&[x, y]| cfa.color_at(x, y) as u8 == 0)
            .ok_or(Error::Unknown)?;
        let said = balance(info);
        let mut mosaic = Mosaic {
            counts,
            fine,
            width,
            active,
            crop,
            lens: Lens::new(raw, active, crop),
            red,
            levels: Levels {
                black: [[0.0; 2]; 2],
                white: [1.0; 3],
            },
            balance: [1.0; 3],
            said: said.is_some(),
            worth: [[1.0; 2]; 2],
            first: 1,
            full: 1.0,
            spread: Spread::default(),
        };
        mosaic.spread = mosaic.count();
        if matches!(frame.data, RawPixelData::U16(_)) {
            let level = &frame.black_level;
            let [rows, columns] = [level.rows, level.cols].map(|n| n.max(1) as usize);
            for [x, y] in PLACES {
                let black = level.values.get(y % rows * columns + x % columns);
                mosaic.levels.black[y][x] = black.copied().unwrap_or(0.0);
            }
            mosaic.levels.white = [0, 1, 2].map(|color| frame.white_level.at(color) as f32);
            mosaic.spread.correct(&mut mosaic.levels);
        }
        mosaic.weigh(said.unwrap_or(daylight(info)));
        if said.is_none() {
            mosaic.weigh(mosaic.likely());
        }
        Ok(mosaic)
    }

    fn count(&self) -> Spread {
        let area = self.active;
        let rows = (area.y as usize..area.bottom() as usize).into_par_iter();
        let row = |y: usize| {
            let row = &self.counts[y * self.width..][area.x as usize..area.right() as usize];
            (row, [0, 1].map(|x| self.color(area.x as usize + x, y)))
        };
        Spread::new(rows.map(row), self.fine)
    }

    /// Has greys be grey in this balance.
    pub fn weigh(&mut self, balance: [f32; 3]) {
        self.balance = balance;
        self.first = first(&balance);
        for [x, y] in PLACES {
            let color = self.color(x, y);
            let light = self.levels.white[color] - self.levels.black[y][x];
            let light = light.max(1.0 / self.fine);
            self.worth[y][x] = balance[color] / light;
        }
        let [x, y] = PLACES
            .into_iter()
            .find(|&[x, y]| self.color(x, y) == self.first)
            .unwrap_or_default();
        let (black, worth, fine) = (self.levels.black[y][x], self.worth[y][x], self.fine);
        let light = |count: f32| (count / fine - black) * worth;
        let count = |light: f32| (light / worth + black) * fine;
        let pile = self.spread.pile(self.first, light, count);
        self.full = pile.unwrap_or(1.0);
    }

    /// The balance of a photo whose file says none: halfway between daylight,
    /// which it is in now, and all of the photo being grey on average.
    fn likely(&self) -> [f32; 3] {
        let size = self.size();
        let afar = Afar::new(Afar::size(size), size, |area| self.spot(&self.lens, area));
        let mut sum = [0f32; 3];
        for spot in afar.spots.iter().filter(|spot| !spot.burnt) {
            for (sum, v) in sum.iter_mut().zip(spot.light) {
                *sum += v.max(0.0);
            }
        }
        if sum.iter().any(|v| *v <= 0.0) {
            return self.balance;
        }
        let gray = even([0, 1, 2].map(|c| self.balance[c] * sum[1] / sum[c]));
        // No light has a sensor count all three alike, only a camera that has
        // balanced its counts itself.
        if gray.iter().all(|v| *v < 1.25) {
            return gray;
        }
        even([0, 1, 2].map(|c| self.balance[c] * (sum[1] / sum[c]).sqrt()))
    }

    pub fn size(&self) -> [usize; 2] {
        [self.crop.width as usize, self.crop.height as usize]
    }

    /// Red, green or blue, as 0, 1 or 2.
    fn color(&self, x: usize, y: usize) -> usize {
        usize::from(x % 2 != self.red[0]) + usize::from(y % 2 != self.red[1])
    }

    /// All the pixels in part of the picture as one, in balance, by what the
    /// lens is taken to have done.
    pub fn spot(&self, lens: &Lens, area: [usize; 4]) -> Spot {
        let ([x, y, w, h], gain) = lens.moved(area);
        let [x, y] = [x + self.crop.x as usize, y + self.crop.y as usize];
        let (mut sum, mut count) = ([0f32; 3], [0f32; 3]);
        let mut burnt = false;
        for y in y..y + h {
            let row = &self.counts[y * self.width + x..][..w];
            for i in 0..2.min(w) {
                let (mut all, mut most, mut n) = (0f32, 0f32, 0f32);
                for v in row[i..].iter().step_by(2) {
                    let v = (*v).into();
                    all += v;
                    most = most.max(v);
                    n += 1.0;
                }
                let color = self.color(x + i, y);
                let place = (y % 2, (x + i) % 2);
                let [black, worth] = [self.levels.black, self.worth].map(|v| v[place.0][place.1]);
                sum[color] += (all - n * black) * worth;
                count[color] += n;
                burnt |= color == self.first && (most - black) * worth > 0.97 * self.full;
            }
        }
        Spot {
            light: [0, 1, 2].map(|i| sum[i] / count[i].max(1.0) * gain),
            burnt,
            strong: false,
        }
    }

    /// The colours of part of the picture, and how much brighter each pixel
    /// is to be.
    pub fn tile(&self, tile: &mut Tile, at: [usize; 2], size: [usize; 2], out: &mut [Pixel]) {
        let bent = self.lens.moves().then(|| self.lens.tile(at, size));
        let (start, area) = match &bent {
            Some(bent) => bent.area(),
            None => (at.map(|v| v as isize), size),
        };
        tile.fit(area[0] + 2 * EDGE, area[1] + 2 * EDGE);
        let edge = EDGE as isize;
        let width = tile.width;
        for (i, row) in tile.counted.chunks_exact_mut(width).enumerate() {
            self.balanced([start[0] - edge, start[1] - edge + i as isize], row);
        }
        let first = [
            start[0] - edge + self.crop.x as isize,
            start[1] - edge + self.crop.y as isize,
        ];
        tile.fill([0, 1].map(|i| (self.red[i] as isize + first[i]).rem_euclid(2) as usize));
        let planes = [&tile.red, &tile.green, &tile.blue].map(|p| &p[EDGE * width + EDGE..]);
        for (y, out) in out.chunks_exact_mut(size[0]).enumerate() {
            if let Some(bent) = &bent {
                bent.row(planes, width, start, area, y, out);
                continue;
            }
            let [r, g, b] = planes.map(|plane| &plane[y * width..][..size[0]]);
            for (i, out) in out.iter_mut().enumerate() {
                *out = ([r[i], g[i], b[i]], 1.0);
            }
        }
    }

    /// Counts in balance, from a place in the picture on. Past its edge the
    /// sensor's picture goes on mirrored, which keeps the pattern.
    fn balanced(&self, [x, y]: [isize; 2], out: &mut [f32]) {
        let mirrored = |at: isize, start: u32, end: u32| {
            let (start, last) = (start as isize, end as isize - 1);
            let at = if at < start { 2 * start - at } else { at };
            let at = if at > last { 2 * last - at } else { at };
            at.clamp(start, last) as usize
        };
        let area = &self.active;
        let y = mirrored(y + self.crop.y as isize, area.y, area.bottom());
        let row = &self.counts[y * self.width..][..self.width];
        let (black, worth) = (self.levels.black[y % 2], self.worth[y % 2]);
        let first = x + self.crop.x as isize;
        let inside =
            first >= area.x as isize && first + out.len() as isize <= area.right() as isize;
        if inside {
            let first = first as usize;
            let [black, worth] = [black, worth].map(|v| [v[first % 2], v[1 - first % 2]]);
            for (i, (out, count)) in out.iter_mut().zip(&row[first..]).enumerate() {
                *out = ((*count).into() - black[i % 2]) * worth[i % 2];
            }
        } else {
            for (i, out) in out.iter_mut().enumerate() {
                let x = mirrored(first + i as isize, area.x, area.right());
                *out = (row[x].into() - black[x % 2]) * worth[x % 2];
            }
        }
    }
}

/// A colour in balance, and how much more light there should have been.
pub type Pixel = ([f32; 3], f32);
