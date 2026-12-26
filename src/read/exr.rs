//! OpenEXR, the light of films: half or full floats, brighter than white, in
//! parts and layers, each of which is a page.
//!
//! A part lies there in blocks, of some rows or of a tile, each packed on its
//! own. All the channels of a block come out together, and those that make up
//! the page are picked from them.

use super::bytes::Bytes;
use super::{Ask, Error, believable, broken, convert, dwa, inflate, piz};
use crate::color::{self, Named, Source};
use crate::exif::Facts;
use crate::picture::{About, Full, Level, Light, Picture};
use half::f16;
use half::slice::HalfFloatSliceExt;
use rayon::prelude::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01])
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let parts = parts(&bytes).ok_or_else(|| broken("its header can't be made out"))?;
    let looks = looks(&parts);
    let look = looks.get(ask.page).or(looks.first());
    let look = look.ok_or_else(|| broken("it has many colours to a pixel, at different depths"))?;
    let part = look.part;
    if part.packing > 9 {
        return Err(broken("it is packed in a way that isn't known"));
    }
    believable([part.data.w, part.data.h], bytes.len())?;
    // If its blocks were on top of each other, a few bytes could unpack to
    // any number.
    let ([_, high], across) = part.blocks();
    let count = part.data.h.div_ceil(high) * across;
    let blocks = (0..count).filter_map(|i| part.packed(&bytes, i));
    let sizes: Vec<usize> = blocks.map(|(data, _)| data.len()).collect();
    if sizes.iter().sum::<usize>() > bytes.len() {
        return Err(broken("its blocks don't fit into it"));
    }
    let window = part.window();
    let light = if look.chroma {
        part.chroma(&bytes, look, window, ask)?
    } else {
        part.straight(&bytes, look, window, ask)?
    };
    let size = [window.w, window.h];
    let about = About {
        format: "OpenEXR",
        bits: if look.half() { 16 } else { 32 },
        float: true,
        facts: part.facts.clone(),
        xmp: part.xmp.map(<[u8]>::to_vec),
        pages: looks.len(),
        short: sizes.len() < count,
        ..Default::default()
    };
    let full = Full::Light(Level { size, light });
    Ok(Picture::new(size, part.source(), full, about))
}

/// Where pixels are, in a part's own count, which can begin below zero.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Window {
    x: i64,
    y: i64,
    w: usize,
    h: usize,
}

impl Window {
    /// Its first and its last pixel.
    fn new(value: &[u8]) -> Option<Window> {
        let (corners, _) = value.as_chunks::<4>();
        let &[x, y, right, bottom] = corners.first_chunk()?;
        let [x, y, right, bottom] = [x, y, right, bottom].map(|v| i64::from(i32::from_le_bytes(v)));
        let side = |from: i64, to: i64| {
            let size = usize::try_from(to - from + 1).ok()?;
            (1..1 << 24).contains(&size).then_some(size)
        };
        Some(Window {
            x,
            y,
            w: side(x, right)?,
            h: side(y, bottom)?,
        })
    }

    /// What is in both.
    fn and(&self, other: &Window) -> Option<Window> {
        let both = |a: i64, a_size: usize, b: i64, b_size: usize| {
            let from = a.max(b);
            let to = (a + a_size as i64).min(b + b_size as i64);
            (to > from).then(|| (from, (to - from) as usize))
        };
        let (x, w) = both(self.x, self.w, other.x, other.w)?;
        let (y, h) = both(self.y, self.h, other.y, other.h)?;
        Some(Window { x, y, w, h })
    }

    fn rows(&self) -> std::ops::Range<i64> {
        self.y..self.y + self.h as i64
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Whole,
    Half,
    Float,
}

impl Kind {
    /// How many times 16 bits a sample takes.
    pub fn words(self) -> usize {
        if self == Kind::Half { 1 } else { 2 }
    }
}

pub struct Channel<'a> {
    pub name: &'a str,
    pub kind: Kind,
    /// Even steps for the eye, and not light.
    pub even: bool,
    /// There is a sample where these go into a pixel's place without a rest.
    step: [i64; 2],
}

/// How many whole steps there are among `count` places.
fn steps(step: i64, from: i64, count: usize) -> usize {
    ((from + count as i64 - 1).div_euclid(step) - (from - 1).div_euclid(step)) as usize
}

/// A channel's samples in one block.
pub struct Plane<'a> {
    pub channel: &'a Channel<'a>,
    pub width: usize,
    pub height: usize,
}

impl Plane<'_> {
    /// In times 16 bits, one row and all of them.
    pub fn row(&self) -> usize {
        self.width * self.channel.kind.words()
    }

    pub fn size(&self) -> usize {
        self.row() * self.height
    }
}

struct Part<'a> {
    channels: Vec<Channel<'a>>,
    packing: u8,
    data: Window,
    display: Window,
    tile: Option<[usize; 2]>,
    /// With any number of samples to a pixel.
    deep: bool,
    primaries: Option<[[f64; 2]; 4]>,
    icc: Option<&'a [u8]>,
    xmp: Option<&'a [u8]>,
    facts: Facts,
    blocks: usize,
    /// Where its blocks start in the file, if they are there.
    starts: &'a [[u8; 8]],
    /// Its own number, if there are several and each block says it.
    number: Option<usize>,
}

/// Text up to a zero.
fn text<'a>(bytes: &mut Bytes<'a>) -> Option<&'a str> {
    let end = bytes.0.iter().take(256).position(|&b| b == 0)?;
    let text = bytes.take(end)?;
    bytes.take(1)?;
    std::str::from_utf8(text).ok()
}

fn number(bytes: &mut Bytes) -> Option<i32> {
    bytes.array().map(i32::from_le_bytes)
}

fn parts(file: &[u8]) -> Option<Vec<Part<'_>>> {
    let mut rest = Bytes(file.get(4..)?);
    let several = number(&mut rest)? & 0x1000 != 0;
    let mut parts = Vec::new();
    while !several || rest.0.first()? != &0 {
        let mut part = Part::new(&mut rest)?;
        part.number = several.then_some(parts.len());
        parts.push(part);
        if !several {
            break;
        }
    }
    if several {
        rest.take(1)?;
    }
    for part in &mut parts {
        // One alone needn't say how many blocks it has.
        let size = if several {
            part.blocks.checked_mul(8)?
        } else {
            rest.0.len()
        };
        part.starts = rest.take(size)?.as_chunks().0;
    }
    Some(parts)
}

impl<'a> Part<'a> {
    fn new(bytes: &mut Bytes<'a>) -> Option<Part<'a>> {
        let (mut channels, mut packing) = (Vec::new(), None);
        let (mut data, mut display) = (None, None);
        let (mut tile, mut deep, mut blocks) = (None, false, 0);
        let (mut primaries, mut icc, mut xmp) = (None, None, None);
        let mut facts = Facts::default();
        let mut maker = None;
        loop {
            let name = text(bytes)?;
            if name.is_empty() {
                break;
            }
            text(bytes)?;
            let size = number(bytes)?.try_into().ok()?;
            let raw = bytes.take(size)?;
            let mut value = Bytes(raw);
            let said = || {
                let text = std::str::from_utf8(raw).ok()?.trim_matches(['\0', ' ']);
                (!text.is_empty()).then(|| text.to_string())
            };
            match name {
                "channels" => {
                    while value.0.first()? != &0 {
                        channels.push(Channel {
                            name: text(&mut value)?,
                            kind: match number(&mut value)? {
                                0 => Kind::Whole,
                                1 => Kind::Half,
                                2 => Kind::Float,
                                _ => return None,
                            },
                            even: value.take(4)?[0] != 0,
                            step: [number(&mut value)?.into(), number(&mut value)?.into()],
                        });
                    }
                }
                "compression" => packing = value.u8(),
                "dataWindow" => data = Window::new(raw),
                "displayWindow" => display = Window::new(raw),
                "tiles" => tile = Some([number(&mut value)?, number(&mut value)?]),
                "type" => deep = raw.starts_with(b"deep"),
                "chunkCount" => blocks = number(&mut value)?.try_into().ok()?,
                "chromaticities" => {
                    let (numbers, _) = raw.as_chunks::<4>();
                    let numbers: &[_; 8] = numbers.first_chunk()?;
                    let numbers = numbers.map(|v| f64::from(f32::from_le_bytes(v)));
                    primaries = numbers.as_chunks().0.try_into().ok();
                }
                "iccProfile" => icc = Some(raw),
                "xmp" => xmp = Some(raw),
                "cameraMake" => maker = said(),
                "cameraModel" => facts.camera = said(),
                "lensModel" => facts.lens = said(),
                "capDate" => facts.taken = said().map(|date| date.replacen(':', "-", 2)),
                "owner" => facts.author = said(),
                "copyright" | "Copyright" => facts.copyright = said(),
                "software" | "Software" => facts.software = said(),
                _ => {}
            }
        }
        facts.camera = match (maker, facts.camera) {
            (Some(maker), Some(model)) if !model.starts_with(&maker) => {
                Some(format!("{maker} {model}"))
            }
            (maker, model) => model.or(maker),
        };
        let data = data?;
        let tile = match tile {
            Some(sides) => {
                let [w, h] = sides.map(|side| usize::try_from(side).unwrap_or(0));
                if w == 0 || h == 0 {
                    return None;
                }
                Some([w.min(data.w), h.min(data.h)])
            }
            None => None,
        };
        let fine = |c: &Channel| c.step.iter().all(|step| (1..=1 << 24).contains(step));
        if channels.is_empty() || !channels.iter().all(fine) {
            return None;
        }
        Some(Part {
            channels,
            packing: packing?,
            data,
            display: display.unwrap_or(data),
            tile,
            deep,
            primaries,
            icc,
            xmp,
            facts,
            blocks,
            starts: &[],
            number: None,
        })
    }

    fn source(&self) -> Source {
        // Photoshop says it with a profile, which is one for light.
        let photoshop = || {
            let profile = convert::profile(self.icc?, 3)?;
            let light = Source::linear(Named::Srgb);
            let straight = matches!(&profile.kind, color::Kind::Curves(c) if c[0].is_straight());
            straight.then(|| Source {
                kind: light.kind,
                said: light.said,
                ..profile
            })
        };
        // XYZ takes in all colours and has no white of its own. What is white
        // in such a picture is daylight, as in any other.
        if let Some([r, g, b, _]) = self.primaries
            && [r, g, b] == [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]]
        {
            return Source::xyz(Named::Srgb.primaries()[3]);
        }
        self.primaries
            .and_then(Source::light)
            .or_else(photoshop)
            .unwrap_or_else(|| Source::linear(Named::Srgb))
    }

    /// The part of the canvas to show. That is all of it, however much of it
    /// has pixels, unless the two have nothing to do with each other.
    fn window(&self) -> Window {
        let area = |w: &Window| w.w * w.h;
        let most = (area(&self.data) * 16).max(1 << 26);
        if self.display.and(&self.data).is_some() && area(&self.display) <= most {
            self.display
        } else {
            self.data
        }
    }

    /// How large its blocks are, and how many of them are next to each other.
    fn blocks(&self) -> ([usize; 2], usize) {
        match self.tile {
            Some(tile) => (tile, self.data.w.div_ceil(tile[0])),
            None => {
                let rows = [1, 1, 1, 16, 32, 16, 32, 32, 32, 256];
                let rows = rows[usize::from(self.packing.min(9))];
                ([self.data.w, rows], 1)
            }
        }
    }

    /// Unpacks a block, which is the `i`th.
    fn block(&self, file: &[u8], i: usize) -> Result<Block<'_>, Error> {
        let (data, area) = self
            .packed(file, i)
            .ok_or_else(|| broken("it ends early"))?;
        self.unpack(data, area)
    }

    /// The `i`th block as it is in the file, and which pixels it has.
    fn packed<'f>(&self, file: &'f [u8], i: usize) -> Option<(&'f [u8], Window)> {
        let ([w, h], across) = self.blocks();
        let (column, row) = (i % across, i / across);
        let whole = Window {
            x: self.data.x + (column * w) as i64,
            y: self.data.y + (row * h) as i64,
            w,
            h,
        };
        let area = whole.and(&self.data)?;
        let start = u64::from_le_bytes(*self.starts.get(i)?);
        let mut bytes = Bytes(file.get(usize::try_from(start).ok()?..)?);
        if self.number.is_some() {
            number(&mut bytes)?;
        }
        // It says again where it goes.
        let there = match self.tile {
            Some(_) => {
                let place = [column as i32, row as i32, 0, 0];
                place.into_iter().all(|v| number(&mut bytes) == Some(v))
            }
            None => number(&mut bytes).map(i64::from) == Some(area.y),
        };
        let size = number(&mut bytes)?.try_into().ok()?;
        there.then(|| Some((bytes.take(size)?, area)))?
    }

    fn unpack(&self, data: &[u8], area: Window) -> Result<Block<'_>, Error> {
        let plane = |channel| Plane {
            channel,
            width: steps(channel.step[0], area.x, area.w),
            height: steps(channel.step[1], area.y, area.h),
        };
        let planes: Vec<Plane> = self.channels.iter().map(plane).collect();
        let size: usize = planes.iter().map(Plane::size).sum();
        // Nothing but DWA gets a block smaller than to a thousandth, and runs
        // not even to a sixtieth.
        let most = if self.packing == 1 { 32 } else { 1024 };
        if size > 1 << 30 || self.packing < 8 && data.len() < size / most {
            return Err(broken("a block of it is too large"));
        }
        let mut words = vec![0u16; size];
        let mut apart = false;
        let out: &mut [u8] = bytemuck::cast_slice_mut(&mut words);
        if data.len() >= out.len() || self.packing == 0 {
            // What doesn't get any smaller is left as it is.
            let count = data.len().min(out.len());
            out[..count].copy_from_slice(&data[..count]);
        } else if self.packing <= 3 {
            let mut steps = vec![0; out.len()];
            if self.packing == 1 {
                runs(data, &mut steps);
            } else {
                inflate::small(data, &mut steps)?;
            }
            add_up(&mut steps, out);
        } else if self.packing == 5 {
            pxr24(data, &planes, area, &mut words)?;
        } else {
            apart = true;
            let done = match self.packing {
                4 => piz::unpack(data, &planes, &mut words),
                6 | 7 => b44(data, &planes, &mut words),
                _ => dwa::unpack(data, &planes, &mut words),
            };
            done.ok_or_else(|| broken("a block of it is damaged"))?;
        }
        Ok(Block {
            planes,
            area,
            words,
            apart,
        })
    }

    /// Channels that are colours already, each block straight into place.
    fn straight(
        &self,
        file: &[u8],
        look: &Look,
        window: Window,
        ask: &Ask,
    ) -> Result<Vec<Light>, Error> {
        let mut light = convert::dark([window.w, window.h])?;
        let clear = look.channels[3].is_some();
        let seen = self.data.and(&window).unwrap_or(self.data);
        if !clear && seen != window {
            light.par_iter_mut().for_each(|p| p[3] = f16::ONE);
        }
        let ([_, high], across) = self.blocks();
        let bands = self.data.h.div_ceil(high).min(self.starts.len() / across);
        // The rows of the picture that each row of blocks fills.
        let mut rest = &mut light[(seen.y - window.y) as usize * window.w..];
        let mut jobs = Vec::new();
        for band in 0..bands {
            let rows = Window {
                y: self.data.y + (band * high) as i64,
                h: high,
                ..seen
            };
            if let Some(rows) = rows.and(&seen) {
                let (own, after) = std::mem::take(&mut rest).split_at_mut(rows.h * window.w);
                jobs.push((band, rows, own));
                rest = after;
            }
        }
        let any = AtomicBool::new(false);
        jobs.into_par_iter().try_for_each(|(band, rows, own)| {
            for i in band * across..(band + 1) * across {
                ask.go_on()?;
                // What is damaged stays black, as long as not all of it is.
                let Ok(block) = self.block(file, i) else {
                    continue;
                };
                any.store(true, Ordering::Relaxed);
                let Some(area) = block.area.and(&rows) else {
                    continue;
                };
                let mut row = vec![[0.0, 0.0, 0.0, 1.0]; block.area.w];
                let from = (area.x - block.area.x) as usize;
                let to = (area.x - window.x) as usize;
                let whole = [0u16, f16::ONE.to_bits()].map(|v| vec![v; block.area.w]);
                for (y, out) in area.rows().zip(own.chunks_exact_mut(window.w)) {
                    let out = &mut out[to..][..area.w];
                    if look.half() {
                        let row = |c: usize| match look.channels[c] {
                            Some(channel) => block.words(channel, y),
                            None => &whole[c / 3],
                        };
                        let rows = [0, 1, 2, 3].map(|c| row(c).get(from..from + area.w));
                        if let [Some(r), Some(g), Some(b), Some(a)] = rows {
                            halves([r, g, b, a], out);
                        }
                        continue;
                    }
                    for (c, channel) in look.channels.iter().enumerate() {
                        let values = channel.map(|channel| block.row(channel, y));
                        let values = values.into_iter().flatten();
                        row.iter_mut().zip(values).for_each(|(p, v)| p[c] = v);
                    }
                    let row = &mut row[from..][..area.w];
                    row.iter_mut().for_each(|p| p[3] = p[3].clamp(0.0, 1.0));
                    convert::keep(row, out);
                }
            }
            Ok(())
        })?;
        if !any.into_inner() {
            return Err(broken("none of it can be unpacked"));
        }
        // Nothing there at all is no picture, so then it isn't meant.
        if clear && light.par_iter().all(|p| p[3] == f16::ZERO) {
            light.par_iter_mut().for_each(|p| p[3] = f16::ONE);
        }
        Ok(light)
    }

    /// Brightness for every pixel, and how far red and blue are from it for
    /// every fourth.
    fn chroma(
        &self,
        file: &[u8],
        look: &Look,
        window: Window,
        ask: &Ask,
    ) -> Result<Vec<Light>, Error> {
        let (_, across) = self.blocks();
        let bands = self.data.h.div_ceil(self.blocks().0[1]);
        let count = (bands * across).min(self.starts.len());
        let mut fields = Vec::new();
        for channel in look.channels.iter().flatten() {
            fields.push(Field::new(&self.channels[*channel], &self.data));
        }
        let blocks: Vec<Block> = (0..count)
            .into_par_iter()
            .filter_map(|i| {
                let stopped = ask.go_on().is_err();
                (!stopped).then(|| self.block(file, i).ok()).flatten()
            })
            .collect();
        ask.go_on()?;
        if blocks.is_empty() {
            return Err(broken("none of it can be unpacked"));
        }
        for (field, &channel) in fields.iter_mut().zip(look.channels.iter().flatten()) {
            blocks.iter().for_each(|block| field.fill(block, channel));
        }

        let xy = self.primaries.unwrap_or(Named::Srgb.primaries());
        let weights = color::weights(xy).unwrap_or([0.2126, 0.7152, 0.0722]);
        let [red, green, blue] = weights.map(|w| w as f32);
        let full = convert::rows([window.w, window.h], ask, |y, out| {
            let y = window.y + y as i64;
            out.fill([0.0, 0.0, 0.0, if fields.len() > 3 { 0.0 } else { 1.0 }]);
            let row = Window { y, h: 1, ..window };
            let Some(row) = row.and(&self.data) else {
                return Ok(());
            };
            let out = &mut out[(row.x - window.x) as usize..][..row.w];
            let rows: Vec<Vec<f32>> = fields.iter().map(|f| f.row(row)).collect();
            for (x, out) in out.iter_mut().enumerate() {
                let light = rows[1][x];
                let (r, b) = ((rows[0][x] + 1.0) * light, (rows[2][x] + 1.0) * light);
                out[0] = r;
                out[1] = (light - r * red - b * blue) / green;
                out[2] = b;
                if let Some(alpha) = rows.get(3) {
                    out[3] = alpha[x].clamp(0.0, 1.0);
                }
            }
            Ok(())
        })?;
        match full {
            Full::Light(level) => Ok(level.light),
            Full::Coded(..) => unreachable!("rows are made in light"),
        }
    }
}

/// A block's channels, unpacked.
struct Block<'a> {
    planes: Vec<Plane<'a>>,
    area: Window,
    words: Vec<u16>,
    /// Whether each channel lies on its own, or else a row of each in turn.
    apart: bool,
}

impl Block<'_> {
    /// A channel's samples in row `y`, none if it has none there.
    fn words(&self, channel: usize, y: i64) -> &[u16] {
        let above = (y - self.area.y) as usize;
        let own = &self.planes[channel];
        let mut at = 0;
        for (i, plane) in self.planes.iter().enumerate() {
            let step = plane.channel.step[1];
            at += plane.row()
                * match i.cmp(&channel) {
                    std::cmp::Ordering::Less if self.apart => plane.height,
                    std::cmp::Ordering::Less => steps(step, self.area.y, above + 1),
                    std::cmp::Ordering::Greater if self.apart => 0,
                    _ => steps(step, self.area.y, above),
                };
        }
        if y.rem_euclid(own.channel.step[1]) == 0 {
            &self.words[at..at + own.row()]
        } else {
            &[]
        }
    }

    fn row(&self, channel: usize, y: i64) -> impl Iterator<Item = f32> {
        let kind = self.planes[channel].channel.kind;
        let words = self.words(channel, y);
        let mut values = vec![0f32; words.len() / kind.words()];
        if kind == Kind::Half {
            bytemuck::cast_slice::<u16, f16>(words).convert_to_f32_slice(&mut values);
        } else {
            for (value, &[low, high]) in values.iter_mut().zip(words.as_chunks().0) {
                let bits = u32::from(high) << 16 | u32::from(low);
                *value = if kind == Kind::Float {
                    f32::from_bits(bits)
                } else {
                    bits as f32
                };
            }
        }
        values.into_iter()
    }
}

/// Puts half floats next to each other, with nothing left in them that would
/// spread, as `convert::keep` has it.
fn halves([r, g, b, a]: [&[u16]; 4], out: &mut [Light]) {
    const ENDLESS: u16 = 0x7c00;
    let light = |bits: u16| {
        if bits & ENDLESS != ENDLESS {
            bits
        } else if bits & 0x3ff == 0 {
            bits - 1
        } else {
            0
        }
    };
    let alpha = |bits: u16| match bits {
        0..=ENDLESS => bits.min(f16::ONE.to_bits()),
        _ => 0,
    };
    let colors = r.iter().zip(g).zip(b.iter().zip(a));
    for (out, ((&r, &g), (&b, &a))) in out.iter_mut().zip(colors) {
        *out = [light(r), light(g), light(b), alpha(a)].map(f16::from_bits);
    }
}

/// All of a channel, which may have fewer samples than there are pixels.
struct Field {
    /// Which sample is the first.
    first: [i64; 2],
    step: [i64; 2],
    size: [usize; 2],
    values: Vec<f32>,
}

impl Field {
    fn new(channel: &Channel, data: &Window) -> Field {
        let step = channel.step;
        let size = [
            steps(step[0], data.x, data.w),
            steps(step[1], data.y, data.h),
        ];
        let first = |from: i64, step: i64| (from - 1).div_euclid(step) + 1;
        Field {
            first: [first(data.x, step[0]), first(data.y, step[1])],
            step,
            size,
            values: vec![0.0; size[0] * size[1]],
        }
    }

    fn fill(&mut self, block: &Block, channel: usize) {
        let x = (block.area.x - 1).div_euclid(self.step[0]) + 1 - self.first[0];
        for y in block.area.rows() {
            let row = y.div_euclid(self.step[1]) - self.first[1];
            let values = block.row(channel, y);
            let at = row.max(0) as usize * self.size[0] + x as usize;
            let out = self.values.get_mut(at..).unwrap_or_default();
            out.iter_mut().zip(values).for_each(|(out, v)| *out = v);
        }
    }

    /// One row of pixels, what lies between samples worked out from those
    /// around it.
    fn row(&self, row: Window) -> Vec<f32> {
        let [w, h] = self.size;
        if w == 0 || h == 0 {
            return vec![0.0; row.w];
        }
        let down = Between::new(row.y, self.step[1], self.first[1], h);
        let line: Vec<f32> = (0..w)
            .map(|x| down.of(|y| self.values[y * w + x]))
            .collect();
        (0..row.w as i64)
            .map(|x| Between::new(row.x + x, self.step[0], self.first[0], w).of(|x| line[x]))
            .collect()
    }
}

/// The samples a place gets its value from.
enum Between {
    One(usize),
    /// The nearest on either side, and how many there are.
    Many(i64, usize),
}

impl Between {
    fn new(place: i64, step: i64, first: i64, count: usize) -> Between {
        let before = place.div_euclid(step) - first;
        if step == 2 && place.rem_euclid(2) == 1 {
            Between::Many(before, count)
        } else {
            Between::One(before.clamp(0, count as i64 - 1) as usize)
        }
    }

    fn of(&self, sample: impl Fn(usize) -> f32) -> f32 {
        // OpenEXR's own filter: fourteen neighbours, the nearest first.
        const PARTS: [f32; 7] = [
            0.627_123, -0.186_077, 0.087_929, -0.043_159, 0.019_597, -0.007_540, 0.002_128,
        ];
        match *self {
            Between::One(i) => sample(i),
            Between::Many(before, count) => {
                let at = |i: i64| sample(i.clamp(0, count as i64 - 1) as usize);
                let parts = PARTS.iter().zip(0..);
                parts
                    .map(|(part, i)| part * (at(before - i) + at(before + 1 + i)))
                    .sum()
            }
        }
    }
}

/// What makes up a page.
struct Look<'a> {
    part: &'a Part<'a>,
    /// Red, green, blue and alpha, by the channels' numbers.
    channels: [Option<usize>; 4],
    /// Whether the colours are red and blue as they differ from the
    /// brightness, which is in green's place.
    chroma: bool,
}

impl Look<'_> {
    fn half(&self) -> bool {
        let mut kinds = self
            .channels
            .iter()
            .flatten()
            .map(|&c| &self.part.channels[c]);
        kinds.all(|c| c.kind == Kind::Half)
    }
}

/// Every layer with colours of every part. The one that has no name, or that
/// of the finished picture, is the first of its part.
fn looks<'a>(parts: &'a [Part<'a>]) -> Vec<Look<'a>> {
    let mut looks = Vec::new();
    for part in parts.iter().filter(|part| !part.deep) {
        let mut layers: Vec<(&str, [Option<usize>; 8])> = Vec::new();
        for (i, channel) in part.channels.iter().enumerate() {
            let (layer, name) = channel.name.rsplit_once('.').unwrap_or(("", channel.name));
            let place = match name.to_lowercase().as_str() {
                "r" | "red" => 0,
                "g" | "green" => 1,
                "b" | "blue" => 2,
                "a" | "alpha" => 3,
                "y" => 4,
                "ry" => 5,
                "by" => 6,
                "x" => 7,
                _ => continue,
            };
            let at = layers.iter().position(|(name, _)| *name == layer);
            let at = at.unwrap_or_else(|| {
                layers.push((layer, [None; 8]));
                layers.len() - 1
            });
            layers[at].1[place] = Some(i);
        }
        layers.sort_by_key(|(name, _)| {
            let name = name.to_lowercase();
            let finished = ["combined", "beauty", "rgba"].iter();
            !name.is_empty() && !finished.into_iter().any(|end| name.ends_with(end))
        });
        for (_, [r, g, b, a, y, ry, by, x]) in layers {
            let (channels, chroma) = match (r.or(g).or(b), y, ry, by) {
                // One colour alone is no colour.
                (Some(c), ..) if [r, g, b].iter().flatten().count() == 1 => {
                    ([Some(c), Some(c), Some(c), a], false)
                }
                (Some(_), ..) => ([r, g, b, a], false),
                (_, Some(_), Some(_), Some(_)) => ([ry, y, by, a], true),
                // With an x next to it, it is a place or a direction.
                (_, Some(_), ..) if x.is_none() => ([y, y, y, a], false),
                _ => continue,
            };
            looks.push(Look {
                part,
                channels,
                chroma,
            });
        }
    }
    // Without any colours, whatever is first.
    if looks.is_empty()
        && let Some(part) = parts.iter().find(|part| !part.deep)
    {
        looks.push(Look {
            part,
            channels: [Some(0), Some(0), Some(0), None],
            chroma: false,
        });
    }
    looks
}

/// Bytes as they are, how many in the first as a number below zero, or one of
/// them again and again.
pub fn runs(mut from: &[u8], mut out: &mut [u8]) {
    while let [count, rest @ ..] = from
        && !out.is_empty()
    {
        let count = *count as i8;
        let size = count.unsigned_abs() as usize;
        if count < 0 {
            let size = size.min(rest.len()).min(out.len());
            out[..size].copy_from_slice(&rest[..size]);
            (from, out) = (&rest[size..], &mut out[size..]);
        } else {
            let [value, rest @ ..] = rest else { return };
            let size = (size + 1).min(out.len());
            out[..size].fill(*value);
            (from, out) = (rest, &mut out[size..]);
        }
    }
}

/// Undoes what makes bytes easier to pack: each is a step from the one
/// before, and all the even ones come first.
pub fn add_up(steps: &mut [u8], out: &mut [u8]) {
    let mut last = 128u8;
    for step in steps.iter_mut() {
        last = last.wrapping_add(*step).wrapping_sub(128);
        *step = last;
    }
    let (even, odd) = steps.split_at(steps.len().div_ceil(2));
    for ((out, &even), &odd) in out.as_chunks_mut().0.iter_mut().zip(even).zip(odd) {
        *out = [even, odd];
    }
}

/// Steps between neighbours, of which floats have lost the lowest byte.
fn pxr24(data: &[u8], planes: &[Plane], area: Window, mut out: &mut [u16]) -> Result<(), Error> {
    let bytes = |plane: &Plane| match plane.channel.kind {
        Kind::Half => 2,
        Kind::Float => 3,
        Kind::Whole => 4,
    };
    let size = |plane: &Plane| plane.width * plane.height * bytes(plane);
    let mut steps = vec![0; planes.iter().map(size).sum()];
    inflate::small(data, &mut steps)?;
    let mut steps = Bytes(&steps);
    for y in area.rows() {
        for plane in planes {
            if y.rem_euclid(plane.channel.step[1]) != 0 {
                continue;
            }
            let (count, bytes) = (plane.width, bytes(plane));
            // All the highest bytes of the row, then all the next.
            let row = steps.take(count * bytes).unwrap_or_default();
            let (own, after) = out.split_at_mut(plane.row());
            out = after;
            let mut sum = 0u32;
            for (x, out) in own.chunks_exact_mut(plane.channel.kind.words()).enumerate() {
                let step = (0..bytes).fold(0, |step, b| step << 8 | u32::from(row[b * count + x]));
                let step = if bytes == 3 { step << 8 } else { step };
                sum = sum.wrapping_add(step);
                for (i, out) in out.iter_mut().enumerate() {
                    *out = (sum >> (16 * i)) as u16;
                }
            }
        }
    }
    Ok(())
}

/// Squares of four pixels a side, in 14 bytes each: one value, and six bits
/// for each step to the next. In B44A some that are all one value take 3.
fn b44(data: &[u8], planes: &[Plane], mut out: &mut [u16]) -> Option<()> {
    let mut data = Bytes(data);
    for plane in planes {
        let (own, after) = out.split_at_mut(plane.size());
        out = after;
        let row = plane.row();
        if plane.channel.kind != Kind::Half {
            let raw = data.take(own.len() * 2)?;
            bytemuck::cast_slice_mut(own).copy_from_slice(raw);
            continue;
        }
        for y in (0..plane.height).step_by(4) {
            for x in (0..row).step_by(4) {
                let flat = *data.0.get(2)? >= 13 << 2;
                let square = square(data.take(if flat { 3 } else { 14 })?);
                for (row, values) in own[y * row..]
                    .chunks_mut(row)
                    .zip(square.as_chunks::<4>().0)
                {
                    let count = 4.min(row.len() - x);
                    row[x..][..count].copy_from_slice(&values[..count]);
                }
            }
        }
        if plane.channel.even {
            for v in own {
                let value = 8.0 * f16::from_bits(*v).to_f32().ln();
                *v = f16::from_f32(if value.is_finite() { value } else { 0.0 }).to_bits();
            }
        }
    }
    Some(())
}

fn square(bytes: &[u8]) -> [u16; 16] {
    let mut whole = [0; 16];
    whole[..bytes.len()].copy_from_slice(bytes);
    let bits = u128::from_be_bytes(whole);
    let mut out = [(bits >> 112) as u16; 16];
    if bytes.len() > 3 {
        let shift = bits >> 106 & 63;
        // Down the first column, and then along the rows a column at a time.
        let order = [4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15];
        for (i, to) in order.into_iter().enumerate() {
            let step = (bits >> (100 - 6 * i) & 63) as u16;
            let from = out[to - if i < 3 { 4 } else { 1 }];
            out[to] = from.wrapping_add(step << shift).wrapping_sub(32 << shift);
        }
    }
    // The order of the numbers is that of the values.
    out.map(|v| if v & 0x8000 != 0 { v & 0x7fff } else { !v })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn opened(name: &str, page: usize) -> Picture {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        let ask = Ask {
            page,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        read(Arc::new(std::fs::read(folder.join(name)).unwrap()), &ask).unwrap()
    }

    fn row(picture: &Picture, y: usize) -> Vec<[f32; 4]> {
        let mut row = vec![[0f32; 4]; picture.size[0]];
        picture.row(0, y, &mut row);
        row
    }

    /// What the OpenEXR library made the samples from.
    fn made(x: i64, y: i64) -> [f32; 4] {
        let light = (x.div_euclid(4) + y.div_euclid(4)).rem_euclid(2) == 0;
        let (r, g) = (x as f32 / 16.0, y as f32 / 16.0);
        [
            r,
            g,
            if light { 4.0 } else { 0.25 },
            if x < 4 { 0.5 } else { 1.0 },
        ]
    }

    #[test]
    fn however_it_is_packed_the_picture_is_the_same() {
        let near = |a: f32, b: f32, part: f32| (a - b).abs() <= part * b.abs().max(1.0);
        // Each page is the picture as often as its number says. DWA alone
        // loses some of it.
        for (name, page, clear, lost) in [
            ("exr-pxr24-tiles.exr", 0, true, 0.0),
            ("exr-zip-parts.exr", 0, false, 0.0),
            ("exr-zip-parts.exr", 1, false, 0.0),
            ("exr-dwaa-layers.exr", 0, true, 0.03),
            ("exr-dwaa-layers.exr", 1, false, 0.03),
        ] {
            let picture = opened(name, page);
            assert_eq!(picture.size, [37, 35]);
            for y in 0..35 {
                for (x, got) in row(&picture, y).into_iter().enumerate() {
                    let want = made(x as i64, y as i64);
                    let colors = (0..3).all(|c| near(got[c], want[c] * (page + 1) as f32, lost));
                    let alpha = got[3] == if clear { want[3] } else { 1.0 };
                    assert!(
                        colors && alpha,
                        "{name} {page}, {x} {y}: {got:?} for {want:?}"
                    );
                }
            }
        }
        assert_eq!(opened("exr-zip-parts.exr", 0).pages, 2);
        let wide = opened("exr-pxr24-tiles.exr", 0);
        assert_eq!(
            (&wide.source.name[..], wide.bits),
            ("Display P3 linear", 32)
        );
    }

    #[test]
    fn the_canvas_is_shown_with_what_there_is_of_it() {
        // The pixels go from 3 before its left edge to 6 before its right.
        let picture = opened("exr-piz-windows.exr", 0);
        assert_eq!(picture.size, [40, 30]);
        for y in [0, 29] {
            let row = row(&picture, y);
            assert_eq!(row[0], made(0, y as i64));
            assert_eq!(row[33], made(33, y as i64));
            assert_eq!(row[34], [0.0; 4]);
        }
    }

    #[test]
    fn colours_come_back_from_a_quarter_of_the_samples() {
        let picture = opened("exr-zip-chroma.exr", 0);
        for y in 0..36 {
            for (x, got) in row(&picture, y).into_iter().enumerate() {
                let light = 0.25 + x as f32 / 32.0;
                let (r, b) = (1.25 * light, 0.5 * light);
                let g = (light - 0.2126 * r - 0.0722 * b) / 0.7152;
                for (got, want) in got.into_iter().zip([r, g, b, 1.0]) {
                    assert!((got - want).abs() < 2e-3, "{x} {y}: {got} for {want}");
                }
            }
        }
    }

    #[test]
    fn what_would_spread_is_tamed() {
        let mut out = [[f16::ZERO; 4]; 4];
        let bits = [0x7c00, 0xfc00, 0x7e00, 0x3c00];
        halves(
            [&bits, &bits, &bits, &[0x3c01, 0x8001, 0x7e00, 0x3800]],
            &mut out,
        );
        assert_eq!(out.map(|p| p[0].to_f32()), [65504.0, -65504.0, 0.0, 1.0]);
        assert_eq!(out.map(|p| p[3].to_f32()), [1.0, 0.0, 0.0, 0.5]);
    }

    #[test]
    fn squares_of_one_value_and_with_steps_unpack() {
        // The numbers count up from the lowest half float, and half is 1.0.
        let one = (0x3c00u16 | 0x8000).to_be_bytes();
        assert_eq!(square(&[one[0], one[1], 0xfc]), [0x3c00; 16]);
        // Each step is 32 less than it says, times two to the shift: here 1.
        let steps = (0..15).fold(1u128, |bits, _| bits << 6 | 33);
        let bits = u128::from(u16::from_be_bytes(one)) << 96 | steps;
        let got = square(&bits.to_be_bytes()[2..]);
        let want: Vec<u16> = (0..16).map(|i| 0x3c00 + 2 * (i / 4 + i % 4)).collect();
        assert_eq!(got[..], want[..]);
    }
}
