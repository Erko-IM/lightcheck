//! GIMP's XCF: the layers that can be seen, put together the way GIMP does
//! it.
//!
//! Layers are stored in small tiles. The picture is made in bands, each on a
//! thread of its own, from those tiles that reach into the band. Colours stay
//! the file's own numbers until one has to mix with another, so a picture
//! with nothing to mix comes out value for value as it was saved.

use super::bytes::Bytes;
use super::convert::{self, Way};
use super::{Ask, Error, blend, broken, room};
use crate::color::{Kind, Named, Said, Source};
use crate::picture::{About, Alpha, Coded, Full, Level, Light, Picture, Sample};
use blend::{How, Mixer, Mode, Pixel, Space};
use bytemuck::Zeroable;
use flate2::{Decompress, FlushDecompress};
use half::f16;
use rayon::prelude::*;
use std::iter::Peekable;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Pixels along a tile's sides.
const TILE: usize = 64;
/// Rows of a band. A tile that lies across two of them is unpacked twice.
const BAND: usize = 128;
/// Groups inside groups go no deeper than anyone would nest them.
const DEEPEST: usize = 64;

/// Numbers of the properties there is a use for.
const COLORS: u32 = 1;
const OPACITY: u32 = 6;
const MODE: u32 = 7;
const VISIBLE: u32 = 8;
const APPLY_MASK: u32 = 11;
const OFFSETS: u32 = 15;
const COMPRESSION: u32 = 17;
const PARASITES: u32 = 21;
const GROUP: u32 = 29;
const ITEM_PATH: u32 = 30;
const FLOAT_OPACITY: u32 = 33;
const COMPOSITE_MODE: u32 = 35;
const COMPOSITE_SPACE: u32 = 36;
const BLEND_SPACE: u32 = 37;

pub fn knows(bytes: &[u8], _: &str) -> bool {
    bytes.starts_with(b"gimp xcf ")
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    let (file, layers) = File::new(&bytes)?;
    let own = file.icc.and_then(Source::from_icc);
    let own = own.unwrap_or_else(|| Source::assumed(ask.untagged));
    let source = match file.space {
        Space::Own => own.clone(),
        Space::Light => curved(&own, Source::linear(Named::Srgb), ", linear"),
        _ => curved(&own, Source::named(Named::Srgb), ""),
    };
    let maker = Maker {
        mixer: Mixer::new(&own, file.space),
        file: &file,
        clear: AtomicBool::new(false),
    };
    let (bits, float) = match file.number {
        Number::U8 => (8, false),
        Number::U16 => (16, false),
        Number::U32 => (32, false),
        Number::F16 => (16, true),
        Number::F32 | Number::F64 => (32, true),
    };
    let about = About {
        format: "XCF",
        bits,
        float,
        short: file.short.load(Ordering::Relaxed),
        ..Default::default()
    };
    if bits > 16 || float {
        let (way, source) = Way::new(Some(source), 3, ask.untagged)?;
        let light = maker.bands(&layers, 1, ask, |from, to: &mut [Light]| {
            let colors: Vec<f32> = from.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            let mut row: Vec<Pixel> = from.to_vec();
            way.run(3, &colors, &mut row)?;
            convert::multiply(&mut row);
            convert::keep(&mut row, to);
            Ok(())
        })?;
        let full = Full::Light(Level {
            size: file.size,
            light,
        });
        return Ok(Picture::new(file.size, source, full, about));
    }
    // Greys take one number and the alpha.
    let colors = if file.gray { 1 } else { 3 };
    let each = (colors + 1) * file.number.bytes();
    let bytes = maker.bands(&layers, each, ask, |from, to: &mut [u8]| {
        for (p, to) in from.iter().zip(to.chunks_exact_mut(each)) {
            let numbers = p[..colors].iter().chain(&p[3..]);
            if bits == 8 {
                for (v, to) in numbers.zip(to) {
                    *to = (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
            } else {
                for (v, to) in numbers.zip(to.as_chunks_mut().0) {
                    let v = (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
                    *to = v.to_le_bytes();
                }
            }
        }
        Ok(())
    })?;
    let coded = Coded {
        bytes: Arc::new(bytes),
        start: 0,
        stride: file.size[0] * each,
        sample: if bits == 8 { Sample::U8 } else { Sample::U16 },
        colors,
        channels: colors + 1,
        alpha: if maker.clear.into_inner() {
            Alpha::Straight
        } else {
            Alpha::None
        },
    };
    convert::picture(file.size, coded, Some(source), about, ask)
}

/// The colours of a profile without its curve, which only some numbers go by.
fn curved(own: &Source, by: Source, how: &str) -> Source {
    if !matches!(own.kind, Kind::Curves(_)) {
        return by;
    }
    Source {
        name: format!("{}{how}", own.name),
        to_xyz: own.to_xyz,
        said: Said::Otherwise,
        ..by
    }
}

/// How a colour or an alpha is stored.
#[derive(Clone, Copy, PartialEq)]
enum Number {
    U8,
    U16,
    U32,
    F16,
    F32,
    F64,
}

impl Number {
    fn bytes(self) -> usize {
        match self {
            Number::U8 => 1,
            Number::U16 | Number::F16 => 2,
            Number::U32 | Number::F32 => 4,
            Number::F64 => 8,
        }
    }

    /// Highest byte first, and 0 to 1 for what isn't floating point.
    fn get(self, b: &[u8]) -> f32 {
        match (self, b) {
            (Number::U8, &[b]) => f32::from(b) / 255.0,
            (Number::U16, &[a, b]) => f32::from(u16::from_be_bytes([a, b])) / 65535.0,
            (Number::F16, &[a, b]) => f16::from_be_bytes([a, b]).to_f32(),
            (Number::U32, &[a, b, c, d]) => {
                (f64::from(u32::from_be_bytes([a, b, c, d])) / f64::from(u32::MAX)) as f32
            }
            (Number::F32, &[a, b, c, d]) => f32::from_be_bytes([a, b, c, d]),
            (_, &[a, b, c, d, e, f, g, h]) => f64::from_be_bytes([a, b, c, d, e, f, g, h]) as f32,
            _ => 0.0,
        }
    }
}

struct File<'a> {
    bytes: &'a [u8],
    version: u32,
    size: [usize; 2],
    gray: bool,
    number: Number,
    /// What the numbers are: light, or light through a curve.
    space: Space,
    /// 0 for none, 1 for runs of the same byte, 2 for zlib.
    packing: u8,
    /// Of a picture with a palette: red, green and blue of each colour.
    palette: &'a [u8],
    icc: Option<&'a [u8]>,
    /// Whether something in it is past its end.
    short: AtomicBool,
}

/// A layer or, with others inside, a group.
struct Layer<'a> {
    /// Where its corner is on the picture.
    at: [i64; 2],
    size: [usize; 2],
    /// GIMP's number for grey, RGB or palette, each without and with alpha.
    kind: u32,
    seen: bool,
    opacity: f32,
    how: How,
    tiles: Option<Tiles<'a>>,
    mask: Option<Tiles<'a>>,
    /// From the bottom up.
    inside: Option<Vec<Layer<'a>>>,
}

/// Where the tiles of a layer or a mask are in the file, row by row.
struct Tiles<'a> {
    places: Vec<&'a [u8]>,
    /// Bytes of one pixel.
    pixel: usize,
}

/// One of the numbered properties of a picture or a layer.
struct Property<'a> {
    id: u32,
    value: Bytes<'a>,
}

impl<'a> File<'a> {
    /// The file, and its layers from the bottom up.
    fn new(bytes: &'a [u8]) -> Result<(File<'a>, Vec<Layer<'a>>), Error> {
        let early = || broken("it ends early");
        // "gimp xcf file" at first, and "gimp xcf v001" and so on since.
        let version = bytes.get(10..13).and_then(|v| std::str::from_utf8(v).ok());
        let version = version.and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut rest = Bytes(bytes.get(14..).ok_or_else(early)?);
        let mut next = || rest.u32().ok_or_else(early);
        let size = [next()? as usize, next()? as usize];
        let kind = next()?;
        let precision = if version >= 4 { next()? } else { 150 };
        let (number, space) = precision_of(version, precision)
            .ok_or_else(|| broken(format!("its numbers are of an unknown kind ({precision})")))?;
        let mut file = File {
            bytes,
            version,
            size,
            gray: kind == 1,
            number,
            space,
            packing: 0,
            palette: &[],
            icc: None,
            short: AtomicBool::new(false),
        };
        while let Some(mut property) = file.property(&mut rest) {
            match property.id {
                // The very first version kept no colours that make sense.
                COLORS if version > 0 => file.palette = property.value.0.get(4..).unwrap_or(&[]),
                COMPRESSION => file.packing = property.value.u8().unwrap_or(0),
                PARASITES => file.icc = parasite(property.value, b"icc-profile"),
                _ => {}
            }
        }
        let (mut flat, mut tiles) = (Vec::new(), 0);
        let too_large = || broken("it is larger than what it has layers for");
        while let Some(at) = file.place(&mut rest).filter(|&at| at > 0) {
            // One that can't be read leaves the others to be seen.
            let Some(layer) = file.layer(at) else {
                continue;
            };
            // Each tile is somewhere in the file, so there can't be more of
            // them than the file has room for.
            tiles += layer.1.count();
            if tiles > bytes.len() {
                return Err(too_large());
            }
            flat.push(layer);
        }
        if flat.is_empty() {
            return Err(broken("there is no layer in it that can be read"));
        }
        // Nor is there much of a picture without any.
        let pixels = size[0].saturating_mul(size[1]);
        if pixels / (TILE * TILE) / 64 > tiles + 64 {
            return Err(too_large());
        }
        let layers = nest(&mut flat.into_iter().peekable(), 0);
        Ok((file, layers))
    }

    /// What there is from a place in the file on.
    fn from(&self, at: usize) -> Option<&'a [u8]> {
        let rest = self.bytes.get(at..).filter(|rest| !rest.is_empty());
        self.short.fetch_or(rest.is_none(), Ordering::Relaxed);
        rest
    }

    /// The next one, and none at the end of the list.
    fn property(&self, rest: &mut Bytes<'a>) -> Option<Property<'a>> {
        let (id, mut length) = (rest.u32()?, rest.u32()? as usize);
        if id == COLORS {
            // GIMP itself once wrote a wrong length for these.
            let count = Bytes(rest.0).u32()? as usize;
            length = 4 + count.checked_mul(if self.version == 0 { 1 } else { 3 })?;
        }
        let value = Bytes(rest.take(length)?);
        (id > 0).then_some(Property { id, value })
    }

    /// Where something is in the file.
    fn place(&self, rest: &mut Bytes) -> Option<usize> {
        if self.version >= 11 {
            usize::try_from(rest.u64()?).ok()
        } else {
            rest.u32().map(|at| at as usize)
        }
    }

    /// How many groups a layer is in, and the layer.
    fn layer(&self, at: usize) -> Option<(usize, Layer<'a>)> {
        let mut rest = Bytes(self.from(at)?);
        let size = [rest.u32()? as usize, rest.u32()? as usize];
        let kind = rest.u32().filter(|&kind| kind < 6)?;
        let name = rest.u32()? as usize;
        rest.take(name)?;
        let mut layer = Layer {
            at: [0, 0],
            size,
            kind,
            seen: true,
            opacity: 1.0,
            how: How::default(),
            tiles: None,
            mask: None,
            inside: None,
        };
        let (mut masked, mut depth, mut mode) = (true, 0, 0);
        let mut chosen = [0i32; 3];
        while let Some(Property { id, mut value }) = self.property(&mut rest) {
            match id {
                OPACITY => layer.opacity = value.u32()?.min(255) as f32 / 255.0,
                FLOAT_OPACITY => layer.opacity = f32::from_bits(value.u32()?).clamp(0.0, 1.0),
                MODE => mode = value.u32()?,
                VISIBLE => layer.seen = value.u32()? != 0,
                APPLY_MASK => masked = value.u32()? != 0,
                OFFSETS => layer.at = [0, 1].map(|_| i64::from(value.u32().unwrap_or(0) as i32)),
                GROUP => layer.inside = Some(Vec::new()),
                ITEM_PATH => depth = (value.0.len() / 4).saturating_sub(1),
                COMPOSITE_MODE => chosen[0] = value.u32()? as i32,
                COMPOSITE_SPACE => chosen[1] = value.u32()? as i32,
                BLEND_SPACE => chosen[2] = value.u32()? as i32,
                _ => {}
            }
        }
        layer.how = How::new(mode, chosen.map(i32::unsigned_abs));
        let (pixels, mask) = (self.place(&mut rest)?, self.place(&mut rest)?);
        let samples = [3, 4, 1, 2, 1, 2][kind as usize];
        if layer.inside.is_none() {
            layer.tiles = Some(self.tiles(pixels, size, samples)?);
        }
        if mask > 0 && masked {
            layer.mask = Some(self.mask(mask, size)?);
        }
        Some((depth, layer))
    }

    fn mask(&self, at: usize, size: [usize; 2]) -> Option<Tiles<'a>> {
        let mut rest = Bytes(self.from(at)?);
        let own = [rest.u32()? as usize, rest.u32()? as usize];
        let name = rest.u32()? as usize;
        rest.take(name)?;
        while self.property(&mut rest).is_some() {}
        let pixels = self.place(&mut rest)?;
        (own == size).then(|| self.tiles(pixels, size, 1))?
    }

    fn tiles(&self, at: usize, size: [usize; 2], samples: usize) -> Option<Tiles<'a>> {
        let mut rest = Bytes(self.from(at)?);
        let pixel = samples * self.number.bytes();
        let own = [rest.u32()?, rest.u32()?, rest.u32()?].map(|v| v as usize);
        // Smaller copies come after the full size.
        let first = self.place(&mut rest)?;
        let mut rest = Bytes(self.from(first)?);
        if own != [size[0], size[1], pixel] || [rest.u32()? as usize, rest.u32()? as usize] != size
        {
            return None;
        }
        let count = size[0].div_ceil(TILE).checked_mul(size[1].div_ceil(TILE))?;
        let mut places = Vec::new();
        let mut this = self.place(&mut rest)?;
        // A list that is empty stands for a layer nothing was drawn on.
        while this > 0 && places.len() < count {
            let next = self.place(&mut rest)?;
            let from = self.from(this)?;
            // So does a tile without a length.
            places.push(if next == this { &[] } else { from });
            this = next;
        }
        (places.is_empty() || places.len() == count).then_some(Tiles { places, pixel })
    }
}

fn precision_of(version: u32, precision: u32) -> Option<(Number, Space)> {
    let modern = match (version, precision) {
        (4, 0) => 150,
        (4, 1) => 250,
        (4, 2) => 300,
        (4, 3) => 500,
        (4, 4) => 600,
        (5 | 6, 400..600) => precision + 100,
        (4, _) => return None,
        _ => precision,
    };
    let number = match modern / 100 {
        1 => Number::U8,
        2 => Number::U16,
        3 => Number::U32,
        5 => Number::F16,
        6 => Number::F32,
        7 => Number::F64,
        _ => return None,
    };
    let space = match modern % 100 {
        0 => Space::Light,
        50 => Space::Own,
        75 => Space::Perceptual,
        _ => return None,
    };
    Some((number, space))
}

/// Something GIMP keeps along with the picture, by its name.
fn parasite<'a>(mut all: Bytes<'a>, wanted: &[u8]) -> Option<&'a [u8]> {
    loop {
        let length = all.u32()? as usize;
        let name = all.take(length)?;
        all.u32()?;
        let length = all.u32()? as usize;
        let value = all.take(length)?;
        if name.strip_suffix(b"\0") == Some(wanted) {
            return Some(value);
        }
    }
}

/// Puts layers into their groups. The file lists them from the top down, each
/// group ahead of what is in it.
fn nest<'a>(
    flat: &mut Peekable<impl Iterator<Item = (usize, Layer<'a>)>>,
    depth: usize,
) -> Vec<Layer<'a>> {
    let mut all = Vec::new();
    while let Some((_, mut layer)) = flat.next_if(|(own, _)| *own >= depth) {
        if let Some(inside) = &mut layer.inside
            && depth < DEEPEST
        {
            *inside = nest(flat, depth + 1);
        }
        if layer.seen && layer.opacity > 0.0 {
            all.push(layer);
        }
    }
    all.reverse();
    all
}

impl Layer<'_> {
    fn count(&self) -> usize {
        let of = |tiles: &Option<Tiles>| tiles.as_ref().map_or(0, |t| t.places.len());
        of(&self.tiles) + of(&self.mask)
    }
}

/// Some rows of the picture on their way to being finished.
struct Canvas {
    y: usize,
    size: [usize; 2],
    pixels: Vec<Pixel>,
}

/// What a thread unpacks tiles into.
struct Desk {
    inflate: Decompress,
    pixels: Vec<u8>,
    mask: Vec<u8>,
}

/// The part of a tile that is on the canvas.
struct Piece {
    /// Which tile, and how wide and high it is.
    tile: usize,
    whole: [usize; 2],
    /// Where the part starts in the tile and on the canvas.
    from: [usize; 2],
    to: [usize; 2],
    size: [usize; 2],
}

struct Maker<'a> {
    file: &'a File<'a>,
    mixer: Mixer,
    /// Whether anything can be seen through the picture.
    clear: AtomicBool,
}

impl Maker<'_> {
    /// The whole picture, `each` of `T` a pixel, `put` making them out of a
    /// row at a time.
    fn bands<T: Zeroable + Send>(
        &self,
        layers: &[Layer],
        each: usize,
        ask: &Ask,
        put: impl Fn(&[Pixel], &mut [T]) -> Result<(), Error> + Sync,
    ) -> Result<Vec<T>, Error> {
        let [width, height] = self.file.size;
        let mut out = room(width, height, each)?;
        let desk = || Desk {
            inflate: Decompress::new(true),
            pixels: Vec::new(),
            mask: Vec::new(),
        };
        out.par_chunks_mut(width * each * BAND)
            .enumerate()
            .try_for_each_init(desk, |desk, (i, out)| {
                let rows = out.len() / (width * each);
                let mut canvas = Canvas::new(i * BAND, [width, rows]);
                self.draw(layers, &mut canvas, &mut true, desk, ask)?;
                if canvas.pixels.iter().any(|p| p[3] < 1.0) {
                    self.clear.store(true, Ordering::Relaxed);
                }
                let rows = canvas.pixels.chunks_exact(width);
                rows.zip(out.chunks_exact_mut(width * each))
                    .try_for_each(|(from, to)| put(from, to))
            })?;
        Ok(out)
    }

    /// Lays layers onto the canvas from the bottom up. `bare` is whether there
    /// is nothing yet under them, and so nothing for their modes to work with.
    fn draw(
        &self,
        layers: &[Layer],
        canvas: &mut Canvas,
        bare: &mut bool,
        desk: &mut Desk,
        ask: &Ask,
    ) -> Result<(), Error> {
        for layer in layers {
            ask.go_on()?;
            let Some(inside) = &layer.inside else {
                self.lay(layer, None, canvas, *bare, desk)?;
                *bare = false;
                continue;
            };
            if layer.how.mode != Mode::PassThrough {
                let mut own = Canvas::new(canvas.y, canvas.size);
                self.draw(inside, &mut own, &mut true, desk, ask)?;
                self.lay(layer, Some(&own), canvas, *bare, desk)?;
                *bare = false;
            } else if layer.opacity == 1.0 && layer.mask.is_none() {
                self.draw(inside, canvas, bare, desk, ask)?;
            } else {
                // Its layers go right onto those below the group, and as much
                // of that as the group is there takes their place.
                let mut own = Canvas {
                    pixels: canvas.pixels.clone(),
                    ..*canvas
                };
                self.draw(inside, &mut own, bare, desk, ask)?;
                self.lay(layer, Some(&own), canvas, false, desk)?;
            }
        }
        Ok(())
    }

    /// Lays one layer onto the canvas, or what a group has come to.
    fn lay(
        &self,
        layer: &Layer,
        group: Option<&Canvas>,
        canvas: &mut Canvas,
        bare: bool,
        desk: &mut Desk,
    ) -> Result<(), Error> {
        // A group is as large as what is in it, and only its mask says where
        // it ends.
        let (at, size) = if group.is_some() && layer.mask.is_none() {
            ([0, 0], self.file.size)
        } else {
            (layer.at, layer.size)
        };
        if layer.how.clips() && !bare {
            canvas.clip(at, size);
        }
        for piece in canvas.pieces(at, size) {
            let Desk {
                inflate,
                pixels,
                mask,
            } = &mut *desk;
            if let Some(tiles) = &layer.tiles {
                self.unpack(tiles, &piece, inflate, pixels)?;
            }
            if let Some(tiles) = &layer.mask {
                self.unpack(tiles, &piece, inflate, mask)?;
            }
            let mut over = [[0f32; 4]; TILE];
            let mut parts = [layer.opacity; TILE];
            let (over, parts) = (&mut over[..piece.size[0]], &mut parts[..piece.size[0]]);
            for y in 0..piece.size[1] {
                let start = (piece.to[1] + y) * canvas.size[0] + piece.to[0];
                let first = (piece.from[1] + y) * piece.whole[0] + piece.from[0];
                match (group, &layer.tiles) {
                    (Some(group), _) => {
                        over.copy_from_slice(&group.pixels[start..][..piece.size[0]])
                    }
                    (None, Some(tiles)) => {
                        self.pixels(layer.kind, &pixels[first * tiles.pixel..], over)
                    }
                    _ => {}
                }
                if let Some(tiles) = &layer.mask {
                    let from = mask[first * tiles.pixel..].chunks_exact(tiles.pixel);
                    for (part, from) in parts.iter_mut().zip(from) {
                        *part = layer.opacity * self.file.number.get(from);
                    }
                }
                let under = &mut canvas.pixels[start..][..piece.size[0]];
                let place = [piece.to[0], canvas.y + piece.to[1] + y];
                self.mixer.row(&layer.how, bare, place, over, parts, under);
            }
        }
        Ok(())
    }

    fn pixels(&self, kind: u32, from: &[u8], to: &mut [Pixel]) {
        let number = self.file.number;
        let bytes = number.bytes();
        let samples = [3, 4, 1, 2, 1, 2][kind as usize];
        let alpha = kind % 2 == 1;
        for (p, to) in from.chunks_exact(samples * bytes).zip(to) {
            let get = |i: usize| number.get(&p[i * bytes..][..bytes]);
            let a = if alpha { get(samples - 1) } else { 1.0 };
            *to = match kind {
                0 | 1 => [get(0), get(1), get(2), a],
                2 | 3 => {
                    let v = get(0);
                    [v, v, v, a]
                }
                _ => {
                    let at = usize::from(p[0]) * 3;
                    let color = self.file.palette.get(at..at + 3);
                    let color = color.map_or([p[0]; 3], |c| [c[0], c[1], c[2]]);
                    let [r, g, b] = color.map(|v| f32::from(v) / 255.0);
                    [r, g, b, a]
                }
            };
        }
    }

    /// A tile's pixels, each number highest byte first.
    fn unpack(
        &self,
        tiles: &Tiles,
        piece: &Piece,
        inflate: &mut Decompress,
        to: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let bad = || broken("part of a layer is damaged");
        to.clear();
        to.resize(piece.whole[0] * piece.whole[1] * tiles.pixel, 0);
        let from = match tiles.places.get(piece.tile) {
            Some(from) if !from.is_empty() => *from,
            _ => return Ok(()),
        };
        match self.file.packing {
            0 => {
                let length = to.len();
                to.copy_from_slice(from.get(..length).ok_or_else(bad)?);
            }
            1 => runs(from, tiles.pixel, to).ok_or_else(bad)?,
            2 => {
                inflate.reset(true);
                let done = inflate.decompress(from, to, FlushDecompress::Finish);
                if done.is_err() || inflate.total_out() < to.len() as u64 {
                    return Err(bad());
                }
            }
            _ => return Err(broken("it is packed in a way GIMP never used")),
        }
        // Files older than this have them in the order of the machine that
        // wrote them, nearly always the lowest first.
        let bytes = self.file.number.bytes();
        if self.file.version < 12 && bytes > 1 {
            to.chunks_exact_mut(bytes).for_each(<[u8]>::reverse);
        }
        Ok(())
    }
}

/// Unpacks runs: all first bytes of the pixels, then all second ones, and so
/// on.
fn runs(mut from: &[u8], pixel: usize, to: &mut [u8]) -> Option<()> {
    for first in 0..pixel {
        let mut out = to[first..].iter_mut().step_by(pixel);
        while out.len() > 0 {
            let (&code, rest) = from.split_first()?;
            from = rest;
            let mut long = || {
                let (length, rest) = from.split_first_chunk()?;
                from = rest;
                Some(usize::from(u16::from_be_bytes(*length)))
            };
            let (length, same) = match code {
                127 => (long()?, true),
                128 => (long()?, false),
                0..127 => (usize::from(code) + 1, true),
                _ => (256 - usize::from(code), false),
            };
            if length > out.len() {
                return None;
            }
            if same {
                let (&value, rest) = from.split_first()?;
                from = rest;
                (&mut out).take(length).for_each(|to| *to = value);
            } else {
                let (some, rest) = from.split_at_checked(length)?;
                from = rest;
                some.iter()
                    .zip(&mut out)
                    .for_each(|(&value, to)| *to = value);
            }
        }
    }
    Some(())
}

impl Canvas {
    fn new(y: usize, size: [usize; 2]) -> Canvas {
        Canvas {
            y,
            size,
            pixels: vec![[0.0; 4]; size[0] * size[1]],
        }
    }

    /// Leaves nothing outside of where a layer is.
    fn clip(&mut self, at: [i64; 2], size: [usize; 2]) {
        let inside = |v: usize, i: usize| (0..size[i] as i64).contains(&(v as i64 - at[i]));
        for (y, row) in self.pixels.chunks_exact_mut(self.size[0]).enumerate() {
            let there = inside(self.y + y, 1);
            for (x, p) in row.iter_mut().enumerate() {
                if !there || !inside(x, 0) {
                    *p = [0.0; 4];
                }
            }
        }
    }

    /// Those parts of a layer's tiles that are on it.
    fn pieces(&self, at: [i64; 2], size: [usize; 2]) -> impl Iterator<Item = Piece> + use<> {
        // Where the layer starts and ends as seen from the canvas's corner.
        let start = [at[0], at[1] - self.y as i64];
        let own = self.size;
        let across = size[0].div_ceil(TILE);
        let range = move |i: usize| {
            let low = (-start[i]).clamp(0, size[i] as i64) as usize;
            let high = (own[i] as i64 - start[i]).clamp(0, size[i] as i64) as usize;
            (low, high.max(low))
        };
        let (left, right) = range(0);
        let (top, bottom) = range(1);
        let tiles = |low: usize, high: usize| low / TILE..high.div_ceil(TILE).max(low / TILE);
        let columns = tiles(left, right);
        tiles(top, bottom).flat_map(move |row| {
            columns.clone().map(move |column| {
                let corner = [column * TILE, row * TILE];
                let whole = [0, 1].map(|i| TILE.min(size[i] - corner[i]));
                let low = [left.max(corner[0]), top.max(corner[1])];
                let high = [
                    right.min(corner[0] + whole[0]),
                    bottom.min(corner[1] + whole[1]),
                ];
                Piece {
                    tile: row * across + column,
                    whole,
                    from: [low[0] - corner[0], low[1] - corner[1]],
                    to: [0, 1].map(|i| (low[i] as i64 + start[i]) as usize),
                    size: [high[0] - low[0], high[1] - low[1]],
                }
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::trial::{numbers, sample};

    /// GIMP made both files. There are groups in it, of which one lets
    /// through what is below, masks, modes, a layer that is hidden and one
    /// that clips.
    #[test]
    fn layers_come_together_as_in_gimp() {
        let (ours, gimps) = (sample("xcf-layers.xcf", 0), sample("xcf-layers.png", 0));
        assert_eq!((ours.size, ours.bits), (gimps.size, gimps.bits));
        let (ours, gimps) = (numbers(&ours), numbers(&gimps));
        assert_eq!(ours.len(), gimps.len());
        let most = ours.iter().zip(&gimps).map(|(a, b)| a.abs_diff(*b)).max();
        assert_eq!(most, Some(1));
    }
}
