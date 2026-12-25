//! What a photo's counts say of its sensor: how dark its dark is and how much
//! light it holds. A camera nobody has measured says it in no other way.

use rayon::prelude::*;

const COUNTS: usize = 1 << 16;

/// How many pixels there are of each count, of red, green and blue.
#[derive(Default)]
pub struct Spread(Vec<[u32; 3]>);

/// What a sensor counts without light, by the place in its pattern, and when
/// it is full, by colour.
pub struct Levels {
    pub black: [[f32; 2]; 2],
    pub white: [f32; 3],
}

impl Spread {
    /// Of rows, each with the two colours that take turns in it. `fine` is
    /// how many whole numbers there are to a count.
    pub fn new<'a, T: Copy + Into<f32> + Sync + 'a>(
        rows: impl IndexedParallelIterator<Item = (&'a [T], [usize; 2])>,
        fine: f32,
    ) -> Spread {
        let empty = || vec![[0u32; 3]; COUNTS];
        let all = rows
            .with_min_len(256)
            .fold(empty, |mut all, (row, colors)| {
                let mut add = |count: &T, color: usize| {
                    all[(((*count).into() * fine) as usize).min(COUNTS - 1)][color] += 1;
                };
                let (pairs, last) = row.as_chunks::<2>();
                for [a, b] in pairs {
                    add(a, colors[0]);
                    add(b, colors[1]);
                }
                last.iter().for_each(|count| add(count, colors[0]));
                all
            })
            .reduce(empty, |mut a, b| {
                let both = a.as_flattened_mut().iter_mut().zip(b.as_flattened());
                both.for_each(|(a, b)| *a += b);
                a
            });
        Spread(all)
    }

    /// Of a colour's pixels, how many counted from this to below that.
    fn between(&self, color: usize, from: usize, to: usize) -> u64 {
        let to = to.min(COUNTS);
        let counts = &self.0[from.min(to)..to];
        counts.iter().map(|n| u64::from(n[color])).sum()
    }

    /// The count that no more than this part of a colour's pixels is below.
    fn below(&self, color: usize, part: f64) -> f32 {
        let mut left = (self.between(color, 0, COUNTS) as f64 * part) as u64;
        let at = self.0.iter().position(|n| {
            let n = u64::from(n[color]);
            let found = n > left;
            left = left.saturating_sub(n);
            found
        });
        at.unwrap_or(0) as f32
    }

    /// Levels by the counts themselves, where those that are said can't be
    /// right.
    pub fn correct(&self, levels: &mut Levels) {
        let said = levels.white.iter().copied().fold(1.0, f32::max);
        let most = self.0.iter().rposition(|n| *n != [0; 3]).unwrap_or(0);
        if (0..3).any(|c| self.below(c, 0.99) > said * 1.5) {
            // Counts of more bits than was thought.
            levels.white = [((most + 1).next_power_of_two() - 1) as f32; 3];
        } else if (0..3).any(|c| self.below(c, 0.9999) == most as f32) && (most as f32) < said * 0.6
        {
            // Full long before, with many pixels at the very same count.
            levels.white = [most as f32; 3];
        }
        let white = levels.white.iter().copied().fold(1.0, f32::max);
        let dark = [0, 1, 2].map(|c| self.below(c, 1e-4));
        let least = dark.iter().copied().fold(f32::MAX, f32::min);
        let highest = dark.iter().copied().fold(0.0, f32::max);
        // Colours get different shares of any light. Where all three begin at
        // about the same count, that is what there is without light.
        let same = highest < least * 1.25;
        if levels.black == [[0.0; 2]; 2] && same && least > white * 0.01 && highest < white * 0.125
        {
            levels.black = [[least; 2]; 2];
        }
    }

    /// Where the counts of a colour pile up, which is as much as the sensor
    /// holds: often less than the file says. `light` makes light of a count,
    /// and `count` a count of light.
    pub fn pile(
        &self,
        color: usize,
        light: impl Fn(f32) -> f32,
        count: impl Fn(f32) -> f32,
    ) -> Option<f32> {
        let place = |light: f32| (count(light).max(0.0) as usize).min(COUNTS);
        let of = |from: f32, to: f32| self.between(color, place(from), place(to));
        let highest = (place(0.85)..COUNTS).max_by_key(|i| self.0[*i][color])?;
        let peak = light(highest as f32);
        let pile = of(peak * 0.995, peak * 1.005);
        let above = of(peak * 1.01, f32::MAX);
        let below = of(peak * 0.97, peak * 0.985);
        (pile >= 50 && above * 10 < pile && below * 8 < pile * 3).then_some(peak * 0.995)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A photo's counts: `light` of each colour from `black` on, `full` at
    /// most.
    fn spread(black: u16, full: u16, light: [f32; 3]) -> Spread {
        let row = |colors: [usize; 2]| -> (Vec<u16>, [usize; 2]) {
            let count = |i: usize| {
                // The brightest is alone, unless it is as much as there can be.
                let part = if i < 39_998 { i / 2 } else { 21_000 } as f32 / 20_000.0;
                let counted = f32::from(black) + part.powi(3) * light[colors[i % 2]];
                counted.min(f32::from(full)) as u16
            };
            ((0..40_000).map(count).collect(), colors)
        };
        let rows = [row([0, 1]), row([1, 2])];
        Spread::new(
            rows.par_iter().map(|(row, colors)| (&row[..], *colors)),
            1.0,
        )
    }

    fn corrected(spread: &Spread, black: f32, white: f32) -> [f32; 2] {
        let mut levels = Levels {
            black: [[black; 2]; 2],
            white: [white; 3],
        };
        spread.correct(&mut levels);
        [levels.black[1][0], levels.white[2]]
    }

    #[test]
    fn levels_come_from_the_counts_only_where_they_must() {
        let light = [900.0, 2000.0, 1400.0];
        // Right already, whether there is something to subtract or not.
        assert_eq!(
            corrected(&spread(256, 4095, light), 256.0, 4095.0),
            [256.0, 4095.0]
        );
        assert_eq!(
            corrected(&spread(0, 4095, light), 0.0, 4095.0),
            [0.0, 4095.0]
        );
        // Nobody said that it counts 256 without light.
        assert_eq!(
            corrected(&spread(256, 4095, light), 0.0, 4095.0),
            [256.0, 4095.0]
        );
        // Said to have 16 bits, but full at the most 14 hold.
        let bright = light.map(|v| v * 20.0);
        assert_eq!(
            corrected(&spread(800, 16376, bright), 0.0, 65535.0),
            [800.0, 16376.0]
        );
        // Said to have 12 bits, and counting far beyond.
        assert_eq!(
            corrected(&spread(3200, 65504, bright), 0.0, 4095.0),
            [3200.0, 65535.0]
        );
        // Fog: nothing is dark in it, and each colour ends somewhere else.
        let row = |a: u16, b: u16| -> Vec<u16> {
            let count = |i: u16| {
                let more = if i < 39_998 { i / 230 } else { 180 };
                if i.is_multiple_of(2) {
                    a + more
                } else {
                    b + more
                }
            };
            (0..40_000).map(count).collect()
        };
        let fog = [(row(200, 400), [0, 1]), (row(400, 290), [1, 2])];
        let fog = Spread::new(fog.par_iter().map(|(row, colors)| (&row[..], *colors)), 1.0);
        assert_eq!(corrected(&fog, 0.0, 4095.0), [0.0, 4095.0]);
    }
}
