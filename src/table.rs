//! A profile's tables: the colours a device's values give, and the values
//! that give a colour, as they were measured at the points of a grid.
//!
//! They are worked out here on the profile's own grid, a colour at a time. A
//! grid of our own in between would have hardly a point among the darkest
//! shades, and they would come out wrong.

use crate::color::{D50, Matrix, apply, lab_of_xyz, xyz_of_lab};
use moxcms::{
    ColorProfile, DataColorSpace, LutStore, LutWarehouse, ToneCurveEvaluator, ToneReprCurve,
};

/// One for each of up to four channels, 0 to 1. Those there aren't are 0.
pub type Values = [f32; 4];

/// From a device's values to XYZ.
pub struct ToXyz {
    pub channels: usize,
    steps: Vec<Step>,
    written: Written,
    /// The light of the darkest colour it has.
    black: f64,
}

/// From XYZ to a device's values.
pub struct FromXyz {
    steps: Vec<Step>,
    written: Written,
    /// The light up to which it gives every grey the values of black, or
    /// next to them, and how far above them the last of those is.
    black: f64,
    above: Values,
}

impl ToXyz {
    pub fn new(profile: &ColorProfile) -> Option<ToXyz> {
        let table = profile
            .lut_a_to_b_colorimetric
            .as_ref()
            .or(profile.lut_a_to_b_perceptual.as_ref())
            .or(profile.lut_a_to_b_saturation.as_ref())?;
        let (channels, out) = size(table);
        let ink = match profile.color_space {
            DataColorSpace::Rgb => false,
            DataColorSpace::Cmyk | DataColorSpace::Color4 => true,
            _ => return None,
        };
        if (channels, out) != (if ink { 4 } else { 3 }, 3) {
            return None;
        }
        let mut there = ToXyz {
            channels,
            steps: steps(table, ink, true)?,
            written: Written::new(profile, table)?,
            black: 0.0,
        };
        // The darkest a printer goes is less than all of its ink.
        let darkest = match FromXyz::new(profile) {
            Some(back) => back.run([0.0; 3]),
            None if ink => [1.0; 4],
            None => [0.0; 4],
        };
        there.black = there.measured(darkest)[1].clamp(0.0, 0.5);
        Some(there)
    }

    /// As it was measured, where black is light too.
    pub fn measured(&self, values: Values) -> [f64; 3] {
        let [a, b, c, _] = run(&self.steps, values);
        self.written.read([a, b, c].map(f64::from))
    }

    /// With its black as no light at all, and white where it is.
    pub fn run(&self, values: Values) -> [f64; 3] {
        let xyz = self.measured(values);
        [0, 1, 2].map(|i| (xyz[i] - D50[i] * self.black) / (1.0 - self.black))
    }
}

impl FromXyz {
    pub fn new(profile: &ColorProfile) -> Option<FromXyz> {
        let table = profile
            .lut_b_to_a_colorimetric
            .as_ref()
            .or(profile.lut_b_to_a_perceptual.as_ref())
            .or(profile.lut_b_to_a_saturation.as_ref())?;
        if size(table).0 != 3 {
            return None;
        }
        let written = Written::new(profile, table)?;
        let mut there = FromXyz {
            steps: steps(table, !matches!(written, Written::Xyz), false)?,
            written,
            black: 0.0,
            above: Values::default(),
        };
        let black = there.measured([0.0; 3]);
        let (mut dark, mut light) = (0.0, 0.1);
        for _ in 0..20 {
            let middle = (dark + light) / 2.0;
            let values = there.measured(D50.map(|v| v * middle));
            if (0..4).all(|i| (values[i] - black[i]).abs() < 1.0 / 4096.0) {
                dark = middle;
            } else {
                light = middle;
            }
        }
        there.black = dark;
        let last = there.measured(D50.map(|v| v * dark));
        there.above = [0, 1, 2, 3].map(|i| last[i] - black[i]);
        Some(there)
    }

    /// As it was measured. What is darker than the device can go comes out as
    /// its black.
    pub fn measured(&self, xyz: [f64; 3]) -> Values {
        let [a, b, c] = self.written.write(xyz).map(|v| v as f32);
        run(&self.steps, [a, b, c, 0.0]).map(part)
    }

    /// With everything from no light to white fitted in above its black.
    pub fn run(&self, xyz: [f64; 3]) -> Values {
        let fitted = [0, 1, 2].map(|i| xyz[i] * (1.0 - self.black) + D50[i] * self.black);
        let mut values = self.measured(fitted);
        // No light at all has to come out as black itself.
        for (v, above) in values.iter_mut().zip(self.above) {
            *v = (*v - above * (1.0 - *v)).max(0.0);
        }
        values
    }
}

/// How XYZ is written in a table, as three numbers from 0 to 1.
#[derive(Clone, Copy)]
enum Written {
    Xyz,
    Lab,
    /// Lab as the first tables of 16 bits have it, where full is a little
    /// more than a lightness of 100.
    OldLab,
}

impl Written {
    /// What XYZ's 1.0 is in 16 bits, of 65535.
    const ONE: f64 = 32768.0 / 65535.0;

    fn new(profile: &ColorProfile, table: &LutWarehouse) -> Option<Written> {
        let old = matches!(table, LutWarehouse::Lut(lut) if matches!(lut.clut_table, LutStore::Store16(_)));
        match profile.pcs {
            DataColorSpace::Xyz => Some(Written::Xyz),
            DataColorSpace::Lab if old => Some(Written::OldLab),
            DataColorSpace::Lab => Some(Written::Lab),
            _ => None,
        }
    }

    fn read(self, [x, y, z]: [f64; 3]) -> [f64; 3] {
        match self {
            Written::Xyz => [x / Self::ONE, y / Self::ONE, z / Self::ONE],
            Written::Lab => xyz_of_lab([x * 100.0, y * 255.0 - 128.0, z * 255.0 - 128.0]),
            Written::OldLab => {
                let ab = |v: f64| v * 65535.0 / 256.0 - 128.0;
                xyz_of_lab([x * 65535.0 / 652.8, ab(y), ab(z)])
            }
        }
    }

    fn write(self, xyz: [f64; 3]) -> [f64; 3] {
        if let Written::Xyz = self {
            return xyz.map(|v| v * Self::ONE);
        }
        let [l, a, b] = lab_of_xyz(xyz);
        match self {
            Written::OldLab => {
                let ab = |v: f64| (v + 128.0) * 256.0 / 65535.0;
                [l * 652.8 / 65535.0, ab(a), ab(b)]
            }
            _ => [l / 100.0, (a + 128.0) / 255.0, (b + 128.0) / 255.0],
        }
    }
}

/// Each works on what the one before it made.
enum Step {
    /// One per channel.
    Curves(Vec<Curve>),
    /// And what it adds.
    Matrix(Matrix, [f64; 3]),
    Grid(Grid),
}

enum Curve {
    /// Evenly spaced, with straight lines in between.
    Points(Vec<f32>),
    Formula(Box<dyn ToneCurveEvaluator + Send + Sync>),
}

impl Curve {
    fn new(curve: &ToneReprCurve) -> Option<Curve> {
        Some(match curve {
            // Of one entry, it is a power, and of none, a straight line.
            ToneReprCurve::Lut(all) if all.len() > 1 => {
                Curve::Points(all.iter().map(|&v| f32::from(v) / 65535.0).collect())
            }
            _ => Curve::Formula(curve.make_linear_evaluator().ok()?),
        })
    }

    fn at(&self, value: f32) -> f32 {
        match self {
            Curve::Points(all) => {
                let along = part(value) * (all.len() - 1) as f32;
                let low = (along as usize).min(all.len() - 2);
                all[low] + (all[low + 1] - all[low]) * (along - low as f32)
            }
            Curve::Formula(curve) => curve.evaluate_value(part(value)),
        }
    }

    fn is_straight(&self) -> bool {
        (0..=255u8).all(|i| {
            let v = f32::from(i) / 255.0;
            (self.at(v) - v).abs() < 1e-5
        })
    }
}

fn run(steps: &[Step], mut values: Values) -> Values {
    for step in steps {
        match step {
            Step::Curves(curves) => {
                for (v, curve) in values.iter_mut().zip(curves) {
                    *v = curve.at(*v);
                }
            }
            Step::Matrix(m, add) => {
                let v = apply(m, [values[0], values[1], values[2]].map(f64::from));
                for i in 0..3 {
                    values[i] = (v[i] + add[i]) as f32;
                }
            }
            Step::Grid(grid) => values = grid.at(values),
        }
    }
    values
}

/// Channels in and out.
fn size(table: &LutWarehouse) -> (usize, usize) {
    let (from, to) = match table {
        LutWarehouse::Lut(lut) => (lut.num_input_channels, lut.num_output_channels),
        LutWarehouse::Multidimensional(lut) => (lut.num_input_channels, lut.num_output_channels),
    };
    (from.into(), to.into())
}

/// `apart` is for a grid whose corner to corner line isn't its greys: Lab's,
/// and ink's.
fn steps(table: &LutWarehouse, apart: bool, to_xyz: bool) -> Option<Vec<Step>> {
    let (from, to) = size(table);
    let mut steps = match table {
        LutWarehouse::Lut(lut) => {
            let sides = vec![lut.num_clut_grid_points.into(); from];
            let mut steps = vec![
                Step::Curves(columns(&lut.input_table, from)?),
                Step::Grid(Grid::new(&sides, to, &lut.clut_table, apart)?),
                Step::Curves(columns(&lut.output_table, to)?),
            ];
            if from == 3 {
                steps.insert(0, Step::Matrix(lut.matrix.v, [0.0; 3]));
            }
            steps
        }
        LutWarehouse::Multidimensional(lut) => {
            let curves = |all: &[ToneReprCurve]| {
                Some(Step::Curves(
                    all.iter().map(Curve::new).collect::<Option<_>>()?,
                ))
            };
            let sides: Vec<usize> = lut.grid_points.iter().map(|&n| n.into()).collect();
            let grid = match &lut.clut {
                Some(all) => Some(Step::Grid(Grid::new(sides.get(..from)?, to, all, apart)?)),
                None if from == to => None,
                None => return None,
            };
            // From the device's side to XYZ's.
            let mut steps = vec![curves(&lut.a_curves)?];
            steps.extend(grid);
            steps.push(curves(&lut.m_curves)?);
            steps.push(Step::Matrix(lut.matrix.v, lut.bias.v));
            steps.push(curves(&lut.b_curves)?);
            if !to_xyz {
                steps.reverse();
            }
            steps
        }
    };
    const SAME: Matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    steps.retain(|step| match step {
        Step::Curves(curves) => !curves.iter().all(Curve::is_straight),
        Step::Matrix(m, add) => *m != SAME || *add != [0.0; 3],
        Step::Grid(_) => true,
    });
    Some(steps)
}

/// A curve for each channel, one after the other in the file.
fn columns(all: &LutStore, channels: usize) -> Option<Vec<Curve>> {
    let all = parts(all);
    let each = all.len() / channels.max(1);
    if each < 2 {
        return None;
    }
    let one = |points: &[f32]| Curve::Points(points.to_vec());
    Some(all.chunks_exact(each).map(one).collect())
}

fn parts(all: &LutStore) -> Vec<f32> {
    match all {
        LutStore::Store8(all) => all.iter().map(|&v| f32::from(v) / 255.0).collect(),
        LutStore::Store16(all) => all.iter().map(|&v| f32::from(v) / 65535.0).collect(),
    }
}

struct Grid {
    channels: usize,
    /// How many points along each channel, and how far apart they are in
    /// `nodes`.
    sides: [usize; 4],
    strides: [usize; 4],
    nodes: Vec<Values>,
    apart: bool,
}

impl Grid {
    fn new(points: &[usize], out: usize, all: &LutStore, apart: bool) -> Option<Grid> {
        let channels = points.len();
        let full = points
            .iter()
            .try_fold(out, |n, &side| n.checked_mul(side))?;
        let all = parts(all);
        if !(3..=4).contains(&channels)
            || !(1..=4).contains(&out)
            || points.iter().any(|&side| side < 2)
            || all.len() < full
        {
            return None;
        }
        let (mut sides, mut strides, mut stride) = ([2; 4], [0; 4], 1);
        // The last channel changes fastest.
        for (i, &side) in points.iter().enumerate().rev() {
            (sides[i], strides[i]) = (side, stride);
            stride *= side;
        }
        let nodes = all[..full].chunks_exact(out).map(|v| {
            let mut node = Values::default();
            node[..out].copy_from_slice(v);
            node
        });
        Some(Grid {
            channels,
            sides,
            strides,
            nodes: nodes.collect(),
            apart,
        })
    }

    fn at(&self, at: Values) -> Values {
        let (mut low, mut parts) = (0, [0f32; 4]);
        for i in 0..self.channels {
            let along = part(at[i]) * (self.sides[i] - 1) as f32;
            let whole = (along as usize).min(self.sides[i] - 2);
            parts[i] = along - whole as f32;
            low += whole * self.strides[i];
        }
        match (self.channels, self.apart) {
            (4, true) => mix(
                self.simplex(low, parts, [1, 2, 3]),
                self.simplex(low + self.strides[0], parts, [1, 2, 3]),
                parts[0],
            ),
            (4, false) => self.simplex(low, parts, [0, 1, 2, 3]),
            (_, true) => {
                let [x, y, z, _] = self.strides;
                let line = |at: usize| mix(self.nodes[at], self.nodes[at + z], parts[2]);
                let side = |at: usize| mix(line(at), line(at + y), parts[1]);
                mix(side(low), side(low + x), parts[0])
            }
            (_, false) => self.simplex(low, parts, [0, 1, 2]),
        }
    }

    /// Between the corners of the simplex a colour falls in, which are met by
    /// going along the channels from the one that is furthest. It keeps greys
    /// clear of the colours around them.
    fn simplex<const N: usize>(&self, low: usize, parts: Values, mut order: [usize; N]) -> Values {
        for i in 1..N {
            for j in (1..=i).rev() {
                if parts[order[j]] > parts[order[j - 1]] {
                    order.swap(j, j - 1);
                }
            }
        }
        let (mut at, mut last, mut out) = (low, 1.0, Values::default());
        let mut add = |at: usize, share: f32| {
            for (out, v) in out.iter_mut().zip(self.nodes[at]) {
                *out += share * v;
            }
        };
        for i in order {
            add(at, last - parts[i]);
            last = parts[i];
            at += self.strides[i];
        }
        add(at, last);
        out
    }
}

fn mix(a: Values, b: Values, part: f32) -> Values {
    let mut out = a;
    for (out, b) in out.iter_mut().zip(b) {
        *out += (b - *out) * part;
    }
    out
}

/// Within 0 to 1, and 0 for what is no number.
fn part(v: f32) -> f32 {
    if v > 0.0 { v.min(1.0) } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{Kind, Named, Screen, Source};
    use moxcms::{LutDataType, LutType, Matrix3d};

    macro_rules! profiles {
        ($($name:literal),*) => {
            [$(($name, include_bytes!(concat!("../testdata/tables/", $name, ".icc")).as_slice())),*]
        };
    }

    /// Made up, one of each kind a table can be written as.
    const PROFILES: [(&str, &[u8]); 5] = profiles!["lab-16", "lab-8", "lab-4", "xyz-16", "ink-16"];

    fn profile(name: &str) -> ColorProfile {
        let (_, icc) = PROFILES.iter().find(|p| p.0 == name).unwrap();
        ColorProfile::new_from_slice(icc).unwrap()
    }

    /// testdata/tables/lcms2.csv holds what lcms2 gets from them.
    #[test]
    fn tables_give_what_lcms2_gets_from_them() {
        let mut checked = 0;
        for line in include_str!("../testdata/tables/lcms2.csv").lines() {
            let mut parts = line.split(',');
            let (name, way) = (parts.next().unwrap(), parts.next().unwrap());
            let all: Vec<f64> = parts.map(|v| v.parse().unwrap()).collect();
            let profile = profile(name);
            let four = |v: &[f64]| {
                let mut values = Values::default();
                for (value, v) in values.iter_mut().zip(v) {
                    *value = (v / 65535.0) as f32;
                }
                values
            };
            let off = if way == "to" {
                let (from, want) = all.split_at(all.len() - 3);
                let got = ToXyz::new(&profile).unwrap().measured(four(from));
                let most = |a: [f64; 3], b: [f64; 3]| {
                    (0..3).map(|i| (a[i] - b[i]).abs()).fold(0.0, f64::max)
                };
                let want = [want[0], want[1], want[2]];
                // Next to black, the last of XYZ's 16 bits is a lot of Lab.
                let last = 3.0 * 2.0 / 65535.0;
                if most(got, xyz_of_lab(want)) < last {
                    0.0
                } else {
                    most(lab_of_xyz(got), want) / 100.0
                }
            } else {
                let (from, want) = all.split_at(3);
                let table = FromXyz::new(&profile).unwrap();
                let got = table.measured(xyz_of_lab([from[0], from[1], from[2]]));
                let want = four(want);
                (0..4)
                    .map(|i| f64::from((got[i] - want[i]).abs()))
                    .fold(0.0, f64::max)
            };
            assert!(off < 1.0 / 4096.0, "off by {off}: {line}");
            checked += 1;
        }
        assert_eq!(checked, 336);
    }

    fn srgb(value: f32) -> f64 {
        let Kind::Curves(curves) = Source::named(Named::Srgb).kind else {
            unreachable!()
        };
        curves[0].at(value).into()
    }

    /// The GPU goes by curves and a cube made from the tables, and has to
    /// come out where the tables themselves do.
    #[test]
    fn a_screen_shows_what_its_tables_say() {
        for name in ["lab-16", "lab-8"] {
            let profile = profile(name);
            let screen = Screen::from_profile(&profile).unwrap();
            let table = FromXyz::new(&profile).unwrap();
            let off = |xyz: [f64; 3]| {
                let (got, want) = (screen.encode(xyz), table.run(xyz));
                let each = (0..3).map(|c| (got[c] - want[c]).abs() * 255.0);
                each.fold(0.0, f32::max)
            };
            for i in 0..=255 {
                let light = srgb(i as f32 / 255.0);
                let off = off(D50.map(|v| v * light));
                assert!(off < 0.5, "{name}, grey {i}: off by {off}");
            }
            let space = Source::named(Named::Srgb).to_xyz;
            let mut colors: Vec<f32> = (0..1000)
                .map(|i| [i % 10, i / 10 % 10, i / 100].map(|v| srgb(v as f32 / 9.0)))
                .map(|light| off(apply(&space, light)))
                .collect();
            colors.sort_by(f32::total_cmp);
            assert!(colors[500] < 0.5, "{name}: half are off by {}", colors[500]);
            assert!(colors[950] < 1.5, "{name}: some are off by {}", colors[950]);
        }
    }

    /// A screen whose black is a fiftieth of its white, by a table fine
    /// enough to say so.
    fn dim() -> ColorProfile {
        let mut profile = ColorProfile::new_srgb();
        profile.pcs = DataColorSpace::Xyz;
        let curve = |c: usize| {
            (0..4096).map(move |i| {
                let light = f64::from(i) / 4095.0 / Written::ONE / D50[c];
                let above = ((light - 0.02) / 0.98).clamp(0.0, 1.0);
                (above.powf(1.0 / 2.2) * 65535.0).round() as u16
            })
        };
        let corners = (0..8u16).flat_map(|i| [i >> 2 & 1, i >> 1 & 1, i & 1]);
        profile.lut_b_to_a_perceptual = Some(LutWarehouse::Lut(LutDataType {
            num_input_channels: 3,
            num_output_channels: 3,
            num_clut_grid_points: 2,
            matrix: Matrix3d::IDENTITY,
            num_input_table_entries: 4096,
            num_output_table_entries: 2,
            input_table: LutStore::Store16((0..3).flat_map(curve).collect()),
            clut_table: LutStore::Store16(corners.map(|v| v * 65535).collect()),
            output_table: LutStore::Store16([0, 65535].repeat(3)),
            lut_type: LutType::Lut16,
        }));
        profile
    }

    #[test]
    fn shades_darker_than_the_screen_goes_are_not_lost() {
        let table = FromXyz::new(&dim()).unwrap();
        let grey = |i: u8, fitted: bool| {
            let xyz = D50.map(|v| v * srgb(f32::from(i) / 255.0));
            let values = if fitted {
                table.run(xyz)
            } else {
                table.measured(xyz)
            };
            values[1] * 255.0
        };
        assert_eq!(grey(38, false), 0.0);
        assert!(grey(0, true) < 0.001);
        for i in 1..=255 {
            let (darker, this) = (grey(i - 1, true), grey(i, true));
            assert!(this > darker + 0.05, "{i} is {this}, after {darker}");
        }
        assert!(grey(255, true) > 254.9);
    }

    #[test]
    fn ink_is_from_black_to_paper() {
        let profile = profile("ink-16");
        let (there, back) = (
            FromXyz::new(&profile).unwrap(),
            ToXyz::new(&profile).unwrap(),
        );
        let near = |a: [f64; 3], b: [f64; 3]| (0..3).all(|i| (a[i] - b[i]).abs() < 0.003);
        assert!(near(back.run([0.0; 4]), D50));
        assert!(near(back.run(there.run([0.0; 3])), [0.0; 3]));
        assert_eq!(back.channels, 4);
    }
}
