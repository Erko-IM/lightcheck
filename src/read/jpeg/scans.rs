//! A picture stored in several scans: a progressive one, where each scan adds
//! to what those before it left, or one that keeps its colours apart.
//!
//! The strips the picture is drawn in go from scan to scan, like parts from
//! one station to the next. So all scans are read at the same time, each a
//! strip behind those that hold the same colours, and only strips on their
//! way take memory.

use super::crew::{self, Work};
use super::header::{Header, Interval, Part, Scan, intervals};
use super::huffman::{Bits, END, Table, natural, spent, unstuff};
use super::render::{Blocks, Canvas, Renderer, Sample, Spot};
use libjpeg_turbo_rs::decode::arithmetic::ArithDecoder;
use rayon::prelude::*;
use std::ops::Range;
use std::slice::ChunksMut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Strips on their way at the same time, at most.
const WAY: usize = 16;
/// Scans, and blocks gone through by all of them together, after which the rest
/// is left out: a small file can ask for any number.
const MOST_SCANS: usize = 1000;
const MOST_BLOCKS: usize = 1 << 31;

/// Draws the picture into `out` and says how many of its scans have data.
pub fn read<S: Sample>(
    file: &[u8],
    header: &mut Header,
    first: Scan,
    out: &mut [S],
    stop: &AtomicBool,
) -> (usize, bool) {
    let mcus = header.mcus();
    let (mut scans, mut cuts) = (Vec::new(), Vec::new());
    let (mut next, mut blocks, mut whole) = (Some(first), 0, true);
    while let Some(scan) = next
        && scans.len() < MOST_SCANS
        && blocks < MOST_BLOCKS
    {
        let (all, end) = intervals(file, &scan);
        next = header.next(end);
        // The mark of the end comes after the last of them.
        whole = next.is_some() || header.ended;
        let each = |p: &Part| header.components[p.component].h * header.components[p.component].v;
        blocks += mcus[0] * mcus[1] * scan.parts.iter().map(each).sum::<usize>();
        scans.push(scan);
        cuts.push(all);
    }
    let clean: Vec<Clean> = scans
        .par_iter()
        .zip(&cuts)
        .map(|(scan, cuts)| Clean::new(file, scan, cuts))
        .collect();
    let renderer = Renderer::new(header);
    let layout = Layout {
        mcus,
        tall: renderer.tall,
        components: header.components.iter().map(|c| [c.h, c.v]).collect(),
        blocks: header
            .components
            .iter()
            .map(|c| c.size.map(|v| v.div_ceil(8)))
            .collect(),
    };
    let after = |(i, scan): (usize, &Scan)| {
        let had = |part: &Part| {
            let same = |s: &Scan| s.parts.iter().any(|p| p.component == part.component);
            scans[..i].iter().rposition(same)
        };
        scan.parts.iter().filter_map(had).collect()
    };
    let work = Passes {
        renderer: &renderer,
        scans: &scans,
        after: scans.iter().enumerate().map(after).collect(),
        strips: out.chunks_mut(renderer.strip_samples()),
        stop,
        passes: clean.iter().map(|clean| Some(Pass::new(clean))).collect(),
        at: vec![0; scans.len()],
        under_way: Vec::new(),
        finished: Vec::new(),
        strip: 0,
        spare: Vec::new(),
    };
    crew::share(work, |task, canvas: &mut Canvas<S>| match task {
        Task::Read {
            scan,
            mut pass,
            strip,
            mut planes,
        } => {
            pass.strip(&scans[scan], &layout, strip, &mut planes);
            Done::Read(scan, pass, planes)
        }
        Task::Draw { strip, from, out } => {
            let mut blocks = Strips {
                layout: &layout,
                strip,
                from: &from,
            };
            renderer.draw(strip, &mut blocks, out, canvas);
            Done::Draw(from)
        }
    });
    let found = clean.iter().filter(|c| c.bytes.len() > 8).count();
    (found, whole)
}

struct Layout {
    /// MCUs of the picture, across and down.
    mcus: [usize; 2],
    /// Rows of them in a strip.
    tall: usize,
    /// Blocks per MCU of each component, across and down.
    components: Vec<[usize; 2]>,
    /// Blocks of each that belong to the picture, across and down.
    blocks: Vec<[usize; 2]>,
}

/// A component's coefficients in one strip.
#[derive(Default)]
struct Plane {
    blocks: Vec<[i16; 64]>,
    /// Which coefficients of each block aren't 0, but for the brightness,
    /// counted in the file's order.
    set: Vec<u64>,
}

/// A strip and those around it.
struct Strips<'a> {
    layout: &'a Layout,
    strip: usize,
    from: &'a [Option<Arc<Vec<Plane>>>; 3],
}

impl Blocks for Strips<'_> {
    #[inline]
    fn block(&mut self, spot: Spot, out: &mut [i16; 64]) -> Option<bool> {
        let [h, v] = self.layout.components[spot.component];
        let rows = self.layout.tall * v;
        let mut y = spot.y + rows - self.strip * rows;
        let mut strip = 0;
        while y >= rows {
            y -= rows;
            strip += 1;
        }
        let plane = &self.from[strip].as_ref()?[spot.component];
        let at = y * self.layout.mcus[0] * h + spot.x;
        *out = *plane.blocks.get(at)?;
        Some(plane.set[at] != 0)
    }
}

/// A scan's data without its stuffing, unless it is coded arithmetically.
struct Clean {
    bytes: Vec<u8>,
    /// Between two restart markers: the first MCU, and the bits.
    intervals: Vec<(usize, Range<usize>)>,
}

impl Clean {
    fn new(file: &[u8], scan: &Scan, cuts: &[Interval]) -> Clean {
        let size = cuts.iter().map(|cut| cut.data.len() + 8).sum();
        let mut clean = Clean {
            bytes: Vec::with_capacity(size),
            intervals: Vec::with_capacity(cuts.len()),
        };
        for cut in cuts {
            let start = clean.bytes.len() * 8;
            let data = &file[cut.data.clone()];
            if scan.bounds.is_some() {
                clean.bytes.extend_from_slice(data);
            } else {
                unstuff(data, &mut clean.bytes);
            }
            let end = clean.bytes.len() * 8;
            clean.intervals.push((cut.first, start..end));
            // Reading past the end of one finds zeros.
            clean.bytes.extend_from_slice(&[0; 8]);
        }
        clean
    }
}

/// How far a scan has come, and what it takes to go on from there.
struct Pass<'a> {
    clean: &'a Clean,
    bits: Bits<'a>,
    /// Reads the bits of a scan coded arithmetically.
    arithmetic: Option<Box<ArithDecoder<'a>>>,
    /// Where the data at hand ends, and the interval after it.
    end: usize,
    next: usize,
    /// The next of the scan's own MCUs.
    mcu: usize,
    /// The brightness of the last block of each component.
    level: [i16; 4],
    /// Blocks from here on that end before they begin.
    run: u32,
}

impl<'a> Pass<'a> {
    fn new(clean: &'a Clean) -> Pass<'a> {
        Pass {
            clean,
            bits: Bits::new(&clean.bytes),
            arithmetic: None,
            end: 0,
            next: 0,
            mcu: 0,
            level: [0; 4],
            run: 0,
        }
    }

    /// Reads a strip, the next one for this scan, into the planes of its
    /// components.
    fn strip(&mut self, scan: &Scan, layout: &Layout, strip: usize, planes: &mut [Plane]) {
        let size = |part: &Part| {
            let [h, v] = layout.components[part.component];
            (h, v, layout.mcus[0] * h)
        };
        for (part, plane) in scan.parts.iter().zip(&mut *planes) {
            let (_, v, stride) = size(part);
            plane.blocks.resize(stride * v * layout.tall, [0; 64]);
            plane.set.resize(stride * v * layout.tall, 0);
        }
        let rows = strip * layout.tall..((strip + 1) * layout.tall).min(layout.mcus[1]);
        if let ([part], [plane]) = (&scan.parts[..], &mut *planes) {
            // On its own a component is stored block by block, without those
            // past the picture's edge.
            let (_, v, stride) = size(part);
            let [across, down] = layout.blocks[part.component];
            for y in 0..(rows.end * v).min(down) - rows.start * v {
                for at in y * stride..y * stride + across {
                    if self.step(scan) {
                        self.block(scan, 0, plane, at);
                    }
                }
            }
            return;
        }
        for row in 0..rows.len() {
            for mcu in 0..layout.mcus[0] {
                if !self.step(scan) {
                    continue;
                }
                for (i, (part, plane)) in scan.parts.iter().zip(&mut *planes).enumerate() {
                    let (h, v, stride) = size(part);
                    for y in row * v..(row + 1) * v {
                        for at in y * stride + mcu * h..y * stride + (mcu + 1) * h {
                            self.block(scan, i, plane, at);
                        }
                    }
                }
            }
        }
    }

    /// Goes to the next MCU, and says whether the file has it.
    #[inline]
    fn step(&mut self, scan: &Scan) -> bool {
        if let Some((first, bits)) = self.clean.intervals.get(self.next)
            && *first <= self.mcu
        {
            if let Some([dc, ac]) = &scan.bounds {
                let data = &self.clean.bytes[bits.start / 8..bits.end / 8];
                let mut coder = Box::new(ArithDecoder::new(data, 0));
                for (i, (dc, ac)) in dc.iter().zip(ac).enumerate() {
                    coder.set_dc_conditioning(i, dc & 15, dc >> 4);
                    coder.set_ac_conditioning(i, *ac);
                }
                self.arithmetic = Some(coder);
            }
            self.bits.seek(bits.start);
            self.end = bits.end;
            self.level = [0; 4];
            self.run = 0;
            self.next += 1;
        }
        self.mcu += 1;
        let at = self.bits.position();
        self.run > 0
            || if scan.bounds.is_some() {
                // The zeros at its end may have been left out.
                self.arithmetic.is_some()
            } else if scan.refines && scan.band[0] == 0 {
                // These bits aren't codes, and any may be data.
                at < self.end
            } else {
                !spent(&self.clean.bytes, at, self.end)
            }
    }

    #[inline]
    fn block(&mut self, scan: &Scan, part: usize, plane: &mut Plane, at: usize) {
        let part = &scan.parts[part];
        let (block, set) = (&mut plane.blocks[at], &mut plane.set[at]);
        if let Some(coder) = &mut self.arithmetic {
            arithmetic(coder, scan, part, block);
            *set = 1;
            return;
        }
        if scan.band[0] == 0 && !scan.refines {
            self.bits.refill();
            let level = &mut self.level[part.component];
            *level = level.wrapping_add(self.bits.symbol(&part.dc).0);
            block[0] = *level << scan.low;
        } else if scan.band[0] == 0 {
            self.bits.need(1);
            block[0] |= (self.bits.take(1) as i16) << scan.low;
        }
        if scan.band[1] > 0 {
            *set |= if scan.refines {
                self.refine(scan, &part.ac, block, *set)
            } else {
                self.first(scan, &part.ac, block)
            };
        }
    }

    /// The first look at a band of a block. Says which coefficients it has.
    #[inline]
    fn first(&mut self, scan: &Scan, ac: &Table, block: &mut [i16; 64]) -> u64 {
        if self.run > 0 {
            self.run -= 1;
            return 0;
        }
        let (mut k, last) = (scan.band[0].max(1) - 1, scan.band[1]);
        let mut set = 0;
        while k < last {
            self.bits.refill();
            let (value, step) = self.bits.symbol(ac);
            if step >= END {
                // Only a progressive scan has one for more than its block.
                let more = if scan.band[0] == 0 { 0 } else { step - END };
                self.run = (1 << more) - 1 + self.bits.take(more);
                break;
            }
            k += step;
            if k <= last && value != 0 {
                block[natural(k as usize)] = value << scan.low;
                set |= 1 << k;
            }
        }
        set
    }

    /// One more bit for each coefficient an earlier scan found, and those
    /// that are only large enough to be found now.
    #[inline]
    fn refine(&mut self, scan: &Scan, ac: &Table, block: &mut [i16; 64], had: u64) -> u64 {
        let [first, last] = scan.band;
        let band = (u64::MAX >> (63 - last)) & (u64::MAX << first);
        let had = band & had;
        let (mut k, mut bits, mut set) = (first, 0, 0);
        if self.run == 0 {
            // Where one can be found now, and how many of those places are
            // behind.
            let free = places(band & !had);
            let mut behind = 0;
            while k <= last {
                self.bits.need(32);
                let (value, step) = self.bits.symbol(ac);
                if step >= END {
                    self.run = (1 << (step - END)) + self.bits.take(step - END);
                    break;
                }
                // The run counts free places only. What else is passed on the
                // way was found before, and has its bit here.
                behind += step as usize;
                let Some(&at @ 0..64) = free.get(behind - 1) else {
                    self.run = 1;
                    break;
                };
                let at = u32::from(at);
                bits = self.append(bits, at + 1 - k - step);
                if value != 0 {
                    block[natural(at as usize)] = value << scan.low;
                    set |= 1 << at;
                }
                k = at + 1;
            }
        }
        if self.run > 0 {
            if k <= last {
                bits = self.append(bits, (had & u64::MAX << k).count_ones());
            }
            self.run -= 1;
        }
        // Each moves its coefficient away from 0 if it is a 1.
        let mut found = had;
        bits <<= (64 - found.count_ones()) & 63;
        while found != 0 {
            let value = &mut block[natural(found.trailing_zeros() as usize)];
            found &= found - 1;
            let away = if *value < 0 {
                -1 << scan.low
            } else {
                1 << scan.low
            };
            let wanted = (bits as i64 >> 63) as i16;
            *value = value.wrapping_add(away & wanted);
            bits <<= 1;
        }
        set
    }

    /// The next `count` bits behind those there are.
    #[inline]
    fn append(&mut self, mut bits: u64, mut count: u32) -> u64 {
        if count > 32 {
            self.bits.need(32);
            bits = bits << 32 | u64::from(self.bits.take(32));
            count -= 32;
        }
        self.bits.need(count);
        bits << count | u64::from(self.bits.take(count))
    }
}

/// A block of a scan coded arithmetically. Data that makes no sense leaves it
/// as it is.
fn arithmetic(coder: &mut ArithDecoder, scan: &Scan, part: &Part, block: &mut [i16; 64]) {
    let [dc, ac] = part.tables;
    let ([first, last], low) = (scan.band.map(|k| k as u8), scan.low as u8);
    let _ = match (first, scan.refines) {
        (0, false) => coder.decode_dc_first_progressive(block, part.component, dc, low),
        (0, true) => coder.decode_dc_refine_progressive(block, low),
        _ => Ok(()),
    };
    let _ = match (last, scan.refines) {
        (0, _) => Ok(()),
        (_, false) => coder.decode_ac_first_progressive(block, ac, first.max(1), last, low),
        (_, true) => coder.decode_ac_refine_progressive(block, ac, first.max(1), last, low),
    };
}

/// Which bits of a number are 1, from the lowest on, and 64 for no more.
#[inline]
fn places(bits: u64) -> [u8; 72] {
    /// The same for each byte, with 8 for no more, and how many there are.
    const OF_BYTE: [([u8; 8], u8); 256] = {
        let mut all = [([8; 8], 0); 256];
        let mut i = 0;
        while i < 256 * 8 {
            let (places, count) = &mut all[i / 8];
            if (i / 8) >> (i % 8) & 1 == 1 {
                places[*count as usize] = (i % 8) as u8;
                *count += 1;
            }
            i += 1;
        }
        all
    };
    let mut out = [64; 72];
    let mut count = 0;
    for (i, byte) in bits.to_le_bytes().into_iter().enumerate() {
        let (places, more) = OF_BYTE[usize::from(byte)];
        let places = u64::from_le_bytes(places) + 0x0808_0808_0808_0808 * i as u64;
        out[count..count + 8].copy_from_slice(&places.to_le_bytes());
        count += usize::from(more);
    }
    out
}

/// Who does what. Whoever is free draws a strip if one is ready, or else
/// takes the last scan that can go on to its next.
struct Passes<'a, S> {
    renderer: &'a Renderer,
    scans: &'a [Scan],
    /// The last scans before each with one of its components.
    after: Vec<Vec<usize>>,
    strips: ChunksMut<'a, S>,
    stop: &'a AtomicBool,
    /// Those of the scans nobody is reading right now.
    passes: Vec<Option<Pass<'a>>>,
    /// The next strip of each.
    at: Vec<usize>,
    /// Each strip's components, for the next scan that has them.
    under_way: Vec<Vec<Plane>>,
    /// Strips all scans are done with, until they are drawn.
    finished: Vec<Option<Arc<Vec<Plane>>>>,
    /// The next strip to draw.
    strip: usize,
    /// Planes whose memory can be used again.
    spare: Vec<Plane>,
}

enum Task<'a, S> {
    Read {
        scan: usize,
        pass: Pass<'a>,
        strip: usize,
        /// Those of the scan's components.
        planes: Vec<Plane>,
    },
    Draw {
        strip: usize,
        /// It and the ones around it.
        from: [Option<Arc<Vec<Plane>>>; 3],
        out: &'a mut [S],
    },
}

enum Done<'a> {
    Read(usize, Pass<'a>, Vec<Plane>),
    Draw([Option<Arc<Vec<Plane>>>; 3]),
}

impl<'a, S: Sample> Work for Passes<'a, S> {
    type Task = Task<'a, S>;
    type Done = Done<'a>;

    fn next(&mut self) -> Option<Task<'a, S>> {
        if self.stop.load(Ordering::Relaxed) {
            return None;
        }
        self.draw().or_else(|| self.read())
    }

    fn put(&mut self, done: Done<'a>) {
        match done {
            Done::Read(scan, pass, planes) => {
                let strip = &mut self.under_way[self.at[scan]];
                for (part, plane) in self.scans[scan].parts.iter().zip(planes) {
                    strip[part.component] = plane;
                }
                self.passes[scan] = Some(pass);
                self.at[scan] += 1;
            }
            Done::Draw(from) => {
                let unused = from.into_iter().flatten().filter_map(Arc::into_inner);
                self.spare.extend(unused.flatten().map(|mut plane| {
                    plane.blocks.clear();
                    plane.set.clear();
                    plane
                }));
            }
        }
    }
}

impl<'a, S> Passes<'a, S> {
    fn draw(&mut self) -> Option<Task<'a, S>> {
        let ready = self.at.iter().copied().min()?;
        while self.finished.len() < ready {
            let strip = std::mem::take(&mut self.under_way[self.finished.len()]);
            self.finished.push(Some(Arc::new(strip)));
        }
        let strip = self.strip;
        let needs = self.renderer.rows(strip).end.div_ceil(self.renderer.tall);
        if strip == self.renderer.strips() || ready < needs {
            return None;
        }
        self.strip += 1;
        let get = |i: usize| self.finished.get(i).cloned().flatten();
        let from = [
            strip.checked_sub(1).and_then(get),
            get(strip),
            get(strip + 1),
        ];
        if strip > 0 {
            self.finished[strip - 1] = None;
        }
        Some(Task::Draw {
            strip,
            from,
            out: self.strips.next()?,
        })
    }

    fn read(&mut self) -> Option<Task<'a, S>> {
        let end = self.renderer.strips().min(self.strip + WAY);
        let can = |scan: &usize| {
            let strip = self.at[*scan];
            strip < end
                && self.passes[*scan].is_some()
                && self.after[*scan]
                    .iter()
                    .all(|&other| self.at[other] > strip)
        };
        let scan = (0..self.scans.len()).rev().find(can)?;
        let strip = self.at[scan];
        while self.under_way.len() <= strip {
            let planes = (0..self.renderer.channels()).map(|_| Plane::default());
            self.under_way.push(planes.collect());
        }
        let planes = self.scans[scan].parts.iter().map(|part| {
            let plane = std::mem::take(&mut self.under_way[strip][part.component]);
            if plane.blocks.is_empty() {
                self.spare.pop().unwrap_or_default()
            } else {
                plane
            }
        });
        Some(Task::Read {
            scan,
            planes: planes.collect(),
            pass: self.passes[scan].take()?,
            strip,
        })
    }
}
