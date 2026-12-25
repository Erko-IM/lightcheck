//! JPEG XL. With some loss, a space the format has a name for is coded as
//! light in the format's own colours, which takes the least room. In any
//! other, only told by a profile, the picture's own values are coded, as a
//! viewer that knows nothing of profiles could not turn them back.

use super::Plan;
use super::sheet::{Samples, Sheet};
use crate::color::{Kind, Named, Source};
use jixel::{
    CodingTransform, ColorEncoding, EncodeConfig, Primaries, RenderingIntent, TransferFunction,
    WhitePoint,
};
use std::sync::atomic::{AtomicBool, Ordering};

/// JPEG's qualities and the distances from the picture, as this format counts
/// them, that look the same, by SSIMULACRA2 on photos and a screenshot.
const SAME: &[[f32; 2]] = &[
    [1.0, 15.0],
    [30.0, 4.4],
    [50.0, 2.5],
    [70.0, 1.65],
    [80.0, 1.25],
    [90.0, 0.7],
    [95.0, 0.45],
    [100.0, 0.1],
];

/// What a file made of boxes starts with.
const START: &[u8] = b"\0\0\0\x0cJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ";

pub fn encode(sheet: &Sheet, plan: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let mut config = EncodeConfig::default()
        .with_num_threads(rayon::current_num_threads())
        .with_lossless(plan.lossless)
        .with_distance(plan.quality_by(SAME))
        .with_alpha_distance(0.0);
    let (mut space, mut icc) = (named(sheet, plan), sheet.icc.clone());
    // Pixels without a colour are kept as greys unless there is a profile, and
    // greys with alpha are what macOS doesn't open.
    let greys = plan.lossless && sheet.channels == 4 && gray(&sheet.samples);
    if greys && (icc.is_some() || space.is_none()) {
        space = None;
        icc = icc.or_else(|| Named::Srgb.profile().encode().ok());
    }
    match (space, icc) {
        (Some(space), _) => config = config.with_color_encoding(space),
        (None, Some(icc)) => {
            config = config
                .with_icc_profile(icc)
                .with_coding_transform(CodingTransform::YCbCr);
        }
        (None, None) if sheet.cicp.is_some() => {
            return Err("JPEG XL has no name for the colour space it is in".into());
        }
        // Said nowhere, it is sRGB here as well.
        (None, None) => {}
    }
    let [w, h] = sheet.size;
    let file = match &sheet.samples {
        Samples::Eight(samples) => {
            let write = match sheet.channels {
                1 => jixel::encode_image_gray,
                3 => jixel::encode_image,
                _ => jixel::encode_image_with_alpha,
            };
            write(samples, w, h, &config)
        }
        Samples::Sixteen(samples) => {
            let write = match (sheet.channels, sheet.bits) {
                (1, 10) => jixel::encode_image_gray_10bit,
                (1, 12) => jixel::encode_image_gray_12bit,
                (1, _) => jixel::encode_image_gray_16bit,
                (3, 10) => jixel::encode_image_10bit,
                (3, 12) => jixel::encode_image_12bit,
                (3, _) => jixel::encode_image_16bit,
                (_, 10) => jixel::encode_image_with_alpha_10bit,
                (_, 12) => jixel::encode_image_with_alpha_12bit,
                _ => jixel::encode_image_with_alpha_16bit,
            };
            write(samples, w, h, &config)
        }
        Samples::Float(_) => return Err("JPEG XL is written in whole numbers".into()),
    };
    if stop.load(Ordering::Relaxed) {
        return Err("stopped".into());
    }
    let file = file.map_err(|e| e.to_string())?;
    Ok(with_details(file, sheet))
}

/// The file with a photo's details in it, in front of the picture, as macOS
/// takes no notice of what comes last.
fn with_details(file: Vec<u8>, sheet: &Sheet) -> Vec<u8> {
    let details = [
        // It says first how far on it starts.
        (
            b"Exif",
            sheet.exif.as_ref().map(|e| [&[0; 4], &e[..]].concat()),
        ),
        (b"xml ", sheet.xmp.clone()),
    ];
    if details.iter().all(|(_, data)| data.is_none()) {
        return file;
    }
    // A picture that has to say what it needs of a reader is in a box already.
    let bare = file.starts_with(&[0xff, 0x0a]);
    let at = file.windows(4).position(|name| name == b"jxlc");
    let at = at.filter(|_| !bare).map_or(0, |at| at - 4);
    let mut out = Vec::with_capacity(file.len() + 1024);
    out.extend(if bare { START } else { &file[..at] });
    for (name, data) in details {
        if let Some(data) = data {
            boxed(&mut out, name, &data);
        }
    }
    if bare {
        boxed(&mut out, b"jxlc", &file);
    } else {
        out.extend(&file[at..]);
    }
    out
}

fn boxed(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    // One that says it has no size goes on to the end.
    let size = u32::try_from(data.len() + 8).unwrap_or(0);
    out.extend(size.to_be_bytes());
    out.extend(name);
    out.extend(data);
}

/// Whether no pixel of four samples has a colour.
fn gray(samples: &Samples) -> bool {
    fn all<T: PartialEq>(samples: &[T]) -> bool {
        let mut pixels = samples.as_chunks::<4>().0.iter();
        pixels.all(|p| p[0] == p[1] && p[1] == p[2])
    }
    match samples {
        Samples::Eight(samples) => all(samples),
        Samples::Sixteen(samples) => all(samples),
        Samples::Float(samples) => all(samples),
    }
}

/// The picture's space as the format can name it. Without loss, a profile is
/// better left as it is.
fn named(sheet: &Sheet, plan: &Plan) -> Option<ColorEncoding> {
    let [primaries, transfer] = match (&sheet.cicp, &sheet.icc) {
        (Some(cicp), _) => *cicp,
        (None, Some(icc)) if !plan.lossless => points(icc)?,
        _ => return None,
    };
    let (white_point, primaries) = match primaries {
        1 => (WhitePoint::D65, Primaries::Bt709),
        9 => (WhitePoint::D65, Primaries::Bt2020),
        11 => (WhitePoint::Dci, Primaries::Smpte431),
        12 => (WhitePoint::D65, Primaries::Smpte431),
        _ => return None,
    };
    // Not Rec. 709's curve, which macOS takes for another one.
    let transfer = match transfer {
        8 => TransferFunction::Linear,
        13 => TransferFunction::Srgb,
        16 => TransferFunction::Smpte2084,
        18 => TransferFunction::Hlg,
        _ => return None,
    };
    Some(ColorEncoding {
        white_point,
        primaries,
        transfer,
        rendering_intent: RenderingIntent::Relative,
    })
}

/// The code points for the space a profile is of, if there are any.
fn points(icc: &[u8]) -> Option<[u8; 2]> {
    let space = Source::from_icc(icc)?;
    let Kind::Curves(curves) = &space.kind else {
        return None;
    };
    let same = |[primaries, transfer]: &[u8; 2]| {
        let Some(other) = Source::from_cicp(*primaries, *transfer) else {
            return false;
        };
        let Kind::Curves([curve, ..]) = &other.kind else {
            return false;
        };
        let mut colors = space
            .to_xyz
            .iter()
            .flatten()
            .zip(other.to_xyz.iter().flatten());
        let steps = (0..=64).map(|i| i as f32 / 64.0);
        colors.all(|(a, b)| (a - b).abs() < 1e-3)
            && steps
                .flat_map(|v| curves.iter().map(move |c| (c.at(v), v)))
                .all(|(light, v)| (light - curve.at(v)).abs() < 3e-4)
    };
    [[1, 13], [12, 13], [9, 13]].into_iter().find(same)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::write::trial::{again, plan, sheet};

    #[test]
    fn without_loss_every_value_comes_back() {
        for size in [[1, 1], [1, 7], [9, 2], [65, 33], [300, 9]] {
            for (i, bits) in [8, 12, 16].repeat(3).into_iter().enumerate() {
                let channels = [1, 3, 4][i / 3];
                let sheet = sheet(size, channels, bits, |i| i * i / 3 + i * 7919);
                let again = again(&sheet, &plan("jxl", true));
                assert_eq!((again.size, again.channels), (size, channels));
                assert_eq!((again.bits, &again.samples), (bits, &sheet.samples));
            }
        }
    }

    #[test]
    fn a_profile_and_details_go_along() {
        for (lossless, channels) in [(true, 3), (true, 4), (false, 3), (false, 4)] {
            let mut sheet = sheet([20, 11], channels, 8, |i| i % 251);
            sheet.icc = Named::AdobeRgb.profile().encode().ok();
            sheet.exif = Some(b"II*\0\x08\0\0\0\0\0\0\0\0\0".to_vec());
            sheet.xmp = Some(b"<x:xmpmeta/>".to_vec());
            let again = again(&sheet, &plan("jxl", lossless));
            assert_eq!(again.icc, sheet.icc);
            assert!(again.exif.is_some());
            assert_eq!(again.xmp, sheet.xmp);
        }
    }

    /// Whichever way the space is said, and whatever that has the encoder do.
    #[test]
    fn with_loss_colours_stay_what_they_are() {
        let icc = |space: Named| space.profile().encode().ok();
        for (icc, cicp, said) in [
            (None, None, None),
            (icc(Named::DisplayP3), None, Some([12, 13])),
            (icc(Named::Rec2020), None, None),
            (icc(Named::ProPhoto), None, None),
            (None, Some([9, 16]), Some([9, 16])),
            (None, Some([12, 18]), Some([12, 18])),
        ] {
            let pixel = |x: usize, y: usize| [560 + x, 440 + y * 2, 500 + x * y / 32];
            let value = |i: usize| pixel(i / 3 % 64, i / 192)[i % 3];
            let mut sheet = sheet([64, 32], 3, 10, value);
            sheet.icc = icc;
            sheet.cicp = cicp;
            let again = again(&sheet, &plan("jxl", false));
            assert_eq!(again.cicp, said);
            let Samples::Sixteen(values) = &again.samples else {
                panic!("10 bits take two bytes")
            };
            let top = ((1u32 << again.bits) - 1) as f32;
            for (i, got) in values.iter().enumerate() {
                let got = f32::from(*got) / top * 1023.0;
                let want = value(i) as f32;
                assert!((got - want).abs() < 16.0, "{got} for {want}, {said:?}");
            }
        }
    }

    #[test]
    fn greys_with_alpha_have_the_profile_that_keeps_them_colours() {
        let value = |i: usize| if i % 4 == 3 { i } else { i / 4 * 5 };
        let sheet = sheet([30, 20], 4, 8, value);
        let again = again(&sheet, &plan("jxl", true));
        assert_eq!(again.samples, sheet.samples);
        assert!(again.icc.is_some());
    }
}
