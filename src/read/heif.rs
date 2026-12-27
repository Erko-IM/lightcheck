//! HEIC, HEIF and AVIF: pictures coded as a frame of HEVC or AV1, whole or
//! cut into tiles.
//!
//! A photo goes straight from the decoder's planes to RGB. Rarer makes, such
//! as pictures laid over each other, come by way of heifer's own pictures,
//! which take several times the memory.

mod mix;
mod moving;
mod planes;

use super::{Ask, Error, believable, broken, convert, room};
use crate::color::{Named, Source};
use crate::exif;
use crate::gain::{self, Gain, How};
use crate::picture::{About, Alpha, Area, Coded, Picture, Sample, Turn};
use heifer_av1_dec::{ColorConfig, Decoder, NativePicture, ObuType, SamplePlanes, SequenceHeader};
use heifer_hevc_dec::decoder::{
    DecodeOptions, DecodeWorkspace, DecodedFrameView, decode_picture_view_into,
};
use heifer_hevc_dec::{nal::NalUnit, params::ParameterSets};
use heifer_isobmff::boxes::{Av1Config, ColorInfo, HevcConfig, Property};
use heifer_isobmff::{HeifFile, ItemId, is_image_item};
use planes::{Form, Frame, Planes};
use rayon::prelude::*;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

/// What files of this kind say they are, or are compatible with.
const BRANDS: [&[u8; 4]; 15] = [
    b"avif", b"avis", b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"hevm", b"hevs",
    b"mif1", b"mif2", b"msf1", b"miaf", b"avci",
];

/// More pixels than this, and a file is taken for a broken one.
const MOST: usize = 1 << 30;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    let Some([a, b, c, d, b'f', b't', b'y', b'p']) = bytes.first_chunk() else {
        return false;
    };
    let end = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
    let brands = bytes[8..end.clamp(8, bytes.len())].as_chunks().0;
    brands.iter().take(64).any(|brand| BRANDS.contains(&brand))
}

/// A file up to where its boxes end. What a program left after the last one
/// isn't part of the picture. A box with some of the picture stays even if it
/// goes on past the end, and whether one does is said too: such a file is cut
/// short, also where what is missing is not of the picture itself.
fn boxes(bytes: &[u8]) -> (&[u8], bool) {
    let mut left = bytes;
    while let Some(&[a, b, c, d, ref name @ ..]) = left.first_chunk::<8>() {
        let (size, least) = match u32::from_be_bytes([a, b, c, d]) {
            // It goes on to the end.
            0 => return (bytes, false),
            1 => {
                let long = left[8..].first_chunk().map(|v| u64::from_be_bytes(*v));
                (long.unwrap_or(0), 16)
            }
            size => (size.into(), 8),
        };
        let size = usize::try_from(size).ok().filter(|&size| size >= least);
        match size.and_then(|size| left.get(size..)) {
            Some(after) => left = after,
            None if [b"ftyp", b"meta", b"mdat", b"moov"].contains(&name) => return (bytes, true),
            None => return (&bytes[..bytes.len() - left.len()], false),
        }
    }
    (bytes, false)
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let (all, short) = boxes(&bytes);
    if let Some(mut picture) = moving::read(all, ask)? {
        picture.short |= short;
        return Ok(picture);
    }
    let file = HeifFile::parse(all).map_err(broken)?;
    let pages = pages(&file);
    let id = pages.get(ask.page).copied().unwrap_or(file.primary_id);
    let still = match Still::read(&file, id, ask)? {
        Some(still) => still,
        None => Still::by_heifer(&file, id)?,
    };
    let turn = still.turn;
    let mut picture = picture(&file, id, still, pages.len(), ask)?;
    picture.gain = gain(&bytes, &file, id, turn, picture.exif.as_deref());
    picture.short |= short;
    Ok(picture)
}

/// The gain map of a picture, turned as that is.
fn gain(
    bytes: &Arc<Vec<u8>>,
    file: &HeifFile,
    id: ItemId,
    turn: Turn,
    exif: Option<&[u8]>,
) -> Option<Arc<Gain>> {
    let bright = file.items.iter().filter(|i| i.item_type.0 == *b"tmap");
    let mut bright = bright.map(|item| item.id).take(gain::PARTS);
    let iso = bright.find_map(|bright| {
        let [normal, map] = file.referenced_items(bright, b"dimg") else {
            return None;
        };
        let said = file.item_data(bright).ok()?;
        // After the version of how it is kept in this kind of file.
        let how = How::iso(said.strip_prefix(&[0])?)?;
        (*normal == id).then(|| (*map, how, source(file, bright)))
    });
    let apple = || {
        file.referencing_items(id, b"auxl")
            .into_iter()
            .take(gain::PARTS)
            .find_map(|map| {
                let named = file.item_properties(map).ok()?.any(
                    |p| matches!(p, Property::AuxiliaryType(t) if t == heifer::APPLE_GAIN_MAP),
                );
                if !named {
                    return None;
                }
                let how = How::apple(&file.xmp(map).ok()??, exif)?;
                Some((map, how, None))
            })
    };
    let (map, how, space) = iso.or_else(apple)?;
    let (w, h) = file.image_size(map).ok()??;
    if w as usize * h as usize > gain::MOST {
        return None;
    }
    let bytes = Arc::clone(bytes);
    Gain::new(how, space, bytes.len(), move |stop| {
        let file = HeifFile::parse(boxes(&bytes).0).ok()?;
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop,
        };
        let still = Still::read(&file, map, &ask).ok()??;
        (still.turn == turn).then_some((still.size, still.coded, still.bits))
    })
}

/// The largest of the small pictures that cameras put in beside a large one.
pub fn early(bytes: &[u8], ask: &Ask) -> Option<Picture> {
    let (bytes, _) = boxes(bytes);
    if let Some(first) = moving::early(bytes, ask) {
        return Some(first);
    }
    let file = HeifFile::parse(bytes).ok()?;
    let pages = pages(&file);
    let id = *pages.get(ask.page)?;
    let size = |id| {
        let (w, h) = file.image_size(id).ok()??;
        Some([w, h].map(u64::from))
    };
    let [w, h] = size(id)?;
    // The picture itself is there as soon if each core has few pixels to do.
    if w * h < (rayon::current_num_threads() as u64) << 21 {
        return None;
    }
    let small = file.referencing_items(id, b"thmb").into_iter();
    let same = |&id: &ItemId| {
        size(id).is_some_and(|[a, b]| (a * h).abs_diff(b * w) < b * w / 32 && a * b < w * h / 4)
    };
    let small = small
        .filter(same)
        .max_by_key(|&id| size(id).map(|[w, h]| w * h))?;
    let still = Still::read(&file, small, ask).ok()??;
    let mut early = picture(&file, id, still, pages.len(), ask).ok()?;
    early.real = Some([w, h].map(|side| side as usize));
    Some(early)
}

/// A still with what the file says of the picture it is, or is of.
fn picture(
    file: &HeifFile,
    id: ItemId,
    still: Still,
    pages: usize,
    ask: &Ask,
) -> Result<Picture, Error> {
    let exif = file.exif(id).ok().flatten();
    let ask = &ask.told(exif.as_deref());
    let about = About {
        format: format(file, id),
        bits: still.bits,
        turn: still.turn,
        facts: exif.as_deref().map(|e| exif::read(e).0).unwrap_or_default(),
        exif,
        xmp: file.xmp(id).ok().flatten(),
        pages,
        ..Default::default()
    };
    convert::picture(still.size, still.coded, source(file, id), about, ask)
}

/// The pictures meant to be looked at, the main one first. Tiles, thumbnails
/// and what only goes with a picture, its alpha or its depth, aren't.
fn pages(file: &HeifFile) -> Vec<ItemId> {
    let pixels = |id| {
        let size = file.image_size(id).ok().flatten();
        size.map_or(0, |(w, h)| u64::from(w) * u64::from(h))
    };
    // Some files name a thumbnail as the main one.
    let large = file.referenced_items(file.primary_id, b"thmb").first();
    let main = large
        .copied()
        .filter(|&large| pixels(large) > pixels(file.primary_id))
        .unwrap_or(file.primary_id);
    let mut parts = HashSet::from([main, file.primary_id]);
    for reference in &file.references {
        match &reference.ref_type.0 {
            b"dimg" => parts.extend(&reference.to),
            b"thmb" | b"auxl" => {
                parts.insert(reference.from);
            }
            _ => {}
        }
    }
    let others = file
        .items
        .iter()
        .filter(|item| !item.hidden && is_image_item(item.item_type) && !parts.contains(&item.id));
    std::iter::once(main)
        .chain(others.map(|item| item.id))
        .collect()
}

/// A picture, the first of those it is made of, the first of those that is
/// made of, down to one that is coded.
fn line(file: &HeifFile, id: ItemId) -> impl Iterator<Item = ItemId> {
    let first = |&id: &ItemId| file.referenced_items(id, b"dimg").first().copied();
    std::iter::successors(Some(id), first).take(8)
}

fn format(file: &HeifFile, id: ItemId) -> &'static str {
    let name = |id| match &file.item(id).ok()?.item_type.0 {
        b"hvc1" | b"hev1" => Some("HEIC"),
        b"av01" => Some("AVIF"),
        _ => None,
    };
    line(file, id).find_map(name).unwrap_or("HEIF")
}

/// Primaries, transfer, matrix, and whether samples use all their values.
type Nclx = ([u16; 3], bool);

fn nclx(file: &HeifFile, id: ItemId) -> Option<Nclx> {
    line(file, id).find_map(|id| {
        file.item_properties(id).ok()?.find_map(|p| match *p {
            Property::Color(ColorInfo::Nclx {
                primaries,
                transfer,
                matrix,
                full_range,
            }) => Some(([primaries, transfer, matrix], full_range)),
            _ => None,
        })
    })
}

/// What planes hold with what the file says of them, which goes before what
/// they say themselves.
fn corrected(file: &HeifFile, id: ItemId, mut form: Form) -> Form {
    if let Some(([_, _, matrix], full)) = nclx(file, id) {
        (form.matrix, form.full) = (matrix, full);
    }
    // Greys in HEVC, which most alphas are, use all values even where the
    // file says otherwise: that is how Apple and libheif read and write them.
    form.full |= form.gray && format(file, id) == "HEIC";
    form
}

/// The space a picture's colours are in: its profile, or else what the file
/// or the coded picture itself says.
fn source(file: &HeifFile, id: ItemId) -> Option<Source> {
    if let Ok(Some(icc)) = file.icc_profile(id)
        && let Some(source) = convert::profile(icc, 3)
    {
        return Some(source);
    }
    let own = |id| {
        let hevc = || hevc_space(file.hevc_config(id).ok()??);
        let av1 = || av1_space(&file.av1_config(id).ok()??, &file.item_data(id).ok()?);
        hevc().or_else(av1)
    };
    nclx(file, id)
        .and_then(|([primaries, transfer, _], _)| space(primaries, transfer))
        .or_else(|| line(file, id).find_map(own))
}

/// The space ITU-T H.273 numbers so, 2 being for what isn't said.
fn space(primaries: u16, transfer: u16) -> Option<Source> {
    let said = |code: u16, usual: u8| {
        if code == 2 {
            Some(usual)
        } else {
            code.try_into().ok()
        }
    };
    if (primaries, transfer) == (2, 2) {
        return None;
    }
    Source::from_cicp(said(primaries, 1)?, said(transfer, 13)?)
}

fn hevc_space(config: &HevcConfig) -> Option<Source> {
    let mut sets = ParameterSets::default();
    for nal in &config.nal_units {
        sets.add(&NalUnit::parse(nal).ok()?).ok()?;
    }
    let vui = sets.sps.iter().flatten().find_map(|sps| sps.vui.as_ref())?;
    space(
        vui.colour_primaries.into(),
        vui.transfer_characteristics.into(),
    )
}

fn av1_space(config: &Av1Config, data: &[u8]) -> Option<Source> {
    let header = |obus| {
        let mut obus = heifer_av1_dec::obus(obus).flatten();
        let header = obus.find(|obu| obu.obu_type == ObuType::SequenceHeader)?;
        SequenceHeader::parse(header.payload).ok()
    };
    let color = header(&config.config_obus).or_else(|| header(data))?.color;
    space(
        color.color_primaries.into(),
        color.transfer_characteristics.into(),
    )
}

/// The picture of how see-through this one is.
fn alpha(file: &HeifFile, id: ItemId) -> Option<ItemId> {
    let is_alpha = |id: &ItemId| {
        file.item_properties(*id).is_ok_and(|mut all| {
            all.any(|p| matches!(p, Property::AuxiliaryType(kind) if means_alpha(kind)))
        })
    };
    file.referencing_items(id, b"auxl")
        .into_iter()
        .find(is_alpha)
}

fn means_alpha(kind: &str) -> bool {
    matches!(
        kind,
        "urn:mpeg:hevc:2015:auxid:1" | "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha"
    )
}

/// One picture of a file, as its pixels are kept.
struct Still {
    size: [usize; 2],
    coded: Coded,
    bits: u32,
    turn: Turn,
}

impl Still {
    /// `None` for a rarer make than a coded picture or a grid of them.
    fn read(file: &HeifFile, id: ItemId, ask: &Ask) -> Result<Option<Still>, Error> {
        let Some(tiles) = Tiles::new(file, id) else {
            return Ok(None);
        };
        let mut planes = tiles.planes(file, ask)?;
        planes.form = corrected(file, id, planes.form);
        if !planes.mixes() {
            return Ok(None);
        }
        let (area, turn) = shown(file, id, planes.size);
        let alpha = alpha(file, id);
        let see_through = match alpha.map(|alpha| (alpha, Tiles::new(file, alpha))) {
            None => None,
            Some((_, None)) => return Ok(None),
            Some((alpha, Some(tiles))) => {
                let mut alphas = tiles.planes(file, ask)?;
                alphas.form = corrected(file, alpha, alphas.form);
                if alphas.size != planes.size {
                    let (its, _) = shown(file, alpha, alphas.size);
                    alphas = alphas.fitted(its, area, planes.size)?;
                }
                let multiplied = file.referenced_items(id, b"prem").contains(&alpha);
                let kind = if multiplied {
                    Alpha::Multiplied
                } else {
                    Alpha::Straight
                };
                Some((alphas, kind))
            }
        };
        let bits = planes.form.depth();
        let mut coded = pixels(planes, see_through, ask)?;
        let pixel = coded.channels * coded.sample.bytes();
        coded.start = area.y * coded.stride + area.x * pixel;
        Ok(Some(Still {
            size: [area.w, area.h],
            coded,
            bits,
            turn,
        }))
    }

    fn by_heifer(file: &HeifFile, id: ItemId) -> Result<Still, Error> {
        // A small picture can be laid on a canvas of any size.
        let most = (file.file_size() * 8192 + (1 << 24)).min(1 << 28);
        let options = heifer::Options::new().with_max_pixels(most);
        let image = heifer::decode_item(file, id, &options).map_err(broken)?;
        let size = [image.width as usize, image.height as usize];
        let bits = u32::from(image.bit_depth).max(8);
        let (alpha, channels) = match image.has_alpha {
            true => (Alpha::Straight, 4),
            false => (Alpha::None, 3),
        };
        let sample = if bits > 8 { Sample::U16 } else { Sample::U8 };
        let wide = sample.bytes();
        let mut out = room(size[0], size[1], channels * wide)?;
        out.par_chunks_mut(size[0] * channels * wide)
            .zip(image.data.par_chunks(size[0] * 4))
            .for_each(|(out, from)| {
                for (out, from) in out
                    .chunks_exact_mut(channels * wide)
                    .zip(from.as_chunks::<4>().0)
                {
                    for (out, v) in out.chunks_exact_mut(wide).zip(from) {
                        out.copy_from_slice(&v.to_le_bytes()[..wide]);
                    }
                }
            });
        Ok(Still {
            size,
            coded: Coded::packed(out, size[0], sample, 3, alpha),
            bits,
            turn: Turn::default(),
        })
    }
}

/// Planes as RGB, or as greys if that is all they have, with how see-through
/// each pixel is.
fn pixels(planes: Planes, alpha: Option<(Planes, Alpha)>, ask: &Ask) -> Result<Coded, Error> {
    let (size, bits) = (planes.size, planes.form.depth());
    let colors = if planes.form.gray { 1 } else { 3 };
    let channels = colors + usize::from(alpha.is_some());
    let sample = if bits > 8 { Sample::U16 } else { Sample::U8 };
    let mut out = room(size[0], size[1], channels * sample.bytes())?;
    if planes.form.gray {
        planes.grays(0, channels, bits, &mut out, ask)?;
    } else {
        planes.colors(channels, &mut out, ask)?;
    }
    drop(planes);
    let kind = match alpha {
        None => Alpha::None,
        Some((planes, kind)) => {
            planes.grays(colors, channels, bits, &mut out, ask)?;
            kind
        }
    };
    Ok(Coded::packed(out, size[0], sample, colors, kind))
}

/// Which part of a picture is meant to be seen, and turned how.
fn shown(file: &HeifFile, id: ItemId, [w, h]: [usize; 2]) -> (Area, Turn) {
    let mut area = Area { x: 0, y: 0, w, h };
    let mut turn = Turn::default();
    // In the order the file has them.
    for property in file.item_properties(id).into_iter().flatten() {
        let (mirrored, quarters) = turn.parts();
        match *property {
            // Quarters against the clock.
            Property::Rotation(against) => turn = turn.then(4 - against % 4),
            // What was turned before is mirrored with it: turned the other way.
            Property::Mirror(upside_down) => {
                let half = if upside_down { 2 } else { 0 };
                turn = Turn::from_parts(!mirrored, 4 - quarters + half);
            }
            Property::CleanAperture {
                width,
                height,
                horiz_offset,
                vert_offset,
            } => {
                let [w, h] = turn.turned([area.w, area.h]);
                let across = kept(w, width, horiz_offset);
                if let (Some((x, w)), Some((y, h))) = (across, kept(h, height, vert_offset)) {
                    area = part(area, turn, Area { x, y, w, h });
                }
            }
            _ => {}
        }
    }
    (area, turn)
}

/// Where a part of a turned picture was before it was turned.
fn part(whole: Area, turn: Turn, part: Area) -> Area {
    let (m, t) = turn.back([whole.w as f64, whole.h as f64]);
    let corner = |x: usize, y: usize| {
        [0, 1].map(|i| (m[i][0] * x as f64 + m[i][1] * y as f64 + t[i]).round() as usize)
    };
    let (a, b) = (
        corner(part.x, part.y),
        corner(part.x + part.w, part.y + part.h),
    );
    Area {
        x: whole.x + a[0].min(b[0]),
        y: whole.y + a[1].min(b[1]),
        w: a[0].abs_diff(b[0]),
        h: a[1].abs_diff(b[1]),
    }
}

/// Where the part of a side that is kept starts, and its length. The file
/// has that as a fraction, and how far its middle is from the side's.
fn kept(side: usize, length: (u32, u32), offset: (i32, u32)) -> Option<(usize, usize)> {
    let part = |over: f64, under: u32| (under > 0).then(|| over / f64::from(under));
    let length = part(length.0.into(), length.1)?;
    let middle = part(offset.0.into(), offset.1)? + (side as f64 - 1.0) / 2.0;
    let start = (middle - (length - 1.0) / 2.0).round().max(0.0) as usize;
    let length = (length.round() as usize).min(side.saturating_sub(start));
    (length > 0).then_some((start, length))
}

/// The coded pictures that make up one. One that isn't cut up is a single
/// tile.
struct Tiles {
    ids: Vec<ItemId>,
    across: usize,
    /// How much of each one shows.
    each: [usize; 2],
    size: [usize; 2],
}

impl Tiles {
    fn new(file: &HeifFile, id: ItemId) -> Option<Tiles> {
        let size = |id| {
            let (w, h) = file.image_size(id).ok()??;
            Some([w as usize, h as usize])
        };
        // Those that need another one to be decoded.
        let led = |r: &&heifer_isobmff::boxes::ItemReference| r.ref_type.0 == *b"pred";
        let led: HashSet<ItemId> = file.references.iter().filter(led).map(|r| r.from).collect();
        let coded = |id: ItemId| {
            let is = |kind: &[u8; 4]| matches!(kind, b"hvc1" | b"hev1" | b"av01");
            file.item(id).is_ok_and(|item| is(&item.item_type.0)) && !led.contains(&id)
        };
        if coded(id) {
            let size = size(id)?;
            return Some(Tiles {
                ids: vec![id],
                across: 1,
                each: size,
                size,
            });
        }
        let grid = file.grid(id).ok()?;
        let ids = file.referenced_items(id, b"dimg").to_vec();
        let each = size(*ids.first()?)?;
        let size = [grid.output_width as usize, grid.output_height as usize];
        let count = [grid.columns, grid.rows].map(usize::from);
        // One with an alpha, a cut or a turn of its own.
        let own: HashSet<ItemId> = (file.references.iter())
            .filter(|r| r.ref_type.0 == *b"auxl")
            .flat_map(|r| r.to.iter().copied())
            .collect();
        let [w, h] = each;
        let whole = Area { x: 0, y: 0, w, h };
        let as_is = |id| shown(file, id, each) == (whole, Turn::default());
        let plain = |&id: &ItemId| coded(id) && !own.contains(&id) && as_is(id);
        let covers = (0..2).all(|i| each[i].saturating_mul(count[i]) >= size[i]);
        (ids.len() == count[0] * count[1] && covers && ids.iter().all(plain)).then_some(Tiles {
            ids,
            across: count[0],
            each,
            size,
        })
    }

    /// Decodes them all, each to its place.
    fn planes(&self, file: &HeifFile, ask: &Ask) -> Result<Planes, Error> {
        let (each, whole) = (self.each, self.ids.len() == 1);
        if self.size[0].saturating_mul(self.size[1]) > MOST {
            return Err(broken("it says it is too large"));
        }
        // The same tile can be there any number of times.
        if !whole {
            believable(self.size, file.file_size() as usize)?;
        }
        // Coded, a picture may be a block larger than what shows of it, and
        // one in several layers has some of other sizes.
        let most = (each[0] as u64 + 64) * (each[1] as u64 + 64) * 4;
        let limits = Limits {
            size: each,
            most: most.min(1 << 28),
            threads: if whole {
                rayon::current_num_threads()
            } else {
                1
            },
        };
        let all: Mutex<Option<Planes>> = Mutex::new(None);
        // The one that takes longest first: at the end, everybody else would
        // wait for it.
        let mut order: Vec<usize> = (0..self.ids.len()).collect();
        order.sort_by_key(|&i| Reverse(file.stored_size(self.ids[i]).unwrap_or(0)));
        let tiles = order.into_iter().par_bridge();
        tiles.try_for_each_init(Scratch::default, |scratch, i| {
            let id = self.ids[i];
            ask.go_on()?;
            let at = [i % self.across * each[0], i / self.across * each[1]];
            decode(file, id, limits, scratch, |frame| {
                let mut all = all.lock().unwrap_or_else(PoisonError::into_inner);
                let all = match &mut *all {
                    Some(all) => all,
                    none => {
                        let mut size = self.size;
                        if whole {
                            size = [0, 1].map(|i| size[i].min(frame.size[i]));
                        }
                        none.insert(Planes::new(frame.form, size)?)
                    }
                };
                all.put(frame, each, at)
            })
        })?;
        let all = all.into_inner().unwrap_or_else(PoisonError::into_inner);
        all.ok_or_else(|| broken("there is no picture in it"))
    }
}

/// What decoding a frame may take.
#[derive(Clone, Copy)]
struct Limits {
    /// What the file says there is to see.
    size: [usize; 2],
    /// Pixels.
    most: u64,
    threads: usize,
}

/// Memory one tile after another is decoded in.
#[derive(Default)]
struct Scratch {
    stream: Vec<u8>,
    work: DecodeWorkspace,
}

/// Decodes one coded picture, and hands over its planes while they are there.
fn decode(
    file: &HeifFile,
    id: ItemId,
    limits: Limits,
    scratch: &mut Scratch,
    then: impl FnOnce(&Frame) -> Result<(), Error>,
) -> Result<(), Error> {
    if file.item(id).map_err(broken)?.item_type.0 != *b"av01" {
        file.hevc_bitstream_into(id, &mut scratch.stream)
            .map_err(broken)?;
        let options = DecodeOptions::new().with_max_pixels(limits.most);
        let (view, _) = decode_picture_view_into(&scratch.stream, options, &mut scratch.work)
            .map_err(broken)?;
        return then(&hevc_frame(&view));
    }
    let config = file.av1_config(id).ok().flatten();
    let head = config.map(|config| config.config_obus).unwrap_or_default();
    let data = file.item_data(id).map_err(broken)?;
    let frames = heifer_av1_dec::frames(&data, &head).map_err(broken)?;
    let mut decoder = Decoder::new()
        .with_threads(limits.threads)
        .with_max_pixels(limits.most);
    // One in layers is several frames, each better than the one before, or
    // larger, and then the file says how far to go.
    let (mut best, mut pixels) = (None, 0);
    for frame in &frames {
        let (w, h) = (frame.header.upscaled_width, frame.header.frame_height);
        if best.is_some() && (w as usize > limits.size[0] || h as usize > limits.size[1]) {
            break;
        }
        pixels += u64::from(w) * u64::from(h);
        if pixels > limits.most * 4 {
            return Err(broken("it has too many frames"));
        }
        if let Some(picture) = decoder.decode_native(frame).map_err(broken)? {
            best = Some((picture, frame.sequence.color));
        }
    }
    let (picture, color) = best.ok_or_else(|| broken("there is no picture in it"))?;
    then(&av1_frame(&picture, &color))
}

/// A plane from one of its samples on, as bytes, and those in a row.
fn plane<T: bytemuck::Pod>(all: &[T], stride: usize, [x, y]: [u32; 2]) -> (Cow<'_, [u8]>, usize) {
    let part = all.get(y as usize * stride + x as usize..);
    let bytes = bytemuck::cast_slice(part.unwrap_or_default());
    (Cow::Borrowed(bytes), stride * size_of::<T>())
}

fn hevc_frame<'a>(view: &DecodedFrameView<'a>) -> Frame<'a> {
    let crop = view.crop();
    let gray = view.chroma_format() == 0;
    let form = Form {
        gray,
        bits: view.bit_depth().map(u32::from),
        shared: match view.chroma_format() {
            1 => [2, 2],
            2 => [2, 1],
            _ => [1, 1],
        },
        // The file has no word on it. This is how Apple does it, whose phones
        // write most of these files.
        first: [true; 2],
        matrix: view.matrix_coeffs().into(),
        full: view.full_range(),
    };
    Frame {
        form,
        size: [crop.widths[0] as usize, crop.heights[0] as usize],
        planes: [0, 1, 2].map(|c| {
            let at = [crop.x[c], crop.y[c]];
            match *view {
                DecodedFrameView::U8(frame, _) => {
                    plane(&frame.planes[c], frame.widths[c] as usize, at)
                }
                // A moving picture's decoder has 8 bits in 16 as well.
                DecodedFrameView::U16(frame, _) if form.depth() == 8 => {
                    let bytes = frame.planes[c].iter().map(|&v| v as u8).collect();
                    (Cow::Owned(bytes), frame.widths[c] as usize)
                }
                DecodedFrameView::U16(frame, _) => {
                    plane(&frame.planes[c], frame.widths[c] as usize, at)
                }
            }
        }),
    }
}

fn av1_frame<'a>(picture: &'a NativePicture, color: &ColorConfig) -> Frame<'a> {
    let shared = [picture.subsampling_x, picture.subsampling_y].map(|s| 1 + usize::from(s));
    let count = match &picture.planes {
        SamplePlanes::U8(planes) => planes.len(),
        SamplePlanes::U16(planes) => planes.len(),
    };
    let size = [picture.width as usize, picture.height as usize];
    let form = Form {
        gray: count < 3,
        bits: [picture.bit_depth.into(); 2],
        shared,
        // Mostly it isn't said, by writers that take the average of the
        // pixels.
        first: match color.chroma_sample_position {
            1 => [true, false],
            2 => [true, true],
            _ => [false, false],
        },
        matrix: color.matrix_coefficients.into(),
        full: color.full_range,
    };
    Frame {
        form,
        size,
        planes: [0, 1, 2].map(|c| {
            let stride = if c == 0 {
                size[0]
            } else {
                size[0].div_ceil(shared[0])
            };
            match &picture.planes {
                SamplePlanes::U8(planes) => {
                    plane(planes.get(c).map_or(&[], |p| &p[..]), stride, [0, 0])
                }
                SamplePlanes::U16(planes) => {
                    plane(planes.get(c).map_or(&[], |p| &p[..]), stride, [0, 0])
                }
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{Named, Said};
    use crate::picture::Full;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    fn sample(name: &str) -> Vec<u8> {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        std::fs::read(folder.join(name)).unwrap()
    }

    fn picture(name: &str) -> Picture {
        picture_of(sample(name))
    }

    fn picture_of(file: Vec<u8>) -> Picture {
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        read(Arc::new(file), &ask).unwrap()
    }

    /// A row's samples as they are in memory.
    fn row(picture: &Picture, y: usize) -> Vec<u16> {
        let Full::Coded(coded, _) = picture.full() else {
            unreachable!()
        };
        let raw = coded.raw(0, y, picture.size[0]);
        match coded.sample {
            Sample::U8 => raw.iter().map(|&v| v.into()).collect(),
            _ => {
                let pairs = raw.as_chunks::<2>().0;
                pairs.iter().map(|&v| u16::from_le_bytes(v)).collect()
            }
        }
    }

    /// Whether the middle of each quarter is of the colour it should be, as
    /// one sees them.
    fn quarters(picture: &Picture, want: [[u16; 3]; 4]) {
        let (m, t) = picture.turn.back(picture.size.map(|v| v as f64));
        let [w, h] = picture.upright();
        for (i, want) in want.into_iter().enumerate() {
            let [x, y] = [w * (1 + i % 2 * 2) / 4, h * (1 + i / 2 * 2) / 4].map(|v| v as f64 + 0.5);
            let [x, y] = [0, 1].map(|i| (m[i][0] * x + m[i][1] * y + t[i]) as usize);
            let row = row(picture, y);
            let got = &row[x * row.len() / picture.size[0]..][..3];
            let near = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3);
            assert!(near, "quarter {i} is {got:?}, not {want:?}");
        }
    }

    const RED: [u16; 3] = [200, 60, 50];
    const GREEN: [u16; 3] = [60, 170, 70];
    const BLUE: [u16; 3] = [50, 80, 190];
    const GRAY: [u16; 3] = [215, 215, 215];

    #[test]
    fn a_photo_held_sideways_is_upright_with_all_it_says() {
        let photo = picture("heic-turned.heic");
        assert_eq!((photo.size, photo.upright()), ([96, 64], [64, 96]));
        quarters(&photo, [BLUE, RED, GRAY, GREEN]);
        assert_eq!((photo.format, photo.bits), ("HEIC", 8));
        assert_eq!(photo.source.name, "Display P3");
        assert!(photo.exif.is_some() && photo.xmp.is_some());
    }

    /// Both made by macOS from quarters that get 1, 2, 4 and 1.5 times as
    /// bright, or to a value of 0, 128, 255 and 64 of what Apple's own kind has.
    #[test]
    fn a_gain_map_is_read_when_it_is_asked_for() {
        let part = |value: f32| 1.0 + 3.0 * (value / 255.0).powf(2.2);
        let apple = [part(0.0), part(128.0), 4.0, part(64.0)];
        for (name, peak, want) in [
            ("heic-gain-iso.heic", 2.059, [1.0, 2.0, 4.0, 1.5]),
            ("heic-gain-apple.heic", 4.0, apple),
        ] {
            let photo = picture(name);
            assert_eq!((photo.pages, photo.peak), (1, 1.0));
            let gain = photo.gain.as_ref().unwrap();
            assert!((gain.peak() - peak).abs() < 1e-3, "{}", gain.peak());
            let map = gain.stops(&AtomicBool::new(false)).unwrap();
            let [w, h] = map.size;
            assert_eq!((map.channels, w * 2), (1, h * 3));
            for (i, want) in want.into_iter().enumerate() {
                let [x, y] = [w * (1 + i % 2 * 2) / 4, h * (1 + i / 2 * 2) / 4];
                let got = map.values[y * w + x].to_f32().exp2();
                assert!((got / want - 1.0).abs() < 0.03, "{name}, {i}: {got}");
            }
        }
        assert!(picture("heic-turned.heic").gain.is_none());
    }

    #[test]
    fn a_gain_map_that_is_not_right_for_the_picture_is_left_out() {
        let with = |changes: &[(&[u8], &[u8])]| {
            let mut file = sample("heic-gain-iso.heic");
            for (from, to) in changes {
                let mut found = file.windows(from.len()).enumerate();
                let (at, _) = found.find(|(_, there)| there == from).unwrap();
                file[at..at + to.len()].copy_from_slice(to);
            }
            picture_of(file).gain
        };
        let stops = |gain: Option<Arc<Gain>>| gain.unwrap().stops(&AtomicBool::new(false));
        assert!(stops(with(&[])).is_some());
        // What the map, the second item, has of the file's list: its size, two
        // more, how it is coded, and its turn. The ninth is none.
        let map = [2, 5, 0x87, 0x8c, 0x83];
        assert!(stops(with(&[(&map, &[2, 5, 0x87, 0x8c, 0x89])])).is_none());
        // The size that the bright picture has.
        let size = |side: u32| {
            [
                b"ispe\0\0\0\0",
                &side.to_be_bytes()[..],
                &side.to_be_bytes(),
            ]
            .concat()
        };
        let large = |side| {
            let old = b"ispe\0\0\0\0\0\0\0\x40\0\0\0\x60";
            with(&[(old, &size(side)), (&map, &[8])])
        };
        assert!(large(8000).is_some() && large(9000).is_none());
        // Made for the first item, the photo, or for another.
        let made_for = |item| {
            with(&[(
                b"dimg\0\x03\0\x02\0\x01",
                &[b"dimg\0\x03\0\x02\0", &[item][..]].concat(),
            )])
        };
        assert!(made_for(1).is_some() && made_for(2).is_none());
        // Not all of its 44 bytes.
        let there = |bytes| {
            let (old, new) = (
                [0, 0, 6, 0x49, 0, 0, 0, 44],
                [0, 0, 6, 0x49, 0, 0, 0, bytes],
            );
            stops(with(&[(&old, &new)])).is_some()
        };
        assert!(there(44) && !there(43) && !there(20));
    }

    #[test]
    fn tiles_and_layers_end_up_in_their_places() {
        // Two tiles with alphas in two more, turned, mirrored and cut.
        let tiles = picture("heic-tiles.heic");
        assert_eq!(tiles.upright(), [56, 170]);
        assert!(tiles.has_alpha());
        quarters(&tiles, [RED, BLUE, RED, BLUE]);
        let layers = picture("heic-overlay.heic");
        assert_eq!((layers.size, layers.has_alpha()), ([126, 84], false));
        quarters(&layers, [RED, GREEN, BLUE, GRAY]);
        assert_eq!(row(&layers, 2)[..3], [255, 0, 0], "what no layer covers");
    }

    #[test]
    fn what_a_program_left_after_the_last_box_changes_nothing() {
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        let more: [&[u8]; 3] = [b"a note, not a box", b"\xff\xd8\xff\xe0 a JPEG", &[7; 300]];
        for (name, last) in [
            ("heic-gain-iso.heic", "its gain map"),
            ("avif-moving.avifs", "a later frame"),
            ("avif-gray.avif", "the picture"),
        ] {
            let whole = picture(name);
            assert!(!whole.short, "{name}");
            for more in more {
                let same = picture_of([&sample(name)[..], more].concat());
                assert_eq!((same.size, same.short), (whole.size, false), "{name}");
                assert_eq!(same.frames(), whole.frames(), "{name}");
                assert_eq!(row(&same, 3), row(&whole, 3), "{name}");
                let gain = |p: &Picture| p.gain.as_ref()?.stops(ask.stop).map(|_| ());
                assert_eq!(gain(&same), gain(&whole), "{name}");
            }
            // One that ends early is still told apart, whatever comes last.
            let mut cut = sample(name);
            cut.truncate(cut.len() - 1);
            match read(Arc::new(cut), &ask) {
                Ok(some) => assert!(some.short && last != "the picture", "{name}"),
                Err(e) => assert!(
                    e.to_string().contains("unexpected end") && last == "the picture",
                    "{name}: {e}"
                ),
            }
        }
    }

    #[test]
    fn deep_samples_keep_their_bits() {
        let camera = picture("heic-422.hif");
        assert_eq!(camera.bits, 10);
        assert!(matches!(camera.source.said, Said::Cicp([9, 16])));
        for (x, want) in [(8, [0, 282, 0]), (40, [1023, 385, 93])] {
            let got = &row(&camera, 24)[x * 3..][..3];
            let near = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2);
            assert!(near, "{got:?} for {want:?}");
        }
        let exact = picture("avif-12-bit.avif");
        assert_eq!((exact.format, exact.bits), ("AVIF", 12));
        let ramp = (0..96).flat_map(|x| [2048, x * 4095 / 95, 2048]);
        assert!(ramp.eq(row(&exact, 3).into_iter().map(u32::from)));
    }

    #[test]
    fn grays_of_a_limited_range_go_from_black_to_white() {
        let ramp = picture("avif-gray.avif");
        let want = (0..128).map(|x| {
            let v = (x * 1023 / 127) as f32;
            ((v - 64.0) * 1023.0 / 876.0 + 0.5).clamp(0.0, 1023.0) as u16
        });
        assert!(want.eq(row(&ramp, 0)));
    }

    #[test]
    fn frames_come_in_order_and_stay_as_long_as_they_should() {
        let frames = |name| {
            let first = picture(name);
            let all = std::iter::once(&first).chain(&first.next);
            all.map(|p| {
                (
                    row(p, 9)[..row(p, 9).len() / 48].to_vec(),
                    p.stays.as_millis(),
                )
            })
            .collect::<Vec<_>>()
        };
        let [red, green, blue, white] = [[254, 0, 0], [0, 255, 1], [0, 0, 254], [255; 3]];
        // Kept as red, white, green, blue.
        let want = [red, green, blue, white].map(|color| (color.to_vec(), 100));
        assert_eq!(frames("heic-moving.heics"), want);
        let want = [
            (red, 255, 40),
            (green, 205, 80),
            (blue, 155, 120),
            (white, 105, 200),
        ];
        let want = want.map(|([r, g, b], a, time)| (vec![r, g, b, a], time));
        assert_eq!(frames("avif-moving.avifs"), want);
    }
}
