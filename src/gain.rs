//! The gain map that HDR photos of phones have beside a normal picture: how
//! much brighter each part of it is meant to be on a screen that goes past
//! white. ISO 21496-1 says how it is applied, and Adobe's XMP and Apple's own
//! kind, which are older, come down to the same.
//!
//! This product includes Gain Map technology under license by Adobe.

use crate::color::Source;
use crate::picture::{Coded, Sample};
use crate::xmp;
use half::f16;
use half::slice::HalfFloatSliceExt;
use rayon::prelude::*;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

/// More pixels than this, and a map is taken for a broken one.
pub const MOST: usize = 1 << 26;

/// Of a map with more pixels than this, every few become one: with 8 bytes for
/// each, it would fill the graphics card for what nobody sees.
const FINEST: usize = 1 << 24;

/// No more than this many in a file are looked at for its gain map.
pub const PARTS: usize = 16;

/// A map as the file has it: its size, its pixels and their bits.
pub type Said = ([usize; 2], Coded, u32);

pub struct Gain {
    pub how: How,
    /// The space it works in, where that isn't the picture's own.
    pub space: Option<Source>,
    /// What is held for it, until it is read.
    pub bytes: usize,
    read: Box<Read>,
}

/// Gives up once the flag is set.
type Read = dyn Fn(&AtomicBool) -> Option<Said> + Send + Sync;

/// What a file says of its map. All brightness is in stops, doublings of it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct How {
    /// How far above white a screen goes from which on the map counts, and
    /// that at which all of it does.
    from: f32,
    to: f32,
    /// For red, green and blue.
    channels: [Channel; 3],
    /// Apple's own kind, whose values are light rather than stops.
    apple: bool,
    /// It works on light in the picture's own space.
    own: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Channel {
    /// The stops that the lowest and the highest value stand for.
    stops: [f32; 2],
    gamma: f32,
    /// Added to the light before it is made brighter, and taken off after.
    offsets: [f32; 2],
}

/// The map as stops, for the GPU.
pub struct Stops {
    pub size: [usize; 2],
    /// 1 for all colours alike, or 4, of which the last means nothing.
    pub channels: usize,
    /// The whole map, then halves of the one before.
    pub values: Vec<f16>,
    pub levels: u32,
}

impl Gain {
    /// `space` is that of the bright picture, which the map may be meant for.
    pub fn new(
        how: How,
        space: Option<Source>,
        bytes: usize,
        read: impl Fn(&AtomicBool) -> Option<Said> + Send + Sync + 'static,
    ) -> Option<Arc<Gain>> {
        let space = if how.own { None } else { Some(space?) };
        Some(Arc::new(Gain {
            how,
            space,
            bytes,
            read: Box::new(read),
        }))
    }

    /// How bright the picture gets with it on a screen with room for all of
    /// that. On one with less, it gets as bright as the screen.
    pub fn peak(&self) -> f32 {
        self.how.to.exp2()
    }

    /// `None` where the map can't be read, or once `stop` is set.
    pub fn stops(&self, stop: &AtomicBool) -> Option<Stops> {
        // One that panics on a broken file costs that map only.
        let read = AssertUnwindSafe(|| (self.read)(stop));
        let (said, coded, bits) = catch_unwind(read).ok()??;
        if said[0] == 0 || !coded.holds(said) || !(1..=16).contains(&bits) {
            return None;
        }
        let (mut size, mut each) = (said, 1);
        while size[0] * size[1] > FINEST && size[0].min(size[1]) > 1 {
            size = size.map(|side| side / 2);
            each *= 2;
        }
        let top = ((1u32 << bits) - 1) as f32;
        let tables: [Vec<f32>; 3] = [0, 1, 2].map(|c| {
            let stops = |v: u32| self.how.stops(c, v as f32 / top);
            (0..1u32 << bits).map(stops).collect()
        });
        let channels = if coded.colors == 1 { 1 } else { 4 };
        let whole = size[0] * size[1] * channels;
        // The halves take a third of it at most.
        let mut values = Vec::with_capacity(whole + whole / 3);
        values.resize(whole, f16::ZERO);
        let rows = values.par_chunks_exact_mut(size[0] * channels).enumerate();
        rows.for_each(|(y, out)| {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let mut sums = vec![0f32; out.len()];
            for y in y * each..(y + 1) * each {
                let raw = coded.raw(0, y, said[0]);
                let value = |i: usize| match coded.sample {
                    Sample::U8 => raw[i].into(),
                    Sample::U16 => u16::from_le_bytes([raw[i * 2], raw[i * 2 + 1]]),
                    Sample::U16Swapped => u16::from_be_bytes([raw[i * 2], raw[i * 2 + 1]]),
                };
                for (x, sums) in sums.chunks_exact_mut(channels).enumerate() {
                    for x in x * each..(x + 1) * each {
                        for (c, sum) in sums.iter_mut().take(3).enumerate() {
                            let table = &tables[c];
                            let value = usize::from(value(x * coded.channels + c));
                            *sum += table[value.min(table.len() - 1)];
                        }
                    }
                }
            }
            sums.iter_mut().for_each(|sum| *sum /= (each * each) as f32);
            out.convert_from_f32_slice(&sums);
        });
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let (mut levels, mut last, mut at) = (1, size, 0);
        while last[0] > 1 && last[1] > 1 {
            let half = smaller(&values[at..], last, channels);
            at = values.len();
            values.extend(half);
            last = last.map(|side| side / 2);
            levels += 1;
        }
        Some(Stops {
            size,
            channels,
            values,
            levels,
        })
    }
}

/// Reads the maps for the window, which a large one would hold up: one after
/// another, however fast the pictures change.
pub struct Reader(Sender<Asked>);

struct Asked {
    gain: Arc<Gain>,
    stop: Arc<AtomicBool>,
    to: Sender<Option<Stops>>,
}

/// A map on its way. Dropped, it is left at that.
pub struct Reading {
    pub stops: Receiver<Option<Stops>>,
    stop: Arc<AtomicBool>,
}

impl Reader {
    pub fn new() -> Reader {
        let (send, asked) = channel::<Asked>();
        // Threads of its own, as the others are what the window's tiles and
        // the pictures next to this one wait for.
        let threads = rayon::ThreadPoolBuilder::new()
            .num_threads(rayon::current_num_threads().min(4))
            .thread_name(|i| format!("gain map {i}"))
            .build()
            .expect("the system starts threads");
        threads.spawn(move || {
            for Asked { gain, stop, to } in asked {
                if !stop.load(Ordering::Relaxed) {
                    // Nobody may wait for it any more.
                    let _ = to.send(gain.stops(&stop));
                }
            }
        });
        Reader(send)
    }

    pub fn read(&self, gain: &Arc<Gain>) -> Reading {
        let (to, stops) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        // Should it have ended, `stops` says so.
        let _ = self.0.send(Asked {
            gain: Arc::clone(gain),
            stop: Arc::clone(&stop),
            to,
        });
        Reading { stops, stop }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Each side half as long, less the odd pixel, as a texture's levels are.
fn smaller(from: &[f16], [w, h]: [usize; 2], channels: usize) -> Vec<f16> {
    let wide = w / 2 * channels;
    let mut out = vec![f16::ZERO; wide * (h / 2)];
    let rows = out.par_chunks_exact_mut(wide).enumerate();
    rows.for_each(|(y, out)| {
        let mut two = vec![0f32; w * 2 * channels];
        from[y * two.len()..][..two.len()].convert_to_f32_slice(&mut two);
        let (above, below) = two.split_at(w * channels);
        let mut sums = vec![0f32; wide];
        for (i, sum) in sums.iter_mut().enumerate() {
            let a = i / channels * 2 * channels + i % channels;
            let b = a + channels;
            *sum = (above[a] + above[b] + below[a] + below[b]) / 4.0;
        }
        out.convert_from_f32_slice(&sums);
    });
    out
}

impl How {
    /// How much of the map counts on a screen that goes `room` times past
    /// white.
    pub fn weight(&self, room: f32) -> f32 {
        ((room.log2() - self.from) / (self.to - self.from)).clamp(0.0, 1.0)
    }

    /// What is added to red, green and blue before they are made brighter, or
    /// taken off after.
    pub fn offsets(&self, after: bool) -> [f32; 3] {
        self.channels.map(|c| c.offsets[usize::from(after)])
    }

    /// The stops that a value from 0 to 1 stands for.
    fn stops(&self, channel: usize, value: f32) -> f32 {
        let c = &self.channels[channel];
        let part = value.powf(1.0 / c.gamma);
        if self.apple {
            // Light is `1 + (headroom - 1) * part` times what it was.
            return (1.0 + (self.to.exp2() - 1.0) * part).log2();
        }
        c.stops[0] + (c.stops[1] - c.stops[0]) * part
    }

    /// Unless a number makes no sense, or the picture is the bright one of the
    /// two and the map there to darken it.
    fn checked(self) -> Option<How> {
        let far = |stops: f32| stops.abs() <= 32.0;
        let fine = |c: &Channel| {
            c.stops.into_iter().all(far)
                && c.stops[0] <= c.stops[1]
                && (0.01..100.0).contains(&c.gamma)
                && c.offsets.iter().all(|v| v.abs() <= 1.0)
        };
        let up = self.from >= 0.0 && self.to > self.from && far(self.to);
        (up && self.channels.iter().all(fine)).then_some(self)
    }

    /// From the numbers of ISO 21496-1, as a JPEG has them.
    pub fn iso(said: &[u8]) -> Option<How> {
        // The least version one has to know to read on, and the writer's own.
        let ([0, 0, _, _, flags], rest) = said.split_first_chunk::<5>()? else {
            return None;
        };
        let mut numbers = rest.as_chunks().0.iter().map(|b| u32::from_be_bytes(*b));
        // From before the standard was final, files can have the bright picture
        // as the main one, or the same denominator for all numbers.
        if flags & 4 != 0 {
            return None;
        }
        let shared = if flags & 8 != 0 {
            Some(numbers.next()?)
        } else {
            None
        };
        let mut part = |signed: bool| {
            let over = numbers.next()?;
            let under = shared.or_else(|| numbers.next())?;
            let over = if signed {
                f64::from(over.cast_signed())
            } else {
                f64::from(over)
            };
            (under != 0).then(|| (over / f64::from(under)) as f32)
        };
        let (from, to) = (part(false)?, part(false)?);
        let mut channel = || {
            Some(Channel {
                stops: [part(true)?, part(true)?],
                gamma: part(false)?,
                offsets: [part(true)?, part(true)?],
            })
        };
        let first = channel()?;
        let channels = if flags & 0x80 != 0 {
            [first, channel()?, channel()?]
        } else {
            [first; 3]
        };
        let how = How {
            from,
            to,
            channels,
            apple: false,
            own: flags & 0x40 != 0,
        };
        how.checked()
    }

    /// From the XMP of a map as Android's Ultra HDR and Lightroom write it.
    pub fn adobe(said: &[u8]) -> Option<How> {
        let find = |name| words(said, "http://ns.adobe.com/hdr-gain-map/1.0/", name);
        if find("BaseRenditionIsHDR")
            .first()
            .is_some_and(|v| v == "True")
        {
            return None;
        }
        // One for all colours, or one each. What isn't said has a value too.
        let numbers = |name, usual: Option<f32>| -> Option<[f32; 3]> {
            let said = find(name);
            let said: Option<Vec<f32>> = said.iter().map(|v| v.trim().parse().ok()).collect();
            match said?[..] {
                [] => usual.map(|v| [v; 3]),
                [one] => Some([one; 3]),
                [r, g, b] => Some([r, g, b]),
                _ => None,
            }
        };
        let least = numbers("GainMapMin", Some(0.0))?;
        let most = numbers("GainMapMax", None)?;
        let gamma = numbers("Gamma", Some(1.0))?;
        let before = numbers("OffsetSDR", Some(1.0 / 64.0))?;
        let after = numbers("OffsetHDR", Some(1.0 / 64.0))?;
        let how = How {
            from: numbers("HDRCapacityMin", Some(0.0))?[0],
            to: numbers("HDRCapacityMax", None)?[0],
            channels: [0, 1, 2].map(|c| Channel {
                stops: [least[c], most[c]],
                gamma: gamma[c],
                offsets: [before[c], after[c]],
            }),
            apple: false,
            own: true,
        };
        how.checked()
    }

    /// From the XMP of a map as iPhones wrote it before there was a standard,
    /// and the Exif of the photo it belongs to.
    pub fn apple(said: &[u8], exif: Option<&[u8]>) -> Option<How> {
        let find = |name| {
            words(said, "http://ns.apple.com/HDRGainMap/1.0/", name)
                .first()
                .cloned()
        };
        find("HDRGainMapVersion")?;
        let headroom = match find("HDRGainMapHeadroom") {
            Some(said) => said.trim().parse().ok()?,
            // Of what only the Exif says, ImageIO takes 4 at most, or the 8
            // that is the end of its scale.
            None => match heifer::Exif::parse(exif?)?.apple_hdr_headroom()? {
                less @ ..8.0 => less.min(4.0),
                all => all,
            },
        };
        let channel = Channel {
            stops: [0.0; 2],
            // By Apple's word that of Rec. 709, but its own programs take this one.
            gamma: 1.0 / 2.2,
            offsets: [0.0; 2],
        };
        let how = How {
            from: 0.0,
            to: headroom.log2(),
            channels: [channel; 3],
            apple: true,
            own: true,
        };
        how.checked()
    }
}

/// What the XMP of a map says under a name. A map's own is short, and one that
/// no marker of a JPEG would hold takes too long, as it is read for each name.
fn words(xmp: &[u8], space: &str, name: &str) -> Vec<String> {
    if xmp.len() > 1 << 16 {
        return Vec::new();
    }
    xmp::values(xmp, space, name)
}

/// What ISO 21496-1 has a file say with these flags and numbers.
#[cfg(test)]
pub fn said(flags: u8, numbers: &[f64]) -> Vec<u8> {
    let mut out = vec![0, 0, 0, 0, flags];
    let shared = flags & 8 != 0;
    if shared {
        out.extend(1_000_000u32.to_be_bytes());
    }
    for number in numbers {
        out.extend(((number * 1e6).round() as i32).to_be_bytes());
        if !shared {
            out.extend(1_000_000u32.to_be_bytes());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::Alpha;

    /// From white to twice it, then a channel: the least, the most, gamma, and
    /// what is added before and after.
    const PLAIN: [f64; 7] = [0.0, 1.0, -0.5, 2.0, 1.0, 0.25, 0.125];

    fn stops(how: How, size: [usize; 2], colors: usize, bytes: Vec<u8>) -> Stops {
        let read = move |_: &AtomicBool| {
            let coded = Coded::packed(bytes.clone(), size[0], Sample::U8, colors, Alpha::None);
            Some((size, coded, 8))
        };
        let gain = Gain::new(how, None, 0, read).unwrap();
        gain.stops(&AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn the_standards_numbers_mean_what_it_says() {
        let how = How::iso(&said(0x40, &PLAIN)).unwrap();
        assert_eq!((how.from, how.to, how.own), (0.0, 1.0, true));
        assert_eq!(how.offsets(false), [0.25; 3]);
        assert_eq!(how.offsets(true), [0.125; 3]);
        assert_eq!([0.0, 0.5, 1.0].map(|v| how.stops(2, v)), [-0.5, 0.75, 2.0]);
        // With one denominator for all.
        assert_eq!(How::iso(&said(0x48, &PLAIN)), Some(how));

        // One for each colour, and for light in the bright picture's space.
        let [from, to, least, most, _, before, after] = PLAIN;
        let blue = [least, most * 2.0, 2.0, before, after];
        let each = [&[from, to], &PLAIN[2..], &PLAIN[2..], &blue].concat();
        let each = How::iso(&said(0x80, &each)).unwrap();
        assert!(!each.own);
        assert_eq!(each.stops(0, 0.25), how.stops(0, 0.25));
        assert_eq!(each.stops(2, 0.25), -0.5 + 4.5 * 0.5);
        let read = |_: &AtomicBool| None;
        assert!(Gain::new(each, None, 0, read).is_none(), "no space");
    }

    #[test]
    fn numbers_that_make_no_sense_are_no_gain_map() {
        let with = |i: usize, value: f64| {
            let mut numbers = PLAIN;
            numbers[i] = value;
            How::iso(&said(0x40, &numbers))
        };
        assert!(with(1, 3.0).is_some());
        // No room to work in, too much of it, more for less, no gamma.
        for (i, value) in [(1, 0.0), (1, 40.0), (2, 3.0), (3, 40.0), (4, 0.0), (5, 2.0)] {
            assert_eq!(with(i, value), None, "{i}, {value}");
        }
        let whole = said(0x40, &PLAIN);
        for end in 0..whole.len() {
            assert_eq!(How::iso(&whole[..end]), None, "{end}");
        }
        let mut newer = whole.clone();
        newer[1] = 1;
        assert_eq!(How::iso(&newer), None);
        let mut by_nothing = whole.clone();
        by_nothing[9..13].fill(0);
        assert_eq!(How::iso(&by_nothing), None);
        assert_eq!(How::iso(&said(0x44, &PLAIN)), None, "to darken with");
    }

    fn xmp(space: &str, attributes: &str, inner: &str) -> Vec<u8> {
        format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF \
            xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
            <rdf:Description xmlns:g=\"{space}\" {attributes}>{inner}</rdf:Description>\
            </rdf:RDF></x:xmpmeta>"
        )
        .into()
    }

    #[test]
    fn adobes_words_say_the_same() {
        let adobe = |attributes: &str, inner: &str| {
            How::adobe(&xmp(
                "http://ns.adobe.com/hdr-gain-map/1.0/",
                attributes,
                inner,
            ))
        };
        let how = adobe(
            "g:Version=\"1.0\" g:GainMapMin=\"-0.5\" g:GainMapMax=\"2\" g:OffsetSDR=\"0.25\" \
            g:OffsetHDR=\"0.125\" g:HDRCapacityMin=\"0\" g:HDRCapacityMax=\"1\"",
            "",
        );
        assert_eq!(how, How::iso(&said(0x40, &PLAIN)));
        // What isn't said, and a list.
        let list = "<g:GainMapMax><rdf:Seq><rdf:li>1</rdf:li><rdf:li>2</rdf:li>\
            <rdf:li>3</rdf:li></rdf:Seq></g:GainMapMax>";
        let how = adobe("g:HDRCapacityMax=\"3\"", list).unwrap();
        assert_eq!([0, 1, 2].map(|c| how.stops(c, 1.0)), [1.0, 2.0, 3.0]);
        assert_eq!(how.stops(1, 0.0), 0.0);
        assert_eq!(how.offsets(true), [1.0 / 64.0; 3]);
        assert_eq!(adobe("g:HDRCapacityMax=\"3\"", ""), None);
        assert_eq!(adobe("g:HDRCapacityMax=\"3\" g:GainMapMax=\"a\"", ""), None);
        let bright = "g:BaseRenditionIsHDR=\"True\" g:HDRCapacityMax=\"3\" g:GainMapMax=\"3\"";
        assert_eq!(adobe(bright, ""), None);
    }

    #[test]
    fn apples_own_kind_is_light_and_not_stops() {
        let apple = |attributes: &str, exif: Option<Vec<u8>>| {
            How::apple(
                &xmp("http://ns.apple.com/HDRGainMap/1.0/", attributes, ""),
                exif.as_deref(),
            )
        };
        let how = apple(
            "g:HDRGainMapVersion=\"131072\" g:HDRGainMapHeadroom=\"5\"",
            None,
        );
        let how = how.unwrap();
        let light = |value: f32| how.stops(0, value).exp2();
        assert!((light(1.0) - 5.0).abs() < 1e-5);
        assert!((light(0.5) - (1.0 + 4.0 * 0.5f32.powf(2.2))).abs() < 1e-5);
        assert_eq!(light(0.0), 1.0);
        let old = "g:HDRGainMapVersion=\"65536\"";
        assert_eq!(apple(old, None), None);
        // An iPhone's own notes, of which 33 and 48 make up the headroom.
        for (hundredths, stops) in [([100, 0], 3.0), ([100, 1], 2.0), ([120, 200], 1.697)] {
            let how = apple(old, Some(noted(hundredths))).unwrap();
            assert!((how.to - stops).abs() < 1e-3, "{hundredths:?}: {}", how.to);
        }
    }

    fn noted(hundredths: [u32; 2]) -> Vec<u8> {
        let note = |tag: u16, over: u32, at: u32| {
            let mut out = tag.to_be_bytes().to_vec();
            out.extend([0, 10, 0, 0, 0, 1]);
            out.extend(at.to_be_bytes());
            (out, [over.to_be_bytes(), 100u32.to_be_bytes()].concat())
        };
        let (first, one) = note(33, hundredths[0], 44);
        let (second, two) = note(48, hundredths[1], 52);
        let head = b"Apple iOS\0\0\x01MM\0\x02";
        let notes = [&head[..], &first, &second, &[0; 4], &one, &two].concat();
        let mut exif =
            b"MM\0\x2a\0\0\0\x08\0\x01\x87\x69\0\x04\0\0\0\x01\0\0\0\x1a\0\0\0\0".to_vec();
        exif.extend(b"\0\x01\x92\x7c\0\x07");
        exif.extend((notes.len() as u32).to_be_bytes());
        exif.extend(44u32.to_be_bytes());
        exif.extend([0; 4]);
        exif.extend(&notes);
        exif
    }

    #[test]
    fn a_screen_with_part_of_the_room_gets_part_of_the_map() {
        let [_, _, least, most, gamma, before, after] = PLAIN;
        let numbers = [0.5, 2.5, least, most, gamma, before, after];
        let how = How::iso(&said(0x40, &numbers)).unwrap();
        for (stops, want) in [(0.0, 0.0), (0.5, 0.0), (1.5, 0.5), (2.5, 1.0), (4.0, 1.0)] {
            assert_eq!(how.weight(f32::exp2(stops)), want, "{stops}");
        }
        assert_eq!(how.weight(f32::MAX), 1.0);
    }

    #[test]
    fn a_map_comes_as_stops_whole_and_halved() {
        let how = How::iso(&said(0x40, &[0.0, 1.0, 0.0, 2.55, 1.0, 0.0, 0.0])).unwrap();
        let near = |got: &[f16], want: &[f32]| {
            let fine = |(a, b): (&f16, &f32)| (a.to_f32() - b).abs() < 2e-3;
            assert!(
                got.len() == want.len() && got.iter().zip(want).all(fine),
                "{got:?}"
            );
        };
        let map = stops(how, [3, 2], 1, vec![0, 100, 7, 200, 100, 9]);
        assert_eq!((map.channels, map.levels), (1, 2));
        near(&map.values, &[0.0, 1.0, 0.07, 2.0, 1.0, 0.09, 1.0]);
        let map = stops(how, [2, 1], 3, vec![10, 20, 30, 40, 50, 60]);
        assert_eq!((map.channels, map.levels), (4, 1));
        near(&map.values, &[0.1, 0.2, 0.3, 0.0, 0.4, 0.5, 0.6, 0.0]);
        // One too large for the graphics card starts with its first half.
        let side = 4098;
        let row = |v: [u8; 2]| v.repeat(side / 2);
        let bytes = [row([0, 100]), row([200, 40])].concat().repeat(side / 2);
        let map = stops(how, [side, side], 1, bytes);
        assert_eq!((map.size, map.levels), ([side / 2; 2], 12));
        near(&map.values[..2], &[0.85; 2]);
        near(&map.values[map.values.len() - 1..], &[0.85]);

        let stopped = Gain::new(how, None, 0, |_| {
            let coded = Coded::packed(vec![0], 1, Sample::U8, 1, Alpha::None);
            Some(([1, 1], coded, 8))
        });
        assert!(stopped.unwrap().stops(&AtomicBool::new(true)).is_none());
        let broken = Gain::new(how, None, 0, |_| panic!("a broken map")).unwrap();
        let on = AtomicBool::new(false);
        assert!(broken.stops(&on).is_none());
        let short = Coded::packed(vec![0; 5], 3, Sample::U8, 1, Alpha::None);
        let short = std::sync::Mutex::new(Some(short));
        let read = move |_: &AtomicBool| Some(([3, 2], short.lock().unwrap().take()?, 8));
        assert!(Gain::new(how, None, 0, read).unwrap().stops(&on).is_none());
    }
}
