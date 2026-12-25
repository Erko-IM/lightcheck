//! WebP, still or moving, with the very pixels libwebp makes of it. A moving
//! one's frames hold only what changes, so they are decoded all at once and
//! then put together one after the other.

use super::convert::{Space, profile};
use super::{Ask, Error, believable, broken, room};
use crate::exif;
use crate::picture::{About, Alpha, Coded, FRAMES, Picture, Sample};
use rayon::prelude::*;
use std::sync::Arc;
use std::time::Duration;
use webp::api::decode::{
    ColorMode, Config, Features, IncrementalDecoder, Output, Status, decode_into,
};

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    pictures(&bytes, usize::MAX, ask)
}

/// The first frame, where there are many more to wait for.
pub fn early(bytes: &[u8], ask: &Ask) -> Option<Picture> {
    let frames = chunks(bytes).filter(|(name, _)| name == b"ANMF").count();
    if frames < 10 {
        return None;
    }
    pictures(bytes, 1, ask).ok()
}

/// The picture, and as many as `most` frames if it moves.
fn pictures(bytes: &[u8], most: usize, ask: &Ask) -> Result<Picture, Error> {
    let what = Features::parse(bytes).map_err(broken)?;
    let size = [what.width as usize, what.height as usize];
    if what.has_animation {
        believable(size, bytes.len())?;
    }
    let chunk = |wanted: &[u8]| {
        let found = chunks(bytes).find(|(name, _)| *name == wanted);
        found.map(|(_, data)| data)
    };
    // Some programs put in front of the Exif what JPEG has there.
    let exif = chunk(b"EXIF").map(|e| e.strip_prefix(b"Exif\0\0").unwrap_or(e).to_vec());
    let ask = &ask.told(exif.as_deref());
    let own = chunk(b"ICCP").and_then(|icc| profile(icc, 3));
    let space = Space::new(own, 3, 8, ask.untagged)?;
    let make = |coded: Coded, about: About| {
        let about = About {
            format: "WebP",
            ..about
        };
        space.picture(size, coded, about, ask)
    };
    let (facts, turn) = exif.as_deref().map(exif::read).unwrap_or_default();
    let about = About {
        turn,
        facts,
        exif,
        xmp: chunk(b"XMP ").map(<[u8]>::to_vec),
        plays: match chunk(b"ANIM") {
            Some(&[_, _, _, _, low, high, ..]) => u16::from_le_bytes([low, high]).into(),
            _ => 0,
        },
        ..About::default()
    };
    if !what.has_animation {
        let (pixels, alpha) = if what.has_alpha {
            (decoded(bytes, size, ColorMode::Rgba, ask)?, Alpha::Straight)
        } else {
            (decoded(bytes, size, ColorMode::Rgb, ask)?, Alpha::None)
        };
        let coded = Coded::packed(pixels, size[0], Sample::U8, 3, alpha);
        return make(coded, about);
    }
    let mut first: Option<Picture> = None;
    let (mut weight, mut cut) = (0, false);
    let mut about = Some(about);
    moving(bytes, size, most, ask, |coded, stays| {
        if weight >= FRAMES {
            cut = true;
            return Ok(false);
        }
        let about = About {
            turn,
            stays,
            ..about.take().unwrap_or_default()
        };
        let picture = make(coded, about)?;
        weight += picture.weight();
        match &mut first {
            None => first = Some(picture),
            Some(first) => first.next.push(picture),
        }
        Ok(true)
    })?;
    let mut first = first.ok_or_else(|| broken("it has no frames"))?;
    first.cut = cut;
    // It says in front how long it is.
    let size = bytes[4..8]
        .iter()
        .rev()
        .fold(0, |size, &b| size << 8 | usize::from(b));
    first.short = bytes.len() < size;
    Ok(first)
}

/// The pieces of a file after its first twelve bytes, as far as they are
/// whole: four letters that say what is in it, and that.
fn chunks(bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut left = bytes.get(12..).unwrap_or_default();
    std::iter::from_fn(move || {
        let (head, rest) = left.split_at_checked(8)?;
        let (name, size) = head.split_at(4);
        let size = u32::from_le_bytes(size.try_into().ok()?) as usize;
        let data = rest.get(..size)?;
        left = rest.get(size + size % 2..).unwrap_or_default();
        Some((name, data))
    })
}

/// How wide a piece of a TIFF is, and its pixels of 3 or 4 samples.
pub fn samples(bytes: &[u8], channels: usize) -> Result<(usize, Vec<u8>), Error> {
    let what = Features::parse(bytes).map_err(broken)?;
    let [w, h] = [what.width as usize, what.height as usize];
    let mode = if channels == 4 {
        ColorMode::Rgba
    } else {
        ColorMode::Rgb
    };
    let mut pixels = room(w, h, channels)?;
    let output = Output::Rows {
        data: &mut pixels,
        stride: w * channels,
    };
    decode_into(bytes, &Config::new(mode), output).map_err(broken)?;
    Ok((w, pixels))
}

/// The pixels of a still picture or of one frame.
fn decoded(data: &[u8], [w, h]: [usize; 2], mode: ColorMode, ask: &Ask) -> Result<Vec<u8>, Error> {
    const STEP: usize = 1 << 20;
    let channels = if mode == ColorMode::Rgba { 4 } else { 3 };
    let mut pixels = room(w, h, channels)?;
    let config = Config::new(mode).multithreaded(w * h > 4 << 20);
    let output = Output::Rows {
        data: &mut pixels,
        stride: w * channels,
    };
    let mut decoder = IncrementalDecoder::with_output(&config, output).map_err(broken)?;
    // In steps, so that one no longer wanted is soon let go.
    for start in (0..data.len()).step_by(STEP) {
        ask.go_on()?;
        let so_far = &data[..data.len().min(start + STEP)];
        if decoder.update(so_far).map_err(broken)? == Status::Complete {
            drop(decoder);
            return Ok(pixels);
        }
    }
    Err(broken("it ends too soon"))
}

/// What one frame does to the picture.
struct Frame<'a> {
    at: [usize; 2],
    size: [usize; 2],
    stays: Duration,
    /// Goes over what is there, not in its place.
    over: bool,
    /// Its part is empty again before the next.
    wiped: bool,
    data: &'a [u8],
}

impl Frame<'_> {
    fn new(chunk: &[u8]) -> Option<Frame<'_>> {
        let (head, data) = chunk.split_at_checked(16)?;
        let number = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], 0]) as usize;
        let delay = number(12) as u64;
        Some(Frame {
            at: [number(0) * 2, number(3) * 2],
            size: [number(6) + 1, number(9) + 1],
            // No pause to speak of is a mistake, and browsers make it this.
            stays: Duration::from_millis(if delay > 10 { delay } else { 100 }),
            over: head[15] & 2 == 0,
            wiped: head[15] & 1 != 0,
            data,
        })
    }

    fn pixels(&self, canvas: [usize; 2], ask: &Ask) -> Result<Vec<u8>, Error> {
        let what = Features::parse(self.data).map_err(broken)?;
        let fits = (0..2).all(|i| self.at[i] + self.size[i] <= canvas[i]);
        if !fits || [what.width as usize, what.height as usize] != self.size {
            return Err(broken("a frame doesn't fit"));
        }
        decoded(self.data, self.size, ColorMode::Rgba, ask)
    }

    /// Its rows of a canvas so wide.
    fn rows<'c>(&self, canvas: &'c mut [u8], width: usize) -> impl Iterator<Item = &'c mut [u8]> {
        let (left, row) = (self.at[0] * 4, self.size[0] * 4);
        canvas
            .chunks_exact_mut(width * 4)
            .skip(self.at[1])
            .take(self.size[1])
            .map(move |all| &mut all[left..left + row])
    }
}

/// Every frame as it is seen, in turn, until `take` wants no more. A broken
/// one after the first ends it.
fn moving(
    bytes: &[u8],
    size: [usize; 2],
    most: usize,
    ask: &Ask,
    mut take: impl FnMut(Coded, Duration) -> Result<bool, Error>,
) -> Result<(), Error> {
    // No frame is larger than this, and nobody makes a canvas that is.
    if size[0].max(size[1]) > 16384 {
        return Err(broken("it is too large to move"));
    }
    let frames: Vec<Frame> = chunks(bytes)
        .filter(|(name, _)| name == b"ANMF")
        .filter_map(|(_, data)| Frame::new(data))
        .take(most)
        .collect();
    // It starts out empty: the background colour a file can name is one
    // browsers leave out.
    let mut canvas = room(size[0], size[1], 4)?;
    let together = ((256 << 20) / canvas.len()).clamp(1, rayon::current_num_threads() * 2);
    let mut taken = 0;
    for some in frames.chunks(together) {
        let decoded: Vec<_> = some.par_iter().map(|f| f.pixels(size, ask)).collect();
        for (frame, pixels) in some.iter().zip(decoded) {
            let pixels = match pixels {
                Ok(pixels) => pixels,
                Err(Error::Broken(_)) if taken > 0 => return Ok(()),
                Err(e) => return Err(e),
            };
            let from = pixels.chunks_exact(frame.size[0] * 4);
            for (to, from) in frame.rows(&mut canvas, size[0]).zip(from) {
                if !frame.over {
                    to.copy_from_slice(from);
                    continue;
                }
                let pixels = to.as_chunks_mut().0.iter_mut().zip(from.as_chunks().0);
                for (to, from) in pixels {
                    *to = over(*from, *to);
                }
            }
            if !take(packed(&canvas, size[0]), frame.stays)? {
                return Ok(());
            }
            taken += 1;
            if frame.wiped {
                for row in frame.rows(&mut canvas, size[0]) {
                    row.fill(0);
                }
            }
        }
    }
    Ok(())
}

/// One pixel over another, rounded as libwebp does.
fn over(new: [u8; 4], old: [u8; 4]) -> [u8; 4] {
    if new[3] == 255 || old[3] == 0 {
        return new;
    }
    if new[3] == 0 {
        return old;
    }
    let above = u32::from(new[3]);
    let below = (u32::from(old[3]) * (256 - above)) >> 8;
    let all = above + below;
    let part = (1 << 24) / all;
    let mix = |c: usize| {
        let sum = u32::from(new[c]) * above + u32::from(old[c]) * below;
        ((sum * part) >> 24) as u8
    };
    [mix(0), mix(1), mix(2), all as u8]
}

/// A copy of a canvas, without its alpha if nothing is see-through.
fn packed(canvas: &[u8], width: usize) -> Coded {
    let (pixels, _) = canvas.as_chunks::<4>();
    if pixels.iter().any(|p| p[3] < 255) {
        return Coded::packed(canvas.to_vec(), width, Sample::U8, 3, Alpha::Straight);
    }
    let rgb = pixels.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    Coded::packed(rgb, width, Sample::U8, 3, Alpha::None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{Named, Said};
    use crate::picture::Full;
    use std::sync::atomic::AtomicBool;
    use webp::api::decode::{AnimationDecoder, AnimationOptions};

    fn sample(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    fn picture(bytes: &[u8]) -> Picture {
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        read(Arc::new(bytes.to_vec()), &ask).unwrap()
    }

    fn values(picture: &Picture) -> (&[u8], Alpha) {
        let Full::Coded(coded, _) = picture.full() else {
            panic!("WebP has a curve for each colour")
        };
        (&coded.bytes, coded.alpha)
    }

    #[test]
    fn colours_details_and_turn_come_along() {
        let picture = picture(&sample("webp-lossy.webp"));
        assert_eq!((picture.size, picture.upright()), ([40, 30], [30, 40]));
        assert!(matches!(picture.source.said, Said::Icc(_)));
        assert_eq!(picture.source.name, "Display P3");
        assert_eq!(values(&picture).1, Alpha::Straight);
        assert!(picture.exif.unwrap().starts_with(b"MM"));
        assert!(picture.xmp.unwrap().starts_with(b"<x:xmpmeta"));
    }

    /// The crate has its own way of putting frames together, one at a time.
    #[test]
    fn frames_are_what_libwebp_makes_of_them() {
        let bytes = sample("webp-moving.webp");
        let picture = picture(&bytes);
        assert_eq!((picture.size, picture.frames()), ([32, 24], 6));
        let mut whole = AnimationDecoder::new(&bytes, AnimationOptions::default()).unwrap();
        let mut end = 0;
        for i in 0..6 {
            let frame = whole.next_frame().unwrap().unwrap();
            let (got, alpha) = values(picture.frame(i));
            let got: Vec<[u8; 4]> = match alpha {
                Alpha::None => got.chunks(3).map(|p| [p[0], p[1], p[2], 255]).collect(),
                _ => got.as_chunks().0.to_vec(),
            };
            for (got, want) in got.iter().zip(frame.canvas.as_chunks::<4>().0) {
                assert_eq!(got[3], want[3], "alpha in frame {i}");
                // libwebp mixes what lies on nothing with the nothing too.
                let near = got.iter().zip(want).all(|(a, b)| a.abs_diff(*b) <= 1);
                assert!(near || got[3] == 0, "{got:?} for {want:?} in frame {i}");
            }
            let pause = frame.timestamp_ms - end;
            end = frame.timestamp_ms;
            let stays = picture.frame(i).stays.as_millis();
            assert_eq!(stays, if pause > 10 { pause as u128 } else { 100 });
        }
    }

    #[test]
    fn a_later_frame_that_is_broken_ends_it() {
        let bytes = sample("webp-moving.webp");
        assert!(picture(&bytes[..bytes.len() * 2 / 3]).frames() < 6);
    }
}
