//! The formats from before PNG, and a few made since to be as simple as can
//! be. A short header, then pixels one after another or in runs, and hardly
//! ever a word on what their colours mean.

pub mod farbfeld;
pub mod iff;
pub mod pcx;
pub mod pnm;
pub mod qoi;
pub mod sgi;
pub mod sun;
pub mod tga;
pub mod wbmp;
pub mod xbm;
pub mod xpm;

use super::{Ask, Error, broken, convert, room};
use crate::picture::{About, Alpha, Coded, Picture, Sample};

/// A size as a file says it, if a picture can have it.
fn sized(width: usize, height: usize) -> Result<[usize; 2], Error> {
    let sides = 1..=1 << 24;
    if sides.contains(&width) && sides.contains(&height) && width * height <= 1 << 32 {
        Ok([width, height])
    } else {
        Err(broken(format!("it says it is {width} by {height} pixels")))
    }
}

/// Room for `each` bytes a pixel, of which the file could still fill `most`.
/// One that ends early shows as much as there is, but a few bytes can't ask
/// for gigabytes.
fn room_for([w, h]: [usize; 2], each: usize, most: usize) -> Result<Vec<u8>, Error> {
    if w * h * each / 4 > most {
        return Err(broken("it ends early"));
    }
    room(w, h, each)
}

/// Whole bytes, one a sample, packed tight: greys, greys with alpha, RGB or
/// RGBA by how many there are to a pixel. `short` if the file has less.
fn picture(
    format: &'static str,
    size: [usize; 2],
    channels: usize,
    pixels: Vec<u8>,
    short: bool,
    ask: &Ask,
) -> Result<Picture, Error> {
    let colors = if channels < 3 { 1 } else { 3 };
    let alpha = if channels > colors {
        Alpha::Straight
    } else {
        Alpha::None
    };
    let coded = Coded::packed(pixels, size[0], Sample::U8, colors, alpha);
    let about = About {
        format,
        bits: 8,
        short,
        ..About::default()
    };
    convert::picture(size, coded, None, about, ask)
}

/// The samples of a row, of 1, 2, 4 or 8 bits each, the first in the top
/// bits of its byte.
fn samples(row: &[u8], bits: usize) -> impl Iterator<Item = u8> {
    let each = 8 / bits;
    row.iter()
        .flat_map(move |&byte| (0..each).map(move |i| (byte << (i * bits)) >> (8 - bits)))
}
