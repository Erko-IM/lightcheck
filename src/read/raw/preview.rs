//! The camera's own picture inside a raw file.

use super::super::{Ask, jpeg};
use super::afar::{Afar, Spot};
use super::like::through;
use crate::color::{Named, Said, Source, Table, inverse, multiply};
use crate::picture::{About, Alpha, Area, Coded, Full, Part, Picture, Sample, Turn};
use crate::tags::Tags;
use flashraw::{FlashRaw, Orientation, PreviewEncoding, PreviewInfo, RawFormat, Rect};
use half::f16;
use memchr::memmem;
use std::cmp::Reverse;
use std::ops::Range;
use std::sync::Arc;

/// Pixels a JPEG can have and still be there in a few tens of milliseconds.
const QUICK: i64 = 12_000_000;
/// The least width that is more than a thumbnail.
const SEEN: u32 = 500;
/// The size of the thumbnails CHDK puts into the raw files it has Canon's
/// compact cameras write. They show plain counts, without any colours of the
/// camera's.
const CRUDE: [u32; 2] = [128, 96];
/// How much wider a preview can be than its picture and be all of it, a few
/// pixels more or less being no bar.
const SAME_SHAPE: Range<f64> = 0.985..1.015;

/// Every JPEG in a file, wherever it is, that is more than a thumbnail. The
/// largest comes first.
pub fn anywhere(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    // Three bytes of a sensor's counts can look like the start of one.
    const MOST: usize = 64;
    let from = memmem::find_iter(bytes, b"\xff\xd8\xff").map(|at| &bytes[at..]);
    let sized = from.filter_map(|jpeg| Some((jpeg::seen(jpeg)?, jpeg)));
    let mut all: Vec<_> = sized
        .filter(|([w, h], _)| *w.max(h) >= SEEN as usize)
        .take(MOST)
        .collect();
    all.sort_by_key(|([w, h], _)| Reverse(w * h));
    all.into_iter().map(|(_, jpeg)| jpeg)
}

/// The best to look at that is there soon.
pub fn largest(raw: &FlashRaw, ask: &Ask) -> Option<Picture> {
    // Thumbnails come last, and of the slow ones the quickest first.
    first(raw, ask, |seen, area| match (seen, area <= QUICK) {
        (true, true) => (2, area),
        (true, false) => (1, -area),
        (false, _) => (0, area),
    })
}

/// One to hold ours against, for which a few hundred pixels are plenty.
pub fn afar(raw: &FlashRaw, ask: &Ask) -> Option<Afar> {
    if raw.previews().iter().all(|p| [p.width, p.height] == CRUDE) {
        return None;
    }
    let picture = first(raw, ask, |seen, area| match seen {
        true => (1, -area),
        false => (0, area),
    })?;
    let from_xyz = inverse(Source::linear(Named::ProPhoto).to_xyz)?;
    let to_wide = multiply(&from_xyz, &picture.source.to_xyz).map(|row| row.map(|v| v as f32));
    // No more of its pixels than it takes for a fair mean of each spot.
    let enough = |level: &usize| picture.level_size(*level).into_iter().max() > Some(450);
    let level = (0..picture.levels()).rev().find(enough).unwrap_or(0);
    let full = picture.level_size(level);
    if level > 0 {
        picture.copied();
    }
    let spot = |[x, y, w, h]: [usize; 4]| {
        let (mut sum, mut most) = ([0f32; 3], 0f32);
        let mut add = |[r, g, b, _]: [f32; 4]| {
            for (sum, v) in sum.iter_mut().zip([r, g, b]) {
                *sum += v;
                most = most.max(v);
            }
        };
        match picture.part(level, Area { x, y, w, h }) {
            Part::Half(light, stride) => {
                for row in light.chunks(stride) {
                    row[..w].iter().for_each(|p| add(p.map(f16::to_f32)));
                }
            }
            Part::Whole(light) => light.into_iter().for_each(add),
        }
        let own = sum.map(|v| v / (w * h) as f32);
        Spot {
            light: through(&to_wide, own),
            burnt: most > 0.93,
            strong: own.iter().any(|v| *v < 0.001),
        }
    };
    Some(Afar::new(Afar::size(full), full, spot))
}

/// The one that ranks highest and can be read.
fn first(raw: &FlashRaw, ask: &Ask, rank: impl Fn(bool, i64) -> (u8, i64)) -> Option<Picture> {
    let mut all: Vec<&PreviewInfo> = raw.previews().iter().collect();
    all.sort_by_key(|p| {
        let area = i64::from(p.width) * i64::from(p.height);
        Reverse(rank(p.width.max(p.height) >= SEEN, area))
    });
    all.into_iter().find_map(|p| decode(raw, p, ask))
}

fn decode(raw: &FlashRaw, info: &PreviewInfo, ask: &Ask) -> Option<Picture> {
    let bytes = raw.preview_bytes(info).ok()?.to_vec();
    let ask = Ask {
        page: 0,
        untagged: raw.exif_bytes().and_then(space).unwrap_or(Named::Srgb),
        stop: ask.stop,
    };
    let mut picture = match info.encoding {
        PreviewEncoding::Jpeg => jpeg::read(Arc::new(bytes), &ask).ok()?,
        PreviewEncoding::Rgb8 => {
            let size = [info.width as usize, info.height as usize];
            let source = Source::assumed(ask.untagged);
            let table = Table::of_bits(&source, 8);
            let coded = Coded::packed(bytes, size[0], Sample::U8, 3, Alpha::None);
            if !coded.holds(size) {
                return None;
            }
            Picture::new(size, source, Full::Coded(coded, table), About::default())
        }
        _ => return None,
    };
    let own = picture.exif.as_deref().and_then(space);
    let own = own.or_else(|| raw.exif_bytes().and_then(space));
    let turn = Turn::from_exif(raw.frame_info().orientation.exif());
    let upright = info.orientation == Orientation::Normal
        || matches!(raw.format(), RawFormat::Iiq | RawFormat::Mos)
        || raw.metadata().make.starts_with("Sinar");
    if upright && turn != Turn::default() {
        picture = laid(&picture, turn)?;
    }
    let info = raw.frame_info();
    let [across, down] = super::stretch(raw);
    let shape =
        |area: Rect| f64::from(area.width) * across / (f64::from(area.height.max(1)) * down);
    let area = scene(&picture, shape(info.crop)).or_else(|| {
        let [w, h] = picture.size.map(|v| v as f64);
        let whole = SAME_SHAPE.contains(&(shape(info.active_area) * h / w));
        whole.then(|| inside(picture.size, info.active_area, info.crop))?
    })?;
    if area != [0, 0, picture.size[0], picture.size[1]] || own.is_some() {
        picture = part(&picture, area, own)?;
    }
    Some(picture)
}

/// A preview that is upright already, laid down the way the sensor saw it, as
/// others are. Phase One's, Leaf's and Sinar's all are, whatever their files
/// say.
fn laid(picture: &Picture, turn: Turn) -> Option<Picture> {
    let Full::Coded(coded, _) = picture.full() else {
        return None;
    };
    let [w, h] = picture.size;
    let size = turn.turned([w, h]);
    let (m, t) = turn.back(size.map(|v| v as f64));
    let n = coded.channels;
    let mut bytes = vec![0; w * h * n];
    for y in 0..h {
        for (x, pixel) in coded.raw(0, y, w).chunks_exact(n).enumerate() {
            let [x, y] = [x, y].map(|v| v as f64 + 0.5);
            let [x, y] = [0, 1].map(|i| (m[i][0] * x + m[i][1] * y + t[i]) as usize);
            bytes[(y * size[0] + x) * n..][..n].copy_from_slice(pixel);
        }
    }
    let source = picture.source.clone();
    let table = Table::of_bits(&source, 8);
    let coded = Coded::packed(bytes, size[0], Sample::U8, coded.colors, coded.alpha);
    let full = Full::Coded(coded, table);
    Some(Picture::new(size, source, full, About::default()))
}

/// Part of a picture, in the space given if its JPEG has no profile.
fn part(picture: &Picture, [x, y, w, h]: [usize; 4], space: Option<Named>) -> Option<Picture> {
    let Full::Coded(coded, _) = picture.full() else {
        return None;
    };
    let source = match (&picture.source.said, space) {
        (Said::Nothing(_), Some(space)) => Source::named(space),
        _ => picture.source.clone(),
    };
    let table = Table::of_bits(&source, 8);
    let coded = Coded {
        bytes: Arc::clone(&coded.bytes),
        start: coded.start + y * coded.stride + x * coded.channels * coded.sample.bytes(),
        ..*coded
    };
    let full = Full::Coded(coded, table);
    Some(Picture::new([w, h], source, full, About::default()))
}

/// Where the raw picture is in a preview of all that the sensor saw, which is
/// what Canon's show of a photo in a shape chosen in the camera.
fn inside(size: [usize; 2], active: Rect, crop: Rect) -> Option<[usize; 4]> {
    let part = |size: usize, [start, side]: [u32; 2], [from, all]: [u32; 2]| {
        let start = f64::from(start.checked_sub(from)?) / f64::from(all);
        let side = f64::from(side) / f64::from(all);
        let [start, side] = [start, side].map(|v| (v * size as f64).round() as usize);
        (side >= 16 && start + side <= size).then_some([start, side])
    };
    let [x, w] = part(size[0], [crop.x, crop.width], [active.x, active.width])?;
    let [y, h] = part(size[1], [crop.y, crop.height], [active.y, active.height])?;
    Some([x, y, w, h])
}

/// Where in a preview the sensor's picture is. Cameras keep previews in the
/// shape of their screen, with black around a picture of another shape.
/// `None` where something else is around it: the preview then doesn't show
/// what the sensor's picture will.
fn scene(picture: &Picture, shape: f64) -> Option<[usize; 4]> {
    let [w, h] = picture.size;
    // How wide it would have to be.
    let wide = shape * h as f64 / w as f64;
    if SAME_SHAPE.contains(&wide) {
        return Some([0, 0, w, h]);
    }
    let bar = |side: usize, part: f64| {
        let bar = (side as f64 * (1.0 - part.min(1.0)) / 2.0).round() as usize;
        // The JPEG's blocks blur its edge.
        if bar > 0 { bar + 1 } else { 0 }
    };
    let (x, y) = (bar(w, wide), bar(h, 1.0 / wide));
    if w < x * 2 + 16 || h < y * 2 + 16 {
        return None;
    }
    let mut row = vec![[0f32; 4]; w];
    let mut dark = |from: usize, y: usize, n: usize| {
        picture.row(from, y, &mut row[..n]);
        row[..n].iter().all(|p| p[..3].iter().all(|&v| v < 0.03))
    };
    let (beside, above) = (x.saturating_sub(4), y.saturating_sub(4));
    let black = (0..above).all(|i| dark(0, i, w) && dark(0, h - 1 - i, w))
        && (0..h).all(|i| dark(0, i, beside) && dark(w - beside, i, beside));
    black.then_some([x, y, w - x * 2, h - y * 2])
}

/// The space Exif says a picture is in. The standard only has sRGB and
/// "something else", which cameras mean Adobe RGB by.
fn space(exif: &[u8]) -> Option<Named> {
    let (tags, first) = Tags::new(exif)?;
    let photo = tags.directory(first).inner(0x8769)?;
    // Nikon says it in a note of its own, another TIFF inside.
    let note = photo.raw(0x927c).and_then(|n| n.strip_prefix(b"Nikon\0"));
    let nikon = note
        .and_then(|note| Tags::new(note.get(4..)?))
        .and_then(|(tags, first)| tags.directory(first).whole(0x1e));
    Some(match (nikon, photo.whole(0xa001)) {
        (Some(2), _) | (None, Some(2 | 0xffff)) => Named::AdobeRgb,
        (None, None) => return None,
        _ => Named::Srgb,
    })
}
