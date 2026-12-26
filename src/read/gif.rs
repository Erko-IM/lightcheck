//! GIF, still and moving, taken the way browsers take it: the background
//! colour is no colour at all, and what comes before any damage is shown.

use super::film::{After, Film, Place};
use super::{Ask, Error, broken, convert};
use crate::color::Source;
use crate::picture::{About, Picture, Sample};
use rayon::prelude::*;
use std::sync::Arc;
use std::time::Duration;
use weezl::{BitOrder, LzwStatus, decode::Decoder};

/// Pixels that are unpacked at once.
const MOST: usize = 1 << 28;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    pictures(&bytes, usize::MAX, ask)
}

/// The first frame, where there are many more to wait for.
pub fn early(bytes: &[u8], ask: &Ask) -> Option<Picture> {
    let many = File::new(bytes)?.frames.len() >= 10;
    many.then(|| pictures(bytes, 1, ask).ok())?
}

/// The picture, and as many as `most` frames if it moves.
fn pictures(bytes: &[u8], most: usize, ask: &Ask) -> Result<Picture, Error> {
    let file = File::new(bytes).ok_or_else(|| broken("it ends early"))?;
    let first = file
        .frames
        .first()
        .ok_or_else(|| broken("there is no picture in it"))?;
    // Some say a size their first frame doesn't fit into.
    let size = [0, 1].map(|i| file.size[i].max(first.place.at[i] + first.place.size[i]));
    // No code stands for more than 4096 pixels.
    if size[0] * size[1] > (bytes.len() << 12).min(MOST) {
        return Err(broken(format!(
            "it says it is {} by {} pixels",
            size[0], size[1]
        )));
    }
    let source = file.icc.as_deref();
    let source = source.and_then(|icc| convert::profile(icc, 3));
    let source = source.unwrap_or_else(|| Source::assumed(ask.untagged));
    let mut film = Film::new(size, source, Sample::U8, 3, ask)?;
    let mut about = About {
        format: "GIF",
        short: file.short,
        plays: file.plays,
        xmp: file.xmp.clone(),
        ..Default::default()
    };
    let mut left = &file.frames[..file.frames.len().min(most)];
    while !left.is_empty() {
        // As many at once as don't unpack to much together.
        let mut room = MOST;
        let fits = |frame: &&Frame| {
            let fits = frame.most() <= room;
            room = room.saturating_sub(frame.most());
            fits
        };
        let count = left.iter().take(rayon::current_num_threads() * 2);
        let (some, after) = left.split_at(count.take_while(fits).count().max(1));
        left = after;
        let parts: Vec<Vec<u8>> = some.par_iter().map(Frame::pixels).collect();
        for (frame, pixels) in some.iter().zip(parts) {
            let colors = frame.colors(file.palette);
            let [w, h] = frame.place.size;
            // What reaches past the edge isn't seen.
            let at = [0, 1].map(|i| frame.place.at[i].min(size[i]));
            let place = Place {
                at,
                size: [0, 1].map(|i| frame.place.size[i].min(size[i] - at[i])),
                ..frame.place
            };
            let lay = |y: usize, row: &mut [u8]| {
                let y = if frame.laced { laced(y, h) } else { y };
                let from = pixels.get(y * w..).unwrap_or_default();
                for (to, &pixel) in row.as_chunks_mut().0.iter_mut().zip(from) {
                    let color = colors[usize::from(pixel)];
                    if color[3] > 0 {
                        *to = color;
                    }
                }
            };
            if !film.add(&place, std::mem::take(&mut about), lay)? {
                return film.done();
            }
        }
    }
    film.done()
}

/// Where row `y` of an interlaced frame is among its rows as stored: every
/// eighth first, then those halfway between, and so on.
fn laced(y: usize, h: usize) -> usize {
    match y % 8 {
        0 => y / 8,
        4 => h.div_ceil(8) + y / 8,
        2 | 6 => h.div_ceil(4) + y / 4,
        _ => h.div_ceil(2) + y / 2,
    }
}

#[derive(Default)]
struct File<'a> {
    size: [usize; 2],
    palette: Option<&'a [u8]>,
    icc: Option<Vec<u8>>,
    xmp: Option<Vec<u8>>,
    frames: Vec<Frame<'a>>,
    /// How often it plays, 0 being for ever.
    plays: u32,
    /// Whether it ends in the middle of something.
    short: bool,
}

struct Frame<'a> {
    place: Place,
    palette: Option<&'a [u8]>,
    /// The value that stands for what is there already.
    clear: Option<u8>,
    laced: bool,
    /// Of the shortest code.
    bits: u8,
    blocks: &'a [u8],
}

/// What is left of a file, and whether it was over before the blocks last
/// read were.
struct Rest<'a>(&'a [u8], bool);

impl<'a> Rest<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (some, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(some)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    /// The colours that follow flags which say there are some.
    fn palette(&mut self, flags: u8) -> Option<&'a [u8]> {
        if flags & 0x80 == 0 {
            return None;
        }
        self.take(3 << ((flags & 7) + 1))
    }

    /// Blocks with their length in front, up to one of none.
    fn blocks(&mut self) -> &'a [u8] {
        let all = self.0;
        self.1 = true;
        while let Some(size) = self.byte() {
            if size == 0 {
                self.1 = false;
                break;
            }
            let size = usize::from(size).min(self.0.len());
            self.0 = &self.0[size..];
        }
        &all[..all.len() - self.0.len()]
    }
}

/// What is in blocks, without the lengths.
fn joined(blocks: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(blocks.len());
    let mut rest = blocks;
    while let [size, after @ ..] = rest {
        let (some, after) = after.split_at(usize::from(*size).min(after.len()));
        out.extend_from_slice(some);
        rest = after;
    }
    out
}

impl<'a> File<'a> {
    fn new(bytes: &'a [u8]) -> Option<File<'a>> {
        let mut rest = Rest(bytes.get(6..)?, false);
        let &[a, b, c, d, flags, _, _] = rest.take(7)?.first_chunk()?;
        let mut file = File {
            size: [[a, b], [c, d]].map(|v| u16::from_le_bytes(v).into()),
            palette: rest.palette(flags),
            plays: 1,
            ..Default::default()
        };
        // What an extension says about the next frame: how it goes, how long
        // it stays, and which value is clear.
        let mut next = [0; 4];
        while let Some(kind) = rest.byte() {
            match kind {
                b'!' => {
                    let Some(label) = rest.byte() else {
                        file.short = true;
                        break;
                    };
                    let blocks = rest.blocks();
                    file.short = rest.1;
                    match label {
                        0xf9 => next = *joined(blocks).first_chunk().unwrap_or(&next),
                        0xff => file.application(blocks),
                        _ => {}
                    }
                }
                b',' => {
                    let Some(frame) = Frame::new(&mut rest, next) else {
                        file.short = true;
                        break;
                    };
                    // Some leave out the 0 after the last block.
                    let [w, h] = frame.place.size;
                    file.short = rest.1 && frame.pixels().len() < w * h;
                    file.frames.push(frame);
                    next = [0; 4];
                }
                0 => {}
                _ => break,
            }
        }
        Some(file)
    }

    fn application(&mut self, blocks: &[u8]) {
        let Some((head, body)) = blocks.split_first_chunk::<12>() else {
            return;
        };
        match &head[1..] {
            b"ICCRGBG1012" => self.icc = Some(joined(body)),
            // How often it plays again after the first time.
            b"NETSCAPE2.0" | b"ANIMEXTS1.0" => {
                if let &[3, 1, low, high, ..] = body {
                    self.plays = match u16::from_le_bytes([low, high]) {
                        0 => 0,
                        again => u32::from(again) + 1,
                    };
                }
            }
            // It isn't in blocks, but ends in bytes that lead whoever takes
            // it to be out again.
            b"XMP DataXMP" => {
                let size = body.len().saturating_sub(258);
                self.xmp = (size > 0).then(|| body[..size].to_vec());
            }
            _ => {}
        }
    }
}

impl<'a> Frame<'a> {
    fn new(rest: &mut Rest<'a>, [how, low, high, clear]: [u8; 4]) -> Option<Frame<'a>> {
        let head: &[u8; 9] = rest.take(9)?.first_chunk()?;
        let number = |i: usize| usize::from(u16::from_le_bytes([head[i], head[i + 1]]));
        let flags = head[8];
        let palette = rest.palette(flags);
        let hundredths = u16::from_le_bytes([low, high]);
        Some(Frame {
            place: Place {
                at: [number(0), number(2)],
                size: [number(4), number(6)],
                stays: Duration::from_millis(u64::from(hundredths) * 10),
                after: match how >> 2 & 7 {
                    2 => After::Clears,
                    3 | 4 => After::Returns,
                    _ => After::Stays,
                },
            },
            palette,
            clear: (how & 1 == 1).then_some(clear),
            laced: flags & 0x40 != 0,
            bits: rest.byte()?,
            blocks: rest.blocks(),
        })
    }

    /// How many pixels it can have, as no code stands for more than 4096.
    fn most(&self) -> usize {
        let [w, h] = self.place.size;
        (w * h).min(self.blocks.len() << 12).min(MOST)
    }

    /// As many of its pixels as there are.
    fn pixels(&self) -> Vec<u8> {
        if !(1..=11).contains(&self.bits) {
            return Vec::new();
        }
        let packed = joined(self.blocks);
        let mut out = vec![0; self.most()];
        let mut decoder = Decoder::new(BitOrder::Lsb, self.bits);
        let (mut from, mut to) = (0, 0);
        loop {
            let done = decoder.decode_bytes(&packed[from..], &mut out[to..]);
            from += done.consumed_in;
            to += done.consumed_out;
            match done.status {
                Ok(LzwStatus::Ok) if done.consumed_in + done.consumed_out > 0 => {}
                _ => break,
            }
        }
        out.truncate(to);
        out
    }

    /// What each value stands for. One there is no colour for is clear.
    fn colors(&self, common: Option<&[u8]>) -> [[u8; 4]; 256] {
        let mut all = [[0; 4]; 256];
        match self.palette.or(common) {
            Some(palette) => {
                for (to, &[r, g, b]) in all.iter_mut().zip(palette.as_chunks().0) {
                    *to = [r, g, b, 255];
                }
            }
            None => {
                for (i, to) in all.iter_mut().enumerate() {
                    *to = [i as u8, i as u8, i as u8, 255];
                }
            }
        }
        if let Some(clear) = self.clear {
            all[usize::from(clear)] = [0; 4];
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;
    use crate::picture::Full;
    use std::sync::atomic::AtomicBool;

    fn open(file: &[u8]) -> Result<Picture, Error> {
        let stop = AtomicBool::new(false);
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &stop,
        };
        read(Arc::new(file.to_vec()), &ask)
    }

    /// Each frame's greens, and 0 where it is clear.
    fn greens(picture: &Picture) -> Vec<Vec<u8>> {
        let frames = (0..picture.frames()).map(|i| {
            let Full::Coded(coded, _) = picture.frame(i).full() else {
                panic!("held as light")
            };
            let rows = (0..picture.size[1]).flat_map(|y| coded.raw(0, y, picture.size[0]));
            let bytes: Vec<u8> = rows.copied().collect();
            let green = |p: &[u8]| if p.get(3) == Some(&0) { 0 } else { p[1] };
            bytes.chunks_exact(coded.channels).map(green).collect()
        });
        frames.collect()
    }

    /// Four colours, whose greens are 10 to 13.
    fn head(size: [u8; 2]) -> Vec<u8> {
        let mut file = b"GIF89a".to_vec();
        file.extend([size[0], 0, size[1], 0, 0x81, 0, 0]);
        file.extend((0..4).flat_map(|i| [1, 10 + i, 200]));
        file
    }

    fn frame(control: [u8; 4], place: [u8; 4], laced: bool, pixels: &[u8]) -> Vec<u8> {
        let mut out = vec![b'!', 0xf9, 4];
        out.extend(control);
        out.extend([0, b',']);
        out.extend(place.iter().flat_map(|&v| [v, 0]));
        out.extend([u8::from(laced) << 6, 2]);
        let packed = weezl::encode::Encoder::new(BitOrder::Lsb, 2)
            .encode(pixels)
            .unwrap();
        out.push(packed.len() as u8);
        out.extend(packed);
        out.push(0);
        out
    }

    #[test]
    fn frames_go_the_way_they_say() {
        let file = [
            head([3, 1]),
            // Stays.
            frame([4, 5, 0, 0], [0, 0, 3, 1], false, &[1, 2, 3]),
            // Lets the first through and is gone after it.
            frame([13, 0, 0, 0], [0, 0, 2, 1], false, &[0, 3]),
            // Leaves a hole.
            frame([8, 9, 0, 0], [1, 0, 1, 1], false, &[0]),
            // Half of it past the edge.
            frame([0, 9, 0, 0], [2, 0, 2, 1], false, &[1, 1]),
        ];
        let picture = open(&file.concat()).unwrap();
        let want = [[11, 12, 13], [11, 13, 13], [11, 10, 13], [11, 0, 11]];
        assert_eq!(greens(&picture), want);
        assert_eq!(picture.stays, Duration::from_millis(50));
        assert_eq!(picture.next[0].stays, Duration::from_millis(100));
    }

    #[test]
    fn interlaced_rows_find_their_places() {
        for h in 1..40u8 {
            let mut order: Vec<u8> = (0..h).step_by(8).collect();
            order.extend((4..h).step_by(8));
            order.extend((2..h).step_by(4));
            order.extend((1..h).step_by(2));
            let pixels: Vec<u8> = order.iter().map(|y| y % 4).collect();
            let file = [head([1, h]), frame([0; 4], [0, 0, 1, h], true, &pixels)];
            let want: Vec<u8> = (0..h).map(|y| 10 + y % 4).collect();
            assert_eq!(greens(&open(&file.concat()).unwrap()), [want]);
        }
    }

    #[test]
    fn a_profile_for_ink_says_nothing_about_its_colours() {
        let ink = include_bytes!("../../testdata/tables/ink-16.icc");
        let mut said = b"!\xff\x0bICCRGBG1012".to_vec();
        for block in ink.chunks(255) {
            said.push(block.len() as u8);
            said.extend(block);
        }
        said.push(0);
        let file = [head([1, 1]), said, frame([0; 4], [0, 0, 1, 1], false, &[2])];
        let picture = open(&file.concat()).unwrap();
        assert_eq!(picture.source.name, "sRGB");
        assert_eq!(greens(&picture), [[12]]);
    }

    #[test]
    fn a_cut_off_file_shows_what_there_is() {
        let pixels: Vec<u8> = (0..40 * 40).map(|i| (i / 7 % 4) as u8).collect();
        let file = [
            head([40, 40]),
            frame([0; 4], [0, 0, 40, 20], false, &pixels[..800]),
        ];
        let file = file.concat();
        let picture = greens(&open(&file[..file.len() - 40]).unwrap());
        let there = picture[0].iter().take_while(|&&green| green > 0).count();
        assert!((400..800).contains(&there), "{there}");
        assert!((0..there).all(|i| picture[0][i] == 10 + pixels[i]));
        assert!(open(&file[..20]).is_err());
    }
}
