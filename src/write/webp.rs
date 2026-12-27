//! WebP. The pictures are libwebp's work, and the file around them is put
//! together here: the profile, a photo's details, and the frames of a moving
//! picture, each no more than what changes in it.

use super::Plan;
use super::sheet::Sheet;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use webp::api::encode::{
    Config, EncodeError, Encoder, Picture, PixelLayout, PixelRows, SampleForm,
};

const MOVES: u8 = 0x02;
const XMP: u8 = 0x04;
const EXIF: u8 = 0x08;
const ALPHA: u8 = 0x10;
const PROFILE: u8 = 0x20;

/// JPEG's qualities and WebP's that look the same, by SSIMULACRA2 on photos
/// and a screenshot.
const SAME: &[[f32; 2]] = &[
    [1.0, 1.0],
    [30.0, 27.0],
    [50.0, 57.0],
    [70.0, 79.0],
    [80.0, 87.0],
    [90.0, 94.0],
    [97.0, 100.0],
];

pub fn encode(sheet: &Sheet, plan: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    if sheet.size.iter().any(|&side| side > 16383) {
        return Err("WebP can't be wider or higher than 16383 pixels".into());
    }
    let moves = !sheet.next.is_empty();
    let (pictures, alpha) = if moves {
        frames(sheet, plan, stop)?
    } else {
        image(sheet.eight()?, sheet.size, sheet.channels, plan, stop)?
    };
    let header: u8 = [
        (MOVES, moves),
        (XMP, sheet.xmp.is_some()),
        (EXIF, sheet.exif.is_some()),
        (ALPHA, alpha),
        (PROFILE, sheet.icc.is_some()),
    ]
    .iter()
    .filter(|(_, there)| *there)
    .map(|(bit, _)| bit)
    .sum();
    let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
    // One picture with nothing around it does without.
    if header & !ALPHA != 0 || pictures.starts_with(b"ALPH") {
        let mut head = vec![header, 0, 0, 0];
        head.extend(sheet.size.iter().flat_map(|&side| three(side - 1)));
        chunk(&mut out, b"VP8X", &head);
    }
    if let Some(icc) = &sheet.icc {
        chunk(&mut out, b"ICCP", icc);
    }
    if moves {
        // Nothing behind it, and how often it plays.
        let plays = sheet.plays.min(0xffff).to_le_bytes();
        chunk(&mut out, b"ANIM", &[0, 0, 0, 0, plays[0], plays[1]]);
    }
    out.extend(pictures);
    if let Some(exif) = &sheet.exif {
        chunk(&mut out, b"EXIF", exif);
    }
    if let Some(xmp) = &sheet.xmp {
        chunk(&mut out, b"XMP ", xmp);
    }
    let size = u32::try_from(out.len() - 8).map_err(|_| "WebP can't be larger than 4 GB")?;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Ok(out)
}

fn chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    out.extend(name);
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    out.resize(out.len().next_multiple_of(2), 0);
}

/// The way sizes and places are written.
fn three(value: usize) -> [u8; 3] {
    [value as u8, (value >> 8) as u8, (value >> 16) as u8]
}

/// One picture as a file holds it, and whether something in it is
/// see-through.
fn image(
    samples: &[u8],
    [w, h]: [usize; 2],
    channels: usize,
    plan: &Plan,
    stop: &AtomicBool,
) -> Result<(Vec<u8>, bool), String> {
    let rows = PixelRows {
        layout: if channels == 4 {
            PixelLayout::Rgba
        } else {
            PixelLayout::Rgb
        },
        data: samples,
        width: w as u32,
        height: h as u32,
        stride: w * channels,
    };
    let mut config = Config::new().multithreaded(true);
    let form = if plan.lossless {
        // From 26 on it looks 64 rows back for what comes again, which text
        // needs. Looking further, and more often, takes twice as long for a
        // file no smaller.
        config = config.lossless(true).exact(true).quality(26.0);
        SampleForm::Argb
    } else {
        config = config.quality(plan.quality_by(SAME));
        SampleForm::Yuva
    };
    let raw = config.raw_mut();
    if w * h > 4 << 20 {
        // One part can't be over 16 MB, and there may be up to 8.
        raw.partitions = 3;
    }
    // There are 512 KB for how all blocks are coded. If one picture needs more,
    // it is done all over with half as much for each block, so a large one
    // starts with about what there is room for.
    let room = (5.5e6 / (w * h) as f32).min(1.0);
    raw.partition_limit = (100.0 * (1.0 - room.sqrt())) as i32;
    let stopped = || stop.load(Ordering::Relaxed);
    let file = Picture::import(rows, form).and_then(|mut picture| {
        Encoder::new(&config)
            .progress(|_| !stopped())
            .encode(&mut picture)
    });
    let file = file.map_err(|e| match e {
        EncodeError::UserAbort => "stopped".into(),
        e => e.to_string(),
    })?;
    // It puts a header of its own in front of one with alpha.
    let start = if file[12..].starts_with(b"VP8X") {
        30
    } else {
        12
    };
    let image = file[start..].to_vec();
    let alpha = match &image[..4] {
        b"ALPH" => true,
        b"VP8L" => image[12] & 0x10 != 0,
        _ => false,
    };
    Ok((image, alpha))
}

/// Every frame, and whether something in any of them is see-through.
fn frames(sheet: &Sheet, plan: &Plan, stop: &AtomicBool) -> Result<(Vec<u8>, bool), String> {
    let all: Vec<&Sheet> = sheet.frames().collect();
    let made: Vec<(Vec<u8>, bool)> = (0..all.len())
        .into_par_iter()
        .map(|i| {
            let now = all[i].eight()?;
            let patch = if i == 0 {
                Patch::whole(now, sheet.size, sheet.channels)
            } else {
                let before = all[i - 1].eight()?;
                Patch::new(before, now, sheet.size, sheet.channels, plan.lossless)
            };
            let exact = Plan {
                lossless: plan.lossless || patch.size == [1, 1],
                ..plan.clone()
            };
            let (image, alpha) = image(&patch.pixels, patch.size, patch.channels, &exact, stop)?;
            let mut data = Vec::with_capacity(16 + image.len());
            data.extend(patch.at.iter().flat_map(|&at| three(at / 2)));
            data.extend(patch.size.iter().flat_map(|&side| three(side - 1)));
            data.extend(three(all[i].stays.as_millis().min(0xff_ffff) as usize));
            data.push(if patch.over { 0 } else { 2 });
            data.extend(image);
            let mut out = Vec::with_capacity(8 + data.len());
            chunk(&mut out, b"ANMF", &data);
            Ok((out, alpha))
        })
        .collect::<Result<_, String>>()?;
    let alpha = made.iter().any(|(_, alpha)| *alpha);
    Ok((made.into_iter().flat_map(|(out, _)| out).collect(), alpha))
}

/// What a frame changes of the one before.
struct Patch {
    /// Even, as places are counted in twos.
    at: [usize; 2],
    size: [usize; 2],
    channels: usize,
    pixels: Vec<u8>,
    /// Goes over what is there, not in its place.
    over: bool,
}

impl Patch {
    fn whole(now: &[u8], size: [usize; 2], channels: usize) -> Patch {
        Patch {
            at: [0, 0],
            size,
            channels,
            pixels: now.to_vec(),
            over: false,
        }
    }

    fn new(before: &[u8], now: &[u8], size: [usize; 2], channels: usize, lossless: bool) -> Patch {
        let row = size[0] * channels;
        let (mut from, mut to) = (size, [0, 0]);
        for (y, (before, now)) in before
            .chunks_exact(row)
            .zip(now.chunks_exact(row))
            .enumerate()
        {
            let mut pairs = before
                .chunks_exact(channels)
                .zip(now.chunks_exact(channels));
            let Some(left) = pairs.position(|(a, b)| a != b) else {
                continue;
            };
            let right = left + 1 + pairs.rposition(|(a, b)| a != b).map_or(0, |i| i + 1);
            from = [from[0].min(left), from[1].min(y)];
            to = [to[0].max(right), y + 1];
        }
        if to == [0, 0] {
            // The same again, but counted as a frame: a pixel of nothing.
            return Patch {
                at: [0, 0],
                size: [1, 1],
                channels: 4,
                pixels: vec![0; 4],
                over: true,
            };
        }
        let at = from.map(|v| v & !1);
        let part = [to[0] - at[0], to[1] - at[1]];
        let cut = |all: &[u8]| -> Vec<u8> {
            all.chunks_exact(row)
                .skip(at[1])
                .take(part[1])
                .flat_map(|all| &all[at[0] * channels..to[0] * channels])
                .copied()
                .collect()
        };
        let now = cut(now);
        let (pixels, over) = match lifted(&cut(before), &now, part[0], channels, lossless) {
            Some(pixels) => (pixels, true),
            None => (now, false),
        };
        Patch {
            at,
            size: part,
            channels: if over { 4 } else { channels },
            pixels,
            over,
        }
    }
}

/// Only what changes, the rest see-through, which takes next to no room. Not
/// if something becomes see-through itself, or if hardly anything stays. Where
/// detail is lost, colours run into their neighbours, so there it goes by
/// blocks.
fn lifted(
    before: &[u8],
    now: &[u8],
    width: usize,
    channels: usize,
    lossless: bool,
) -> Option<Vec<u8>> {
    let block = if lossless { 1 } else { 8 };
    let across = width.div_ceil(block);
    let down = (now.len() / channels / width).div_ceil(block);
    let mut changes = vec![false; across * down];
    let pairs = before
        .chunks_exact(channels)
        .zip(now.chunks_exact(channels));
    for (i, (before, now)) in pairs.enumerate() {
        if before != now {
            if channels == 4 && now[3] < 255 {
                return None;
            }
            changes[i / width / block * across + i % width / block] = true;
        }
    }
    let stay = changes.iter().filter(|&&c| !c).count();
    if stay * 4 < changes.len() {
        return None;
    }
    let pixels = now.chunks_exact(channels).enumerate();
    Some(
        pixels
            .flat_map(|(i, p)| {
                if changes[i / width / block * across + i % width / block] {
                    [p[0], p[1], p[2], 255]
                } else {
                    [0; 4]
                }
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;
    use crate::write::sheet::Samples;
    use crate::write::trial::{again, plan, sheet};
    use std::time::Duration;

    #[test]
    fn without_loss_every_value_comes_back() {
        for size in [[1, 1], [1, 7], [9, 2], [65, 33]] {
            // Alpha comes in all strengths, and what it hides stays too.
            for channels in [3, 4] {
                let sheet = sheet(size, channels, 8, |i| i * i / 3);
                let again = again(&sheet, &plan("webp", true));
                assert_eq!((again.size, again.channels), (size, channels));
                assert_eq!(again.samples, sheet.samples);
            }
        }
    }

    #[test]
    fn a_profile_and_details_go_along() {
        for (lossless, channels) in [(true, 3), (true, 4), (false, 3), (false, 4)] {
            let mut sheet = sheet([20, 11], channels, 8, |i| i % 251);
            sheet.icc = Named::DisplayP3.profile().encode().ok();
            sheet.exif = Some(b"II*\0\x08\0\0\0\0\0\0\0\0\0".to_vec());
            sheet.xmp = Some(b"<x:xmpmeta/>".to_vec());
            let again = again(&sheet, &plan("webp", lossless));
            assert_eq!(again.icc, sheet.icc);
            assert!(again.exif.is_some());
            assert_eq!(again.xmp, sheet.xmp);
        }
    }

    #[test]
    fn frames_come_back_one_for_one() {
        for (lossless, channels) in [(true, 3), (true, 4), (false, 3), (false, 4)] {
            // Something small on the move, and two frames the same.
            let frame = |n: usize| {
                let mut frame = sheet([40, 26], channels, 8, |i| {
                    let (x, y) = (i / channels % 40, i / channels / 40);
                    let left = 3 + n / 2 * 7;
                    if (5..12).contains(&y) && (left..left + 5).contains(&x) {
                        200 - n / 2 * 40
                    } else {
                        i / 3
                    }
                });
                frame.stays = Duration::from_millis(70);
                frame
            };
            let mut sheet = frame(0);
            sheet.next = (1..6).map(frame).collect();
            let again = again(&sheet, &plan("webp", lossless));
            assert_eq!(again.next.len(), 5);
            for (new, old) in again.frames().zip(sheet.frames()) {
                assert_eq!(new.stays, old.stays);
                if lossless {
                    assert_eq!(new.samples, old.samples);
                }
            }
        }
    }

    #[test]
    fn a_side_too_long_is_refused() {
        let mut long = sheet([1, 1], 3, 8, |_| 0);
        long.size = [16384, 1];
        long.samples = Samples::Eight(vec![0; 16384 * 3]);
        assert!(encode(&long, &plan("webp", false), &AtomicBool::new(false)).is_err());
    }
}
