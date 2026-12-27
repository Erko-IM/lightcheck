//! Colour: ICC profiles turned into the numbers the GPU works with.
//!
//! A picture's pixels are kept as light in the picture's own primaries, with
//! a matrix to the ICC connection space (XYZ, D50). A screen is a matrix back
//! out of it, a curve per channel, and, for a profile built from a table of
//! measurements, a cube that corrects what matrix and curves only come near.
//! White goes to white (relative colorimetric), black to black, and a colour
//! the screen can't show is clipped to the nearest value it has.
//!
//! A real screen's black is light too, and a measured profile says how much.
//! Shades darker than that would all come out the same, so everything from
//! black to white is fitted in above it (black point compensation).

use crate::table::{FromXyz, ToXyz, Values};
use moxcms::{
    CicpColorPrimaries, CicpProfile, ColorProfile, DataColorSpace, LocalizableString,
    MatrixCoefficients, ProfileText, ToneReprCurve, TransferCharacteristics, Xyzd,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub type Matrix = [[f64; 3]; 3];

/// How many entries a screen's curve has. They are spaced evenly over the
/// square root of the light, so the dark end, where eyes and curves are both
/// steepest, gets its share.
pub const CURVE: usize = 4096;
/// Points along each side of a screen's correcting cube.
pub const CUBE: usize = 33;

/// The white XYZ is relative to in a profile.
pub const D50: [f64; 3] = [0.964_202_88, 1.0, 0.824_905_40];

/// The light PQ and HLG call reference white, in nits (ITU-R BT.2408): it is
/// shown as a normal picture's white.
pub const HDR_WHITE: f32 = 203.0;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Named {
    Srgb,
    DisplayP3,
    DciP3,
    AdobeRgb,
    Rec2020,
    ProPhoto,
}

impl Named {
    pub const ALL: [Named; 6] = [
        Named::Srgb,
        Named::DisplayP3,
        Named::DciP3,
        Named::AdobeRgb,
        Named::Rec2020,
        Named::ProPhoto,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Named::Srgb => "sRGB",
            Named::DisplayP3 => "Display P3",
            Named::DciP3 => "DCI-P3",
            Named::AdobeRgb => "Adobe RGB",
            Named::Rec2020 => "Rec. 2020",
            Named::ProPhoto => "ProPhoto RGB",
        }
    }

    /// By its name however it is written: "Adobe RGB", "adobe-rgb", "adobe".
    pub fn find(name: &str) -> Option<Named> {
        let plain = |text: &str| {
            let text: String = text.chars().filter(|c| c.is_alphanumeric()).collect();
            text.to_lowercase().trim_end_matches("rgb").to_string()
        };
        Named::ALL
            .into_iter()
            .find(|space| plain(space.name()) == plain(name))
    }

    /// Its primaries and white as xy.
    pub fn primaries(self) -> [[f64; 2]; 4] {
        const D65: [f64; 2] = [0.3127, 0.3290];
        match self {
            Named::Srgb => [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06], D65],
            Named::DisplayP3 => [[0.680, 0.320], [0.265, 0.690], [0.150, 0.060], D65],
            Named::DciP3 => [
                [0.680, 0.320],
                [0.265, 0.690],
                [0.150, 0.060],
                [0.314, 0.351],
            ],
            Named::AdobeRgb => [[0.64, 0.33], [0.21, 0.71], [0.15, 0.06], D65],
            Named::Rec2020 => [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046], D65],
            Named::ProPhoto => [
                [0.734_699, 0.265_301],
                [0.159_597, 0.840_403],
                [0.036_598, 0.000_105],
                [0.345_704, 0.358_540],
            ],
        }
    }

    /// Its curve as ICC's parameters: a power on its own, or one with a
    /// straight part near black.
    fn curve(self) -> Vec<f32> {
        match self {
            Named::Srgb | Named::DisplayP3 => {
                vec![2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045]
            }
            Named::DciP3 => vec![2.6],
            Named::AdobeRgb => vec![563.0 / 256.0],
            Named::Rec2020 => vec![1.0 / 0.45, 1.0 / 1.099, 0.099 / 1.099, 1.0 / 4.5, 0.081],
            // As Photoshop's, without the straight part the standard has.
            Named::ProPhoto => vec![1.8],
        }
    }

    pub fn profile(self) -> ColorProfile {
        let mut profile = ColorProfile::new_srgb();
        profile.cicp = None;
        set_colorants(
            &mut profile,
            adapted(self.primaries()).expect("primaries of a real space"),
        );
        set_curve(&mut profile, ToneReprCurve::Parametric(self.curve()));
        profile.description = localized(self.name());
        profile.copyright = localized("Public domain");
        profile
    }
}

fn localized(text: &str) -> Option<ProfileText> {
    Some(ProfileText::Localizable(vec![LocalizableString::new(
        "en".into(),
        "US".into(),
        text.into(),
    )]))
}

fn set_colorants(profile: &mut ColorProfile, m: Matrix) {
    let column = |c: usize| Xyzd {
        x: m[0][c],
        y: m[1][c],
        z: m[2][c],
    };
    (
        profile.red_colorant,
        profile.green_colorant,
        profile.blue_colorant,
    ) = (column(0), column(1), column(2));
}

/// The profile of a screen of which no more is known than its primaries and
/// white, as xy.
fn of_primaries(xy: [[f64; 2]; 4]) -> Option<ColorProfile> {
    let mut profile = Named::Srgb.profile();
    set_colorants(&mut profile, adapted(xy)?);
    Some(profile)
}

fn set_curve(profile: &mut ColorProfile, curve: ToneReprCurve) {
    profile.red_trc = Some(curve.clone());
    profile.green_trc = Some(curve.clone());
    profile.blue_trc = Some(curve);
}

/// What the numbers in a picture's pixels mean.
#[derive(Clone)]
pub struct Source {
    pub name: String,
    pub kind: Kind,
    /// From the pixels' light to XYZ.
    pub to_xyz: Matrix,
    pub said: Said,
}

/// How a file said what space it is in, to say the same in another file.
#[derive(Clone)]
pub enum Said {
    Icc(Arc<Vec<u8>>),
    /// Primaries and transfer as ITU-T H.273 numbers them.
    Cicp([u8; 2]),
    /// By a word for it, or by being of a kind that always is in this one.
    Name(Named),
    /// It didn't, and is taken to be this.
    Nothing(Named),
    /// Some other way, or as light without a curve.
    Otherwise,
}

#[derive(Clone)]
pub enum Kind {
    /// Light is one curve per channel away.
    Curves([Curve; 3]),
    /// Anything else, CMYK, Lab or an RGB table: converted as it is decoded.
    Table(Arc<ToXyz>),
}

type Function = dyn Fn(f32) -> f32 + Send + Sync;

/// From a channel's value, 0 to 1, to light.
#[derive(Clone)]
pub struct Curve {
    light: Arc<Function>,
    /// It gives the light of the scene, and `on_screen` that of a screen.
    pub hlg: bool,
}

impl Curve {
    pub fn at(&self, value: f32) -> f32 {
        (self.light)(value)
    }

    fn same_as(&self, other: &Curve) -> bool {
        Arc::ptr_eq(&self.light, &other.light)
    }

    fn from_trc(trc: &ToneReprCurve) -> Option<Curve> {
        // Light itself, which can be below black and above white.
        let straight = match trc {
            ToneReprCurve::Lut(steps) => matches!(steps[..], [] | [256]),
            ToneReprCurve::Parametric(numbers) => numbers[..] == [1.0],
        };
        if straight {
            return Some(Curve::linear());
        }
        let evaluator = trc.make_linear_evaluator().ok()?;
        let dark = evaluator.evaluate_value(0.0);
        if dark > 0.0 && dark < 0.5 {
            return Some(Curve::of(move |v| {
                (evaluator.evaluate_value(v) - dark) / (1.0 - dark)
            }));
        }
        Some(Curve::of(move |v| evaluator.evaluate_value(v)))
    }

    fn of(light: impl Fn(f32) -> f32 + Send + Sync + 'static) -> Curve {
        Curve {
            light: Arc::new(light),
            hlg: false,
        }
    }

    fn linear() -> Curve {
        Curve::of(|v| v)
    }

    /// Back from light to a value of PQ.
    fn to_pq(light: f32) -> f32 {
        let p = (light.max(0.0) * HDR_WHITE / 10000.0).powf(0.159_301_76);
        ((0.835_937_5 + 18.851_563 * p) / (1.0 + 18.6875 * p)).powf(78.84375)
    }

    /// And from a scene's to one of HLG.
    fn to_hlg(scene: f32) -> f32 {
        let scene = scene.max(0.0) * HDR_WHITE / 1000.0;
        if scene <= 1.0 / 12.0 {
            (3.0 * scene).sqrt()
        } else {
            (12.0 * scene - 0.284_668_92).ln() * 0.178_832_77 + 0.559_910_7
        }
    }

    /// Whether it leaves light as it is.
    pub fn is_straight(&self) -> bool {
        [-1.0, 0.25, 0.5, 4.0].iter().all(|&v| self.at(v) == v)
    }

    fn pq() -> Curve {
        Curve::of(|v| {
            let p = v.clamp(0.0, 1.0).powf(1.0 / 78.84375);
            let light =
                ((p - 0.835_937_5).max(0.0) / (18.851_563 - 18.6875 * p)).powf(1.0 / 0.159_301_76);
            light * 10000.0 / HDR_WHITE
        })
    }

    fn hlg() -> Curve {
        let scene = |v: f32| {
            let v = v.clamp(0.0, 1.0);
            let scene = if v <= 0.5 {
                v * v / 3.0
            } else {
                (((v - 0.559_910_7) / 0.178_832_77).exp() + 0.284_668_92) / 12.0
            };
            scene * 1000.0 / HDR_WHITE
        };
        Curve {
            hlg: true,
            ..Curve::of(scene)
        }
    }
}

/// How bright all three colours of HLG are together, 1 being the most there
/// is.
fn brightness([r, g, b]: [f32; 3]) -> f32 {
    ((0.2627 * r + 0.678 * g + 0.0593 * b) * HDR_WHITE / 1000.0).max(0.0)
}

/// The light of a scene in HLG as a screen of 1000 nits shows it. All three
/// colours change alike, which keeps the hue.
pub fn on_screen(scene: [f32; 3]) -> [f32; 3] {
    let by = brightness(scene).powf(0.2);
    scene.map(|v| v * by)
}

/// And back.
fn off_screen(light: [f32; 3]) -> [f32; 3] {
    let bright = brightness(light);
    let by = if bright > 0.0 {
        bright.powf(-1.0 / 6.0)
    } else {
        0.0
    };
    light.map(|v| v * by)
}

/// Every value a sample can have as light, per channel.
#[derive(Clone)]
pub struct Table {
    light: [Arc<Vec<f32>>; 3],
    /// It is a scene's, as `Curve` says.
    pub hlg: bool,
    /// The highest value, which for an alpha means fully there.
    pub top: usize,
}

impl Table {
    /// `count` is how many values there is room for, 256 or 65536, and
    /// `value` makes each a part of full, 0 to 1.
    pub fn new(source: &Source, count: usize, value: impl Fn(usize) -> f32) -> Table {
        let Kind::Curves(curves) = &source.kind else {
            // A space without curves is converted before it gets here.
            return Table::new(&Source::linear(Named::ProPhoto), count, value);
        };
        let make = |curve: &Curve| -> Arc<Vec<f32>> {
            Arc::new((0..count).map(|i| curve.at(value(i))).collect())
        };
        let red = make(&curves[0]);
        let pick = |i: usize| {
            if curves[i].same_as(&curves[0]) {
                Arc::clone(&red)
            } else {
                make(&curves[i])
            }
        };
        Table {
            light: [Arc::clone(&red), pick(1), pick(2)],
            hlg: curves[0].hlg,
            top: count - 1,
        }
    }

    /// For samples of `bits`, on their own or in the low end of 8 or 16.
    pub fn of_bits(source: &Source, bits: u32) -> Table {
        let top = (1usize << bits) - 1;
        let count = if bits > 8 { 65536 } else { 256 };
        Table {
            top,
            ..Table::new(source, count, |i| (i as f32 / top as f32).min(1.0))
        }
    }

    /// Whether any value is brighter than white.
    pub fn goes_past_white(&self) -> bool {
        self.light.iter().any(|light| light[self.top] > 1.01)
    }

    /// Every value there is as light, for one channel after the other.
    pub fn light(&self) -> Vec<f32> {
        self.light
            .iter()
            .flat_map(|light| &**light)
            .copied()
            .collect()
    }

    /// The three channels' values, of which there have to be `N`.
    pub fn values<const N: usize>(&self) -> [&[f32; N]; 3] {
        let get = |c: usize| {
            self.light[c]
                .as_slice()
                .try_into()
                .expect("a table of the sample's size")
        };
        [get(0), get(1), get(2)]
    }
}

/// What comes after the name of a space that is only taken for granted.
pub const ASSUMED: &str = ", assumed, as the file doesn't say";

impl Source {
    pub fn named(space: Named) -> Source {
        let source =
            Source::from_profile(space.profile(), space.name().into()).expect("a built-in profile");
        Source {
            said: Said::Name(space),
            ..source
        }
    }

    /// For a file that doesn't say what it is in.
    pub fn assumed(space: Named) -> Source {
        Source {
            said: Said::Nothing(space),
            ..Source::named(space)
        }
    }

    /// For one in floating point that doesn't say, which is as good as always
    /// light.
    pub fn assumed_light(space: Named) -> Source {
        let source = Source::linear(space);
        Source {
            name: source.name + ASSUMED,
            ..source
        }
    }

    /// Light already, in the given space's primaries.
    pub fn linear(space: Named) -> Source {
        Source {
            name: format!("{} linear", space.name()),
            kind: Kind::Curves([Curve::linear(), Curve::linear(), Curve::linear()]),
            to_xyz: colorants(&space.profile()),
            said: Said::Otherwise,
        }
    }

    /// Film the way scanners measure it: 10 bits in steps of 0.002 of its
    /// density, in which 685 is a white card and 95 as dark as film gets.
    pub fn film() -> Source {
        let light = |step: f32| 10f32.powf((step - 685.0) * 0.002 / 0.6);
        let dark = light(95.0);
        let curve = Curve::of(move |v| ((light(v * 1023.0) - dark) / (1.0 - dark)).max(0.0));
        Source {
            name: "film density".into(),
            kind: Kind::Curves([curve.clone(), curve.clone(), curve]),
            ..Source::linear(Named::Srgb)
        }
    }

    /// Light already, in primaries and a white given as xy.
    pub fn light(xy: [[f64; 2]; 4]) -> Option<Source> {
        let near = |space: &[[f64; 2]; 4]| {
            let pairs = space.iter().flatten().zip(xy.iter().flatten());
            pairs.into_iter().all(|(a, b)| (a - b).abs() < 1e-3)
        };
        if let Some(space) = Named::ALL.into_iter().find(|s| near(&s.primaries())) {
            return Some(Source::linear(space));
        }
        const WHITE: [f64; 2] = [0.32168, 0.33767];
        const FILM: [(&str, [[f64; 2]; 4]); 2] = [
            (
                "ACES 2065-1",
                [[0.7347, 0.2653], [0.0, 1.0], [0.0001, -0.077], WHITE],
            ),
            (
                "ACEScg",
                [[0.713, 0.293], [0.165, 0.83], [0.128, 0.044], WHITE],
            ),
        ];
        let known = FILM.iter().find(|(_, space)| near(space));
        Some(Source {
            name: known.map_or("its own primaries, linear", |f| f.0).into(),
            to_xyz: adapted(xy)?,
            ..Source::linear(Named::Srgb)
        })
    }

    /// The space of a `Screen::of` the same.
    pub fn of(xy: [[f64; 2]; 4]) -> Option<Source> {
        Source::from_profile(of_primaries(xy)?, "its own primaries".into())
    }

    /// XYZ as it is, in which the white given as xy is to look white.
    pub fn xyz([x, y]: [f64; 2]) -> Source {
        Source {
            name: "XYZ".into(),
            to_xyz: to_d50([x / y, 1.0, (1.0 - x - y) / y]),
            ..Source::linear(Named::Srgb)
        }
    }

    pub fn from_icc(icc: &[u8]) -> Option<Source> {
        let profile = ColorProfile::new_from_slice(icc).ok()?;
        let name = description(&profile).unwrap_or_else(|| "embedded profile".into());
        // One for HDR says which kind by number, next to tables for programs
        // that know no HDR.
        if let Some(cicp) = &profile.cicp
            && matches!(
                cicp.transfer_characteristics,
                TransferCharacteristics::Smpte2084 | TransferCharacteristics::Hlg
            )
            && names_primaries(cicp.color_primaries as u8)
            && let Some(source) = Source::from_cicp(
                cicp.color_primaries as u8,
                cicp.transfer_characteristics as u8,
            )
        {
            return Some(Source { name, ..source });
        }
        let source = Source::from_profile(profile, name)?;
        Some(Source {
            said: Said::Icc(Arc::new(icc.to_vec())),
            ..source
        })
    }

    pub fn from_profile(profile: ColorProfile, name: String) -> Option<Source> {
        if profile.color_space == DataColorSpace::Gray {
            let mut curve = Curve::from_trc(profile.gray_trc.as_ref()?)?;
            if profile.pcs == DataColorSpace::Lab {
                // Its curve leads to lightness, not to light.
                curve = Curve::of(move |v| {
                    xyz_of_lab([f64::from(curve.at(v)) * 100.0, 0.0, 0.0])[1] as f32
                });
            }
            return Some(Source {
                name,
                kind: Kind::Curves([curve.clone(), curve.clone(), curve]),
                // Greys sit on every space's own axis.
                to_xyz: colorants(&Named::Srgb.profile()),
                said: Said::Otherwise,
            });
        }
        let (kind, to_xyz) = match ToXyz::new(&profile) {
            Some(table) => (Kind::Table(Arc::new(table)), prophoto()),
            None => (Kind::Curves(matrix_curves(&profile)?), colorants(&profile)),
        };
        Some(Source {
            name,
            kind,
            to_xyz,
            said: Said::Otherwise,
        })
    }

    /// The code points of ITU-T H.273, as PNG, AVIF and JPEG XL carry them.
    pub fn from_cicp(primaries: u8, transfer: u8) -> Option<Source> {
        let primaries = if names_primaries(primaries) {
            primaries
        } else {
            1
        };
        let color_primaries = CicpColorPrimaries::try_from(primaries).ok()?;
        let transfer_characteristics = TransferCharacteristics::try_from(transfer).ok()?;
        let profile = ColorProfile::new_from_cicp(CicpProfile {
            color_primaries,
            transfer_characteristics,
            matrix_coefficients: MatrixCoefficients::Identity,
            full_range: true,
        });
        let space = match primaries {
            1 => "Rec. 709 primaries",
            9 => "Rec. 2020 primaries",
            11 => "DCI-P3 primaries",
            12 => "Display P3 primaries",
            _ => "other primaries",
        };
        let curve = match transfer {
            8 => Curve::linear(),
            13 => Curve::from_trc(Named::Srgb.profile().red_trc.as_ref()?)?,
            16 => Curve::pq(),
            18 => Curve::hlg(),
            _ => Curve::from_trc(profile.red_trc.as_ref()?)?,
        };
        let how = match transfer {
            8 => "linear",
            13 => "sRGB curve",
            16 => "PQ (HDR)",
            18 => "HLG (HDR)",
            _ => "its own curve",
        };
        Some(Source {
            name: match (primaries, transfer) {
                (1, 13) => Named::Srgb.name().into(),
                (12, 13) => Named::DisplayP3.name().into(),
                _ => format!("{space}, {how}"),
            },
            kind: Kind::Curves([curve.clone(), curve.clone(), curve]),
            to_xyz: colorants(&profile),
            said: Said::Cicp([primaries, transfer]),
        })
    }

    /// PNG's own way of saying it without a profile: gamma, and the primaries
    /// and white as xy.
    pub fn from_gamma(gamma: f32, primaries: Option<[[f64; 2]; 4]>) -> Option<Source> {
        if !(0.1..=10.0).contains(&gamma) {
            return None;
        }
        let to_xyz = match primaries {
            Some(xy) => adapted(xy)?,
            None => colorants(&Named::Srgb.profile()),
        };
        let curve = Curve::of(move |v: f32| v.max(0.0).powf(gamma));
        Some(Source {
            name: format!("gamma {gamma:.2}"),
            kind: Kind::Curves([curve.clone(), curve.clone(), curve]),
            to_xyz,
            said: Said::Otherwise,
        })
    }

    /// Whether the file's profile is one for greys, which only a picture of
    /// one channel can have.
    pub fn is_gray(&self) -> bool {
        matches!(&self.said, Said::Icc(icc) if icc.get(16..20) == Some(b"GRAY"))
    }

    /// Whether it is one for HDR, whose highest value is far brighter than
    /// white.
    pub fn is_hdr(&self) -> bool {
        matches!(&self.kind, Kind::Curves([curve, ..]) if curve.at(1.0) > 1.01)
    }

    /// Whether it has a space's primaries, whatever the file calls it.
    pub fn has_primaries_of(&self, space: Named) -> bool {
        let (own, space) = (self.to_xyz.as_flattened(), colorants(&space.profile()));
        let mut pairs = own.iter().zip(space.as_flattened());
        matches!(self.kind, Kind::Curves(_)) && pairs.all(|(a, b)| (a - b).abs() < 2e-3)
    }

    /// Whether it is light as high dynamic range files have it.
    pub fn is_scrgb(&self) -> bool {
        matches!(&self.kind, Kind::Curves(curves) if curves.iter().all(Curve::is_straight))
            && self.has_primaries_of(Named::Srgb)
    }

    /// A profile that says what space this is, for RGB: the file's own, or
    /// one made up for a space it said in another way. `None` for light
    /// brighter than white, and for ink.
    pub fn rgb_icc(&self) -> Option<Vec<u8>> {
        if let Said::Icc(icc) = &self.said
            && !self.is_gray()
        {
            return Some(icc.to_vec());
        }
        let Kind::Curves(curves) = &self.kind else {
            return None;
        };
        if self.is_hdr() {
            return None;
        }
        if let Said::Name(space) | Said::Nothing(space) = self.said {
            return space.profile().encode().ok();
        }
        let mut profile = Named::Srgb.profile();
        set_colorants(&mut profile, self.to_xyz);
        let sampled = |curve: &Curve| {
            let value =
                |i: u32| (curve.at(i as f32 / 4095.0).clamp(0.0, 1.0) * 65535.0).round() as u16;
            Some(ToneReprCurve::Lut((0..4096).map(value).collect()))
        };
        // A formula takes next to no room, and samples 24 KB in every file.
        let formula = match self.said {
            Said::Cicp([_, 1 | 6 | 14 | 15]) => Some(Named::Rec2020.curve()),
            Said::Cicp([_, 13]) => Some(Named::Srgb.curve()),
            _ => None,
        };
        if let Some(formula) = formula {
            set_curve(&mut profile, ToneReprCurve::Parametric(formula));
        } else {
            profile.red_trc = sampled(&curves[0]);
            profile.green_trc = sampled(&curves[1]);
            profile.blue_trc = sampled(&curves[2]);
        }
        profile.description = localized(&self.name);
        profile.encode().ok()
    }
}

/// A space to write a picture in.
pub struct Target {
    pub icc: Vec<u8>,
    /// From XYZ to the light `row` takes.
    pub from_xyz: Matrix,
    way: Back,
}

enum Back {
    /// Light to values, over its square root.
    Curves([Arc<Vec<f32>>; 3]),
    /// One value at a time, for light that goes past white.
    Formula(fn(f32) -> f32),
    Hlg,
    /// XYZ to values.
    Table(FromXyz),
}

impl Target {
    pub fn named(space: Named) -> Target {
        let icc = space.profile().encode().expect("a built-in profile");
        Target::from_icc(&icc).expect("a built-in profile")
    }

    /// A space for HDR, which files name by a number instead of a profile.
    pub fn hdr(source: &Source) -> Option<Target> {
        let formula = match source.said {
            Said::Cicp([_, 16]) => Back::Formula(Curve::to_pq),
            Said::Cicp([_, 18]) => Back::Hlg,
            _ => return None,
        };
        Some(Target {
            icc: Vec::new(),
            from_xyz: inverse(source.to_xyz)?,
            way: formula,
        })
    }

    /// For RGB, as that is what pictures are written in.
    pub fn from_icc(icc: &[u8]) -> Option<Target> {
        // Told before it is read, as one for ink has megabytes of tables.
        if icc.get(16..20) != Some(b"RGB ") {
            return None;
        }
        let profile = ColorProfile::new_from_slice(icc).ok()?;
        let icc = icc.to_vec();
        if let Some(table) = FromXyz::new(&profile) {
            return Some(Target {
                icc,
                from_xyz: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                way: Back::Table(table),
            });
        }
        let [r, g, b] = matrix_curves(&profile)?;
        let red = Arc::new(inverted(&r, FINE));
        let other = |curve: &Curve| {
            if curve.same_as(&r) {
                Arc::clone(&red)
            } else {
                Arc::new(inverted(curve, FINE))
            }
        };
        Some(Target {
            icc,
            from_xyz: inverse(colorants(&profile))?,
            way: Back::Curves([Arc::clone(&red), other(&g), other(&b)]),
        })
    }

    /// Light as this space's values, 0 to 1, three channels at a time.
    pub fn row(&self, light: &mut [f32]) {
        match &self.way {
            Back::Curves(curves) => {
                for pixel in light.as_chunks_mut::<3>().0 {
                    for (v, curve) in pixel.iter_mut().zip(curves) {
                        let at = v.clamp(0.0, 1.0).sqrt() * (FINE - 1) as f32;
                        let low = (at as usize).min(FINE - 2);
                        *v = curve[low] + (curve[low + 1] - curve[low]) * (at - low as f32);
                    }
                }
            }
            Back::Formula(formula) => light.iter_mut().for_each(|v| *v = formula(*v)),
            Back::Hlg => {
                for pixel in light.as_chunks_mut::<3>().0 {
                    *pixel = off_screen(pixel.map(|v| v.max(0.0))).map(Curve::to_hlg);
                }
            }
            Back::Table(table) => {
                for pixel in light.as_chunks_mut::<3>().0 {
                    let [r, g, b, _] = table.run(pixel.map(f64::from));
                    *pixel = [r, g, b];
                }
            }
        }
    }
}

/// Light in a space that ends at white, for a picture whose brightest is
/// `peak`: up to half of white it stays as it is, and from there on it rolls
/// off, so that the brightest ends up white. All three colours go by the
/// highest of them, which keeps the hue. draw.wgsl does the same.
pub fn roll_off(light: &mut [f32; 3], peak: f32) {
    let most = light[0].max(light[1]).max(light[2]);
    if peak <= 1.0 || most <= 0.5 {
        return;
    }
    let (over, last) = (most * 2.0 - 1.0, peak * 2.0 - 1.0);
    let rolled = 0.5 + 0.5 * over * (1.0 + over / (last * last)) / (1.0 + over);
    *light = light.map(|v| v * rolled / most);
}

/// Entries in a curve that 16 bits come out of.
const FINE: usize = 65536;

/// Turns pixels of a space `Kind::Table` holds into light, in ProPhoto's
/// primaries, which take in every colour ink and film have.
pub struct Convert {
    table: Arc<ToXyz>,
    from_xyz: Matrix,
}

impl Convert {
    pub fn new(table: &Arc<ToXyz>, channels: usize) -> Option<Convert> {
        (table.channels == channels).then_some(Convert {
            table: Arc::clone(table),
            from_xyz: inverse(prophoto())?,
        })
    }

    /// `from` has the space's channels, 0 to 1; `to` gets three per pixel.
    pub fn run(&self, from: &[f32], to: &mut [f32]) {
        let channels = self.table.channels;
        debug_assert_eq!(from.len() / channels, to.len() / 3);
        // Pictures with ink are often pages, and mostly of a few colours.
        let (mut last, mut light) = ([f32::NAN; 4], [0f32; 3]);
        for (from, to) in from.chunks_exact(channels).zip(to.as_chunks_mut().0) {
            let mut values = Values::default();
            values[..channels].copy_from_slice(from);
            if values != last {
                light = apply(&self.from_xyz, self.table.run(values)).map(|v| v as f32);
                last = values;
            }
            *to = light;
        }
    }
}

/// A screen, or what stands in for one.
#[derive(Clone)]
pub struct Screen {
    pub from_xyz: Matrix,
    pub curve: Vec<[f32; 4]>,
    pub cube: Option<Vec<[f32; 4]>>,
}

impl Screen {
    pub fn named(space: Named) -> Screen {
        Screen::from_profile(&space.profile()).expect("a built-in profile")
    }

    pub fn from_icc(icc: &[u8]) -> Option<Screen> {
        Screen::from_profile(&ColorProfile::new_from_slice(icc).ok()?)
    }

    /// One of which no more is known than its primaries and white, as xy.
    pub fn of(xy: [[f64; 2]; 4]) -> Option<Screen> {
        Screen::from_profile(&of_primaries(xy)?)
    }

    /// Whether a picture's values, of so many levels, are this screen's own
    /// already, each of them landing on itself.
    pub fn has(&self, source: &Source, levels: u32) -> bool {
        let Kind::Curves(curves) = &source.kind else {
            return false;
        };
        let turned = multiply(&self.from_xyz, &source.to_xyz);
        let same = (0..9).all(|i| (turned[i / 3][i % 3] - f64::from(i % 4 == 0)).abs() < 2e-4);
        // Fewer than all of them tell two curves apart.
        const STEPS: u16 = 32;
        same && self.cube.is_none()
            && (0..=STEPS).all(|n| {
                let value = f32::from(n) / f32::from(STEPS);
                let light = curves.each_ref().map(|curve| f64::from(curve.at(value)));
                let back = self.encode(apply(&source.to_xyz, light));
                back.iter()
                    .all(|b| (b - value).abs() * (levels - 1) as f32 <= 0.25)
            })
    }

    pub fn from_profile(profile: &ColorProfile) -> Option<Screen> {
        if profile.color_space != DataColorSpace::Rgb {
            return None;
        }
        if let Some(table) = FromXyz::new(profile) {
            return Screen::from_table(profile, &table);
        }
        let curves = matrix_curves(profile)?;
        let channel = curves.each_ref().map(|curve| inverted(curve, CURVE));
        let curve = (0..CURVE)
            .map(|i| [channel[0][i], channel[1][i], channel[2][i], 1.0])
            .collect();
        Some(Screen {
            from_xyz: inverse(colorants(profile))?,
            curve,
            cube: None,
        })
    }

    /// The curves are those of the greys and lead to a place along the cube's
    /// sides, not to a value yet. So greys come out as finely as the profile
    /// has them, and the cube is close to straight, which a few points are
    /// enough for.
    fn from_table(profile: &ColorProfile, table: &FromXyz) -> Option<Screen> {
        let to_xyz = match ToXyz::new(profile) {
            Some(back) => {
                let one = |c: usize| {
                    let mut values = Values::default();
                    values[c] = 1.0;
                    back.run(values)
                };
                let full = [one(0), one(1), one(2)];
                let m = [0, 1, 2].map(|i| full.map(|xyz| xyz[i]));
                // Each measured on its own, they only nearly add up to white.
                let scale = apply(&inverse(m)?, D50);
                m.map(|row| [row[0] * scale[0], row[1] * scale[1], row[2] * scale[2]])
            }
            None => colorants(profile),
        };
        let from_xyz = inverse(to_xyz)?;
        let grey = |i: usize| {
            let root = i as f64 / (CURVE - 1) as f64;
            table.run(D50.map(|v| v * root * root))
        };
        let (black, white) = (grey(0), grey(CURVE - 1));
        if (0..3).any(|c| white[c] - black[c] < 0.1) {
            return None;
        }
        let mut curve = vec![[0.0, 0.0, 0.0, 1.0f32]; CURVE];
        for i in 1..CURVE {
            let values = grey(i);
            for c in 0..3 {
                let along = (values[c] - black[c]) / (white[c] - black[c]);
                curve[i][c] = along.clamp(curve[i - 1][c], 1.0);
            }
        }
        let light = |c: usize, n: usize| {
            let along = n as f32 / (CUBE - 1) as f32;
            let above = curve.partition_point(|v| v[c] < along).clamp(1, CURVE - 1);
            let (low, high) = (curve[above - 1][c], curve[above][c]);
            let part = if high > low {
                (along - low) / (high - low)
            } else {
                1.0
            };
            (((above - 1) as f64 + f64::from(part)) / (CURVE - 1) as f64).powi(2)
        };
        let steps = [0, 1, 2].map(|c| (0..CUBE).map(|n| light(c, n)).collect::<Vec<f64>>());
        let cube = (0..CUBE.pow(3))
            .into_par_iter()
            .map(|i| {
                let [r, g, b] = place(i);
                let [r, g, b, _] =
                    table.run(apply(&to_xyz, [steps[0][r], steps[1][g], steps[2][b]]));
                [r, g, b, 1.0]
            })
            .collect();
        Some(Screen {
            from_xyz,
            curve,
            cube: Some(cube),
        })
    }

    /// How much of a space's colours it shows, 0 to 1, by the area they take
    /// up in the CIE 1931 diagram, as screens are described by.
    pub fn covers(&self, space: Named) -> f64 {
        let Some(own) = inverse(self.from_xyz).map(|m| corners(&m)) else {
            return 0.0;
        };
        let all = corners(&colorants(&space.profile()));
        let way_round = area(&own).signum();
        let mut both = all.to_vec();
        for i in 0..3 {
            both = cut(&both, own[i], own[(i + 1) % 3], way_round);
        }
        (area(&both) / area(&all)).abs()
    }

    /// What the GPU does with a colour, on the CPU: for the value under the
    /// pointer, and for the tests that hold the two together.
    pub fn encode(&self, xyz: [f64; 3]) -> [f32; 3] {
        let light = apply(&self.from_xyz, xyz);
        let mut out = [0f32; 3];
        for (c, out) in out.iter_mut().enumerate() {
            let at = (light[c].clamp(0.0, 1.0).sqrt() * (CURVE - 1) as f64) as f32;
            let low = (at as usize).min(CURVE - 2);
            let part = at - low as f32;
            *out = self.curve[low][c] * (1.0 - part) + self.curve[low + 1][c] * part;
        }
        match &self.cube {
            Some(cube) => tetrahedral(cube, out),
            None => out,
        }
    }
}

/// Where the entries of a cube are along its three sides.
fn place(i: usize) -> [usize; 3] {
    [i % CUBE, i / CUBE % CUBE, i / CUBE / CUBE]
}

/// Where a space's primaries are in the CIE 1931 diagram, next to a white of
/// D65, as those of screens are given.
fn corners(to_xyz: &Matrix) -> [[f64; 2]; 3] {
    const SRGB_TO_D65: Matrix = [
        [0.412_456_4, 0.357_576_1, 0.180_437_5],
        [0.212_672_9, 0.715_152_2, 0.072_175_0],
        [0.019_333_9, 0.119_192_0, 0.950_304_1],
    ];
    let to_xyz = multiply(&multiply(&SRGB_TO_D65, &scrgb_from_xyz()), to_xyz);
    [0, 1, 2].map(|c| {
        let [x, y, z] = to_xyz.map(|row| row[c]);
        [x / (x + y + z), y / (x + y + z)]
    })
}

/// Below 0 for corners that go around clockwise.
fn area(shape: &[[f64; 2]]) -> f64 {
    let after = shape.iter().cycle().skip(1);
    let twice: f64 = shape
        .iter()
        .zip(after)
        .map(|(a, b)| a[0] * b[1] - b[0] * a[1])
        .sum();
    twice / 2.0
}

/// The part of a shape on one side of a line: the left, or the right for a
/// `side` below 0.
fn cut(shape: &[[f64; 2]], from: [f64; 2], to: [f64; 2], side: f64) -> Vec<[f64; 2]> {
    let inside = |p: [f64; 2]| {
        side * ((to[0] - from[0]) * (p[1] - from[1]) - (to[1] - from[1]) * (p[0] - from[0]))
    };
    let mut out = Vec::new();
    for (i, &p) in shape.iter().enumerate() {
        let next = shape[(i + 1) % shape.len()];
        let (a, b) = (inside(p), inside(next));
        if a >= 0.0 {
            out.push(p);
        }
        if a * b < 0.0 {
            out.push([0, 1].map(|k| p[k] + (next[k] - p[k]) * a / (a - b)));
        }
    }
    out
}

/// Between the four corners of the tetrahedron a colour falls in, which keeps
/// greys on the cube's grey diagonal.
pub fn tetrahedral(cube: &[[f32; 4]], at: [f32; 3]) -> [f32; 3] {
    let scaled = at.map(|v| v.clamp(0.0, 1.0) * (CUBE - 1) as f32);
    let low = scaled.map(|v| (v as usize).min(CUBE - 2));
    let part = [0, 1, 2].map(|c| scaled[c] - low[c] as f32);
    let mut order = [0usize, 1, 2];
    order.sort_by(|&a, &b| part[b].total_cmp(&part[a]));
    let get = |p: [usize; 3]| cube[(p[2] * CUBE + p[1]) * CUBE + p[0]];
    let mut corner = low;
    let mut last = 1.0;
    let mut out = [0f32; 3];
    for step in 0..4 {
        let next = if step < 3 { part[order[step]] } else { 0.0 };
        let value = get(corner);
        for c in 0..3 {
            out[c] += value[c] * (last - next);
        }
        last = next;
        if step < 3 {
            corner[order[step]] += 1;
        }
    }
    out
}

/// Whether a code point stands for primaries. 2 leaves them open and some mean
/// nothing yet, and taken for colours those would make a picture black.
fn names_primaries(code: u8) -> bool {
    matches!(code, 1 | 4..=12 | 22)
}

fn matrix_curves(profile: &ColorProfile) -> Option<[Curve; 3]> {
    let (red, green, blue) = (
        profile.red_trc.as_ref()?,
        profile.green_trc.as_ref()?,
        profile.blue_trc.as_ref()?,
    );
    if let Some(cicp) = &profile.cicp {
        let hdr = match cicp.transfer_characteristics {
            TransferCharacteristics::Smpte2084 => Some(Curve::pq()),
            TransferCharacteristics::Hlg => Some(Curve::hlg()),
            _ => None,
        };
        if let Some(curve) = hdr {
            return Some([curve.clone(), curve.clone(), curve]);
        }
    }
    let first = Curve::from_trc(red)?;
    let other = |trc: &ToneReprCurve| {
        if same_trc(trc, red) {
            Some(first.clone())
        } else {
            Curve::from_trc(trc)
        }
    };
    Some([first.clone(), other(green)?, other(blue)?])
}

fn same_trc(a: &ToneReprCurve, b: &ToneReprCurve) -> bool {
    match (a, b) {
        (ToneReprCurve::Lut(a), ToneReprCurve::Lut(b)) => a == b,
        (ToneReprCurve::Parametric(a), ToneReprCurve::Parametric(b)) => a == b,
        _ => false,
    }
}

/// The value that gives each step of light, found by halving rather than by
/// turning the curve's formula around, as measured curves have none. A curve
/// that dips is read as flat there.
fn inverted(curve: &Curve, count: usize) -> Vec<f32> {
    const STEPS: usize = 1 << 16;
    let mut forward: Vec<f32> = (0..=STEPS)
        .map(|i| curve.at(i as f32 / STEPS as f32))
        .collect();
    for i in 1..forward.len() {
        forward[i] = forward[i].max(forward[i - 1]);
    }
    (0..count)
        .map(|i| {
            let root = i as f64 / (count - 1) as f64;
            let light = (root * root) as f32;
            let above = forward.partition_point(|&v| v < light);
            if above == 0 {
                return 0.0;
            }
            if above > STEPS {
                return 1.0;
            }
            let (low, high) = (forward[above - 1], forward[above]);
            let part = if high > low {
                (light - low) / (high - low)
            } else {
                1.0
            };
            ((above - 1) as f32 + part) / STEPS as f32
        })
        .collect()
}

/// ProPhoto's light to XYZ.
fn prophoto() -> Matrix {
    colorants(&Named::ProPhoto.profile())
}

pub fn colorants(profile: &ColorProfile) -> Matrix {
    let (r, g, b) = (
        profile.red_colorant,
        profile.green_colorant,
        profile.blue_colorant,
    );
    [[r.x, g.x, b.x], [r.y, g.y, b.y], [r.z, g.z, b.z]]
}

/// Linear sRGB out of XYZ, going on past 0 and 1: what macOS, Windows and
/// Wayland take when they manage colour themselves.
pub fn scrgb_from_xyz() -> Matrix {
    inverse(colorants(&Named::Srgb.profile())).expect("sRGB's matrix")
}

/// How much each of three primaries adds to the brightness of white.
pub fn weights(xy: [[f64; 2]; 4]) -> Option<[f64; 3]> {
    native(xy).map(|(m, _)| m[1])
}

/// Primaries and white given as xy, white last, adapted to D50.
fn adapted(xy: [[f64; 2]; 4]) -> Option<Matrix> {
    let (native, white) = native(xy)?;
    Some(multiply(&to_d50(white), &native))
}

/// Takes a white to D50's, and all other colours with it (Bradford).
fn to_d50(white: [f64; 3]) -> Matrix {
    const BRADFORD: Matrix = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    let (from, to) = (apply(&BRADFORD, white), apply(&BRADFORD, D50));
    let mut cone = BRADFORD;
    for (i, row) in cone.iter_mut().enumerate() {
        *row = row.map(|v| v * to[i] / from[i]);
    }
    multiply(&inverse(BRADFORD).expect("Bradford's matrix"), &cone)
}

/// From light in the given primaries to XYZ, and their white there.
fn native(xy: [[f64; 2]; 4]) -> Option<(Matrix, [f64; 3])> {
    // A primary may lie anywhere, as those of XYZ itself and of ACES do, and
    // only the white has to be a colour one can see.
    let [r, g, b, [x, y, z]] = xy.map(|[x, y]| [x, y, 1.0 - x - y]);
    if y.is_nan() || y < 1e-6 {
        return None;
    }
    let white = [x / y, 1.0, z / y];
    let columns = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
    let scale = apply(&inverse(columns)?, white);
    let native = columns.map(|row| [row[0] * scale[0], row[1] * scale[1], row[2] * scale[2]]);
    Some((native, white))
}

/// What a profile calls itself.
pub fn title(icc: &[u8]) -> Option<String> {
    description(&ColorProfile::new_from_slice(icc).ok()?)
}

pub fn description(profile: &ColorProfile) -> Option<String> {
    let text = match profile.description.as_ref()? {
        ProfileText::PlainString(text) => text.clone(),
        ProfileText::Localizable(all) => all
            .iter()
            .find(|t| t.language == "en")
            .or(all.first())?
            .value
            .clone(),
        ProfileText::Description(text) => {
            if text.ascii_string.trim_matches('\0').trim().is_empty() {
                text.unicode_string.clone()
            } else {
                text.ascii_string.clone()
            }
        }
    };
    let text = text.trim_matches('\0').trim();
    (!text.is_empty()).then(|| text.to_string())
}

pub fn apply(m: &Matrix, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

pub fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    [0, 1, 2].map(|i| [0, 1, 2].map(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

pub fn inverse(m: Matrix) -> Option<Matrix> {
    let minor = |a: usize, b: usize, c: usize, d: usize| m[a][b] * m[c][d] - m[a][d] * m[c][b];
    let det =
        m[0][0] * minor(1, 1, 2, 2) - m[0][1] * minor(1, 0, 2, 2) + m[0][2] * minor(1, 0, 2, 1);
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let mut out = [[0.0; 3]; 3];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            let (a, b) = ((j + 1) % 3, (j + 2) % 3);
            let (c, d) = ((i + 1) % 3, (i + 2) % 3);
            *v = (m[a][c] * m[b][d] - m[a][d] * m[b][c]) / det;
        }
    }
    Some(out)
}

/// Lab, D50 as in print, as light in ProPhoto's primaries.
pub fn lab(lab: [f32; 3]) -> [f32; 3] {
    static FROM_XYZ: std::sync::LazyLock<Matrix> =
        std::sync::LazyLock::new(|| inverse(prophoto()).expect("ProPhoto's matrix"));
    apply(&FROM_XYZ, xyz_of_lab(lab.map(f64::from))).map(|v| v as f32)
}

/// Where Lab's cube root gives way to a straight line.
const BEND: f64 = 6.0 / 29.0;

pub fn xyz_of_lab([l, a, b]: [f64; 3]) -> [f64; 3] {
    let y = (l + 16.0) / 116.0;
    let part = |v: f64| {
        if v > BEND {
            v * v * v
        } else {
            (v - 4.0 / 29.0) * 3.0 * BEND * BEND
        }
    };
    let xyz = [y + a / 500.0, y, y - b / 200.0].map(part);
    [0, 1, 2].map(|i| xyz[i] * D50[i])
}

pub fn lab_of_xyz(xyz: [f64; 3]) -> [f64; 3] {
    let [x, y, z] = [0, 1, 2].map(|i| {
        let v = xyz[i] / D50[i];
        if v > BEND * BEND * BEND {
            v.cbrt()
        } else {
            v / (3.0 * BEND * BEND) + 4.0 / 29.0
        }
    });
    [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
}

/// Another screen, or a printer, to preview the picture as it would come out
/// there.
pub struct Proof {
    /// XYZ to its light, and back.
    pub to: Matrix,
    pub from: Matrix,
    /// For one that isn't matrix and curves: what each colour becomes on it,
    /// in ProPhoto's primaries to the power of 1 / 1.8 on both sides, and so
    /// `to` and `from` are ProPhoto's. The fourth is how far from it that is,
    /// as a distance in Lab.
    pub cube: Option<Vec<[f32; 4]>>,
}

impl Proof {
    pub fn named(space: Named) -> Proof {
        Proof::from_profile(&space.profile()).expect("a built-in profile")
    }

    pub fn from_icc(icc: &[u8]) -> Option<Proof> {
        Proof::from_profile(&ColorProfile::new_from_slice(icc).ok()?)
    }

    fn from_profile(profile: &ColorProfile) -> Option<Proof> {
        let Some(there) = FromXyz::new(profile) else {
            let (to, from) = match profile.color_space {
                DataColorSpace::Rgb => (inverse(colorants(profile))?, colorants(profile)),
                // How bright a colour is, as that much white.
                DataColorSpace::Gray => (
                    [[0.0, 1.0, 0.0]; 3],
                    [[D50[0], 0.0, 0.0], [0.0, D50[1], 0.0], [0.0, 0.0, D50[2]]],
                ),
                _ => return None,
            };
            return Some(Proof {
                to,
                from,
                cube: None,
            });
        };
        let back = ToXyz::new(profile)?;
        let from = prophoto();
        let to = inverse(from)?;
        let cube = (0..CUBE.pow(3))
            .into_par_iter()
            .map(|i| {
                let light = place(i).map(|n| (n as f64 / (CUBE - 1) as f64).powf(1.8));
                let xyz = apply(&from, light);
                let values = there.run(xyz);
                // Its black is shown as light as it is there, which is no
                // reason to call the dark shades lost.
                let seen = apply(&to, back.measured(values));
                let (was, is) = (lab_of_xyz(xyz), lab_of_xyz(back.run(values)));
                let off: f64 = (0..3).map(|c| (was[c] - is[c]).powi(2)).sum();
                let [r, g, b] = seen.map(|v| v.clamp(0.0, 1.0).powf(1.0 / 1.8) as f32);
                [r, g, b, off.sqrt() as f32]
            })
            .collect();
        Some(Proof {
            to,
            from,
            cube: Some(cube),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A colour of one space as another's values, the way the GPU gets there.
    fn convert(source: &Source, screen: &Screen, value: [u16; 3]) -> [f32; 3] {
        let Kind::Curves(curves) = &source.kind else {
            panic!("{} has curves", source.name)
        };
        let light = [0, 1, 2].map(|c| f64::from(curves[c].at(f32::from(value[c]) / 65535.0)));
        screen.encode(apply(&source.to_xyz, light))
    }

    fn named(name: &str) -> Named {
        match name {
            "srgb" => Named::Srgb,
            "adobe" => Named::AdobeRgb,
            "p3" => Named::DisplayP3,
            "dci" => Named::DciP3,
            "rec2020" => Named::Rec2020,
            "romm" => Named::ProPhoto,
            _ => panic!("{name}"),
        }
    }

    /// A measured black is light too, here a thousandth of white's.
    #[test]
    fn hlg_brightens_all_three_colours_alike() {
        let full = 1000.0 / HDR_WHITE;
        // Red alone is 0.2627 of white's brightness.
        let [red, green, blue] = on_screen([full, 0.0, 0.0]);
        assert!((red - full * 0.2627f32.powf(0.2)).abs() < 1e-3, "{red}");
        assert_eq!([green, blue], [0.0; 2]);
        for scene in [[0.0; 3], [0.1; 3], [full; 3], [full, 0.3, 0.01]] {
            let back = off_screen(on_screen(scene));
            let far = (0..3)
                .map(|i| (back[i] - scene[i]).abs())
                .fold(0.0, f32::max);
            assert!(far < 1e-3, "{scene:?} {back:?}");
        }
    }

    #[test]
    fn a_curve_that_starts_above_nothing_keeps_the_darkest_shades_apart() {
        let mut profile = Named::Srgb.profile();
        let light = |i: u32| 0.001 + 0.999 * (f64::from(i) / 1023.0).powf(2.2);
        let curve = (0..1024).map(|i| (light(i) * 65535.0).round() as u16);
        set_curve(&mut profile, ToneReprCurve::Lut(curve.collect()));
        let screen = Screen::from_profile(&profile).unwrap();
        let grey = |i: u16| convert(&Source::named(Named::Srgb), &screen, [i * 257; 3])[1] * 255.0;
        assert_eq!(grey(0), 0.0);
        for i in 1..=255 {
            assert!(grey(i) > grey(i - 1) + 0.4, "{i}: {}", grey(i));
        }
        assert!(grey(255) > 254.9);
    }

    #[test]
    fn a_screen_covers_the_spaces_that_fit_in_its_own() {
        let percent = |screen: Named, space: Named| {
            (Screen::named(screen).covers(space) * 1000.0).round() / 10.0
        };
        for space in Named::ALL {
            assert_eq!(percent(space, space), 100.0, "{space:?}");
        }
        assert_eq!(percent(Named::Rec2020, Named::Srgb), 100.0);
        assert_eq!(percent(Named::AdobeRgb, Named::Srgb), 100.0);
        // The triangles' areas in the diagram, 0.112 of 0.151 and of 0.152.
        assert!((73.0..75.0).contains(&percent(Named::Srgb, Named::AdobeRgb)));
        assert!((73.0..75.0).contains(&percent(Named::Srgb, Named::DisplayP3)));
        // Neither holds the other: Display P3 has less green, more red.
        assert!((85.0..95.0).contains(&percent(Named::DisplayP3, Named::AdobeRgb)));
    }

    /// testdata/colors.csv holds colours lcms2 converted, at 16 bits.
    #[test]
    fn colours_come_out_as_lcms2_has_them() {
        let spaces: HashMap<Named, (Source, Screen)> = Named::ALL
            .into_iter()
            .map(|space| (space, (Source::named(space), Screen::named(space))))
            .collect();
        for line in include_str!("../testdata/colors.csv").lines() {
            let mut parts = line.split(',');
            let mut space = || &spaces[&named(parts.next().unwrap())];
            let ((from, _), (back, to)) = (space(), space());
            let v: Vec<u16> = parts.map(|v| v.parse().unwrap()).collect();
            let got = convert(from, to, [v[0], v[1], v[2]]);
            let Kind::Curves(curves) = &back.kind else {
                panic!("{} has curves", back.name)
            };
            for c in 0..3 {
                let want = f32::from(v[3 + c]) / 65535.0;
                // Next to black a curve is so steep that the last digit of a
                // profile's numbers moves the value, though not the light.
                let light = (curves[c].at(got[c]) - curves[c].at(want)).abs();
                assert!(
                    (got[c] - want).abs() < 0.75 / 1023.0 || light < 3e-5,
                    "{line}: {got:?}"
                );
            }
        }
    }

    #[test]
    fn a_profile_made_for_code_points_is_short_and_means_the_same() {
        for [primaries, transfer] in [[1, 1], [9, 14], [12, 13]] {
            let source = Source::from_cicp(primaries, transfer).unwrap();
            let icc = source.rgb_icc().unwrap();
            assert!(icc.len() < 1000, "{} bytes", icc.len());
            let again = Source::from_icc(&icc).unwrap();
            let (Kind::Curves([had, ..]), Kind::Curves([has, ..])) = (&source.kind, &again.kind)
            else {
                panic!("both have curves")
            };
            for v in (0..=100).map(|i| i as f32 / 100.0) {
                let (had, has) = (had.at(v), has.at(v));
                // Rec. 709's constants are rounded in more ways than one.
                assert!((had - has).abs() < 3e-4, "{has} for {had} at {v}");
            }
            for (had, has) in source.to_xyz.iter().zip(&again.to_xyz) {
                assert!(had.iter().zip(has).all(|(a, b)| (a - b).abs() < 1e-4));
            }
        }
    }

    #[test]
    fn a_screen_has_a_pictures_values_only_if_the_curves_agree_too() {
        let screen = Screen::named(Named::Srgb);
        let grey = |gamma: f32| {
            let mut profile = Named::Srgb.profile();
            set_curve(&mut profile, ToneReprCurve::Parametric(vec![gamma]));
            Source::from_profile(profile, "grey".into()).unwrap()
        };
        assert!(screen.has(&Source::named(Named::Srgb), 256));
        assert!(screen.has(&Source::from_cicp(1, 13).unwrap(), 256));
        for other in [
            grey(1.8),
            grey(2.2),
            grey(1.0),
            Source::named(Named::DisplayP3),
            Source::from_cicp(1, 16).unwrap(),
        ] {
            assert!(!screen.has(&other, 256), "{}", other.name);
        }
        for space in Named::ALL {
            let (screen, source) = (Screen::named(space), Source::named(space));
            assert!(screen.has(&source, 256), "{}", space.name());
        }
    }

    #[test]
    fn colours_named_by_number_have_the_name_people_know() {
        let name = |primaries, transfer| Source::from_cicp(primaries, transfer).unwrap().name;
        assert_eq!(name(1, 13), "sRGB");
        assert_eq!(name(12, 13), "Display P3");
        assert_eq!(name(9, 16), "Rec. 2020 primaries, PQ (HDR)");
    }
}
