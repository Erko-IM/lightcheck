//! SVG, drawn by resvg. A drawing has no pixels of its own, so it gets enough
//! of them to stay sharp on a large screen, or as many as it can be drawn with
//! in a few seconds.

mod growth;
mod work;

use super::{Ask, Error, broken, convert, room};
use crate::color::{Named, Source};
use crate::picture::{About, Alpha, Coded, Picture, Sample};
use flate2::read::GzDecoder;
use rayon::prelude::*;
use resvg::tiny_skia::{PixmapMut, Transform};
use resvg::usvg::roxmltree::{Document, ParsingOptions};
use resvg::usvg::{
    Font, FontData, FontKey, FontResolver, FontdbResolver, ImageHrefResolver, ImageKind, Options,
    Resolvers, Tree,
};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use work::Work;

/// Pixels along the longer side, of which a drawing that says it is larger
/// gets more. One that takes too long gets fewer, but not less than the last.
const SIDE: f64 = 4096.0;
const LONGEST: f64 = 16384.0;
const SHORTEST: f64 = 512.0;
/// Bytes a packed drawing may unpack to.
const TEXT: u64 = 256 << 20;
/// Pieces a drawing's text may be made of.
const PIECES: u32 = 4_000_000;
/// Elements within each other. Each takes some of the stack, and the threads
/// that draw don't have much.
const DEEP: u32 = 256;

pub fn knows(bytes: &[u8], end: &str) -> bool {
    let named = matches!(end, "svg" | "svgz");
    if matches!(
        bytes,
        [0x1f, 0x8b, ..] | [0xff, 0xfe, ..] | [0xfe, 0xff, ..]
    ) {
        return named;
    }
    let start = &bytes[..bytes.len().min(4096)];
    let start = start.strip_prefix(b"\xef\xbb\xbf").unwrap_or(start);
    let tags = start.trim_ascii_start().starts_with(b"<");
    tags && (named || start.windows(4).any(|four| four == b"<svg"))
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let left = Mutex::new(1.0);
    let tree = laid_out(&bytes, &left, false, ask)?;
    ask.go_on()?;
    take(&left, 0.0)?;

    let own = [tree.size().width(), tree.size().height()].map(f64::from);
    let longer = own[0].max(own[1]);
    let mut side = longer.clamp(SIDE, LONGEST);
    let work = loop {
        let work = Work::of(&tree, side / longer);
        let over = work.over();
        if over <= 1.0 {
            break work;
        }
        if side <= SHORTEST {
            return Err(broken("it would take too long to draw"));
        }
        side = (side / over.sqrt().clamp(1.1, 4.0)).max(SHORTEST);
        ask.go_on()?;
    };
    let size = own.map(|v| (v * side / longer).round().max(1.0) as usize);
    let scale = [0, 1].map(|i| (size[i] as f64 / own[i]) as f32);

    let mut pixels: Vec<u8> = room(size[0], size[1], 4)?;
    let stride = size[0] * 4;
    let rows = size[1].div_ceil(work.bands());
    pixels
        .par_chunks_mut(stride * rows)
        .enumerate()
        .try_for_each(|(i, band)| {
            ask.go_on()?;
            let (width, height) = (size[0] as u32, (band.len() / stride) as u32);
            let mut to = PixmapMut::from_bytes(band, width, height)
                .ok_or_else(|| broken("it can't be drawn"))?;
            let place = Transform::from_scale(scale[0], scale[1]);
            let place = place.post_translate(0.0, -((i * rows) as f32));
            // It gives up on shapes that go on for millions of pixels.
            catch_unwind(AssertUnwindSafe(|| resvg::render(&tree, place, &mut to)))
                .map_err(|_| broken("it can't be drawn"))?;
            divide(band);
            Ok(())
        })?;
    ask.go_on()?;
    let coded = Coded::packed(pixels, size[0], Sample::U8, 3, Alpha::Straight);
    let about = About {
        format: "SVG",
        bits: 8,
        ..About::default()
    };
    let source = Source::named(Named::Srgb);
    convert::picture(size, coded, Some(source), about, ask)
}

/// A drawing with everything in its place. One that is `inside` another can't
/// have a third inside. All of them share what one may take, of which some is
/// `left`.
fn laid_out(bytes: &[u8], left: &Mutex<f64>, inside: bool, ask: &Ask) -> Result<Tree, Error> {
    take(left, 0.0)?;
    let mut unpacked = Vec::new();
    let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut packed = GzDecoder::new(bytes).take(TEXT);
        packed.read_to_end(&mut unpacked).map_err(broken)?;
        &unpacked
    } else {
        bytes
    };
    let text = text(bytes);
    take(left, growth::attributes(&text))?;
    let how = ParsingOptions {
        allow_dtd: true,
        nodes_limit: PIECES,
        ..ParsingOptions::default()
    };
    let xml = Document::parse_with_options(&text, how).map_err(broken)?;
    ask.go_on()?;
    take(left, growth::share(&xml, DEEP).unwrap_or(f64::INFINITY))?;
    ask.go_on()?;
    let options = Options {
        // As browsers have it.
        font_size: 16.0,
        max_depth: DEEP,
        ..Options::default()
    };
    Tree::from_xmltree(&xml, &options, &resolvers(left, inside, ask)).map_err(broken)
}

fn take(left: &Mutex<f64>, share: f64) -> Result<(), Error> {
    let mut left = left.lock().unwrap_or_else(PoisonError::into_inner);
    *left -= share;
    if *left < 0.0 {
        return Err(broken("it would take too long to draw"));
    }
    Ok(())
}

/// Colours multiplied by their alpha, as they are drawn, without it.
fn divide(pixels: &mut [u8]) {
    for [r, g, b, a] in pixels.as_chunks_mut().0 {
        if !matches!(a, 0 | 255) {
            let a = u32::from(*a);
            for c in [r, g, b] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

fn text(bytes: &[u8]) -> Cow<'_, str> {
    let wide = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks().0.iter().map(|&two| unit(two)).collect();
        String::from_utf16_lossy(&units).into()
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => wide(rest, u16::from_be_bytes),
        _ => match std::str::from_utf8(bytes) {
            Ok(text) => text.into(),
            // Older programs wrote Latin-1, whose letters are Unicode's first.
            Err(_) => bytes.iter().map(|&b| char::from(b)).collect(),
        },
    }
}

/// What a drawing may take in: fonts, and pictures written out in its own
/// text. Links lead nowhere, neither to files nor further.
fn resolvers<'a>(left: &'a Mutex<f64>, inside: bool, ask: &'a Ask) -> Resolvers<'a> {
    Resolvers {
        image_href: ImageHrefResolver {
            resolve_data: Box::new(move |kind, data, _, _| {
                ask.go_on().ok()?;
                match kind {
                    "image/png" => Some(ImageKind::PNG(data)),
                    "image/jpeg" | "image/jpg" => Some(ImageKind::JPEG(data)),
                    "image/gif" => Some(ImageKind::GIF(data)),
                    "image/webp" => Some(ImageKind::WEBP(data)),
                    "image/svg+xml" if !inside => {
                        laid_out(&data, left, true, ask).ok().map(ImageKind::SVG)
                    }
                    _ => None,
                }
            }),
            resolve_string: Box::new(|_, _, _| None),
        },
        font: &*FONTS,
    }
}

/// The system's fonts, looked for when the first text needs them.
static FONTS: LazyLock<Fonts> = LazyLock::new(|| Fonts {
    all: FontdbResolver::system(),
    others: Mutex::default(),
});

struct Fonts {
    all: FontdbResolver,
    others: Mutex<Others>,
}

/// For a letter one font lacks, the font that has it, if any does. To find out
/// takes asking them all.
type Others = HashMap<(char, Option<FontKey>), Option<FontKey>>;

impl FontResolver for Fonts {
    fn select_font(&self, font: &Font) -> Option<FontKey> {
        self.all.select_font(font)
    }

    fn select_fallback(&self, c: char, font: &Font, used: &[FontKey]) -> Option<FontKey> {
        let mut others = self.others.lock().unwrap_or_else(PoisonError::into_inner);
        *others
            .entry((c, used.first().copied()))
            .or_insert_with(|| self.all.select_fallback(c, font, used))
    }

    fn load(&self, key: FontKey) -> Option<FontData> {
        self.all.load(key)
    }
}
