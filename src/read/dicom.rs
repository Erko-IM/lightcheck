//! DICOM, the pictures of scanners and X-ray machines, one frame a page.
//!
//! A file is a long row of numbered elements, some of which are lists of
//! more. The few that say how the pixels are kept and how they are meant to
//! be looked at are picked out, and what was measured goes through the window
//! the file asks for: black below it, white above it.

use super::bytes::Bytes;
use super::measured::{between, drawn, shade};
use super::{
    Ask, Error, Input, believable, broken, convert, inflate, jls, jp2, jpeg, jxl, room, tiff,
};
use crate::exif::Facts;
use crate::picture::{About, Full, Picture, Sample};
use memchr::memmem;
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

/// How the elements and the pixels are written, by one of the names below.
const SYNTAX: u32 = 0x0002_0010;
const DEFLATED: &str = "1.2.840.10008.1.2.1.99";
const RUNS: &str = "1.2.840.10008.1.2.5";

const DAY: u32 = 0x0008_0020;
const TIME: u32 = 0x0008_0030;
const MAKER: u32 = 0x0008_0070;
const MODEL: u32 = 0x0008_1090;
const CHANNELS: u32 = 0x0028_0002;
const COLORS: u32 = 0x0028_0004;
const PLANES: u32 = 0x0028_0006;
const COUNT: u32 = 0x0028_0008;
const ROWS: u32 = 0x0028_0010;
const COLUMNS: u32 = 0x0028_0011;
const ALLOCATED: u32 = 0x0028_0100;
const STORED: u32 = 0x0028_0101;
const HIGHEST: u32 = 0x0028_0102;
const SIGNED: u32 = 0x0028_0103;
const PADDING: u32 = 0x0028_0120;
const CENTER: u32 = 0x0028_1050;
const WIDTH: u32 = 0x0028_1051;
const OFFSET: u32 = 0x0028_1052;
const SLOPE: u32 = 0x0028_1053;
const SHAPE: u32 = 0x0028_1056;
const PALETTE: [u32; 3] = [0x0028_1101, 0x0028_1102, 0x0028_1103];
const PALETTE_DATA: [u32; 3] = [0x0028_1201, 0x0028_1202, 0x0028_1203];
const PROFILE: u32 = 0x0028_2000;
const FLOATS: u32 = 0x7fe0_0008;
const DOUBLES: u32 = 0x7fe0_0009;
const PIXELS: u32 = 0x7fe0_0010;

const ITEM: u32 = 0xfffe_e000;
const ITEM_END: u32 = 0xfffe_e00d;
/// Where files with many frames keep what goes for all of them, and for each,
/// and in both the window and what the values stand for.
const SHARED: u32 = 0x5200_9229;
const FRAMES: u32 = 0x5200_9230;
const WINDOWS: u32 = 0x0028_9132;
const SCALES: u32 = 0x0028_9145;

/// Lists inside lists go no deeper than anyone would nest them.
const DEEPEST: usize = 32;

pub fn knows(bytes: &[u8], end: &str) -> bool {
    let named = matches!(end, "dcm" | "dic" | "dicom");
    // Old ones begin with the first element right away.
    bytes.get(128..132) == Some(b"DICM")
        || named && matches!(bytes, [2 | 8, 0, _, 0, ..] | [0, 8, 0, _, ..])
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let mut file = File {
        page: ask.page,
        ..Default::default()
    };
    let start = if bytes.get(128..132) == Some(b"DICM") {
        132
    } else {
        0
    };
    // What comes first is written one way always, and says how the rest is.
    let mut all = Elements {
        rest: Bytes(&bytes[start..]),
        big: false,
        named: true,
        cut: false,
    };
    while all.rest.0.starts_with(&[2, 0])
        && let Some(element) = all.next()
    {
        file.keep(Place::File, element.id, element.value.unwrap_or_default());
    }
    let unpacked;
    if file.text(SYNTAX).as_deref() == Some(DEFLATED) {
        // It has none of the two bytes in front that others have, and those
        // of what is before it do as well.
        let from = &bytes[bytes.len() - all.rest.0.len() - 2..];
        let most = bytes.len().saturating_mul(1100).min(super::MOST);
        unpacked = inflate::text(from, most).ok_or_else(|| broken("it is damaged"))?;
        all.rest = Bytes(&unpacked);
    }
    // The first element's number is small, and so is its length.
    all.big = all.rest.0.first() == Some(&0);
    let kind = all.rest.0.get(4..6).unwrap_or_default();
    all.named = kind.iter().all(u8::is_ascii_uppercase);
    file.big = all.big;
    file.gather(&mut all, Place::File, 0);
    file.picture(ask)
}

/// Goes from one element to the next.
#[derive(Clone, Copy)]
struct Elements<'a> {
    rest: Bytes<'a>,
    /// Whether numbers have their highest byte first.
    big: bool,
    /// Whether each element says what kind of value it has.
    named: bool,
    /// Whether the file is over before the last one is.
    cut: bool,
}

struct Element<'a> {
    id: u32,
    kind: [u8; 2],
    /// None for a list or an item that goes on until something ends it.
    value: Option<&'a [u8]>,
}

impl<'a> Elements<'a> {
    fn short(&mut self) -> Option<u16> {
        let v = self.rest.u16()?;
        Some(if self.big { v } else { v.swap_bytes() })
    }

    fn long(&mut self) -> Option<u32> {
        let v = self.rest.u32()?;
        Some(if self.big { v } else { v.swap_bytes() })
    }

    fn next(&mut self) -> Option<Element<'a>> {
        let id = u32::from(self.short()?) << 16 | u32::from(self.short()?);
        let mut kind = [0; 2];
        let length = if self.named && id >> 16 != 0xfffe {
            kind = self.rest.array()?;
            match &kind {
                b"OB" | b"OD" | b"OF" | b"OL" | b"OV" | b"OW" | b"SQ" | b"SV" | b"UC" | b"UN"
                | b"UR" | b"UT" | b"UV" => {
                    self.rest.take(2)?;
                    self.long()?
                }
                _ => self.short()?.into(),
            }
        } else {
            self.long()?
        };
        // One that is cut off is taken as far as it goes.
        self.cut = length != u32::MAX && length as usize > self.rest.0.len();
        let value = (length != u32::MAX).then(|| {
            let length = (length as usize).min(self.rest.0.len());
            self.rest.take(length).unwrap_or_default()
        });
        Some(Element { id, kind, value })
    }
}

/// What the elements at hand are about.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    File,
    /// The frame that is wanted.
    Frame,
    Elsewhere,
}

#[derive(Default)]
struct File<'a> {
    big: bool,
    /// Whether the pixels are kept two bytes at a time, whatever they are.
    words: bool,
    /// Which frame is wanted.
    page: usize,
    /// The elements there is a use for.
    kept: BTreeMap<u32, &'a [u8]>,
    /// Packed pixels: first where each frame starts, or nothing, and then the
    /// frames in one piece or more each.
    pieces: Vec<&'a [u8]>,
    /// Whether the file is over without what ends the pieces.
    cut: bool,
}

impl<'a> File<'a> {
    fn keep(&mut self, place: Place, id: u32, value: &'a [u8]) {
        let wanted = match place {
            Place::File => {
                matches!(id, SYNTAX | DAY | TIME | MAKER | MODEL)
                    || matches!(id, FLOATS | DOUBLES | PIXELS)
                    || id >> 16 == 0x0028
            }
            Place::Frame => matches!(id, CENTER | WIDTH | OFFSET | SLOPE | SHAPE),
            Place::Elsewhere => false,
        };
        if wanted {
            self.kept.entry(id).or_insert(value);
        }
    }

    /// Takes in the elements of the file, or of an item in a list, to the end
    /// of either.
    fn gather(&mut self, all: &mut Elements<'a>, place: Place, depth: usize) {
        while let Some(Element { id, kind, value }) = all.next() {
            let inner = match (place, id) {
                (_, ITEM_END) => return,
                (Place::File, SHARED | FRAMES) | (Place::Frame, WINDOWS | SCALES) => Place::Frame,
                _ => Place::Elsewhere,
            };
            match value {
                Some(value) if inner == Place::Elsewhere => {
                    self.words |= id == PIXELS && kind == *b"OW";
                    self.keep(place, id, value);
                }
                _ if depth == DEEPEST => return,
                Some(value) => {
                    let rest = Bytes(value);
                    self.list(&mut Elements { rest, ..*all }, id, inner, depth + 1);
                }
                None if id == PIXELS && place == Place::File => {
                    let mut next = all.next();
                    while let Some(Element {
                        id: ITEM,
                        value: Some(piece),
                        ..
                    }) = next
                    {
                        self.pieces.push(piece);
                        next = all.next();
                    }
                    self.cut = next.is_none() && all.cut;
                }
                None => {
                    // In a list of an unknown kind, no element says its own.
                    let named = all.named;
                    all.named &= kind != *b"UN";
                    self.list(all, id, inner, depth + 1);
                    all.named = named;
                }
            }
        }
    }

    /// The items of a list, to its end.
    fn list(&mut self, all: &mut Elements<'a>, id: u32, place: Place, depth: usize) {
        let mut number = 0;
        while let Some(Element {
            id: ITEM, value, ..
        }) = all.next()
        {
            // One of the lists has an item for each frame.
            let place = if id == FRAMES && number != self.page {
                Place::Elsewhere
            } else {
                place
            };
            match value {
                Some(value) => {
                    let rest = Bytes(value);
                    if place != Place::Elsewhere {
                        self.gather(&mut Elements { rest, ..*all }, place, depth);
                    }
                }
                None => self.gather(all, place, depth),
            }
            number += 1;
        }
    }

    fn get(&self, id: u32) -> Option<&'a [u8]> {
        self.kept.get(&id).copied()
    }

    fn shorts(&self, id: u32) -> Option<Vec<u16>> {
        let (pairs, _) = self.get(id)?.as_chunks();
        let read = |&b| {
            if self.big {
                u16::from_be_bytes(b)
            } else {
                u16::from_le_bytes(b)
            }
        };
        Some(pairs.iter().map(read).collect())
    }

    fn short(&self, id: u32) -> Option<u16> {
        self.shorts(id)?.first().copied()
    }

    fn text(&self, id: u32) -> Option<String> {
        let text = String::from_utf8_lossy(self.get(id)?);
        let text = text.trim_matches(['\0', ' ']);
        (!text.is_empty()).then(|| text.to_string())
    }

    /// The first of the numbers written out in an element.
    fn number(&self, id: u32) -> Option<f64> {
        let text = self.text(id)?;
        let first = text.split('\\').next()?.trim();
        first.parse().ok().filter(|v: &f64| v.is_finite())
    }

    fn facts(&self) -> Facts {
        let digits = |id: u32, count: usize| {
            let text = self.text(id)?;
            let digits = text.get(..count)?;
            let all = digits.bytes().all(|b| b.is_ascii_digit());
            all.then(|| digits.to_string())
        };
        let day = digits(DAY, 8).map(|d| format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..]));
        let time = digits(TIME, 6).map(|t| format!(" {}:{}:{}", &t[..2], &t[2..4], &t[4..]));
        let camera: Vec<String> = [MAKER, MODEL]
            .into_iter()
            .filter_map(|id| self.text(id))
            .collect();
        Facts {
            camera: (!camera.is_empty()).then(|| camera.join(" ")),
            taken: day.map(|day| day + &time.unwrap_or_default()),
            ..Default::default()
        }
    }

    fn picture(&self, ask: &Ask) -> Result<Picture, Error> {
        let missing = || broken("there is no picture in it");
        let side = |id: u32| self.short(id).filter(|&v| v > 0).map(usize::from);
        let size = side(COLUMNS).zip(side(ROWS)).ok_or_else(missing)?;
        let pages = self.number(COUNT).map_or(1, |n| n.max(1.0) as usize);
        let page = if ask.page < pages { ask.page } else { 0 };
        let colors = self.text(COLORS).unwrap_or_default();
        // What JPEG 2000 has of this kind, it undoes itself.
        let ycbcr = colors.starts_with("YBR_FULL");

        let channels = self.short(CHANNELS).unwrap_or(1).into();
        let bits = self.short(ALLOCATED).unwrap_or(16).into();
        let stored = self.short(STORED).map_or(bits, u32::from);
        let mut frame = Frame {
            size: size.into(),
            channels,
            bytes: Cow::Borrowed(&[]),
            first: 0,
            bits,
            stored: if (1..=bits).contains(&stored) {
                stored
            } else {
                bits
            },
            shift: 0,
            short: false,
            signed: self.short(SIGNED) == Some(1),
            float: false,
            big: self.big,
            planes: self.short(PLANES) == Some(1),
            ycbcr,
        };
        if !matches!(channels, 1 | 3) || !matches!(bits, 1 | 8 | 16 | 32 | 64) {
            return Err(broken(format!("it has {channels} channels of {bits} bits")));
        }
        let above = self
            .short(HIGHEST)
            .map_or(frame.stored, |v| u32::from(v) + 1);
        frame.shift = above.min(bits).saturating_sub(frame.stored);
        if self.pieces.is_empty() {
            self.plain(&mut frame, page, colors == "YBR_FULL_422")?;
        } else {
            let (packed, last) = self.packed(page, pages).ok_or_else(missing)?;
            if self.text(SYNTAX).as_deref() == Some(RUNS) {
                frame.runs(&packed)?;
            } else {
                frame.unpack(packed, ask)?;
            }
            frame.short = self.cut && last;
        }
        ask.go_on()?;
        let about = About {
            format: "DICOM",
            pages,
            facts: self.facts(),
            short: frame.short,
            ..Default::default()
        };
        if frame.channels == 3 {
            self.color(&frame, about, ask)
        } else if colors == "PALETTE COLOR" {
            self.indexed(&frame, about, ask)
        } else {
            self.gray(&frame, colors == "MONOCHROME1", about, ask)
        }
    }

    /// A frame that isn't packed. `paired` is for one color for two pixels,
    /// after the brightness of both.
    fn plain(&self, frame: &mut Frame<'a>, page: usize, paired: bool) -> Result<(), Error> {
        let missing = || broken("there is no picture in it");
        let kinds = [(PIXELS, frame.bits), (FLOATS, 32), (DOUBLES, 64)];
        let found = kinds
            .into_iter()
            .find_map(|(id, bits)| Some((id, self.get(id)?, bits)));
        let (id, bytes, bits) = found.ok_or_else(missing)?;
        frame.float = id != PIXELS;
        (frame.bytes, frame.bits) = (Cow::Borrowed(bytes), bits);
        if self.big && self.words && bits <= 8 {
            let (pairs, _) = bytes.as_chunks();
            frame.bytes = pairs.iter().flat_map(|&[a, b]| [b, a]).collect();
        }
        let paired = paired && frame.channels == 3 && bits == 8;
        let [width, height] = frame.size;
        let count = width * height * if paired { 2 } else { frame.channels };
        frame.first = count.saturating_mul(page);
        // A little less than there should be still shows.
        let there = bytes.len().saturating_mul(8) / bits as usize;
        if there < frame.first.saturating_add(count / 2) {
            return Err(broken("it ends early"));
        }
        frame.short = there < frame.first.saturating_add(count);
        if paired {
            let mut out = room(width, height, 3)?;
            let pairs = frame.bytes[frame.first.min(bytes.len())..].as_chunks().0;
            for (out, [a, b, blue, red]) in out.chunks_mut(6).zip(pairs) {
                let both = [*a, *blue, *red, *b, *blue, *red];
                out.copy_from_slice(&both[..out.len()]);
            }
            (frame.bytes, frame.first) = (out.into(), 0);
            frame.planes = false;
        }
        Ok(())
    }

    /// What one frame is packed into, its pieces put together.
    fn packed(&self, page: usize, pages: usize) -> Option<(Vec<u8>, bool)> {
        let (starts, pieces) = self.pieces.split_first()?;
        if pages == 1 {
            return Some((pieces.concat(), true));
        }
        if pieces.len() == pages {
            return Some((pieces[page].to_vec(), page + 1 == pages));
        }
        let starts: Vec<usize> = starts
            .as_chunks()
            .0
            .iter()
            .map(|&b| u32::from_le_bytes(b) as usize)
            .collect();
        let (mut at, mut count) = (0, 0);
        let mut out = Vec::new();
        for piece in pieces {
            let begins = if starts.len() == pages {
                starts.contains(&at)
            } else {
                // Not said, but JPEG and its kin all begin like this.
                matches!(piece, [0xff, 0xd8 | 0x4f, 0xff, ..])
            };
            count += usize::from(begins);
            if count == page + 1 {
                out.extend(*piece);
            }
            at += piece.len() + 8;
        }
        (!out.is_empty()).then_some((out, count == page + 1))
    }

    fn color(&self, frame: &Frame, about: About, ask: &Ask) -> Result<Picture, Error> {
        let source = self.get(PROFILE).and_then(|icc| convert::profile(icc, 3));
        let bits = frame.stored.min(16);
        let top = ((1u32 << bits) - 1) as f32;
        let part = (1u64 << (frame.stored - bits)) as f64;
        let coded = drawn(frame.size, bits > 8, |x, y| {
            let v = [0, 1, 2].map(|c| (frame.at(x, y, c) / part).floor() as f32);
            let v = if frame.ycbcr { rgb(v, top) } else { v };
            v.map(|v| (v + 0.5).clamp(0.0, top) as u16)
        })?;
        convert::picture(frame.size, coded, source, About { bits, ..about }, ask)
    }

    /// Colours by number, out of the lists of them that the file has.
    fn indexed(&self, frame: &Frame, about: About, ask: &Ask) -> Result<Picture, Error> {
        let missing = || broken("its list of colours is missing");
        let (first, palette) = self.palette().ok_or_else(missing)?;
        let source = self.get(PROFILE).and_then(|icc| convert::profile(icc, 3));
        // Those of 8 bits have the same byte twice.
        let deep = palette.iter().flatten().any(|v| v % 257 != 0);
        let last = palette.len().saturating_sub(1) as f64;
        let coded = drawn(frame.size, deep, |x, y| {
            let i = (frame.at(x, y, 0) - first).clamp(0.0, last);
            let color = palette.get(i as usize).copied().unwrap_or_default();
            if deep { color } else { color.map(|v| v / 257) }
        })?;
        let bits = if deep { 16 } else { 8 };
        convert::picture(frame.size, coded, source, About { bits, ..about }, ask)
    }

    /// The colours values stand for, and the value of the first of them.
    fn palette(&self) -> Option<(f64, Vec<[u16; 3]>)> {
        let mut out = Vec::new();
        let mut first = 0.0;
        for c in 0..3 {
            let about = self.shorts(PALETTE[c])?;
            let &[count, start, bits] = about.first_chunk()?;
            // There is no 65536 in two bytes.
            let count = if count == 0 { 65536 } else { count.into() };
            first = if self.short(SIGNED) == Some(1) {
                f64::from(start as i16)
            } else {
                f64::from(start)
            };
            let data = self.get(PALETTE_DATA[c])?;
            let mut values = self.shorts(PALETTE_DATA[c])?;
            if bits <= 8 && data.len() < count * 2 {
                values = data.iter().map(|&v| v.into()).collect();
            }
            if values.iter().all(|&v| v < 256) {
                values.iter_mut().for_each(|v| *v *= 257);
            }
            out.resize(count, [0; 3]);
            for (to, v) in out.iter_mut().zip(values) {
                to[c] = v;
            }
        }
        Some((first, out))
    }

    /// Values through the window the file has, or else from the least to the
    /// most there is.
    fn gray(
        &self,
        frame: &Frame,
        negative: bool,
        about: About,
        ask: &Ask,
    ) -> Result<Picture, Error> {
        let window = self.number(CENTER).zip(self.number(WIDTH));
        if window.is_none() && frame.stored <= 8 && !frame.signed && !frame.float {
            // For looking at as it is rather than measured.
            let bits = frame.stored;
            let top = (1 << bits) - 1;
            let coded = drawn(frame.size, false, |x, y| {
                let v = frame.at(x, y, 0) as u16;
                [if negative { top - v } else { v }]
            })?;
            return convert::picture(frame.size, coded, None, About { bits, ..about }, ask);
        }
        let slope = self.number(SLOPE).filter(|&v| v != 0.0).unwrap_or(1.0);
        let offset = self.number(OFFSET).unwrap_or(0.0);
        let shape = self.text(SHAPE);
        let curved = window.filter(|_| shape.as_deref() == Some("SIGMOID"));
        let ends = match (window, shape.as_deref()) {
            (Some((center, width)), Some("LINEAR_EXACT")) => {
                [center - width / 2.0, center + width / 2.0]
            }
            // From one whole number to another, of which both count.
            (Some((center, width)), _) => {
                let half = (width - 1.0).max(0.0) / 2.0;
                [center - 0.5 - half, center - 0.5 + half]
            }
            (None, _) => {
                let mut ends = frame.ends(self.short(PADDING)).map(|v| v * slope + offset);
                ends.sort_by(f64::total_cmp);
                ends
            }
        };
        let coded = drawn(frame.size, true, |x, y| {
            let v = frame.at(x, y, 0) * slope + offset;
            let v = match curved {
                Some((center, width)) => 1.0 / (1.0 + (4.0 * (center - v) / width).exp()),
                None => between(v, ends),
            };
            [shade(if negative { 1.0 - v } else { v })]
        })?;
        convert::picture(frame.size, coded, None, About { bits: 16, ..about }, ask)
    }
}

/// The numbers of one frame, as they are in the file or as they came out of
/// what they were packed in.
struct Frame<'a> {
    size: [usize; 2],
    channels: usize,
    bytes: Cow<'a, [u8]>,
    /// How many numbers there are before its own.
    first: usize,
    /// How many bits a number takes, how many of them count, and how many
    /// more are below those.
    bits: u32,
    stored: u32,
    shift: u32,
    /// Whether the file is over before all of them.
    short: bool,
    signed: bool,
    float: bool,
    big: bool,
    /// Each channel after the other rather than pixel by pixel.
    planes: bool,
    /// Its colours are a brightness and two differences.
    ycbcr: bool,
}

impl Frame<'_> {
    /// One channel of a pixel, 0 where the file ends early.
    fn at(&self, x: usize, y: usize, c: usize) -> f64 {
        let [w, h] = self.size;
        let i = if self.planes {
            (c * h + y) * w + x
        } else {
            (y * w + x) * self.channels + c
        };
        self.number(self.first + i).unwrap_or(0.0)
    }

    fn number(&self, i: usize) -> Option<f64> {
        let v = match self.bits {
            1 => u32::from(self.bytes.get(i / 8)? >> (i % 8) & 1),
            8 => u32::from(*self.bytes.get(i)?),
            16 => {
                let v = u16::from_le_bytes(*self.bytes.as_chunks().0.get(i)?);
                u32::from(if self.big { v.swap_bytes() } else { v })
            }
            32 => {
                let v = u32::from_le_bytes(*self.bytes.as_chunks().0.get(i)?);
                if self.big { v.swap_bytes() } else { v }
            }
            _ => {
                let v = u64::from_le_bytes(*self.bytes.as_chunks().0.get(i)?);
                return Some(f64::from_bits(if self.big { v.swap_bytes() } else { v }));
            }
        };
        if self.float {
            return Some(f32::from_bits(v).into());
        }
        // Moved up until its highest bit is the highest of all, and back.
        let up = 32 - self.stored;
        let v = v >> self.shift << up;
        Some(if self.signed {
            f64::from(v as i32 >> up)
        } else {
            f64::from(v >> up)
        })
    }

    /// The least and the most of its numbers, but for one that says there is
    /// none.
    fn ends(&self, padding: Option<u16>) -> [f64; 2] {
        let padding = padding.map(|v| {
            if self.signed {
                f64::from(v as i16)
            } else {
                f64::from(v)
            }
        });
        let [w, h] = self.size;
        let none = [f64::MAX, f64::MIN];
        let wider = |a: [f64; 2], b: [f64; 2]| [a[0].min(b[0]), a[1].max(b[1])];
        (0..h)
            .into_par_iter()
            .map(|y| {
                let row = (0..w).map(|x| self.at(x, y, 0));
                let row = row.filter(|&v| v.is_finite() && Some(v) != padding);
                row.fold(none, |ends, v| wider(ends, [v, v]))
            })
            .reduce(|| none, wider)
    }

    /// Takes in numbers that were packed, each in one byte or two.
    fn take(&mut self, size: [usize; 2], bytes: Vec<u8>, bits: u32) {
        (self.size, self.bytes, self.bits) = (size, bytes.into(), bits);
        self.stored = self.stored.min(bits);
        (self.shift, self.big, self.planes) = (0, false, false);
    }

    /// Runs, for each byte of each channel on its own, the highest first.
    fn runs(&mut self, from: &[u8]) -> Result<(), Error> {
        let bad = || broken("its packed pixels are damaged");
        let (heads, _) = from.first_chunk::<64>().ok_or_else(bad)?.as_chunks();
        let head = |i: usize| heads.get(i).map(|&b| u32::from_le_bytes(b) as usize);
        let [w, h] = self.size;
        believable(self.size, from.len())?;
        let bytes = self.bits as usize / 8;
        let each = self.channels * bytes;
        if bytes == 0 || head(0) != Some(each) {
            return Err(bad());
        }
        let mut out = room(w, h, each)?;
        let mut part = vec![0; w * h];
        for i in 0..each {
            let start = head(i + 1).ok_or_else(bad)?;
            let end = head(i + 2).filter(|_| i + 1 < each).unwrap_or(from.len());
            let packed = from.get(start..end.max(start)).ok_or_else(bad)?;
            part.fill(0);
            tiff::unpack_bits(packed, &mut part);
            let place = i / bytes * bytes + (bytes - 1 - i % bytes);
            let to = out[place..].iter_mut().step_by(each);
            to.zip(&part).for_each(|(to, v)| *to = *v);
        }
        (self.bytes, self.big, self.planes) = (out.into(), false, false);
        Ok(())
    }

    /// JPEG, JPEG-LS and whatever else there is a reader for.
    fn unpack(&mut self, from: Vec<u8>, ask: &Ask) -> Result<(), Error> {
        if self.channels == 3 && jpeg::knows(&from, "") {
            // What its colours are is said outside of it, and in it only if
            // it is a file of its own as well.
            let ycbcr = self.ycbcr || from.get(6..10) == Some(b"JFIF");
            let (size, samples) = jpeg::samples(&from, 3, ycbcr)?;
            self.take(size, samples, 8);
            self.ycbcr = false;
            return Ok(());
        }
        // JPEG 2000 can hold numbers with a sign, which its reader moves up
        // until the least of them is 0.
        let signed = memmem::find(&from, b"\xff\x4f\xff\x51")
            .and_then(|at| from.get(at + 42))
            .filter(|&bits| bits & 0x80 > 0)
            .map(|bits| u32::from(bits & 0x7f) + 1);
        // No others are packed in here. DICOM itself least of all, which could
        // go on inside itself until the stack is full.
        if ![jpeg::knows, jls::knows, jp2::knows, jxl::knows]
            .iter()
            .any(|knows| knows(&from, ""))
        {
            return Err(broken("its pixels are packed in a way it can't read"));
        }
        let input = Input {
            bytes: Arc::new(from),
            end: String::new(),
        };
        let picture = input
            .read_here(&Ask { page: 0, ..*ask })
            .map_err(|e| match e {
                Error::Unknown => broken("its pixels are packed in a way it can't read"),
                e => e,
            })?;
        let Full::Coded(coded, _) = picture.full() else {
            return Err(broken("its pixels are of another kind than it says"));
        };
        if coded.channels != self.channels || coded.sample == Sample::U16Swapped {
            return Err(broken("its pixels are of another kind than it says"));
        }
        let [w, h] = picture.size;
        let mut bytes: Vec<u8> = (0..h).flat_map(|y| coded.raw(0, y, w)).copied().collect();
        let each = coded.sample.bytes();
        if let Some(bits) = signed.filter(|&bits| bits == picture.bits) {
            // Back to how a number below 0 is written.
            let sign = (1u16 << (bits - 1)).to_le_bytes();
            for v in bytes.chunks_exact_mut(each) {
                v.iter_mut().zip(sign).for_each(|(v, sign)| *v ^= sign);
            }
            (self.stored, self.signed) = (bits, true);
        }
        self.take(picture.size, bytes, each as u32 * 8);
        Ok(())
    }
}

/// Brightness and two differences of colour, of `top` at most each, as red,
/// green and blue.
fn rgb([y, blue, red]: [f32; 3], top: f32) -> [f32; 3] {
    let half = (top + 1.0) / 2.0;
    let (blue, red) = (blue - half, red - half);
    [
        y + 1.402 * red,
        y - 0.344_136 * blue - 0.714_136 * red,
        y + 1.772 * blue,
    ]
}

#[cfg(test)]
mod tests {
    use super::super::trial::{numbers, picture, sample};
    use super::*;

    /// The shades of values of which there is `more` to say.
    fn shades(values: &[i16], more: &[(u32, &str)]) -> Vec<u16> {
        let mut bytes = vec![0; 128];
        bytes.extend(b"DICM");
        let mut add = |id: u32, kind: &[u8], value: &[u8]| {
            bytes.extend(((id >> 16) as u16).to_le_bytes());
            bytes.extend((id as u16).to_le_bytes());
            bytes.extend(kind);
            bytes.extend((value.len() as u16).to_le_bytes());
            bytes.extend(value);
        };
        let columns = values.len() as u16;
        for (id, v) in [(ROWS, 1), (COLUMNS, columns), (ALLOCATED, 16), (SIGNED, 1)] {
            add(id, b"US", &v.to_le_bytes());
        }
        for (id, text) in more {
            add(*id, b"DS", text.as_bytes());
        }
        let values: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        // The first two of the four bytes of its length are never used.
        add(PIXELS, b"OW\0\0", &values);
        let at = bytes.len() - values.len();
        bytes.splice(at..at, [0; 2]);
        numbers(&picture(bytes, "", 0))
    }

    /// The standard has an example with this window: black up to -50, white
    /// above 49, and in between ((x + 0.5) / 99 + 0.5) of white.
    #[test]
    fn the_window_goes_as_the_standard_has_it() {
        let values = [-1000, -50, -49, 0, 49, 50, 1000];
        let window = [(CENTER, "0"), (WIDTH, "100")];
        let want = [0, 0, 662, 33098, 65535, 65535, 65535];
        assert_eq!(shades(&values, &window), want);
        let [center, width] = window;
        let negative = shades(&values, &[center, width, (COLORS, "MONOCHROME1 ")]);
        assert_eq!(negative, want.map(|v| 65535 - v));
        let scaled = [
            (CENTER, "-10\\7"),
            (WIDTH, "200\\9"),
            (SLOPE, "2"),
            (OFFSET, "-10.5"),
        ];
        assert_eq!(shades(&[0], &scaled), [32768]);
        let curved = [center, width, (SHAPE, "SIGMOID ")];
        assert_eq!(shades(&[-1000, 0, 1000], &curved), [0, 32768, 65535]);
        assert_eq!(shades(&[-3, 7, 2], &[]), [0, 65535, 32768]);
    }

    /// Pydicom made it, with runs, a scale for all frames and a window for
    /// each.
    #[test]
    fn frames_are_pages_with_a_window_each() {
        for (page, center, width) in [(0, 300.0, 600.0), (1, 1200.0, 700.0)] {
            let picture = sample("dicom-frames.dcm", page);
            assert_eq!((picture.size, picture.pages), ([40, 30], 2));
            for (i, got) in numbers(&picture).into_iter().enumerate() {
                let (x, y) = (i % 40, i / 40);
                let v = [x * 20 + y / 3, 3000 - x * 20][page] as f64 / 2.0 - 100.0;
                let part: f64 = (v - center + 0.5) / (width - 1.0) + 0.5;
                assert_eq!(got, shade(part.clamp(0.0, 1.0)), "at {x} {y} of {page}");
            }
        }
    }

    /// The list of its colours starts at 4, and is another for each channel.
    #[test]
    fn colors_by_number_are_looked_up() {
        let numbers = numbers(&sample("dicom-palette.dcm", 0));
        for (i, got) in numbers.as_chunks::<3>().0.iter().enumerate() {
            let place = (i % 40 + i / 40 / 4).saturating_sub(4).min(39);
            for (c, &got) in got.iter().enumerate() {
                let want = (place + 40 - c * 9) % 40 * 65535 / 39;
                assert!(want.abs_diff(got.into()) <= 1, "{got} is not {want}");
            }
        }
    }
}
