//! Camera raw files: what the sensor counted, developed here.
//!
//! The camera's own picture, which nearly every raw file has in it as a
//! JPEG, is there at once and shows until ours is ready. Ours then holds more
//! light and more colour than that JPEG, in the look the JPEG has.

mod afar;
mod arri;
mod bayer;
mod colors;
mod counts;
mod develop;
mod lens;
mod like;
mod mosaic;
mod preview;
mod tone;

use super::{Ask, Error, believable, broken, jpeg};
use crate::color::{Named, Source};
use crate::exif::{self, Block, Facts, Value};
use crate::picture::{About, Picture, Turn};
use crate::tags::{Directory, Tags};
use crate::xmp;
use flashraw::{FlashRaw, RawFormat, SampleFormat};
use std::borrow::Cow;
use std::f64::consts::{FRAC_1_SQRT_2, SQRT_2};
use std::ops::RangeInclusive;
use std::sync::Arc;

pub static ENDS: &[&str] = &[
    "3fr", "ari", "arq", "arw", "bay", "cap", "cr2", "cr3", "crw", "dcr", "dcs", "dng", "drf",
    "eip", "erf", "fff", "gpr", "iiq", "k25", "kdc", "mdc", "mef", "mos", "mrw", "nef", "nrw",
    "orf", "ori", "pef", "ptx", "pxn", "raf", "raw", "rw2", "rwl", "rwz", "sr2", "srf", "srw",
    "sti", "x3f",
];

/// By a signature only raw files have, or by what only a sensor's picture is
/// marked with. A camera's name is no sign of one, as a photo saved as TIFF
/// keeps it.
pub fn knows(bytes: &[u8], end: &str) -> bool {
    const STARTS: [&[u8]; 9] = [
        b"FUJIFILMCCD-RAW",
        b"IIU\0",
        b"IIRO",
        b"IIRS",
        b"MMOR",
        b"\0MRM",
        b"FOVb",
        b"KodakCommonInfo",
        b"ARRI\x12\x34\x56\x78",
    ];
    STARTS.iter().any(|start| bytes.starts_with(start))
        || bytes.get(4..12) == Some(b"ftypcrx ")
        || bytes.get(6..14) == Some(b"HEAPCCDR")
        || is_mosaic(bytes)
        || ENDS.contains(&end)
            && (FlashRaw::open(bytes).is_ok() || preview::anywhere(bytes).next().is_some())
}

/// Whether a TIFF holds what a sensor counted rather than a finished picture.
fn is_mosaic(bytes: &[u8]) -> bool {
    const DNG_VERSION: u16 = 0xc612;
    const LEAF: u16 = 0x8606;
    const KODAK_BODY: u16 = 0x827d;
    const MOSAIC: u64 = 32803;
    const LINEAR: u64 = 34892;
    const CANON_1D: &[u8] = b"\xba\xb0\xac\xbb";
    let Some((tags, first)) = Tags::new(bytes) else {
        return false;
    };
    // Many TIFFs begin with their pixels there, of which a grey corner can be
    // half a mark.
    let mark = bytes.get(8..16).unwrap_or_default();
    let phase_one = |order: &[u8], word: &[u8], at: usize| {
        mark.starts_with(order) && mark[at..].starts_with(word)
    };
    let marked = phase_one(b"IIII", b"waR", 5)
        || phase_one(b"MMMM", b"Raw", 4)
        || mark.starts_with(CANON_1D)
        || mark.starts_with(b"CR\x02");
    let sensor = |d: &Directory| matches!(d.whole(262), Some(MOSAIC | LINEAR));
    // Kodak's first cameras say that it is a grey picture.
    let kodak = |d: &Directory| {
        d.find(KODAK_BODY).is_some() && d.raw(271).is_some_and(|make| make.starts_with(b"KODAK"))
    };
    marked
        || tags.directories(first).iter().any(|d| {
            d.find(DNG_VERSION).is_some()
                || d.find(LEAF).is_some()
                || sensor(d)
                || kodak(d)
                || d.wholes(330)
                    .iter()
                    .take(16)
                    .any(|&at| sensor(&tags.directory(at as usize)))
        })
}

pub fn early(bytes: &[u8], ask: &Ask) -> Option<Picture> {
    let Ok(raw) = FlashRaw::open(bytes) else {
        // Of a camera too new or too rare the JPEG is all there is to see.
        let read = |bytes: &[u8]| jpeg::read(Arc::new(bytes.to_vec()), ask).ok();
        return preview::anywhere(bytes).find_map(read);
    };
    let mut picture = preview::largest(&raw, ask)?;
    let about = about(&raw);
    picture.format = about.format;
    picture.bits = about.bits;
    picture.facts = about.facts;
    picture.turn = about.turn;
    // Said of the JPEG alone.
    (picture.pages, picture.short) = (1, false);
    let crop = raw.frame_info().crop;
    let size = [crop.width, crop.height].map(|side| side as usize);
    picture.real = Some(develop::square(size, stretch(&raw)));
    Some(picture)
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let raw = FlashRaw::open(&bytes[..]).map_err(broken)?;
    let info = raw.frame_info();
    believable([info.width, info.height].map(|v| v as usize), bytes.len())?;
    let ((size, full), short) = develop::develop(&raw, &bytes, ask)?;
    // Those `flashraw` makes colours of come out square already, but for a
    // DNG's that have their colours.
    let square = match info.cfa {
        Some(cfa) => !cfa.is_bayer(),
        None => info.pixel_aspect != 1.0,
    };
    let by = if square { [1.0; 2] } else { stretch(&raw) };
    let (size, full) = develop::squared(size, full, by)?;
    // The space this app develops it in says nothing of the photo.
    let source = Source {
        name: concat!("Raw, developed by ", env!("CARGO_PKG_NAME")).into(),
        ..Source::linear(Named::ProPhoto)
    };
    let about = about(&raw);
    Ok(Picture::new(size, source, full, About { short, ..about }))
}

/// How many times as wide and as high a picture is in square pixels as in the
/// sensor's own. The side that has too few along gets more.
fn stretch(raw: &FlashRaw) -> [f64; 2] {
    let info = raw.frame_info();
    let about = raw.metadata();
    let scale = about.dng.as_ref().and_then(|dng| dng.default_scale);
    let narrow = info.crop.width > info.crop.height * 2;
    let aspect = match (about.extra("fuji_sensor_rotated"), scale) {
        // A SuperCCD's pattern lies at 45 degrees, and comes out straight and
        // with as many pixels.
        (Some("layout1"), _) => return [SQRT_2, FRAC_1_SQRT_2],
        (Some("layout0"), _) => return [FRAC_1_SQRT_2, SQRT_2],
        // A D1X has twice as many across as down, which its files don't say.
        _ if about.model.ends_with("D1X") && narrow => 0.5,
        (_, Some((across, down))) => across / down,
        _ => info.pixel_aspect.into(),
    };
    if (0.2..5.0).contains(&aspect) {
        [aspect.max(1.0), 1.0 / aspect.min(1.0)]
    } else {
        [1.0; 2]
    }
}

fn about(raw: &FlashRaw) -> About {
    let info = raw.frame_info();
    let turn = Turn::from_exif(info.orientation.exif());
    // A file can hold its samples in more bits than the sensor has, and those
    // that are floats end at 1.
    let bits = match info.sample_format {
        SampleFormat::F32 => 16,
        _ => {
            let used = u32::BITS - info.white_level.max().leading_zeros();
            used.min(info.bits_per_sample.into())
        }
    };
    About {
        format: format(raw),
        bits,
        turn,
        facts: facts(raw),
        exif: exif(raw),
        xmp: raw.xmp_bytes().and_then(xmp::developed),
        ..Default::default()
    }
}

fn format(raw: &FlashRaw) -> &'static str {
    match raw.format() {
        RawFormat::Dng => "DNG",
        RawFormat::Cr2 => "Canon CR2",
        RawFormat::Cr3 => "Canon CR3",
        RawFormat::Crw => "Canon CRW",
        RawFormat::Nef => "Nikon NEF",
        RawFormat::Nrw => "Nikon NRW",
        RawFormat::Arw => "Sony ARW",
        RawFormat::Sr2 => "Sony SR2",
        RawFormat::Srf => "Sony SRF",
        RawFormat::Raf => "Fujifilm RAF",
        RawFormat::Rw2 => "Panasonic RW2",
        RawFormat::Orf => "Olympus ORF",
        RawFormat::Pef => "Pentax PEF",
        RawFormat::Iiq => "Phase One IIQ",
        RawFormat::Mos => "Leaf MOS",
        RawFormat::ThreeFr => "Hasselblad 3FR",
        RawFormat::Fff => "Hasselblad FFF",
        RawFormat::Mrw => "Minolta MRW",
        RawFormat::Srw => "Samsung SRW",
        RawFormat::X3f => "Sigma X3F",
        RawFormat::Kdc => "Kodak KDC",
        RawFormat::Dcr => "Kodak DCR",
        RawFormat::Erf => "Epson ERF",
        RawFormat::Mef => "Mamiya MEF",
        RawFormat::Ari => "ARRI ARI",
        _ => "Camera raw",
    }
}

/// The photo's Exif, or one of what is said elsewhere in a file that has none,
/// as Canon's CRW and a few others don't.
fn told<'a>(raw: &'a FlashRaw) -> Option<Cow<'a, [u8]>> {
    if let Some(own) = raw.exif_bytes() {
        return Some(own.into());
    }
    // Samples and nothing else are known by how many there are, which more
    // than one camera has.
    if matches!(raw.format(), RawFormat::Nakedraw | RawFormat::Other) {
        return None;
    }
    let about = raw.metadata();
    let text = |tag: u16, text: Option<&str>| {
        let text = text.map(str::trim).filter(|text| !text.is_empty())?;
        Some((tag, Value::text(text)))
    };
    let ratio = |tag: u16, value: Option<f64>| {
        let value = value.filter(|v| *v > 0.0 && *v < 1e6)?;
        // A short time is a part of a second.
        let (above, below) = if value < 0.25 {
            (1.0, 1.0 / value)
        } else {
            (value * 1000.0, 1000.0)
        };
        Some((
            tag,
            Value::ratio(above.round() as u32, below.round() as u32),
        ))
    };
    let exposure = &about.exposure;
    // Exif has colons in the date and a blank before the time, and elsewhere
    // what comes after the second.
    let taken = about
        .capture_time
        .as_deref()
        .and_then(|time| time.get(..19));
    let taken = taken.map(|time| time.replacen('-', ":", 2).replace('T', " "));
    let iso = exposure
        .iso
        .map(|iso| (0x8827, Value::short(iso.min(0xffff) as u16)));
    // Some know their lens by a number only.
    let lens = about.lens.model.as_deref();
    let lens = lens.filter(|name| name.contains(|c: char| c.is_alphabetic()));
    let photo = [
        ratio(0x829a, exposure.exposure_time),
        ratio(0x829d, exposure.f_number.map(f64::from)),
        iso,
        text(0x9003, taken.as_deref()),
        ratio(0x920a, exposure.focal_length.map(f64::from)),
        text(0xa434, lens),
    ];
    let photo: Vec<_> = photo.into_iter().flatten().collect();
    let camera = [
        text(0x010f, Some(&about.make)),
        text(0x0110, Some(&about.model)),
        text(0x013b, about.artist.as_deref()),
        text(0x8298, about.copyright.as_deref()),
        (!photo.is_empty()).then_some((0x8769, Value::Block(Block(photo)))),
    ];
    Some(Block(camera.into_iter().flatten().collect()).file().into())
}

fn facts(raw: &FlashRaw) -> Facts {
    let (facts, _) = told(raw).map(|own| exif::read(&own)).unwrap_or_default();
    // Makers with a note of their own for the lens leave Exif's out.
    let lens = raw.metadata().lens.model.clone();
    Facts {
        lens: facts.lens.or(lens),
        ..facts
    }
}

/// What a converted file says about the photo: Exif's own tags and no more.
/// DNG's would have other programs take it for a raw file, and a maker's note
/// counts from where it was in this one.
fn exif(raw: &FlashRaw) -> Option<Vec<u8>> {
    const NOTE: u16 = 0x927c;
    // The space and the size of the raw picture or of a preview.
    const PICTURE: RangeInclusive<u16> = 0xa001..=0xa003;
    let own = told(raw)?;
    let (tags, first) = Tags::new(&own)?;
    let own = exif::out_of_tiff(&tags.directory(first))?;
    let mut block = Block::parse(&own)?;
    block.0.retain(|(tag, _)| *tag < 0xc000);
    for (_, value) in &mut block.0 {
        if let Value::Block(inner) = value {
            inner
                .0
                .retain(|(tag, _)| *tag != NOTE && !PICTURE.contains(tag));
        }
    }
    Some(block.file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn a_small_file_is_not_taken_for_a_huge_picture() {
        let plain = |kind: u16, count: usize, bytes: &[u8]| Value::Plain {
            kind,
            count,
            bytes: bytes.to_vec(),
        };
        let long = |value: u32| plain(4, 1, &value.to_le_bytes());
        let file = Block(vec![
            (256, long(12_000)),
            (257, long(9_000)),
            (258, Value::short(16)),
            (259, Value::short(1)),
            (262, Value::short(32803)),
            (273, long(8)),
            (277, Value::short(1)),
            (278, long(9_000)),
            (279, long(12_000 * 9_000 * 2)),
            (33421, plain(3, 2, &[2, 0, 2, 0])),
            (33422, plain(1, 4, &[0, 1, 1, 2])),
            (50706, plain(1, 4, &[1, 4, 0, 0])),
        ])
        .file();
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &AtomicBool::new(false),
        };
        let said = broken("it says it is 12000 by 9000 pixels");
        assert_eq!(read(Arc::new(file), &ask).err(), Some(said));
    }

    #[test]
    fn a_raw_file_is_told_from_a_tiff_by_its_mark() {
        let file = |mark: &[u8; 8]| {
            let empty = [0; 6];
            [b"MM\0\x2a\0\0\0\x10", &mark[..], &empty].concat()
        };
        assert!(
            knows(&file(b"\xba\xb0\xac\xbb\0\0\0\0"), "tif"),
            "Canon's 1D"
        );
        for mark in [b"IIIICwaR", b"MMMMRawC"] {
            assert!(knows(&file(mark), "tif"), "Phase One's");
        }
        // Zeros, and flat greys.
        for start in [b"\0\0\0\0\0\0\0\0", b"IIIIIIII", b"MMMMMMMM", b"CRCRCRCR"] {
            assert!(!knows(&file(start), "tif"));
        }
    }
}
