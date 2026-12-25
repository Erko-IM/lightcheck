//! FITS, the pictures of telescopes: the first one in a file, stretched from
//! nearly the darkest to nearly the brightest there is in it, as a single star
//! would otherwise leave all the rest black.
//!
//! A header is lines of 80 letters, and it and the numbers it tells of each
//! fill whole blocks of 2880 bytes.

use super::measured::{between, drawn, shade};
use super::{Ask, Error, broken, convert};
use crate::exif::Facts;
use crate::picture::{About, Picture};
use rayon::prelude::*;
use std::sync::Arc;

const BLOCK: usize = 2880;

/// So many values tell what all of them are like.
const MANY: usize = 1 << 20;

/// The part of them that is darker than black, and that is brighter than
/// white.
const LEFT_OUT: f64 = 0.0025;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(b"SIMPLE  =")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let image = Image::first(&bytes)?;
    let [width, height] = image.size;
    // The first row is the lowest, unless the file says otherwise.
    let down = image.header.text("ROWORDER").as_deref() == Some("TOP-DOWN");
    let row = |y: usize| if down { y } else { height - 1 - y };
    let value = |x: usize, y: usize, c: usize| image.value((c * height + row(y)) * width + x);
    let about = |bits| About {
        format: "FITS",
        bits,
        short: image.short,
        facts: Facts {
            camera: image.header.text("INSTRUME"),
            taken: image.header.text("DATE-OBS").map(|t| t.replace('T', " ")),
            ..Default::default()
        },
        ..Default::default()
    };
    if image.kind == 8 && image.scale == [1.0, 0.0] {
        // Bytes are for looking at as they are.
        let whole = |v: f64| v as u16;
        let coded = if image.planes == 3 {
            drawn(image.size, false, |x, y| {
                [0, 1, 2].map(|c| whole(value(x, y, c)))
            })
        } else {
            drawn(image.size, false, |x, y| [whole(value(x, y, 0))])
        };
        return convert::picture(image.size, coded?, None, about(8), ask);
    }
    let ends = image.ends();
    ask.go_on()?;
    let shade = |v: f64| shade(between(v, ends));
    let coded = if image.planes == 3 {
        drawn(image.size, true, |x, y| {
            [0, 1, 2].map(|c| shade(value(x, y, c)))
        })
    } else {
        drawn(image.size, true, |x, y| [shade(value(x, y, 0))])
    };
    convert::picture(image.size, coded?, None, about(16), ask)
}

struct Header<'a>(&'a [[u8; 80]]);

impl<'a> Header<'a> {
    /// The header at the start of `bytes`, and what comes after it.
    fn new(bytes: &'a [u8]) -> Option<(Header<'a>, &'a [u8])> {
        let (lines, _) = bytes.as_chunks();
        let end = lines
            .iter()
            .position(|line| line.starts_with(b"END     "))?;
        let size = ((end + 1) * 80).next_multiple_of(BLOCK);
        Some((Header(&lines[..end]), bytes.get(size..).unwrap_or_default()))
    }

    fn text(&self, name: &str) -> Option<String> {
        let named =
            |line: &&[u8; 80]| line[..8].trim_ascii_end() == name.as_bytes() && line[8] == b'=';
        let line = self.0.iter().find(named)?;
        let value = String::from_utf8_lossy(&line[9..]);
        let value = value.trim_start();
        // Letters are in quotes, and what follows a slash is a remark.
        let value = match value.strip_prefix('\'') {
            Some(letters) => letters.split('\'').next(),
            None => value.split('/').next(),
        };
        value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    fn number(&self, name: &str) -> Option<f64> {
        // Fortran has a D in front of some exponents.
        self.text(name)?.replace('D', "E").parse().ok()
    }
}

struct Image<'a> {
    header: Header<'a>,
    size: [usize; 2],
    /// 3 for red, green and blue one after the other, and otherwise 1.
    planes: usize,
    /// Bits of a number, below 0 for floating point.
    kind: i32,
    /// What numbers are multiplied by to get values, and what is added.
    scale: [f64; 2],
    /// The number that stands for none.
    blank: Option<f64>,
    data: &'a [u8],
    /// Whether the file is over before all of them.
    short: bool,
}

impl<'a> Image<'a> {
    fn first(bytes: &'a [u8]) -> Result<Image<'a>, Error> {
        let mut rest = bytes;
        let mut packed = false;
        while let Some((header, data)) = Header::new(rest) {
            let count = |name: &str| header.number(name).map(|n| n as usize);
            let axes: Vec<usize> = (1..=count("NAXIS").unwrap_or(0).min(999))
                .map(|i| count(&format!("NAXIS{i}")).unwrap_or(0))
                .collect();
            let kind = header.number("BITPIX").unwrap_or(8.0) as i32;
            let each = kind.unsigned_abs() as usize / 8;
            let image = header.text("XTENSION").is_none_or(|kind| kind == "IMAGE");
            if let [width, height, ref more @ ..] = axes[..]
                && width > 0
                && height > 0
                && image
                && matches!(kind, 8 | 16 | 32 | 64 | -32 | -64)
            {
                let planes = if more.first() == Some(&3) { 3 } else { 1 };
                let all = width
                    .checked_mul(height)
                    .and_then(|n| n.checked_mul(planes * each));
                let all = all.filter(|all| data.len() >= all / 2);
                let all = all.ok_or_else(|| broken("it ends early"))?;
                return Ok(Image {
                    size: [width, height],
                    planes,
                    kind,
                    scale: [("BSCALE", 1.0), ("BZERO", 0.0)]
                        .map(|(name, usual)| header.number(name).unwrap_or(usual)),
                    blank: header.number("BLANK").filter(|_| kind > 0),
                    header,
                    data,
                    short: data.len() < all,
                });
            }
            packed |= header.text("ZIMAGE").as_deref() == Some("T");
            // Tables and the like, whose size every header says the same way.
            let numbers = axes.iter().try_fold(1, |all: usize, &n| all.checked_mul(n));
            let numbers = numbers.filter(|_| !axes.is_empty()).unwrap_or(0);
            let size = numbers
                .saturating_add(count("PCOUNT").unwrap_or(0))
                .saturating_mul(count("GCOUNT").unwrap_or(1))
                .saturating_mul(each);
            let next = size.checked_next_multiple_of(BLOCK);
            rest = next.and_then(|next| data.get(next..)).unwrap_or_default();
        }
        Err(if packed {
            broken("its picture is packed in a table")
        } else {
            broken("there is no picture in it")
        })
    }

    /// One of the values, in the file's order. What there is none of is not a
    /// number.
    fn value(&self, i: usize) -> f64 {
        fn at<const N: usize>(data: &[u8], i: usize) -> Option<[u8; N]> {
            data.as_chunks().0.get(i).copied()
        }
        let v = match self.kind {
            8 => self.data.get(i).map(|&b| f64::from(b)),
            16 => at(self.data, i).map(|b| f64::from(i16::from_be_bytes(b))),
            32 => at(self.data, i).map(|b| f64::from(i32::from_be_bytes(b))),
            64 => at(self.data, i).map(|b| i64::from_be_bytes(b) as f64),
            -32 => at(self.data, i).map(|b| f64::from(f32::from_be_bytes(b))),
            _ => at(self.data, i).map(f64::from_be_bytes),
        };
        v.filter(|_| v != self.blank)
            .map_or(f64::NAN, |v| v * self.scale[0] + self.scale[1])
    }

    /// The values to show as black and as white.
    fn ends(&self) -> [f64; 2] {
        let width = self.size[0];
        let rows = self.size[1] * self.planes;
        let mut some: Vec<f64> = (0..rows)
            .into_par_iter()
            .step_by((rows * width / MANY).max(1))
            .flat_map_iter(|y| (0..width).map(move |x| self.value(y * width + x)))
            .filter(|v| v.is_finite())
            .collect();
        if some.is_empty() {
            return [0.0, 1.0];
        }
        let last = some.len() - 1;
        let mut nth = |part: f64| {
            let i = (last as f64 * part).round() as usize;
            *some.select_nth_unstable_by(i, f64::total_cmp).1
        };
        let ends = [LEFT_OUT, 1.0 - LEFT_OUT].map(&mut nth);
        if ends[0] < ends[1] {
            ends
        } else {
            // Next to all of it is the same.
            [0.0, 1.0].map(nth)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::trial::{numbers, picture, sample};
    use super::*;

    #[test]
    fn the_last_row_is_at_the_top_and_numbers_are_scaled() {
        let head = [
            "SIMPLE  =                    T",
            "BITPIX  =                   16 / whole numbers",
            "NAXIS   =                    2",
            "NAXIS1  =                    2",
            "NAXIS2  =                    2",
            "BZERO   =              3.2768D4",
            "BLANK   =                   -1",
            "INSTRUME= 'Camera 1'           / what took it",
            "END",
        ];
        let mut bytes: Vec<u8> = head.map(|line| format!("{line:80}")).concat().into();
        bytes.resize(BLOCK, b' ');
        for v in [i16::MIN, i16::MAX, -1, 0] {
            bytes.extend(v.to_be_bytes());
        }
        let picture = picture(bytes, "", 0);
        assert_eq!(numbers(&picture), [0, 32768, 0, 65535]);
        assert_eq!(picture.facts.camera.as_deref(), Some("Camera 1"));
    }

    /// The picture is in the second part, and one star in it is brighter
    /// than all the sky by far.
    #[test]
    fn a_star_leaves_the_sky_its_shades() {
        let numbers = numbers(&sample("fits-extension.fits", 0));
        assert_eq!(numbers[21 * 40 + 9], 65535);
        let sky = |x: usize, y: usize| 1000.0 + (x * 3 + (29 - y) * 2) as f64;
        for (x, y) in [(0, 0), (20, 15), (39, 10)] {
            // The two values that astropy cuts at.
            let want = shade(between(sky(x, y), [1006.0, 1172.0]));
            assert_eq!(numbers[y * 40 + x], want);
        }
    }
}
