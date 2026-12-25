//! QOI: each pixel as the step from the one before, one seen lately, or a
//! run.

use super::{room_for, sized};
use crate::color::{Named, Source};
use crate::picture::{About, Alpha, Coded, Picture, Sample};
use crate::read::{Ask, Error, broken, convert};
use std::sync::Arc;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(b"qoif")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let (head, data) = bytes
        .split_first_chunk::<14>()
        .ok_or_else(|| broken("it ends early"))?;
    let side = |at: usize| u32::from_be_bytes([0, 1, 2, 3].map(|i| head[at + i])) as usize;
    let size = sized(side(4), side(8))?;
    let channels = if head[12] == 3 { 3 } else { 4 };
    let mut pixels = room_for(size, channels, data.len() * 62 * channels)?;
    let full = if channels == 3 {
        unpack::<3>(data, &mut pixels)
    } else {
        unpack::<4>(data, &mut pixels)
    };
    ask.go_on()?;
    let source = if head[13] == 1 {
        Source::linear(Named::Srgb)
    } else {
        Source::named(Named::Srgb)
    };
    let alpha = if channels == 3 {
        Alpha::None
    } else {
        Alpha::Straight
    };
    let coded = Coded::packed(pixels, size[0], Sample::U8, 3, alpha);
    let about = About {
        format: "QOI",
        bits: 8,
        short: !full,
        ..About::default()
    };
    convert::picture(size, coded, Some(source), about, ask)
}

/// Which of the 64 places for pixels seen lately is this one's.
pub fn place([r, g, b, a]: [u8; 4]) -> usize {
    let [r, g, b, a] = [r, g, b, a].map(usize::from);
    (r * 3 + g * 5 + b * 7 + a * 11) % 64
}

/// Says whether there was enough for all of them.
fn unpack<const C: usize>(data: &[u8], pixels: &mut [u8]) -> bool {
    let mut seen = [[0; 4]; 64];
    let mut p = [0, 0, 0, 255];
    let (mut at, mut run) = (0, 0);
    for to in pixels.as_chunks_mut::<C>().0 {
        if run > 0 {
            run -= 1;
        } else {
            // Eight bytes that mean nothing end the file.
            let Some(&[tag, x, y, z, w]) = data.get(at..).and_then(|rest| rest.first_chunk())
            else {
                return false;
            };
            at += 1;
            let low = tag & 63;
            match tag {
                0xfe => {
                    p = [x, y, z, p[3]];
                    at += 3;
                }
                0xff => {
                    p = [x, y, z, w];
                    at += 4;
                }
                0..64 => p = seen[usize::from(low)],
                64..128 => {
                    let step = |by: u8| ((low >> by) & 3).wrapping_sub(2);
                    p = add(p, [step(4), step(2), step(0)]);
                }
                128..192 => {
                    let green = low.wrapping_sub(32);
                    let more = green.wrapping_sub(8);
                    p = add(
                        p,
                        [more.wrapping_add(x >> 4), green, more.wrapping_add(x & 15)],
                    );
                    at += 1;
                }
                _ => run = low,
            }
            seen[place(p)] = p;
        }
        to.copy_from_slice(&p[..C]);
    }
    true
}

fn add([r, g, b, a]: [u8; 4], by: [u8; 3]) -> [u8; 4] {
    [
        r.wrapping_add(by[0]),
        g.wrapping_add(by[1]),
        b.wrapping_add(by[2]),
        a,
    ]
}
