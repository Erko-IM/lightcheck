//! farbfeld: a size, and 16 bits for each of red, green, blue and alpha.

use super::sized;
use crate::color::{Named, Source};
use crate::picture::{About, Alpha, Coded, Picture, Sample};
use crate::read::{Ask, Error, broken, convert};
use std::sync::Arc;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(b"farbfeld")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let head: &[u8; 16] = bytes.first_chunk().ok_or_else(|| broken("it ends early"))?;
    let side = |at: usize| u32::from_be_bytes([0, 1, 2, 3].map(|i| head[at + i])) as usize;
    let size = sized(side(8), side(12))?;
    let coded = Coded {
        bytes,
        start: 16,
        stride: size[0] * 8,
        sample: Sample::U16Swapped,
        colors: 3,
        channels: 4,
        alpha: Alpha::Straight,
    };
    if !coded.holds(size) {
        return Err(broken("it ends early"));
    }
    let about = About {
        format: "farbfeld",
        bits: 16,
        ..About::default()
    };
    let source = Source::named(Named::Srgb);
    convert::picture(size, coded, Some(source), about, ask)
}
