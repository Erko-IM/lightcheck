//! JPEG. Strips of the picture are made into symbols side by side, then comes
//! the best code for all of them together, and then each strip's bits, again
//! side by side. The file is the same as if one had written it from start to
//! end.

use super::Plan;
use super::sheet::Sheet;
use crate::exif::{Block, Value};
use rayon::prelude::*;
use std::array::from_fn;
use std::sync::atomic::{AtomicBool, Ordering};

/// The format could say 65535, but what most programs read with stops here.
const LONGEST: usize = 65500;

/// About how many rows a strip has.
const STRIP: usize = 64;

/// Bytes that fit into a marker, and those of what goes into several.
const MOST: usize = 65533;
const PART: usize = 65400;

pub fn encode(sheet: &Sheet, plan: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    if sheet.size.iter().any(|&side| side > LONGEST) {
        return Err(format!(
            "JPEG can't be wider or higher than {LONGEST} pixels"
        ));
    }
    if sheet.icc.as_ref().is_some_and(|icc| icc.len() > PART * 255) {
        return Err("its colour profile is too large for JPEG".into());
    }
    let frame = Frame::new(sheet, plan.quality)?;
    let mut strips = (0..frame.strips())
        .into_par_iter()
        .map(|i| {
            if stop.load(Ordering::Relaxed) {
                return Err("stopped".to_string());
            }
            Ok(frame.strip(i))
        })
        .collect::<Result<Vec<Strip>, String>>()?;
    follow_on(&mut strips);
    let codes: [Code; 4] = from_fn(|table| {
        let count = |s: &Strip, symbol| u64::from(s.counts[table * 256 + symbol]);
        Code::new(&from_fn(|symbol| {
            strips.iter().map(|s| count(s, symbol)).sum()
        }))
    });
    let mut file = head(sheet, &frame, &codes);
    let codes: Vec<[u32; 2]> = codes.iter().flat_map(|code| code.each).collect();
    let starts = strips.iter().scan(0, |at, strip| {
        let start = *at;
        *at += strip.bits(&codes);
        Some(start)
    });
    let starts: Vec<u64> = starts.collect();
    let parts: Vec<Vec<u8>> = (0..strips.len())
        .into_par_iter()
        .map(|i| write(&strips, i, starts[i], &codes))
        .collect();
    file.reserve(parts.iter().map(Vec::len).sum::<usize>() + 2);
    for part in parts {
        file.extend(part);
    }
    file.extend([0xff, 0xd9]);
    Ok(file)
}

/// How the picture is stored.
struct Frame<'a> {
    samples: &'a [u8],
    size: [usize; 2],
    channels: usize,
    /// Pixels across and down for one sample of colour.
    spread: usize,
    /// What coefficients are divided by, for brightness and for colour.
    steps: [[u8; 64]; 2],
    /// The same, for what `transform` gives.
    parts: [[f32; 64]; 2],
    /// How far coefficients are moved towards 0 before they are rounded. That
    /// saves more bytes than the same loss through larger steps, but for the
    /// highest qualities.
    towards_0: f32,
}

/// A strip as the symbols that say its coefficients.
struct Strip {
    /// Each a symbol, the table it is from above it, and its value's bits
    /// below it.
    tokens: Vec<u32>,
    /// How often each is in it, table by table.
    counts: Box<[u32; 1024]>,
    /// Where the first brightness of each component is said, what it is, and
    /// what the last one is.
    ends: Vec<(usize, i32, i32)>,
}

/// Where the k-th coefficient of a block belongs, in rows.
const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// The standard's steps at quality 50, for brightness and for colour.
const STEPS: [[u8; 64]; 2] = [
    [
        16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69,
        56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81,
        104, 113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
    ],
    [
        17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99,
        99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    ],
];

impl<'a> Frame<'a> {
    fn new(sheet: &'a Sheet, quality: u8) -> Result<Frame<'a>, String> {
        let quality = u32::from(quality.clamp(1, 100));
        let scale = if quality < 50 {
            5000 / quality
        } else {
            200 - 2 * quality
        };
        let steps = STEPS
            .map(|table| table.map(|v| ((u32::from(v) * scale + 50) / 100).clamp(1, 255) as u8));
        Ok(Frame {
            samples: sheet.eight()?,
            size: sheet.size,
            channels: sheet.channels,
            spread: if sheet.channels == 1 || quality >= 90 {
                1
            } else {
                2
            },
            steps,
            parts: steps.map(|table| {
                from_fn(|i| 1.0 / (f32::from(table[i]) * 8.0 * LARGER[i / 8] * LARGER[i % 8]))
            }),
            towards_0: (100 - quality).min(10) as f32 / 100.0,
        })
    }

    /// Pixels a side that share an MCU.
    fn side(&self) -> usize {
        8 * self.spread
    }

    fn strips(&self) -> usize {
        self.size[1].div_ceil(STRIP)
    }

    fn strip(&self, i: usize) -> Strip {
        let ([width, height], side) = (self.size, self.side());
        let across = width.div_ceil(side);
        let mut strip = Strip {
            tokens: Vec::with_capacity(across * side * STRIP / 4),
            counts: Box::new([0; 1024]),
            ends: vec![(usize::MAX, 0, 0); self.channels],
        };
        let stride = across * side;
        let mut planes = vec![vec![0f32; stride * side]; self.channels];
        for top in (i * STRIP..((i + 1) * STRIP).min(height)).step_by(side) {
            for y in 0..side {
                // Past the edge the last row and pixel go on.
                let row = &self.samples[(top + y).min(height - 1) * width * self.channels..];
                self.row(&row[..width * self.channels], &mut planes, y * stride);
                for plane in &mut planes {
                    let row = &mut plane[y * stride..][..stride];
                    let last = row[width - 1];
                    row[width..].fill(last);
                }
            }
            if self.spread == 2 {
                planes[1..]
                    .iter_mut()
                    .for_each(|plane| halve(plane, stride));
            }
            for x in 0..across {
                for (component, plane) in planes.iter().enumerate() {
                    let (blocks, stride) = if component == 0 {
                        (self.spread, stride)
                    } else {
                        (1, stride / self.spread)
                    };
                    for down in 0..blocks {
                        for right in 0..blocks {
                            let left = (x * blocks + right) * 8;
                            if left >= width || top + down * 8 >= height {
                                strip.nothing();
                                continue;
                            }
                            let at = down * 8 * stride + left;
                            let block = from_fn(|y| from_fn(|x| plane[at + y * stride + x]));
                            strip.block(&transform(block), component, self);
                        }
                    }
                }
            }
        }
        strip
    }

    /// A row of pixels as brightness and colour, around 0.
    fn row(&self, from: &[u8], planes: &mut [Vec<f32>], at: usize) {
        let [y, cb, cr] = planes else {
            for (out, &v) in planes[0][at..].iter_mut().zip(from) {
                *out = f32::from(v) - 128.0;
            }
            return;
        };
        let out = y[at..].iter_mut().zip(&mut cb[at..]).zip(&mut cr[at..]);
        for (p, ((y, cb), cr)) in from.as_chunks().0.iter().zip(out) {
            let [r, g, b] = <[u8; 3]>::map(*p, f32::from);
            *y = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
            *cb = -0.168_735_89 * r - 0.331_264_1 * g + 0.5 * b;
            *cr = 0.5 * r - 0.418_687_6 * g - 0.081_312_41 * b;
        }
    }
}

/// Averages each two by two samples, in place.
fn halve(plane: &mut [f32], stride: usize) {
    for y in 0..8 {
        for x in 0..stride / 2 {
            let sum = |y: usize| plane[y * stride + x * 2] + plane[y * stride + x * 2 + 1];
            plane[y * (stride / 2) + x] = (sum(y * 2) + sum(y * 2 + 1)) / 4.0;
        }
    }
}

/// How much larger than it should be each of a row's or a column's
/// coefficients comes out of `eight`.
const LARGER: [f32; 8] = [
    1.0,
    1.387_039_8,
    1.306_563,
    1.175_875_6,
    1.0,
    0.785_694_96,
    0.541_196_1,
    0.275_899_38,
];

type Eight = [f32; 8];

/// The cosine transform, 8 times and `LARGER` as large as the standard's.
fn transform(block: [Eight; 8]) -> [Eight; 8] {
    let turned = |m: [Eight; 8]| from_fn(|y| from_fn(|x| m[x][y]));
    eight(turned(eight(turned(block))))
}

/// Arai, Agui and Nakajima's way for eight columns at once.
#[inline(always)]
fn eight(m: [Eight; 8]) -> [Eight; 8] {
    let add = |a: Eight, b: Eight| -> Eight { from_fn(|i| a[i] + b[i]) };
    let sub = |a: Eight, b: Eight| -> Eight { from_fn(|i| a[i] - b[i]) };
    let by = |a: Eight, by: f32| a.map(|v| v * by);
    let [a, b, c, d] = from_fn(|i| add(m[i], m[7 - i]));
    let [h, g, f, e] = from_fn(|i| sub(m[i], m[7 - i]));

    let (p, q, r, s) = (add(a, d), sub(a, d), add(b, c), sub(b, c));
    let t = by(add(s, q), 0.707_106_77);
    let (zero, four, two, six) = (add(p, r), sub(p, r), add(q, t), sub(q, t));

    let (p, q, r) = (add(e, f), add(f, g), add(g, h));
    let t = by(sub(p, r), 0.382_683_43);
    let (p, r) = (add(by(p, 0.541_196_1), t), add(by(r, 1.306_563), t));
    let q = by(q, 0.707_106_77);
    let (s, t) = (add(h, q), sub(h, q));
    [
        zero,
        add(s, r),
        two,
        sub(t, p),
        four,
        add(t, p),
        six,
        sub(s, r),
    ]
}

impl Strip {
    /// A block of brightness past the picture's edge, which nobody sees: as
    /// the one before it, and flat.
    fn nothing(&mut self) {
        self.push(token(0, 0, 0));
        self.push(token(2, 0, 0));
    }

    fn block(&mut self, block: &[Eight; 8], component: usize, frame: &Frame) {
        let table = component.min(1);
        let parts = &frame.parts[table];
        // Adding this leaves a number rounded in the lowest bits.
        const ROUND: f32 = 12_582_912.0;
        let round = |v: f32| (v + ROUND).to_bits() as i32 - ROUND.to_bits() as i32;
        let level = round(block[0][0] * parts[0]);
        let whole: [i32; 64] = from_fn(|i| {
            let v = block[i / 8][i % 8] * parts[i];
            round(v - frame.towards_0.copysign(v))
        });
        let (first, was, last) = &mut self.ends[component];
        if *first == usize::MAX {
            (*first, *was) = (self.tokens.len(), level);
        } else {
            self.counts[table * 256 + size(level - *last)] += 1;
        }
        self.tokens.push(token(table, 0, level - *last));
        *last = level;
        let mut run = 0;
        for k in &ZIGZAG[1..] {
            let v = whole[usize::from(*k)];
            if v == 0 {
                run += 1;
                continue;
            }
            while run > 15 {
                self.push(token(table + 2, 15, 0));
                run -= 16;
            }
            self.push(token(table + 2, run, v));
            run = 0;
        }
        if run > 0 {
            self.push(token(table + 2, 0, 0));
        }
    }

    fn push(&mut self, token: u32) {
        self.counts[(token >> 16) as usize] += 1;
        self.tokens.push(token);
    }

    /// How many it takes with a code.
    fn bits(&self, codes: &[[u32; 2]]) -> u64 {
        let each = self.counts.iter().zip(codes).enumerate();
        each.map(|(i, (&n, code))| u64::from(n) * (u64::from(code[1]) + (i as u64 & 15)))
            .sum()
    }
}

/// How many bits say a value once its size is known.
fn size(value: i32) -> usize {
    (32 - value.unsigned_abs().leading_zeros()) as usize
}

fn token(table: usize, run: usize, value: i32) -> u32 {
    let size = size(value);
    // Below 0 it is the bits of one less.
    let bits = (value - i32::from(value < 0)) as u32 & ((1 << size) - 1);
    ((table << 8 | run << 4 | size) as u32) << 16 | bits
}

/// Each block's brightness is said as the step from the block before, which for
/// a strip's first is in the strip before.
fn follow_on(strips: &mut [Strip]) {
    let mut last = [0; 3];
    for strip in strips {
        for (component, &(at, was, end)) in strip.ends.iter().enumerate() {
            let token = token(component.min(1), 0, was - last[component]);
            strip.tokens[at] = token;
            strip.counts[(token >> 16) as usize] += 1;
            last[component] = end;
        }
    }
}

/// The best code for how often each symbol comes.
struct Code {
    /// Each symbol's bits, and how many.
    each: [[u32; 2]; 256],
    /// How many symbols have a code of each length, and the symbols in order.
    lengths: [u8; 16],
    symbols: Vec<u8>,
}

impl Code {
    /// Package-merge: symbols and pairs of what was picked before, always the
    /// rarest first, once for every length a code can have.
    fn new(counts: &[u64; 256]) -> Code {
        // One symbol nobody writes gets the code of only ones, which isn't
        // allowed.
        const NOBODY: usize = 256;
        let used = (0..256).filter(|&s| counts[s] > 0);
        let mut coins: Vec<(u64, Vec<usize>)> = used.map(|s| (counts[s], vec![s])).collect();
        coins.push((0, vec![NOBODY]));
        coins.sort_by_key(|(count, _)| *count);
        let mut row = coins.clone();
        for _ in 1..16 {
            let pairs = row.as_chunks().0.iter();
            let mut next: Vec<_> = pairs
                .map(|[(m, some), (n, more)]| (m + n, [&some[..], more].concat()))
                .collect();
            next.extend(coins.iter().cloned());
            next.sort_by_key(|(count, _)| *count);
            row = next;
        }
        let mut length = [0; 257];
        let picked = row.iter().take((coins.len() - 1) * 2);
        for symbol in picked.flat_map(|(_, symbols)| symbols) {
            length[*symbol] += 1;
        }
        let mut code = Code {
            each: [[0; 2]; 256],
            lengths: [0; 16],
            symbols: Vec::new(),
        };
        let mut next = 0;
        for n in 1..=16 {
            for symbol in (0..256).filter(|&s| length[s] == n) {
                code.each[symbol] = [next, n];
                code.lengths[n as usize - 1] += 1;
                code.symbols.push(symbol as u8);
                next += 1;
            }
            next <<= 1;
        }
        code
    }
}

/// The bytes of a strip whose bits begin at `start` in the picture's: from the
/// one that has its first bit to the last one it fills.
fn write(strips: &[Strip], i: usize, start: u64, codes: &[[u32; 2]]) -> Vec<u8> {
    let bits = |token: u32| {
        let ([code, length], size) = (codes[(token >> 16) as usize], token >> 16 & 15);
        (u64::from(code << size | token & 0xffff), length + size)
    };
    let mut out = Vec::with_capacity((strips[i].bits(codes) / 8) as usize + 1024);
    let (mut ahead, mut count) = (0u64, 0);
    // The bits in front of its own in the first byte.
    let before = strips[..i].iter().rev().flat_map(|s| s.tokens.iter().rev());
    for &token in before {
        if count >= (start % 8) as u32 {
            break;
        }
        let (value, size) = bits(token);
        ahead |= value << count;
        count += size;
    }
    count = (start % 8) as u32;
    ahead &= (1 << count) - 1;
    let mut put = |byte: u8| {
        out.push(byte);
        if byte == 0xff {
            out.push(0);
        }
    };
    for &token in &strips[i].tokens {
        let (value, size) = bits(token);
        ahead = ahead << size | value;
        count += size;
        while count >= 8 {
            count -= 8;
            put((ahead >> count) as u8);
        }
    }
    if i + 1 == strips.len() && count > 0 {
        put((ahead << (8 - count)) as u8 | 0xff >> count);
    }
    out
}

/// All that comes before the picture's data.
fn head(sheet: &Sheet, frame: &Frame, codes: &[Code]) -> Vec<u8> {
    let mut out = vec![0xff, 0xd8];
    let mut marker = |marker: u8, parts: &[&[u8]]| {
        let size = parts.iter().map(|p| p.len()).sum::<usize>() + 2;
        out.extend([0xff, marker]);
        out.extend((size as u16).to_be_bytes());
        parts.iter().for_each(|part| out.extend(*part));
    };
    marker(0xe0, &[b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"]);
    if let Some(exif) = sheet.exif.as_deref().and_then(fitting) {
        marker(0xe1, &[b"Exif\0\0", &exif]);
    }
    for part in sheet.xmp.iter().flat_map(|xmp| packets(xmp)) {
        marker(0xe1, &[&part]);
    }
    if let Some(icc) = &sheet.icc {
        let parts = icc.chunks(PART);
        let count = parts.len() as u8;
        for (i, part) in parts.enumerate() {
            marker(0xe2, &[b"ICC_PROFILE\0", &[i as u8 + 1, count], part]);
        }
    }
    let colors = frame.channels.min(2);
    for (i, steps) in frame.steps[..colors].iter().enumerate() {
        marker(0xdb, &[&[i as u8], &ZIGZAG.map(|k| steps[usize::from(k)])]);
    }
    let [[w1, w0], [h1, h0]] = frame.size.map(|v| (v as u16).to_be_bytes());
    let spread = frame.spread as u8 * 0x11;
    let parts = [[1, spread, 0], [2, 0x11, 1], [3, 0x11, 1]].concat();
    let parts = &parts[..frame.channels * 3];
    marker(0xc0, &[&[8, h1, h0, w1, w0, frame.channels as u8], parts]);
    // A grey picture leaves every other one empty.
    let codes = codes.iter().enumerate();
    for (i, code) in codes.filter(|(_, code)| !code.symbols.is_empty()) {
        let number = (i as u8 & 2) << 3 | i as u8 & 1;
        marker(0xc4, &[&[number], &code.lengths, &code.symbols]);
    }
    let parts = [1, 0, 2, 0x11, 3, 0x11];
    let parts = &parts[..frame.channels * 2];
    marker(0xda, &[&[frame.channels as u8], parts, &[0, 63, 0]]);
    out
}

/// Exif that fits into its marker: as it is, or if need be without its old
/// thumbnail, and then without what takes the most room, which only the
/// camera's maker can read.
fn fitting(exif: &[u8]) -> Option<Vec<u8>> {
    let most = MOST - 6;
    if exif.len() <= most {
        return Some(exif.to_vec());
    }
    [most, 4096].into_iter().find_map(|each| {
        let out = without_larger(Block::parse(exif)?, each).file();
        (out.len() <= most).then_some(out)
    })
}

/// The tags whose values take no more than `most` bytes each.
fn without_larger(Block(tags): Block, most: usize) -> Block {
    let small = tags.into_iter().filter_map(|(tag, value)| match value {
        Value::Block(inner) => Some((tag, Value::Block(without_larger(inner, most)))),
        Value::Plain { ref bytes, .. } => (bytes.len() <= most).then_some((tag, value)),
    });
    Block(small.collect())
}

/// XMP as what goes into each of its markers. If it doesn't fit into one, the
/// first only has the name of all the others.
fn packets(xmp: &[u8]) -> Vec<Vec<u8>> {
    let first = |xmp: &[u8]| [b"http://ns.adobe.com/xap/1.0/\0", xmp].concat();
    if first(xmp).len() <= MOST {
        return vec![first(xmp)];
    }
    let name = md5(xmp);
    let names = format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
         <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
         <rdf:Description rdf:about=\"\" xmlns:xmpNote=\"http://ns.adobe.com/xmp/note/\" \
         xmpNote:HasExtendedXMP=\"{name}\"/></rdf:RDF></x:xmpmeta>"
    );
    let size = (xmp.len() as u32).to_be_bytes();
    let parts = xmp.chunks(PART).enumerate().map(|(i, part)| {
        let at = ((i * PART) as u32).to_be_bytes();
        let head = b"http://ns.adobe.com/xmp/extension/\0";
        [&head[..], name.as_bytes(), &size, &at, part].concat()
    });
    [first(names.as_bytes())].into_iter().chain(parts).collect()
}

/// The MD5 digest, in capital letters.
fn md5(data: &[u8]) -> String {
    const TURNS: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    let mut data = data.to_vec();
    let bits = data.len() as u64 * 8;
    data.push(0x80);
    data.resize((data.len() + 8).next_multiple_of(64) - 8, 0);
    data.extend(bits.to_le_bytes());
    let mut sums = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476u32];
    for block in data.as_chunks::<64>().0 {
        let [mut a, mut b, mut c, mut d] = sums;
        for i in 0..64 {
            let (mixed, word) = match i / 16 {
                0 => (b & c | !b & d, i),
                1 => (d & b | !d & c, 5 * i + 1),
                2 => (b ^ c ^ d, 3 * i + 5),
                _ => (c ^ (b | !d), 7 * i),
            };
            let word = u32::from_le_bytes(block.as_chunks().0[word % 16]);
            let sine = ((i as f64 + 1.0).sin().abs() * 2f64.powi(32)) as u32;
            let sum = [a, mixed, word, sine]
                .into_iter()
                .fold(0, u32::wrapping_add);
            let next = b.wrapping_add(sum.rotate_left(TURNS[i / 16][i % 4]));
            (a, b, c, d) = (d, next, b, c);
        }
        for (sum, v) in sums.iter_mut().zip([a, b, c, d]) {
            *sum = sum.wrapping_add(v);
        }
    }
    let bytes = sums.iter().flat_map(|sum| sum.to_le_bytes());
    bytes.map(|byte| format!("{byte:02X}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;
    use crate::exif;
    use crate::write::sheet::Samples;
    use crate::write::trial::{again, sheet};
    use memchr::memmem::find;

    fn plan(quality: u8) -> Plan {
        Plan {
            quality,
            ..Plan::new("jpeg")
        }
    }

    fn made(sheet: &Sheet, quality: u8) -> Vec<u8> {
        encode(sheet, &plan(quality), &AtomicBool::new(false)).unwrap()
    }

    /// What all markers of a kind hold.
    fn held(file: &[u8], kind: u8) -> Vec<&[u8]> {
        let (mut all, mut at) = (Vec::new(), 2);
        while file[at + 1] != 0xda {
            let size = usize::from(u16::from_be_bytes([file[at + 2], file[at + 3]]));
            if file[at + 1] == kind {
                all.push(&file[at + 4..at + 2 + size]);
            }
            at += 2 + size;
        }
        all
    }

    /// The largest difference between a sheet and what is read of it.
    fn off(sheet: &Sheet, quality: u8) -> u8 {
        let again = again(sheet, &plan(quality));
        assert_eq!((again.size, again.channels), (sheet.size, sheet.channels));
        let pairs = sheet.eight().unwrap().iter().zip(again.eight().unwrap());
        pairs.map(|(a, b)| a.abs_diff(*b)).max().unwrap()
    }

    #[test]
    fn at_100_even_noise_comes_back_but_for_rounding() {
        // The last has several strips, which meet in the middle of bytes.
        for size in [[1, 1], [7, 9], [16, 8], [17, 33], [50, 200]] {
            for channels in [1, 3] {
                let noise = sheet(size, channels, 8, |i| (i * i / 3) ^ (i / 7));
                let off = off(&noise, 100);
                assert!(off <= 3, "{size:?} {channels}: {off}");
            }
        }
    }

    #[test]
    fn a_smooth_sky_stays_smooth_at_90() {
        let sky = |i: usize| [60, 90, 150][i % 3] + i / 3 % 600 / 13 + i / 1800 / 9;
        assert!(off(&sheet([600, 200], 3, 8, sky), 90) <= 2);
    }

    #[test]
    fn every_quality_is_read_and_colour_is_halved_below_90() {
        let small = sheet([19, 35], 3, 8, |i| i * 7);
        for quality in 1..=100 {
            let file = made(&small, quality);
            let across_and_down = if quality < 90 { 0x22 } else { 0x11 };
            assert_eq!(held(&file, 0xc0)[0][7], across_and_down);
            off(&small, quality);
        }
    }

    #[test]
    fn the_best_code_is_found_and_no_symbol_takes_more_than_16_bits() {
        let mut counts = [0; 256];
        counts[..6].copy_from_slice(&[45, 13, 12, 16, 9, 5]);
        // The last of the longest is left to nobody.
        let code = Code::new(&counts);
        let lengths = code.each[..6].iter().map(|[_, length]| *length);
        assert!(lengths.eq([1, 3, 3, 3, 4, 5]));
        // Each as often as the two before it: without a limit, 40 bits.
        (counts[0], counts[1]) = (1, 1);
        for i in 2..40 {
            counts[i] = counts[i - 1] + counts[i - 2];
        }
        let code = Code::new(&counts);
        assert_eq!(code.symbols.len(), 40);
        let taken = code
            .lengths
            .iter()
            .zip(1..)
            .map(|(&n, bits)| u32::from(n) << (16 - bits));
        assert_eq!(taken.sum::<u32>(), 0xffff);
    }

    #[test]
    fn a_profile_and_details_go_along() {
        let mut sheet = sheet([20, 11], 3, 8, |i| i % 251);
        sheet.icc = Named::DisplayP3.profile().encode().ok();
        sheet.exif = Some(b"II*\0\x08\0\0\0\0\0\0\0\0\0".to_vec());
        sheet.xmp = Some(b"<x:xmpmeta/>".to_vec());
        let again = again(&sheet, &plan(90));
        assert_eq!(again.icc, sheet.icc);
        assert_eq!(again.exif, sheet.exif);
        assert_eq!(again.xmp, sheet.xmp);
    }

    #[test]
    fn what_is_too_long_for_a_marker_goes_into_several() {
        let mut sheet = sheet([9, 9], 3, 8, |i| i);
        let profile: Vec<u8> = (0..150_000u64).map(|i| (i * i / 7) as u8).collect();
        sheet.icc = Some(profile.clone());
        let inside = format!("<rdf:Description dc:title=\"{}\"/>", "a b".repeat(50_000));
        let xmp = format!("<x:xmpmeta><rdf:RDF>{inside}</rdf:RDF></x:xmpmeta>");
        sheet.xmp = Some(xmp.into());
        let file = made(&sheet, 90);
        let parts = held(&file, 0xe2);
        let numbers: Vec<&[u8]> = parts.iter().map(|part| &part[..14]).collect();
        assert_eq!(
            numbers,
            [1, 2, 3].map(|i| [b"ICC_PROFILE\0", &[i, 3][..]].concat())
        );
        let parts: Vec<&[u8]> = parts.iter().map(|part| &part[14..]).collect();
        assert!(parts.concat() == profile);

        sheet.icc = None;
        let xmp = again(&sheet, &plan(90)).xmp.unwrap();
        assert!(find(&xmp, inside.as_bytes()).is_some());
        let digest = "57EDF4A22BE3C955AC49DA2E2107B67A";
        assert_eq!(md5("1234567890".repeat(8).as_bytes()), digest);
    }

    #[test]
    fn exif_too_long_for_its_marker_loses_what_matters_least() {
        let exif = |note: usize, unused: usize| {
            let value = |kind, bytes: Vec<u8>| Value::Plain {
                kind,
                count: bytes.len(),
                bytes,
            };
            let inner = vec![
                (0x9003, value(2, b"2026:12:23 14:05:09\0".to_vec())),
                (0x927c, value(7, vec![1; note])),
            ];
            let all = vec![
                (0x0110, value(2, b"X100\0".to_vec())),
                (0x8769, Value::Block(Block(inner))),
            ];
            let mut out = Block(all).file();
            out.resize(out.len() + unused, 0);
            out
        };
        // As it is, with an old thumbnail, and with much only its maker reads.
        for (note, unused, left) in [(900, 0, true), (900, 70_000, true), (70_000, 0, false)] {
            let kept = fitting(&exif(note, unused)).unwrap();
            assert!(kept.len() <= MOST - 6);
            let (facts, _) = exif::read(&kept);
            assert_eq!(facts.camera.as_deref(), Some("X100"));
            assert!(facts.taken.is_some());
            assert_eq!(find(&kept, &[1; 900]).is_some(), left);
        }
    }

    #[test]
    fn a_side_too_long_is_refused_and_a_stop_is_heard() {
        let mut long = sheet([1, 1], 1, 8, |_| 0);
        assert_eq!(
            encode(&long, &plan(90), &AtomicBool::new(true)),
            Err("stopped".into())
        );
        long.size = [LONGEST + 1, 1];
        long.samples = Samples::Eight(vec![0; LONGEST + 1]);
        assert!(encode(&long, &plan(90), &AtomicBool::new(false)).is_err());
    }
}
