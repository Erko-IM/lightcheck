//! XBM, black and white as a piece of C.

use super::{picture, room_for, sized};
use crate::picture::Picture;
use crate::read::{Ask, Error, broken};
use std::sync::Arc;

pub fn knows(bytes: &[u8], end: &str) -> bool {
    let start = &bytes[..bytes.len().min(1024)];
    let has = |word: &[u8]| start.windows(word.len()).any(|some| some == word);
    (end == "xbm" || start.trim_ascii_start().starts_with(b"#define")) && has(b"width")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let text = String::from_utf8_lossy(&bytes);
    let (head, data) = text
        .split_once('{')
        .ok_or_else(|| broken("there is no picture in it"))?;
    let side = |name: &str| {
        let mut lines = head.split("#define").skip(1);
        let value = lines.find_map(|line| {
            let mut words = line.split_whitespace();
            words.next().filter(|word| word.ends_with(name))?;
            words.next()?.parse().ok()
        });
        value.ok_or_else(|| broken("it doesn't say how large it is"))
    };
    let size = sized(side("width")?, side("height")?)?;
    // The oldest have two bytes to a number.
    let bits = if head.contains("short") { 16 } else { 8 };
    let mut pixels = room_for(size, 1, data.len() * 8)?;
    let row = size[0].div_ceil(bits);
    let data = data.split('}').next().unwrap_or_default();
    let mut found = 0;
    for (i, word) in data.split(',').map(str::trim).enumerate() {
        let hex = word.strip_prefix("0x").or(word.strip_prefix("0X"));
        let value = hex.map_or_else(|| word.parse(), |hex| u16::from_str_radix(hex, 16));
        let Ok(value) = value else { continue };
        found = i + 1;
        let start = i % row * bits;
        let Some(out) = pixels.get_mut(i / row * size[0]..(i / row + 1) * size[0]) else {
            break;
        };
        for (bit, out) in out[start..].iter_mut().take(bits).enumerate() {
            *out = (value >> bit & 1) as u8;
        }
    }
    // Ones are ink.
    pixels.iter_mut().for_each(|p| *p = 255 - *p * 255);
    picture("XBM", size, 1, pixels, found < row * size[1], ask)
}
