//! A picture that tells 10 bits from 8: slow ramps, each once in the steps 8
//! bits have and right below in those 10 have. With 10 bits all the way to the
//! screen, the lower one of each pair has steps a quarter as wide, and hard to
//! see.

use crate::color::{Source, Table};
use crate::picture::{About, Alpha, Coded, Full, Picture, Sample};
use rayon::prelude::*;

/// The part of the way from black to white each ramp covers, where eyes tell
/// neighbouring steps apart best.
const FROM: f64 = 0.16;
const TO: f64 = 0.28;

/// Which channels a pair of ramps has light in.
const COLORS: [[f64; 3]; 4] = [
    [1.0, 1.0, 1.0],
    [1.0, 0.0, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, 0.0, 1.0],
];

/// `source` should be the screen's own space, for its values to arrive there
/// as they are here.
pub fn picture([w, h]: [usize; 2], source: Source) -> Picture {
    let (w, h) = (w.max(64), h.max(64));
    let mut bytes = vec![0u8; w * h * 6];
    bytes
        .par_chunks_exact_mut(w * 6)
        .enumerate()
        .for_each(|(y, row)| {
            let band = y * COLORS.len() * 2 / h;
            let top = if band.is_multiple_of(2) {
                255.0
            } else {
                1023.0
            };
            for (x, pixel) in row.as_chunks_mut::<6>().0.iter_mut().enumerate() {
                let value = FROM + (TO - FROM) * x as f64 / (w - 1) as f64;
                let value = (value * top).round() / top;
                for (to, on) in pixel.as_chunks_mut().0.iter_mut().zip(COLORS[band / 2]) {
                    *to = ((value * on * 65535.0).round() as u16).to_le_bytes();
                }
            }
        });
    let table = Table::of_bits(&source, 16);
    let coded = Coded::packed(bytes, w, Sample::U16, 3, Alpha::None);
    let about = About {
        format: "Test pattern",
        bits: 16,
        ..About::default()
    };
    Picture::new([w, h], source, Full::Coded(coded, table), about)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;
    use std::collections::BTreeSet;

    #[test]
    fn the_lower_ramp_of_a_pair_has_four_times_the_steps() {
        let picture = picture([1600, 800], Source::named(Named::Srgb));
        let Full::Coded(coded, _) = picture.full() else {
            panic!("the pattern is in values")
        };
        let steps = |y: usize| -> usize {
            let row = coded.raw(0, y, 1600);
            row.as_chunks::<6>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect::<BTreeSet<_>>()
                .len()
        };
        assert_eq!(steps(10), 31);
        assert_eq!(steps(110), 123);
        assert_eq!(steps(410), 1, "green has no red in it");
    }
}
