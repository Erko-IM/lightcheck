//! For the tests of readers: pictures out of testdata, and their numbers.

use super::{Ask, Input};
use crate::color::Named;
use crate::picture::{Full, Picture, Sample};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// A page of a file that would be named with `end`.
pub fn picture(bytes: Vec<u8>, end: &str, page: usize) -> Picture {
    let ask = Ask {
        page,
        untagged: Named::Srgb,
        stop: &AtomicBool::new(false),
    };
    let input = Input {
        bytes: Arc::new(bytes),
        end: end.into(),
    };
    input.read_here(&ask).unwrap()
}

/// A page of a file in testdata.
pub fn sample(name: &str, page: usize) -> Picture {
    let path = format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"));
    let (_, end) = name.rsplit_once('.').unwrap();
    picture(std::fs::read(path).unwrap(), end, page)
}

/// What a picture is made of, sample by sample from the first row on.
pub fn numbers(picture: &Picture) -> Vec<u16> {
    let Full::Coded(coded, _) = picture.full() else {
        panic!("there is a curve for each colour");
    };
    let [width, height] = picture.size;
    let bytes = (0..height).flat_map(|y| coded.raw(0, y, width)).copied();
    if coded.sample == Sample::U8 {
        return bytes.map(u16::from).collect();
    }
    let bytes: Vec<u8> = bytes.collect();
    let (pairs, _) = bytes.as_chunks();
    pairs.iter().map(|&v| u16::from_le_bytes(v)).collect()
}
