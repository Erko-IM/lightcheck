//! JPEG, with every core at work on one picture.
//!
//! A damaged file shows what it has, the way other viewers do, as long as
//! its header is whole. The rest of it is grey.

mod crew;
mod header;
mod huffman;
mod lossless;
mod pieces;
mod render;
mod said;
mod scans;

use super::convert::{self, Way};
use super::{Ask, Error, broken, room};
use crate::color::{self, Source, Table};
use crate::exif;
use crate::gain::{self, Gain, How};
use crate::picture::{About, Alpha, Coded, Full, Picture, Sample};
use header::{Color, Header, Kind, Scan};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(&[0xff, 0xd8, 0xff]) && !header::is_jpeg_ls(bytes)
}

/// The size of a JPEG that is there to be seen. Some hold what a sensor
/// counted.
pub fn seen(bytes: &[u8]) -> Option<[usize; 2]> {
    let (header, _) = Header::read(bytes).ok()?;
    (header.kind != Kind::Lossless && header.bits == 8).then_some(header.size)
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let mut file = &bytes[..];
    let (mut header, mut scan) = Header::read(file)?;
    let pages = said::pages(file, &header);
    let gain = if ask.page == 0 {
        gain(file, &header)
    } else {
        None
    };
    if let Some(&at) = pages.get(ask.page)
        && at > 0
    {
        file = &file[at..];
        (header, scan) = Header::read(file)?;
    }
    let (samples, whole) = decode(file, &mut header, scan, ask.stop)?;
    ask.go_on()?;

    let (size, inks, bits) = (header.size, header.components.len(), header.bits);
    let (facts, turn) = header.exif.map(exif::read).unwrap_or_default();
    let about = About {
        format: "JPEG",
        bits,
        turn,
        facts,
        exif: header
            .exif
            .map(<[u8]>::to_vec)
            .or_else(|| header.dots.and_then(exif::of_dots)),
        xmp: said::xmp(&header),
        pages: pages.len(),
        short: !whole,
        gain,
        ..Default::default()
    };
    let ask = &ask.told(header.exif);
    let source = said::profile(&header).and_then(|icc| Source::from_icc(&icc));
    let sample = if bits > 8 { Sample::U16 } else { Sample::U8 };
    let coded = Coded::packed(samples, size[0], sample, inks.min(3), Alpha::None);
    let curves = |s: &Source| matches!(s.kind, color::Kind::Curves(_));
    if inks < 4 && source.as_ref().is_none_or(curves) {
        let source = source.unwrap_or_else(|| Source::assumed(ask.untagged));
        let table = Table::of_bits(&source, bits);
        return Ok(Picture::new(size, source, Full::Coded(coded, table), about));
    }
    // A profile for other colours than the picture has says nothing.
    let (way, source) =
        Way::new(source, inks, ask.untagged).or_else(|_| Way::new(None, inks, ask.untagged))?;
    let top = ((1 << bits) - 1) as f32;
    // Every program that writes ink in a JPEG writes it upside down.
    let part = |v: u16| {
        let part = f32::from(v) / top;
        if inks == 4 { 1.0 - part } else { part }
    };
    let row = size[0] * inks * sample.bytes();
    let full = convert::rows(size, ask, |y, out| {
        let raw = &coded.bytes[y * row..][..row];
        let from: Vec<f32> = match sample {
            Sample::U8 => raw.iter().map(|&v| part(v.into())).collect(),
            _ => {
                let pairs = raw.as_chunks().0.iter();
                pairs.map(|&v| part(u16::from_ne_bytes(v))).collect()
            }
        };
        out.iter_mut().for_each(|p| p[3] = 1.0);
        way.run(inks, &from, out)
    })?;
    Ok(Picture::new(size, source, full, about))
}

/// The gain map of a file's first picture.
fn gain(file: &[u8], header: &Header) -> Option<Arc<Gain>> {
    let mut beside = said::beside(file, header).into_iter().take(gain::PARTS);
    beside.find_map(|place| {
        let bytes = &file[place];
        let (map, _) = Header::read(bytes).ok()?;
        let (inks, xmp) = (map.components.len(), map.xmp.unwrap_or_default());
        let how = map
            .gain
            .and_then(How::iso)
            .or_else(|| How::adobe(xmp))
            .or_else(|| How::apple(xmp, header.exif))?;
        if !matches!(inks, 1 | 3) || map.size[0] * map.size[1] > gain::MOST {
            return None;
        }
        let its = said::profile(&map).and_then(|icc| Source::from_icc(&icc));
        let bytes = bytes.to_vec();
        Gain::new(how, its, bytes.len(), move |stop| {
            let (mut header, scan) = Header::read(&bytes).ok()?;
            let (samples, whole) = decode(&bytes, &mut header, scan, stop).ok()?;
            // What is missing would count as half of the light there is.
            if !whole {
                return None;
            }
            let sample = if header.bits > 8 {
                Sample::U16
            } else {
                Sample::U8
            };
            let coded = Coded::packed(samples, header.size[0], sample, inks, Alpha::None);
            Some((header.size, coded, header.bits))
        })
    })
}

/// A JPEG inside another file: its size, and its samples as they are, or
/// from YCbCr to RGB. What it is a picture of is for the other file to say.
pub fn samples(from: &[u8], channels: usize, ycbcr: bool) -> Result<([usize; 2], Vec<u8>), Error> {
    let (mut header, scan) = Header::read(from)?;
    if header.components.len() != channels || header.bits != 8 {
        return Err(broken("a JPEG inside it has other colours than it says"));
    }
    header.color = match channels {
        1 => Color::Gray,
        3 if ycbcr => Color::YCbCr,
        3 => Color::Rgb,
        _ => Color::Cmyk,
    };
    let (pixels, _) = decode(from, &mut header, scan, &AtomicBool::new(false))?;
    Ok((header.size, pixels))
}

/// Every sample of the picture, its channels together: grey, RGB, or ink as
/// it is stored. Those of more than 8 bits take 2 bytes. And whether the file
/// has all of them, as far as its kind lets one tell.
fn decode(
    file: &[u8],
    header: &mut Header,
    scan: Scan,
    stop: &AtomicBool,
) -> Result<(Vec<u8>, bool), Error> {
    let [width, height] = header.size;
    // No block takes less than a bit, and those of a photo several. So a huge
    // picture in a file this small isn't one cut short: its size is wrong.
    if width * height > 100 << 20 && file.len() * 8 < width * height / 64 {
        return Err(broken("it ends before its picture"));
    }
    let channels = header.components.len();
    let deep = |out| bytemuck::try_cast_slice_mut(out).map_err(broken);
    let (mut out, found);
    let (mut all, mut whole) = (1, true);
    if header.kind == Kind::Lossless {
        all = height;
        out = room(width, height, channels * 2)?;
        found = lossless::read(file, header, scan, deep(&mut out)?, stop)?;
        if header.bits <= 8 {
            out = out.iter().copied().step_by(2).collect();
        }
    } else if header.bits > 8 {
        out = room(width, height, channels * 2)?;
        (found, whole) = scans::read::<u16>(file, header, scan, deep(&mut out)?, stop);
    } else {
        out = room(width, height, channels)?;
        (found, whole) = if pieces::fit(header, &scan) {
            all = header.mcus().iter().product();
            (pieces::read(file, header, &scan, &mut out, stop, 0), true)
        } else {
            scans::read::<u8>(file, header, scan, &mut out, stop)
        };
    }
    if found == 0 {
        return Err(broken("it ends before its picture"));
    }
    Ok((out, whole && found >= all))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;
    use crate::picture::Turn;

    fn sample(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    fn decoded(file: &[u8]) -> Vec<u8> {
        let (mut header, scan) = Header::read(file).unwrap();
        decode(file, &mut header, scan, &AtomicBool::new(false))
            .unwrap()
            .0
    }

    fn page(file: &[u8], page: usize) -> Picture {
        let ask = Ask {
            page,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        read(Arc::new(file.to_vec()), &ask).unwrap()
    }

    /// A file with more markers in front of its own.
    fn with(file: &[u8], more: &[(u8, Vec<u8>)]) -> Vec<u8> {
        let mut out = file[..2].to_vec();
        for (marker, body) in more {
            out.extend([0xff, *marker]);
            out.extend((body.len() as u16 + 2).to_be_bytes());
            out.extend(body);
        }
        out.extend(&file[2..]);
        out
    }

    /// The numbers are sums (FNV-1a) over what libjpeg-turbo's `djpeg` makes
    /// of the files, and Pillow of the one with ink.
    #[test]
    fn every_kind_has_the_samples_libjpeg_has() {
        let all = [
            ("jpeg-420.jpg", 0xe620a56c),
            ("jpeg-restarts.jpg", 0xf71ee68c),
            ("jpeg-scans-apart.jpg", 0x3b3fbfcd),
            ("jpeg-progressive-restarts.jpg", 0x44348f61),
            ("jpeg-ycck.jpg", 0x76f47a17),
            ("jpeg-12-bit.jpg", 0x65468e72),
            ("jpeg-arithmetic.jpg", 0xdc2c7722),
            ("jpeg-lossless-16-bit.jpg", 0xe3526096u32),
        ];
        for (name, sum) in all {
            let fold = |sum: u32, &b: &u8| (sum ^ u32::from(b)).wrapping_mul(0x0100_0193);
            let found = decoded(&sample(name)).iter().fold(0x811c_9dc5, fold);
            assert_eq!(found, sum, "{name}");
        }
    }

    #[test]
    fn it_doesnt_matter_where_the_data_is_cut_into_pieces() {
        for name in ["jpeg-420.jpg", "jpeg-restarts.jpg"] {
            let file = sample(name);
            let whole = decoded(&file);
            let stop = AtomicBool::new(false);
            for piece in [40, 100, 333, 1000] {
                let (header, scan) = Header::read(&file).unwrap();
                let mut out = vec![0; whole.len()];
                pieces::read(&file, &header, &scan, &mut out, &stop, piece);
                assert!(out == whole, "{name} in pieces of {piece}");
            }
            let (mut header, scan) = Header::read(&file).unwrap();
            let mut out = vec![0u8; whole.len()];
            scans::read(&file, &mut header, scan, &mut out, &stop);
            assert!(out == whole, "{name} as one of several scans");
        }
    }

    #[test]
    fn a_file_cut_short_shows_what_it_has() {
        for name in ["jpeg-420.jpg", "jpeg-restarts.jpg", "jpeg-scans-apart.jpg"] {
            let file = sample(name);
            let (whole, half) = (decoded(&file), decoded(&file[..file.len() / 2]));
            assert_eq!(whole.len(), half.len());
            let rows = 117 * 3 * 16;
            assert!(
                whole[..rows] == half[..rows] || name == "jpeg-scans-apart.jpg",
                "{name}"
            );
            assert_eq!(half[half.len() - 3..], [128; 3], "{name}");
        }
        let file = sample("jpeg-420.jpg");
        let scan = file.windows(2).position(|w| w == [0xff, 0xda]).unwrap();
        let (mut header, first) = Header::read(&file[..scan + 14]).unwrap();
        let stop = AtomicBool::new(false);
        assert!(decode(&file[..scan + 14], &mut header, first, &stop).is_err());
    }

    #[test]
    fn a_lost_restart_marker_costs_only_the_rows_around_it() {
        let file = sample("jpeg-restarts.jpg");
        let at = file.windows(2).position(|w| w == [0xff, 0xd2]).unwrap();
        let broken = [&file[..at], &file[at + 2..]].concat();
        let (whole, broken) = (decoded(&file), decoded(&broken));
        let row = 117 * 3 * 8;
        assert!(whole[..row * 2] == broken[..row * 2]);
        assert!(whole[row * 4..] == broken[row * 4..]);
    }

    #[test]
    fn a_height_said_after_the_picture_counts() {
        let mut file = sample("jpeg-420.jpg");
        let whole = decoded(&file);
        let frame = file.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
        file[frame + 5..frame + 7].fill(0);
        file.truncate(file.len() - 2);
        file.extend([0xff, 0xdc, 0, 4, 0, 83, 0xff, 0xd9]);
        assert!(decoded(&file) == whole);
    }

    #[test]
    fn a_profile_comes_together_from_its_parts() {
        let icc = Source::named(Named::DisplayP3).rgb_icc().unwrap();
        let part =
            |number: u8, bytes: &[u8]| (0xe2, [b"ICC_PROFILE\0", &[number, 2][..], bytes].concat());
        let (a, b) = icc.split_at(200);
        let file = with(
            &sample("jpeg-420.jpg"),
            &[part(2, b), part(1, a), part(2, b)],
        );
        assert_eq!(page(&file, 0).source.name, "Display P3");
        let file = with(&sample("jpeg-420.jpg"), &[part(2, b)]);
        assert_eq!(page(&file, 0).source.name, "sRGB");
    }

    #[test]
    fn an_xmp_in_two_packets_becomes_one() {
        let packet =
            |inner: &str| format!("<x:xmpmeta><rdf:RDF a=\"b\">{inner}</rdf:RDF></x:xmpmeta>");
        let name = "0123456789ABCDEF0123456789ABCDEF";
        let first = packet(&format!(
            "<rdf:Description xmpNote:HasExtendedXMP=\"{name}\" c=\"d\"/>"
        ));
        let second = packet("<rdf:Description e=\"f\"/>");
        let part = |from: usize, to: usize| {
            let (size, at) = (
                (second.len() as u32).to_be_bytes(),
                (from as u32).to_be_bytes(),
            );
            let head = b"http://ns.adobe.com/xmp/extension/\0";
            (
                0xe1,
                [
                    &head[..],
                    name.as_bytes(),
                    &size,
                    &at,
                    &second.as_bytes()[from..to],
                ]
                .concat(),
            )
        };
        let first = (
            0xe1,
            [b"http://ns.adobe.com/xap/1.0/\0", first.as_bytes()].concat(),
        );
        let file = with(
            &sample("jpeg-420.jpg"),
            &[first, part(30, second.len()), part(0, 30)],
        );
        let joined = packet("<rdf:Description  c=\"d\"/><rdf:Description e=\"f\"/>");
        assert_eq!(page(&file, 0).xmp.unwrap(), joined.as_bytes());
    }

    #[test]
    fn pictures_of_equal_standing_are_pages_and_previews_are_not() {
        let file = sample("jpeg-two-views.mpo");
        let (first, second) = (page(&file, 0), page(&file, 1));
        assert_eq!((first.pages, second.pages), (2, 2));
        assert_eq!(first.size, second.size);
        let at = |picture: &Picture| match picture.full() {
            Full::Coded(coded, _) => coded.bytes[(20 * 117 + 79) * 3..][..3].to_vec(),
            Full::Light(_) => unreachable!(),
        };
        // In the sun in one, and left of it in the other.
        assert!(at(&first)[2] < 150 && at(&second)[2] > 200);
    }

    /// The first picture with an index that has the second as something else
    /// than a page, as phones write it.
    fn beside(first: &[u8], second: &[u8]) -> Vec<u8> {
        let index = |at: u32| {
            let mut index =
                b"MPF\0MM\0\x2a\0\0\0\x08\0\x01\xb0\x02\0\x07\0\0\0\x20\0\0\0\x1a".to_vec();
            index.extend([0; 4]);
            index.extend([0x20, 3, 0, 0]);
            index.extend([0; 12]);
            index.extend([0; 4]);
            index.extend((second.len() as u32).to_be_bytes());
            index.extend(at.to_be_bytes());
            index.extend([0; 4]);
            with(first, &[(0xe2, index)])
        };
        // Counted from after the index's name.
        let at = index(0).len() - 10;
        [index(at as u32), second.to_vec()].concat()
    }

    #[test]
    fn a_gain_map_beside_the_first_picture_is_read_when_it_is_asked_for() {
        let xmp = |space: &str, said: &str| {
            let xmp = format!("<x:x xmlns:x=\"a\" xmlns:g=\"{space}\" {said}/>");
            (
                0xe1,
                [b"http://ns.adobe.com/xap/1.0/\0", xmp.as_bytes()].concat(),
            )
        };
        let numbers = gain::said(0x40, &[0.0, 2.0, 0.0, 2.0, 1.0, 0.0, 0.0]);
        let iso = (
            0xe2,
            [b"urn:iso:std:iso:ts:21496:-1\0", &numbers[..]].concat(),
        );
        let adobe = xmp(
            "http://ns.adobe.com/hdr-gain-map/1.0/",
            "g:GainMapMax=\"2\" g:HDRCapacityMax=\"2\"",
        );
        let apple = xmp(
            "http://ns.apple.com/HDRGainMap/1.0/",
            "g:HDRGainMapVersion=\"131072\" g:HDRGainMapHeadroom=\"4\"",
        );
        let (photo, map) = (sample("jpeg-420.jpg"), sample("jpeg-restarts.jpg"));
        let values = decoded(&map);
        for (said, light) in [(iso, false), (adobe, false), (apple, true)] {
            let file = beside(&photo, &with(&map, &[said]));
            let picture = page(&file, 0);
            assert_eq!((picture.pages, picture.peak), (1, 1.0));
            let gain = picture.gain.as_ref().unwrap();
            assert_eq!(gain.peak(), 4.0);
            let stops = gain.stops(&AtomicBool::new(false)).unwrap();
            assert_eq!((stops.size, stops.channels), (picture.size, 4));
            for i in [0, 1, 2, 117 * 40 * 3 + 100] {
                let value = f32::from(values[i]) / 255.0;
                let want = if light {
                    (1.0 + 3.0 * value.powf(2.2)).log2()
                } else {
                    2.0 * value
                };
                let got = stops.values[i / 3 * 4 + i % 3].to_f32();
                assert!((got - want).abs() < 2e-3, "{got} {want}");
            }
            // One that is cut off is left at that, and the photo is there.
            let cut = page(&file[..file.len() - map.len()], 0);
            assert!(cut.gain.is_none() && !cut.short);
            let cut = page(&file[..file.len() - map.len() / 2], 0);
            assert!(!cut.short && cut.gain.unwrap().stops(&AtomicBool::new(false)).is_none());
        }
        assert!(page(&beside(&photo, &map), 0).gain.is_none());
        assert!(page(&sample("jpeg-two-views.mpo"), 0).gain.is_none());
    }

    #[test]
    fn a_gain_map_that_is_not_right_for_the_picture_is_left_out() {
        let (photo, map) = (sample("jpeg-420.jpg"), sample("jpeg-restarts.jpg"));
        let iso = |own: u8| {
            let numbers = gain::said(own, &[0.0, 2.0, 0.0, 2.0, 1.0, 0.0, 0.0]);
            let name = b"urn:iso:std:iso:ts:21496:-1\0";
            (0xe2, [name, &numbers[..]].concat())
        };
        let found = |map: &[u8]| page(&beside(&photo, map), 0).gain;
        let mut large = with(&map, &[iso(0x40)]);
        assert!(found(&large).is_some());
        let frame = large.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
        for (side, there) in [(8000u16, true), (9000, false)] {
            large[frame + 5..frame + 7].copy_from_slice(&side.to_be_bytes());
            large[frame + 7..frame + 9].copy_from_slice(&side.to_be_bytes());
            assert_eq!(found(&large).is_some(), there, "{side}");
        }

        // Made for light in the bright picture's space, which its profile says.
        let icc = Source::named(Named::AdobeRgb).rgb_icc().unwrap();
        let icc = (0xe2, [b"ICC_PROFILE\0\x01\x01", &icc[..]].concat());
        let gain = found(&with(&map, &[iso(0), icc.clone()])).unwrap();
        assert_eq!(gain.space.as_ref().unwrap().name, "Adobe RGB");
        assert!(found(&with(&map, &[iso(0)])).is_none());
        assert!(
            found(&with(&map, &[iso(0x40), icc]))
                .unwrap()
                .space
                .is_none()
        );

        // Only what one marker holds is looked through for it.
        let name = "0123456789ABCDEF0123456789ABCDEF";
        let said = "xmlns:g=\"http://ns.adobe.com/hdr-gain-map/1.0/\" g:GainMapMax=\"2\" \
            g:HDRCapacityMax=\"2\"";
        let packet = |inner: &str| {
            format!("<x xmlns:rdf=\"r\" xmlns:xmpNote=\"n\"><rdf:RDF>{inner}</rdf:RDF></x>")
        };
        let first = |inner: &str| {
            let first = packet(&format!("<a xmpNote:HasExtendedXMP=\"{name}\"/>{inner}"));
            (
                0xe1,
                [b"http://ns.adobe.com/xap/1.0/\0", first.as_bytes()].concat(),
            )
        };
        let second = packet(&format!("<a {said}/>"));
        let size = (second.len() as u32).to_be_bytes();
        let head = [
            b"http://ns.adobe.com/xmp/extension/\0",
            name.as_bytes(),
            &size,
            &[0; 4],
        ];
        let second = (0xe1, [&head.concat(), second.as_bytes()].concat());
        assert!(found(&with(&map, &[first(&format!("<a {said}/>"))])).is_some());
        assert!(found(&with(&map, &[first(""), second])).is_none());
    }

    #[test]
    fn a_turned_photo_says_so_and_one_in_adobe_rgb_is_in_it() {
        let mut exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x02\0".to_vec();
        exif.extend([0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
        exif.extend([0x69, 0x87, 4, 0, 1, 0, 0, 0, 38, 0, 0, 0, 0, 0, 0, 0]);
        // Cameras' own number for it.
        exif.extend([1, 0, 1, 0xa0, 3, 0, 1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]);
        let picture = page(&with(&sample("jpeg-420.jpg"), &[(0xe1, exif)]), 0);
        assert_eq!(picture.turn, Turn::from_exif(6));
        assert_eq!(picture.source.name, "Adobe RGB");
    }
}
