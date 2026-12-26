//! Exif, which is a small TIFF file inside a picture, and for a TIFF the
//! picture's own tags: the facts to show about a photo, and the few changes
//! made to it on the way into another file.

use crate::color::Named;
use crate::picture::Turn;
use crate::tags::{Directory, Entry, Tags};

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Facts {
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub taken: Option<String>,
    pub exposure: Option<String>,
    pub aperture: Option<String>,
    pub iso: Option<String>,
    pub focal: Option<String>,
    pub author: Option<String>,
    pub copyright: Option<String>,
    pub software: Option<String>,
    pub place: Option<[f64; 2]>,
}

const ORIENTATION: u16 = 0x0112;
const EXIF: u16 = 0x8769;
const GPS: u16 = 0x8825;
const INTEROP: u16 = 0xa005;

/// What there is to say about a photo, and how it was held.
pub fn read(exif: &[u8]) -> (Facts, Turn) {
    let mut facts = Facts::default();
    let mut turn = Turn::default();
    let Some((tags, first)) = Tags::new(exif) else {
        return (facts, turn);
    };
    let (mut make, mut model) = (None, None);
    let directory = tags.directory(first);
    for e in &directory.entries {
        match e.tag {
            0x010f => make = tags.text(e),
            0x0110 => model = tags.text(e),
            0x0131 => facts.software = tags.text(e),
            0x013b => facts.author = tags.text(e),
            0x8298 => facts.copyright = tags.text(e),
            0x0132 => facts.taken = facts.taken.take().or(tags.text(e)),
            ORIENTATION => turn = Turn::from_exif(tags.whole(e, 0).unwrap_or(1) as u32),
            _ => {}
        }
    }
    facts.place = directory.inner(GPS).and_then(|gps| place(&gps));
    for e in directory
        .inner(EXIF)
        .iter()
        .flat_map(|inner| &inner.entries)
    {
        // A camera that knows nothing of its lens says 0, and dashes for its
        // name.
        let number = || tags.number(e, 0).filter(|n| *n > 0.0);
        match e.tag {
            0x829a => facts.exposure = number().map(exposure),
            0x829d => facts.aperture = number().map(|f| format!("f/{}", short(f, 1))),
            0x8827 => facts.iso = tags.whole(e, 0).map(|iso| format!("ISO {iso}")),
            0x9003 => facts.taken = tags.text(e).or(facts.taken.take()),
            0x920a => facts.focal = number().map(|mm| format!("{} mm", short(mm, 1))),
            0xa434 => {
                facts.lens = tags
                    .text(e)
                    .filter(|name| !name.trim_matches('-').is_empty())
            }
            _ => {}
        }
    }
    facts.camera = match (make, model) {
        // Most makers repeat their name in the model's.
        (Some(make), Some(model)) => {
            let first = make
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_lowercase();
            if model.to_lowercase().starts_with(&first) {
                Some(model)
            } else {
                Some(format!("{make} {model}"))
            }
        }
        (make, model) => model.or(make),
    };
    facts.taken = facts.taken.map(|t| date(&t));
    (facts, turn)
}

/// Whether it has anything about where the photo was taken, or can't be made
/// out. Many cameras have a part for that with nothing but its version in it.
pub fn has_place(exif: &[u8]) -> bool {
    const VERSION: u16 = 0;
    Tags::new(exif).is_none_or(|(tags, first)| {
        let gps = tags.directory(first).inner(GPS);
        gps.is_some_and(|gps| gps.entries.iter().any(|e| e.tag != VERSION))
    })
}

/// Whether it tells nothing of the photo itself, only which way up it goes and
/// how large it comes out on paper, which every TIFF has to say.
pub fn tells_nothing(exif: &[u8]) -> bool {
    let plain = |e: &Entry| matches!(e.tag, ORIENTATION | 0x011a | 0x011b | 0x0128);
    Tags::new(exif).is_some_and(|(tags, first)| {
        // A second one is a small copy of the photo.
        matches!(&tags.directories(first)[..], [one] if !one.cut && one.entries.iter().all(plain))
    })
}

/// The space a photo that has no profile says it is in. The standard has a
/// number for sRGB only. Cameras tell of Adobe RGB by the name of a rule for
/// their files, and some by a number of their own.
pub fn space(exif: &[u8]) -> Option<Named> {
    let (tags, first) = Tags::new(exif)?;
    let inner = tags.directory(first).inner(EXIF)?;
    let rule = || inner.inner(INTEROP).and_then(|rule| rule.text(1));
    match inner.whole(0xa001) {
        Some(1) => Some(Named::Srgb),
        Some(2) => Some(Named::AdobeRgb),
        _ => rule().filter(|name| name == "R03").map(|_| Named::AdobeRgb),
    }
}

fn exposure(seconds: f64) -> String {
    // Shutter speeds from a quarter of a second up are written as decimals.
    if seconds < 0.25 {
        format!("1/{} s", (1.0 / seconds).round())
    } else {
        format!("{} s", short(seconds, 1))
    }
}

fn short(value: f64, places: usize) -> String {
    let text = format!("{value:.places$}");
    text.strip_suffix(".0").unwrap_or(&text).to_string()
}

/// "2026:12:23 14:05:09" with the day's colons made dashes.
fn date(text: &str) -> String {
    match text.split_once(' ') {
        Some((day, time)) => format!("{} {time}", day.replace(':', "-")),
        None => text.to_string(),
    }
}

fn place(gps: &Directory) -> Option<[f64; 2]> {
    let degrees = |tag: u16, reference: u16, negative: &str| {
        let e = gps.find(tag)?;
        let part = |i| gps.tags.number(e, i);
        let whole = part(0)? + part(1).unwrap_or(0.0) / 60.0 + part(2).unwrap_or(0.0) / 3600.0;
        Some(if gps.text(reference).as_deref() == Some(negative) {
            -whole
        } else {
            whole
        })
    };
    Some([degrees(2, 1, "S")?, degrees(4, 3, "W")?])
}

/// A TIFF's own tags about the photo as the Exif another kind of file takes,
/// without those that say how the TIFF is put together, and without Photoshop's
/// layers, which only Photoshop reads and which can be larger than the picture.
pub fn out_of_tiff(directory: &Directory) -> Option<Vec<u8>> {
    const LAYERS: u16 = 0x935c;
    let mut room = directory.tags.bytes.len();
    let block = Block::of(directory, &mut room, &|tag| {
        // Its resolution too, or a scan comes out in another size on paper.
        matches!(tag, 0x010e..=0x0110 | 0x011a | 0x011b | 0x0128 | 0x0131..=0x0132 | 0x013b)
            || matches!(tag, 0x8298 | EXIF | GPS | INTEROP)
            || tag >= 0x9000 && !matches!(tag, LAYERS | 0xa001 | 0xbc00..=0xbcff | 0xc4a5)
            || (0x829a..=0x829d).contains(&tag)
            || (0x8822..=0x8833).contains(&tag)
    });
    (!block.0.is_empty()).then(|| block.file())
}

/// Exif that says no more than how large a picture comes out on paper, for one
/// whose file says it elsewhere. In dots an inch, of which 72 go without saying.
pub fn of_dots(dots: [f64; 2]) -> Option<Vec<u8>> {
    let usual = dots.iter().all(|d| (d - 72.0).abs() < 0.1);
    if usual || !dots.iter().all(|d| (1.0..1e5).contains(d)) {
        return None;
    }
    let [across, down] = dots.map(|d| Value::ratio((d * 100.0).round() as u32, 100));
    let block = Block(vec![
        (0x011a, across),
        (0x011b, down),
        (0x0128, Value::short(2)),
    ]);
    Some(block.file())
}

/// A directory of tags on its way into a new file, lowest byte first.
pub struct Block(pub Vec<(u16, Value)>);

pub enum Value {
    Plain {
        kind: u16,
        count: usize,
        bytes: Vec<u8>,
    },
    Block(Block),
}

impl Value {
    pub fn text(text: &str) -> Value {
        let bytes = [text.as_bytes(), b"\0"].concat();
        Value::Plain {
            kind: 2,
            count: bytes.len(),
            bytes,
        }
    }

    pub fn short(value: u16) -> Value {
        Value::Plain {
            kind: 3,
            count: 1,
            bytes: value.to_le_bytes().into(),
        }
    }

    pub fn ratio(above: u32, below: u32) -> Value {
        Value::Plain {
            kind: 5,
            count: 1,
            bytes: [above.to_le_bytes(), below.to_le_bytes()].concat(),
        }
    }
}

impl Block {
    /// What a photo's Exif holds, for a TIFF to take in.
    pub fn parse(exif: &[u8]) -> Option<Block> {
        let (tags, first) = Tags::new(exif)?;
        let keep = |tag| !matches!(tag, 0x0201 | 0x0202);
        Some(Block::of(&tags.directory(first), &mut exif.len(), &keep))
    }

    /// `room` is how many bytes there are left for values. They are next to
    /// each other in the file, so all of them take no more than it has.
    fn of(directory: &Directory, room: &mut usize, keep: &dyn Fn(u16) -> bool) -> Block {
        let tags = &directory.tags;
        let mut all = Vec::new();
        for e in directory.entries.iter().filter(|e| keep(e.tag)) {
            let inner = match e.tag {
                // The first is the one that counts.
                EXIF | GPS | INTEROP if all.iter().any(|(tag, _)| *tag == e.tag) => continue,
                EXIF | GPS | INTEROP => directory.inner(e.tag),
                _ => None,
            };
            if let Some(inner) = inner {
                // One that names itself inside would go round for ever.
                let deeper = |tag| tag != EXIF && tag != GPS && (tag != INTEROP || e.tag == EXIF);
                all.push((e.tag, Value::Block(Block::of(&inner, room, &deeper))));
            } else if let Some(raw) = tags.raw(e).filter(|raw| raw.len() <= *room) {
                *room -= raw.len();
                let mut bytes = raw.to_vec();
                if tags.big_endian {
                    // A ratio is two numbers of four bytes.
                    let each = if matches!(e.kind, 5 | 10) {
                        4
                    } else {
                        e.each().max(1)
                    };
                    bytes.chunks_exact_mut(each).for_each(<[u8]>::reverse);
                }
                all.push((
                    e.tag,
                    Value::Plain {
                        kind: e.kind,
                        count: e.count,
                        bytes,
                    },
                ));
            }
        }
        Block(all)
    }

    /// A file of its own, which is what Exif is.
    pub fn file(&self) -> Vec<u8> {
        let mut out = b"II\x2a\0\x08\0\0\0".to_vec();
        self.write(&mut out);
        out
    }

    /// Appends the directory and all it points at. Offsets count from the
    /// start of `out`, and the directory begins where `out` ended.
    pub fn write(&self, out: &mut Vec<u8>) {
        self.write_in(out, false);
    }

    /// `big` for a BigTIFF, whose counts and offsets are 8 bytes.
    pub fn write_in(&self, out: &mut Vec<u8>, big: bool) {
        let (room, count, pointer) = if big { (8, 8, 16) } else { (4, 2, 4) };
        let each = 4 + room * 2;
        let mut entries: Vec<&(u16, Value)> = self.0.iter().collect();
        entries.sort_by_key(|(tag, _)| *tag);
        let start = out.len();
        out.extend(&entries.len().to_le_bytes()[..count]);
        out.resize(start + count + entries.len() * each + room, 0);
        for (i, (tag, value)) in entries.into_iter().enumerate() {
            // Offsets are to even places.
            if out.len() % 2 == 1 {
                out.push(0);
            }
            let end = out.len().to_le_bytes();
            let mut inside = [0; 8];
            let (kind, amount, value) = match value {
                Value::Block(block) => {
                    block.write_in(out, big);
                    (pointer, 1, end)
                }
                Value::Plain { kind, count, bytes } if bytes.len() <= room => {
                    inside[..bytes.len()].copy_from_slice(bytes);
                    (*kind, *count, inside)
                }
                Value::Plain { kind, count, bytes } => {
                    out.extend(bytes);
                    (*kind, *count, end)
                }
            };
            let entry = &mut out[start + count + i * each..][..each];
            entry[..2].copy_from_slice(&tag.to_le_bytes());
            entry[2..4].copy_from_slice(&u16::to_le_bytes(kind));
            entry[4..4 + room].copy_from_slice(&amount.to_le_bytes()[..room]);
            entry[4 + room..].copy_from_slice(&value[..room]);
        }
    }
}

/// The Exif for a new file whose pixels are already upright: saying so, and
/// without the old file's thumbnail, which isn't. `place` false also takes
/// out where the photo was taken. It tells of the new file's size if it told
/// of the old one's.
pub fn for_upright(exif: &[u8], place: bool, size: [usize; 2]) -> Vec<u8> {
    let mut out = exif.to_vec();
    let Some((tags, first)) = Tags::new(exif) else {
        return out;
    };
    let entries = tags.directory(first).entries;
    let mut wipe = Vec::new();
    // The height's tag comes after the width's.
    let resize = |out: &mut [u8], e: &Entry, wide: u16| {
        let Some(side) = [wide, wide + 1].iter().position(|tag| *tag == e.tag) else {
            return;
        };
        let to = &mut out[e.itself + 2..e.itself + 12];
        to.copy_from_slice(&[4, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        to[6..].copy_from_slice(&(size[side] as u32).to_le_bytes());
        if tags.big_endian {
            to[..2].reverse();
            to[2..6].reverse();
            to[6..].reverse();
        }
    };
    for e in &entries {
        if e.tag == ORIENTATION {
            // Its kind, how many there are, and the value. Some programs write
            // it as another kind of number than the standard has it.
            let upright = if tags.big_endian {
                [0, 3, 0, 0, 0, 1, 0, 1, 0, 0]
            } else {
                [3, 0, 1, 0, 0, 0, 1, 0, 0, 0]
            };
            out[e.itself + 2..e.itself + 12].copy_from_slice(&upright);
        }
        if e.tag == EXIF
            && let Some(at) = tags.whole(e, 0)
        {
            let inner = tags.directory(at as usize).entries;
            inner.iter().for_each(|e| resize(&mut out, e, 0xa002));
        }
        // Some phones say it here as well.
        resize(&mut out, e, 0x0100);
        if e.tag == GPS
            && !place
            && let Some(at) = tags.whole(e, 0)
        {
            let at = at as usize;
            let gps = tags.directory(at).entries;
            wipe.extend(gps.iter().map(|g| g.at..g.at.saturating_add(g.size())));
            wipe.push(at..at.saturating_add(2 + gps.len() * 12));
        }
    }
    for range in wipe {
        let end = range.end.min(out.len());
        if range.start < end {
            out[range.start..end].fill(0);
        }
    }
    let gps = entries
        .iter()
        .find(|e| e.tag == GPS && !place)
        .map(|e| e.itself);
    let mut end = first + 2 + entries.len() * 12;
    if let Some(itself) = gps {
        // The entries after it, and the pointer that ends the list, close up.
        let last = (end + 4).min(out.len());
        out.copy_within(itself + 12..last, itself);
        let count = (entries.len() - 1) as u16;
        let count = if tags.big_endian {
            count.to_be_bytes()
        } else {
            count.to_le_bytes()
        };
        out[first..first + 2].copy_from_slice(&count);
        end -= 12;
    }
    if let Some(next) = out.get_mut(end..end + 4) {
        next.fill(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A little-endian Exif with an orientation, a place and a thumbnail.
    fn sample() -> Vec<u8> {
        let mut b = b"II\x2a\0\x08\0\0\0".to_vec();
        let entry = |b: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32| {
            b.extend(tag.to_le_bytes());
            b.extend(kind.to_le_bytes());
            b.extend(count.to_le_bytes());
            b.extend(value.to_le_bytes());
        };
        b.extend(3u16.to_le_bytes());
        entry(&mut b, ORIENTATION, 3, 1, 6);
        entry(&mut b, GPS, 4, 1, 50);
        entry(&mut b, 0x9999, 4, 1, 77);
        b.extend(400u32.to_le_bytes());
        assert_eq!(b.len(), 50);
        b.extend(4u16.to_le_bytes());
        entry(&mut b, 1, 2, 2, u32::from(b'S'));
        entry(&mut b, 2, 5, 3, 104);
        entry(&mut b, 3, 2, 2, u32::from(b'E'));
        entry(&mut b, 4, 5, 3, 128);
        b.extend(0u32.to_le_bytes());
        assert_eq!(b.len(), 104);
        for v in [33u32, 1, 30, 1, 0, 1, 24, 1, 15, 1, 0, 1] {
            b.extend(v.to_le_bytes());
        }
        b
    }

    #[test]
    fn a_place_and_a_turn_are_read() {
        let (facts, turn) = read(&sample());
        assert_eq!(turn, Turn::from_exif(6));
        assert_eq!(facts.place, Some([-33.5, 24.25]));
    }

    #[test]
    fn a_new_file_is_upright_and_has_no_old_thumbnail() {
        let new = for_upright(&sample(), true, [30, 20]);
        let (facts, turn) = read(&new);
        assert_eq!(turn, Turn::default());
        assert_eq!(facts.place, Some([-33.5, 24.25]));
        assert_eq!(new[46..50], [0; 4]);
    }

    #[test]
    fn a_place_taken_out_leaves_no_trace_and_the_rest_in_order() {
        let new = for_upright(&sample(), false, [30, 20]);
        let (facts, _) = read(&new);
        assert_eq!(facts.place, None);
        assert!(
            new[50..].iter().all(|&b| b == 0),
            "the coordinates are gone, not only unlisted"
        );
        let (tags, first) = Tags::new(&new).unwrap();
        let entries = tags.directory(first).entries;
        assert_eq!(
            entries.iter().map(|e| e.tag).collect::<Vec<_>>(),
            [ORIENTATION, 0x9999]
        );
        assert_eq!(tags.whole(&entries[1], 0), Some(77));
        assert_eq!(tags.u32(first + 2 + 24), Some(0));
    }

    #[test]
    fn a_size_on_paper_tells_nothing_of_a_photo() {
        let dots = of_dots([300.0; 2]).unwrap();
        assert!(tells_nothing(&dots));
        assert!(!tells_nothing(&sample()));
        assert!(!tells_nothing(&dots[..20]), "it could be anything");
    }

    #[test]
    fn a_space_is_told_by_its_number_or_the_name_of_its_rule() {
        let exif = |number: u16, rule: &[u8; 4]| {
            let plain = |kind, bytes: &[u8]| Value::Plain {
                kind,
                count: bytes.len() / if kind == 3 { 2 } else { 1 },
                bytes: bytes.to_vec(),
            };
            let rule = Value::Block(Block(vec![(1, plain(2, rule))]));
            let inner = vec![(0xa001, plain(3, &number.to_le_bytes())), (INTEROP, rule)];
            Block(vec![(EXIF, Value::Block(Block(inner)))]).file()
        };
        assert_eq!(space(&exif(0xffff, b"R03\0")), Some(Named::AdobeRgb));
        assert_eq!(space(&exif(2, b"R98\0")), Some(Named::AdobeRgb));
        assert_eq!(space(&exif(1, b"R03\0")), Some(Named::Srgb));
        assert_eq!(space(&exif(0xffff, b"R98\0")), None);
        assert_eq!(space(&sample()), None);
    }

    #[test]
    fn nonsense_is_not_read_past_its_end() {
        let full = sample();
        for cut in 0..full.len() {
            read(&full[..cut]);
            space(&full[..cut]);
            for_upright(&full[..cut], false, [30, 20]);
        }
        for i in 0..full.len() {
            let mut broken = full.clone();
            broken[i] ^= 0xff;
            read(&broken);
            for_upright(&broken, false, [30, 20]);
        }
    }

    #[test]
    fn a_tiffs_tags_become_exif_of_their_own() {
        let tiff = sample();
        let (tags, first) = Tags::new(&tiff).unwrap();
        let exif = out_of_tiff(&tags.directory(first)).unwrap();
        let (facts, turn) = read(&exif);
        assert_eq!(facts.place, Some([-33.5, 24.25]));
        assert_eq!(
            turn,
            Turn::default(),
            "how the TIFF is turned goes with its pixels"
        );
        assert_eq!(Block::parse(&exif).unwrap().file(), exif);
    }

    #[test]
    fn photoshops_layers_stay_behind() {
        let layers = Value::Plain {
            kind: 7,
            count: 5000,
            bytes: vec![7; 5000],
        };
        let camera = (0x0110, Value::text("X100"));
        let tiff = Block(vec![camera, (0x935c, layers)]).file();
        let (tags, first) = Tags::new(&tiff).unwrap();
        let exif = out_of_tiff(&tags.directory(first)).unwrap();
        assert_eq!(read(&exif).0.camera.as_deref(), Some("X100"));
        assert!(exif.len() < 100, "{}", exif.len());
    }

    #[test]
    fn exposures_read_the_way_cameras_write_them() {
        assert_eq!(exposure(0.004), "1/250 s");
        assert_eq!(exposure(0.5), "0.5 s");
        assert_eq!(exposure(30.0), "30 s");
    }

    #[test]
    fn a_lens_the_camera_knows_nothing_of_is_left_out() {
        let facts = |f: u32, mm: u32, lens: &str| {
            let inner = vec![
                (0x829d, Value::ratio(f, 1)),
                (0x920a, Value::ratio(mm, 1)),
                (0xa434, Value::text(lens)),
            ];
            let facts = read(&Block(vec![(EXIF, Value::Block(Block(inner)))]).file()).0;
            [facts.aperture, facts.focal, facts.lens].map(Option::unwrap_or_default)
        };
        assert_eq!(facts(0, 0, "----"), ["", "", ""]);
        assert_eq!(facts(2, 50, "A lens"), ["f/2", "50 mm", "A lens"]);
    }
}
