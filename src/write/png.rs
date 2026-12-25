//! PNG, still and moving.
//!
//! Rows are cut into bands of about a megabyte. Each is filtered and packed
//! on its own and ends on a whole byte, so one after another they are a
//! single ordinary stream.

use super::Plan;
use super::sheet::Sheet;
use crate::picture::Area;
use crate::read::joined;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use zenflate::png::{StripCompressor, StripKind};
use zenflate::{Adler32Hasher, CompressionLevel, Unstoppable, adler32_combine, crc32};

const BAND: usize = 1 << 20;

pub fn encode(sheet: &Sheet, _: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let sheets: Vec<&Sheet> = sheet.frames().collect();
    let areas: Vec<Area> = (0..sheets.len())
        .into_par_iter()
        .map(|i| match i.checked_sub(1) {
            Some(before) => changed(sheets[before], sheets[i]),
            None => Area {
                x: 0,
                y: 0,
                w: sheet.size[0],
                h: sheet.size[1],
            },
        })
        .collect();
    // A moving picture's chunks are counted, except those with the pixels of
    // the first frame.
    let mut count = 0;
    let mut frames = Vec::new();
    for (i, (&sheet, area)) in sheets.iter().zip(areas).enumerate() {
        let row = area.w * sheet.channels * sheet.bits as usize / 8;
        let frame = Frame {
            sheet,
            area,
            rows: (BAND / row).clamp(1, area.h),
            count,
            first: i == 0,
        };
        count += 1 + if i == 0 { 0 } else { frame.bands() as u32 + 1 };
        frames.push(frame);
    }
    let packed: Vec<Vec<Vec<u8>>> = frames
        .par_iter()
        .map(|frame| frame.pack(stop))
        .collect::<Result<_, String>>()?;
    let mut parts = head(sheet, sheets.len())?;
    for (frame, packed) in frames.iter().zip(packed) {
        if frames.len() > 1 {
            parts.push(frame.control());
        }
        parts.extend(packed);
    }
    parts.push(chunk(b"IEND", &[]));
    Ok(joined(&parts))
}

/// Everything before the pixels.
fn head(sheet: &Sheet, frames: usize) -> Result<Vec<Vec<u8>>, String> {
    let [w, h] = sheet.size.map(|v| u32::try_from(v).unwrap_or(u32::MAX));
    if w.max(h) > i32::MAX as u32 {
        return Err("PNG can't be that large".into());
    }
    let kind = match sheet.channels {
        1 => 0,
        3 => 2,
        _ => 6,
    };
    let rest = [sheet.bits as u8, kind, 0, 0, 0];
    let size = [w.to_be_bytes(), h.to_be_bytes()].concat();
    let mut all = vec![
        b"\x89PNG\r\n\x1a\n".to_vec(),
        chunk(b"IHDR", &[&size[..], &rest].concat()),
    ];
    if let Some([primaries, transfer]) = sheet.cicp {
        // RGB, and all of its range.
        all.push(chunk(b"cICP", &[primaries, transfer, 0, 1]));
    }
    if let Some(icc) = &sheet.icc {
        let packed = zenflate::zlib_compress(icc, CompressionLevel::balanced())
            .map_err(|e| format!("its colour profile can't be packed: {e}"))?;
        all.push(chunk(b"iCCP", &[b"ICC profile\0\0", &packed[..]].concat()));
    }
    if let Some(exif) = &sheet.exif {
        all.push(chunk(b"eXIf", exif));
    }
    if let Some(xmp) = &sheet.xmp {
        let name = b"XML:com.adobe.xmp\0\0\0\0\0";
        all.push(chunk(b"iTXt", &[&name[..], xmp].concat()));
    }
    if frames > 1 {
        let body = [(frames as u32).to_be_bytes(), sheet.plays.to_be_bytes()].concat();
        all.push(chunk(b"acTL", &body));
    }
    Ok(all)
}

/// The smallest part of a frame that holds all that differs from the one
/// before.
fn changed(before: &Sheet, now: &Sheet) -> Area {
    let row = now.row() * now.bits as usize / 8;
    let pixel = row / now.size[0];
    let (mut left, mut right) = (now.size[0], 0);
    let (mut top, mut bottom) = (None, 0);
    let rows = before.samples.bytes().chunks_exact(row);
    for (y, (a, b)) in rows.zip(now.samples.bytes().chunks_exact(row)).enumerate() {
        if a == b {
            continue;
        }
        let mut differ = a.iter().zip(b).map(|(a, b)| a != b);
        left = left.min(differ.clone().position(|d| d).unwrap_or(0) / pixel);
        right = right.max(differ.rposition(|d| d).unwrap_or(0) / pixel + 1);
        top = top.or(Some(y));
        bottom = y + 1;
    }
    match top {
        Some(top) => Area {
            x: left,
            y: top,
            w: right - left,
            h: bottom - top,
        },
        // A frame can't be empty.
        None => Area {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        },
    }
}

/// What is written of a frame.
struct Frame<'a> {
    sheet: &'a Sheet,
    area: Area,
    /// Of a band.
    rows: usize,
    /// How many counted chunks come before it.
    count: u32,
    first: bool,
}

impl Frame<'_> {
    fn bands(&self) -> usize {
        self.area.h.div_ceil(self.rows)
    }

    /// Bytes from a pixel to the next.
    fn pixel(&self) -> usize {
        self.sheet.channels * self.sheet.bits as usize / 8
    }

    /// Where it goes and how long it stays. It takes the place of what is
    /// there, and it stays for the next one.
    fn control(&self) -> Vec<u8> {
        let Area { x, y, w, h } = self.area;
        let mut body = self.count.to_be_bytes().to_vec();
        for v in [w, h, x, y] {
            body.extend((v as u32).to_be_bytes());
        }
        let (time, parts) = short(self.sheet.stays);
        body.extend([time.to_be_bytes(), parts.to_be_bytes()].concat());
        body.extend([0, 0]);
        chunk(b"fcTL", &body)
    }

    /// The start of its data chunk `i`.
    fn open(&self, i: usize) -> Vec<u8> {
        if self.first {
            return b"\0\0\0\0IDAT".to_vec();
        }
        let count = self.count + 1 + i as u32;
        [b"\0\0\0\0fdAT", &count.to_be_bytes()[..]].concat()
    }

    fn pack(&self, stop: &AtomicBool) -> Result<Vec<Vec<u8>>, String> {
        let bands: Vec<(Vec<u8>, u32, usize)> = (0..self.bands())
            .into_par_iter()
            .map_init(
                || Packer::new(self.area.w * self.pixel()),
                |packer, i| {
                    if stop.load(Ordering::Relaxed) {
                        return Err("stopped".to_string());
                    }
                    Ok(packer.band(self, i))
                },
            )
            .collect::<Result<_, String>>()?;
        let mut sum = Adler32Hasher::INITIAL;
        let mut chunks = Vec::with_capacity(bands.len() + 1);
        for (chunk, part, size) in bands {
            sum = adler32_combine(sum, part, size);
            chunks.push(chunk);
        }
        let mut last = self.open(chunks.len());
        last.extend(sum.to_be_bytes());
        chunks.push(sealed(last));
        Ok(chunks)
    }

    /// A row as the file has it: 16 bits with the highest byte first.
    fn row(&self, y: usize, out: &mut [u8]) {
        let start = ((self.area.y + y) * self.sheet.size[0] + self.area.x) * self.pixel();
        out.copy_from_slice(&self.sheet.samples.bytes()[start..][..out.len()]);
        if self.sheet.bits == 16 {
            let (samples, _) = out.as_chunks_mut::<2>();
            samples.iter_mut().for_each(|two| two.swap(0, 1));
        }
    }
}

/// A time as a whole number of parts of a second, and how many parts.
fn short(time: Duration) -> (u16, u16) {
    for parts in [1000, 100, 10] {
        if let Ok(count) = u16::try_from((time.as_secs_f64() * f64::from(parts)).round() as u64) {
            return (count, parts);
        }
    }
    (u16::MAX, 1)
}

/// What a worker needs for one band after another.
struct Packer {
    above: Vec<u8>,
    now: Vec<u8>,
    try_out: Vec<u8>,
    /// A band, each row with its filter in front.
    rows: Vec<u8>,
    /// Doesn't look for what comes again, of which a photo has next to none.
    photo: StripCompressor,
    drawing: StripCompressor,
}

impl Packer {
    fn new(row: usize) -> Packer {
        Packer {
            above: vec![0; row],
            now: vec![0; row],
            try_out: vec![0; row + 1],
            rows: Vec::new(),
            photo: StripCompressor::new(CompressionLevel::png(2)),
            drawing: StripCompressor::new(CompressionLevel::png(9)),
        }
    }

    /// A band as a finished chunk, with the checksum and the size of what is
    /// packed in it.
    fn band(&mut self, frame: &Frame, i: usize) -> (Vec<u8>, u32, usize) {
        let row = self.now.len() + 1;
        let start = i * frame.rows;
        let count = frame.rows.min(frame.area.h - start);
        let drawn = self.filter(frame, start, count);
        // Looking for what comes again is ten times the work, and a part of
        // the band tells whether it is worth it.
        let some = (96 * 1024 / row + 1).clamp(count.min(3), count);
        let part = &self.rows[(count - some) / 2 * row..][..some * row];
        let worth = |photo: usize, drawing: usize| drawing as f64 <= photo as f64 * 0.97;
        let packer = if drawn
            || worth(
                pack(&mut self.photo, part, true).len(),
                pack(&mut self.drawing, part, true).len(),
            ) {
            &mut self.drawing
        } else {
            &mut self.photo
        };
        let last = i + 1 == frame.bands();
        let mut packed = pack(packer, &self.rows, last);
        let mut sum = Adler32Hasher::hash(&self.rows);
        if drawn {
            // Text and flat areas often pack best just as they are.
            for (y, to) in self.rows.chunks_exact_mut(row).enumerate() {
                to[0] = 0;
                frame.row(start + y, &mut to[1..]);
            }
            let plain = pack(&mut self.drawing, &self.rows, last);
            if plain.len() < packed.len() {
                packed = plain;
                sum = Adler32Hasher::hash(&self.rows);
            }
        }
        let mut chunk = frame.open(i);
        if i == 0 {
            chunk.extend(self.drawing.zlib_header());
        }
        chunk.extend(packed);
        (sealed(chunk), sum, self.rows.len())
    }

    /// Fills `rows` with a band, each eight rows with the filter that leaves
    /// the least to pack in the first of them. True if the pixels have so few
    /// different values that it is more of a drawing than a photo.
    fn filter(&mut self, frame: &Frame, start: usize, count: usize) -> bool {
        let row = self.now.len() + 1;
        let pixel = frame.pixel();
        self.rows.resize(row * count, 0);
        match start.checked_sub(1) {
            Some(above) => frame.row(above, &mut self.above),
            None => self.above.fill(0),
        }
        let (mut best, mut plain, mut tried) = (0, 0.0, 0);
        for (y, to) in self.rows.chunks_exact_mut(row).enumerate() {
            frame.row(start + y, &mut self.now);
            if y % 8 == 0 {
                let bits = [0, 1, 2, 3, 4].map(|kind| {
                    filter(kind, &self.now, &self.above, pixel, &mut self.try_out);
                    least_bits(&self.try_out[1..])
                });
                best = (0..5)
                    .min_by(|&a, &b| bits[a].total_cmp(&bits[b]))
                    .unwrap_or(0);
                plain += bits[0];
                tried += self.now.len();
                // A first row that doesn't need the one above lets a reader
                // begin here.
                if y == 0 && best > 1 {
                    let kind = usize::from(bits[1] < bits[0]);
                    filter(kind, &self.now, &self.above, pixel, to);
                    std::mem::swap(&mut self.now, &mut self.above);
                    continue;
                }
            }
            filter(best, &self.now, &self.above, pixel, to);
            std::mem::swap(&mut self.now, &mut self.above);
        }
        plain < tried as f32 * 4.0
    }
}

fn pack(packer: &mut StripCompressor, rows: &[u8], last: bool) -> Vec<u8> {
    let mut out = vec![0; StripCompressor::bound(rows.len())];
    let size = packer
        .compress(rows, &mut out, StripKind::from_is_last(last), Unstoppable)
        .expect("room for the most it can get");
    out.truncate(size);
    out
}

fn chunk(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    sealed([&[0; 4], &name[..], body].concat())
}

/// A chunk with its size, which there is room for in front of its name, and
/// its checksum.
fn sealed(mut chunk: Vec<u8>) -> Vec<u8> {
    let size = chunk.len() as u32 - 8;
    chunk[..4].copy_from_slice(&size.to_be_bytes());
    let sum = crc32(0, &chunk[4..]);
    chunk.extend(sum.to_be_bytes());
    chunk
}

// Written without an index or a branch wherever that lets the compiler do
// many bytes at once.
fn filter(kind: usize, row: &[u8], above: &[u8], pixel: usize, out: &mut [u8]) {
    out[0] = kind as u8;
    let (start, rest) = out[1..].split_at_mut(pixel);
    let now = row[pixel..].iter().zip(row).zip(&above[pixel..]).zip(above);
    let now = rest.iter_mut().zip(now);
    match kind {
        0 => {
            start.copy_from_slice(&row[..pixel]);
            rest.copy_from_slice(&row[pixel..]);
        }
        1 => {
            start.copy_from_slice(&row[..pixel]);
            now.for_each(|(o, (((x, a), _), _))| *o = x.wrapping_sub(*a));
        }
        2 => {
            for i in 0..pixel {
                start[i] = row[i].wrapping_sub(above[i]);
            }
            now.for_each(|(o, (((x, _), b), _))| *o = x.wrapping_sub(*b));
        }
        3 => {
            for i in 0..pixel {
                start[i] = row[i].wrapping_sub(above[i] / 2);
            }
            now.for_each(|(o, (((x, &a), &b), _))| {
                *o = x.wrapping_sub(((u16::from(a) + u16::from(b)) / 2) as u8);
            });
        }
        _ => {
            for i in 0..pixel {
                start[i] = row[i].wrapping_sub(above[i]);
            }
            now.for_each(|(o, (((x, &a), &b), &c))| {
                let (to_a, to_b) = (b.abs_diff(c), a.abs_diff(c));
                // From a + b - c to c, no further than a byte goes. Cut off
                // there it is still the farthest of the three.
                let to_c = if (a >= c) == (b >= c) {
                    to_a.saturating_add(to_b)
                } else {
                    to_a.abs_diff(to_b)
                };
                let near = if to_b <= to_c { b } else { c };
                let near = if (to_a <= to_b) & (to_a <= to_c) {
                    a
                } else {
                    near
                };
                *o = x.wrapping_sub(near);
            });
        }
    }
}

/// About how many bits the bytes take in the best code for each on its own.
fn least_bits(bytes: &[u8]) -> f32 {
    let mut counts = [[0u32; 256]; 4];
    let (fours, rest) = bytes.as_chunks::<4>();
    for four in fours {
        for (counts, &byte) in counts.iter_mut().zip(four) {
            counts[usize::from(byte)] += 1;
        }
    }
    for &byte in rest {
        counts[0][usize::from(byte)] += 1;
    }
    let share = |n: f32| if n > 0.0 { n * n.log2() } else { 0.0 };
    let each = (0..256).map(|i| share(counts.iter().map(|c| c[i]).sum::<u32>() as f32));
    share(bytes.len() as f32) - each.sum::<f32>()
}

#[cfg(test)]
mod tests {
    use super::super::sheet::Samples;
    use super::*;
    use crate::color::Named;
    use crate::picture::Full;
    use crate::read::{Ask, Input};
    use std::sync::Arc;

    fn written(sheet: &Sheet) -> Vec<u8> {
        encode(sheet, &Plan::new("png"), &AtomicBool::new(false)).unwrap()
    }

    /// A photo's noise above, and below it a drawing.
    fn samples(count: usize) -> impl Iterator<Item = u16> {
        let mut seed = 1u32;
        (0..count).map(move |i| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if i < count / 2 {
                (i / 9 % 60_000) as u16 + (seed >> 23) as u16
            } else {
                [0, 65_535, 257][i / 40 % 3]
            }
        })
    }

    #[test]
    fn another_decoder_reads_the_same_values() {
        for (size, channels) in [([1, 1], 1), ([7, 5], 3), ([1200, 700], 4), ([4000, 3], 3)] {
            let count = size[0] * size[1] * channels;
            let eight = Samples::Eight(samples(count).map(|v| v as u8).collect());
            let sixteen = Samples::Sixteen(samples(count).collect());
            for samples in [eight, sixteen] {
                let sheet = Sheet::of(size, channels, samples);
                let file = written(&sheet);
                // It looks at the checksums too.
                let mut reader = png::Decoder::new(std::io::Cursor::new(&file))
                    .read_info()
                    .unwrap();
                let mut out = vec![0; reader.output_buffer_size().unwrap()];
                reader.next_frame(&mut out).unwrap();
                reader.finish().unwrap();
                if sheet.bits == 16 {
                    let twos = out.as_chunks_mut::<2>().0.iter_mut();
                    twos.for_each(|two| two.swap(0, 1));
                }
                assert!(out == sheet.samples.bytes(), "{size:?} {channels}");
            }
        }
    }

    #[test]
    fn all_there_is_to_say_is_said() {
        let mut sheet = Sheet::of([1, 1], 3, Samples::Eight(vec![1, 2, 3]));
        let icc = Named::DisplayP3.profile().encode().unwrap();
        sheet.icc = Some(icc.clone());
        sheet.cicp = Some([12, 13]);
        sheet.exif = Some(b"II\x2a\0\x08\0\0\0\0\0\0\0\0\0".to_vec());
        sheet.xmp = Some("<x>é</x>".into());
        let file = written(&sheet);
        let reader = png::Decoder::new(std::io::Cursor::new(&file))
            .read_info()
            .unwrap();
        let info = reader.info();
        assert_eq!(info.icc_profile.as_deref(), Some(&icc[..]));
        assert_eq!(info.exif_metadata.as_deref(), sheet.exif.as_deref());
        let cicp = info.coding_independent_code_points.unwrap();
        assert_eq!((cicp.color_primaries, cicp.transfer_function), (12, 13));
        assert!(cicp.is_video_full_range_image);
        assert_eq!(info.utf8_text[0].keyword, "XML:com.adobe.xmp");
        assert_eq!(info.utf8_text[0].get_text().unwrap(), "<x>é</x>");
    }

    #[test]
    fn a_moving_picture_comes_back_frame_by_frame() {
        let size = [300, 200];
        let frame = |i: usize, stays: u64| {
            let mut samples: Vec<u8> = samples(size[0] * size[1] * 4).map(|v| v as u8).collect();
            for y in 20..20 + i * 9 {
                samples[(y * size[0] + 30) * 4..][..i * 40].fill(i as u8 * 7);
            }
            let mut sheet = Sheet::of(size, 4, Samples::Eight(samples));
            sheet.stays = Duration::from_millis(stays);
            sheet
        };
        let mut sheet = frame(0, 40);
        // One that changes nothing, and one that stays longer than fits.
        sheet.next = vec![frame(1, 90), frame(4, 100_000), frame(4, 33), frame(2, 70)];
        let input = Input {
            bytes: Arc::new(written(&sheet)),
            end: "png".into(),
        };
        let stop = AtomicBool::new(false);
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &stop,
        };
        let picture = input.read(&ask).unwrap();
        assert_eq!(picture.frames(), 5);
        for (i, sheet) in sheet.frames().enumerate() {
            let frame = picture.frame(i);
            let Full::Coded(coded, _) = frame.full() else {
                panic!("held as light")
            };
            let rows = (0..size[1]).flat_map(|y| coded.raw(0, y, size[0]));
            assert!(rows.eq(sheet.samples.bytes()), "{i}");
            assert_eq!(frame.stays, sheet.stays, "{i}");
        }
    }
}
