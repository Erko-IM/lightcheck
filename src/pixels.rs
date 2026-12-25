//! `--pixels FILE OUT [PAGE] [FRAME]`: a picture as plain numbers, to hold
//! against what another program makes of the same file. OUT gets its light in
//! Rec. 709 primaries, four floats a pixel, and OUT.raw the file's own
//! samples, if it is kept as those.

use crate::color::{self, Named};
use crate::picture::{Full, Picture, Sample};
use crate::read::{Ask, Input};
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

pub fn command(words: &[OsString]) -> ExitCode {
    let number = |i: usize| {
        words
            .get(i)
            .and_then(|w| w.to_str()?.parse().ok())
            .unwrap_or(0)
    };
    let (Some(from), Some(to)) = (words.first(), words.get(1)) else {
        return ExitCode::FAILURE;
    };
    let ask = Ask {
        page: number(2),
        untagged: Named::Srgb,
        stop: &AtomicBool::new(false),
    };
    let picture = match Input::open(Path::new(from), ask.stop).and_then(|input| input.read(&ask)) {
        Ok(picture) => picture,
        Err(why) => {
            println!("{{\"error\": \"{why}\"}}");
            return ExitCode::FAILURE;
        }
    };
    if number(3) >= picture.frames() {
        return ExitCode::FAILURE;
    }
    write(picture.frame(number(3)), &picture, Path::new(to));
    ExitCode::SUCCESS
}

fn write(picture: &Picture, first: &Picture, to: &Path) {
    let [w, h] = picture.size;
    let m = color::multiply(&color::scrgb_from_xyz(), &picture.source.to_xyz);
    let mut light = Vec::with_capacity(w * h * 16);
    let mut row = vec![[0f32; 4]; w];
    for y in 0..h {
        picture.row(0, y, &mut row);
        for p in &row {
            let rgb = color::apply(&m, [p[0].into(), p[1].into(), p[2].into()]);
            light.extend(rgb.iter().flat_map(|&v| (v as f32).to_le_bytes()));
            light.extend(p[3].to_le_bytes());
        }
    }
    std::fs::write(to, light).expect("OUT can be written");
    let kept = match picture.full() {
        Full::Light(_) => "\"light\"".to_string(),
        Full::Coded(coded, _) => {
            let mut raw = Vec::new();
            for y in 0..h {
                let row = coded.raw(0, y, w);
                if coded.sample == Sample::U16Swapped {
                    raw.extend(row.as_chunks().0.iter().flat_map(|[a, b]| [*b, *a]));
                } else {
                    raw.extend(row);
                }
            }
            let name = format!("{}.raw", to.display());
            std::fs::write(name, raw).expect("OUT.raw can be written");
            format!(
                "\"{:?}\", \"colors\": {}, \"channels\": {}, \"alpha\": \"{:?}\"",
                coded.sample, coded.colors, coded.channels, coded.alpha
            )
        }
    };
    println!(
        "{{\"w\": {w}, \"h\": {h}, \"format\": \"{}\", \"bits\": {}, \"float\": {}, \"turn\": {}, \
         \"pages\": {}, \"frames\": {}, \"stays\": {}, \"peak\": {:.3}, \"source\": {:?}, \"icc\": {}, \"exif\": {}, \
         \"xmp\": {}, \"kept\": {kept}}}",
        picture.format,
        picture.bits,
        picture.float,
        picture.turn.exif(),
        first.pages,
        first.frames(),
        picture.stays.as_millis(),
        picture.peak,
        picture.source.name,
        matches!(picture.source.said, color::Said::Icc(_)),
        picture.exif.as_ref().map_or(0, Vec::len),
        picture.xmp.as_ref().map_or(0, Vec::len),
    );
}
