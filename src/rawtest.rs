//! Raw files as cameras wrote them, held against what they gave when they were
//! looked at. They are too large for the repository: `make raws` fetches those
//! that testdata/raw.txt lists.

use crate::broken::{damaged, read};
use crate::color::{Named, Screen, apply};
use crate::picture::Picture;
use std::ops::Range;
use std::path::Path;

/// The name of each, what is in it, and what the list says it gives.
fn listed() -> Vec<(&'static str, Vec<u8>, Vec<&'static str>)> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/raw");
    let lines = include_str!("../testdata/raw.txt").lines();
    lines
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let file = std::fs::read(folder.join(words[1]));
            let file = file.unwrap_or_else(|e| panic!("{}: {e}; make raws gets it", words[1]));
            (words[1], file, words[3..].to_vec())
        })
        .collect()
}

fn end(name: &str) -> &str {
    name.rsplit('.').next().unwrap()
}

/// How much a pixel differs from the one beside it, in thousandths of the
/// light there is, and the mean colour of each of six parts, the upper three
/// first, in sRGB. The colours alone are blind to pixels in the wrong order.
fn seen(picture: &Picture) -> (f64, [[u8; 3]; 6]) {
    let [w, h] = picture.size;
    let (mut steps, mut all) = (0f64, 0f64);
    let mut sums = [[0f64; 4]; 6];
    let mut row = vec![[0f32; 4]; w];
    for y in 0..h {
        picture.row(0, y, &mut row);
        for (x, p) in row.iter().enumerate() {
            let sum = &mut sums[y * 2 / h * 3 + x * 3 / w];
            for (sum, v) in sum.iter_mut().zip(p) {
                *sum += f64::from(*v);
            }
            steps += f64::from((p[1] - row[x.max(1) - 1][1]).abs());
            all += f64::from(p[1]);
        }
    }
    let screen = Screen::named(Named::Srgb);
    // The alpha, which is 1 all over, has counted the pixels.
    let colors = sums.map(|[r, g, b, count]| {
        let mean = [r, g, b].map(|sum| sum / count);
        let seen = screen.encode(apply(&picture.source.to_xyz, mean));
        seen.map(|v| (v * 255.0).round() as u8)
    });
    (steps / all * 1000.0, colors)
}

/// How much the outermost pixels differ from those next to them towards the
/// middle, over how much pixels further in do: the least of the four sides. It
/// is 0 where the picture ends sooner and its last pixel is repeated.
fn edge(picture: &Picture) -> f64 {
    let [w, h] = picture.size;
    let seen = |x: usize, y: usize| {
        let mut pixel = [[0f32; 4]];
        picture.row(x, y, &mut pixel);
        f64::from(pixel[0][1].max(0.0)).cbrt()
    };
    let steps = |side: usize, far: Range<usize>| {
        let long = if side < 2 { h } else { w };
        let at = |far: usize, along: usize| match side {
            0 => seen(far, along),
            1 => seen(w - 1 - far, along),
            2 => seen(along, far),
            _ => seen(along, h - 1 - far),
        };
        let count = (far.len() * long) as f64;
        let step = |far: usize| (0..long).map(move |i| (at(far, i) - at(far + 1, i)).abs());
        far.flat_map(step).sum::<f64>() / count
    };
    let sides = (0..4).map(|side| steps(side, 0..4) / steps(side, 32..64));
    sides.fold(f64::MAX, f64::min)
}

#[test]
#[ignore = "takes raw files, which make raws fetches"]
fn raw_files_come_out_as_when_they_were_looked_at() {
    let mut wrong = String::new();
    for (name, file, want) in listed() {
        let (picture, said) = read(file, end(name)).expect("no panic").expect(name);
        assert!(!picture.short, "{name} is whole");
        assert!(said.is_none_or(|size| size == picture.size), "{name}");
        assert!(picture.facts.camera.is_some(), "{name} names its camera");
        let (detail, colors) = seen(&picture);
        let [w, h] = picture.size;
        let mut got = vec![
            format!("{w}x{h}"),
            picture.turn.exif().to_string(),
            picture.bits.to_string(),
            if said.is_some() { "preview" } else { "none" }.to_string(),
            format!("{detail:.1}"),
        ];
        got.extend(colors.map(|[r, g, b]| format!("{r:02x}{g:02x}{b:02x}")));
        // Processors round differently.
        let near = |(i, (want, got)): (usize, (&&str, &String))| match i {
            0..4 => want == got,
            4 => (want.parse().unwrap_or(0.0) / detail - 1.0).abs() < 0.01,
            _ => {
                let [want, got] = [*want, got].map(|v| u32::from_str_radix(v, 16).unwrap());
                (0..3).all(|c| (want >> (8 * c) & 255).abs_diff(got >> (8 * c) & 255) <= 1)
            }
        };
        if want.len() != got.len() || !want.iter().zip(&got).enumerate().all(near) {
            let (got, want) = (got.join(" "), want.join(" "));
            wrong += &format!("\n{name} gives {got}\n{:1$} not {want}", "", name.len() + 2);
        }
        let edge = edge(&picture);
        if edge < 0.25 {
            wrong += &format!("\n{name} has an edge with nothing in it ({edge:.2})");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
#[ignore = "takes raw files, which make raws fetches"]
fn a_damaged_raw_file_is_an_error_and_never_a_crash() {
    for (name, good, _) in listed() {
        for seed in 0..6 {
            let result = read(damaged(&good, seed), end(name));
            assert!(result.is_ok(), "{name} panics on {seed}");
        }
    }
}
