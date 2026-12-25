//! JPEG-LS, which keeps every value of a picture, or each to within a few of
//! what it was. It has no more in common with JPEG than how a file begins.

use super::{Ask, Error, believable, broken, convert, jpeg, room};
use crate::picture::{About, Alpha, Coded, Picture, Sample};
use codecsls::jpegls::Decoder;
use std::sync::Arc;

pub fn knows(bytes: &[u8], end: &str) -> bool {
    bytes.starts_with(&[0xff, 0xd8, 0xff]) && !jpeg::knows(bytes, end)
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let decoder = Decoder::new(&bytes).map_err(broken)?;
    let frame = decoder.frame();
    let size = [frame.width as usize, frame.height as usize];
    believable(size, bytes.len())?;
    let mut out = room(size[0], size[1], frame.row_len() / size[0])?;
    // Of a damaged file, the rows before the damage show.
    let done = decoder.decode_into(&mut out);
    let short = done.is_err();
    if let Err(why) = done
        && out.iter().all(|&v| v == 0)
    {
        return Err(broken(why));
    }
    let bits = frame.bits_per_sample.into();
    let sample = if bits > 8 { Sample::U16 } else { Sample::U8 };
    let (colors, alpha) = match frame.components {
        1 => (1, Alpha::None),
        2 => (1, Alpha::Straight),
        3 => (3, Alpha::None),
        _ => (3, Alpha::Straight),
    };
    let coded = Coded::packed(out, size[0], sample, colors, alpha);
    let about = About {
        format: "JPEG-LS",
        bits,
        short,
        ..Default::default()
    };
    convert::picture(size, coded, None, about, ask)
}

#[cfg(test)]
mod tests {
    use super::super::trial::{numbers, sample};

    /// CharLS wrote both, from values that go by a rule.
    #[test]
    fn values_are_what_they_were() {
        let picture = sample("jls-12-bit.jls", 0);
        assert_eq!((picture.size, picture.bits), ([40, 30], 12));
        for (i, v) in numbers(&picture).into_iter().enumerate() {
            assert_eq!(usize::from(v), (i % 40 * 37 + i / 40 * 101) % 4096);
        }
        // Here each may be 2 off.
        let picture = sample("jls-rgb-near.jls", 0);
        for (i, v) in numbers(&picture).as_chunks::<3>().0.iter().enumerate() {
            let (x, y) = (i % 40, i / 40);
            let want = [x * 6, y * 8, (x + y) / 8 % 2 * 255];
            assert!(v.iter().zip(want).all(|(&v, w)| w.abs_diff(v.into()) <= 2));
        }
    }
}
