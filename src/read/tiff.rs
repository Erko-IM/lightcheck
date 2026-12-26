//! TIFF: any depth, any of its compressions, in strips or tiles, each
//! decoded on a thread of its own.
//!
//! Most of a large TIFF's time goes into moving its bytes, so they move as
//! little as possible. An uncompressed picture is drawn from the file as
//! read, and a compressed one decodes straight into place.

use super::convert::{self, Way};
use super::fax::{Rows, unpack};
use super::{Ask, Error, believable, broken, inflate, lzw, room};
use crate::color::{Kind, Source, Table};
use crate::exif;
use crate::picture::{About, Alpha, Coded, Full, Picture, Sample, Turn};
use crate::tags::{Directory, Tags};
use rayon::prelude::*;
use std::sync::{Arc, Mutex, PoisonError};

pub fn knows(bytes: &[u8], _: &str) -> bool {
    [b"II\x2a\0", b"MM\0\x2a", b"II\x2b\0", b"MM\0\x2b"]
        .iter()
        .any(|magic| bytes.starts_with(*magic))
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let (tags, first) = Tags::new(&bytes).ok_or(Error::Unknown)?;
    let all = tags.directories(first);
    // Smaller copies of a picture and masks aren't pages.
    let is_page = |d: &&Directory| d.whole_or(254, 0) & 5 == 0 && d.find(256).is_some();
    let pages: Vec<&Directory> = all.iter().filter(is_page).collect();
    let page = match pages.get(ask.page) {
        Some(page) => page,
        None => all
            .first()
            .ok_or_else(|| broken("there is no picture in it"))?,
    };
    let frame = Frame::new(page)?;
    let size = [frame.width, frame.height];
    match frame.compression {
        // A row of a fax can be a single bit.
        2..=4 if size[1] / 8 <= bytes.len() => {}
        _ => believable(size, bytes.len())?,
    }
    // Bytes count as well, of which a pixel can have 512, and those of tiles
    // that reach past the picture.
    let row = frame.across() * frame.row() * frame.plane_count();
    let rows = frame.down() * frame.chunk[1];
    believable([row.div_ceil(16), rows], bytes.len())
        .map_err(|_| broken("its tiles are larger than it can fill"))?;
    // Of what is said to be large, there has to be some. Nothing gets smaller
    // than this with these, and only a blank page as a fax. A map can have a
    // great many tiles that were never written, which take no bytes.
    let size_unpacked = frame.written() * frame.row() * frame.chunk[1];
    let packs = matches!(frame.compression, 2..=5 | 8 | 32773 | 32946);
    if packs && size_unpacked > 256 << 20 && size_unpacked / 1400 > bytes.len() {
        return Err(broken("most of it is missing"));
    }
    let ask = &ask.told(Some(&bytes));
    let (facts, _) = exif::read(&bytes);
    let inks = match frame.photometric {
        CMYK => 4,
        RGB | PALETTE | YCBCR | CIE_LAB | ICC_LAB | ITU_LAB => 3,
        _ => 1,
    };
    let source = page.raw(34675);
    let source = source.and_then(|icc| convert::profile(icc, inks));
    let mut about = About {
        format: "TIFF",
        bits: frame.bits,
        float: frame.format == FLOAT,
        turn: Turn::from_exif(page.whole_or(274, 1) as u32),
        facts,
        exif: exif::out_of_tiff(&all[0]),
        xmp: page.raw(700).map(<[u8]>::to_vec),
        pages: pages.len(),
        short: page.cut || !(0..frame.offsets.len()).all(|i| frame.whole(i)),
        ..Default::default()
    };
    let samples = frame.samples(&bytes, ask)?;
    about.short |= frame.lost().some;
    if frame.photometric == PALETTE {
        return palette(page, &frame, &samples, source, about, ask);
    }
    if frame.channels < inks {
        return Err(broken("it has too few channels for its colours"));
    }
    let alpha = match page.whole(338) {
        Some(1) if frame.channels > inks => Alpha::Multiplied,
        Some(2) if frame.channels > inks => Alpha::Straight,
        _ => Alpha::None,
    };
    let lab = matches!(frame.photometric, CIE_LAB | ICC_LAB | ITU_LAB);
    // Floating point is light, unless a profile says otherwise.
    let light = || Source::assumed_light(ask.untagged);
    let source = source.or_else(|| (frame.format == FLOAT && inks < 4).then(light));
    let curves = source
        .as_ref()
        .is_none_or(|s| matches!(s.kind, Kind::Curves(_)));
    if frame.format == WHOLE && frame.bits <= 16 && inks != 4 && !lab && curves {
        let source = source.unwrap_or_else(|| Source::assumed(ask.untagged));
        let table = Table::of_bits(&source, frame.bits);
        let mut coded = Coded {
            colors: inks,
            channels: frame.channels,
            alpha,
            ..samples
        };
        if !coded.holds(size) {
            return Err(broken("it ends early"));
        }
        if frame.photometric == WHITE_IS_ZERO {
            coded = black_is_zero(&coded, size, frame.bits)?;
        }
        return Ok(Picture::new(size, source, Full::Coded(coded, table), about));
    }

    // A table takes greys as RGB.
    let colors = if curves { inks } else { inks.max(3) };
    let (way, source) = if lab {
        (Way::Lab, Source::linear(crate::color::Named::ProPhoto))
    } else {
        Way::new(source, colors, ask.untagged)?
    };
    let numbers = frame.numbers(&samples);
    let full = convert::rows(size, ask, |y, out| {
        let raw = samples.raw(0, y, size[0]);
        let mut from = Vec::with_capacity(size[0] * colors);
        for (out, pixel) in out
            .iter_mut()
            .zip(raw.chunks_exact(frame.channels * frame.bytes))
        {
            let value = |c: usize| numbers(&pixel[c * frame.bytes..][..frame.bytes]);
            let a = if alpha == Alpha::None {
                1.0
            } else {
                value(inks).clamp(0.0, 1.0)
            };
            out[3] = a;
            let by = if alpha == Alpha::Multiplied && a > 0.0 {
                1.0 / a
            } else {
                1.0
            };
            if lab {
                from.extend(frame.lab([value(0), value(1), value(2)]));
            } else {
                from.extend((0..colors).map(|c| value(c.min(inks - 1)) * by));
            }
        }
        if frame.photometric == WHITE_IS_ZERO {
            from.iter_mut().for_each(|v| *v = 1.0 - *v);
        }
        way.run(colors, &from, out)?;
        for p in out.iter_mut().filter(|p| p[3] < 1.0) {
            for c in 0..3 {
                p[c] *= p[3];
            }
        }
        Ok(())
    })?;
    Ok(Picture::new(size, source, full, about))
}

/// Greys counted from white, counted from black instead.
fn black_is_zero(coded: &Coded, [w, h]: [usize; 2], bits: u32) -> Result<Coded, Error> {
    let pixel = coded.channels * coded.sample.bytes();
    let top = ((1u32 << bits) - 1) as u16;
    let mut out = room(w, h, pixel)?;
    out.par_chunks_exact_mut(w * pixel)
        .enumerate()
        .for_each(|(y, out)| {
            out.copy_from_slice(coded.raw(0, y, w));
            for p in out.chunks_exact_mut(pixel) {
                let around = |v: u16| top - v.min(top);
                match coded.sample {
                    Sample::U8 => p[0] = around(p[0].into()) as u8,
                    Sample::U16 => {
                        [p[0], p[1]] = around(u16::from_le_bytes([p[0], p[1]])).to_le_bytes()
                    }
                    Sample::U16Swapped => {
                        [p[0], p[1]] = around(u16::from_be_bytes([p[0], p[1]])).to_be_bytes()
                    }
                }
            }
        });
    Ok(Coded {
        bytes: Arc::new(out),
        start: 0,
        stride: w * pixel,
        ..*coded
    })
}

const WHITE_IS_ZERO: u64 = 0;
const RGB: u64 = 2;
const PALETTE: u64 = 3;
const CMYK: u64 = 5;
const YCBCR: u64 = 6;
const CIE_LAB: u64 = 8;
const ICC_LAB: u64 = 9;
const ITU_LAB: u64 = 10;

const WHOLE: u64 = 1;
const SIGNED: u64 = 2;
const FLOAT: u64 = 3;

/// How a TIFF's picture is laid out.
struct Frame<'a> {
    tags: Tags<'a>,
    width: usize,
    height: usize,
    channels: usize,
    bits: u32,
    /// Per sample once decoded.
    bytes: usize,
    format: u64,
    photometric: u64,
    compression: u64,
    predictor: u64,
    /// Each channel on its own instead of pixel by pixel.
    planes: bool,
    /// Bits of a byte come lowest first.
    reversed: bool,
    /// Rows of a fax may be said by how they differ from the one above.
    beside: bool,
    tiled: bool,
    chunk: [usize; 2],
    offsets: Arc<[u64]>,
    counts: Arc<[u64]>,
    tables: Option<&'a [u8]>,
    subsampling: [usize; 2],
    lost: Arc<Mutex<Lost>>,
}

/// What can't be made out of a picture that is damaged.
#[derive(Default)]
struct Lost {
    some: bool,
    /// How many strips and tiles there is nothing of, and why of the first.
    wholly: usize,
    why: Option<Error>,
}

impl<'a> Frame<'a> {
    fn new(page: &Directory<'a>) -> Result<Frame<'a>, Error> {
        let size = |tag| page.whole(tag).map(|v| v as usize).filter(|&v| v > 0);
        let (Some(width), Some(height)) = (size(256), size(257)) else {
            return Err(broken("it doesn't say how large it is"));
        };
        let bits = page.wholes(258);
        let depth = bits.first().copied().unwrap_or(1);
        if bits.iter().any(|&b| b != depth) || !(1..=64).contains(&depth) {
            return Err(Error::Unknown);
        }
        let depth = depth as u32;
        let channels = page.whole_or(277, 1) as usize;
        let tiled = page.find(322).is_some();
        let chunk = if tiled {
            [size(322).unwrap_or(0), size(323).unwrap_or(0)]
        } else {
            [
                width,
                (page.whole_or(278, u64::MAX) as usize).clamp(1, height),
            ]
        };
        let (offsets, counts) = if tiled { (324, 325) } else { (273, 279) };
        let photometric = page.whole_or(262, if channels >= 3 { RGB } else { 1 });
        if !(1..=64).contains(&channels) || photometric > ITU_LAB || width.max(height) > 1 << 24 {
            return Err(Error::Unknown);
        }
        if chunk[0] == 0 || chunk[1] == 0 || chunk[0].saturating_mul(chunk[1]) > 1 << 32 {
            return Err(broken("its tiles have no size"));
        }
        let subsampling = page.wholes(530);
        let offsets = page.wholes(offsets);
        let mut counts = page.wholes(counts);
        // A writer that says 0 of all of them has left it open.
        if counts.iter().all(|&count| count == 0) && offsets.iter().any(|&at| at > 0) {
            counts.clear();
        }
        let frame = Frame {
            tags: page.tags,
            width,
            height,
            channels,
            bits: depth,
            bytes: (depth as usize).div_ceil(8).next_power_of_two(),
            format: page.whole_or(339, WHOLE),
            photometric,
            compression: page.whole_or(259, 1),
            predictor: page.whole_or(317, 1),
            planes: page.whole_or(284, 1) == 2 && channels > 1,
            reversed: page.whole_or(266, 1) == 2,
            beside: page.whole_or(292, 0) & 1 == 1,
            tiled,
            chunk,
            offsets: offsets.into(),
            counts: counts.into(),
            tables: page.raw(347),
            subsampling: match subsampling[..] {
                [x, y] => [x as usize, y as usize],
                _ => [2, 2],
            },
            lost: Arc::default(),
        };
        if frame.offsets.len() < frame.across() * frame.down() * frame.plane_count() {
            return Err(broken("part of it is missing"));
        }
        if frame.format == FLOAT && !matches!(depth, 16 | 24 | 32 | 64) {
            return Err(Error::Unknown);
        }
        Ok(frame)
    }

    fn lost(&self) -> std::sync::MutexGuard<'_, Lost> {
        self.lost.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn across(&self) -> usize {
        self.width.div_ceil(self.chunk[0])
    }

    fn down(&self) -> usize {
        self.height.div_ceil(self.chunk[1])
    }

    fn plane_count(&self) -> usize {
        if self.planes { self.channels } else { 1 }
    }

    /// Samples that sit next to each other in a chunk's row.
    fn together(&self) -> usize {
        if self.planes { 1 } else { self.channels }
    }

    /// A YCbCr picture outside a JPEG, whose colours are stored for groups
    /// of pixels.
    fn grouped(&self) -> bool {
        self.photometric == YCBCR && self.compression != 7
    }

    /// Bytes in one row of a chunk, as compressed.
    fn row(&self) -> usize {
        (self.chunk[0] * self.together() * self.bits as usize).div_ceil(8)
    }

    /// How many strips and tiles there are, without those that were left out.
    fn written(&self) -> usize {
        let all = self.across() * self.down() * self.plane_count();
        let left_out = self.counts.iter().take(all).filter(|&&count| count == 0);
        all - left_out.count()
    }

    /// Whether a strip or tile is all there, and the file not over before.
    fn whole(&self, i: usize) -> bool {
        let all = if self.compression == 1 {
            // By its pixels, as what the file says of it is often wrong.
            let top = i / self.across() % self.down() * self.chunk[1];
            let rows = self.chunk[1].min(self.height.saturating_sub(top));
            if self.grouped() {
                let [x, y] = self.subsampling.map(|side| side.max(1));
                self.chunk[0].div_ceil(x) * rows.div_ceil(y) * (x * y + 2)
            } else {
                rows * self.row()
            }
        } else {
            self.counts.get(i).map_or(1, |&count| count as usize)
        };
        self.tags
            .bytes
            .len()
            .saturating_sub(self.offsets[i] as usize)
            >= all
    }

    fn chunk_bytes(&self, i: usize) -> Result<&'a [u8], Error> {
        let start = self.offsets[i] as usize;
        let file = self.tags.bytes;
        let rest = file.get(start..).filter(|rest| !rest.is_empty());
        let rest = rest.ok_or_else(|| broken("it ends early"))?;
        // Some writers leave the counts out of an uncompressed file.
        let count = self.counts.get(i).map_or(rest.len(), |&c| c as usize);
        Ok(&rest[..count.min(rest.len())])
    }

    /// Every sample of the picture in one block, its channels together.
    fn samples(&self, file: &Arc<Vec<u8>>, ask: &Ask) -> Result<Coded, Error> {
        let sample = if self.bytes == 2 {
            Sample::u16(self.tags.big_endian)
        } else {
            Sample::U8
        };
        let coded = |bytes, start, sample| Coded {
            bytes,
            start,
            stride: self.width * self.channels * self.bytes,
            sample,
            colors: 1,
            channels: self.channels * self.bytes / if self.bytes == 2 { 2 } else { 1 },
            alpha: Alpha::None,
        };
        let whole = matches!(self.bits, 8 | 16 | 32 | 64);
        if self.compression == 1
            && whole
            && !self.grouped()
            && !self.tiled
            && !self.planes
            && self.predictor == 1
            && self.runs_on()
        {
            return Ok(coded(Arc::clone(file), self.offsets[0] as usize, sample));
        }
        let pixel = self.channels * self.bytes;
        let mut out = room(self.width, self.height, pixel)?;
        let stride = self.width * pixel;
        let band = stride * self.chunk[1];
        let across = self.across();
        out.par_chunks_mut(band)
            .enumerate()
            .try_for_each(|(down, band)| {
                let rows = band.len() / stride;
                if !self.tiled && !self.planes && whole && !self.grouped() {
                    ask.go_on()?;
                    return self.decode(down, rows, band, ask);
                }
                let chunks: Vec<(usize, usize)> = (0..self.plane_count())
                    .flat_map(|p| (0..across).map(move |x| (p, x)))
                    .collect();
                // Tiles next to each other share the picture's rows, so each
                // decodes on its own first.
                let place = |band: &mut [u8], (plane, x): (usize, usize), from: &[u8]| {
                    self.place(from, band, stride, plane, x * self.chunk[0]);
                };
                let one = |(plane, x): (usize, usize)| -> Result<Vec<u8>, Error> {
                    ask.go_on()?;
                    let i = (plane * self.down() + down) * across + x;
                    let rows = if self.tiled { self.chunk[1] } else { rows };
                    if self.grouped() {
                        return self.ycbcr(i, rows, ask);
                    }
                    let mut tile = vec![0; self.row() * rows];
                    self.decode(i, rows, &mut tile, ask)?;
                    Ok(tile)
                };
                if chunks.len() == 1 {
                    place(band, chunks[0], &one(chunks[0])?);
                    return Ok(());
                }
                for some in chunks.chunks(64) {
                    let tiles: Vec<Result<Vec<u8>, Error>> =
                        some.par_iter().map(|&c| one(c)).collect();
                    for (&chunk, tile) in some.iter().zip(tiles) {
                        place(band, chunk, &tile?);
                    }
                }
                Ok(())
            })?;
        let mut lost = self.lost();
        if lost.wholly == across * self.down() * self.plane_count()
            && let Some(why) = lost.why.take()
        {
            return Err(why);
        }
        drop(lost);
        Ok(coded(
            Arc::new(out),
            0,
            if self.bytes == 2 { Sample::U16 } else { sample },
        ))
    }

    /// Whether the strips follow each other, so that the file holds the
    /// picture in one piece.
    fn runs_on(&self) -> bool {
        let strip = (self.row() * self.chunk[1]) as u64;
        let follows = self
            .offsets
            .windows(2)
            .all(|w| w[0].checked_add(strip) == Some(w[1]));
        let size = (self.row() * self.height) as u64;
        follows
            && self.offsets[0]
                .checked_add(size)
                .is_some_and(|end| end <= self.tags.bytes.len() as u64)
    }

    /// One strip or tile, its samples lowest byte first. Of a damaged one, or
    /// one the file ends in or before, there is as much as can be made out.
    fn decode(&self, i: usize, rows: usize, out: &mut [u8], ask: &Ask) -> Result<(), Error> {
        // Of these, what has no colour is in the middle and not at 0.
        let middle = matches!(self.photometric, YCBCR | ICC_LAB | ITU_LAB);
        let nothing = if middle { 0x80 } else { 0 };
        if middle && !self.whole(i) {
            out.fill(nothing);
        }
        match self.unpack(i, rows, out, nothing, ask) {
            // The others are worth seeing, unless it is all of them.
            Err(why @ Error::Broken(_)) => {
                out.fill(nothing);
                let mut lost = self.lost();
                lost.some = true;
                lost.wholly += 1;
                lost.why.get_or_insert(why);
                Ok(())
            }
            done => done,
        }
    }

    fn unpack(
        &self,
        i: usize,
        rows: usize,
        out: &mut [u8],
        nothing: u8,
        ask: &Ask,
    ) -> Result<(), Error> {
        let from = self.chunk_bytes(i)?;
        // One that was never written. The rest is 0 already, and memory that
        // nobody writes to costs nothing.
        if from.is_empty() {
            if nothing > 0 {
                out.fill(nothing);
            }
            return Ok(());
        }
        let flipped: Vec<u8>;
        let from = if self.reversed && self.compression != 7 {
            flipped = from.iter().map(|b| b.reverse_bits()).collect();
            &flipped
        } else {
            from
        };
        let mut there = out.len();
        match self.compression {
            1 => {
                let n = from.len().min(out.len());
                out[..n].copy_from_slice(&from[..n]);
            }
            // The old order, bits lowest first, that files from before 1993
            // have. Each of theirs begins with 256 in 9 bits, and in the new
            // order nothing begins with a zero.
            5 if matches!(from, [0, b, ..] if b & 1 == 1) => there = old_lzw(from, out)?,
            5 => {
                there = lzw::decode(from, out).ok_or_else(|| broken("its LZW data is wrong"))?;
            }
            8 | 32946 => there = inflate::zlib(from, out, ask)?,
            32773 => {
                if !unpack_bits(from, out) {
                    self.lost().some = true;
                }
            }
            50000 | 34926 => {
                let mut decoder = ruzstd::decoding::StreamingDecoder::new(from).map_err(broken)?;
                fill(&mut decoder, out)?;
            }
            2..=4 => self.fax(from, rows, out)?,
            7 => return self.jpeg(from, rows, out),
            50001 => return self.webp(from, rows, out),
            _ => return Err(Error::Unknown),
        }
        if there < out.len() {
            out[there..].fill(nothing);
            self.lost().some = true;
        }
        self.unpredict(rows, out);
        Ok(())
    }

    /// Undoes the predictor, which stores each sample as the step from the
    /// one before, and puts samples lowest byte first.
    fn unpredict(&self, rows: usize, out: &mut [u8]) {
        let (swap, step) = (self.tags.big_endian, self.together());
        // A small strip isn't worth sharing out.
        let least = (1 << 20) / self.row() + 1;
        let rows = out.par_chunks_exact_mut(self.row()).take(rows);
        rows.with_min_len(least).for_each(|row| {
            match (self.predictor, self.bits) {
                (2, 8) => add::<1>(row, step, false, |[a], [b]| [a.wrapping_add(b)]),
                (2, 16) => add::<2>(row, step, swap, |a, b| {
                    u16::from_le_bytes(a)
                        .wrapping_add(u16::from_le_bytes(b))
                        .to_le_bytes()
                }),
                (2, 32) => add::<4>(row, step, swap, |a, b| {
                    u32::from_le_bytes(a)
                        .wrapping_add(u32::from_le_bytes(b))
                        .to_le_bytes()
                }),
                (2, 64) => add::<8>(row, step, swap, |a, b| {
                    u64::from_le_bytes(a)
                        .wrapping_add(u64::from_le_bytes(b))
                        .to_le_bytes()
                }),
                (3, 16 | 24 | 32 | 64) => {
                    // Floats go byte by byte: all the highest first, each the
                    // step from the byte before.
                    add::<1>(row, step, false, |[a], [b]| [a.wrapping_add(b)]);
                    let each = self.bits as usize / 8;
                    let count = row.len() / each;
                    let from = row.to_vec();
                    for (i, sample) in row.chunks_exact_mut(each).enumerate() {
                        for (b, to) in sample.iter_mut().rev().enumerate() {
                            *to = from[b * count + i];
                        }
                    }
                }
                (_, 16) if swap => row
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .for_each(|v| v.reverse()),
                (_, 32) if swap => row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .for_each(|v| v.reverse()),
                (_, 64) if swap => row
                    .as_chunks_mut::<8>()
                    .0
                    .iter_mut()
                    .for_each(|v| v.reverse()),
                _ => {}
            }
        });
    }

    /// Copies a decoded chunk to its place among the picture's rows,
    /// spreading out samples that aren't whole bytes.
    fn place(&self, from: &[u8], band: &mut [u8], stride: usize, plane: usize, x: usize) {
        let pixel = self.channels * self.bytes;
        let width = self.chunk[0].min(self.width - x);
        let (together, bits) = (self.together(), self.bits as usize);
        let whole = matches!(self.bits, 8 | 16 | 32 | 64);
        let row = if self.grouped() {
            self.chunk[0] * 3
        } else {
            self.row()
        };
        for (from, to) in from.chunks_exact(row).zip(band.chunks_exact_mut(stride)) {
            let to = &mut to[x * pixel..][..width * pixel];
            if whole && !self.planes {
                to.copy_from_slice(&from[..width * pixel]);
                continue;
            }
            for i in 0..width * together {
                let at = if self.planes {
                    i * pixel + plane * self.bytes
                } else {
                    i * self.bytes
                };
                let to = &mut to[at..at + self.bytes];
                if whole {
                    to.copy_from_slice(&from[i * self.bytes..][..self.bytes]);
                    continue;
                }
                // Up to 64 bits from anywhere, highest first.
                let (first, last) = (i * bits, (i + 1) * bits);
                let mut value = 0u128;
                for b in &from[first / 8..last.div_ceil(8)] {
                    value = value << 8 | u128::from(*b);
                }
                value >>= last.div_ceil(8) * 8 - last;
                let value = (value & ((1 << bits) - 1)) as u64;
                let mut value = value.to_le_bytes();
                // Three bytes come in the file's order, or lowest first out of
                // the predictor.
                if bits == 24 && (self.predictor == 3 || !self.tags.big_endian) {
                    value[..3].reverse();
                }
                to.copy_from_slice(&value[..self.bytes]);
            }
        }
    }

    /// Reads one sample as a number, whole ones as a part of full.
    fn numbers(&self, samples: &Coded) -> impl Fn(&[u8]) -> f32 + Sync {
        let swap = match self.bytes {
            2 => samples.sample == Sample::U16Swapped,
            // Wider samples are only out of order when drawn from the file.
            _ => samples.start > 0 && self.tags.big_endian,
        };
        let (format, bits) = (self.format, self.bits);
        let top = if bits == 64 {
            u64::MAX as f64
        } else {
            ((1u64 << bits) - 1) as f64
        };
        let middle = (1u64 << (bits - 1)) as f64;
        move |b: &[u8]| {
            let mut eight = [0u8; 8];
            eight[..b.len()].copy_from_slice(b);
            if swap {
                eight[..b.len()].reverse();
            }
            let value = u64::from_le_bytes(eight);
            match (format, bits) {
                (FLOAT, 16) => half::f16::from_bits(value as u16).to_f32(),
                (FLOAT, 24) => float24(value as u32),
                (FLOAT, 32) => f32::from_bits(value as u32),
                (FLOAT, _) => f64::from_bits(value) as f32,
                (SIGNED, _) => {
                    let signed = ((value << (64 - bits)) as i64 >> (64 - bits)) as f64;
                    ((signed + middle) / top) as f32
                }
                _ => (value as f64 / top) as f32,
            }
        }
    }

    /// Lab's three samples, parts of full, as Lab.
    fn lab(&self, [l, a, b]: [f32; 3]) -> [f32; 3] {
        if self.format == FLOAT {
            return [l, a, b];
        }
        let full = ((1u64 << self.bits) - 1) as f32;
        // 16 bits count in steps of 1/256 of what 8 bits do.
        let unit = if self.bits > 8 {
            (1u64 << (self.bits - 8)) as f32
        } else {
            1.0
        };
        let axis = |v: f32| {
            let v = v * full;
            if self.photometric == CIE_LAB {
                let signed = if v >= (full + 1.0) / 2.0 {
                    v - full - 1.0
                } else {
                    v
                };
                signed / unit
            } else {
                v / unit - 128.0
            }
        };
        [l * 100.0, axis(a), axis(b)]
    }

    fn fax(&self, from: &[u8], rows: usize, out: &mut [u8]) -> Result<(), Error> {
        if self.bits != 1 || self.channels != 1 {
            return Err(Error::Unknown);
        }
        let width = u16::try_from(self.chunk[0]).map_err(broken)?;
        let row = self.row();
        let mut y = 0;
        let mut put = |line: &[u16]| {
            if y >= rows {
                return;
            }
            let to = &mut out[y * row..][..row];
            // What the codes call black is a 1, whatever that stands for here.
            for (x, color) in fax::decoder::pels(line, width).enumerate() {
                if color == fax::Color::Black {
                    to[x / 8] |= 0x80 >> (x % 8);
                }
            }
            y += 1;
        };
        match self.compression {
            4 => {
                fax::decoder::decode_g4(from.iter().copied(), width, Some(rows as u16), &mut put);
            }
            how => {
                let how = match how {
                    2 => Rows::Bare,
                    _ if self.beside => Rows::Either,
                    _ => Rows::Marked,
                };
                if unpack(from, width, how, rows, &mut put) == 0 {
                    return Err(broken("its fax data is wrong"));
                }
            }
        }
        Ok(())
    }

    fn jpeg(&self, from: &[u8], rows: usize, out: &mut [u8]) -> Result<(), Error> {
        // The tables that all the chunks share come as a JPEG without a
        // picture, and go in front of each.
        let joined: Vec<u8>;
        let from = match self.tables {
            Some(tables) if tables.len() > 4 && from.len() > 2 => {
                let tables = tables.strip_suffix(&[0xff, 0xd9]).unwrap_or(tables);
                joined = [tables, &from[2..]].concat();
                &joined
            }
            _ => from,
        };
        let together = self.together();
        let (size, pixels) = super::jpeg::samples(from, together, self.photometric == YCBCR)?;
        if self.bits != 8 {
            return Err(Error::Unknown);
        }
        let row = self.row();
        for (from, to) in pixels
            .chunks_exact(size[0] * together)
            .zip(out.chunks_exact_mut(row))
            .take(rows)
        {
            let n = from.len().min(row);
            to[..n].copy_from_slice(&from[..n]);
        }
        Ok(())
    }

    fn webp(&self, from: &[u8], rows: usize, out: &mut [u8]) -> Result<(), Error> {
        let channels = self.together();
        if !(3..=4).contains(&channels) || self.bits != 8 {
            return Err(Error::Unknown);
        }
        let (width, pixels) = super::webp::samples(from, channels)?;
        let row = self.row();
        for (from, to) in pixels
            .chunks_exact(width * channels)
            .zip(out.chunks_exact_mut(row))
            .take(rows)
        {
            let n = from.len().min(row);
            to[..n].copy_from_slice(&from[..n]);
        }
        Ok(())
    }

    /// Brightness for each pixel and colour for each group, as RGB.
    fn ycbcr(&self, i: usize, rows: usize, ask: &Ask) -> Result<Vec<u8>, Error> {
        let [sx, sy] = self.subsampling;
        if self.bits != 8
            || self.planes
            || self.channels != 3
            || !matches!((sx, sy), (1 | 2 | 4, 1 | 2 | 4))
        {
            return Err(Error::Unknown);
        }
        let groups = [self.chunk[0].div_ceil(sx), rows.div_ceil(sy)];
        let unit = sx * sy + 2;
        let mut packed = vec![0; groups[0] * groups[1] * unit];
        let plain = Frame {
            chunk: [groups[0] * unit, groups[1]],
            channels: 1,
            predictor: 1,
            offsets: Arc::clone(&self.offsets),
            counts: Arc::clone(&self.counts),
            lost: Arc::clone(&self.lost),
            ..*self
        };
        plain.decode(i, groups[1], &mut packed, ask)?;
        let mut out = vec![0; self.chunk[0] * rows * 3];
        for y in 0..rows {
            for x in 0..self.chunk[0] {
                let group = &packed[(y / sy * groups[0] + x / sx) * unit..][..unit];
                let light = f32::from(group[y % sy * sx + x % sx]);
                let (cb, cr) = (
                    f32::from(group[unit - 2]) - 128.0,
                    f32::from(group[unit - 1]) - 128.0,
                );
                let rgb = [
                    light + 1.402 * cr,
                    light - 0.344_136 * cb - 0.714_136 * cr,
                    light + 1.772 * cb,
                ];
                let to = &mut out[(y * self.chunk[0] + x) * 3..][..3];
                for (to, v) in to.iter_mut().zip(rgb) {
                    *to = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        Ok(out)
    }
}

fn add<const B: usize>(
    row: &mut [u8],
    step: usize,
    swap: bool,
    sum: impl Fn([u8; B], [u8; B]) -> [u8; B],
) {
    // The last ones at hand: from memory, each would have to wait for the one
    // before to get there.
    fn by<const B: usize, const N: usize>(
        row: &mut [[u8; B]],
        sum: impl Fn([u8; B], [u8; B]) -> [u8; B],
    ) {
        let mut last = [[0; B]; N];
        for pixel in row.as_chunks_mut::<N>().0 {
            for (last, v) in last.iter_mut().zip(pixel) {
                *last = sum(*last, *v);
                *v = *last;
            }
        }
    }
    let (row, _) = row.as_chunks_mut::<B>();
    if swap {
        row.iter_mut().for_each(|v| v.reverse());
    }
    match step {
        1 => by::<B, 1>(row, sum),
        2 => by::<B, 2>(row, sum),
        3 => by::<B, 3>(row, sum),
        4 => by::<B, 4>(row, sum),
        _ => {
            for i in step..row.len() {
                row[i] = sum(row[i], row[i - step]);
            }
        }
    }
}

/// Says how much there is, as `lzw::decode` does.
fn old_lzw(mut from: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    let mut decoder = weezl::decode::Decoder::new(weezl::BitOrder::Lsb, 8);
    let mut there = 0;
    // It pauses at will, as after a code that starts the table anew.
    while there < out.len() {
        let done = decoder.decode_bytes(from, &mut out[there..]);
        from = &from[done.consumed_in..];
        there += done.consumed_out;
        match done.status {
            Ok(weezl::LzwStatus::Ok) => {}
            Err(why) if there == 0 => return Err(broken(why)),
            _ => break,
        }
    }
    Ok(there)
}

fn fill(from: &mut impl std::io::Read, mut out: &mut [u8]) -> Result<(), Error> {
    while !out.is_empty() {
        match from.read(out).map_err(broken)? {
            0 => break,
            n => out = &mut out[n..],
        }
    }
    Ok(())
}

/// Says whether there were enough for all of `out`. What comes after that is
/// not looked at: with no length said of a strip, it is the rest of the file.
pub fn unpack_bits(mut from: &[u8], mut out: &mut [u8]) -> bool {
    while !out.is_empty()
        && let [n, rest @ ..] = from
    {
        from = rest;
        let n = *n as i8;
        if n >= 0 {
            let count = (n as usize + 1).min(from.len()).min(out.len());
            out[..count].copy_from_slice(&from[..count]);
            (from, out) = (&from[count..], &mut out[count..]);
        } else if n != -128
            && let [value, rest @ ..] = from
        {
            let count = (1 - isize::from(n)) as usize;
            let count = count.min(out.len());
            out[..count].fill(*value);
            (from, out) = (rest, &mut out[count..]);
        }
    }
    out.is_empty()
}

fn float24(v: u32) -> f32 {
    let (sign, exponent, rest) = (v >> 23 & 1, v >> 16 & 0x7f, v & 0xffff);
    let sign = if sign == 1 { -1.0 } else { 1.0 };
    match exponent {
        0 => sign * rest as f32 * (-78f32).exp2(),
        0x7f => f32::NAN,
        _ => sign * (1.0 + rest as f32 / 65536.0) * (exponent as f32 - 63.0).exp2(),
    }
}

/// Colours by number, looked up in the file's list of them.
fn palette(
    page: &Directory,
    frame: &Frame,
    samples: &Coded,
    source: Option<Source>,
    mut about: About,
    ask: &Ask,
) -> Result<Picture, Error> {
    let map = page.wholes(320);
    let count = 1usize << frame.bits.min(16);
    if map.len() < count * 3 || frame.channels != 1 || frame.bits > 16 {
        return Err(broken("its list of colours is missing"));
    }
    // The list has 16 bits a colour. Mostly they are 8 said twice, and old
    // writers left the upper half out.
    let small = map.iter().all(|&v| v < 256);
    let twice = map.iter().all(|&v| v % 257 == 0);
    let (sample, part) = match (small, twice) {
        (true, _) => (Sample::U8, 1),
        (_, true) => (Sample::U8, 257),
        _ => (Sample::U16, 1),
    };
    let bytes = sample.bytes();
    let list: Vec<u8> = (0..count)
        .flat_map(|i| [0, 1, 2].map(|c| (map[c * count + i] / part) as u16))
        .flat_map(|v| v.to_le_bytes().into_iter().take(bytes))
        .collect();
    let size = [frame.width, frame.height];
    let mut out = room(size[0], size[1], 3 * bytes)?;
    out.par_chunks_exact_mut(size[0] * 3 * bytes)
        .enumerate()
        .for_each(|(y, out)| {
            let raw = samples.raw(0, y, size[0]);
            for (x, to) in out.chunks_exact_mut(3 * bytes).enumerate() {
                let i: usize = match samples.sample {
                    Sample::U8 => raw[x].into(),
                    Sample::U16 => u16::from_le_bytes([raw[x * 2], raw[x * 2 + 1]]).into(),
                    Sample::U16Swapped => u16::from_be_bytes([raw[x * 2], raw[x * 2 + 1]]).into(),
                };
                if let Some(color) = list.get(i * 3 * bytes..(i + 1) * 3 * bytes) {
                    to.copy_from_slice(color);
                }
            }
        });
    about.bits = bytes as u32 * 8;
    let source = source
        .filter(|s| matches!(s.kind, Kind::Curves(_)))
        .unwrap_or_else(|| Source::assumed(ask.untagged));
    let table = Table::of_bits(&source, about.bits);
    let coded = Coded::packed(out, size[0], sample, 3, Alpha::None);
    Ok(Picture::new(size, source, Full::Coded(coded, table), about))
}

#[cfg(test)]
mod tests {
    use super::super::{fax::tests as fax, trial};
    use super::*;
    use crate::exif::{Block, Value};

    fn long(value: u32) -> Value {
        Value::Plain {
            kind: 4,
            count: 1,
            bytes: value.to_le_bytes().into(),
        }
    }

    /// A file of greys in one strip, with `more` tags, or in place of those it
    /// would have.
    fn one(size: [u32; 2], strip: &[u8], more: Vec<(u16, Value)>) -> Vec<u8> {
        let [width, height] = size.map(long);
        let mut tags = vec![
            (256, width),
            (257, height),
            (258, long(8)),
            (259, long(1)),
            (262, long(1)),
            (273, long(8)),
            (279, long(strip.len() as u32)),
        ];
        tags.retain(|(tag, _)| more.iter().all(|(other, _)| tag != other));
        tags.extend(more);
        let mut out = [b"II\x2a\0\0\0\0\0", strip].concat();
        out.resize(out.len().next_multiple_of(2), 0);
        let at = (out.len() as u32).to_le_bytes();
        out[4..8].copy_from_slice(&at);
        Block(tags).write(&mut out);
        out
    }

    #[test]
    fn a_fax_is_black_on_white_or_the_other_way_round_as_it_says() {
        let rows = fax::page(203, 40);
        let marked = fax::packed(&rows, Rows::Marked);
        let all = [
            (2, 0, fax::packed(&rows, Rows::Bare)),
            (3, 0, marked),
            (3, 1, fax::packed(&rows, Rows::Either)),
            (4, 0, {
                let mut to = ::fax::encoder::Encoder::new(::fax::VecWriter::new());
                for row in &rows {
                    let colors = row.iter().map(|&black| match black {
                        true => ::fax::Color::Black,
                        false => ::fax::Color::White,
                    });
                    to.encode_line(colors, 203).unwrap();
                }
                to.finish().unwrap().finish()
            }),
        ];
        for (packing, options, strip) in all {
            for white in [0, 1] {
                let tags = [(258, 1), (259, packing), (262, white), (292, options)];
                let tags = tags.map(|(tag, value)| (tag, long(value)));
                let picture = trial::picture(one([203, 40], &strip, tags.into()), "tif", 0);
                let black = u16::from(white == 1);
                let want = rows.concat().into_iter();
                let want: Vec<u16> = want
                    .map(|dark| if dark { black } else { 1 - black })
                    .collect();
                assert!(
                    trial::numbers(&picture) == want,
                    "{packing} {options} {white}"
                );
            }
        }
    }

    #[test]
    fn steps_add_up_to_the_samples_they_were_made_of() {
        for step in 1..=6 {
            for count in [0, 1, step, 5 * step, 700 * step] {
                let samples: Vec<u16> = (0..count).map(|i| (i * 40_503 + i / 3) as u16).collect();
                let steps = |i: usize| match i.checked_sub(step) {
                    Some(before) => samples[i].wrapping_sub(samples[before]),
                    None => samples[i],
                };
                for swap in [false, true] {
                    let bytes = |v: u16| {
                        if swap {
                            v.to_be_bytes()
                        } else {
                            v.to_le_bytes()
                        }
                    };
                    let mut row: Vec<u8> = (0..count).flat_map(|i| bytes(steps(i))).collect();
                    add::<2>(&mut row, step, swap, |a, b| {
                        u16::from_le_bytes(a)
                            .wrapping_add(u16::from_le_bytes(b))
                            .to_le_bytes()
                    });
                    let want: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
                    assert!(row == want, "{step} {count} {swap}");
                }
            }
        }
    }

    /// A file of 8 bit samples, three a pixel, with its strips one after the
    /// other at its end.
    fn file(size: [u32; 2], rows: u32, photometric: u32, strips: &[Vec<u8>]) -> Vec<u8> {
        let long = |strip: &Vec<u8>| strip.len() as u32;
        let count = strips.len() as u32;
        let lists = 8 + 2 + 10 * 12 + 4 + 6;
        let mut at = lists + count * 8;
        let entries = [
            (256, 4, 1, size[0]),
            (257, 4, 1, size[1]),
            (258, 3, 3, lists - 6),
            (259, 3, 1, 8),
            (262, 3, 1, photometric),
            (273, 4, count, if count == 1 { at } else { lists }),
            (277, 3, 1, 3),
            (278, 4, 1, rows),
            (
                279,
                4,
                count,
                if count == 1 {
                    long(&strips[0])
                } else {
                    lists + count * 4
                },
            ),
            (284, 3, 1, 1),
        ];
        let mut out = b"II\x2a\0\x08\0\0\0\x0a\0".to_vec();
        for (tag, kind, count, value) in entries {
            out.extend(u16::to_le_bytes(tag));
            out.extend(u16::to_le_bytes(kind));
            out.extend(u32::to_le_bytes(count));
            out.extend(u32::to_le_bytes(value));
        }
        out.extend([0, 0, 0, 0, 8, 0, 8, 0, 8, 0]);
        for strip in strips {
            // One that was never written is nowhere.
            let place = if strip.is_empty() { 0 } else { at };
            out.extend(place.to_le_bytes());
            at += long(strip);
        }
        out.extend(
            strips
                .iter()
                .flat_map(|strip| (strip.len() as u32).to_le_bytes()),
        );
        out.extend(strips.iter().flatten());
        out
    }

    fn packed(data: &[u8]) -> Vec<u8> {
        zenflate::zlib_compress(data, zenflate::CompressionLevel::balanced()).unwrap()
    }

    /// As those of cameras begin there with a mark of theirs.
    #[test]
    fn a_picture_that_begins_with_a_flat_grey_is_not_taken_for_a_raw_file() {
        for start in [b"IIII", b"MMMM", b"CRCR"] {
            let greys = [&start[..], &[9; 60]].concat();
            let picture = trial::picture(one([8, 8], &greys, Vec::new()), "tif", 0);
            let want: Vec<u16> = greys.iter().map(|&v| v.into()).collect();
            assert_eq!(picture.format, "TIFF");
            assert_eq!(trial::numbers(&picture), want);
        }
    }

    #[test]
    fn a_damaged_strip_costs_no_more_than_itself() {
        let strip = |i: u32| (0..300 * 8 * 3).map(move |n: u32| (n.wrapping_mul(n) >> 9) + i * 40);
        let strips: Vec<Vec<u8>> = (0..4)
            .map(|i| strip(i).map(|v| v as u8).collect())
            .collect();
        let lzw = |data: &Vec<u8>| {
            weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                .encode(data)
                .unwrap()
        };
        let row = 300 * 3;
        let want: Vec<u16> = strips.concat().into_iter().map(u16::from).collect();
        for (damaged, whole) in [
            (None, (0..32).chain(32..32)),
            (Some((0, 0)), (8..32).chain(32..32)),
            (Some((2, 1)), (0..18).chain(24..32)),
        ] {
            let mut kept: Vec<Vec<u8>> = strips.iter().map(lzw).collect();
            if let Some((strip, half)) = damaged {
                // Codes there are no strings for yet.
                let at = kept[strip].len() / 2 * half;
                kept[strip][at..at + 8].fill(0xff);
            }
            let mut all = file([300, 32], 8, 2, &kept);
            let packing = 8 + 2 + 3 * 12 + 8;
            assert_eq!(all[packing], 8);
            all[packing] = 5;
            let picture = trial::picture(all, "tif", 0);
            // Else what is dark could be taken for what was scanned.
            assert_eq!(picture.short, damaged.is_some());
            let numbers = trial::numbers(&picture);
            for y in whole {
                assert!(numbers[y * row..][..row] == want[y * row..][..row], "{y}");
            }
        }
    }

    #[test]
    fn a_jpeg_that_was_never_written_is_grey_and_the_others_show() {
        let name = format!("{}/testdata/jpeg-420.jpg", env!("CARGO_MANIFEST_DIR"));
        let jpeg = std::fs::read(name).unwrap();
        let there = trial::numbers(&trial::sample("jpeg-420.jpg", 0));
        let grey = vec![128; there.len()];
        for (kept, want) in [
            ([jpeg.clone(), Vec::new()], [&there, &grey]),
            ([Vec::new(), jpeg.clone()], [&grey, &there]),
        ] {
            let mut all = file([117, 166], 83, 6, &kept);
            // The packing, which comes fourth.
            all[8 + 2 + 3 * 12 + 8] = 7;
            let picture = trial::picture(all, "tif", 0);
            assert!(trial::numbers(&picture) == want.map(|part| &part[..]).concat());
        }
    }

    #[test]
    fn lzw_in_the_order_of_old_files_is_read() {
        for first in [0, 1, 200] {
            // More than a table holds.
            let greys = (0..200 * 150u32).map(|i| ((i * i) >> 6) as u8 ^ i as u8);
            let greys: Vec<u8> = [first].into_iter().chain(greys.skip(1)).collect();
            let packed = weezl::encode::Encoder::new(weezl::BitOrder::Lsb, 8)
                .encode(&greys)
                .unwrap();
            let file = one([200, 150], &packed, vec![(259, long(5))]);
            let want: Vec<u16> = greys.iter().map(|&v| v.into()).collect();
            assert!(
                trial::numbers(&trial::picture(file, "tif", 0)) == want,
                "{first}"
            );
        }
    }

    #[test]
    fn strips_of_which_no_length_is_said_are_read_as_far_as_they_go() {
        let greys: Vec<u8> = (0..64).map(|i| i * 3).collect();
        let strip = packed(&greys);
        let file = one([8, 8], &strip, vec![(259, long(8)), (279, long(0))]);
        let want: Vec<u16> = greys.iter().map(|&v| v.into()).collect();
        assert_eq!(trial::numbers(&trial::picture(file, "tif", 0)), want);
    }

    #[test]
    fn a_small_packed_file_takes_no_gigabytes() {
        let strip = [packed(&[0; 1000]), vec![0; 10_000]].concat();
        let tags = [(258, 16), (259, 8), (262, 2), (277, 8)];
        let tags = tags.map(|(tag, value)| (tag, long(value)));
        let file = one([9000, 9000], &strip, tags.into());
        let ask = Ask {
            page: 0,
            untagged: crate::color::Named::Srgb,
            stop: &std::sync::atomic::AtomicBool::new(false),
        };
        let said = |file: Vec<u8>| read(Arc::new(file), &ask).err();
        assert_eq!(said(file), Some(broken("most of it is missing")));
        let tags = [(258, 1), (259, 4)].map(|(tag, value)| (tag, long(value)));
        let file = one([60_000, 60_000], &[0x55; 8000], tags.into());
        assert_eq!(said(file), Some(broken("most of it is missing")));
    }

    #[test]
    fn a_map_of_which_most_was_never_written_shows() {
        let (tiles, side) = (33 * 33, 512);
        let tile = packed(&vec![9; side * side]);
        let list = |values: Vec<u32>| Value::Plain {
            kind: 4,
            count: values.len(),
            bytes: values.into_iter().flat_map(u32::to_le_bytes).collect(),
        };
        let only_first = |value: usize| {
            let mut all = vec![0; tiles];
            all[0] = value as u32;
            list(all)
        };
        let tags = vec![
            (259, long(8)),
            (322, long(side as u32)),
            (323, long(side as u32)),
            (324, only_first(8)),
            (325, only_first(tile.len())),
        ];
        // As much of it as a map tells of itself.
        let strip = [tile, vec![0; 30_000]].concat();
        let picture = trial::picture(one([33 * 512, 33 * 512], &strip, tags), "tif", 0);
        let Full::Coded(coded, _) = picture.full() else {
            panic!()
        };
        assert_eq!(coded.raw(0, 0, 1024)[510..514], [9, 9, 0, 0]);
    }

    #[test]
    fn a_profile_for_other_colours_than_it_has_keeps_no_picture_from_showing() {
        let table = include_bytes!("../../testdata/tables/lab-16.icc").as_slice();
        let ink = include_bytes!("../../testdata/tables/ink-16.icc").as_slice();
        let open = |inks: usize, photometric: u64, icc: &[u8]| {
            let plain = |kind: u16, count: usize, bytes: &[u8]| Value::Plain {
                kind,
                count,
                bytes: bytes.to_vec(),
            };
            let long = |value: usize| plain(4, 1, &(value as u32).to_le_bytes());
            let file = |start: usize| {
                let tags = vec![
                    (256, Value::short(2)),
                    (257, Value::short(2)),
                    (258, plain(3, inks, &[8, 0, 8, 0, 8, 0, 8, 0][..inks * 2])),
                    (259, Value::short(1)),
                    (262, Value::short(photometric as u16)),
                    (273, long(start)),
                    (277, Value::short(inks as u16)),
                    (278, Value::short(2)),
                    (279, long(4 * inks)),
                    (34675, plain(7, icc.len(), icc)),
                ];
                Block(tags).file()
            };
            let pixels = vec![100; 4 * inks];
            trial::picture([file(file(0).len()), pixels].concat(), "tif", 0)
        };
        assert_eq!(open(3, RGB, ink).source.name, "sRGB");
        assert_eq!(open(1, 1, ink).source.name, "sRGB");
        assert_eq!(open(4, CMYK, table).source.name, "CMYK without a profile");
        // A scanner's table goes for its greys as well.
        let first = |picture: &Picture| {
            let mut pixel = [[0f32; 4]];
            picture.row(0, 0, &mut pixel);
            pixel
        };
        let (gray, colored) = (open(1, 1, table), open(3, RGB, table));
        assert_eq!(gray.source.name, colored.source.name);
        assert_eq!(first(&gray), first(&colored));
    }

    #[test]
    fn a_strip_is_done_with_once_it_is_full() {
        // Each of them has all the others after it.
        let strips = 6_000;
        let data: Vec<u8> = (0..strips * 800).map(|i| (i % 251) as u8).collect();
        let packed: Vec<u8> = data
            .chunks(100)
            .flat_map(|some| [&[99], some].concat())
            .collect();
        let began = std::time::Instant::now();
        for i in 0..strips {
            let mut out = [0; 800];
            assert!(unpack_bits(&packed[i * 808..], &mut out));
            assert!(out == data[i * 800..][..800]);
        }
        assert!(began.elapsed().as_secs() < 5);
    }

    #[test]
    fn a_strip_that_was_never_written_is_dark_and_the_others_show() {
        let strip = |i: u32| (0..300 * 8 * 3).map(|n| (n / 7 + i * 40) as u8).collect();
        let strips: Vec<Vec<u8>> = (0..4).map(strip).collect();
        for missing in 0..4 {
            let mut kept: Vec<Vec<u8>> = strips.iter().map(|strip| packed(strip)).collect();
            kept[missing] = Vec::new();
            let mut want = strips.clone();
            want[missing].fill(0);
            let picture = trial::picture(file([300, 32], 8, 2, &kept), "tif", 0);
            let want: Vec<u16> = want.concat().into_iter().map(u16::from).collect();
            assert!(trial::numbers(&picture) == want, "{missing}");
        }
    }

    #[test]
    fn wherever_a_file_ends_what_there_is_of_it_shows() {
        let strip = |i: u32| (0..300 * 8 * 3).map(move |n: u32| (n.wrapping_mul(n) >> 7) + i * 40);
        let strips = (0..3).map(|i| packed(&strip(i).map(|v| v as u8).collect::<Vec<_>>()));
        let strips: Vec<Vec<u8>> = strips.collect();
        let all = file([300, 24], 8, 2, &strips);
        let begins = all.len() - strips.iter().map(Vec::len).sum::<usize>();
        for end in (begins + 1..all.len()).step_by(3) {
            let picture = trial::picture(all[..end].to_vec(), "tif", 0);
            assert_eq!(picture.size, [300, 24]);
        }
    }

    /// Both where one core unpacks it and where all do.
    #[test]
    fn what_is_missing_of_one_in_lab_is_gray() {
        for size in [[200, 200], [1600, 1500]] {
            let count = size[0] * size[1] * 3;
            // Bright, and hardly any colour.
            let data = (0..count).map(|i: u32| match i % 3 {
                0 => 200 + (i.wrapping_mul(i) >> 9) as u8 % 32,
                _ => 126 + (i.wrapping_mul(i) >> 7) as u8 % 4,
            });
            let strip = packed(&data.collect::<Vec<_>>());
            let half = strip.len() / 2;
            let mut all = file(size, size[1], 9, &[strip]);
            all.truncate(all.len() - half);
            let picture = trial::picture(all, "tif", 0);
            let mut row = vec![[0.0; 4]; size[0] as usize];
            let mut dark = 0;
            for y in 0..size[1] as usize {
                picture.row(0, y, &mut row);
                dark += row
                    .iter()
                    .filter(|p| p[..3].iter().any(|&v| v < 0.15))
                    .count();
            }
            // What is made of the bits right where it is cut off.
            assert!(dark < 50, "{size:?} {dark}");
            assert!(row.iter().flat_map(|p| &p[..3]).all(|&v| v < 0.25));
        }
    }
}
