//! How GIMP lays one pixel over another: the formulas of its blend modes, the
//! ways two alphas come together, and the kinds of numbers it does either in.

use crate::color::{self, Curve, Kind, Matrix, Named, Source};

/// Red, green and blue, and an alpha they aren't multiplied by.
pub type Pixel = [f32; 4];
type Rgb = [f32; 3];

/// What red, green and blue are numbers of.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Space {
    Light,
    /// Light through the curve of the picture's own profile.
    Own,
    Lab,
    /// Light through sRGB's curve.
    Perceptual,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Normal,
    Dissolve,
    Behind,
    Multiply,
    Screen,
    Overlay,
    Difference,
    Addition,
    Subtract,
    Darken,
    Lighten,
    Hue,
    Saturation,
    Color,
    Value,
    Divide,
    Dodge,
    Burn,
    HardLight,
    SoftLight,
    GrainExtract,
    GrainMerge,
    VividLight,
    PinLight,
    LinearLight,
    HardMix,
    Exclusion,
    LinearBurn,
    LchHue,
    LchChroma,
    LchColor,
    LchLightness,
    LumaDarken,
    LumaLighten,
    Luminance,
    ColorErase,
    Erase,
    Merge,
    Split,
    PassThrough,
    Replace,
}

/// The modes in GIMP's order. Those from before 2.10 come first, once more
/// after them those that go by light.
const OLD: usize = 23;
#[rustfmt::skip]
const MODES: [Mode; 63] = {
    use Mode::*;
    [
        // GIMP's first overlay was soft light in all but name.
        Normal, Dissolve, Behind, Multiply, Screen, SoftLight, Difference, Addition,
        Subtract, Darken, Lighten, Hue, Saturation, Color, Value, Divide, Dodge, Burn,
        HardLight, SoftLight, GrainExtract, GrainMerge, ColorErase,
        Overlay, LchHue, LchChroma, LchColor, LchLightness,
        Normal, Behind, Multiply, Screen, Difference, Addition, Subtract, Darken, Lighten,
        Hue, Saturation, Color, Value, Divide, Dodge, Burn, HardLight, SoftLight,
        GrainExtract, GrainMerge, VividLight, PinLight, LinearLight, HardMix, Exclusion,
        LinearBurn, LumaDarken, LumaLighten, Luminance, ColorErase, Erase, Merge, Split,
        PassThrough, Replace,
    ]
};

/// Where the picture is there after a layer is laid on it: where either was,
/// where it was before, where the layer is, or only where both were.
#[derive(Clone, Copy, PartialEq)]
enum Join {
    Either,
    Below,
    Layer,
    Both,
}

/// How a layer goes over what is below it.
#[derive(Clone, Copy)]
pub struct How {
    pub mode: Mode,
    old: bool,
    join: Join,
    /// What colours are averaged as, and what the mode's formula takes.
    mixed: Space,
    blended: Space,
}

impl Default for How {
    fn default() -> How {
        How::new(28, [0; 3])
    }
}

impl How {
    /// Whether nothing stays of what is below where the layer isn't.
    pub fn clips(&self) -> bool {
        matches!(self.join, Join::Layer | Join::Both)
    }

    /// By GIMP's numbers for the mode and for how, in what space and after
    /// what blending alphas and colours come together: 0 for the mode's usual.
    pub fn new(number: u32, chosen: [u32; 3]) -> How {
        use Mode::*;
        let number = number as usize;
        let mode = MODES.get(number).copied().unwrap_or(Normal);
        let old = number < OLD;
        let space = |chosen: u32, usual: Space| match chosen {
            _ if old => Space::Own,
            1 => Space::Light,
            2 => Space::Own,
            3 => Space::Lab,
            4 => Space::Perceptual,
            _ => usual,
        };
        let mixed = space(chosen[1], Space::Light);
        let usual = match mode {
            Multiply | Addition | Subtract | Divide | LumaDarken | LumaLighten | Luminance
            | ColorErase => Space::Light,
            Hue | Saturation | Color | Value => Space::Own,
            LchHue | LchChroma | LchColor | LchLightness => Space::Lab,
            Darken | Lighten => mixed,
            _ => Space::Perceptual,
        };
        let join = match chosen[0] {
            2 if !old => Join::Below,
            3 if !old => Join::Layer,
            4 if !old => Join::Both,
            0 | 2..=4
                if !matches!(
                    mode,
                    Normal | Dissolve | Behind | Merge | PassThrough | Replace
                ) =>
            {
                Join::Below
            }
            _ => Join::Either,
        };
        How {
            mode,
            old,
            join,
            mixed,
            blended: space(chosen[2], usual),
        }
    }
}

/// Lays pixels over each other in one picture's colours.
pub struct Mixer {
    /// What the picture's numbers are.
    held: Space,
    own: [Both; 3],
    srgb: Both,
    /// Whether these two are the same.
    plain: bool,
    to_xyz: Matrix,
    from_xyz: Matrix,
}

impl Mixer {
    pub fn new(own: &Source, held: Space) -> Mixer {
        let srgb = Source::named(Named::Srgb);
        let curves = |source: &Source| match &source.kind {
            Kind::Curves(curves) => Some(curves.each_ref().map(Both::new)),
            // GIMP takes a space without curves for sRGB while it mixes.
            Kind::Table(_) => None,
        };
        let known = curves(&srgb).expect("sRGB has curves");
        let own_curves = curves(own).unwrap_or_else(|| known.clone());
        let plain = own_curves.iter().all(|own| own.same_as(&known[0]));
        let to_xyz = if matches!(own.kind, Kind::Curves(_)) {
            own.to_xyz
        } else {
            srgb.to_xyz
        };
        let [first, ..] = known;
        Mixer {
            held: if plain && held == Space::Perceptual {
                Space::Own
            } else {
                held
            },
            own: own_curves,
            srgb: first,
            plain,
            from_xyz: color::inverse(to_xyz).unwrap_or(color::scrgb_from_xyz()),
            to_xyz,
        }
    }

    /// Lays a row of a layer, as much of each pixel as `parts` says, over a
    /// row of the picture. With `bare` there is nothing at all below, and the
    /// layer is drawn as it is, whatever its mode.
    pub fn row(
        &self,
        how: &How,
        bare: bool,
        [x, y]: [usize; 2],
        over: &[Pixel],
        parts: &[f32],
        under: &mut [Pixel],
    ) {
        let how = How {
            mixed: self.plainly(how.mixed),
            blended: self.plainly(how.blended),
            ..*how
        };
        let normal = how.mode == Mode::Normal && how.join == Join::Either;
        for (i, ((over, &part), under)) in over.iter().zip(parts).zip(under).enumerate() {
            let a = over[3] * part;
            let whole = |a: f32| [over[0], over[1], over[2], a];
            *under = match how.mode {
                Mode::Dissolve if noise(x + i, y) < a => whole(1.0),
                Mode::Dissolve => *under,
                _ if bare || normal && a >= 1.0 => whole(a),
                _ if normal && a <= 0.0 => *under,
                Mode::PassThrough | Mode::Replace => {
                    let all = under[3] + (over[3] - under[3]) * part;
                    let colors = [rgb(over), rgb(under)];
                    self.average(how.mixed, [a, all - a], colors, all)
                }
                _ => self.mix(&how, over, part, under),
            };
        }
    }

    fn plainly(&self, space: Space) -> Space {
        if self.plain && space == Space::Perceptual {
            Space::Own
        } else {
            space
        }
    }

    fn mix(&self, how: &How, over: &Pixel, part: f32, under: &Pixel) -> Pixel {
        let (a, b) = (over[3] * part, under[3]);
        let blend = || {
            let into = |p: &Pixel| self.turn(self.held, how.blended, rgb(p));
            let (color, left) = self.blend(how, into(under), into(over));
            (self.turn(how.blended, self.held, color), left)
        };
        // Where both are, the mode says what the two make, and how much of it
        // is left. Nothing needs a formula where one isn't there.
        let (both, left) = match how.mode {
            Mode::Normal => (rgb(over), 1.0),
            Mode::Behind | Mode::Merge | Mode::Split => (rgb(under), 1.0),
            Mode::Erase => (rgb(under), 0.0),
            _ if a <= 0.0 || b <= 0.0 => (rgb(under), 1.0),
            _ => blend(),
        };
        let colors = [both, rgb(over), rgb(under)];
        if how.old && !matches!(how.mode, Mode::Normal | Mode::Behind | Mode::ColorErase) {
            let a = b.min(over[3]) * part;
            let all = b + (1.0 - b) * a;
            return self.average(how.mixed, [a, 0.0, all - a], colors, b);
        }
        let weights = match (how.mode, how.join) {
            (Mode::Merge, _) => [0.0, a, b.min(1.0 - a)],
            (Mode::Split, _) => [0.0, 0.0, (b - a).max(0.0)],
            (_, Join::Either) => [a * b * left, a * (1.0 - b), b * (1.0 - a)],
            (_, Join::Below) => [a * b * left, 0.0, b * (1.0 - a)],
            (_, Join::Layer) => [a * b * left, a * (1.0 - b), 0.0],
            (_, Join::Both) => [a * b * left, 0.0, 0.0],
        };
        self.average(how.mixed, weights, colors, weights.iter().sum())
    }

    /// The average of some of the picture's colours by their weights, there as
    /// much as `alpha` says.
    fn average<const N: usize>(
        &self,
        space: Space,
        weights: [f32; N],
        colors: [Rgb; N],
        alpha: f32,
    ) -> Pixel {
        let all: f32 = weights.iter().sum();
        if all <= 0.0 {
            let [r, g, b] = colors[N - 1];
            return [r, g, b, alpha.max(0.0)];
        }
        // One that nothing is mixed into stays exactly as it is.
        let alone = weights.iter().position(|&w| w >= all);
        let [r, g, b] = alone.map_or_else(
            || {
                let mut sum = [0.0; 3];
                for (w, color) in weights.iter().zip(colors).filter(|(w, _)| **w > 0.0) {
                    let color = self.turn(self.held, space, color);
                    for c in 0..3 {
                        sum[c] += color[c] * (w / all);
                    }
                }
                self.turn(space, self.held, sum)
            },
            |i| colors[i],
        );
        [r, g, b, alpha]
    }

    fn turn(&self, from: Space, to: Space, color: Rgb) -> Rgb {
        if from == to {
            return color;
        }
        let light = match from {
            Space::Light => color,
            Space::Own => [0, 1, 2].map(|c| self.own[c].light(color[c])),
            Space::Perceptual => color.map(|v| self.srgb.light(v)),
            Space::Lab => {
                let xyz = color::xyz_of_lab(color.map(f64::from));
                color::apply(&self.from_xyz, xyz).map(|v| v as f32)
            }
        };
        match to {
            Space::Light => light,
            Space::Own => [0, 1, 2].map(|c| self.own[c].value(light[c])),
            Space::Perceptual => light.map(|v| self.srgb.value(v)),
            Space::Lab => {
                let xyz = color::apply(&self.to_xyz, light.map(f64::from));
                color::lab_of_xyz(xyz).map(|v| v as f32)
            }
        }
    }

    /// What a mode makes of a colour `o` over a colour `u`, and how much of
    /// that stays.
    fn blend(&self, how: &How, u: Rgb, o: Rgb) -> (Rgb, f32) {
        if how.mode == Mode::ColorErase {
            return erase(u, o);
        }
        let each = |f: &dyn Fn(f32, f32) -> f32| [0, 1, 2].map(|c| f(u[c], o[c]));
        let bright = |v: Rgb| -> f32 { (0..3).map(|c| v[c] * self.to_xyz[1][c] as f32).sum() };
        // The older modes took a byte's middle for a half.
        let half = if how.old { 128.0 / 255.0 } else { 0.5 };
        let color = match how.mode {
            Mode::Multiply => each(&|u, o| u * o),
            Mode::Screen => each(&screen),
            Mode::Overlay => each(&|u, o| {
                if u < 0.5 {
                    2.0 * u * o
                } else {
                    1.0 - 2.0 * (1.0 - o) * (1.0 - u)
                }
            }),
            Mode::Difference => each(&|u, o| (u - o).abs()),
            Mode::Addition => each(&|u, o| u + o),
            Mode::Subtract => each(&|u, o| u - o),
            Mode::Darken => each(&f32::min),
            Mode::Lighten => each(&f32::max),
            Mode::Divide => each(&divided),
            Mode::Dodge => each(&|u, o| divided(u, 1.0 - o)),
            Mode::Burn => each(&|u, o| 1.0 - divided(1.0 - u, o)),
            Mode::HardLight => each(&|u, o| {
                if o > half {
                    (1.0 - (1.0 - u) * (1.0 - (o - half) * 2.0)).min(1.0)
                } else {
                    (u * o * 2.0).min(1.0)
                }
            }),
            Mode::SoftLight => each(&|u, o| (1.0 - u) * u * o + u * screen(u, o)),
            Mode::GrainExtract => each(&|u, o| u - o + half),
            Mode::GrainMerge => each(&|u, o| u + o - half),
            Mode::VividLight => each(&|u, o| {
                if o <= 0.5 {
                    (1.0 - divided(1.0 - u, 2.0 * o)).max(0.0)
                } else {
                    divided(u, 2.0 * (1.0 - o)).min(1.0)
                }
            }),
            Mode::PinLight => each(&|u, o| {
                if o > 0.5 {
                    u.max(2.0 * o - 1.0)
                } else {
                    u.min(2.0 * o)
                }
            }),
            Mode::LinearLight => each(&|u, o| u + 2.0 * o - 1.0),
            Mode::HardMix => each(&|u, o| if u + o < 1.0 { 0.0 } else { 1.0 }),
            Mode::Exclusion => each(&|u, o| 0.5 - 2.0 * (u - 0.5) * (o - 0.5)),
            Mode::LinearBurn => each(&|u, o| u + o - 1.0),
            Mode::Hue => hue(u, o),
            Mode::Saturation => saturation(u, o, how.old),
            Mode::Color => tint(u, o),
            Mode::Value => value(u, o),
            // These are of Lab: lightness, and a and b together.
            Mode::LchHue => along(u, o, u),
            Mode::LchChroma => along(u, u, o),
            Mode::LchColor => [u[0], o[1], o[2]],
            Mode::LchLightness => [o[0], u[1], u[2]],
            Mode::LumaDarken if bright(u) <= bright(o) => u,
            Mode::LumaLighten if bright(u) >= bright(o) => u,
            Mode::Luminance => {
                let by = divided(bright(o), bright(u));
                u.map(|v| v * by)
            }
            _ => o,
        };
        if how.old {
            (color.map(|v| v.clamp(0.0, 1.0)), 1.0)
        } else {
            (color, 1.0)
        }
    }
}

fn rgb(p: &Pixel) -> Rgb {
    [p[0], p[1], p[2]]
}

/// Two numbers that are nearly nothing apart are the same.
const NEAR: f32 = 1e-6;

/// Without what division by nothing would make of it.
fn divided(a: f32, b: f32) -> f32 {
    if a.abs() > NEAR {
        (a / b).clamp(-1e6, 1e6)
    } else {
        0.0
    }
}

fn screen(u: f32, o: f32) -> f32 {
    1.0 - (1.0 - u) * (1.0 - o)
}

/// The smallest and the largest of a colour's three.
fn ends([r, g, b]: Rgb) -> (f32, f32) {
    (r.min(g).min(b), r.max(g).max(b))
}

/// The hue of `o` with the saturation and value of `u`, as HSV has them.
fn hue(u: Rgb, o: Rgb) -> Rgb {
    let ((low, high), (from, to)) = (ends(u), ends(o));
    if to - from <= NEAR {
        return u;
    }
    let by = (high - low) / (to - from);
    o.map(|v| v * by + high - to * by)
}

fn saturation(u: Rgb, o: Rgb, old: bool) -> Rgb {
    let ((low, high), (from, to)) = (ends(u), ends(o));
    let wanted = if to == 0.0 { 0.0 } else { (to - from) / to };
    if high - low <= NEAR {
        // The hue of a grey is 0, and the older mode took that for red.
        let rest = if old { high * (1.0 - wanted) } else { high };
        return [high, rest, rest];
    }
    let by = wanted * high / (high - low);
    u.map(|v| v * by + (1.0 - by) * high)
}

/// The hue and saturation of `o` with the lightness of `u`, as HSL has them.
fn tint(u: Rgb, o: Rgb) -> Rgb {
    let middle = |v: Rgb| {
        let (low, high) = ends(v);
        (low + high) / 2.0
    };
    let (light, own) = (middle(u), middle(o));
    if own.abs() <= NEAR || (1.0 - own).abs() <= NEAR {
        return [light; 3];
    }
    // From the nearer end, black or white, on both sides.
    let (room, own_room) = (light.min(1.0 - light), own.min(1.0 - own));
    let by = room / own_room;
    let mut add = 0.0;
    if light > 0.5 {
        add += 1.0 - 2.0 * room;
    }
    if own > 0.5 {
        add += 2.0 * room - by;
    }
    o.map(|v| v * by + add)
}

fn value(u: Rgb, o: Rgb) -> Rgb {
    let (high, wanted) = (ends(u).1, ends(o).1);
    if high.abs() > NEAR {
        u.map(|v| v * (wanted / high))
    } else {
        [wanted; 3]
    }
}

/// A Lab colour as light as `u`, with the hue of one colour and as far from
/// grey as another. A grey has no hue to give.
fn along(u: Rgb, hue: Rgb, far: Rgb) -> Rgb {
    let away = |v: Rgb| v[1].hypot(v[2]);
    if away(hue) <= NEAR {
        return u;
    }
    let by = away(far) / away(hue);
    [u[0], hue[1] * by, hue[2] * by]
}

/// Takes a colour `o` out of `u`: what is left, which laid over `o` would
/// make `u` again, and how much there is of it.
fn erase(u: Rgb, o: Rgb) -> (Rgb, f32) {
    let mut left = 0f32;
    for (u, o) in u.iter().zip(o) {
        let (u, o) = (u.clamp(0.0, 1.0), o.clamp(0.0, 1.0));
        if (u - o).abs() > NEAR {
            left = left.max(if u > o {
                (u - o) / (1.0 - o)
            } else {
                (o - u) / o
            });
        }
    }
    if left <= NEAR {
        return ([0.0; 3], left);
    }
    ([0, 1, 2].map(|c| (u[c] - o[c]) / left + o[c]), left)
}

/// Looks random and is always the same in the same place.
fn noise(x: usize, y: usize) -> f32 {
    let mut v = (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca77);
    v = (v ^ (v >> 15)).wrapping_mul(0x2c1b_3c6d);
    v = (v ^ (v >> 12)).wrapping_mul(0x297a_2d39);
    ((v ^ (v >> 15)) >> 8) as f32 / (1 << 24) as f32
}

/// A channel's curve, both ways, as tables quick enough for every pixel that
/// mixes.
#[derive(Clone)]
struct Both {
    light: Vec<f32>,
    /// Over the square root of the light, as the dark end is steep.
    value: Vec<f32>,
    /// How it goes on below 0, as a line, and past 1, as a power.
    slope: f32,
    power: f32,
}

const STEPS: usize = 4096;

impl Both {
    fn new(curve: &Curve) -> Both {
        let place = |i: usize| i as f32 / STEPS as f32;
        let light: Vec<f32> = (0..=STEPS).map(|i| curve.at(place(i))).collect();
        let back = |i: usize| {
            let wanted = place(i) * place(i);
            let above = light.partition_point(|&v| v < wanted).clamp(1, STEPS);
            let (low, high) = (light[above - 1], light[above]);
            let part = if high > low {
                ((wanted - low) / (high - low)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            ((above - 1) as f32 + part) / STEPS as f32
        };
        Both {
            value: (0..=STEPS).map(back).collect(),
            slope: (light[1] * STEPS as f32).max(0.01),
            power: ((1.0 - light[STEPS - 1]) * STEPS as f32).clamp(1.0, 5.0),
            light,
        }
    }

    fn same_as(&self, other: &Both) -> bool {
        let mut pairs = self.light.iter().zip(&other.light);
        pairs.all(|(a, b)| (a - b).abs() < 1e-5)
    }

    fn light(&self, v: f32) -> f32 {
        match v {
            ..0.0 => v * self.slope,
            1.0.. => v.powf(self.power),
            _ => between(&self.light, v),
        }
    }

    fn value(&self, v: f32) -> f32 {
        match v {
            ..0.0 => v / self.slope,
            1.0.. => v.powf(1.0 / self.power),
            _ => between(&self.value, v.sqrt()),
        }
    }
}

fn between(table: &[f32], v: f32) -> f32 {
    let at = v * STEPS as f32;
    let low = (at as usize).min(STEPS - 1);
    table[low] + (table[low + 1] - table[low]) * (at - low as f32)
}
