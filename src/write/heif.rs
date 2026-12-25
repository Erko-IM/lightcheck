//! HEIC and AVIF: a picture coded as a frame of HEVC or AV1, in the box they
//! share.
//!
//! HEIC is written as phones do it, since that is what everything opens: in
//! tiles, with a colour for every 2 by 2 pixels. AVIF is written as a single
//! frame, because not every browser puts tiles together.

mod planes;

use super::Plan;
use super::sheet::Sheet;
use heifer_av1_enc::encoder::{self as av1, encode_image};
use heifer_hevc_enc::encoder::{self as hevc, EncodedPicture, encode_picture16_with};
use heifer_isobmff::ItemId;
use heifer_isobmff::boxes::{Av1Config, ColorInfo, HevcConfig};
use heifer_isobmff::writer::{ALPHA_URN, Av1ImageSpec, HeifWriter, ImageSpec};
use planes::{Colors, Part, weights};
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// The side of a phone's tiles.
const TILE: usize = 512;

/// More tiles than this, and some readers take the file for a bad one.
const TILES: usize = 400;

/// JPEG's qualities and HEVC's QPs that look the same, by SSIMULACRA2 on
/// photos and a screenshot. 6 less are steps half as wide.
const HEVC: &[[f32; 2]] = &[
    [1.0, 48.0],
    [10.0, 43.0],
    [30.0, 34.0],
    [50.0, 29.0],
    [70.0, 26.0],
    [80.0, 23.0],
    [90.0, 17.0],
    [95.0, 12.0],
    [100.0, 4.0],
];

/// The same for places in AV1's table of steps, of which 0 loses nothing.
const AV1: &[[f32; 2]] = &[
    [1.0, 240.0],
    [10.0, 205.0],
    [30.0, 152.0],
    [50.0, 121.0],
    [70.0, 92.0],
    [80.0, 66.0],
    [90.0, 34.0],
    [95.0, 19.0],
    [100.0, 1.0],
];

pub fn heic(sheet: &Sheet, plan: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    if sheet.size.iter().any(|&side| side > 65_535) {
        return Err("HEIC can't be wider or higher than 65535 pixels".into());
    }
    let step = plan.quality_by(HEVC).round() as u8;
    let cut = Cut::new(sheet.size);
    let mut file = HeifWriter::new();
    let tiles = cut.encode(sheet, false, step, stop)?;
    let image = cut.add(&mut file, sheet, false, &tiles);
    if sheet.channels == 4 {
        let tiles = cut.encode(sheet, true, step, stop)?;
        let alpha = cut.add(&mut file, sheet, true, &tiles);
        file.add_reference(*b"auxl", alpha, &[image]);
    }
    file.set_primary(image);
    details(&mut file, image, sheet);
    Ok(file.finish())
}

/// How a picture is cut into tiles. A small one stays in one piece.
struct Cut {
    each: [usize; 2],
    across: usize,
    down: usize,
}

impl Cut {
    fn new([w, h]: [usize; 2]) -> Cut {
        // Pixels that share a colour come in pairs.
        let mut each = [w, h].map(|side| side.next_multiple_of(2));
        if w.max(h) > TILE * 2 {
            each = [TILE; 2];
        }
        loop {
            let (across, down) = (w.div_ceil(each[0]), h.div_ceil(each[1]));
            // The file has one byte for how many there are each way.
            if across * down <= TILES && across.max(down) <= 256 {
                return Cut { each, across, down };
            }
            each = each.map(|side| side * 2);
        }
    }

    fn whole(&self) -> bool {
        self.across * self.down == 1
    }

    /// Codes a sheet's colours, or how see-through they are, tile by tile.
    fn encode(
        &self,
        sheet: &Sheet,
        alpha: bool,
        step: u8,
        stop: &AtomicBool,
    ) -> Result<Vec<EncodedPicture>, String> {
        let said @ [.., matrix] = said(sheet, None);
        let threads = if self.whole() {
            rayon::current_num_threads()
        } else {
            1
        };
        let config = hevc::EncoderConfig::default()
            .with_qp(step)
            .with_colour(said.into())
            .with_speed(hevc::SpeedPreset::Fast)
            .with_threads(threads);
        let format = if alpha {
            hevc::ChromaFormat::Monochrome
        } else {
            hevc::ChromaFormat::Chroma420
        };
        let options = hevc::CodingOptions::new(format, false);
        let one = |i: usize| {
            if stop.load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            let (x, y) = (i % self.across, i / self.across);
            let part = Part {
                sheet,
                at: [x * self.each[0], y * self.each[1]],
                size: self.each,
            };
            let [light, blue, red] = if alpha {
                [part.channel(3)?, Vec::new(), Vec::new()]
            } else {
                part.split(Colors::First, weights(matrix))?
            };
            let planes = hevc::Planes16 {
                y: &light,
                chroma: (!alpha).then_some((&blue, &red)),
                bit_depth: sheet.bits as u8,
            };
            let [w, h] = self.each.map(|side| side as u32);
            encode_picture16_with(w, h, planes, &options, &config).map_err(|e| e.to_string())
        };
        let tiles = 0..self.across * self.down;
        tiles.into_par_iter().with_max_len(1).map(one).collect()
    }

    /// Puts what `encode` made into the file, and says as which item.
    fn add(
        &self,
        file: &mut HeifWriter,
        sheet: &Sheet,
        alpha: bool,
        tiles: &[EncodedPicture],
    ) -> ItemId {
        let size = sheet.size.map(|side| side as u32);
        let color = (!alpha).then(|| nclx(said(sheet, None)));
        let kind = alpha.then_some(ALPHA_URN);
        let mut ids: Vec<ItemId> = Vec::with_capacity(tiles.len() + 1);
        for tile in tiles {
            let config = HevcConfig::new(
                tile.profile_idc,
                tile.level_idc,
                tile.chroma_format,
                sheet.bits as u8,
                tile.parameter_sets.clone(),
            );
            let mut image = ImageSpec::new(tile.width, tile.height, config, &tile.slices);
            image.color = color.clone();
            image.hidden = alpha || !self.whole();
            if self.whole() {
                image.auxiliary_type = kind;
                image.crop = (self.each != sheet.size).then_some(size.into());
            }
            ids.push(file.add_image(&image));
        }
        if !self.whole() {
            let (down, across) = (self.down as u16, self.across as u16);
            let [w, h] = size;
            ids.push(file.add_grid(down, across, w, h, &ids, color.as_ref(), kind));
        }
        if let (Some(icc), false) = (&sheet.icc, alpha) {
            for &id in &ids {
                file.add_icc_profile(id, icc);
            }
        }
        ids[ids.len() - 1]
    }
}

pub fn avif(sheet: &Sheet, plan: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    if sheet.size.iter().any(|&side| side > 65_535) {
        return Err("AVIF can't be wider or higher than 65535 pixels".into());
    }
    let (step, colors) = match (plan.lossless, plan.quality) {
        (true, _) => (0.0, Colors::Exact),
        (false, 90..) => (plan.quality_by(AV1), Colors::Own),
        (false, _) => (plan.quality_by(AV1), Colors::Middle),
    };
    let step = step.round() as u8;
    let colors = (sheet.channels > 1).then_some(colors);
    let picture = frame(sheet, colors, 0, step)?;
    let mut file = HeifWriter::new();
    let mut image = av1_image(&picture);
    image.color = Some(nclx(said(sheet, colors)));
    let id = file.add_av1_image(&image);
    if let Some(icc) = &sheet.icc {
        file.add_icc_profile(id, icc);
    }
    if sheet.channels == 4 {
        if stop.load(Ordering::Relaxed) {
            return Err("stopped".into());
        }
        file.add_av1_alpha(id, &av1_image(&frame(sheet, None, 3, step)?));
    }
    details(&mut file, id, sheet);
    Ok(file.finish())
}

/// Codes a sheet's colours as one frame, or one of its channels alone.
fn frame(
    sheet: &Sheet,
    colors: Option<Colors>,
    channel: usize,
    step: u8,
) -> Result<av1::EncodedImage, String> {
    let said @ [.., matrix] = said(sheet, colors);
    let part = Part {
        sheet,
        at: [0, 0],
        size: sheet.size,
    };
    let [light, blue, red] = match colors {
        None => [part.channel(channel)?, Vec::new(), Vec::new()],
        Some(colors) => part.split(colors, weights(matrix))?,
    };
    let planes = av1::Planes {
        y: &light,
        chroma: colors.map(|_| (&blue[..], &red[..])),
        bit_depth: sheet.bits as u8,
    };
    let config = av1::EncoderConfig::default()
        .with_base_q_idx(step)
        .with_chroma_format(match colors {
            None => av1::ChromaFormat::Monochrome,
            Some(Colors::Middle | Colors::First) => av1::ChromaFormat::Yuv420,
            Some(Colors::Own | Colors::Exact) => av1::ChromaFormat::Yuv444,
        })
        .with_full_range(true)
        .with_colour(said.into())
        .with_speed(av1::SpeedPreset::Fast)
        .with_threads(rayon::current_num_threads());
    let [w, h] = sheet.size.map(|side| side as u32);
    encode_image(w, h, planes, &config).map_err(|e| e.to_string())
}

fn av1_image(image: &av1::EncodedImage) -> Av1ImageSpec<'_> {
    let config = Av1Config::new(
        image.profile,
        image.level_idx,
        image.bit_depth,
        image.monochrome,
        image.subsampling_x,
        image.subsampling_y,
        image.sequence_header.clone(),
    );
    Av1ImageSpec::new(image.width, image.height, config, &image.data)
}

/// Primaries, transfer and matrix, numbered as ITU-T H.273 does. The first
/// two are 2 where only the profile says them.
fn said(sheet: &Sheet, colors: Option<Colors>) -> [u8; 3] {
    let [primaries, transfer] = match (sheet.cicp, &sheet.icc) {
        (Some(cicp), _) => cicp,
        (None, None) => [1, 13],
        (None, Some(_)) => [2, 2],
    };
    let matrix = match (colors, primaries) {
        (Some(Colors::Exact), _) => 0,
        (_, 9) => 9,
        // JPEG's, which photos have in every other space.
        _ => 6,
    };
    [primaries, transfer, matrix]
}

fn nclx(said: [u8; 3]) -> ColorInfo {
    let [primaries, transfer, matrix] = said.map(u16::from);
    ColorInfo::Nclx {
        primaries,
        transfer,
        matrix,
        full_range: true,
    }
}

fn details(file: &mut HeifWriter, image: ItemId, sheet: &Sheet) {
    if let Some(exif) = &sheet.exif {
        file.add_exif(image, exif);
    }
    if let Some(xmp) = &sheet.xmp {
        file.add_xmp(image, xmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{Named, Said};
    use crate::picture::Picture;
    use crate::read::{Ask, Input};
    use crate::write::sheet::Samples;
    use crate::write::{Depth, find};
    use std::sync::Arc;
    use std::time::Duration;

    static GO: AtomicBool = AtomicBool::new(false);

    /// Smooth, with every channel going its own way.
    fn sheet(size: [usize; 2], channels: usize, bits: u32) -> Sheet {
        let top = ((1u32 << bits) - 1) as f32;
        let mut samples = Vec::new();
        for i in 0..size[0] * size[1] * channels {
            let (pixel, c) = (i / channels, i % channels);
            let x = (pixel % size[0]) as f32 / 97.0;
            let y = (pixel / size[0]) as f32 / 61.0;
            let wave = [(x + y).sin(), (x - y).cos(), (y - x).sin(), (x * 2.0).cos()][c];
            samples.push(((wave * 0.35 + 0.5) * top) as u16);
        }
        Sheet {
            size,
            channels,
            bits,
            samples: if bits > 8 {
                Samples::Sixteen(samples)
            } else {
                Samples::Eight(samples.into_iter().map(|v| v as u8).collect())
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

    fn read(bytes: Vec<u8>) -> Picture {
        let input = Input {
            bytes: Arc::new(bytes),
            end: String::new(),
        };
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &GO,
        };
        input.read(&ask).unwrap()
    }

    /// How far off a file's samples are at most, in steps of 8 bits.
    fn off(file: Vec<u8>, old: &Sheet) -> f32 {
        let depth = if old.bits > 8 {
            Depth::Ten
        } else {
            Depth::Eight
        };
        let plan = Plan {
            depth: Some(depth),
            ..Plan::new("avif")
        };
        let new = Sheet::new(&read(file), &plan, find("avif").unwrap(), 0, &GO).unwrap();
        assert_eq!((new.size, new.channels), (old.size, old.channels));
        let most = match (&new.samples, &old.samples) {
            (Samples::Eight(a), Samples::Eight(b)) => a
                .iter()
                .zip(b)
                .map(|(a, b)| u16::from(a.abs_diff(*b)))
                .max(),
            (Samples::Sixteen(a), Samples::Sixteen(b)) => {
                a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max()
            }
            _ => None,
        };
        f32::from(most.unwrap()) / (1u32 << (old.bits - 8)) as f32
    }

    #[test]
    fn a_picture_comes_back_as_it_was_in_every_size_and_depth() {
        let plan = Plan::new("");
        // Small ones, odd ones, and one of six tiles.
        for size in [[1, 1], [3, 5], [65, 63], [1090, 530]] {
            for (channels, bits) in [(3, 8), (3, 10), (4, 8), (4, 10)] {
                let old = sheet(size, channels, bits);
                for encode in [heic, avif] {
                    let off = off(encode(&old, &plan, &GO).unwrap(), &old);
                    assert!(off <= 6.0, "{size:?} {channels} {bits}: {off}");
                }
            }
        }
    }

    #[test]
    fn lossless_is_exact() {
        let plan = Plan {
            lossless: true,
            ..Plan::new("avif")
        };
        // Noise, where any rounding would show.
        let noise = |i: usize| i * i * 7919 % 1009;
        for (channels, bits) in [(1, 8), (3, 8), (4, 8), (1, 10), (3, 10), (4, 10)] {
            let mut old = sheet([67, 41], channels, bits);
            match &mut old.samples {
                Samples::Eight(all) => (0..all.len()).for_each(|i| all[i] = noise(i) as u8),
                Samples::Sixteen(all) => (0..all.len()).for_each(|i| all[i] = noise(i) as u16),
                Samples::Float(_) => {}
            }
            let off = off(avif(&old, &plan, &GO).unwrap(), &old);
            assert_eq!(off, 0.0, "{bits} bits, {channels} channels");
        }
    }

    #[test]
    fn a_new_file_says_what_the_picture_did() {
        let mut old = sheet([40, 30], 3, 10);
        old.cicp = Some([9, 16]);
        old.exif = Some(b"MM\0*\0\0\0\x08\0\0\0\0\0\0".to_vec());
        old.xmp = Some(b"<x/>".to_vec());
        let p3 = Named::DisplayP3.profile().encode().unwrap();
        for encode in [heic, avif] {
            let new = read(encode(&old, &Plan::new(""), &GO).unwrap());
            assert!(matches!(new.source.said, Said::Cicp([9, 16])));
            assert_eq!((&new.exif, &new.xmp), (&old.exif, &old.xmp));
            let tagged = Sheet {
                icc: Some(p3.clone()),
                ..sheet([40, 30], 3, 8)
            };
            let new = read(encode(&tagged, &Plan::new(""), &GO).unwrap());
            assert_eq!(new.source.rgb_icc(), tagged.icc);
        }
    }
}
