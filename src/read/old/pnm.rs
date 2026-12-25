//! PNM, the plain formats of Netpbm: pbm, pgm, ppm and pam, and pfm for
//! light, which others added.

use super::{room_for, samples, sized};
use crate::color::{Named, Source};
use crate::picture::{About, Alpha, Coded, Picture, Sample};
use crate::read::{Ask, Error, broken, convert};
use half::f16;
use std::sync::Arc;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    matches!(bytes, [b'P', b'1'..=b'7' | b'F' | b'f' | b'H' | b'h', c, ..] if c.is_ascii_whitespace())
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let mut words = Words(&bytes[2..]);
    let kind = bytes[1];
    if kind.is_ascii_alphabetic() {
        return light(kind, words, ask);
    }
    let (size, channels, top) = if kind == b'7' {
        words.pam()?
    } else {
        let size = sized(words.number()?, words.number()?)?;
        let channels = if matches!(kind, b'3' | b'6') { 3 } else { 1 };
        let packed = matches!(kind, b'1' | b'4');
        (size, channels, if packed { 1 } else { words.number()? })
    };
    if !(1..=65535).contains(&top) || !(1..=4).contains(&channels) {
        return Err(Error::Unknown);
    }
    let data = words.data();
    let colors = if channels < 3 { 1 } else { 3 };
    let alpha = if channels > colors {
        Alpha::Straight
    } else {
        Alpha::None
    };
    let deep = top > 255;
    // Numbers that fill all bits stay as they are, and others are stretched
    // to 8 or 16. An alpha has to be of 8 or 16.
    let whole = matches!(top, 255 | 65535);
    let exact = whole || deep && (top + 1).is_power_of_two() && alpha == Alpha::None;
    let bits = match top {
        _ if exact => top.ilog2() + 1,
        _ if deep => 16,
        _ => 8,
    };
    let full = if deep { 65535 } else { 255 };
    let stretch = |v: usize| {
        if exact {
            v
        } else {
            (v.min(top) * full + top / 2) / top
        }
    };

    let mut left = size[0] * channels * size[1];
    let coded = if matches!(kind, b'5'..=b'7') && exact {
        let coded = Coded {
            start: bytes.len() - data.len(),
            stride: size[0] * channels * if deep { 2 } else { 1 },
            sample: if deep { Sample::U16Swapped } else { Sample::U8 },
            bytes: Arc::clone(&bytes),
            colors,
            channels,
            alpha,
        };
        if !coded.holds(size) {
            return Err(broken("it ends early"));
        }
        left = 0;
        coded
    } else {
        let row = size[0] * channels;
        let each = if deep { 2 } else { 1 };
        let most = data.len() * if kind == b'4' { 8 } else { 1 };
        let mut pixels = room_for(size, channels * each, most * each)?;
        let mut put = |i: usize, v: usize| {
            left = left.saturating_sub(1);
            match pixels.get_mut(i * each..(i + 1) * each) {
                Some([only]) => *only = v as u8,
                Some(two) => two.copy_from_slice(&(v as u16).to_le_bytes()),
                None => {}
            }
        };
        match kind {
            // In these alone, ones are black.
            b'1' => {
                let bits = data.iter().filter(|b| matches!(b, b'0' | b'1'));
                bits.enumerate()
                    .for_each(|(i, &b)| put(i, usize::from(b == b'0') * 255));
            }
            b'4' => {
                let rows = data.chunks(size[0].div_ceil(8)).take(size[1]);
                for (y, from) in rows.enumerate() {
                    for (x, bit) in samples(from, 1).take(row).enumerate() {
                        put(y * row + x, usize::from(bit == 0) * 255);
                    }
                }
            }
            b'2' | b'3' => {
                let mut words = Words(data);
                for i in 0..row * size[1] {
                    let Ok(value) = words.number() else { break };
                    put(i, stretch(value));
                }
            }
            _ => {
                for (i, v) in data.chunks_exact(each).enumerate().take(row * size[1]) {
                    let v = v.iter().fold(0, |v, &b| v << 8 | usize::from(b));
                    put(i, stretch(v));
                }
            }
        }
        let sample = if deep { Sample::U16 } else { Sample::U8 };
        Coded::packed(pixels, size[0], sample, colors, alpha)
    };
    ask.go_on()?;
    let format = match kind {
        b'1' | b'4' => "PBM",
        b'2' | b'5' => "PGM",
        b'3' | b'6' => "PPM",
        _ => "PAM",
    };
    let about = About {
        format,
        bits,
        short: left > 0,
        ..About::default()
    };
    convert::picture(size, coded, None, about, ask)
}

/// Light as floating point, whole or half, from the bottom row up.
fn light(kind: u8, mut words: Words, ask: &Ask) -> Result<Picture, Error> {
    let width = words.number()?;
    // Photoshop's rows go down instead, and it ends a line here.
    let down = words.0.starts_with(b"\n");
    let size = sized(width, words.number()?)?;
    let order = words.next().ok_or_else(|| broken("it ends early"))?;
    let little = order.starts_with(b"-");
    let data = words.data();
    let half = matches!(kind, b'H' | b'h');
    let colors = if matches!(kind, b'F' | b'H') { 3 } else { 1 };
    let each = if half { 2 } else { 4 };
    let row = size[0] * colors * each;
    if data.len() < row * size[1] {
        return Err(broken("it ends early"));
    }
    let value = |b: &[u8]| {
        let mut four = [0; 4];
        four[..each].copy_from_slice(b);
        if !little {
            four[..each].reverse();
        }
        let v = if half {
            f16::from_le_bytes([four[0], four[1]]).to_f32()
        } else {
            f32::from_le_bytes(four)
        };
        if v.is_finite() { v } else { 0.0 }
    };
    let full = convert::rows(size, ask, |y, out| {
        let y = if down { y } else { size[1] - 1 - y };
        let from = data[y * row..][..row].chunks_exact(colors * each);
        for (out, p) in out.iter_mut().zip(from) {
            let v = |c: usize| value(&p[c * each..][..each]);
            *out = if colors == 3 {
                [v(0), v(1), v(2), 1.0]
            } else {
                [v(0), v(0), v(0), 1.0]
            };
        }
        Ok(())
    })?;
    let about = About {
        format: if half { "PHM" } else { "PFM" },
        bits: each as u32 * 8,
        float: true,
        ..About::default()
    };
    Ok(Picture::new(size, Source::linear(Named::Srgb), full, about))
}

/// What is left of the file, taken a word at a time.
struct Words<'a>(&'a [u8]);

impl<'a> Words<'a> {
    fn next(&mut self) -> Option<&'a [u8]> {
        loop {
            self.0 = self.0.trim_ascii_start();
            if self.0.first() != Some(&b'#') {
                break;
            }
            let end = self.0.iter().position(|b| matches!(b, b'\n' | b'\r'))?;
            self.0 = &self.0[end..];
        }
        let end = self
            .0
            .iter()
            .position(|b| b.is_ascii_whitespace() || *b == b'#');
        let (word, rest) = self.0.split_at(end.unwrap_or(self.0.len()));
        self.0 = rest;
        (!word.is_empty()).then_some(word)
    }

    fn number(&mut self) -> Result<usize, Error> {
        let word = self.next().ok_or_else(|| broken("it ends early"))?;
        let digits = !word.is_empty() && word.len() < 10 && word.iter().all(u8::is_ascii_digit);
        if !digits {
            return Err(broken("a number is missing"));
        }
        Ok(word.iter().fold(0, |v, b| v * 10 + usize::from(b - b'0')))
    }

    /// Everything past the one space that ends the header.
    fn data(self) -> &'a [u8] {
        self.0.get(1..).unwrap_or_default()
    }

    /// The size, the samples a pixel has and the highest value of a header
    /// that names them.
    fn pam(&mut self) -> Result<([usize; 2], usize, usize), Error> {
        let [mut width, mut height, mut channels, mut top] = [0; 4];
        loop {
            let place = match self.next().ok_or_else(|| broken("it ends early"))? {
                b"WIDTH" => &mut width,
                b"HEIGHT" => &mut height,
                b"DEPTH" => &mut channels,
                b"MAXVAL" => &mut top,
                b"ENDHDR" => return Ok((sized(width, height)?, channels, top)),
                _ => continue,
            };
            *place = self.number()?;
        }
    }
}
