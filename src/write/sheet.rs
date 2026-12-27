//! A picture made ready for a file: upright, in the file's colour space, size
//! and depth. What doesn't have to change goes over untouched, value for
//! value.

use super::{Colors, Depth, Keep, Kind, Plan};
use crate::color::{self, Named, Said, Screen, Source, Target};
use crate::exif;
use crate::picture::{Alpha, Coded, Full, Picture, Sample, Turn};
use crate::settings::Space;
use crate::tags::Tags;
use crate::xmp;
use rayon::prelude::*;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub struct Sheet {
    pub size: [usize; 2],
    /// 1 for grey, 3 for RGB, 4 with alpha, which the colours aren't
    /// multiplied by.
    pub channels: usize,
    /// Of each sample. Fewer than its type has sit in the low end.
    pub bits: u32,
    pub samples: Samples,
    /// For greys if there is 1 channel, and otherwise for RGB.
    pub icc: Option<Vec<u8>>,
    /// Primaries and transfer, for a picture that said its space so.
    pub cicp: Option<[u8; 2]>,
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<Vec<u8>>,
    /// In a moving picture, how long this one stays.
    pub stays: Duration,
    /// How often a moving picture plays, 0 being for ever.
    pub plays: u32,
    /// Those that come after it in a moving picture, all of the same size,
    /// channels, depth and space.
    pub next: Vec<Sheet>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Samples {
    Eight(Vec<u8>),
    Sixteen(Vec<u16>),
    /// 0 to 1, and brighter above. In light for a format that keeps light.
    Float(Vec<f32>),
}

impl Samples {
    /// As they are in memory, which is lowest byte first.
    pub fn bytes(&self) -> &[u8] {
        match self {
            Samples::Eight(samples) => samples,
            Samples::Sixteen(samples) => bytemuck::cast_slice(samples),
            Samples::Float(samples) => bytemuck::cast_slice(samples),
        }
    }
}

/// What to turn colours into.
enum To {
    /// They stay as they are.
    Same,
    Space(Target),
    /// Light in Rec. 709's primaries, as high dynamic range files have it.
    Light,
}

impl Sheet {
    pub fn new(
        picture: &Picture,
        plan: &Plan,
        kind: &Kind,
        quarters: u8,
        stop: &AtomicBool,
    ) -> Result<Sheet, String> {
        let depth = depth_for(picture, plan, kind);
        let to = destination(picture, plan, kind, depth)?;
        Sheet::into(picture, plan, kind, quarters, depth, to, stop)
    }

    /// What a new file holds, value for value, to compare with what went into
    /// it.
    pub fn back(
        picture: &Picture,
        plan: &Plan,
        kind: &Kind,
        stop: &AtomicBool,
    ) -> Result<Sheet, String> {
        let depth = depth_for(picture, plan, kind);
        Sheet::into(picture, plan, kind, 0, depth, To::Same, stop)
    }

    fn into(
        picture: &Picture,
        plan: &Plan,
        kind: &Kind,
        quarters: u8,
        depth: Depth,
        to: To,
        stop: &AtomicBool,
    ) -> Result<Sheet, String> {
        let size = fitted(picture.size, plan.longest);
        let after = if kind.moves { &picture.next[..] } else { &[] };
        let alpha = kind.alpha && (picture.has_alpha() || after.iter().any(Picture::has_alpha));
        let make = |picture: &Picture| {
            Sheet::one(picture, plan, kind, quarters, depth, &to, size, alpha, stop)
        };
        let mut sheet = make(picture)?;
        for frame in after {
            sheet.next.push(make(frame)?);
        }
        if plan.keep.anything() {
            // One that can't be made out may say where, too.
            sheet.exif = picture
                .exif
                .as_deref()
                .filter(|e| plan.keep.place() || Tags::new(e).is_some())
                .map(|e| exif::for_upright(e, plan.keep.place(), sheet.size));
            sheet.xmp = picture.xmp.as_deref().and_then(|old| {
                let place = plan.keep.place();
                // What no one can make out turns no picture either.
                xmp::for_upright(old, place).or_else(|| place.then(|| old.to_vec()))
            });
        }
        Ok(sheet)
    }

    #[allow(clippy::too_many_arguments)]
    fn one(
        picture: &Picture,
        plan: &Plan,
        kind: &Kind,
        quarters: u8,
        depth: Depth,
        to: &To,
        size: [usize; 2],
        alpha: bool,
        stop: &AtomicBool,
    ) -> Result<Sheet, String> {
        let source = &picture.source;
        // Floating point without a profile is light to everyone, and Exif that
        // tells of Adobe RGB goes along.
        let plain = depth != Depth::Float
            && picture.exif.as_deref().and_then(exif::space) != Some(Named::AdobeRgb)
            && matches!(
                source.said,
                Said::Name(Named::Srgb) | Said::Nothing(Named::Srgb) | Said::Cicp([1, 13])
            );
        // A profile for RGB doesn't go with one channel.
        let gray = matches!(picture.full(), Full::Coded(coded, _) if coded.colors == 1)
            && matches!(to, To::Same)
            && kind.gray
            && !alpha
            && (plain || source.is_gray());
        let (icc, cicp) = match (to, &source.said) {
            (To::Same, Said::Icc(icc)) if gray => (Some(icc.to_vec()), None),
            (To::Same, Said::Cicp(cicp)) if gray => (None, Some(*cicp)),
            (To::Same, Said::Cicp(cicp)) => (source.rgb_icc(), Some(*cicp)),
            // Said nowhere, sRGB is what everyone takes it for.
            (To::Light, _) => (None, None),
            (To::Same, _) => (if plain { None } else { source.rgb_icc() }, None),
            (To::Space(target), _) => (Some(target.icc.clone()), None),
        };
        let mut sheet = Sheet {
            size,
            channels: if alpha {
                4
            } else if gray {
                1
            } else {
                3
            },
            bits: depth.bits(),
            samples: Samples::Eight(Vec::new()),
            icc,
            cicp,
            exif: None,
            xmp: None,
            stays: picture.stays,
            plays: picture.plays,
            next: Vec::new(),
        };
        sheet.samples = match (picture.full(), to) {
            (Full::Coded(coded, _), To::Same)
                if size == picture.size
                    && (coded.alpha == Alpha::None || alpha && coded.alpha == Alpha::Straight)
                    && depth != Depth::Float =>
            {
                copied(coded, picture, &sheet, stop)?
            }
            _ => converted(picture, &sheet, to, !kind.loses(plan), stop)?,
        };
        let turn = picture.turn.then(quarters);
        if turn != Turn::default() {
            sheet.turn(turn);
        }
        Ok(sheet)
    }

    /// One that says nothing about itself, for a writer's tests.
    #[cfg(test)]
    pub fn of(size: [usize; 2], channels: usize, samples: Samples) -> Sheet {
        Sheet {
            size,
            channels,
            bits: match samples {
                Samples::Eight(_) => 8,
                Samples::Sixteen(_) => 16,
                Samples::Float(_) => 32,
            },
            samples,
            icc: None,
            cicp: None,
            exif: None,
            xmp: None,
            stays: Duration::ZERO,
            plays: 0,
            next: Vec::new(),
        }
    }

    /// It and those after it.
    pub fn frames(&self) -> impl Iterator<Item = &Sheet> {
        std::iter::once(self).chain(&self.next)
    }

    pub fn row(&self) -> usize {
        self.size[0] * self.channels
    }

    /// Whether a picture and those after it have the very values of this one
    /// and of those after it. `None` if theirs aren't stored in the same way,
    /// and have to be made alike first.
    pub fn is_in(&self, picture: &Picture) -> Option<bool> {
        let frames = (0..picture.frames()).map(|i| picture.frame(i));
        let mut pairs = Vec::new();
        for (sheet, frame) in self.frames().zip(frames) {
            let Full::Coded(coded, _) = frame.full() else {
                return None;
            };
            let deep = matches!(sheet.samples, Samples::Sixteen(_));
            let alike = frame.size == sheet.size
                && frame.turn == Turn::default()
                && frame.bits == sheet.bits
                && coded.channels == sheet.channels
                && coded.alpha == [Alpha::None, Alpha::Straight][usize::from(sheet.channels == 4)]
                && deep == (coded.sample != Sample::U8);
            if !alike {
                return None;
            }
            pairs.push((sheet, coded));
        }
        let same = |(sheet, coded): (&Sheet, &Coded)| {
            let row = sheet.row() * coded.sample.bytes();
            let rows = sheet.samples.bytes().par_chunks_exact(row).enumerate();
            rows.with_min_len(16).all(|(y, own)| {
                let raw = coded.raw(0, y, sheet.size[0]);
                if coded.sample != Sample::U16Swapped {
                    return raw == own;
                }
                let twos = raw.as_chunks().0.iter().zip(own.as_chunks().0);
                let differ = |all: u16, (raw, own): (&[u8; 2], &[u8; 2])| {
                    all | u16::from_be_bytes(*raw) ^ u16::from_le_bytes(*own)
                };
                twos.fold(0, differ) == 0
            })
        };
        Some(pairs.into_iter().all(same))
    }

    /// Most formats' encoders take one of these.
    pub fn eight(&self) -> Result<&[u8], String> {
        match &self.samples {
            Samples::Eight(samples) => Ok(samples),
            _ => Err("this format takes 8 bits".into()),
        }
    }

    fn turn(&mut self, turn: Turn) {
        self.samples = match &self.samples {
            Samples::Eight(s) => Samples::Eight(turned(s, self.size, self.channels, turn)),
            Samples::Sixteen(s) => Samples::Sixteen(turned(s, self.size, self.channels, turn)),
            Samples::Float(s) => Samples::Float(turned(s, self.size, self.channels, turn)),
        };
        self.size = turn.turned(self.size);
    }
}

fn depth_for(picture: &Picture, plan: &Plan, kind: &Kind) -> Depth {
    picked(plan, kind).unwrap_or_else(|| best_depth(picture.bits, picture.float, kind.depths))
}

fn picked(plan: &Plan, kind: &Kind) -> Option<Depth> {
    plan.depth.filter(|d| kind.depths.contains(d))
}

/// The depth to write a picture in that the user doesn't name: enough for
/// all it has, where the format goes that far.
pub fn best_depth(bits: u32, float: bool, offered: &[Depth]) -> Depth {
    if float && offered.contains(&Depth::Float) {
        return Depth::Float;
    }
    let whole = || offered.iter().copied().filter(|&d| d != Depth::Float);
    let enough = whole()
        .filter(|d| d.bits() >= bits)
        .min_by_key(|d| d.bits());
    enough
        .or_else(|| whole().max_by_key(|d| d.bits()))
        .unwrap_or(offered[0])
}

/// The size with its longer side at most so long, never larger than it was.
pub fn fitted([w, h]: [usize; 2], longest: Option<u32>) -> [usize; 2] {
    let side = w.max(h);
    match longest.map(|l| l.max(1) as usize) {
        Some(longest) if longest < side => {
            [w, h].map(|v| ((v as f64 * longest as f64 / side as f64).round() as usize).max(1))
        }
        _ => [w, h],
    }
}

fn destination(picture: &Picture, plan: &Plan, kind: &Kind, depth: Depth) -> Result<To, String> {
    match kind.colors {
        Colors::Light => return Ok(To::Light),
        Colors::Srgb => {
            let already = matches!(
                picture.source.said,
                Said::Name(Named::Srgb) | Said::Nothing(Named::Srgb)
            );
            return Ok(if already {
                To::Same
            } else {
                To::Space(Target::named(Named::Srgb))
            });
        }
        Colors::Any | Colors::Hdr => {}
    }
    match &plan.space {
        Space::Named(space) => Ok(To::Space(Target::named(*space))),
        Space::File(path) => {
            let icc = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let target = Target::from_icc(&icc);
            target
                .map(To::Space)
                .ok_or_else(|| format!("{} isn't an RGB profile", path.display()))
        }
        Space::Automatic => Ok(natural(picture, kind, depth)),
    }
}

/// The space a picture stays in, or what it goes into instead.
fn natural(picture: &Picture, kind: &Kind, depth: Depth) -> To {
    match (instead(picture, kind, depth), &picture.source.said) {
        (Some(space), _) => To::Space(Target::named(space)),
        (None, Said::Icc(icc)) if matches!(picture.full(), Full::Light(_)) => {
            Target::from_icc(icc).map_or(To::Same, To::Space)
        }
        _ => To::Same,
    }
}

/// What the space is called that a picture goes into a file in where none is
/// picked for it.
pub fn own_space(picture: &Picture, plan: &Plan, kind: &Kind) -> String {
    let space = instead(picture, kind, depth_for(picture, plan, kind));
    space.map_or_else(|| picture.source.name.clone(), |space| space.name().into())
}

/// The same for raw files, whichever they are. In some formats it goes by how
/// many bits a camera has, which are 12 or 14 in most.
pub fn raw_space(plan: &Plan, kind: &Kind) -> String {
    let [few, many] = [12, 14].map(|bits| {
        let depth = picked(plan, kind).unwrap_or_else(|| best_depth(bits, false, kind.depths));
        room(depth).name()
    });
    if few == many {
        few.into()
    } else {
        format!("{few} or, with more than 12 bits, {many}")
    }
}

/// The space with room for the most colours whose steps don't show at this
/// depth.
fn room(depth: Depth) -> Named {
    match depth {
        Depth::Eight => Named::AdobeRgb,
        // Of what cameras see it leaves out about half as much as Adobe RGB,
        // which does better with ink.
        Depth::Ten | Depth::Twelve => Named::DisplayP3,
        Depth::Sixteen | Depth::Float => Named::ProPhoto,
    }
}

/// The space a picture's file says it is in, which light made of it needn't
/// be in.
fn said(picture: &Picture) -> Cow<'_, Source> {
    let source = &picture.source;
    match (&source.said, picture.full()) {
        (Said::Icc(icc), Full::Light(_)) => {
            Source::from_icc(icc).map_or(Cow::Borrowed(source), Cow::Owned)
        }
        _ => Cow::Borrowed(source),
    }
}

/// One with room for the colours of a picture that a file couldn't hold as it
/// is: ink, Lab, light without a curve, which is what a raw file makes, and
/// HDR. And for ProPhoto RGB in fewer than 16 bits, whose steps would show.
fn instead(picture: &Picture, kind: &Kind, depth: Depth) -> Option<Named> {
    let source = &picture.source;
    let coded = matches!(picture.full(), Full::Coded(..));
    let deep = depth.bits() >= 16;
    let room = room(depth);
    let space = match &source.said {
        Said::Icc(icc) => {
            let kept = coded || Target::from_icc(icc).is_some();
            (!kept).then_some(Named::AdobeRgb)
        }
        Said::Cicp(_) if source.is_hdr() && kind.colors != Colors::Hdr => {
            // The screens it is made for have about these colours.
            Some(if deep { room } else { Named::DisplayP3 })
        }
        Said::Cicp(_) if coded => None,
        Said::Name(space) | Said::Nothing(space) if coded => {
            (*space != Named::Srgb).then_some(*space)
        }
        Said::Otherwise if coded && source.rgb_icc().is_some() => None,
        _ => Some(room),
    };
    let wide = match space {
        Some(space) => space == Named::ProPhoto,
        None => said(picture).has_primaries_of(Named::ProPhoto),
    };
    if wide && !deep { Some(room) } else { space }
}

/// Whether a picture that is of this kind of file already would stay as large,
/// as deep, in the same colours and with the same details. That it would be
/// stored upright, and be compressed once more, is no reason to do it, nor is
/// it that a new file wouldn't have the others in this one.
pub fn stays(picture: &Picture, plan: &Plan, kind: &Kind, quarters: u8) -> bool {
    let source = &said(picture);
    let depth = depth_for(picture, plan, kind);
    // Bits that are picked are compared with those the file says it has.
    let bits = picked(plan, kind).and(picture.said_bits);
    let bits = bits.unwrap_or(picture.bits);
    let deep_as_it_is = depth == best_depth(bits, picture.float, kind.depths)
        && depth.bits() >= bits
        && (depth == Depth::Float) == picture.float;
    let is = |space: Named| Screen::named(space).has(source, 256);
    let colors = match (kind.colors, &plan.space) {
        (Colors::Light, _) => source.is_scrgb(),
        (Colors::Srgb, _) => is(Named::Srgb),
        (_, Space::Automatic) => instead(picture, kind, depth).is_none_or(is),
        (_, Space::Named(space)) => is(*space),
        (_, Space::File(path)) => std::fs::read(path).is_ok_and(|icc| {
            matches!(&source.said, Said::Icc(own) if **own == icc)
                || Screen::from_icc(&icc).is_some_and(|screen| screen.has(source, 256))
        }),
    };
    let (exif, xmp) = (picture.exif.as_deref(), picture.xmp.as_deref());
    let details = match plan.keep {
        _ if !kind.details => true,
        Keep::Everything => true,
        Keep::AllButPlace => {
            let same = |xmp| {
                xmp::for_upright(xmp, false)
                    .is_some_and(|new| Some(new) == xmp::for_upright(xmp, true))
            };
            !exif.is_some_and(exif::has_place) && xmp.is_none_or(same)
        }
        Keep::Nothing => exif.is_none_or(exif::tells_nothing) && xmp.is_none(),
    };
    quarters.is_multiple_of(4)
        && fitted(picture.size, plan.longest) == picture.size
        && deep_as_it_is
        && colors
        && details
}

/// The file's own values, only made more or fewer bits.
fn copied(
    coded: &Coded,
    picture: &Picture,
    sheet: &Sheet,
    stop: &AtomicBool,
) -> Result<Samples, String> {
    let (from_top, to_top) = ((1u64 << picture.bits) - 1, (1u64 << sheet.bits) - 1);
    // What each value there can be becomes: looking it up takes far less time
    // than a division.
    let scaled: Option<Vec<u16>> = (from_top != to_top).then(|| {
        let all = (0..1 << 16).map(|v: u64| v.min(from_top) * to_top * 2 + from_top);
        all.map(|v| (v / (from_top * 2)) as u16).collect()
    });
    let count = sheet.row() * sheet.size[1];
    macro_rules! fill {
        ($type:ty) => {{
            let mut out = bytemuck::zeroed_vec::<$type>(count);
            let top = to_top as $type;
            let scale = |v: u16| match &scaled {
                Some(scaled) => scaled[usize::from(v)] as $type,
                None => v as $type,
            };
            match coded.sample {
                Sample::U8 => each(coded, sheet, stop, &mut out, top, |[v]| scale(v.into())),
                Sample::U16 => each(coded, sheet, stop, &mut out, top, |v| {
                    scale(u16::from_le_bytes(v))
                }),
                Sample::U16Swapped => each(coded, sheet, stop, &mut out, top, |v| {
                    scale(u16::from_be_bytes(v))
                }),
            }?;
            out
        }};
    }
    Ok(if sheet.bits <= 8 {
        Samples::Eight(fill!(u8))
    } else {
        Samples::Sixteen(fill!(u16))
    })
}

/// Fills a sheet's samples with the `value` of the file's, of `B` bytes each,
/// and with `top` where the file has no alpha.
fn each<const B: usize, T: Copy + Send + Sync>(
    coded: &Coded,
    sheet: &Sheet,
    stop: &AtomicBool,
    out: &mut [T],
    top: T,
    value: impl Fn([u8; B]) -> T + Sync,
) -> Result<(), String> {
    // Which of the file's samples each of the sheet's is.
    let gray = coded.colors == 1;
    let place = |c: usize| match c {
        3 if coded.alpha == Alpha::None => None,
        3 => Some(coded.colors),
        c => Some(if gray { 0 } else { c }),
    };
    let places: Vec<Option<usize>> = (0..sheet.channels).map(place).collect();
    let in_order =
        coded.channels == sheet.channels && places.iter().enumerate().all(|(i, c)| *c == Some(i));
    out.par_chunks_exact_mut(sheet.row())
        .enumerate()
        .try_for_each(|(y, out)| {
            go_on(stop, y)?;
            let raw = coded.raw(0, y, sheet.size[0]).as_chunks::<B>().0;
            if in_order {
                for (to, &raw) in out.iter_mut().zip(raw) {
                    *to = value(raw);
                }
                return Ok(());
            }
            let pixels = raw.chunks_exact(coded.channels);
            for (pixel, raw) in out.chunks_exact_mut(sheet.channels).zip(pixels) {
                for (to, &c) in pixel.iter_mut().zip(&places) {
                    *to = c.map_or(top, |c| value(raw[c]));
                }
            }
            Ok(())
        })
}

/// Through light, to other colours or another size.
fn converted(
    picture: &Picture,
    sheet: &Sheet,
    to: &To,
    spread: bool,
    stop: &AtomicBool,
) -> Result<Samples, String> {
    let source = &picture.source;
    let own;
    let target = match to {
        To::Space(target) => Some(target),
        To::Light => None,
        To::Same => {
            own = own_target(source).ok_or("its colour space can't be written")?;
            Some(&own)
        }
    };
    let from_xyz = target.map_or_else(color::scrgb_from_xyz, |t| t.from_xyz);
    let m = color::multiply(&from_xyz, &source.to_xyz).map(|row| row.map(|v| v as f32));
    let peak = match to {
        To::Space(_) => picture.peak,
        To::Same | To::Light => 1.0,
    };
    let small = (sheet.size != picture.size)
        .then(|| shrunk(picture, sheet.size, stop))
        .transpose()?;
    // Fewer bits than there were show as steps in a sky unless the rounding
    // is spread. A format that loses detail would only spend bytes on that.
    let spread = spread && sheet.bits < picture.bits.min(16) && sheet.bits <= 10;
    let top = ((1u64 << sheet.bits.min(16)) - 1) as f32;
    let [w, h] = sheet.size;

    let row = |y: usize, light: &mut [[f32; 4]], colors: &mut Vec<f32>| {
        match &small {
            Some(small) => light.copy_from_slice(&small[y * w..][..w]),
            None => picture.row(0, y, light),
        }
        colors.clear();
        for p in light.iter_mut() {
            // Behind what is see-through and can't stay so: white, as paper.
            let (by, add) = match (sheet.channels == 4, p[3]) {
                (true, a) if a > 0.0 => (1.0 / a, 0.0),
                (true, _) => (0.0, 0.0),
                (false, a) => (1.0, 1.0 - a.clamp(0.0, 1.0)),
            };
            let c = [p[0] * by + add, p[1] * by + add, p[2] * by + add];
            let mut c = m.map(|m| m[0] * c[0] + m[1] * c[1] + m[2] * c[2]);
            color::roll_off(&mut c, peak);
            colors.extend(c);
        }
        if let Some(target) = target {
            target.row(colors);
        }
    };
    let value = |x: usize, y: usize, c: usize, v: f32| {
        let noise = if spread { noise(x, y, c) } else { 0.0 };
        (v * top + noise + 0.5).clamp(0.0, top)
    };
    let scratch = || (vec![[0f32; 4]; w], Vec::with_capacity(w * 3));
    macro_rules! fill {
        ($type:ty, $make:expr) => {{
            let mut out = bytemuck::zeroed_vec::<$type>(sheet.row() * h);
            out.par_chunks_exact_mut(sheet.row())
                .enumerate()
                .try_for_each_init(scratch, |(light, colors), (y, out)| {
                    go_on(stop, y)?;
                    row(y, light, colors);
                    for (x, pixel) in out.chunks_exact_mut(sheet.channels).enumerate() {
                        for (c, to) in pixel.iter_mut().enumerate() {
                            let v = if c < 3 {
                                colors[x * 3 + c]
                            } else {
                                light[x][3].clamp(0.0, 1.0)
                            };
                            *to = $make(x, y, c, v);
                        }
                    }
                    Ok::<(), String>(())
                })?;
            out
        }};
    }
    Ok(if sheet.bits == 32 {
        Samples::Float(fill!(f32, |_, _, _, v| v))
    } else if sheet.bits <= 8 {
        Samples::Eight(fill!(u8, |x, y, c, v| value(x, y, c, v) as u8))
    } else {
        Samples::Sixteen(fill!(u16, |x, y, c, v| value(x, y, c, v) as u16))
    })
}

fn own_target(source: &Source) -> Option<Target> {
    Target::hdr(source).or_else(|| Target::from_icc(&source.rgb_icc()?))
}

fn go_on(stop: &AtomicBool, y: usize) -> Result<(), String> {
    if y.is_multiple_of(64) && stop.load(Ordering::Relaxed) {
        Err("stopped".into())
    } else {
        Ok(())
    }
}

/// As the screen's, in draw.wgsl, and rounding's range of a half either way.
fn noise(x: usize, y: usize, c: usize) -> f32 {
    let (dx, dy) = [(0.0, 0.0), (47.0, 17.0), (113.0, 71.0), (13.0, 101.0)][c];
    let at = (x as f64 + dx) * 0.067_110_56 + (y as f64 + dy) * 0.005_837_15;
    ((52.982_918_9 * at.fract()).fract() - 0.5) as f32
}

/// Made smaller in light, each new pixel an average (Lanczos) of all those it
/// covers.
fn shrunk(picture: &Picture, to: [usize; 2], stop: &AtomicBool) -> Result<Vec<[f32; 4]>, String> {
    let from = picture.size;
    let (across, down) = (Kernel::new(from[0], to[0]), Kernel::new(from[1], to[1]));
    let mut narrow = bytemuck::zeroed_vec::<[f32; 4]>(to[0] * from[1]);
    narrow
        .par_chunks_exact_mut(to[0])
        .enumerate()
        .try_for_each_init(
            || vec![[0f32; 4]; from[0]],
            |row, (y, out)| {
                go_on(stop, y)?;
                picture.row(0, y, row);
                for (x, out) in out.iter_mut().enumerate() {
                    let (first, weights) = across.of(x);
                    let mut sum = [0f32; 4];
                    for (p, w) in row[first..].iter().zip(weights) {
                        for c in 0..4 {
                            sum[c] += p[c] * w;
                        }
                    }
                    *out = sum;
                }
                Ok::<(), String>(())
            },
        )?;
    let mut out = bytemuck::zeroed_vec::<[f32; 4]>(to[0] * to[1]);
    out.par_chunks_exact_mut(to[0])
        .enumerate()
        .try_for_each(|(y, out)| {
            go_on(stop, y)?;
            let (first, weights) = down.of(y);
            for (i, w) in weights.iter().enumerate() {
                let row = &narrow[(first + i) * to[0]..][..to[0]];
                for (out, p) in out.iter_mut().zip(row) {
                    for c in 0..4 {
                        out[c] += p[c] * w;
                    }
                }
            }
            // Lanczos rings past black and past fully there.
            for p in out.iter_mut() {
                *p = p.map(|v| v.max(0.0));
                p[3] = p[3].min(1.0);
            }
            Ok::<(), String>(())
        })?;
    Ok(out)
}

/// For each new pixel, which old ones it is made of and how much of each.
struct Kernel {
    width: usize,
    first: Vec<usize>,
    weights: Vec<f32>,
}

impl Kernel {
    fn new(from: usize, to: usize) -> Kernel {
        let step = from as f64 / to as f64;
        let stretch = step.max(1.0);
        let width = ((6.0 * stretch).ceil() as usize + 1).min(from);
        let lanczos = |x: f64| {
            let part = |x: f64| {
                if x == 0.0 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                }
            };
            if x.abs() < 3.0 {
                part(x) * part(x / 3.0)
            } else {
                0.0
            }
        };
        let mut kernel = Kernel {
            width,
            first: Vec::with_capacity(to),
            weights: Vec::with_capacity(to * width),
        };
        for i in 0..to {
            let middle = (i as f64 + 0.5) * step - 0.5;
            let first = (middle - 3.0 * stretch).ceil().max(0.0) as usize;
            let first = first.min(from - width);
            let weights: Vec<f64> = (first..first + width)
                .map(|x| lanczos((x as f64 - middle) / stretch))
                .collect();
            let sum: f64 = weights.iter().sum();
            kernel.first.push(first);
            kernel
                .weights
                .extend(weights.iter().map(|w| (w / sum) as f32));
        }
        kernel
    }

    fn of(&self, i: usize) -> (usize, &[f32]) {
        (self.first[i], &self.weights[i * self.width..][..self.width])
    }
}

/// Samples of a picture `size` large, stored the way a camera held it, put
/// upright.
fn turned<T: Copy + Default + Send + Sync>(
    from: &[T],
    size: [usize; 2],
    channels: usize,
    turn: Turn,
) -> Vec<T> {
    let to = turn.turned(size);
    let (m, t) = turn.back(size.map(|v| v as f64));
    // Pixel by pixel as whole steps: each one right is `right` further on.
    let at = |x: usize, y: usize| -> isize {
        let p = [0, 1].map(|i| m[i][0] * (x as f64 + 0.5) + m[i][1] * (y as f64 + 0.5) + t[i]);
        p[1].floor() as isize * size[0] as isize + p[0].floor() as isize
    };
    let right = if to[0] > 1 { at(1, 0) - at(0, 0) } else { 0 };
    let mut out = vec![T::default(); from.len()];
    // In bands, so that turned by a quarter, neighbouring rows read from the
    // same stretch of memory while it is at hand.
    out.par_chunks_mut(to[0] * channels * 16)
        .enumerate()
        .for_each(|(band, out)| {
            let rows = out.len() / (to[0] * channels);
            for x0 in (0..to[0]).step_by(64) {
                for (row, out) in out
                    .chunks_exact_mut(to[0] * channels)
                    .enumerate()
                    .take(rows)
                {
                    let mut i = at(x0, band * 16 + row);
                    for pixel in out[x0 * channels..].chunks_exact_mut(channels).take(64) {
                        pixel.copy_from_slice(&from[i as usize * channels..][..channels]);
                        i += right;
                    }
                }
            }
        });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Kind;
    use crate::color::Table;
    use crate::exif::{Block, Value};
    use crate::picture::{About, Level};
    use crate::write::find;

    fn picture(
        size: [usize; 2],
        bits: u32,
        space: Named,
        value: impl Fn(usize, usize) -> [u16; 3],
    ) -> Picture {
        let source = Source::named(space);
        let mut bytes = Vec::new();
        for y in 0..size[1] {
            for x in 0..size[0] {
                for v in value(x, y) {
                    if bits > 8 {
                        bytes.extend(v.to_le_bytes())
                    } else {
                        bytes.push(v as u8)
                    }
                }
            }
        }
        let table = Table::of_bits(&source, bits);
        let sample = if bits > 8 { Sample::U16 } else { Sample::U8 };
        let coded = Coded::packed(bytes, size[0], sample, 3, Alpha::None);
        Picture::new(
            size,
            source,
            Full::Coded(coded, table),
            About {
                bits,
                ..About::default()
            },
        )
    }

    fn plan(space: Space) -> Plan {
        Plan {
            space,
            keep: Keep::Everything,
            ..Plan::new("png")
        }
    }

    fn sheet(picture: &Picture, plan: &Plan, quarters: u8) -> Sheet {
        let kind = find(&plan.format).unwrap();
        Sheet::new(picture, plan, kind, quarters, &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn values_that_need_no_change_get_none() {
        let deep = picture([300, 20], 16, Named::Srgb, |x, y| {
            [(x * 217) as u16, (y * 3000) as u16, 9]
        });
        let got = sheet(&deep, &plan(Space::Automatic), 0);
        assert_eq!((got.bits, got.channels, got.icc.is_none()), (16, 3, true));
        let Samples::Sixteen(samples) = got.samples else {
            panic!("16 bits stay 16")
        };
        assert_eq!(samples[(5 * 300 + 7) * 3..][..3], [7 * 217, 15_000, 9]);
    }

    #[test]
    fn values_made_more_or_fewer_bits_are_the_nearest_there_are() {
        let size = [1 << 16, 1];
        for (sample, bits) in [
            (Sample::U8, 8),
            (Sample::U16, 10),
            (Sample::U16, 16),
            (Sample::U16Swapped, 16),
        ] {
            let from = |x: usize| x as u16 & ((1u32 << bits) - 1) as u16;
            let bytes = (0..size[0]).flat_map(|x| match sample {
                Sample::U8 => vec![from(x) as u8; 3],
                Sample::U16 => from(x).to_le_bytes().repeat(3),
                Sample::U16Swapped => from(x).to_be_bytes().repeat(3),
            });
            let coded = Coded::packed(bytes.collect(), size[0], sample, 3, Alpha::None);
            let source = Source::named(Named::Srgb);
            let full = Full::Coded(coded, Table::of_bits(&source, bits));
            let about = About {
                bits,
                ..About::default()
            };
            let picture = Picture::new(size, source, full, about);
            for (format, depth) in [
                ("png", Depth::Eight),
                ("heic", Depth::Ten),
                ("jxl", Depth::Twelve),
                ("png", Depth::Sixteen),
            ] {
                let plan = Plan {
                    depth: Some(depth),
                    ..Plan::new(format)
                };
                let got = sheet(&picture, &plan, 0);
                let by = f64::from((1u32 << depth.bits()) - 1) / f64::from((1u32 << bits) - 1);
                let want = |i: usize| (f64::from(from(i / 3)) * by).round() as u16;
                let got = match got.samples {
                    Samples::Eight(all) => all.into_iter().map(u16::from).collect(),
                    Samples::Sixteen(all) => all,
                    Samples::Float(_) => Vec::new(),
                };
                assert_eq!(got.len(), size[0] * 3);
                let wrong = (0..got.len()).find(|&i| got[i] != want(i));
                assert_eq!(wrong, None, "{sample:?} {bits} to {depth:?}");
            }
        }
    }

    #[test]
    fn another_space_is_as_close_as_16_bits_allow() {
        let deep = picture([256, 4], 16, Named::AdobeRgb, |x, _| {
            [(x * 257) as u16, 30_000, 20_000]
        });
        let there = sheet(&deep, &plan(Space::Named(Named::ProPhoto)), 0);
        assert!(there.icc.is_some());
        let Samples::Sixteen(samples) = there.samples else {
            panic!("16 bits stay 16")
        };
        let back = picture([256, 4], 16, Named::ProPhoto, |x, y| {
            let at = (y * 256 + x) * 3;
            [samples[at], samples[at + 1], samples[at + 2]]
        });
        let Samples::Sixteen(back) = sheet(&back, &plan(Space::Named(Named::AdobeRgb)), 0).samples
        else {
            panic!("16 bits stay 16")
        };
        for x in 40..256 {
            for (c, want) in [x as u16 * 257, 30_000, 20_000].into_iter().enumerate() {
                assert!(
                    back[x * 3 + c].abs_diff(want) <= 6,
                    "{x} {c}: {} {want}",
                    back[x * 3 + c]
                );
            }
        }
    }

    #[test]
    fn hdr_stays_hdr_only_where_the_file_can_say_so() {
        const WIDE: usize = 100;
        let bands = [0.05, 0.3, 1.0, 4.0];
        for transfer in [16, 18] {
            let source = Source::from_cicp(9, transfer).unwrap();
            let target = Target::hdr(&source).unwrap();
            let values = bands.map(|light| {
                let mut gray = [light; 3];
                target.row(&mut gray);
                (gray[0] * 1023.0).round() as u16
            });
            let size = [WIDE * bands.len(), 8];
            let of = |i: usize| values[i % (size[0] * 3) / (WIDE * 3)];
            let bytes = (0..size[0] * size[1] * 3).flat_map(|i| of(i).to_le_bytes());
            let coded = Coded::packed(bytes.collect(), size[0], Sample::U16, 3, Alpha::None);
            let full = Full::Coded(coded, Table::of_bits(&source, 10));
            let about = About {
                bits: 10,
                ..About::default()
            };
            let picture = Picture::new(size, source, full, about);
            assert!((picture.peak - 4.0).abs() < 0.05, "{}", picture.peak);
            let written = |format: &str, longest| {
                let plan = Plan {
                    longest,
                    ..Plan::new(format)
                };
                sheet(&picture, &plan, 0)
            };
            let middles = |sheet: &Sheet| {
                let Samples::Sixteen(samples) = &sheet.samples else {
                    panic!("more than 8 bits stay more")
                };
                let wide = sheet.size[0] / bands.len();
                [0, 1, 2, 3].map(|band| samples[(band * wide + wide / 2) * 3])
            };

            for longest in [None, Some(200)] {
                let png = written("png", longest);
                assert_eq!((png.cicp, png.icc.is_none()), (Some([9, transfer]), true));
                for (got, had) in middles(&png).into_iter().zip(values) {
                    let want = (u32::from(had) * 65_535).div_ceil(1023) as u16;
                    assert!(got.abs_diff(want) <= 8, "{got} {want}");
                }
            }

            let tiff = written("tiff", None);
            assert_eq!(tiff.cicp, None);
            let space = Source::from_icc(tiff.icc.as_deref().unwrap()).unwrap();
            let Kind::Curves([curve, ..]) = &space.kind else {
                panic!("a built-in space has curves")
            };
            for (got, had) in middles(&tiff).into_iter().zip(bands) {
                let got = curve.at(f32::from(got) / 65_535.0);
                let mut want = [had; 3];
                color::roll_off(&mut want, picture.peak);
                assert!((got - want[0]).abs() < 0.01, "{got} {want:?}");
            }
        }
    }

    /// Light in a space's primaries, as a raw file or Lab ends up.
    fn light(source: Source, bits: u32) -> Picture {
        let light = vec![[half::f16::from_f32(0.2); 4]; 64];
        let full = Full::Light(Level {
            size: [8, 8],
            light,
        });
        let about = About {
            bits,
            ..About::default()
        };
        Picture::new([8, 8], source, full, about)
    }

    #[test]
    fn the_space_named_for_a_picture_is_the_one_its_file_is_in() {
        let raw = light(Source::linear(Named::ProPhoto), 14);
        let coded = |space: Named| {
            let mut picture = picture([8, 8], 16, space, |x, _| [x as u16 * 8000; 3]);
            let icc = Source::named(space).rgb_icc().unwrap();
            picture.source = Source::from_icc(&icc).unwrap();
            picture
        };
        let (wide, own) = (coded(Named::ProPhoto), coded(Named::DisplayP3));
        // As JPEG XL gives one that only a profile tells of.
        let source = Source {
            name: wide.source.name.clone(),
            said: wide.source.said.clone(),
            ..Source::linear(Named::Srgb)
        };
        let told = light(source, 16);
        let hdr = light(Source::from_cicp(9, 16).unwrap(), 10);
        for (picture, format, depth, want) in [
            (&raw, "jpeg", None, "Adobe RGB"),
            (&raw, "heic", None, "Display P3"),
            (&raw, "jp2", Some(Depth::Twelve), "Display P3"),
            (&raw, "png", None, "ProPhoto RGB"),
            (&raw, "tiff", Some(Depth::Float), "ProPhoto RGB"),
            (&wide, "jpeg", None, "Adobe RGB"),
            (&wide, "png", Some(Depth::Eight), "Adobe RGB"),
            (&wide, "avif", None, "Display P3"),
            (&wide, "tiff", None, "ProPhoto RGB"),
            (&told, "jpeg", None, "Adobe RGB"),
            (&told, "heic", None, "Display P3"),
            (&told, "jxl", None, "ProPhoto RGB"),
            (&own, "jpeg", None, "Display P3"),
            (&hdr, "jpeg", None, "Display P3"),
            (&hdr, "jp2", None, "Display P3"),
            (&hdr, "tiff", None, "ProPhoto RGB"),
        ] {
            let plan = Plan {
                depth,
                ..Plan::new(format)
            };
            let kind = find(format).unwrap();
            assert_eq!(own_space(picture, &plan, kind), want, "{format}");
            let icc = sheet(picture, &plan, 0).icc.unwrap();
            assert_eq!(Source::from_icc(&icc).unwrap().name, want, "{format}");
        }
        for (format, depth, want) in [
            ("jpeg", None, "Adobe RGB"),
            ("heic", None, "Display P3"),
            (
                "jp2",
                None,
                "Display P3 or, with more than 12 bits, ProPhoto RGB",
            ),
            ("jp2", Some(Depth::Eight), "Adobe RGB"),
            ("tiff", None, "ProPhoto RGB"),
        ] {
            let plan = Plan {
                depth,
                ..Plan::new(format)
            };
            let kind = find(format).unwrap();
            assert_eq!(raw_space(&plan, kind), want, "{format}");
            assert!(want.ends_with(&own_space(&raw, &plan, kind)), "{format}");
            let few = light(Source::linear(Named::ProPhoto), 12);
            assert!(want.starts_with(&own_space(&few, &plan, kind)));
        }
    }

    #[test]
    fn a_picture_stays_unless_something_about_it_would_change() {
        let gps = |tags: &[u16]| {
            let tags = tags.iter().map(|&tag| (tag, Value::text("1")));
            Block(vec![(0x8825, Value::Block(Block(tags.collect())))]).file()
        };
        let photo = |space, exif: Option<Vec<u8>>| {
            let mut photo = picture([300, 20], 8, space, |x, _| [x as u16; 3]);
            let icc = Source::named(space).rgb_icc().unwrap();
            photo.source = Source::from_icc(&icc).unwrap();
            photo.turn = Turn::from_exif(6);
            photo.exif = exif;
            photo
        };
        let srgb = photo(Named::Srgb, None);
        let png = || Plan::new("png");
        let stay =
            |picture: &Picture, plan: &Plan| stays(picture, plan, find(&plan.format).unwrap(), 0);
        let longest = |longest| Plan {
            longest: Some(longest),
            ..png()
        };
        let depth = |depth| Plan {
            depth: Some(depth),
            ..png()
        };
        let keep = |keep| Plan { keep, ..png() };
        assert!(stay(&srgb, &png()));
        assert!(!stays(&srgb, &png(), find("png").unwrap(), 1));
        assert!(stay(&srgb, &longest(300)) && !stay(&srgb, &longest(299)));
        assert!(stay(&srgb, &depth(Depth::Eight)) && !stay(&srgb, &depth(Depth::Sixteen)));
        assert!(stay(&srgb, &plan(Space::Named(Named::Srgb))));
        assert!(!stay(&srgb, &plan(Space::Named(Named::DisplayP3))));
        assert!(stay(&srgb, &keep(Keep::Nothing)));
        assert!(
            !stay(&photo(Named::ProPhoto, None), &png()),
            "8 bits are too few"
        );

        let printed = photo(Named::Srgb, exif::of_dots([300.0; 2]));
        assert!(stay(&printed, &keep(Keep::Nothing)));

        // Light, for a file that says more of its space than that.
        let mut light = light(Source::linear(Named::Srgb), 16);
        light.source.said = photo(Named::AdobeRgb, None).source.said;
        assert!(stay(&light, &plan(Space::Named(Named::AdobeRgb))));
        assert!(!stay(&light, &plan(Space::Named(Named::Srgb))));

        let camera = photo(Named::AdobeRgb, Some(gps(&[0])));
        assert!(stay(&camera, &keep(Keep::AllButPlace)));
        assert!(!stay(&camera, &keep(Keep::Nothing)));
        let placed = photo(Named::AdobeRgb, Some(gps(&[0, 1])));
        assert!(stay(&placed, &png()) && !stay(&placed, &keep(Keep::AllButPlace)));
    }

    #[test]
    fn turning_puts_every_pixel_upright() {
        let picture = |turn| {
            let mut p = picture([70, 33], 8, Named::Srgb, |x, y| [x as u16, y as u16, 0]);
            p.turn = Turn::from_exif(turn);
            p
        };
        for turn in 1..=8 {
            for quarters in 0..4 {
                let got = sheet(&picture(turn), &plan(Space::Automatic), quarters);
                let all = Turn::from_exif(turn).then(quarters);
                assert_eq!(got.size, all.turned([70, 33]));
                let (m, t) = all.back([70.0, 33.0]);
                let samples = got.eight().unwrap();
                for (x, y) in [(0, 0), (got.size[0] - 1, 3), (17, got.size[1] - 1)] {
                    let at = [0, 1].map(|i| {
                        (m[i][0] * (x as f64 + 0.5) + m[i][1] * (y as f64 + 0.5) + t[i]) as u8
                    });
                    assert_eq!(
                        samples[(y * got.size[0] + x) * 3..][..2],
                        at,
                        "{turn} {quarters}"
                    );
                }
            }
        }
    }

    #[test]
    fn made_smaller_a_checkerboard_is_half_the_light() {
        let board = picture([800, 600], 8, Named::Srgb, |x, y| {
            [if (x + y) % 2 == 0 { 255 } else { 0 }; 3]
        });
        let small = Plan {
            longest: Some(100),
            ..plan(Space::Automatic)
        };
        let got = sheet(&board, &small, 0);
        assert_eq!(got.size, [100, 75]);
        // Half the light of white is 188 in sRGB, not 128.
        assert!(got.eight().unwrap().iter().all(|v| v.abs_diff(188) <= 1));
    }

    #[test]
    fn behind_what_is_see_through_is_white_where_there_is_no_alpha() {
        let source = Source::named(Named::Srgb);
        for colors in [1, 3] {
            // Black, not there at all and then half.
            let pixel = |alpha| [vec![0; colors], vec![alpha]].concat();
            let bytes = [pixel(0), pixel(128)].concat();
            let coded = Coded::packed(bytes, 2, Sample::U8, colors, Alpha::Straight);
            let full = Full::Coded(coded, Table::of_bits(&source, 8));
            let about = About {
                bits: 8,
                ..About::default()
            };
            let picture = Picture::new([2, 1], source.clone(), full, about);
            let got = sheet(&picture, &Plan::new("jpeg"), 0);
            assert_eq!(got.channels, colors);
            // Half the light of white is no 128.
            let want = [vec![255; colors], vec![187; colors]].concat();
            assert_eq!(got.eight().unwrap(), want);
        }
    }

    #[test]
    fn a_depth_is_picked_that_loses_nothing_if_there_is_one() {
        use Depth::*;
        assert_eq!(best_depth(8, false, &[Eight, Sixteen]), Eight);
        assert_eq!(best_depth(10, false, &[Eight, Sixteen]), Sixteen);
        assert_eq!(best_depth(16, false, &[Eight, Ten, Twelve]), Twelve);
        assert_eq!(best_depth(32, true, &[Eight, Sixteen, Float]), Float);
        assert_eq!(best_depth(32, true, &[Eight, Sixteen]), Sixteen);
    }
}
