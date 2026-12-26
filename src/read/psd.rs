//! Photoshop's PSD, and PSB for larger ones: the picture that all the layers
//! make together, which comes last in the file for programs that don't know
//! layers.
//!
//! Its channels lie one after the other, each row packed on its own, so every
//! thread takes rows from all over the file and weaves them into pixels.

use super::bytes::Bytes;
use super::convert::{self, Way};
use super::{Ask, Error, broken, inflate, jpeg, room};
use crate::color::{Named, Source};
use crate::exif;
use crate::picture::{About, Alpha, Coded, Full, Picture, Sample};
use rayon::prelude::*;
use std::borrow::Cow;
use std::sync::Arc;

const BITMAP: u16 = 0;
const GRAY: u16 = 1;
const INDEXED: u16 = 2;
const RGB: u16 = 3;
const CMYK: u16 = 4;
const MULTICHANNEL: u16 = 7;
const DUOTONE: u16 = 8;
const LAB: u16 = 9;

/// Numbers of the file's resources.
const THUMBNAIL: u16 = 1036;
const PROFILE: u16 = 1039;
const CLEAR_INDEX: u16 = 1047;
const ALPHAS: u16 = 1053;
const VERSION: u16 = 1057;
const EXIF: u16 = 1058;
const XMP: u16 = 1060;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(b"8BPS\0\x01") || bytes.starts_with(b"8BPS\0\x02")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let file = File::new(&bytes).ok_or_else(|| broken("it ends early"))?;
    let ask = &ask.told(file.resource(EXIF));
    match file.merged(&bytes, ask) {
        Err(Error::Stopped) => Err(Error::Stopped),
        Ok(picture) if !(file.unmerged() && blank(&picture)) => Ok(picture),
        other => {
            let cut = matches!(&other, Err(why) if *why == broken("it ends early"));
            let Some(mut small) = file.preview(ask) else {
                return other;
            };
            small.short |= cut;
            Ok(small)
        }
    }
}

/// Whether there is nothing but one colour in it.
fn blank(picture: &Picture) -> bool {
    match picture.full() {
        Full::Coded(coded, _) => {
            let pixel = coded.channels * coded.sample.bytes();
            let bytes = &coded.bytes[coded.start..];
            bytes.par_chunks_exact(pixel).all(|p| p == &bytes[..pixel])
        }
        Full::Light(level) => level.light.par_iter().all(|p| p == &level.light[0]),
    }
}

struct File<'a> {
    /// A PSB, some of whose sizes take 8 bytes.
    wide: bool,
    channels: usize,
    size: [usize; 2],
    bits: u32,
    mode: u16,
    /// The colours of an indexed picture: all reds, all greens, all blues.
    palette: &'a [u8],
    resources: &'a [u8],
    layers: &'a [u8],
    /// How the merged picture is packed, and that picture.
    packing: u16,
    merged: &'a [u8],
}

impl<'a> File<'a> {
    fn new(bytes: &'a [u8]) -> Option<File<'a>> {
        let mut bytes = Bytes(bytes.get(4..)?);
        let wide = bytes.u16()? == 2;
        bytes.take(6)?;
        let channels = bytes.u16()?.into();
        let (height, width) = (bytes.u32()? as usize, bytes.u32()? as usize);
        let (bits, mode) = (bytes.u16()?.into(), bytes.u16()?);
        let mut block = |wide| {
            let size = size(&mut bytes, wide)?;
            // One that is cut off is taken as far as it goes.
            bytes.take(size.min(bytes.0.len()))
        };
        let (palette, resources, layers) = (block(false)?, block(false)?, block(wide)?);
        Some(File {
            wide,
            channels,
            size: [width, height],
            bits,
            mode,
            palette,
            resources,
            layers,
            packing: bytes.u16().unwrap_or(0),
            merged: bytes.0,
        })
    }

    fn resource(&self, id: u16) -> Option<&'a [u8]> {
        let mut rest = Bytes(self.resources);
        loop {
            rest.take(4)?;
            let found = rest.u16()?;
            // A name, whose length and itself take an even number of bytes.
            let name = usize::from(rest.u8()?);
            rest.take(name | 1)?;
            let size = rest.u32()? as usize;
            let data = rest.take(size)?;
            if found == id {
                return Some(data).filter(|data| !data.is_empty());
            }
            rest.take(size % 2)?;
        }
    }

    fn about(&self) -> About {
        let exif = self.resource(EXIF).map(<[u8]>::to_vec);
        let (facts, turn) = exif.as_deref().map(exif::read).unwrap_or_default();
        About {
            format: if self.wide { "PSB" } else { "PSD" },
            bits: self.bits,
            float: self.bits == 32,
            turn,
            facts,
            exif,
            xmp: self.resource(XMP).map(<[u8]>::to_vec),
            ..Default::default()
        }
    }

    /// Whether the file says that its merged picture is only a stand-in.
    fn unmerged(&self) -> bool {
        let said = self.resource(VERSION).and_then(|v| v.get(4));
        said == Some(&0)
    }

    /// The small picture that is in there for lists of files.
    fn preview(&self, ask: &Ask) -> Option<Picture> {
        // Its size comes before the JPEG.
        let jpeg = self.resource(THUMBNAIL)?.get(28..)?;
        let mut small = jpeg::read(Arc::new(jpeg.to_vec()), ask).ok()?;
        let about = self.about();
        small.format = if self.wide {
            "PSB, preview only"
        } else {
            "PSD, preview only"
        };
        (small.turn, small.facts) = (about.turn, about.facts);
        (small.exif, small.xmp) = (about.exif, about.xmp);
        Some(small)
    }

    /// The blocks after the layers, each with a name of four letters.
    fn blocks(&self) -> impl Iterator<Item = (&'a [u8], &'a [u8])> {
        let mut rest = Bytes(self.layers);
        let wide = self.wide;
        let skipped = (|| {
            let layers = size(&mut rest, wide)?;
            rest.take(layers)?;
            let mask = rest.u32()? as usize;
            rest.take(mask)
        })();
        if skipped.is_none() {
            rest = Bytes(&[]);
        }
        std::iter::from_fn(move || {
            rest.take(4)?;
            let name = rest.take(4)?;
            let long = matches!(
                name,
                b"LMsk"
                    | b"Lr16"
                    | b"Lr32"
                    | b"Layr"
                    | b"Mt16"
                    | b"Mt32"
                    | b"Mtrn"
                    | b"Alph"
                    | b"FMsk"
                    | b"lnk2"
                    | b"FEid"
                    | b"FXid"
                    | b"PxSD"
            );
            let size = size(&mut rest, wide && long)?;
            let data = rest.take(size)?;
            rest.take(size.wrapping_neg() % 4);
            Some((name, data))
        })
    }

    /// Whether the channel after the colours says how much of the picture is
    /// there. Any other is a selection someone kept.
    fn see_through(&self) -> bool {
        if let Some(ids) = self.resource(ALPHAS) {
            return ids.starts_with(&[0; 4]);
        }
        // The count of layers is below zero then, or a block says so.
        let mut layers = Bytes(self.layers);
        let count = size(&mut layers, self.wide)
            .filter(|&size| size > 0)
            .and_then(|_| layers.u16());
        count.is_some_and(|count| (count as i16) < 0)
            || self
                .blocks()
                .any(|(name, _)| matches!(name, b"Mt16" | b"Mt32" | b"Mtrn"))
    }

    fn merged(&self, file: &Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
        let [width, height] = self.size;
        let colors = match self.mode {
            BITMAP | GRAY | INDEXED | DUOTONE => 1,
            RGB | LAB => 3,
            // Channels that belong to no space are mostly those of one that
            // was taken apart, in the same order.
            MULTICHANNEL if self.channels == 1 => 1,
            CMYK | MULTICHANNEL => 4,
            _ => return Err(Error::Unknown),
        };
        if !matches!(self.bits, 1 | 8 | 16 | 32)
            || (self.bits == 1) != (self.mode == BITMAP)
            || self.channels < if self.mode == MULTICHANNEL { 1 } else { colors }
            || !(1..=300_000).contains(&width)
            || !(1..=300_000).contains(&height)
        {
            return Err(Error::Unknown);
        }
        let see_through = self.channels > colors && self.mode != MULTICHANNEL && self.see_through();
        let used = colors + usize::from(see_through);
        let lone = see_through.then(|| self.lone(colors)).flatten();
        let on_white = see_through && lone.is_none();
        let planes = match lone {
            Some(planes) => planes,
            None => Planes::new(
                self.packing,
                self.merged,
                [self.channels, used.min(self.channels)],
                self.size,
                self.bits,
                self.wide,
            )?,
        };
        ask.go_on()?;
        let about = About {
            short: planes.short,
            ..self.about()
        };
        let source = self
            .resource(PROFILE)
            .and_then(|icc| convert::profile(icc, colors));
        if self.bits == 32 || self.mode == LAB {
            return self.light(&planes, colors, see_through, source, about, ask);
        }

        let (bytes, sample) = if self.bits == 16 {
            (2, Sample::u16(true))
        } else {
            (1, Sample::U8)
        };
        let alpha = if see_through {
            Alpha::Straight
        } else {
            Alpha::None
        };
        // One channel is the picture already.
        if self.packing == 0
            && used == 1
            && self.bits >= 8
            && self.mode != INDEXED
            && self.merged.len() >= height * planes.row
        {
            let coded = Coded {
                bytes: Arc::clone(file),
                start: file.len() - self.merged.len(),
                stride: planes.row,
                sample,
                colors: 1,
                channels: 1,
                alpha,
            };
            return convert::picture(self.size, coded, source, about, ask);
        }
        if self.mode == INDEXED {
            return self.indexed(&planes, source, about, ask);
        }
        let mut out = room(width, height, used * bytes)?;
        let row = width * used * bytes;
        out.par_chunks_exact_mut(row)
            .enumerate()
            .try_for_each_init(
                || vec![0; planes.row * used],
                |scratch, (y, out)| {
                    if y % 64 == 0 {
                        ask.go_on()?;
                    }
                    if self.bits == 1 {
                        let row = planes.row(0, y, scratch);
                        for (x, out) in out.iter_mut().enumerate() {
                            // Set where it is black.
                            *out = !row[x / 8] >> (7 - x % 8) & 1;
                        }
                        return Ok(());
                    }
                    let mut rows = [&[][..]; 5];
                    for (c, scratch) in scratch.chunks_exact_mut(planes.row).enumerate() {
                        rows[c] = planes.row(c, y, scratch);
                    }
                    weave(&rows[..used], bytes, out);
                    if on_white {
                        without_white(out, used, bytes);
                    }
                    if colors == 4 {
                        // Ink is counted from full.
                        for pixel in out.chunks_exact_mut(used * bytes) {
                            pixel[..colors * bytes].iter_mut().for_each(|b| *b = !*b);
                        }
                    }
                    Ok(())
                },
            )?;
        let coded = Coded {
            colors,
            ..Coded::packed(out, width, sample, colors, alpha)
        };
        convert::picture(self.size, coded, source, about, ask)
    }

    /// The only layer, colours first, if it is all of the picture and nothing
    /// is done to it. The merged one shows it on white, which leaves less of
    /// a colour the more there is to see through it.
    fn lone(&self, colors: usize) -> Option<Planes<'a>> {
        if !matches!(self.mode, GRAY | RGB) || !matches!(self.bits, 8 | 16) {
            return None;
        }
        let own = self.blocks().find(|(name, _)| name == b"Lr16");
        let mut rest = Bytes(own.map_or(self.layers, |(_, data)| data));
        if own.is_none() {
            size(&mut rest, self.wide)?;
        }
        let count = rest.u16()? as i16;
        let place: [[u8; 4]; 4] = [rest.array()?, rest.array()?, rest.array()?, rest.array()?];
        let [width, height] = self.size;
        let whole = place.map(|v| u32::from_be_bytes(v) as usize) == [0, 0, height, width];
        let channels = usize::from(rest.u16()?);
        if count.unsigned_abs() != 1 || !whole || channels != colors + 1 {
            return None;
        }
        let mut sizes = Vec::new();
        for _ in 0..channels {
            sizes.push((usize::from(rest.u16()?), size(&mut rest, self.wide)?));
        }
        // Normal, fully there, on its own and in sight, without a mask, and
        // with no more said about it than its name.
        let how: [u8; 12] = rest.array()?;
        let more = rest.u32()? as usize;
        let more = rest.take(more)?;
        let name = usize::from(*more.get(8)?);
        if !how.starts_with(b"8BIMnorm\xff\0")
            || how[10] & 2 != 0
            || !more.starts_with(&[0; 8])
            || more.len() != 8 + (1 + name).next_multiple_of(4)
        {
            return None;
        }
        let mut planes: Vec<Option<Planes>> = (0..channels).map(|_| None).collect();
        for (id, size) in sizes {
            let mut data = Bytes(rest.take(size)?);
            let packing = data.u16()?;
            // The alpha's number is -1.
            let c = if id == 0xffff { colors } else { id };
            let own = Planes::new(packing, data.0, [1, 1], self.size, self.bits, self.wide);
            *planes.get_mut(c)? = own.ok();
        }
        let planes = planes.into_iter().collect::<Option<Vec<_>>>()?;
        Some(Planes {
            height,
            row: planes[0].row,
            short: planes.iter().any(|plane| plane.short),
            rows: Rows::Apart(planes),
        })
    }

    /// Colours by number out of the palette.
    fn indexed(
        &self,
        planes: &Planes,
        source: Option<Source>,
        about: About,
        ask: &Ask,
    ) -> Result<Picture, Error> {
        let palette = self.palette;
        if palette.len() < 768 {
            return Err(broken("its list of colours is missing"));
        }
        let clear = self
            .resource(CLEAR_INDEX)
            .and_then(|data| Bytes(data).u16())
            .filter(|&index| index < 256);
        let (alpha, channels) = match clear {
            Some(_) => (Alpha::Straight, 4),
            None => (Alpha::None, 3),
        };
        let [width, height] = self.size;
        let mut out = room(width, height, channels)?;
        out.par_chunks_exact_mut(width * channels)
            .enumerate()
            .for_each_init(
                || vec![0; planes.row],
                |scratch, (y, out)| {
                    let row = planes.row(0, y, scratch);
                    for (pixel, &index) in out.chunks_exact_mut(channels).zip(row) {
                        let index = usize::from(index);
                        for c in 0..3 {
                            pixel[c] = palette[c * 256 + index];
                        }
                        if let Some(clear) = clear {
                            pixel[3] = if index == usize::from(clear) { 0 } else { 255 };
                        }
                    }
                },
            );
        let coded = Coded::packed(out, width, Sample::U8, 3, alpha);
        convert::picture(self.size, coded, source, about, ask)
    }

    /// Lab, and floating point, which holds light brighter than white too.
    fn light(
        &self,
        planes: &Planes,
        colors: usize,
        see_through: bool,
        source: Option<Source>,
        about: About,
        ask: &Ask,
    ) -> Result<Picture, Error> {
        let lab = self.mode == LAB;
        let (way, source) = if lab {
            (Way::Lab, Source::linear(Named::ProPhoto))
        } else {
            // Photoshop's own have a profile, whose curve is none.
            let source = source.unwrap_or_else(|| Source::assumed_light(ask.untagged));
            Way::new(Some(source), colors, ask.untagged)?
        };
        let used = colors + usize::from(see_through);
        let bytes = self.bits as usize / 8;
        // Lab's two axes have their zero in the middle.
        let middle = [0.0, 128.0 / 255.0, 32768.0 / 65535.0][bytes.min(2)];
        let full = convert::rows(self.size, ask, |y, out| {
            let mut scratch = vec![0; planes.row * used];
            let mut rows = [&[][..]; 5];
            for (c, scratch) in scratch.chunks_exact_mut(planes.row).enumerate() {
                rows[c] = planes.row(c, y, scratch);
            }
            let value = |c: usize, x: usize| match (&rows[c][x * bytes..][..bytes], bytes) {
                (b, 4) => f32::from_be_bytes([b[0], b[1], b[2], b[3]]),
                (b, 2) => f32::from(u16::from_be_bytes([b[0], b[1]])) / 65535.0,
                (b, _) => f32::from(b[0]) / 255.0,
            };
            let mut from = Vec::with_capacity(out.len() * colors);
            for (x, out) in out.iter_mut().enumerate() {
                let a = if see_through {
                    value(colors, x).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                out[3] = a;
                for c in 0..colors {
                    let v = value(c, x);
                    let behind = if lab && c > 0 { middle } else { 1.0 };
                    from.push(if a > 0.0 {
                        (v - behind * (1.0 - a)) / a
                    } else {
                        v
                    });
                }
            }
            if lab {
                let unit = if bytes == 2 { 65535.0 / 256.0 } else { 255.0 };
                for p in from.as_chunks_mut::<3>().0 {
                    p[0] *= 100.0;
                    p[1] = p[1] * unit - 128.0;
                    p[2] = p[2] * unit - 128.0;
                }
            }
            way.run(colors, &from, out)?;
            convert::multiply(out);
            Ok(())
        })?;
        Ok(Picture::new(self.size, source, full, about))
    }
}

/// A size of 8 bytes or 4.
fn size(bytes: &mut Bytes, wide: bool) -> Option<usize> {
    if wide {
        bytes.u64()?.try_into().ok()
    } else {
        bytes.u32().map(|size| size as usize)
    }
}

/// The channels of a picture, one after the other.
struct Planes<'a> {
    rows: Rows<'a>,
    height: usize,
    /// Bytes of one channel's row.
    row: usize,
    /// Whether the file is over before all of them.
    short: bool,
}

enum Rows<'a> {
    Plain(Cow<'a, [u8]>),
    /// As runs, and where those of each row start.
    Runs(&'a [u8], Vec<usize>),
    /// Each channel packed by itself.
    Apart(Vec<Planes<'a>>),
}

impl<'a> Planes<'a> {
    /// `channels` is how many there are, and how many of them are of use.
    fn new(
        packing: u16,
        data: &'a [u8],
        [channels, used]: [usize; 2],
        [width, height]: [usize; 2],
        bits: u32,
        wide: bool,
    ) -> Result<Planes<'a>, Error> {
        let row = (width * bits as usize).div_ceil(8);
        let all = used * height * row;
        // Less than this, and too much is missing to show the rest of it.
        let least = match packing {
            0 => all,
            1 => used * height * 2 * row.div_ceil(128),
            _ => all / 1032,
        };
        if data.len() < least / 4 * 3 {
            return Err(broken("it ends early"));
        }
        let mut short = data.len() < least;
        let rows = match packing {
            0 => Rows::Plain(data.into()),
            1 => {
                let each = if wide { 4 } else { 2 };
                let mut sizes = Bytes(data);
                let mut at = channels * height * each;
                let mut starts = Vec::with_capacity(used * height + 1);
                starts.push(at);
                for _ in 0..used * height {
                    let size = if wide {
                        sizes.u32()
                    } else {
                        sizes.u16().map(u32::from)
                    };
                    let size = size.ok_or_else(|| broken("it ends early"))?;
                    at = at.saturating_add(size as usize);
                    starts.push(at);
                }
                short = data.len() < at;
                Rows::Runs(data, starts)
            }
            2 | 3 => {
                let mut out = room(row, used * height, 1)?;
                inflate::small(data, &mut out)?;
                if packing == 3 {
                    out.par_chunks_exact_mut(row)
                        .for_each(|row| unpredict(row, bits));
                }
                Rows::Plain(out.into())
            }
            _ => return Err(Error::Unknown),
        };
        Ok(Planes {
            rows,
            height,
            row,
            short,
        })
    }

    /// One row of a channel, unpacked into `scratch` if it has to be. What is
    /// missing of it is full, which is white, or no ink.
    fn row<'b>(&'b self, channel: usize, y: usize, scratch: &'b mut [u8]) -> &'b [u8] {
        let i = channel * self.height + y;
        let done = match &self.rows {
            Rows::Apart(channels) => return channels[channel].row(0, y, scratch),
            Rows::Plain(bytes) => {
                let rest = bytes.get(i * self.row..).unwrap_or_default();
                if let Some(row) = rest.get(..self.row) {
                    return row;
                }
                scratch[..rest.len()].copy_from_slice(rest);
                rest.len()
            }
            Rows::Runs(bytes, starts) => match starts.get(i..i + 2) {
                Some(&[start, end]) => {
                    let packed = bytes.get(start..end.min(bytes.len()));
                    unpack(packed.unwrap_or_default(), scratch)
                }
                _ => 0,
            },
        };
        scratch[done..].fill(0xff);
        scratch
    }
}

/// Apple's PackBits, which TIFF has too. Says how much of `out` it filled.
fn unpack(mut from: &[u8], out: &mut [u8]) -> usize {
    let mut at = 0;
    while at < out.len()
        && let [n, rest @ ..] = from
    {
        // Where there is room for the most there can be, that much is
        // written, as it is quicker than being exact.
        let n = *n as i8;
        let to = &mut out[at..];
        if n >= 0 {
            let count = (n as usize + 1).min(rest.len()).min(to.len());
            match (rest.first_chunk::<128>(), to.first_chunk_mut()) {
                (Some(from), Some(to)) => *to = *from,
                _ => to[..count].copy_from_slice(&rest[..count]),
            }
            from = &rest[count..];
            at += count;
        } else if n == -128 {
            from = rest;
        } else if let [value, rest @ ..] = rest {
            let count = (1 + usize::from(n.unsigned_abs())).min(to.len());
            match to.first_chunk_mut::<128>() {
                Some(to) => to.fill(*value),
                _ => to[..count].fill(*value),
            }
            from = rest;
            at += count;
        } else {
            break;
        }
    }
    at
}

/// Undoes the steps between neighbours that a row is stored as.
fn unpredict(row: &mut [u8], bits: u32) {
    match bits {
        16 => {
            let mut sum = 0u16;
            for v in row.as_chunks_mut::<2>().0 {
                sum = sum.wrapping_add(u16::from_be_bytes(*v));
                *v = sum.to_be_bytes();
            }
        }
        _ => {
            let mut sum = 0u8;
            for v in row.iter_mut() {
                sum = sum.wrapping_add(*v);
                *v = sum;
            }
        }
    }
    if bits == 32 {
        // All the highest bytes first, then all the next.
        let from = row.to_vec();
        let count = row.len() / 4;
        for (i, v) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *v = [0, 1, 2, 3].map(|b| from[b * count + i]);
        }
    }
}

/// Puts the channels' samples, of 1 byte or 2, next to each other.
fn weave(rows: &[&[u8]], bytes: usize, out: &mut [u8]) {
    fn some<const B: usize, const N: usize>(rows: &[&[u8]], out: &mut [u8]) {
        let (out, _) = out.as_chunks_mut::<B>();
        let (out, _) = out.as_chunks_mut::<N>();
        let width = out.len();
        let rows: [&[[u8; B]]; N] = std::array::from_fn(|c| &rows[c].as_chunks::<B>().0[..width]);
        for x in 0..width {
            for c in 0..N {
                out[x][c] = rows[c][x];
            }
        }
    }
    match (bytes, rows.len()) {
        (1, 1) => some::<1, 1>(rows, out),
        (1, 2) => some::<1, 2>(rows, out),
        (1, 3) => some::<1, 3>(rows, out),
        (1, 4) => some::<1, 4>(rows, out),
        (1, _) => some::<1, 5>(rows, out),
        (_, 1) => some::<2, 1>(rows, out),
        (_, 2) => some::<2, 2>(rows, out),
        (_, 3) => some::<2, 3>(rows, out),
        (_, 4) => some::<2, 4>(rows, out),
        _ => some::<2, 5>(rows, out),
    }
}

/// Colours that show through are stored blended with white. Takes it out
/// again; `channels` counts the alpha, which is last.
fn without_white(out: &mut [u8], channels: usize, bytes: usize) {
    if bytes == 1 {
        for pixel in out.chunks_exact_mut(channels) {
            let a = u32::from(pixel[channels - 1]);
            if a == 0 || a == 255 {
                continue;
            }
            for v in &mut pixel[..channels - 1] {
                *v = (((u32::from(*v) + a).saturating_sub(255) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    } else {
        for pixel in out.as_chunks_mut::<2>().0.chunks_exact_mut(channels) {
            let a = u32::from(u16::from_be_bytes(pixel[channels - 1]));
            if a == 0 || a == 65535 {
                continue;
            }
            for v in &mut pixel[..channels - 1] {
                let own = (u32::from(u16::from_be_bytes(*v)) + a).saturating_sub(65535);
                let own = (u64::from(own) * 65535 + u64::from(a) / 2) / u64::from(a);
                *v = (own.min(65535) as u16).to_be_bytes();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn file(mode: u16, bits: u16, channels: u16, size: [u32; 2], resources: &[u8]) -> Vec<u8> {
        let mut out = b"8BPS\0\x01\0\0\0\0\0\0".to_vec();
        out.extend(channels.to_be_bytes());
        out.extend(size[1].to_be_bytes());
        out.extend(size[0].to_be_bytes());
        out.extend([bits, mode].map(u16::to_be_bytes).concat());
        out.extend(0u32.to_be_bytes());
        out.extend((resources.len() as u32).to_be_bytes());
        out.extend(resources);
        out.extend(0u32.to_be_bytes());
        out
    }

    fn resource(id: u16, data: &[u8]) -> Vec<u8> {
        let mut out = b"8BIM".to_vec();
        out.extend(id.to_be_bytes());
        out.extend([0, 0]);
        out.extend((data.len() as u32).to_be_bytes());
        out.extend(data);
        out.resize(out.len().next_multiple_of(2), 0);
        out
    }

    fn opened(bytes: Vec<u8>) -> Picture {
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        read(Arc::new(bytes), &ask).unwrap()
    }

    fn samples(picture: &Picture) -> Vec<u16> {
        let Full::Coded(coded, _) = picture.full() else {
            panic!("whole numbers stay as they are");
        };
        let row = |y| coded.raw(0, y, picture.size[0]).as_chunks::<2>().0;
        let rows = (0..picture.size[1]).flat_map(row);
        rows.map(|&b| u16::from_be_bytes(b)).collect()
    }

    #[test]
    fn however_it_is_packed_the_samples_are_the_same() {
        // Two rows of three pixels, reds first.
        let planes: [u16; 18] = [
            1, 2, 3, 4, 5, 6, 700, 700, 700, 700, 700, 700, 9, 65535, 0, 1, 256, 255,
        ];
        let plain = planes.map(u16::to_be_bytes).concat();
        let packed = |packing: u16, data: &[u8]| {
            let start = file(RGB, 16, 3, [3, 2], &[]);
            [&start, &packing.to_be_bytes()[..], data].concat()
        };
        let zip = |data: &[u8]| {
            let mut out = Vec::with_capacity(200);
            flate2::Compress::new(flate2::Compression::fast(), true)
                .compress_vec(data, &mut out, flate2::FlushCompress::Finish)
                .unwrap();
            out
        };
        let mut runs = Vec::new();
        for _ in 0..6 {
            runs.extend(7u16.to_be_bytes());
        }
        for row in plain.as_chunks::<6>().0 {
            runs.push(5);
            runs.extend(row);
        }
        let mut steps = planes;
        for row in steps.as_chunks_mut::<3>().0 {
            for x in [2, 1] {
                row[x] = row[x].wrapping_sub(row[x - 1]);
            }
        }
        let steps = steps.map(u16::to_be_bytes).concat();
        let want = [
            1, 700, 9, 2, 700, 65535, 3, 700, 0, 4, 700, 1, 5, 700, 256, 6, 700, 255,
        ];
        for (packing, data) in [
            (0, plain.clone()),
            (1, runs),
            (2, zip(&plain)),
            (3, zip(&steps)),
        ] {
            let picture = opened(packed(packing, &data));
            assert_eq!(samples(&picture), want, "packing {packing}");
            assert_eq!((picture.bits, picture.format), (16, "PSD"));
        }
    }

    #[test]
    fn runs_unpack_within_their_row() {
        let mut out = [9; 5];
        assert_eq!(unpack(&[1, 7, 8, 254, 3], &mut out), 5);
        assert_eq!(out, [7, 8, 3, 3, 3]);
        assert_eq!(unpack(&[128, 129, 4], &mut out), 5, "no more than fits");
        assert_eq!(out, [4; 5]);
        assert_eq!(unpack(&[4, 1, 2], &mut out), 2, "no more than there is");
    }

    #[test]
    fn floating_point_comes_apart_into_bytes() {
        let values = [1.0f32, 0.5, -2.0, 1e6];
        let mut row = vec![0; 16];
        for (i, v) in values.iter().enumerate() {
            for (b, byte) in v.to_be_bytes().into_iter().enumerate() {
                row[b * 4 + i] = byte;
            }
        }
        for i in (1..16).rev() {
            row[i] = row[i].wrapping_sub(row[i - 1]);
        }
        unpredict(&mut row, 32);
        assert_eq!(row, values.map(f32::to_be_bytes).concat());
    }

    #[test]
    fn the_white_behind_is_taken_out_of_what_shows_through() {
        // Black, half there, and red, a fifth there, both on white.
        let planes = [127, 255, 127, 204, 127, 204, 128, 51];
        let clear = resource(ALPHAS, &[0; 4]);
        let start = file(RGB, 8, 4, [2, 1], &clear);
        let picture = opened([&start, &[0; 2][..], &planes].concat());
        let mut row = [[0f32; 4]; 2];
        picture.row(0, 0, &mut row);
        assert_eq!(row[0], [0.0, 0.0, 0.0, 128.0 / 255.0]);
        assert_eq!(row[1], [0.2, 0.0, 0.0, 0.2]);

        // The same as a selection that was kept, which isn't part of it.
        let start = file(RGB, 8, 4, [2, 1], &resource(ALPHAS, &[0, 0, 0, 5]));
        let picture = opened([&start, &[0; 2][..], &planes].concat());
        assert!(!picture.has_alpha());
    }

    #[test]
    fn paper_is_white_and_a_set_bit_is_black() {
        let start = file(CMYK, 16, 4, [1, 1], &[]);
        let paper = opened([&start, &[0, 0][..], &[255; 8]].concat());
        let start = file(BITMAP, 1, 1, [9, 1], &[]);
        let bits = opened([&start, &[0, 0, 0b0101_1111, 0x80][..]].concat());
        let mut row = [[0f32; 4]; 9];
        paper.row(0, 0, &mut row[..1]);
        assert_eq!(row[0], [1.0; 4]);
        bits.row(0, 0, &mut row);
        let white = row.map(|p| p[0]);
        assert_eq!(white, [1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn light_without_a_profile_is_in_a_space_that_is_assumed() {
        let start = file(RGB, 32, 3, [1, 1], &[]);
        let picture = opened([&start, &[0; 2][..], &[0; 12]].concat());
        let name = &picture.source.name;
        assert_eq!(name, "sRGB linear, assumed, as the file doesn't say");
    }

    #[test]
    fn a_file_cut_off_shows_what_there_is() {
        let start = file(GRAY, 8, 1, [4, 4], &[]);
        let whole = [&start, &[0; 2][..], &[7; 13]].concat();
        let picture = opened(whole.clone());
        let mut row = [[0f32; 4]; 4];
        picture.row(0, 3, &mut row);
        assert_eq!((row[0][0] < 0.1, row[1][0]), (true, 1.0));
        assert!(File::new(&whole[..20]).is_none());
    }
}
