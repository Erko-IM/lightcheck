//! JPEG 2000. The picture's own values are coded, and a profile says what
//! they mean. All of it is one tile, as the edges of several would show.

use super::Plan;
use super::sheet::{Samples, Sheet};
use moxcms::{ColorProfile, ToneReprCurve};
use primejpeg::decode::{Component, Image};
use primejpeg::encode::{Coding, Options, Override, encode_rows_to};
use primejpeg::io::{self, rows::RowSource};
use std::sync::atomic::{AtomicBool, Ordering};

/// JPEG's qualities and the format's own that look the same, by SSIMULACRA2
/// on photos and a screenshot.
const SAME: &[[f32; 2]] = &[
    [1.0, 1.0],
    [30.0, 32.0],
    [50.0, 55.0],
    [70.0, 77.0],
    [80.0, 88.0],
    [90.0, 94.0],
    [95.0, 96.5],
    [100.0, 100.0],
];

/// What a photo's details are called, those of a file the least of readers
/// know them by.
const EXIF: &[u8; 16] = b"JpgTiffExif->JP2";
const XMP: &[u8; 16] = b"\xbe\x7a\xcf\xcb\x97\xa9\x42\xe8\x9c\x71\x99\x94\x91\xe3\xaf\xac";

pub fn encode(sheet: &Sheet, plan: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    if sheet.icc.is_none() && sheet.cicp.is_some_and(|said| said != [1, 13]) {
        return Err("JPEG 2000 has no name for the colour space it is in".into());
    }
    let [width, height] = sheet.size.map(|side| side as u32);
    let component = Component {
        width,
        height,
        precision: sheet.bits as u8,
        signed: false,
        data: Vec::new(),
    };
    let image = Image {
        components: vec![component; sheet.channels],
    };
    let alpha = sheet.channels == 4;
    // What is opaque stays so, whatever the colours lose.
    let exact = Override {
        tile: None,
        component: Some(3),
        coding: Coding {
            reversible: Some(true),
            ..Coding::default()
        },
    };
    let options = Options {
        reversible: plan.lossless,
        qfactor: (!plan.lossless).then(|| plan.quality_by(SAME).into()),
        overrides: if alpha { vec![exact] } else { Vec::new() },
        alpha,
        icc: (sheet.icc.as_ref()).map(|icc| with_tables(icc).unwrap_or_else(|| icc.clone())),
        boxes: details(sheet),
        ..Options::default()
    };
    let mut rows = Rows {
        sheet,
        stop,
        layout: image.components.clone(),
        had: vec![0; sheet.channels],
    };
    let mut out = Vec::new();
    // The encoder starts threads of its own unless it is called from one of
    // those that are there.
    let done = rayon::scope(|_| encode_rows_to(&mut rows, &options, Some(&image), &mut out));
    if stop.load(Ordering::Relaxed) {
        return Err("stopped".into());
    }
    done.map_err(|e| e.to_string())?;
    Ok(out)
}

/// The profile with tables for its curves, if they are formulas: the format's
/// own rules are older than those, and macOS opens no file that has one.
fn with_tables(icc: &[u8]) -> Option<Vec<u8>> {
    let mut profile = ColorProfile::new_from_slice(icc).ok()?;
    let curves = [
        &mut profile.red_trc,
        &mut profile.green_trc,
        &mut profile.blue_trc,
        &mut profile.gray_trc,
    ];
    let mut formulas = (curves.into_iter().flatten())
        .filter(|curve| matches!(curve, ToneReprCurve::Parametric(_)))
        .peekable();
    formulas.peek()?;
    for curve in formulas {
        let light = curve.make_linear_evaluator().ok()?;
        let step = |i: u16| (light.evaluate_value(f32::from(i) / 1023.0) * 65535.0).round() as u16;
        *curve = ToneReprCurve::Lut((0..1024).map(step).collect());
    }
    profile.encode().ok()
}

/// The boxes for a photo's details.
fn details(sheet: &Sheet) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in [(EXIF, &sheet.exif), (XMP, &sheet.xmp)] {
        if let Some(data) = data
            && let Ok(size) = u32::try_from(data.len() + 24)
        {
            out.extend(size.to_be_bytes());
            out.extend(b"uuid");
            out.extend(name);
            out.extend(data);
        }
    }
    out
}

/// The sheet as the encoder takes it, some rows of a channel at a time.
struct Rows<'a> {
    sheet: &'a Sheet,
    stop: &'a AtomicBool,
    layout: Vec<Component>,
    /// How many of each channel's it had.
    had: Vec<usize>,
}

impl RowSource for Rows<'_> {
    fn layout(&self) -> &[Component] {
        &self.layout
    }

    fn samples(&self) -> io::Samples {
        io::Samples::Int
    }

    fn read(&mut self, c: usize, rows: u32, out: &mut Vec<i32>) -> primejpeg::Result<u32> {
        // Any error makes it stop.
        if self.stop.load(Ordering::Relaxed) {
            return Err(primejpeg::Error::Rewind);
        }
        fn take<T: Copy + Into<i32>>(from: &[T], c: usize, all: usize, out: &mut Vec<i32>) {
            out.extend(from.chunks_exact(all).map(|pixel| pixel[c].into()));
        }
        let first = self.had[c];
        let end = (first + rows as usize).min(self.sheet.size[1]);
        let part = first * self.sheet.row()..end * self.sheet.row();
        out.clear();
        match &self.sheet.samples {
            Samples::Eight(samples) => take(&samples[part], c, self.had.len(), out),
            Samples::Sixteen(samples) => take(&samples[part], c, self.had.len(), out),
            Samples::Float(_) => return Err(primejpeg::Error::Rewind),
        }
        self.had[c] = end;
        Ok((end - first) as u32)
    }

    fn rewind(&mut self) -> primejpeg::Result<()> {
        self.had.fill(0);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{Kind, Named, Source};
    use crate::write::trial::{again, plan, sheet};

    #[test]
    fn without_loss_every_value_comes_back() {
        for size in [[1, 1], [1, 7], [9, 2], [65, 33], [300, 129]] {
            for (i, bits) in [8, 10, 12, 16].repeat(3).into_iter().enumerate() {
                let channels = [1, 3, 4][i / 4];
                let sheet = sheet(size, channels, bits, |i| i * i / 3 + i * 7919);
                let again = again(&sheet, &plan("jp2", true));
                assert_eq!((again.size, again.channels), (size, channels));
                assert_eq!((again.bits, &again.samples), (bits, &sheet.samples));
            }
        }
    }

    #[test]
    fn a_profile_and_details_go_along() {
        for (lossless, channels) in [(true, 3), (true, 4), (false, 3), (false, 4)] {
            let mut sheet = sheet([20, 11], channels, 8, |i| i % 251);
            sheet.icc = Some(tables(Named::AdobeRgb));
            sheet.exif = Some(b"II*\0\x08\0\0\0\0\0\0\0\0\0".to_vec());
            sheet.xmp = Some(b"<x:xmpmeta/>".to_vec());
            let again = again(&sheet, &plan("jp2", lossless));
            assert_eq!(again.icc, sheet.icc);
            assert!(again.exif.is_some());
            assert_eq!(again.xmp, sheet.xmp);
        }
    }

    fn tables(space: Named) -> Vec<u8> {
        with_tables(&space.profile().encode().unwrap()).unwrap()
    }

    #[test]
    fn a_curve_as_a_table_gives_the_same_light() {
        for space in [Named::DisplayP3, Named::AdobeRgb, Named::Rec2020] {
            let made = tables(space);
            assert!(!made.windows(4).any(|part| part == b"para"));
            // One that has no formulas is left as it is.
            assert!(with_tables(&made).is_none());
            let (from, to) = (Source::named(space), Source::from_icc(&made).unwrap());
            let light = |source: &Source, v: f32| match &source.kind {
                Kind::Curves(curves) => curves[1].at(v),
                Kind::Table(_) => panic!("a table of colours"),
            };
            for i in 0..=1000 {
                let v = i as f32 / 1000.0;
                let off = light(&from, v) - light(&to, v);
                assert!(off.abs() < 2e-5, "{} at {v}: {off}", space.name());
            }
        }
    }

    #[test]
    fn with_loss_values_stay_about_what_they_are() {
        for (channels, bits) in [(1, 8), (3, 8), (4, 8), (3, 16), (4, 16)] {
            let unit = (1 << bits) / 256;
            let value = |i: usize| (60 + i / channels % 64 + 40 * (i % channels)) * unit;
            let sheet = sheet([64, 32], channels, bits, value);
            let again = again(&sheet, &plan("jp2", false));
            let values: Vec<usize> = match &again.samples {
                Samples::Eight(values) => values.iter().map(|&v| v.into()).collect(),
                Samples::Sixteen(values) => values.iter().map(|&v| v.into()).collect(),
                Samples::Float(_) => unreachable!("these are whole numbers"),
            };
            assert_eq!(values.len(), 64 * 32 * channels);
            for (i, got) in values.into_iter().enumerate() {
                let most = if i % channels == 3 { 0 } else { 4 * unit };
                assert!(got.abs_diff(value(i)) <= most, "{got} for {}", value(i));
            }
        }
    }
}
