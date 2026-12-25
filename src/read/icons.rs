//! Icons, which hold a picture in several sizes: those of Windows, cursors
//! among them, and those of macOS. The sizes are the pages, the largest
//! first, and of one size the deepest. A cursor that moves is a moving
//! picture.

use super::bmp::{Head, little};
use super::{Ask, Error, READERS, Reader, broken, convert, png, room};
use crate::picture::{About, Alpha, Coded, Picture, Sample};
use std::cmp::Reverse;
use std::sync::Arc;
use std::time::Duration;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(b"icns") || moves(bytes) || !entries(bytes).is_empty()
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    if bytes.starts_with(b"icns") {
        macos(&bytes, ask)
    } else if moves(&bytes) {
        moving(&bytes, ask)
    } else {
        windows(&bytes, ask.page, ask)
    }
}

/// The pictures in an icon or a cursor of Windows.
fn entries(bytes: &[u8]) -> Vec<&[u8]> {
    let Some(&[0, 0, 1 | 2, 0, low, high]) = bytes.first_chunk() else {
        return Vec::new();
    };
    let count = u16::from_le_bytes([low, high]);
    let list = bytes[6..].as_chunks::<16>().0.iter().take(count.into());
    let mut found: Vec<_> = list
        .filter_map(|entry| {
            let body = bytes.get(little::<4>(entry, 12)?..)?;
            let body = &body[..body.len().min(little::<4>(entry, 8)?)];
            Some((rank(body)?, body))
        })
        .collect();
    found.sort_by_key(|&(rank, _)| Reverse(rank));
    found.into_iter().map(|(_, body)| body).collect()
}

/// How many pixels an entry has and of how many bits. What the list says of
/// it is often wrong.
fn rank(body: &[u8]) -> Option<(usize, usize)> {
    if png::knows(body, "") {
        let side = |at: usize| Some(u32::from_be_bytes(*body.get(at..)?.first_chunk()?) as usize);
        return Some((side(16)?.saturating_mul(side(20)?), 32));
    }
    let head = Head::of_an_icon(body)?;
    Some((head.size[0].saturating_mul(head.size[1]), head.bits))
}

fn windows(bytes: &[u8], page: usize, ask: &Ask) -> Result<Picture, Error> {
    let all = entries(bytes);
    let body = all.get(page).or(all.first());
    let mut picture = entry(
        body.ok_or_else(|| broken("there is no picture in it"))?,
        ask,
    )?;
    picture.format = if bytes[2] == 1 {
        "Windows icon"
    } else {
        "Windows cursor"
    };
    picture.pages = all.len();
    Ok(picture)
}

/// A PNG, or a bitmap with a mask after it that says what is clear.
fn entry(body: &[u8], ask: &Ask) -> Result<Picture, Error> {
    if png::knows(body, "") {
        return png::read(Arc::new(body.to_vec()), ask);
    }
    let head = Head::of_an_icon(body).ok_or(Error::Unknown)?;
    let from = body.get(head.start..).unwrap_or_default();
    let (mut coded, about) = head.pixels(from, ask)?;
    if coded.alpha == Alpha::None && coded.sample == Sample::U8 {
        let [w, h] = head.size;
        let mut out = room(w, h, 4)?;
        for (y, out) in out.chunks_exact_mut(w * 4).enumerate() {
            let mask = head.mask(from, y);
            let pixels = coded.raw(0, y, w).chunks_exact(coded.channels);
            for (x, (to, p)) in out.as_chunks_mut().0.iter_mut().zip(pixels).enumerate() {
                let clear = mask.get(x / 8).is_some_and(|b| b << (x % 8) & 0x80 > 0);
                if !clear {
                    let color = |c: usize| p[c.min(coded.colors - 1)];
                    *to = [color(0), color(1), color(2), 255];
                }
            }
        }
        coded = Coded::packed(out, w, Sample::U8, 3, Alpha::Straight);
    }
    convert::picture(head.size, coded, head.source, about, ask)
}

fn moves(bytes: &[u8]) -> bool {
    bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"ACON")
}

/// The names of the parts of a RIFF file, and what is in them.
fn parts(mut rest: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let size = little::<4>(rest, 4)?;
        let part = (&rest[..4], rest.get(8..8 + size)?);
        rest = rest.get(8 + size.next_multiple_of(2)..).unwrap_or_default();
        Some(part)
    })
}

/// A cursor that moves: whole cursors, and in which order and for how many
/// sixtieths of a second each is there.
fn moving(bytes: &[u8], ask: &Ask) -> Result<Picture, Error> {
    /// Frames that together take more memory than this aren't added to.
    const MOST: usize = 2 << 30;
    let numbers = |wanted: &[u8]| -> Vec<usize> {
        let found = parts(&bytes[12..]).find(|(name, _)| *name == wanted);
        let body = found.map_or(&[][..], |(_, body)| body);
        let numbers = body.as_chunks().0.iter();
        numbers.map(|v| u32::from_le_bytes(*v) as usize).collect()
    };
    let usual = numbers(b"anih").get(7).copied().unwrap_or(0);
    let (times, mut order) = (numbers(b"rate"), numbers(b"seq "));
    let cursors: Vec<&[u8]> = parts(&bytes[12..])
        .filter_map(|(_, body)| body.strip_prefix(b"fram"))
        .flat_map(parts)
        .map(|(_, body)| body)
        .collect();
    if order.is_empty() {
        order = (0..cursors.len()).collect();
    }
    let (mut frames, mut weight) = (Vec::<Picture>::new(), 0);
    for (i, cursor) in order.into_iter().enumerate() {
        ask.go_on()?;
        let Some(cursor) = cursors.get(cursor) else {
            continue;
        };
        let mut frame = windows(cursor, 0, ask)?;
        if frames.first().is_some_and(|first| first.size != frame.size) {
            continue;
        }
        frame.stays = match times.get(i).copied().unwrap_or(usual) {
            0 => Duration::from_millis(100),
            time => Duration::from_secs(time as u64) / 60,
        };
        frame.pages = 1;
        weight += frame.weight();
        frames.push(frame);
        if weight > MOST {
            break;
        }
    }
    let mut frames = frames.into_iter();
    let mut first = frames
        .next()
        .ok_or_else(|| broken("there is no picture in it"))?;
    first.next = frames.collect();
    Ok(first)
}

/// What macOS calls the parts with a picture, and how many pixels a side
/// each has.
const SIDES: [(&[u8; 4], usize); 21] = [
    (b"is32", 16),
    (b"il32", 32),
    (b"ih32", 48),
    (b"it32", 128),
    (b"icp4", 16),
    (b"icp5", 32),
    (b"icp6", 64),
    (b"ic04", 16),
    (b"ic05", 32),
    (b"ic07", 128),
    (b"ic08", 256),
    (b"ic09", 512),
    (b"ic10", 1024),
    (b"ic11", 32),
    (b"ic12", 64),
    (b"ic13", 256),
    (b"ic14", 512),
    (b"icsb", 18),
    (b"icsB", 36),
    (b"sb24", 24),
    (b"SB24", 48),
];

fn macos(bytes: &[u8], ask: &Ask) -> Result<Picture, Error> {
    // After its own length come the parts, each with its name and length.
    let mut rest = bytes.get(8..).unwrap_or_default();
    let mut all = Vec::new();
    while let Some(size) = rest.get(4..).and_then(|size| size.first_chunk()) {
        let size = (u32::from_be_bytes(*size) as usize).max(8);
        let Some((part, after)) = rest.split_at_checked(size) else {
            break;
        };
        all.push((&part[..4], &part[8..]));
        rest = after;
    }
    let mut pages: Vec<(usize, Option<&Reader>, &[u8])> = Vec::new();
    for (name, body) in &all {
        let Some((_, side)) = SIDES.iter().find(|(known, _)| known == name) else {
            continue;
        };
        // A PNG or a JPEG 2000.
        let whole = matches!(body, [0x89, b'P', ..] | [0, 0, 0, 12, b'j', ..]);
        let reader = READERS.iter().find(|reader| (reader.knows)(body, ""));
        if !whole || reader.is_some() {
            pages.push((*side, reader.filter(|_| whole), body));
        }
    }
    pages.sort_by_key(|&(side, ..)| Reverse(side));
    let page = pages.get(ask.page).or(pages.first());
    let &(side, reader, body) = page.ok_or(Error::Unknown)?;
    let mut picture = if let Some(reader) = reader {
        (reader.read)(Arc::new(body.to_vec()), &Ask { page: 0, ..*ask })?
    } else {
        let mask = match side {
            16 => b"s8mk",
            32 => b"l8mk",
            48 => b"h8mk",
            _ => b"t8mk",
        };
        let mask = all.iter().find(|(name, _)| name == mask);
        let pixels = planes(side, body, mask.map(|(_, body)| *body));
        let coded = Coded::packed(pixels, side, Sample::U8, 3, Alpha::Straight);
        let about = About {
            bits: 8,
            ..About::default()
        };
        convert::picture([side; 2], coded, None, about, ask)?
    };
    picture.format = "macOS icon";
    picture.pages = pages.len();
    Ok(picture)
}

/// The pixels of a part that has first all of one channel and then all of the
/// next. The alpha is the first, or in a part of its own.
fn planes(side: usize, body: &[u8], mask: Option<&[u8]>) -> Vec<u8> {
    let count = side * side;
    let (channels, order) = if let Some(all) = body.strip_prefix(b"ARGB") {
        (unpacked(all, count * 4), [1, 2, 3, 0])
    } else {
        // The largest starts with four bytes that say nothing.
        let start = if side == 128 { 4 } else { 0 };
        let mut channels = unpacked(body.get(start..).unwrap_or_default(), count * 3);
        let mask = mask.filter(|mask| mask.len() >= count);
        channels.extend(mask.map_or(vec![255; count], |mask| mask[..count].to_vec()));
        (channels, [0, 1, 2, 3])
    };
    (0..count)
        .flat_map(|i| order.map(|channel| channels[channel * count + i]))
        .collect()
}

/// Runs of one value, or of some that differ.
fn unpacked(mut from: &[u8], size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size + 130);
    while let ([how, rest @ ..], true) = (from, out.len() < size) {
        let how = usize::from(*how);
        if how < 128 {
            let (some, rest) = rest.split_at((how + 1).min(rest.len()));
            out.extend(some);
            from = rest;
        } else {
            let [value, rest @ ..] = rest else { break };
            out.resize(out.len() + how - 125, *value);
            from = rest;
        }
    }
    out.resize(size, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;
    use crate::picture::Full;
    use std::sync::atomic::AtomicBool;

    fn open(file: &[u8], page: usize) -> Picture {
        let stop = AtomicBool::new(false);
        let ask = Ask {
            page,
            untagged: Named::Srgb,
            stop: &stop,
        };
        assert!(knows(file, ""));
        read(Arc::new(file.to_vec()), &ask).unwrap()
    }

    fn held(picture: &Picture) -> &[u8] {
        let Full::Coded(coded, _) = picture.full() else {
            panic!("held as light")
        };
        &coded.bytes
    }

    /// Square ones of 1 or 32 bits in one value, their right half masked.
    fn icon(all: &[(u8, u16, [u8; 4])]) -> Vec<u8> {
        let mut out = vec![0, 0, 1, 0, all.len() as u8, 0];
        let mut bodies = Vec::new();
        for &(side, bits, value) in all {
            let mut body = 40u32.to_le_bytes().to_vec();
            body.extend([side, 0, 0, 0, side * 2, 0, 0, 0, 1, 0, bits as u8, 0]);
            body.extend([0; 24]);
            let row = usize::from(side).div_ceil(32) * 4;
            if bits == 1 {
                body.extend([9, 9, 9, 0]);
                body.extend(value);
                body.extend(vec![0xff; row * usize::from(side)]);
            } else {
                body.extend(value.repeat(usize::from(side) * usize::from(side)));
            }
            let half = (u32::MAX >> (side / 2)).to_be_bytes();
            body.extend(half.repeat(side.into()));
            let start = 6 + all.len() * 16 + bodies.len();
            // The list says nothing of use but where each is.
            out.extend([0; 8]);
            out.extend((body.len() as u32).to_le_bytes());
            out.extend((start as u32).to_le_bytes());
            bodies.extend(body);
        }
        [out, bodies].concat()
    }

    #[test]
    fn the_largest_comes_first_and_of_one_size_the_deepest() {
        let file = icon(&[
            (16, 32, [1, 2, 3, 0]),
            (32, 1, [4, 5, 6, 0]),
            (32, 32, [7, 8, 9, 100]),
        ]);
        let first = open(&file, 0);
        assert_eq!((first.size, first.pages), ([32; 2], 3));
        // Where there is alpha, the mask says nothing.
        assert!(
            held(&first)
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [9, 8, 7, 100])
        );
        let masked = |page: usize, side: usize, value: [u8; 4]| {
            let picture = open(&file, page);
            assert_eq!(picture.size, [side; 2]);
            let pixels = held(&picture).as_chunks::<4>().0;
            for (i, p) in pixels.iter().enumerate() {
                let clear = i % side >= side / 2;
                assert_eq!(*p, if clear { [0; 4] } else { value }, "{page} {i}");
            }
        };
        masked(1, 32, [6, 5, 4, 255]);
        masked(2, 16, [3, 2, 1, 255]);
    }

    #[test]
    fn a_cursor_moves_in_its_own_order_and_time() {
        let part = |name: &[u8], body: &[u8]| {
            [
                name,
                &(body.len() as u32).to_le_bytes(),
                body,
                &[0][..body.len() % 2],
            ]
            .concat()
        };
        let numbers = |all: &[u32]| all.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
        let cursors = [
            part(b"icon", &icon(&[(16, 32, [1, 1, 1, 9])])),
            part(b"icon", &icon(&[(16, 32, [2, 2, 2, 9])])),
        ];
        let body = [
            b"ACON".to_vec(),
            part(b"anih", &numbers(&[36, 2, 3, 0, 0, 0, 0, 6, 3])),
            part(b"seq ", &numbers(&[1, 0, 1])),
            part(b"rate", &numbers(&[3, 30])),
            part(b"LIST", &[&b"fram"[..], &cursors.concat()].concat()),
        ];
        let picture = open(&part(b"RIFF", &body.concat()), 0);
        let frames = (0..picture.frames()).map(|i| picture.frame(i));
        let frames: Vec<_> = frames.map(|f| (held(f)[0], f.stays.as_millis())).collect();
        assert_eq!(frames, [(2, 50), (1, 500), (2, 100)]);
    }

    #[test]
    fn the_channels_of_a_macos_icon_come_together() {
        let part = |name: &[u8], body: &[u8]| {
            [name, &(body.len() as u32 + 8).to_be_bytes(), body].concat()
        };
        // Each channel as 130 of one value and 126 that differ.
        let channel = |value: u8| [&[255, value, 125][..], &(0..126).collect::<Vec<u8>>()].concat();
        let colors = [channel(200), channel(150), channel(100)].concat();
        let mask: Vec<u8> = (0..=255).collect();
        let all = [&b"ARGB"[..], &channel(50), &colors].concat();
        let parts = [
            part(b"is32", &colors),
            part(b"s8mk", &mask),
            part(b"ic04", &all),
        ];
        let file = part(b"icns", &parts.concat());
        let picture = open(&file, 0);
        assert_eq!((picture.size, picture.pages), ([16; 2], 2));
        assert_eq!(held(&picture)[4..8], [200, 150, 100, 1]);
        assert_eq!(held(&picture)[131 * 4..][..4], [1, 1, 1, 131]);
        assert_eq!(held(&open(&file, 1))[..4], [200, 150, 100, 50]);
    }
}
