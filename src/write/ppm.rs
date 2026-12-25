//! PPM, and greys as its sibling PGM: a line of text, then the samples.

use super::Plan;
use super::sheet::{Samples, Sheet};
use rayon::prelude::*;
use std::sync::atomic::AtomicBool;

pub fn encode(sheet: &Sheet, _: &Plan, _: &AtomicBool) -> Result<Vec<u8>, String> {
    let kind = if sheet.channels == 1 { "P5" } else { "P6" };
    let [w, h] = sheet.size;
    let head = |top: u16| format!("{kind}\n{w} {h}\n{top}\n").into_bytes();
    match &sheet.samples {
        Samples::Eight(samples) => Ok([&head(255), &samples[..]].concat()),
        Samples::Sixteen(samples) => {
            let mut out = head(65535);
            let start = out.len();
            out.resize(start + samples.len() * 2, 0);
            let places = out[start..].as_chunks_mut().0;
            let pairs = places.par_iter_mut().zip(samples).with_min_len(1 << 16);
            pairs.for_each(|(to, v)| *to = v.to_be_bytes());
            Ok(out)
        }
        Samples::Float(_) => Err("PPM has no floating point".into()),
    }
}
