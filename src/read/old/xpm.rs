//! XPM, a picture as a piece of C: colours, each with the letters that stand
//! for it, then every row as a text of those.

use super::{picture, room_for, sized};
use crate::picture::Picture;
use crate::read::{Ask, Error, broken};
use std::collections::HashMap;
use std::sync::Arc;

pub fn knows(bytes: &[u8], end: &str) -> bool {
    let start = &bytes[..bytes.len().min(256)];
    let says = start.windows(9).any(|some| some == b"/* XPM */");
    says || end == "xpm" && quoted(bytes).next().is_some()
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let mut texts = quoted(&bytes);
    let head = texts
        .next()
        .map(String::from_utf8_lossy)
        .unwrap_or_default();
    let numbers: Vec<usize> = head
        .split_whitespace()
        .map_while(|n| n.parse().ok())
        .collect();
    let &[width, height, count, letters @ 1..=16, ..] = &numbers[..] else {
        return Err(broken("it doesn't say how large it is"));
    };
    let size = sized(width, height)?;
    let mut colors = HashMap::new();
    for text in texts.by_ref().take(count) {
        let (key, named) = text
            .split_at_checked(letters)
            .ok_or_else(|| broken("a colour is missing"))?;
        colors.insert(key, color(named).unwrap_or([0, 0, 0, 255]));
    }
    let clear = colors.values().any(|color| color[3] == 0);
    let channels = if clear { 4 } else { 3 };
    let mut pixels = room_for(size, channels, bytes.len() * channels)?;
    let mut rows = 0;
    for (out, text) in pixels.chunks_exact_mut(width * channels).zip(texts) {
        rows += 1;
        for (out, key) in out
            .chunks_exact_mut(channels)
            .zip(text.chunks_exact(letters))
        {
            if let Some(color) = colors.get(key) {
                out.copy_from_slice(&color[..channels]);
            }
        }
    }
    picture("XPM", size, channels, pixels, rows < height, ask)
}

/// Whatever is in quotes, but for what a comment has in them.
fn quoted(mut text: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        loop {
            match text {
                [b'/', b'*', rest @ ..] => {
                    let end = rest.windows(2).position(|two| two == b"*/")?;
                    text = &rest[end + 2..];
                }
                [b'"', rest @ ..] => {
                    let end = rest.iter().position(|&b| b == b'"')?;
                    text = &rest[end + 1..];
                    return Some(&rest[..end]);
                }
                [_, rest @ ..] => text = rest,
                [] => return None,
            }
        }
    })
}

/// A colour may be there several times, for screens of all kinds: in colour,
/// in greys, in four greys and in black and white. A name for it comes last.
const SCREENS: [&str; 5] = ["c", "g", "g4", "m", "s"];

fn color(text: &[u8]) -> Option<[u8; 4]> {
    let text = String::from_utf8_lossy(text).to_lowercase();
    let mut said = [const { String::new() }; 5];
    let mut screen = None;
    for word in text.split_whitespace() {
        match (SCREENS.iter().position(|kind| *kind == word), screen) {
            (Some(kind), _) => screen = Some(kind),
            // A colour's name may be of several words.
            (None, Some(kind)) => said[kind].push_str(word),
            _ => {}
        }
    }
    let said = said[..4].iter().find(|said| !said.is_empty())?;
    if said == "none" {
        return Some([0; 4]);
    }
    let [r, g, b] = match said.strip_prefix('#') {
        Some(digits) => hex(digits)?,
        None => name(said)?,
    };
    Some([r, g, b, 255])
}

/// One to four digits for each of red, green and blue.
fn hex(digits: &str) -> Option<[u8; 3]> {
    let each = digits.len() / 3;
    if !digits.is_ascii() || !digits.len().is_multiple_of(3) || !(1..=4).contains(&each) {
        return None;
    }
    let top = (1 << (4 * each)) - 1;
    let mut color = [0; 3];
    for (c, out) in color.iter_mut().enumerate() {
        let value = u32::from_str_radix(&digits[c * each..][..each], 16).ok()?;
        *out = ((value * 255 + top / 2) / top) as u8;
    }
    Some(color)
}

/// The colours X11 has names for. Many have four shades besides, told apart
/// by a number, and grey has a hundred.
const NAMES: &str = include_str!("x11.txt");

fn name(name: &str) -> Option<[u8; 3]> {
    let plain = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let shade = name[plain.len()..].parse::<usize>().ok();
    if let ("gray" | "grey", Some(shade @ 0..=100)) = (plain, shade) {
        // Two of the halves are rounded down.
        let down = usize::from(matches!(shade, 50 | 90));
        return Some([((shade * 255 + 50) / 100 - down) as u8; 3]);
    }
    let mut lines = NAMES.lines().map(|line| line.split(' '));
    let mut line = lines.find_map(|mut line| (line.next() == Some(plain)).then_some(line))?;
    hex(line.nth(shade.unwrap_or(0))?)
}
