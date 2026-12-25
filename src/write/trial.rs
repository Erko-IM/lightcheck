//! For the tests of the writers: a sheet of known values, and what is read of
//! it once it is written.

use super::sheet::{Samples, Sheet};
use super::{Plan, find};
use crate::color::Named;
use crate::read::{Ask, Input};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub fn sheet(
    size: [usize; 2],
    channels: usize,
    bits: u32,
    value: impl Fn(usize) -> usize,
) -> Sheet {
    let count = size[0] * size[1] * channels;
    let values = (0..count).map(|i| value(i) % (1 << bits));
    Sheet {
        size,
        channels,
        bits,
        samples: if bits > 8 {
            Samples::Sixteen(values.map(|v| v as u16).collect())
        } else {
            Samples::Eight(values.map(|v| v as u8).collect())
        },
        icc: None,
        cicp: None,
        exif: None,
        xmp: None,
        stays: Duration::ZERO,
        plays: 0,
        next: Vec::new(),
    }
}

pub fn plan(format: &str, lossless: bool) -> Plan {
    Plan {
        lossless,
        ..Plan::new(format)
    }
}

/// Written, read, and made ready to be written again.
pub fn again(sheet: &Sheet, plan: &Plan) -> Sheet {
    let encode = find(&plan.format).unwrap().encode;
    read(encode(sheet, plan, &AtomicBool::new(false)).unwrap(), plan)
}

/// A file made for `plan`, ready to be written again.
pub fn read(bytes: Vec<u8>, plan: &Plan) -> Sheet {
    let kind = find(&plan.format).unwrap();
    let stop = &AtomicBool::new(false);
    let input = Input {
        bytes: Arc::new(bytes),
        end: kind.end.into(),
    };
    let ask = Ask {
        page: 0,
        untagged: Named::Srgb,
        stop,
    };
    let picture = input.read(&ask).unwrap();
    Sheet::new(&picture, plan, kind, 0, stop).unwrap()
}
