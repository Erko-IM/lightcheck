//! PNG, still and moving, with everything it can say about colour: code
//! points before a profile, a profile before plain sRGB, and that before a
//! gamma.
//!
//! A damaged or cut off file shows what there is of it, so its checksums
//! aren't looked at.

use super::film::{After, Film, Place};
use super::{Ask, Error, MOST, believable, broken, convert, inflate, joined, room};
use crate::color::{Named, Source};
use crate::exif;
use crate::picture::{About, Alpha, Coded, Picture, Sample};
use rayon::prelude::*;
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(SIGNATURE)
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let file = File::new(&bytes)?;
    believable(file.size, bytes.len())?;
    if file.moves && file.frames.len() > usize::from(file.shown) {
        match file.film(usize::MAX, ask) {
            Err(Error::Broken(_)) => {}
            result => {
                let missing = file.frames.len() < file.count || file.short.load(Relaxed);
                return result.map(|mut picture| {
                    picture.short = missing;
                    picture
                });
            }
        }
    }
    let coded = file.coded(&file.still, file.size, false, ask)?;
    let bits = coded.sample.bytes() as u32 * 8;
    let about = About {
        bits,
        short: file.short.load(Relaxed),
        ..file.about()
    };
    convert::picture(file.size, coded, Some(file.source(ask)), about, ask)
}

/// The first frame, where there are many more to wait for.
pub fn early(bytes: &[u8], ask: &Ask) -> Option<Picture> {
    let file = File::new(bytes).ok()?;
    believable(file.size, bytes.len()).ok()?;
    let many = file.moves && file.frames.len() >= 10;
    many.then(|| file.film(1, ask).ok())?
}

/// A frame of a moving picture.
struct Frame<'a> {
    place: Place,
    /// Whether what is there shows through it.
    over: bool,
    packed: Vec<&'a [u8]>,
}

/// What a file's chunks say.
#[derive(Default)]
struct File<'a> {
    size: [usize; 2],
    /// Bits of a sample.
    depth: usize,
    /// As stored, a palette's being one.
    channels: usize,
    colored: bool,
    /// Whether there is alpha for each pixel.
    alpha: bool,
    laced: bool,
    palette: Option<&'a [u8]>,
    /// The colour that is clear, or a palette's alphas.
    clear: Option<&'a [u8]>,
    cicp: Option<Source>,
    icc: Option<Source>,
    srgb: bool,
    gamma: Option<f32>,
    primaries: Option<[[f64; 2]; 4]>,
    exif: Option<Vec<u8>>,
    xmp: Option<Vec<u8>>,
    /// The packed pixels of the picture that doesn't move.
    still: Vec<&'a [u8]>,
    moves: bool,
    /// Whether it is the first of the frames too.
    shown: bool,
    frames: Vec<Frame<'a>>,
    /// How many of them there should be.
    count: usize,
    /// And how often they play, 0 being for ever.
    plays: u32,
    /// Whether some of its pixels turned out to be missing.
    short: AtomicBool,
}

/// Each chunk's name and what is in it, as much of the last as there is.
fn chunks(bytes: &[u8]) -> impl Iterator<Item = (&[u8; 4], &[u8])> {
    let mut rest = bytes.get(SIGNATURE.len()..).unwrap_or_default();
    std::iter::from_fn(move || {
        let (size, after) = rest.split_first_chunk::<4>()?;
        let (name, after) = after.split_first_chunk::<4>()?;
        let size = u32::from_be_bytes(*size) as usize;
        let (body, after) = after.split_at(size.min(after.len()));
        // The checksum is four bytes.
        rest = after.get(4..).unwrap_or_default();
        Some((name, body))
    })
}

fn number(from: &[u8], at: usize) -> Option<usize> {
    let four = from.get(at..)?.first_chunk()?;
    Some(u32::from_be_bytes(*four) as usize)
}

/// Dots an inch from those a metre.
fn by_metre(body: &[u8]) -> Option<[f64; 2]> {
    let dots = [number(body, 0)?, number(body, 4)?].map(|dots| dots as f64 * 0.0254);
    (body.get(8) == Some(&1)).then_some(dots)
}

impl<'a> File<'a> {
    fn new(bytes: &'a [u8]) -> Result<File<'a>, Error> {
        let mut chunks = chunks(bytes);
        let head = match chunks.next() {
            Some((b"IHDR", head)) if head.len() >= 13 => head,
            _ => return Err(broken("it doesn't say how large it is")),
        };
        let mut file = File::with_head(head)?;
        let mut dots = None;
        for (name, body) in chunks {
            match name {
                b"PLTE" => file.palette = Some(body),
                b"tRNS" => file.clear = Some(body),
                b"cICP" => file.cicp = code_points(body),
                b"iCCP" => file.icc = profile(body).and_then(|icc| Source::from_icc(&icc)),
                b"sRGB" => file.srgb = true,
                b"gAMA" => file.gamma = number(body, 0).map(|g| 100_000.0 / g as f32),
                b"cHRM" => file.primaries = primaries(body),
                b"eXIf" => {
                    let bare = body.strip_prefix(b"Exif\0\0").unwrap_or(body);
                    file.exif = Some(bare.to_vec());
                }
                b"pHYs" => dots = by_metre(body),
                b"iTXt" => file.xmp = file.xmp.take().or_else(|| xmp(body)),
                b"acTL" => {
                    file.moves |= file.still.is_empty();
                    file.count = number(body, 0).unwrap_or(0);
                    file.plays = number(body, 4).unwrap_or(0) as u32;
                }
                b"fcTL" => file.frames.extend(file.frame(body)),
                b"IDAT" => {
                    if let [first] = &mut file.frames[..] {
                        first.place = Place {
                            at: [0; 2],
                            size: file.size,
                            ..first.place
                        };
                        first.packed.push(body);
                        file.shown = true;
                    }
                    file.still.push(body);
                }
                b"fdAT" => {
                    if let (Some(frame), Some(body)) = (file.frames.last_mut(), body.get(4..)) {
                        frame.packed.push(body);
                    }
                }
                b"IEND" => break,
                _ => {}
            }
        }
        file.exif = file.exif.or_else(|| dots.and_then(exif::of_dots));
        Ok(file)
    }

    fn with_head(head: &[u8]) -> Result<File<'a>, Error> {
        let (w, h) = (number(head, 0).unwrap_or(0), number(head, 4).unwrap_or(0));
        let (depth, kind) = (usize::from(head[8]), head[9]);
        let channels = match (kind, depth) {
            (0, 1 | 2 | 4 | 8 | 16) | (3, 1 | 2 | 4 | 8) => 1,
            (2, 8 | 16) => 3,
            (4, 8 | 16) => 2,
            (6, 8 | 16) => 4,
            _ => return Err(broken("it has colours of a kind there is none of")),
        };
        let pixels = w.saturating_mul(h);
        if pixels == 0 || pixels.saturating_mul(8) > MOST {
            return Err(broken(format!("it says it is {w} by {h} pixels")));
        }
        Ok(File {
            size: [w, h],
            depth,
            channels,
            colored: kind & 2 != 0,
            alpha: kind & 4 != 0,
            laced: head[12] == 1,
            ..Default::default()
        })
    }

    fn frame(&self, body: &[u8]) -> Option<Frame<'a>> {
        let pair = |i: usize| Some([number(body, i)?, number(body, i + 4)?]);
        let (size, at) = (pair(4)?, pair(12)?);
        let &[a, b, c, d, after, over] = body.get(20..)?.first_chunk()?;
        let time = f64::from(u16::from_be_bytes([a, b]));
        let parts = match u16::from_be_bytes([c, d]) {
            0 => 100.0,
            parts => parts.into(),
        };
        let inside = (0..2).all(|i| size[i] > 0 && at[i].saturating_add(size[i]) <= self.size[i]);
        inside.then(|| Frame {
            place: Place {
                at,
                size,
                stays: Duration::from_secs_f64(time / parts),
                after: match after {
                    1 => After::Clears,
                    2 => After::Returns,
                    _ => After::Stays,
                },
            },
            over: over == 1,
            packed: Vec::new(),
        })
    }

    fn about(&self) -> About {
        let (facts, turn) = self.exif.as_deref().map(exif::read).unwrap_or_default();
        About {
            format: "PNG",
            turn,
            facts,
            exif: self.exif.clone(),
            xmp: self.xmp.clone(),
            plays: self.plays,
            ..Default::default()
        }
    }

    // A profile of another kind than the pixels, greys in RGB, is common, and
    // its numbers still say what a grey is.
    fn source(&self, ask: &Ask) -> Source {
        let said = self.cicp.clone().or_else(|| self.icc.clone());
        said.or_else(|| match self.gamma {
            _ if self.srgb => Some(Source::named(Named::Srgb)),
            Some(gamma) => Source::from_gamma(gamma, self.primaries),
            None => None,
        })
        .unwrap_or_else(|| Source::assumed(ask.told(self.exif.as_deref()).untagged))
    }

    fn sample(&self) -> Sample {
        if self.depth == 16 {
            Sample::U16Swapped
        } else {
            Sample::U8
        }
    }

    fn colors(&self) -> usize {
        if self.colored { 3 } else { 1 }
    }

    /// One of its pictures with every pixel in whole samples, and with alpha
    /// if there is any or it is asked for.
    fn coded(
        &self,
        packed: &[&[u8]],
        size: [usize; 2],
        alpha: bool,
        ask: &Ask,
    ) -> Result<Coded, Error> {
        let packed = match packed {
            [one] => Cow::Borrowed(*one),
            parts => Cow::Owned(joined(parts)),
        };
        let bits = self.depth * self.channels;
        let passes = passes(size, bits, self.laced);
        let total = passes.iter().map(|p| p.row * p.size[1]).sum::<usize>();
        // Nothing packs better than about a thousand to one.
        if total > 256 << 20 && total / 1100 > packed.len() {
            return Err(broken("most of it is missing"));
        }
        let mut data = room(total, 1, 1)?;
        let there = inflate::zlib(&packed, &mut data, ask)?;
        if there == 0 {
            return Err(broken("there is no picture in it"));
        }
        if there < total {
            self.short.store(true, Relaxed);
        }
        drop(packed);
        ask.go_on()?;
        for pass in &passes {
            let rows = &mut data[pass.start..][..pass.row * pass.size[1]];
            unfilter(rows, pass.row, bits.div_ceil(8));
        }

        let list = self.list();
        let alpha = alpha || self.alpha || self.clear.is_some();
        let (sample, colors) = (self.sample(), self.colors());
        let kind = if alpha { Alpha::Straight } else { Alpha::None };
        if !self.laced && list.is_empty() && alpha == self.alpha {
            return Ok(Coded {
                bytes: Arc::new(data),
                start: 1,
                stride: passes[0].row,
                sample,
                colors,
                channels: self.channels,
                alpha: kind,
            });
        }
        let pixel = (colors + usize::from(alpha)) * sample.bytes();
        let [w, h] = size;
        let mut out = room(w, h, pixel)?;
        let rows = out.par_chunks_exact_mut(w * pixel).enumerate();
        rows.for_each_init(
            || vec![0; w * pixel],
            |some, (y, out)| {
                for pass in passes.iter().filter(|pass| y >= pass.at[1]) {
                    // A coarse pass stands in for a finer one that is missing.
                    let fill = if there < total { pass.fill } else { [1, 1] };
                    let down = y - pass.at[1];
                    let start = pass.start + down / pass.step[1] * pass.row;
                    if down % pass.step[1] >= fill[1] || start >= there && self.laced {
                        continue;
                    }
                    let raw = &data[start + 1..start + pass.row];
                    if !self.laced {
                        return self.expand(raw, &list, pixel, out);
                    }
                    let some = &mut some[..pass.size[0] * pixel];
                    self.expand(raw, &list, pixel, some);
                    for (x, from) in some.chunks_exact(pixel).enumerate() {
                        let x = pass.at[0] + x * pass.step[0];
                        let to = &mut out[x * pixel..(x + fill[0]).min(w) * pixel];
                        to.chunks_exact_mut(pixel)
                            .for_each(|to| to.copy_from_slice(from));
                    }
                }
            },
        );
        Ok(Coded::packed(out, w, sample, colors, kind))
    }

    /// What each value stands for, colour and then alpha, where a pixel is
    /// one number of up to 8 bits that isn't simply its grey.
    fn list(&self) -> Vec<[u8; 4]> {
        let clear = self.clear.unwrap_or_default();
        let count = 1usize << self.depth.min(8);
        if self.colored && self.channels == 1 {
            let colors = self.palette.unwrap_or_default();
            let color = |i: usize| match colors.get(i * 3..i * 3 + 3) {
                Some(c) => [c[0], c[1], c[2], clear.get(i).copied().unwrap_or(255)],
                None => [0, 0, 0, 255],
            };
            return (0..count).map(color).collect();
        }
        if self.channels > 1 || self.depth == 16 || self.depth == 8 && clear.is_empty() {
            return Vec::new();
        }
        let key = clear.get(1).map(|&key| usize::from(key));
        let grey = |i: usize| {
            let alpha = if key == Some(i) { 0 } else { 255 };
            [(i * 255 / (count - 1)) as u8, alpha, 0, 0]
        };
        (0..count).map(grey).collect()
    }

    /// Stored pixels as whole samples, the alpha last.
    fn expand(&self, raw: &[u8], list: &[[u8; 4]], pixel: usize, out: &mut [u8]) {
        if !list.is_empty() {
            return match pixel {
                1 => listed::<1>(raw, self.depth, list, out),
                2 => listed::<2>(raw, self.depth, list, out),
                3 => listed::<3>(raw, self.depth, list, out),
                _ => listed::<4>(raw, self.depth, list, out),
            };
        }
        let stored = self.channels * self.depth / 8;
        if stored == pixel {
            return out.copy_from_slice(raw);
        }
        // The clear colour has two bytes a channel whatever the depth.
        let clear = self.clear.unwrap_or_default();
        let key: Vec<u8> = if self.depth == 8 {
            clear.iter().skip(1).step_by(2).copied().collect()
        } else {
            clear.to_vec()
        };
        for (from, to) in raw.chunks_exact(stored).zip(out.chunks_exact_mut(pixel)) {
            to[..stored].copy_from_slice(from);
            to[stored..].fill(if from == key { 0 } else { 255 });
        }
    }

    fn film(&self, most: usize, ask: &Ask) -> Result<Picture, Error> {
        let sample = self.sample();
        let pixel = (self.colors() + 1) * sample.bytes();
        let mut film = Film::new(self.size, self.source(ask), sample, self.colors(), ask)?;
        let mut about = self.about();
        let frames = &self.frames[..self.frames.len().min(most)];
        for some in frames.chunks(rayon::current_num_threads()) {
            let parts: Vec<Result<Coded, Error>> = some
                .par_iter()
                .map(|frame| self.coded(&frame.packed, frame.place.size, true, ask))
                .collect();
            for (frame, part) in some.iter().zip(parts) {
                let part = match part {
                    Ok(part) => part,
                    Err(Error::Stopped) => return Err(Error::Stopped),
                    // Those before it still move.
                    Err(_) => return film.done(),
                };
                let lay = |y: usize, row: &mut [u8]| {
                    let from = part.raw(0, y, frame.place.size[0]);
                    match (frame.over, sample) {
                        (false, _) => row.copy_from_slice(from),
                        (true, Sample::U8) => over::<1>(from, row, pixel),
                        (true, _) => over::<2>(from, row, pixel),
                    }
                };
                if !film.add(&frame.place, std::mem::take(&mut about), lay)? {
                    return film.done();
                }
            }
        }
        film.done()
    }
}

/// Lays pixels over others, neither multiplied by its alpha, which comes
/// last. A sample has `B` bytes.
fn over<const B: usize>(from: &[u8], to: &mut [u8], pixel: usize) {
    let top = (1u64 << (B * 8)) - 1;
    let last = pixel / B - 1;
    let get = |p: &[u8], c: usize| {
        let bytes = &p[c * B..][..B];
        bytes.iter().fold(0, |v, &b| v << 8 | u64::from(b))
    };
    for (from, to) in from.chunks_exact(pixel).zip(to.chunks_exact_mut(pixel)) {
        let (alpha, under) = (get(from, last), get(to, last));
        if alpha == top || under == 0 {
            to.copy_from_slice(from);
            continue;
        }
        let (new, old) = (alpha * top, (top - alpha) * under);
        let all = new + old;
        for c in 0..=last {
            let value = if c == last {
                (all + top / 2) / top
            } else {
                (get(from, c) * new + get(to, c) * old + all / 2) / all
            };
            to[c * B..][..B].copy_from_slice(&value.to_be_bytes()[8 - B..]);
        }
    }
}

fn code_points(body: &[u8]) -> Option<Source> {
    let &[primaries, transfer, ..] = body.first_chunk::<4>()?;
    Source::from_cicp(primaries, transfer)
}

/// Those of red, green, blue and white, which comes first here.
fn primaries(body: &[u8]) -> Option<[[f64; 2]; 4]> {
    let get = |i: usize| number(body, i * 4).map(|v| v as f64 / 100_000.0);
    let xy = |i: usize| Some([get(i * 2)?, get(i * 2 + 1)?]);
    Some([xy(1)?, xy(2)?, xy(3)?, xy(0)?])
}

/// The name in front of a profile, a byte for how it is packed, and it.
fn profile(body: &[u8]) -> Option<Vec<u8>> {
    let end = body.iter().position(|&b| b == 0)?;
    inflate::text(body.get(end + 2..)?, 64 << 20)
}

fn xmp(body: &[u8]) -> Option<Vec<u8>> {
    let rest = body.strip_prefix(b"XML:com.adobe.xmp\0")?;
    let (&[packed, _], rest) = rest.split_first_chunk()?;
    // The language, and the name in it.
    let text = rest.splitn(3, |&b| b == 0).nth(2)?;
    if packed == 1 {
        inflate::text(text, 64 << 20)
    } else {
        Some(text.to_vec())
    }
}

/// The pixels of a picture that come together: all of them, or of an
/// interlaced one those of a grid, each grid finer than the one before.
struct Pass {
    at: [usize; 2],
    step: [usize; 2],
    /// What each stands for until finer ones are there.
    fill: [usize; 2],
    size: [usize; 2],
    /// Bytes in a row, the filter's included.
    row: usize,
    /// Where in the data it is.
    start: usize,
}

fn passes(size: [usize; 2], bits: usize, laced: bool) -> Vec<Pass> {
    const WHOLE: [[[usize; 2]; 3]; 1] = [[[0, 0], [1, 1], [1, 1]]];
    const LACED: [[[usize; 2]; 3]; 7] = [
        [[0, 0], [8, 8], [8, 8]],
        [[4, 0], [8, 8], [4, 8]],
        [[0, 4], [4, 8], [4, 4]],
        [[2, 0], [4, 4], [2, 4]],
        [[0, 2], [2, 4], [2, 2]],
        [[1, 0], [2, 2], [1, 2]],
        [[0, 1], [1, 2], [1, 1]],
    ];
    let mut start = 0;
    let mut all = Vec::new();
    for &[at, step, fill] in if laced { &LACED[..] } else { &WHOLE } {
        let size = [0, 1].map(|i| size[i].saturating_sub(at[i]).div_ceil(step[i]));
        if size[0] == 0 || size[1] == 0 {
            continue;
        }
        let row = 1 + (size[0] * bits).div_ceil(8);
        all.push(Pass {
            at,
            step,
            fill,
            size,
            row,
            start,
        });
        start += row * size[1];
    }
    all
}

/// Numbers of `depth` bits, highest first, as what they stand for.
fn listed<const N: usize>(raw: &[u8], depth: usize, list: &[[u8; 4]], out: &mut [u8]) {
    let (out, _) = out.as_chunks_mut::<N>();
    let color = |i: u8| -> [u8; N] { *list[usize::from(i)].first_chunk().expect("up to four") };
    if depth == 8 {
        for (to, &i) in out.iter_mut().zip(raw) {
            *to = color(i);
        }
        return;
    }
    for (some, byte) in out.chunks_mut(8 / depth).zip(raw) {
        let mut byte = *byte;
        for to in some {
            *to = color(byte >> (8 - depth));
            byte <<= depth;
        }
    }
}

/// Rows with their filters in front, back to what they were. A row that takes
/// nothing from the one above can start a band for a core of its own.
fn unfilter(data: &mut [u8], row: usize, pixel: usize) {
    const LEAST: usize = 256 << 10;
    let rows = data.len() / row;
    let band = rows.div_ceil(rayon::current_num_threads() * 3);
    let band = band.max(LEAST.div_ceil(row));
    let mut bands = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let rows = rest.len() / row;
        let end = (band..rows).find(|y| rest[y * row] < 2).unwrap_or(rows);
        let (some, after) = rest.split_at_mut(end * row);
        bands.push(some);
        rest = after;
    }
    bands.into_par_iter().for_each(|band| match pixel {
        1 => unfilter_band::<1>(band, row),
        2 => unfilter_band::<2>(band, row),
        3 => unfilter_band::<3>(band, row),
        4 => unfilter_band::<4>(band, row),
        6 => unfilter_band::<6>(band, row),
        _ => unfilter_band::<8>(band, row),
    });
}

fn unfilter_band<const N: usize>(band: &mut [u8], row: usize) {
    let above = vec![0; row - 1];
    let mut above = above.as_chunks::<N>().0;
    for line in band.chunks_exact_mut(row) {
        let (filter, line) = line.split_first_mut().expect("a row has a filter");
        let line = line.as_chunks_mut::<N>().0;
        match filter {
            1 => {
                let mut left = [0u8; N];
                for p in line.iter_mut() {
                    for i in 0..N {
                        left[i] = left[i].wrapping_add(p[i]);
                    }
                    *p = left;
                }
            }
            2 => {
                for (p, up) in line.iter_mut().zip(above) {
                    for i in 0..N {
                        p[i] = p[i].wrapping_add(up[i]);
                    }
                }
            }
            3 => {
                let mut left = [0u8; N];
                for (p, up) in line.iter_mut().zip(above) {
                    for i in 0..N {
                        let middle = (u16::from(left[i]) + u16::from(up[i])) / 2;
                        left[i] = p[i].wrapping_add(middle as u8);
                    }
                    *p = left;
                }
            }
            4 => {
                let mut corner = [0i16; N];
                let mut left = [0i16; N];
                for (p, up) in line.iter_mut().zip(above) {
                    let up = up.map(i16::from);
                    for i in 0..N {
                        // Whichever of the three comes nearest to left + up -
                        // corner, said without a branch.
                        let turn = corner[i] * 3 - (left[i] + up[i]);
                        let (low, high) = (left[i].min(up[i]), left[i].max(up[i]));
                        let near = if high <= turn { low } else { corner[i] };
                        let near = if turn <= low { high } else { near };
                        p[i] = p[i].wrapping_add(near as u8);
                        left[i] = p[i].into();
                    }
                    corner = up;
                }
            }
            _ => {}
        }
        above = line;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Said;
    use crate::picture::Full;
    use flate2::{Compress, Compression, FlushCompress};
    use std::sync::atomic::AtomicBool;

    fn chunk(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let size = (body.len() as u32).to_be_bytes();
        [&size[..], name, body, &[0; 4]].concat()
    }

    fn head([w, h]: [u32; 2], depth: u8, kind: u8, laced: bool) -> Vec<u8> {
        let rest = [depth, kind, 0, 0, laced.into()];
        let body = [&w.to_be_bytes()[..], &h.to_be_bytes(), &rest].concat();
        [SIGNATURE, &chunk(b"IHDR", &body)].concat()
    }

    fn packed(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() * 2 + 100);
        Compress::new(Compression::new(6), true)
            .compress_vec(data, &mut out, FlushCompress::Finish)
            .unwrap();
        out
    }

    fn open(file: Vec<u8>) -> Result<Picture, Error> {
        let stop = AtomicBool::new(false);
        let ask = Ask {
            page: 0,
            untagged: Named::DisplayP3,
            stop: &stop,
        };
        read(Arc::new(file), &ask)
    }

    fn held(picture: &Picture) -> Vec<u8> {
        let Full::Coded(coded, _) = picture.full() else {
            panic!("held as light")
        };
        let rows = (0..picture.size[1]).flat_map(|y| coded.raw(0, y, picture.size[0]));
        rows.copied().collect()
    }

    fn noise(count: usize) -> Vec<u8> {
        let mut seed = count as u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        (0..count).map(|_| next()).collect()
    }

    #[test]
    fn what_another_encoder_writes_comes_back() {
        use png::{BitDepth, ColorType, Filter};
        let filters = [
            Filter::NoFilter,
            Filter::Sub,
            Filter::Up,
            Filter::Avg,
            Filter::Paeth,
        ];
        let kinds = [
            (ColorType::Grayscale, 1),
            (ColorType::GrayscaleAlpha, 2),
            (ColorType::Rgb, 3),
            (ColorType::Rgba, 4),
        ];
        for (color, channels) in kinds {
            for depth in [BitDepth::Eight, BitDepth::Sixteen] {
                for [w, h] in [[1, 1], [1, 9], [13, 7], [700, 300]] {
                    let data = noise(w * h * channels * depth as usize / 8);
                    for filter in filters {
                        let mut file = Vec::new();
                        let mut encoder = png::Encoder::new(&mut file, w as u32, h as u32);
                        encoder.set_color(color);
                        encoder.set_depth(depth);
                        encoder.set_filter(filter);
                        let mut writer = encoder.write_header().unwrap();
                        writer.write_image_data(&data).unwrap();
                        writer.finish().unwrap();
                        let picture = open(file).unwrap();
                        assert_eq!((picture.size, picture.bits), ([w, h], depth as u32));
                        assert!(held(&picture) == data, "{color:?} {depth:?} {filter:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn small_samples_and_palettes_become_whole() {
        let file = |depth, kind, more: &[Vec<u8>], rows: &[u8]| {
            let end = chunk(b"IDAT", &packed(rows));
            [head([3, 2], depth, kind, false), more.concat(), end].concat()
        };
        let read = |depth, kind, more: &[Vec<u8>], rows: &[u8]| {
            held(&open(file(depth, kind, more, rows)).unwrap())
        };
        let rows = [0, 0b0110_1100, 0, 0b1100_0100];
        assert_eq!(read(2, 0, &[], &rows), [85, 170, 255, 255, 0, 85]);
        assert_eq!(read(1, 0, &[], &rows), [0, 255, 255, 255, 255, 0]);
        let clear = chunk(b"tRNS", &[0, 1]);
        let keyed = read(2, 0, std::slice::from_ref(&clear), &rows);
        assert_eq!(keyed, [85, 0, 170, 255, 255, 255, 255, 255, 0, 255, 85, 0]);
        let colors = chunk(b"PLTE", &[1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let listed = read(
            4,
            3,
            std::slice::from_ref(&colors),
            &[0, 0x01, 0x20, 0, 0x22, 0xf0],
        );
        let want = [
            1, 2, 3, 4, 5, 6, 7, 8, 9, 7, 8, 9, 7, 8, 9, /* past the palette */ 0, 0, 0,
        ];
        assert_eq!(listed, want);
        let clear = chunk(b"tRNS", &[9]);
        let listed = read(8, 3, &[colors, clear], &[0, 0, 1, 2, 0, 0, 0, 1]);
        assert_eq!(listed[..8], [1, 2, 3, 9, 4, 5, 6, 255]);
        let clear = chunk(b"tRNS", &[0, 7, 0, 8, 0, 9]);
        let rows = [0, 7, 8, 9, 7, 8, 8, 0, 0, 0, 0, 1, 1, 1, 2, 2, 2, 7, 8, 9];
        let keyed = read(8, 2, &[clear], &rows);
        assert_eq!(keyed[..8], [7, 8, 9, 0, 7, 8, 8, 255]);
        assert_eq!(keyed[20..], [7, 8, 9, 0]);
    }

    /// The rows of an interlaced picture, its seven parts one after another.
    fn laced(data: &[u8], size: [usize; 2], pixel: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for pass in passes(size, pixel * 8, true) {
            for y in (pass.at[1]..size[1]).step_by(pass.step[1]) {
                out.push(0);
                for x in (pass.at[0]..size[0]).step_by(pass.step[0]) {
                    out.extend(&data[(y * size[0] + x) * pixel..][..pixel]);
                }
            }
        }
        out
    }

    #[test]
    fn interlaced_ones_are_put_together() {
        for size in [[1, 1], [2, 5], [8, 8], [9, 3], [37, 21]] {
            let data = noise(size[0] * size[1] * 3);
            let rows = laced(&data, size, 3);
            let head = head(size.map(|v| v as u32), 8, 2, true);
            let file = [head, chunk(b"IDAT", &packed(&rows))].concat();
            assert!(held(&open(file).unwrap()) == data, "{size:?}");
        }
        // Cut off after the first part, each of its pixels stands for 64.
        let data = noise(16 * 16);
        let rows = &laced(&data, [16, 16], 1)[..2 * 3];
        let file = [head([16, 16], 8, 0, true), chunk(b"IDAT", &packed(rows))].concat();
        let picture = held(&open(file).unwrap());
        let coarse = |i: usize| data[i / 128 * 128 + i % 16 / 8 * 8];
        assert!((0..256).all(|i| picture[i] == coarse(i)));
    }

    #[test]
    fn a_cut_off_file_shows_its_beginning() {
        let data = noise(300 * 200);
        let rows: Vec<u8> = data
            .chunks(300)
            .flat_map(|row| [&[0], row].concat())
            .collect();
        let file = [
            head([300, 200], 8, 0, false),
            chunk(b"IDAT", &packed(&rows)[..30_000]),
        ];
        let picture = held(&open(file.concat()).unwrap());
        assert!(picture[..29_000] == data[..29_000]);
        assert!(picture[31_000..].iter().all(|&v| v == 0));
        assert!(open(file.concat()[..43].to_vec()).is_err());
    }

    #[test]
    fn what_says_most_about_colour_counts() {
        let body = packed(&[0, 1, 2, 3]);
        let named = |more: &[&[u8]]| {
            let end = chunk(b"IDAT", &body);
            let file = [&head([1, 1], 8, 2, false), &more.concat()[..], &end].concat();
            open(file).unwrap().source
        };
        let icc = Source::named(Named::AdobeRgb).rgb_icc().unwrap();
        let icc = chunk(b"iCCP", &[b"x\0\0", &packed(&icc)[..]].concat());
        let cicp = chunk(b"cICP", &[9, 16, 0, 1]);
        let srgb = chunk(b"sRGB", &[0]);
        let gamma = chunk(b"gAMA", &100_000u32.to_be_bytes());
        assert_eq!(named(&[]).name, "Display P3");
        assert_eq!(named(&[&gamma]).name, "gamma 1.00");
        assert_eq!(named(&[&gamma, &srgb]).name, "sRGB");
        assert_eq!(named(&[&icc, &srgb]).name, "Adobe RGB");
        let source = named(&[&icc, &cicp, &srgb]);
        assert!(matches!(source.said, Said::Cicp([9, 16])));
    }

    #[test]
    fn frames_are_laid_over_each_other() {
        // Two by one pixels, grey with alpha.
        let control = |size: [u32; 2], x: u32, after: u8, over: u8| {
            let numbers = [0, size[0], size[1], x, 0].map(u32::to_be_bytes).concat();
            chunk(
                b"fcTL",
                &[&numbers[..], &[0, 1, 0, 50, after, over]].concat(),
            )
        };
        let frame = |rows: &[u8]| chunk(b"fdAT", &[&[0; 4], &packed(rows)[..]].concat());
        let start = [head([2, 1], 8, 4, false), chunk(b"acTL", &[0; 8])].concat();
        let still = chunk(b"IDAT", &packed(&[0, 10, 255, 20, 255]));
        let more = [
            control([1, 1], 1, 2, 1),
            frame(&[0, 220, 51]),
            control([1, 1], 0, 1, 0),
            frame(&[0, 7, 100]),
            control([1, 1], 1, 0, 0),
            frame(&[0, 9, 255]),
        ]
        .concat();
        let shown = [
            start.clone(),
            control([2, 1], 0, 0, 0),
            still.clone(),
            more.clone(),
        ];
        let picture = open(shown.concat()).unwrap();
        let frames: Vec<Vec<u8>> = (0..picture.frames())
            .map(|i| held(picture.frame(i)))
            .collect();
        assert_eq!(
            frames,
            [
                // Opaque, so without its alpha.
                vec![10, 20],
                vec![10, 60],
                vec![7, 100, 20, 255],
                vec![0, 0, 9, 255],
            ]
        );
        assert_eq!(picture.stays, Duration::from_millis(20));
        // A still picture that no frame is announced before isn't one.
        let hidden = open([start.clone(), still.clone(), more].concat()).unwrap();
        assert_eq!(hidden.frames(), 3);
        assert_eq!(held(&hidden), [0, 0, 220, 51]);
        let one = [
            start.clone(),
            still.clone(),
            control([1, 1], 0, 0, 0),
            frame(&[0, 8, 255]),
        ];
        assert_eq!(held(&open(one.concat()).unwrap()), [8, 255, 0, 0]);
    }

    #[test]
    fn the_nearest_neighbour_is_the_one_the_standard_means() {
        let near = |a: i16, b: i16, c: i16| {
            let p = a + b - c;
            let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
            if pa <= pb && pa <= pc {
                a
            } else if pb <= pc {
                b
            } else {
                c
            }
        };
        for c in 0..=255u8 {
            for b in (0..=255u8).step_by(3) {
                // Rows that lead to a and then ask for what is nearest.
                let a: Vec<u8> = (0..=255).step_by(5).collect();
                let row = a.len() * 2 + 1;
                let mut band = vec![0; row];
                band.extend(a.iter().flat_map(|_| [c, b]));
                band[0] = 0;
                let mut rows = vec![0u8];
                rows.extend(a.iter().flat_map(|_| [c, b]));
                rows.push(4);
                let mut left = 0u8;
                let mut corner = 0i16;
                let mut want = Vec::new();
                for &a in &a {
                    // The first of each pair is made to come out as `a`.
                    let guess = near(left.into(), c.into(), corner);
                    rows.push(a.wrapping_sub(guess as u8));
                    let second = near(a.into(), b.into(), c.into()) as u8;
                    rows.push(1);
                    want.extend([a, second.wrapping_add(1)]);
                    left = second.wrapping_add(1);
                    corner = b.into();
                }
                unfilter(&mut rows, row, 1);
                assert!(rows[row + 1..] == want, "{b} {c}");
            }
        }
    }
}
