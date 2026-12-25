//! Files that move: a track of frames, as a video has, instead of pictures.

use super::planes::{Frame, Planes};
use super::{av1_frame, av1_space, format, hevc_frame, hevc_space, means_alpha, pixels, source};
use crate::exif;
use crate::picture::{About, Alpha, Coded, FRAMES, Picture};
use crate::read::{Ask, Error, broken, convert};
use heifer_av1_dec::{Decoder, FrameParser};
use heifer_hevc_dec::SequenceDecoder;
use heifer_hevc_dec::decoder::{CropWindow, DecodeOptions, DecodedFrameView};
use heifer_isobmff::boxes::HevcConfig;
use heifer_isobmff::track::{Track, parse_tracks};
use heifer_isobmff::{HeifFile, hevc_annex_b};
use std::sync::Arc;
use std::time::Duration;

/// `None` if the file is meant to be seen as a still.
pub fn read(bytes: &[u8], ask: &Ask) -> Result<Option<Picture>, Error> {
    pictures(bytes, usize::MAX, ask)
}

/// The first frame, which is there long before the rest.
pub fn early(bytes: &[u8], ask: &Ask) -> Option<Picture> {
    pictures(bytes, 1, ask).ok()?
}

fn pictures(bytes: &[u8], most: usize, ask: &Ask) -> Result<Option<Picture>, Error> {
    let file = HeifFile::parse(bytes).ok();
    let still = file.as_ref().filter(|f| f.item(f.primary_id).is_ok());
    let own = bytes.get(8..12).unwrap_or_default();
    let moves = [b"avis", b"msf1", b"hevc", b"hevx"]
        .iter()
        .any(|b| own == *b);
    if still.is_some() && !moves {
        return Ok(None);
    }
    match frames(bytes, file.as_ref(), most, ask) {
        // There is a still to show instead.
        Err(e) if still.is_some() && e != Error::Stopped => Ok(None),
        result => result.map(Some),
    }
}

fn frames(bytes: &[u8], file: Option<&HeifFile>, most: usize, ask: &Ask) -> Result<Picture, Error> {
    let nothing = || broken("there is no picture in it");
    let tracks = parse_tracks(bytes).map_err(broken)?;
    let refers = |track: &Track, kind: &[u8; 4], to: Option<u32>| {
        let is = |ids: &Vec<u32>| to.is_none_or(|id| ids.contains(&id));
        track
            .references
            .iter()
            .any(|(k, ids)| k.0 == *kind && is(ids))
    };
    let main = tracks.iter().find(|t| {
        let shows = matches!(&t.handler.0, b"pict" | b"vide");
        shows && !refers(t, b"thmb", None) && !refers(t, b"auxl", None)
    });
    let main = main.ok_or_else(nothing)?;
    let alpha = tracks.iter().find(|t| {
        t.samples.len() == main.samples.len()
            && t.auxiliary_type.as_deref().is_none_or(means_alpha)
            && refers(t, b"auxl", Some(main.id))
    });

    // Once through is enough: it goes over and over here.
    let mut once = main.clone();
    once.repeat_edits = false;
    let mut order = once.presentation();
    order.truncate(most);
    let last = order.iter().map(|&(i, _)| i).max().ok_or_else(nothing)?;
    let mut decoder = Frames::new(main, bytes)?;
    let mut alphas = alpha.map(|track| Frames::new(track, bytes)).transpose()?;
    let mut seen: Vec<Option<([usize; 2], u32, Coded)>> = Vec::new();
    let (mut weight, mut cut) = (0, false);
    for i in 0..=last {
        ask.go_on()?;
        let alpha = alphas.as_mut().map(|frames| frames.next(i)).transpose();
        let (planes, alpha) = match (decoder.next(i), alpha) {
            (Ok(planes), Ok(alpha)) => (planes, alpha.flatten()),
            // What there is of one that breaks off still moves.
            (Err(e), _) | (_, Err(e)) if i == 0 => return Err(e),
            _ => break,
        };
        let Some(planes) = planes else {
            seen.push(None);
            continue;
        };
        let (size, bits) = (planes.size, planes.form.depth());
        let alpha = alpha.map(|planes| (planes, Alpha::Straight));
        let coded = pixels(planes, alpha, ask)?;
        weight += coded.bytes.len();
        seen.push(Some((size, bits, coded)));
        if weight > FRAMES {
            cut = i < last;
            break;
        }
    }

    let id = file.map(|file| (file, file.primary_id));
    let space = id.and_then(|(file, id)| source(file, id)).or_else(|| {
        let hevc = main.hevc_config.as_ref().and_then(hevc_space);
        hevc.or_else(|| av1_space(main.av1_config.as_ref()?, &[]))
    });
    let mut exif = id.and_then(|(file, id)| file.exif(id).ok()?);
    let ask = &ask.told(exif.as_deref());
    let mut xmp = id.and_then(|(file, id)| file.xmp(id).ok()?);
    let name = match (id, &main.coding.0) {
        (Some((file, id)), _) => format(file, id),
        (_, b"av01") => "AVIF",
        _ => "HEIC",
    };
    let mut pictures: Vec<Picture> = Vec::new();
    let mut weight = 0;
    for (i, ticks) in order {
        ask.go_on()?;
        if weight > FRAMES {
            cut = true;
            break;
        }
        let Some(Some((size, bits, coded))) = seen.get(i) else {
            continue;
        };
        let first = pictures.first();
        if first.is_some_and(|first| first.size != *size) {
            break;
        }
        let exif = exif.take();
        let about = About {
            format: name,
            bits: *bits,
            facts: exif.as_deref().map(|e| exif::read(e).0).unwrap_or_default(),
            exif,
            xmp: xmp.take(),
            stays: stays(ticks, main.timescale),
            ..Default::default()
        };
        let coded = Coded {
            bytes: Arc::clone(&coded.bytes),
            ..*coded
        };
        pictures.push(convert::picture(*size, coded, space.clone(), about, ask)?);
        weight += pictures.last().map_or(0, Picture::weight);
    }
    let mut pictures = pictures.into_iter();
    let mut first = pictures.next().ok_or_else(nothing)?;
    first.next = pictures.collect();
    first.cut = cut;
    Ok(first)
}

/// How long a frame shows. One that is there for no time at all does so for
/// as long as browsers show it.
fn stays(ticks: u64, second: u32) -> Duration {
    let seconds = ticks as f64 / f64::from(second.max(1));
    match Duration::try_from_secs_f64(seconds) {
        Ok(time) if time > Duration::from_millis(10) => time,
        _ => Duration::from_millis(100),
    }
}

/// A track's frames, in the order they are kept.
struct Frames<'a> {
    track: &'a Track,
    bytes: &'a [u8],
    decoder: Codec,
}

enum Codec {
    /// And how to take a frame's data apart.
    Hevc(Box<SequenceDecoder>, HevcConfig),
    Av1(Box<(Decoder, FrameParser)>),
}

impl<'a> Frames<'a> {
    fn new(track: &'a Track, bytes: &'a [u8]) -> Result<Frames<'a>, Error> {
        // As for a still, with room for the block or so that isn't seen.
        let most = (u64::from(track.width) + 64) * (u64::from(track.height) + 64) * 4;
        let most = most.min(1 << 28);
        let decoder = if let Some(config) = &track.hevc_config {
            let mut decoder = SequenceDecoder::new(DecodeOptions::new().with_max_pixels(most));
            let sets = hevc_annex_b(config, &[]).map_err(broken)?;
            decoder.add_parameter_sets(&sets).map_err(broken)?;
            let mut config = config.clone();
            config.nal_units.clear();
            Codec::Hevc(Box::new(decoder), config)
        } else if let Some(config) = &track.av1_config {
            let decoder = Decoder::new()
                .with_threads(rayon::current_num_threads())
                .with_max_pixels(most);
            let parser = FrameParser::from_config(&config.config_obus).map_err(broken)?;
            Codec::Av1(Box::new((decoder, parser)))
        } else {
            return Err(broken(format!("its frames are {}", track.coding)));
        };
        Ok(Frames {
            track,
            bytes,
            decoder,
        })
    }

    /// `None` for a frame that can't be shown without one that isn't there.
    fn next(&mut self, i: usize) -> Result<Option<Planes>, Error> {
        let data = self.track.sample_data(self.bytes, i).map_err(broken)?;
        match &mut self.decoder {
            Codec::Hevc(decoder, config) => {
                let stream = hevc_annex_b(config, data).map_err(broken)?;
                let frame = decoder.decode_or_skip(&stream).map_err(broken)?;
                let Some(frame) = frame else {
                    return Ok(None);
                };
                let window = CropWindow::full(frame.widths, frame.heights);
                let view = DecodedFrameView::U16(&frame, window);
                self.planes(&hevc_frame(&view)).map(Some)
            }
            Codec::Av1(both) => {
                let (decoder, parser) = &mut **both;
                let mut best = None;
                for frame in parser.parse(data).map_err(broken)?.iter().take(32) {
                    if let Some(picture) = decoder.decode_native(frame).map_err(broken)? {
                        best = Some((picture, frame.sequence.color));
                    }
                }
                let best = best.map(|(picture, color)| self.planes(&av1_frame(&picture, &color)));
                best.transpose()
            }
        }
    }

    fn planes(&self, frame: &Frame) -> Result<Planes, Error> {
        let shown = [self.track.width as usize, self.track.height as usize];
        // A track may leave its size out.
        let size = [0, 1].map(|i| match shown[i] {
            0 => frame.size[i],
            shown => shown.min(frame.size[i]),
        });
        let mut planes = Planes::new(frame.form, size)?;
        planes.put(frame, size, [0, 0])?;
        Ok(planes)
    }
}
