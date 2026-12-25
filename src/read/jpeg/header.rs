//! The markers of a JPEG: its size and tables, its scans, and what it says
//! about itself.

use super::huffman::{Table, ends, natural};
use crate::read::{Error, broken};
use libjpeg_turbo_rs::common::tables as standard;
use memchr::memchr;
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Color {
    Gray,
    Rgb,
    YCbCr,
    Cmyk,
    /// The first three inks as YCbCr.
    Ycck,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Each block all at once.
    Sequential,
    Progressive,
    /// Without blocks.
    Lossless,
}

pub struct Component {
    id: u8,
    /// Blocks per MCU, the least a scan is made of, across and down.
    pub h: usize,
    pub v: usize,
    /// Samples across and down.
    pub size: [usize; 2],
    table: usize,
    /// What its coefficients are multiplied by, once a scan has it.
    pub steps: Option<[u16; 64]>,
}

/// Those a scan is decoded with. They stay until a marker replaces them.
struct Tables {
    steps: [Option<[u16; 64]>; 4],
    dc: [Option<Arc<Table>>; 4],
    ac: [Option<Arc<Table>>; 4],
    restart: usize,
    bounds: Bounds,
    /// They are for samples of more than 8 bits.
    deep: bool,
}

/// What arithmetic coding has for tables: for the brightness and for the rest,
/// 16 each.
pub type Bounds = [[u8; 16]; 2];

pub struct Scan {
    pub parts: Vec<Part>,
    /// Its first and last coefficient, in the file's order.
    pub band: [u32; 2],
    /// How many of their lowest bits are left to later scans.
    pub low: u32,
    /// Whether it adds a bit to what earlier scans had.
    pub refines: bool,
    /// MCUs between restart markers, 0 for none.
    pub restart: usize,
    /// For one coded arithmetically.
    pub bounds: Option<Bounds>,
    /// Where its data starts.
    pub data: usize,
}

/// A component in a scan, with its tables.
pub struct Part {
    pub component: usize,
    pub tables: [usize; 2],
    pub dc: Arc<Table>,
    pub ac: Arc<Table>,
}

pub struct Header<'a> {
    file: &'a [u8],
    pub size: [usize; 2],
    pub bits: u32,
    pub kind: Kind,
    arithmetic: bool,
    pub components: Vec<Component>,
    pub color: Color,
    /// Whether Adobe's marker is there.
    pub adobe: bool,
    /// Dots an inch, as a file without Exif says it.
    pub dots: Option<[f64; 2]>,
    /// Whether what says that the file ends has been met.
    pub ended: bool,
    pub exif: Option<&'a [u8]>,
    pub xmp: Option<&'a [u8]>,
    /// The pieces of an XMP too large for one marker, each still with its
    /// name and place in front.
    pub more_xmp: Vec<&'a [u8]>,
    /// Pieces of a profile, each with its number and how many there are.
    pub icc: Vec<&'a [u8]>,
    /// The index of a file with several pictures, and where it starts.
    pub index: Option<(&'a [u8], usize)>,
    /// What ISO 21496-1 says of a picture that is a gain map.
    pub gain: Option<&'a [u8]>,
    tables: Tables,
}

/// Goes from marker to marker.
struct Markers<'a> {
    file: &'a [u8],
    at: usize,
}

impl<'a> Iterator for Markers<'a> {
    type Item = (u8, &'a [u8]);

    /// A marker and what belongs to it. Anything between two is skipped.
    fn next(&mut self) -> Option<(u8, &'a [u8])> {
        loop {
            self.at += memchr(0xff, self.file.get(self.at..)?)? + 1;
            let marker = *self.file.get(self.at)?;
            if marker == 0xff {
                continue;
            }
            self.at += 1;
            match marker {
                // These stand alone.
                0 | 1 | 0xd0..=0xd8 => continue,
                0xd9 => return Some((marker, &[])),
                _ => {}
            }
            let length = self.file.get(self.at..self.at + 2)?;
            let length = usize::from(u16::from_be_bytes([length[0], length[1]])).max(2);
            let body = self.file.get(self.at + 2..self.at + length)?;
            self.at += length;
            return Some((marker, body));
        }
    }
}

/// Whether a marker says what is in the file.
fn is_frame(marker: u8) -> bool {
    matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc)
}

/// The first marker that `wanted` takes, or that of the first scan.
fn first(file: &[u8], wanted: fn(u8) -> bool) -> Option<(u8, &[u8])> {
    (Markers { file, at: 0 }).find(|&(marker, _)| wanted(marker) || marker == 0xda)
}

/// Whether what looks like a JPEG is of another kind that shares its markers
/// and nothing else.
pub fn is_jpeg_ls(file: &[u8]) -> bool {
    let found = first(file, |marker| is_frame(marker) || marker == 0xf7);
    found.is_some_and(|(marker, _)| marker == 0xf7)
}

impl Tables {
    /// Takes in what a marker says of them. One that makes no sense changes
    /// nothing.
    fn take(&mut self, marker: u8, body: &[u8]) {
        match marker {
            0xdb => drop(self.steps(body)),
            0xc4 => drop(self.codes(body)),
            0xcc => {
                for &[place, bound] in body.as_chunks().0 {
                    let [class, number] = [place >> 4 & 1, place & 15].map(usize::from);
                    self.bounds[class][number] = bound;
                }
            }
            0xdd if body.len() >= 2 => {
                self.restart = u16::from_be_bytes([body[0], body[1]]).into();
            }
            _ => {}
        }
    }

    fn steps(&mut self, mut body: &[u8]) -> Option<()> {
        while let [first, rest @ ..] = body {
            let each = if first >> 4 == 0 { 1 } else { 2 };
            let (values, rest) = rest.split_at_checked(64 * each)?;
            let mut table = [0; 64];
            for (k, value) in values.chunks_exact(each).enumerate() {
                table[natural(k)] = value.iter().fold(0, |sum, &b| sum << 8 | u16::from(b));
            }
            *self.steps.get_mut(usize::from(first & 15))? = Some(table);
            body = rest;
        }
        Some(())
    }

    fn codes(&mut self, mut body: &[u8]) -> Option<()> {
        while let [first, rest @ ..] = body {
            let (counts, rest) = rest.split_first_chunk::<16>()?;
            let (symbols, rest) =
                rest.split_at_checked(counts.iter().map(|&c| usize::from(c)).sum())?;
            let dc = first >> 4 == 0;
            let table = Table::new(counts, symbols, dc, self.deep)?;
            let tables = if dc { &mut self.dc } else { &mut self.ac };
            *tables.get_mut(usize::from(first & 15))? = Some(Arc::new(table));
            body = rest;
        }
        Some(())
    }

    /// The table a scan asks for, or where the file has none, as in frames of
    /// Motion JPEG, the one everyone knows.
    fn code(&self, dc: bool, number: u8) -> Result<Arc<Table>, Error> {
        let tables = if dc { &self.dc } else { &self.ac };
        if let Some(Some(table)) = tables.get(usize::from(number)) {
            return Ok(Arc::clone(table));
        }
        let (counts, symbols): (&[u8; 17], &[u8]) = match (dc, number) {
            (true, 0) => (&standard::DC_LUMINANCE_BITS, &standard::DC_LUMINANCE_VALUES),
            (true, 1) => (
                &standard::DC_CHROMINANCE_BITS,
                &standard::DC_CHROMINANCE_VALUES,
            ),
            (false, 0) => (&standard::AC_LUMINANCE_BITS, &standard::AC_LUMINANCE_VALUES),
            (false, 1) => (
                &standard::AC_CHROMINANCE_BITS,
                &standard::AC_CHROMINANCE_VALUES,
            ),
            _ => return Err(broken("a table is missing")),
        };
        // The first of the counts is for codes without a bit.
        let counts = counts.last_chunk().expect("17 counts");
        let table = Table::new(counts, symbols, dc, self.deep).expect("the standard's own table");
        Ok(Arc::new(table))
    }
}

impl<'a> Header<'a> {
    /// All up to the first scan, and that scan.
    pub fn read(file: &'a [u8]) -> Result<(Header<'a>, Scan), Error> {
        let mut header = Header {
            file,
            size: [0; 2],
            bits: 0,
            kind: Kind::Sequential,
            arithmetic: false,
            components: Vec::new(),
            color: Color::Gray,
            adobe: false,
            dots: None,
            ended: false,
            exif: None,
            xmp: None,
            more_xmp: Vec::new(),
            icc: Vec::new(),
            index: None,
            gain: None,
            tables: Tables {
                steps: [None; 4],
                dc: [const { None }; 4],
                ac: [const { None }; 4],
                restart: 0,
                // The standard's own.
                bounds: [[0x10; 16], [5; 16]],
                deep: first(file, is_frame).is_some_and(|(_, body)| body.first() != Some(&8)),
            },
        };
        let (mut jfif, mut transform) = (false, None);
        let mut markers = Markers { file, at: 0 };
        while let Some((marker, body)) = markers.next() {
            match marker {
                _ if is_frame(marker) => header.frame(marker, body)?,
                0xe0 => {
                    if let Some(about) = body.strip_prefix(b"JFIF\0") {
                        jfif = true;
                        header.dots = dots(about);
                    }
                }
                0xe1 => header.said(body),
                0xe2 => {
                    if let Some(part) = body.strip_prefix(b"ICC_PROFILE\0") {
                        header.icc.push(part);
                    } else if let Some(index) = body.strip_prefix(b"MPF\0") {
                        header
                            .index
                            .get_or_insert((index, markers.at - index.len()));
                    } else if let Some(gain) = body.strip_prefix(b"urn:iso:std:iso:ts:21496:-1\0") {
                        header.gain = Some(gain);
                    }
                }
                0xee if body.starts_with(b"Adobe") && body.len() >= 12 => {
                    transform = Some(body[11]);
                }
                0xda => {
                    if header.components.is_empty() {
                        break;
                    }
                    header.adobe = transform.is_some();
                    header.color = header.color(jfif, transform);
                    let scan = header.scan(body, markers.at)?;
                    header.measure(&scan)?;
                    return Ok((header, scan));
                }
                0xd9 => break,
                _ => header.tables.take(marker, body),
            }
        }
        Err(broken("it ends before its picture"))
    }

    /// The scan after one whose data ends at `at`.
    pub fn next(&mut self, at: usize) -> Option<Scan> {
        let mut markers = Markers {
            file: self.file,
            at,
        };
        while let Some((marker, body)) = markers.next() {
            match marker {
                0xda => return self.scan(body, markers.at).ok(),
                0xd9 => {
                    self.ended = true;
                    return None;
                }
                _ => self.tables.take(marker, body),
            }
        }
        None
    }

    fn said(&mut self, body: &'a [u8]) {
        if body.starts_with(b"Exif\0") {
            // One more byte, whose value differs.
            self.exif = self.exif.or(body.get(6..));
        } else if let Some(xmp) = body.strip_prefix(b"http://ns.adobe.com/xap/1.0/\0") {
            self.xmp.get_or_insert(xmp);
        } else if let Some(more) = body.strip_prefix(b"http://ns.adobe.com/xmp/extension/\0") {
            self.more_xmp.push(more);
        }
    }

    fn frame(&mut self, marker: u8, body: &[u8]) -> Result<(), Error> {
        let &[bits, h1, h0, w1, w0, count, ref rest @ ..] = body else {
            return Err(broken("its header is cut short"));
        };
        if !self.components.is_empty() || rest.len() < usize::from(count) * 3 {
            return Err(broken("its header makes no sense"));
        }
        self.bits = bits.into();
        self.size = [[w1, w0], [h1, h0]].map(|v| u16::from_be_bytes(v).into());
        (self.kind, self.arithmetic) = match marker {
            0xc0 | 0xc1 => (Kind::Sequential, false),
            0xc2 => (Kind::Progressive, false),
            0xc3 => (Kind::Lossless, false),
            0xc9 => (Kind::Sequential, true),
            0xca => (Kind::Progressive, true),
            // The same picture in several sizes, of which nobody makes any.
            _ => return Err(Error::Unknown),
        };
        let known = match self.kind {
            Kind::Lossless => (2..=16).contains(&bits),
            _ => bits == 8 || bits == 12,
        };
        if !known {
            return Err(Error::Unknown);
        }
        for &[id, blocks, table] in rest.as_chunks().0.iter().take(count.into()) {
            let (h, v) = (usize::from(blocks >> 4), usize::from(blocks & 15));
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                return Err(broken("its header makes no sense"));
            }
            self.components.push(Component {
                id,
                h,
                v,
                size: [0; 2],
                table: table.into(),
                steps: None,
            });
        }
        if let [one] = &mut self.components[..] {
            // Stored block by block, whatever its factors say.
            (one.h, one.v) = (1, 1);
        }
        if self.size[0] == 0 || !matches!(count, 1 | 3 | 4) {
            return Err(broken("its header makes no sense"));
        }
        Ok(())
    }

    /// Finds out how large each component is.
    fn measure(&mut self, first: &Scan) -> Result<(), Error> {
        if self.size[1] == 0 {
            // A scanner that couldn't know says it after the first scan.
            let (_, at) = intervals(self.file, first);
            let file = self.file;
            if let Some((0xdc, &[h1, h0, ..])) = (Markers { file, at }).next() {
                self.size[1] = u16::from_be_bytes([h1, h0]).into();
            }
        }
        if self.size[1] == 0 {
            return Err(broken("it doesn't say how high it is"));
        }
        let most = self.most();
        for c in &mut self.components {
            c.size = [
                (self.size[0] * c.h).div_ceil(most[0]),
                (self.size[1] * c.v).div_ceil(most[1]),
            ];
        }
        Ok(())
    }

    /// The order in which libjpeg believes the markers.
    fn color(&self, jfif: bool, adobe: Option<u8>) -> Color {
        let ids: Vec<u8> = self.components.iter().map(|c| c.id).collect();
        match (&ids[..], adobe) {
            ([_], _) => Color::Gray,
            ([_, _, _], _) if jfif => Color::YCbCr,
            ([_, _, _], Some(0)) | (b"RGB", None) => Color::Rgb,
            // Nothing would be lossless about the other.
            ([_, _, _], None) if self.kind == Kind::Lossless => Color::Rgb,
            ([_, _, _], _) => Color::YCbCr,
            (_, None | Some(0)) => Color::Cmyk,
            _ => Color::Ycck,
        }
    }

    fn scan(&mut self, body: &[u8], data: usize) -> Result<Scan, Error> {
        let wrong = || broken("its header makes no sense");
        let (&count, rest) = body.split_first().ok_or_else(wrong)?;
        let (parts, rest) = rest
            .split_at_checked(usize::from(count) * 2)
            .ok_or_else(wrong)?;
        let &[first, last, bits, ..] = rest else {
            return Err(wrong());
        };
        let (mut band, mut high, mut low) = ([first, last].map(u32::from), bits >> 4, bits & 15);
        let fits = match (self.kind, band) {
            (Kind::Progressive, [0, last]) => last == 0,
            (Kind::Progressive, [first, last]) => first <= last && last < 64 && count == 1,
            // How samples are foretold, and by how many bits they are shifted.
            (Kind::Lossless, [how, _]) => (1..=7).contains(&how) && u32::from(low) < self.bits,
            (Kind::Sequential, _) => {
                (band, high, low) = ([0, 63], 0, 0);
                true
            }
        };
        let follows = self.kind != Kind::Progressive || high == 0 || low == high - 1;
        if !fits
            || !follows
            || low > 13 && self.kind == Kind::Progressive
            || !(1..=4).contains(&count)
        {
            return Err(wrong());
        }
        let parts = parts.as_chunks().0.iter().enumerate();
        let parts = parts.map(|(i, &[id, tables])| {
            // Some writers number them otherwise here than in the header.
            let named = self.components.iter().position(|c| c.id == id);
            let component = named.unwrap_or(i);
            let c = self.components.get_mut(component).ok_or_else(wrong)?;
            let table = self.tables.steps.get(c.table).copied().flatten();
            c.steps = c.steps.or(table);
            if c.steps.is_none() && self.kind != Kind::Lossless {
                return Err(broken("a table is missing"));
            }
            let tables = [tables >> 4, tables & 15];
            // Those of arithmetic coding are `bounds`.
            let [dc, ac] = if self.arithmetic { [0; 2] } else { tables };
            Ok(Part {
                component,
                tables: tables.map(usize::from),
                dc: self.tables.code(true, dc)?,
                ac: self.tables.code(false, ac)?,
            })
        });
        Ok(Scan {
            parts: parts.collect::<Result<_, Error>>()?,
            band,
            low: low.into(),
            refines: high != 0,
            restart: self.tables.restart,
            bounds: self.arithmetic.then_some(self.tables.bounds),
            data,
        })
    }

    /// The largest number of blocks an MCU has of a component, across and
    /// down.
    pub fn most(&self) -> [usize; 2] {
        let most = |of: fn(&Component) -> usize| self.components.iter().map(of).max().unwrap_or(1);
        [most(|c| c.h), most(|c| c.v)]
    }

    /// MCUs across and down.
    pub fn mcus(&self) -> [usize; 2] {
        let most = self.most();
        [0, 1].map(|i| self.size[i].div_ceil(most[i] * 8))
    }
}

/// The version, a unit, and how many dots across and down there are to it.
fn dots(jfif: &[u8]) -> Option<[f64; 2]> {
    let &[_, _, unit, a, b, c, d, ..] = jfif else {
        return None;
    };
    let units = match unit {
        1 => 1.0,
        2 => 2.54,
        _ => return None,
    };
    Some([[a, b], [c, d]].map(|dots| f64::from(u16::from_be_bytes(dots)) * units))
}

/// The data between two restart markers, and the MCU it begins with.
pub struct Interval {
    pub first: usize,
    pub data: Range<usize>,
}

/// A scan's data as its restart markers cut it, and where it ends.
///
/// They are numbered from 0 to 7 over and over, so when one or two are lost
/// the next still says where it belongs.
pub fn intervals(file: &[u8], scan: &Scan) -> (Vec<Interval>, usize) {
    let (mut all, mut count, mut at) = (Vec::new(), 0, scan.data);
    // None while what comes is out of place.
    let mut from = Some(at);
    let end = loop {
        let Some(found) = file.get(at..).and_then(|rest| memchr(0xff, rest)) else {
            break file.len();
        };
        at += found;
        let marker = match file.get(at + 1) {
            Some(&marker @ 0xd0..=0xd7) if scan.restart > 0 => marker & 7,
            Some(&marker) if ends(marker) => break at,
            Some(0xff) => {
                at += 1;
                continue;
            }
            _ => {
                at += 2;
                continue;
            }
        };
        if let Some(from) = from.take() {
            all.push(Interval {
                first: count * scan.restart,
                data: from..at,
            });
        }
        at += 2;
        match marker.wrapping_sub(count as u8) & 7 {
            lost @ 1..=2 => count += 1 + usize::from(lost),
            // One that was there already: noise, up to the next.
            6 | 7 => continue,
            _ => count += 1,
        }
        from = Some(at);
    };
    if let Some(from) = from {
        all.push(Interval {
            first: count * scan.restart,
            data: from..end,
        });
    }
    (all, end)
}
