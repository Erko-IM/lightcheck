//! JPEG 2000, and HTJ2K, the same with a quicker last step: files of their
//! own, or bare as archives, satellites and scanners store them.
//!
//! A file says in boxes around the picture what its numbers mean: which
//! channel is what, a palette, a colour space. The decoder unpacks the numbers
//! and the rest is done here.

use super::convert;
use super::{Ask, Error, believable, broken, room};
use crate::color::{Named, Source, lab};
use crate::exif;
use crate::picture::{About, Alpha, Coded, Picture, Sample};
use primejpeg::Document;
use primejpeg::api::View;
use primejpeg::codestream::{ComponentSiz, Siz};
use primejpeg::decode::{Component, Image};
use primejpeg::jp2::{ChannelKind, Colour, Meta, Opacity, SIGNATURE};
use rayon::prelude::*;
use std::sync::Arc;

const XMP: [u8; 16] = *b"\xbe\x7a\xcf\xcb\x97\xa9\x42\xe8\x9c\x71\x99\x94\x91\xe3\xaf\xac";
/// Exif goes by two names, of which the first is Photoshop's.
const EXIF: [[u8; 16]; 2] = [
    *b"\x05\x37\xcd\xab\x9d\x0c\x44\x31\xa7\x2a\xfa\x56\x1f\x2a\x11\x3e",
    *b"JpgTiffExif->JP2",
];

/// The longer side an early picture has at least.
const EARLY: u32 = 2048;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(&SIGNATURE) || bytes.starts_with(b"\xff\x4f\xff\x51")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    decode(&bytes, ask, false)
}

/// The picture as it is kept for smaller sizes, for one that is much larger.
pub fn early(bytes: &[u8], ask: &Ask) -> Option<Picture> {
    decode(bytes, ask, true).ok()
}

fn decode(bytes: &[u8], ask: &Ask, early: bool) -> Result<Picture, Error> {
    // The decoder starts threads of its own unless it is called from one of
    // those that are there.
    rayon::scope(|_| inside(bytes, ask, early))
}

/// Whether a file is over before its picture is. Some leave out the mark at the
/// end, which is missed only after a part that doesn't say how long it is.
fn ends_early(document: &Document, bytes: &[u8]) -> bool {
    let stream = &document.codestream;
    let cut = |e: &primejpeg::Error| matches!(e, primejpeg::Error::Truncated { .. });
    let last = stream.tile_parts.last();
    let long = last.and_then(|part| {
        let at = document.codestream_offset + part.offset + 6;
        bytes.get(at..at + 4)
    });
    !stream.has_eoc
        && (stream.warnings.iter().any(cut)
            || (stream.tiles_seen() as u64) < stream.siz.tile_count()
            || long.is_none_or(|long| long == [0; 4]))
}

fn inside(bytes: &[u8], ask: &Ask, early: bool) -> Result<Picture, Error> {
    let mut document = Document::parse(bytes).map_err(broken)?;
    let pages = document.jp2.as_ref().map_or(1, |file| file.layers.len());
    if (1..pages).contains(&ask.page) {
        document = Document::parse_layer(bytes, ask.page).map_err(broken)?;
    }
    let grid = &document.codestream.siz;
    let whole = [grid.width - grid.x0, grid.height - grid.y0].map(|side| side as usize);
    // Where nothing is, not a byte is spent, so a blank page is tiny at any size.
    believable(whole, bytes.len().max(1 << 15))?;
    let coding = document.codestream.main.cod.as_ref().map(|c| &c.coding);
    let levels = coding.map_or(0, |c| u32::from(c.levels));
    let mut view = View::default();
    if early {
        let longer = whole[0].max(whole[1]) as u32;
        view.reduce = (longer / EARLY).checked_ilog2().unwrap_or(0).min(levels);
        if view.reduce == 0 {
            return Err(Error::Unknown);
        }
    }

    let plan = Plan::new(&document, bytes)?;
    let (width, height) = document.view_size(&view, None).map_err(broken)?;
    let size = [width as usize, height as usize];
    let sample = if plan.bits > 8 {
        Sample::u16(false)
    } else {
        Sample::U8
    };
    let row = size[0] * plan.channels.len() * sample.bytes();
    let mut out = room(size[0], size[1], row / size[0].max(1))?;
    let even = plan
        .channels
        .iter()
        .all(|c| document.view_size(&view, Some(c.component)).ok() == Some((width, height)));
    let mut done = 0;
    let mut weave = |image: &mut Image| {
        // Any error makes it stop.
        ask.go_on().map_err(|_| primejpeg::Error::Rewind)?;
        let planes = plan.planes(image, (!even).then_some(grid))?;
        let high = planes.first().map_or(0, |plane| plane.size[1]);
        let high = if even { high } else { size[1] };
        let end = (done + high * row).min(out.len());
        out[done..end]
            .par_chunks_exact_mut(row)
            .enumerate()
            .for_each_init(Vec::new, |rows, (y, out)| plan.row(&planes, rows, y, out));
        done = end;
        Ok(())
    };
    // Rows come as they are ready, except where some have to be stretched.
    let result = if even {
        document
            .decode_view_stripes(bytes, &view, &mut weave)
            .map(|_| ())
    } else {
        document
            .decode_view(bytes, &view)
            .and_then(|mut image| weave(&mut image))
    };
    ask.go_on()?;
    // Of a damaged file, what there is shows.
    if done == 0 {
        result.map_err(broken)?;
        return Err(broken("there is no picture in it"));
    }

    let (exif, xmp) = document
        .jp2
        .as_ref()
        .map(|file| {
            (
                piece(&file.metadata, bytes, &EXIF),
                piece(&file.metadata, bytes, &[XMP]),
            )
        })
        .unwrap_or_default();
    let exif = exif.map(|exif| exif.strip_prefix(b"Exif\0\0").unwrap_or(exif).to_vec());
    let ask = &ask.told(exif.as_deref());
    let (facts, turn) = exif.as_deref().map(exif::read).unwrap_or_default();
    let about = About {
        format: if coding.is_some_and(|c| c.block_style.ht()) {
            "HTJ2K"
        } else {
            "JPEG 2000"
        },
        bits: plan.bits,
        turn,
        facts,
        exif,
        xmp: xmp.map(<[u8]>::to_vec),
        pages,
        short: ends_early(&document, bytes),
        ..Default::default()
    };
    let coded = Coded {
        channels: plan.channels.len(),
        alpha: plan.alpha,
        stride: row,
        ..Coded::packed(out, size[0], sample, plan.colors, Alpha::None)
    };
    let mut picture = if let How::Lab(ranges) = plan.how {
        let full = convert::rows(size, ask, |y, out| {
            let raw = coded.raw(0, y, size[0]);
            for (raw, out) in raw.chunks_exact(row / size[0]).zip(out) {
                let value = |c: usize| {
                    let v = match coded.sample {
                        Sample::U8 => raw[c].into(),
                        _ => u16::from_ne_bytes([raw[c * 2], raw[c * 2 + 1]]),
                    };
                    f32::from(v) / plan.top()
                };
                let [r, g, b] = lab([0, 1, 2].map(|c| ranges[c][0] + value(c) * ranges[c][1]));
                let a = if coded.alpha == Alpha::None {
                    1.0
                } else {
                    value(3)
                };
                *out = [r * a, g * a, b * a, a];
            }
            Ok(())
        })?;
        Picture::new(size, Source::linear(Named::ProPhoto), full, about)
    } else {
        convert::picture(size, coded, plan.source, about, ask)?
    };
    picture.real = early.then_some(whole);
    Ok(picture)
}

/// What a box with one of these names holds.
fn piece<'a>(metadata: &[Meta], bytes: &'a [u8], names: &[[u8; 16]]) -> Option<&'a [u8]> {
    metadata.iter().find_map(|meta| match meta {
        Meta::Uuid { id, data } if names.contains(id) => bytes.get(data.clone()),
        _ => None,
    })
}

/// How the numbers become colours that a curve or a profile is for.
#[derive(Clone, Copy)]
enum How {
    AsTheyAre,
    /// Counted from white: ink without black, or fax.
    Negative,
    /// Brightness and two differences of colour, by the shares red and blue
    /// have in it. With a range as video has it, or the full one. Of ink, they
    /// say what it leaves of the light.
    Differences {
        red: f32,
        blue: f32,
        video: bool,
    },
    /// Where each of the three begins and how far it goes.
    Lab([[f32; 2]; 3]),
}

/// Where a channel's numbers come from.
struct Channel {
    component: usize,
    bits: u32,
    signed: bool,
    /// What the numbers stand for, if they are places in a palette.
    palette: Option<Vec<i32>>,
}

struct Plan {
    /// The colours' channels in order, and the alpha's.
    channels: Vec<Channel>,
    colors: usize,
    alpha: Alpha,
    how: How,
    source: Option<Source>,
    /// What all channels are brought to.
    bits: u32,
}

impl Plan {
    fn new(document: &Document, bytes: &[u8]) -> Result<Plan, Error> {
        let components = &document.codestream.siz.components;
        let direct = |component: usize| {
            components.get(component).map(|c| Channel {
                component,
                bits: c.precision.into(),
                signed: c.signed,
                palette: None,
            })
        };
        let layer = document.jp2.as_ref().map(|file| &file.layers[0]);
        let header = document.jp2.as_ref().and_then(|file| {
            let stream = *file.layers[0].codestreams(0).first()?;
            file.codestream_headers.get(usize::from(stream))
        });
        let mut channels = Vec::new();
        match header.map(|h| (&h.palette, &h.mapping)) {
            Some((Some(palette), mapping)) => {
                let all: Vec<(usize, Option<usize>)> = match mapping {
                    Some(mapping) => mapping
                        .iter()
                        .map(|m| (m.component.into(), m.palette_column.map(usize::from)))
                        .collect(),
                    None => (0..palette.columns.len()).map(|c| (0, Some(c))).collect(),
                };
                for (component, column) in all {
                    let plain = direct(component);
                    let looked_up = column.map(|column| {
                        let depth = palette.columns.get(column)?;
                        Some(Channel {
                            component,
                            bits: depth.bits.into(),
                            signed: depth.signed,
                            palette: palette.values.get(column).cloned(),
                        })
                    });
                    channels.extend(plain.and_then(|plain| looked_up.unwrap_or(Some(plain))));
                }
            }
            _ => channels.extend((0..components.len()).filter_map(direct)),
        }

        let count = channels.len();
        let mut specs: Vec<&Colour> = layer.iter().flat_map(|l| &l.colours).collect();
        specs.sort_by_key(|spec| -i32::from(spec.precedence()));
        let depth = channels.first().map_or(8, |c: &Channel| c.bits);
        let known = specs
            .iter()
            .find_map(|spec| space(spec, bytes, count, depth));
        let known = known.filter(|(colors, ..)| *colors <= count);
        let (colors, mut how, source) =
            known.unwrap_or((if count < 3 { 1 } else { 3 }, How::AsTheyAre, None));
        // Without a word on it, colour in fewer places than brightness is
        // colour as differences.
        let coarse = |c: usize| components.get(c).is_some_and(|c| c.dx > 1);
        if specs.is_empty() && count == 3 && coarse(1) && coarse(2) && !coarse(0) {
            how = How::Differences {
                red: 0.299,
                blue: 0.114,
                video: false,
            };
        }

        let mut order: Vec<Option<usize>> = (0..colors).map(Some).collect();
        let mut clear = None;
        let definitions = layer.and_then(|layer| layer.channels.as_ref());
        for d in definitions.into_iter().flatten() {
            let (channel, about) = (usize::from(d.channel), usize::from(d.association));
            match d.kind {
                _ if channel >= count => {}
                ChannelKind::Colour if colors == 1 => order[0] = Some(channel),
                ChannelKind::Colour if (1..=colors).contains(&about) => {
                    order[about - 1] = Some(channel);
                }
                ChannelKind::Opacity => clear = clear.or(Some((channel, Alpha::Straight))),
                ChannelKind::PremultipliedOpacity => {
                    clear = clear.or(Some((channel, Alpha::Multiplied)));
                }
                _ => {}
            }
        }
        if definitions.is_none() {
            clear = match layer.and_then(|layer| layer.opacity) {
                Some(Opacity::LastChannel) => Some((count - 1, Alpha::Straight)),
                Some(Opacity::Premultiplied) => Some((count - 1, Alpha::Multiplied)),
                // Said nowhere, but what else would one more be. In a file that
                // can say it, it may as well be light no eye sees.
                _ if count == colors + 1 && layer.is_none() => Some((colors, Alpha::Straight)),
                _ => None,
            };
        }
        let clear = clear.filter(|(channel, _)| !order.contains(&Some(*channel)));
        order.extend(clear.map(|(channel, _)| Some(channel)));
        let mut all: Vec<Option<Channel>> = channels.into_iter().map(Some).collect();
        let mut taken: Vec<Channel> = Vec::new();
        for place in order.into_iter().flatten() {
            let channel = all.get_mut(place).and_then(Option::take);
            taken.push(channel.ok_or_else(|| broken("its channels don't make a picture"))?);
        }
        let most = taken.iter().map(|c| c.bits).max().unwrap_or(0);
        if taken.is_empty() || most == 0 {
            return Err(broken("there is no picture in it"));
        }
        Ok(Plan {
            alpha: clear.map_or(Alpha::None, |(_, alpha)| alpha),
            channels: taken,
            colors,
            how,
            source,
            bits: most.min(16),
        })
    }

    fn top(&self) -> f32 {
        ((1u32 << self.bits) - 1) as f32
    }

    /// The components that are used, stretched to the size of the finest if
    /// `grid` is given.
    fn planes<'a>(
        &self,
        image: &'a Image,
        grid: Option<&Siz>,
    ) -> Result<Vec<Plane<'a>>, primejpeg::Error> {
        let plane = |channel: &Channel| {
            let Component {
                width,
                height,
                data,
                ..
            } = image.components.get(channel.component)?;
            let own = [*width as usize, *height as usize];
            let along = grid.map(|grid| {
                let steps = |of: fn(&ComponentSiz) -> u8| {
                    let finest = grid.components.iter().map(of).min().unwrap_or(1);
                    [finest, of(&grid.components[channel.component])]
                };
                [
                    along(grid.x0, steps(|c| c.dx)),
                    along(grid.y0, steps(|c| c.dy)),
                ]
            });
            (data.len() >= own[0] * own[1] && own[0] * own[1] > 0).then_some(Plane {
                data,
                size: own,
                along,
                smooth: channel.palette.is_none(),
            })
        };
        let planes: Option<Vec<Plane>> = self.channels.iter().map(plane).collect();
        planes.ok_or(primejpeg::Error::Rewind)
    }

    /// Row `y` as it is kept. `rows` is room to work in.
    fn row(&self, planes: &[Plane], rows: &mut Vec<Vec<i32>>, y: usize, out: &mut [u8]) {
        let all = self.channels.len();
        let sample = if self.bits > 8 { 2 } else { 1 };
        let width = out.len() / (all * sample);
        rows.resize_with(all, Vec::new);
        for ((channel, plane), row) in self.channels.iter().zip(planes).zip(rows.iter_mut()) {
            row.resize(width, 0);
            plane.row(y, row);
            channel.level(row, self.bits);
        }
        let top = self.top();
        match self.how {
            How::AsTheyAre | How::Lab(_) => {}
            How::Negative => {
                let colors = &mut rows[..self.colors];
                colors
                    .iter_mut()
                    .flatten()
                    .for_each(|v| *v = top as i32 - *v);
            }
            How::Differences { red, blue, video } => {
                let ([light, by, ry], _) = rows.split_first_chunk_mut().expect("three colours");
                let half = ((1u32 << self.bits) / 2) as f32;
                let ink = self.colors == 4;
                // Video keeps some of its 256 values clear at both ends.
                let unit = top / 255.0;
                let (black, light_by, color_by) = if video {
                    (16.0 * unit, 255.0 / 219.0, 255.0 / 224.0)
                } else {
                    (0.0, 1.0, 1.0)
                };
                for ((l, b), r) in light.iter_mut().zip(by).zip(ry) {
                    let y = (*l as f32 - black) * light_by;
                    let to_red = y + (*r as f32 - half) * color_by * 2.0 * (1.0 - red);
                    let to_blue = y + (*b as f32 - half) * color_by * 2.0 * (1.0 - blue);
                    let to_green = (y - red * to_red - blue * to_blue) / (1.0 - red - blue);
                    let whole = |v: f32| {
                        let v = if ink { top - v } else { v };
                        (v + 0.5).clamp(0.0, top) as i32
                    };
                    (*l, *b, *r) = (whole(to_red), whole(to_green), whole(to_blue));
                }
            }
        }
        for (c, row) in rows.iter().enumerate() {
            if sample == 1 {
                for (out, v) in out[c..].iter_mut().step_by(all).zip(row) {
                    *out = *v as u8;
                }
            } else {
                let (out, _) = out.as_chunks_mut::<2>();
                for (out, v) in out[c..].iter_mut().step_by(all).zip(row) {
                    *out = (*v as u16).to_ne_bytes();
                }
            }
        }
    }
}

impl Channel {
    /// The channel's own numbers as those of `bits`, from 0 up.
    fn level(&self, row: &mut [i32], bits: u32) {
        if let Some(values) = &self.palette {
            for v in row.iter_mut() {
                let last = values.len().saturating_sub(1);
                *v = values
                    .get((*v).max(0).min(last as i32) as usize)
                    .copied()
                    .unwrap_or(0);
            }
        }
        // The decoder keeps to the bits it was told.
        if self.palette.is_none() && !self.signed && self.bits == bits {
            return;
        }
        let own = self.bits.clamp(1, 32);
        let low = if self.signed { -1i64 << (own - 1) } else { 0 };
        let top = (1i64 << own) - 1;
        let by = f64::from((1u32 << bits) - 1) / top as f64;
        for v in row {
            *v = ((i64::from(*v) - low).clamp(0, top) as f64 * by + 0.5) as i32;
        }
    }
}

/// What a colour specification makes of `count` channels: how many of them are
/// colours, what they need, and the space they are then in.
fn space(
    spec: &Colour,
    bytes: &[u8],
    count: usize,
    bits: u32,
) -> Option<(usize, How, Option<Source>)> {
    let differences = |red, blue, video| How::Differences { red, blue, video };
    let (colors, how, space) = match spec {
        Colour::Icc { profile, .. } => {
            let icc = bytes.get(profile.clone())?;
            let colors = match icc.get(16..20)? {
                b"CMYK" => 4,
                _ if count < 3 => 1,
                _ => 3,
            };
            return Some((colors, How::AsTheyAre, Some(convert::profile(icc, colors)?)));
        }
        // By the code points video has, as HTJ2K files may.
        Colour::Other {
            method: 5, body, ..
        } => {
            let codes = bytes.get(body.clone())?;
            let source = Source::from_cicp(*codes.get(1)?, *codes.get(3)?)?;
            let colors = if count < 3 { 1 } else { 3 };
            let video = codes.get(6).is_none_or(|flags| flags & 0x80 == 0);
            let how = match codes.get(5)? {
                1 => differences(0.2126, 0.0722, video),
                5 | 6 => differences(0.299, 0.114, video),
                9 => differences(0.2627, 0.0593, video),
                _ => How::AsTheyAre,
            };
            let how = if colors == 1 { How::AsTheyAre } else { how };
            return Some((colors, how, Some(source)));
        }
        Colour::Other { .. } => return None,
        Colour::Enumerated { space, params, .. } => match space {
            0 => (1, How::Negative, Named::Srgb),
            15 | 17 => (1, How::AsTheyAre, Named::Srgb),
            16 => (3, How::AsTheyAre, Named::Srgb),
            21 => (3, How::AsTheyAre, Named::ProPhoto),
            11 => (3, How::Negative, Named::Srgb),
            12 => return Some((4, How::AsTheyAre, None)),
            13 => return Some((4, differences(0.299, 0.114, false), None)),
            3 | 18 => (3, differences(0.299, 0.114, false), Named::Srgb),
            4 | 23 => (3, differences(0.299, 0.114, true), Named::Srgb),
            1 | 22 => (3, differences(0.2126, 0.0722, true), Named::Srgb),
            14 => {
                let ranges = lab_ranges(bytes.get(params.clone())?, bits);
                (3, How::Lab(ranges), Named::ProPhoto)
            }
            _ => return None,
        },
    };
    Some((colors, how, Some(Source::named(space))))
}

/// Where L, a and b begin and how far they go. A file may say how far, and
/// which of the numbers is none of it.
fn lab_ranges(said: &[u8], bits: u32) -> [[f32; 2]; 3] {
    let (said, _) = said.as_chunks::<4>();
    let whole = 2f32.powi(bits.min(32) as i32);
    let usual = [100.0, 0.0, 170.0, whole * 0.5, 200.0, whole * 0.375];
    let get = |i: usize| match said.get(i) {
        Some(v) if said.len() >= 6 => u32::from_be_bytes(*v) as f32,
        _ => usual[i],
    };
    [0, 1, 2].map(|c| {
        let (far, none) = (get(c * 2), get(c * 2 + 1));
        [-far * none / (whole - 1.0), far]
    })
}

/// Where a picture that starts at `start` has its pixels among the numbers of
/// a component: the first of them, and from there to the next. `steps` says
/// how far apart they are, of the finest component and of this one.
fn along(start: u32, steps: [u8; 2]) -> [f32; 2] {
    let [finest, own] = steps.map(|step| u32::from(step.max(1)));
    let first = start.div_ceil(finest) as f32 * finest as f32 / own as f32;
    [
        first - start.div_ceil(own) as f32,
        finest as f32 / own as f32,
    ]
}

/// One component's numbers.
struct Plane<'a> {
    data: &'a [i32],
    size: [usize; 2],
    /// Where the picture's pixels lie among them across and down, if not one
    /// on each.
    along: Option<[[f32; 2]; 2]>,
    /// Whether what lies between two of them is something.
    smooth: bool,
}

impl Plane<'_> {
    fn own(&self, y: usize) -> &[i32] {
        let y = y.min(self.size[1] - 1);
        &self.data[y * self.size[0]..][..self.size[0]]
    }

    /// Row `y` of the picture's.
    fn row(&self, y: usize, out: &mut [i32]) {
        let Some([across, down]) = self.along else {
            out.copy_from_slice(self.own(y));
            return;
        };
        let part = |at: usize, [first, step]: [f32; 2]| {
            let at = (first + at as f32 * step).max(0.0);
            let low = at as usize;
            (low, if self.smooth { at - low as f32 } else { 0.0 })
        };
        let (above, down) = part(y, down);
        let (above, below) = (self.own(above), self.own(above + 1));
        for (x, out) in out.iter_mut().enumerate() {
            let (left, across) = part(x, across);
            let left = left.min(self.size[0] - 1);
            let right = (left + 1).min(self.size[0] - 1);
            let mix = |a: f32, b: f32, part: f32| a + (b - a) * part;
            let at = |row: &[i32]| mix(row[left] as f32, row[right] as f32, across);
            *out = mix(at(above), at(below), down).round() as i32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::Full;
    use primejpeg::encode::{Options, encode_jp2};
    use std::sync::atomic::AtomicBool;

    /// One component whose numbers are all the same, or counted up from it.
    fn plane([width, height]: [u32; 2], precision: u8, first: i32, step: i32) -> Component {
        let top = (1 << precision) - 1;
        Component {
            width,
            height,
            precision,
            signed: false,
            data: (0..(width * height) as i32)
                .map(|i| (first + i * step) & top)
                .collect(),
        }
    }

    fn there_and_back(components: Vec<Component>, options: Options) -> Picture {
        let file = encode_jp2(&Image { components }, &options).unwrap();
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        read(Arc::new(file), &ask).unwrap()
    }

    fn numbers(picture: &Picture) -> Vec<u16> {
        let Full::Coded(coded, _) = picture.full() else {
            panic!("a curve is all there is between these and light")
        };
        match coded.sample {
            Sample::U8 => coded.bytes.iter().map(|&v| v.into()).collect(),
            _ => bytemuck::pod_collect_to_vec(&coded.bytes[..]),
        }
    }

    #[test]
    fn every_depth_keeps_its_numbers() {
        for bits in [1, 4, 8, 9, 12, 16] {
            let gray = plane([37, 21], bits, 0, 7);
            let want: Vec<u16> = gray.data.iter().map(|&v| v as u16).collect();
            let picture = there_and_back(vec![gray], Options::default());
            assert_eq!(picture.bits, bits.into());
            assert_eq!(numbers(&picture), want, "{bits} bits");
        }
    }

    #[test]
    fn differences_of_colour_in_fewer_places_become_red_green_and_blue() {
        let red = [76, 85, 255];
        let planes = [[31, 17], [16, 9], [16, 9]];
        let components = [0, 1, 2].map(|c| plane(planes[c], 8, red[c], 0));
        let options = Options {
            colour_space: Some(18),
            subsampling: vec![(1, 1), (2, 2), (2, 2)],
            ..Options::default()
        };
        let picture = there_and_back(components.into(), options);
        assert_eq!(picture.size, [31, 17]);
        for pixel in numbers(&picture).as_chunks::<3>().0 {
            assert!(
                pixel[0] >= 253 && pixel[1] <= 1 && pixel[2] <= 1,
                "{pixel:?}"
            );
        }
    }

    #[test]
    fn places_in_a_palette_become_its_colours() {
        let palette = vec![vec![10, 20, 30], vec![40, 50, 60], vec![70, 80, 90]];
        let mut places = plane([3, 1], 8, 0, 1);
        places.data = vec![2, 0, 1];
        let options = Options {
            palette: Some((palette, 8)),
            ..Options::default()
        };
        let picture = there_and_back(vec![places], options);
        assert_eq!(numbers(&picture), [30, 60, 90, 10, 40, 70, 20, 50, 80]);
    }

    #[test]
    fn labs_white_and_grey_have_no_colour() {
        for (lightness, light) in [(255, 1.0), (128, 0.187)] {
            let components = [lightness, 128, 96].map(|v| plane([5, 4], 8, v, 0));
            let options = Options {
                colour_space: Some(14),
                mct: Some(false),
                ..Options::default()
            };
            let picture = there_and_back(components.into(), options);
            let mut row = [[0.0; 4]; 5];
            picture.row(0, 2, &mut row);
            for v in &row[4][..3] {
                assert!((v - light).abs() < 0.004, "{row:?}");
            }
        }
    }
}
