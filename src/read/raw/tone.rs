//! From the light a sensor counted to a picture that looks right: our
//! colours, more contrast in the middle, and highlights that end softly
//! instead of being cut off.

use super::afar::Afar;
use super::like::{self, Likeness, Rows, SAME, Shade, through};
use crate::color::{Matrix, Named, Source, inverse, multiply};
use flashraw::{FlashRaw, FrameInfo};

/// Light brighter than white the curve still tells apart.
const TOP: f32 = 8.0;
const STEPS: usize = 4096;

/// What light becomes, over the square root of it, which gives the dark end
/// its share of the steps.
pub struct Tone(Vec<f32>);

impl Tone {
    pub fn new(curve: impl Fn(f64) -> f64) -> Tone {
        let step = |i: usize| {
            let root = i as f64 / (STEPS - 1) as f64;
            curve(root * root * f64::from(TOP)) as f32
        };
        Tone((0..=STEPS).map(step).collect())
    }

    /// The look cameras have in common, for light `gain` times as bright.
    pub fn standard(gain: f64) -> Tone {
        // Light in and out, both in the 2.2 power an eye sees evenly.
        const POINTS: [[f64; 2]; 15] = [
            [0.0, 0.0],
            [0.0433, 0.0144],
            [0.0657, 0.0312],
            [0.0900, 0.0566],
            [0.1233, 0.0837],
            [0.1689, 0.1434],
            [0.2179, 0.2269],
            [0.2784, 0.3356],
            [0.3511, 0.4669],
            [0.4347, 0.6136],
            [0.5325, 0.7515],
            [0.6442, 0.8626],
            [0.7620, 0.9324],
            [0.8774, 0.9663],
            [1.0, 1.0],
        ];
        Tone::new(|light| {
            let at = (light * gain).min(1.0).powf(1.0 / 2.2);
            let i = POINTS[1..14].partition_point(|p| p[0] < at);
            let ([x0, y0], [x1, y1]) = (POINTS[i], POINTS[i + 1]);
            (y0 + (y1 - y0) * (at - x0) / (x1 - x0)).powf(2.2)
        })
    }

    /// Noise around black goes both ways, and does so in the picture too:
    /// seen from afar it is black then, and not grey.
    pub fn at(&self, light: f32) -> f32 {
        let at = (light.abs().min(TOP) / TOP).sqrt() * (STEPS - 1) as f32;
        let i = at as usize;
        let (low, high) = (self.0[i], self.0[i + 1]);
        (low + (high - low) * (at - i as f32)).copysign(light)
    }

    /// A colour through the curve without a change of hue: its brightest and
    /// darkest part go through, and the one between keeps its place.
    pub fn color(&self, c: [f32; 3]) -> [f32; 3] {
        let high = c[0].max(c[1]).max(c[2]);
        let low = c[0].min(c[1]).min(c[2]);
        let (to_high, to_low) = (self.at(high), self.at(low));
        let by = if high > low {
            (to_high - to_low) / (high - low)
        } else {
            0.0
        };
        c.map(|v| to_low + (v - low) * by)
    }
}

/// All that happens to a pixel once its colours are known.
pub struct Look {
    /// To ProPhoto's primaries.
    pub matrix: Rows,
    pub tone: Tone,
    /// The colour the sensor is full of first, how much of it that is, and
    /// what a white it is full of in every colour comes to.
    first: usize,
    full: f32,
    white: f32,
}

impl Look {
    /// For a picture `flashraw` made colours of.
    pub fn finished(raw: &FlashRaw) -> Look {
        let info = raw.frame_info();
        let unknown = info.cfa.is_some() && info.color_matrices.preferred().is_none();
        let own = matrix(info);
        let matrix = if unknown {
            // It takes a sensor it has no matrix for to have sRGB's primaries.
            multiply(&own, &srgb_from_wide())
        } else if raw.metadata().make == "Polaroid"
            && let Some([red, green, blue]) = inverse(own)
        {
            // The one camera that stores blue first. Version 0.7.0 swaps the
            // two in the counts and then in their matrix, which undoes it.
            multiply(&own, &[blue, green, red])
        } else {
            SAME.map(|row| row.map(f64::from))
        };
        Look {
            matrix: matrix.map(|row| row.map(|v| v as f32)),
            tone: Tone::standard(raw.tone_exposure().exp2()),
            first: 1,
            full: f32::INFINITY,
            white: 1.0,
        }
    }

    /// For what a sensor counted, in a balance that is `full` of the colour
    /// that takes the least light, and `stops` brighter than it is.
    pub fn sensor(info: &FrameInfo, balance: [f32; 3], full: f32, stops: f64) -> Look {
        let first = first(&balance);
        // Brightness counts from green, which is all but always the first.
        let gain = stops.exp2() / f64::from(balance[1]);
        Look {
            matrix: matrix(info).map(|row| row.map(|v| v as f32)),
            tone: Tone::standard(gain),
            first,
            full,
            white: 0.5 * (balance[0] + balance[1] + balance[2] - balance[first]),
        }
    }

    /// What each colour is to be multiplied by for the greys of theirs to be
    /// grey in ours, if the two show the same.
    pub fn balance(&self, ours: &Afar, theirs: &Afar) -> Option<[f32; 3]> {
        let own = inverse(self.matrix.map(|row| row.map(f64::from)))?;
        let own = own.map(|row| row.map(|v| v as f32));
        like::balance(&ours.half().pairs(&theirs.half()), &own)
    }

    /// As the camera's own picture looks, if the two show the same. Gives
    /// what the lens took from the corners.
    pub fn like(&mut self, mut ours: Afar, theirs: &Afar) -> Shade {
        for spot in &mut ours.spots {
            spot.light = through(&self.matrix, spot.light);
        }
        let pairs = ours.half().pairs(&theirs.half());
        let Some(found) = Likeness::new(&pairs, &self.tone, self.white) else {
            return Shade::default();
        };
        self.tone = found.tone;
        let columns = [0, 1, 2].map(|i| self.matrix.map(|row| row[i]));
        self.matrix = found
            .colors
            .map(|row| columns.map(|c| row[0] * c[0] + row[1] * c[1] + row[2] * c[2]));
        found.shade
    }

    pub fn color(&self, c: [f32; 3], gain: f32) -> [f32; 3] {
        let c = self.whole(c).map(|v| v * gain);
        self.tone.color(through(&self.matrix, c))
    }

    /// Once the sensor is full of one colour the others go on without it, and
    /// a white cloud would turn magenta. What there is too little of is then
    /// taken to be as much as the others, and of those none to be more.
    fn whole(&self, c: [f32; 3]) -> [f32; 3] {
        let first = self.first;
        let had = c[first];
        let part = ((had / self.full - 0.9) * 10.0).clamp(0.0, 1.0);
        if part == 0.0 {
            return c;
        }
        let part = part * part * (3.0 - 2.0 * part);
        let others = 0.5 * (c[0] + c[1] + c[2] - had);
        let most = had + (others.max(had) - had) * part;
        let mut out = c.map(|v| v + (v.min(most) - v) * part);
        out[first] = most;
        out
    }
}

/// What each colour is multiplied by for greys to be grey, if the file says.
pub fn balance(info: &FrameInfo) -> Option<[f32; 3]> {
    if info.white_balance_applied {
        return Some([1.0; 3]);
    }
    let [r, g, b, _] = info.white_balance?.coeffs;
    let usable = [r, g, b].iter().all(|v| v.is_finite() && *v > 1e-3);
    // No sensor counts as much of each colour. A program that knows nothing
    // of the sensor writes that it does.
    let unknown = r == g && g == b && info.color_matrices.preferred().is_none();
    (usable && !unknown).then(|| even([r, g, b]))
}

/// The same for a photo taken in daylight.
pub fn daylight(info: &FrameInfo) -> [f32; 3] {
    even(sensor(info).map(|row| 1.0 / row.iter().sum::<f64>() as f32))
}

/// A balance whose least is 1, so that no colour of a full sensor is less
/// than 1.
pub fn even(balance: [f32; 3]) -> [f32; 3] {
    let least = balance.iter().copied().fold(f32::MAX, f32::min);
    if least > 1e-3 && balance.iter().all(|v| v.is_finite()) {
        balance.map(|v| v / least)
    } else {
        [1.0; 3]
    }
}

/// The colour a sensor is full of first.
pub fn first(balance: &[f32; 3]) -> usize {
    let least = |a: &usize, b: &usize| balance[*a].total_cmp(&balance[*b]);
    (0..3).min_by(least).unwrap_or(1)
}

/// From a sensor's balanced colours to ProPhoto's.
fn matrix(info: &FrameInfo) -> Matrix {
    let mut out = sensor(info);
    // White is balanced already.
    for row in &mut out {
        let sum: f64 = row.iter().sum();
        *row = row.map(|v| v / sum);
    }
    let usable = |m: &Matrix| m.iter().flatten().all(|v| v.abs() < 100.0);
    inverse(out)
        .filter(usable)
        .or_else(|| inverse(srgb_from_wide()))
        .expect("the matrix between two real spaces")
}

/// How much each colour of a sensor nobody has measured sees of ProPhoto's:
/// the median of the 659 matrices there are for sensors. With it in place of
/// their own, a colour chart is 2.4 off on average (in dE 2000), where 1 can
/// just be seen; with sRGB's primaries it is 6.2.
const TYPICAL: Matrix = [
    [0.558, -0.087, -0.026],
    [-0.030, 0.813, 0.217],
    [-0.022, 0.108, 0.657],
];

/// How much each of a sensor's colours sees of ProPhoto's.
fn sensor(info: &FrameInfo) -> Matrix {
    // sRGB's primaries to XYZ, by daylight as the sensors' matrices are.
    const DAYLIGHT: Matrix = [
        [0.412_453, 0.357_580, 0.180_423],
        [0.212_671, 0.715_160, 0.072_169],
        [0.019_334, 0.119_193, 0.950_227],
    ];
    let known = info.color_matrices.preferred().map(|m| &m.values[..]);
    match known.map(|values| values.as_chunks::<3>().0) {
        Some([x, y, z, ..]) => {
            let from_xyz = [x, y, z].map(|row| row.map(f64::from));
            multiply(&multiply(&from_xyz, &DAYLIGHT), &srgb_from_wide())
        }
        _ => TYPICAL,
    }
}

/// To a sensor's balanced colours from those `flashraw` makes of them, and
/// back. It takes a sensor it has no matrix for to have sRGB's primaries.
pub fn sensors(info: &FrameInfo) -> [Rows; 2] {
    let known = info.color_matrices.preferred().is_some();
    let back = if known {
        Some(matrix(info))
    } else {
        inverse(srgb_from_wide())
    };
    let both = back.and_then(|back| Some([inverse(back)?, back]));
    let rows = |m: Matrix| m.map(|row| row.map(|v| v as f32));
    both.map_or([SAME; 2], |both| both.map(rows))
}

fn srgb_from_wide() -> Matrix {
    let [wide, srgb] = [Named::ProPhoto, Named::Srgb].map(|space| Source::linear(space).to_xyz);
    multiply(&inverse(srgb).expect("sRGB's matrix"), &wide)
}
