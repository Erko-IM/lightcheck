//! A picture stored as one scan, as cameras do, its data cut into pieces that
//! are read side by side without knowing what came before them.
//!
//! A Huffman code read from the wrong bit soon falls in step with the right
//! ones: from then on the same codes are found. So reading starts a little
//! before a piece, and the first MCU that begins inside the piece is its
//! first. The piece before goes on to the first MCU that begins past its own
//! end. Both are the same bit if both are in step, which is checked when the
//! pieces are put together: a wrong guess costs time, never a pixel.
//!
//! Where the file has restart markers there is nothing to guess.

use super::crew::{self, Work};
use super::header::{Header, Interval, Kind, Scan, intervals};
use super::huffman::{Bits, Table, spent, unstuff};
use super::render::{Blocks, Canvas, Renderer, Spot};
use std::ops::Range;
use std::slice::ChunksMut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Bytes read in one go: about a millisecond's worth.
const PIECE: usize = 128 << 10;
/// What is read before a piece to fall in step.
const RUN_UP: usize = 2048;

/// Whether a picture is stored the way the pieces expect it: 8 bits, and all
/// of it in this scan.
pub fn fit(header: &Header, scan: &Scan) -> bool {
    header.bits == 8
        && header.kind == Kind::Sequential
        && scan.bounds.is_none()
        && scan.parts.len() == header.components.len()
        && scan.parts.iter().enumerate().all(|(i, p)| p.component == i)
}

/// Draws the picture into `out` and says how many of its MCUs the file has.
/// `piece` is how many bytes are read in one go, 0 for what suits the file.
pub fn read(
    file: &[u8],
    header: &Header,
    scan: &Scan,
    out: &mut [u8],
    stop: &AtomicBool,
    piece: usize,
) -> usize {
    let data = &file[scan.data..];
    let size = if piece > 0 {
        piece
    } else {
        let share = data.len() / (rayon::current_num_threads() * 4);
        share.clamp(8 * RUN_UP, PIECE)
    };
    let plan = Plan::new(header, scan);
    let renderer = Renderer::new(header);
    let total = renderer.mcus[0] * renderer.mcus[1];
    let (restarts, _) = if scan.restart > 0 && scan.restart < total {
        intervals(file, scan)
    } else {
        (Vec::new(), 0)
    };
    let cuts = if restarts.is_empty() {
        pieces(data, size)
    } else {
        groups(&restarts, size)
    };
    let work = Pieces {
        renderer: &renderer,
        restarts: &restarts,
        strips: out.chunks_mut(renderer.strip_samples()),
        stop,
        total,
        next: 0,
        read: cuts.iter().map(|_| None).collect(),
        cuts,
        wrong: false,
        placed: Vec::new(),
        count: 0,
        found: 0,
        mcus: 0,
        level: [0; 4],
        end: 0,
        strip: 0,
        spare: Vec::new(),
    };
    let done = crew::share(work, |task, desk: &mut Desk| match task {
        Task::Read {
            piece,
            cut,
            from,
            spare,
        } => {
            let chunk = if restarts.is_empty() {
                Chunk::read(&plan, data, cut, from, total, &mut desk.clean, spare)
            } else {
                let all = &restarts[cut];
                Chunk::intervals(
                    &plan,
                    file,
                    all,
                    scan.restart,
                    total,
                    &mut desk.clean,
                    spare,
                )
            };
            Done::Read(piece, chunk)
        }
        Task::Draw { strip, chunks, out } => {
            let mut blocks = Chunks {
                placed: &chunks,
                per_mcu: plan.0.len(),
            };
            renderer.draw(strip, &mut blocks, out, &mut desk.canvas);
            Done::Draw(chunks)
        }
    });
    done.found
}

#[derive(Default)]
struct Desk {
    clean: Vec<u8>,
    canvas: Canvas<u8>,
}

/// Who does what. Whoever is free draws a strip if one is ready, or else
/// reads the next piece.
struct Pieces<'a> {
    renderer: &'a Renderer,
    restarts: &'a [Interval],
    strips: ChunksMut<'a, u8>,
    stop: &'a AtomicBool,
    /// MCUs in the picture.
    total: usize,
    /// Bytes of the data for each piece, or which restart intervals.
    cuts: Vec<Range<usize>>,
    /// The next piece to read.
    next: usize,
    /// Read, and waiting for the ones before them.
    read: Vec<Option<Chunk>>,
    /// The first of those waiting began at the wrong bit.
    wrong: bool,
    placed: Vec<Placed>,
    /// How many pieces are in their place, and what follows them.
    count: usize,
    mcus: usize,
    level: [i16; 4],
    end: isize,
    /// MCUs the file has.
    found: usize,
    /// The next strip to draw.
    strip: usize,
    /// Chunks whose memory can be used again.
    spare: Vec<Chunk>,
}

enum Task<'a> {
    Read {
        piece: usize,
        cut: Range<usize>,
        /// The bit it begins at, if that is known.
        from: Option<isize>,
        spare: Chunk,
    },
    Draw {
        strip: usize,
        chunks: Vec<Placed>,
        out: &'a mut [u8],
    },
}

enum Done {
    Read(usize, Chunk),
    Draw(Vec<Placed>),
}

impl<'a> Work for Pieces<'a> {
    type Task = Task<'a>;
    type Done = Done;

    fn next(&mut self) -> Option<Task<'a>> {
        if self.stop.load(Ordering::Relaxed) {
            return None;
        }
        let width = self.renderer.mcus[0];
        let rows = self.renderer.rows(self.strip);
        let over = self.over();
        if self.strip < self.renderer.strips() && (over || self.mcus >= rows.end * width) {
            let mcus = rows.start * width..rows.end * width;
            let shows = |p: &&Placed| p.mcus.start < mcus.end && p.mcus.end > mcus.start;
            let chunks = self.placed.iter().filter(shows).cloned().collect();
            self.strip += 1;
            let after = self.renderer.rows(self.strip).start * width;
            self.placed.retain(|p| p.mcus.end > after);
            return Some(Task::Draw {
                strip: self.strip - 1,
                chunks,
                out: self.strips.next()?,
            });
        }
        if over {
            return None;
        }
        let piece = if std::mem::take(&mut self.wrong) {
            self.count
        } else if self.next < self.cuts.len() {
            self.next += 1;
            self.next - 1
        } else {
            return None;
        };
        Some(Task::Read {
            piece,
            cut: self.cuts[piece].clone(),
            // Nothing to guess once those before it are in their place.
            from: (piece == self.count).then_some(self.end),
            spare: self.spare.pop().unwrap_or_default(),
        })
    }

    fn put(&mut self, done: Done) {
        match done {
            Done::Read(piece, chunk) => {
                self.read[piece] = Some(chunk);
                self.place();
            }
            Done::Draw(chunks) => {
                let unused = chunks.into_iter().filter_map(|p| Arc::into_inner(p.chunk));
                self.spare.extend(unused);
            }
        }
    }
}

impl Pieces<'_> {
    /// Whether no more MCUs will come.
    fn over(&self) -> bool {
        self.mcus >= self.total || self.count == self.cuts.len()
    }

    /// Gives the chunks that follow what is already in place theirs.
    fn place(&mut self) {
        while !self.over()
            && let Some(chunk) = self.read[self.count].take()
        {
            if self.restarts.is_empty() && chunk.start != self.end {
                self.spare.push(chunk);
                self.wrong = true;
                return;
            }
            self.count += 1;
            self.found += chunk.mcus;
            let chunk = Arc::new(chunk);
            if !self.restarts.is_empty() {
                let next = self.cuts.get(self.count);
                self.mcus = next.map_or(self.total, |next| self.restarts[next.start].first);
                self.placed
                    .extend(chunk.spans.iter().map(|(mcus, from)| Placed {
                        chunk: Arc::clone(&chunk),
                        mcus: mcus.clone(),
                        from: *from,
                        level: [0; 4],
                    }));
                continue;
            }
            if chunk.finished {
                self.count = self.cuts.len();
            }
            let first = self.mcus;
            self.mcus += chunk.mcus;
            self.end = chunk.end;
            let level = self.level;
            for (sum, change) in self.level.iter_mut().zip(chunk.change) {
                *sum = sum.wrapping_add(change);
            }
            self.placed.push(Placed {
                chunk,
                mcus: first..self.mcus,
                from: 0,
                level,
            });
        }
    }
}

/// MCUs of a chunk in their place in the picture.
#[derive(Clone)]
struct Placed {
    chunk: Arc<Chunk>,
    mcus: Range<usize>,
    /// Which of the chunk's is the first of them.
    from: usize,
    /// What the brightness of each component is counted from.
    level: [i16; 4],
}

/// Those that hold a strip.
struct Chunks<'a> {
    placed: &'a [Placed],
    per_mcu: usize,
}

impl Blocks for Chunks<'_> {
    #[inline]
    fn block(&mut self, spot: Spot, out: &mut [i16; 64]) -> Option<bool> {
        let placed = loop {
            let first = self.placed.first()?;
            if spot.mcu < first.mcus.end {
                break first;
            }
            self.placed = &self.placed[1..];
        };
        let index = placed.from + spot.mcu.checked_sub(placed.mcus.start)?;
        let index = index * self.per_mcu + spot.index;
        *out = placed.chunk.blocks[index];
        out[0] = out[0].wrapping_add(placed.level[spot.component]);
        Some(placed.chunk.last[index] > 0)
    }
}

/// A piece of the scan's data, turned into coefficients.
#[derive(Default)]
struct Chunk {
    /// The coefficients of each block, in the file's order. The first of
    /// each, the brightness, counts from the chunk's start.
    blocks: Vec<[i16; 64]>,
    /// The index of the last coefficient of each block.
    last: Vec<u8>,
    mcus: usize,
    /// The first bit of the first MCU, counted from the start of the piece.
    start: isize,
    /// The first bit after the last MCU, counted from the end of the piece.
    end: isize,
    /// How far the brightness of each component moved.
    change: [i16; 4],
    /// The scan ended in this piece.
    finished: bool,
    /// With restart markers, which MCUs of the picture it has, and which of
    /// its own is the first of them.
    spans: Vec<(Range<usize>, usize)>,
}

/// The blocks of an MCU in the file's order: component and tables.
struct Plan<'a>(Vec<(usize, &'a Table, &'a Table)>);

impl<'a> Plan<'a> {
    fn new(header: &Header, scan: &'a Scan) -> Plan<'a> {
        let blocks = scan.parts.iter().flat_map(|part| {
            let c = &header.components[part.component];
            std::iter::repeat_n((part.component, &*part.dc, &*part.ac), c.h * c.v)
        });
        Plan(blocks.collect())
    }

    #[inline]
    fn read(&self, bits: &mut Bits, chunk: &mut Chunk, level: &mut [i16; 4]) {
        for &(component, dc, ac) in &self.0 {
            let at = chunk.blocks.len();
            chunk.blocks.push([0; 64]);
            let block = &mut chunk.blocks[at];
            let (change, last) = bits.block::<true>(dc, ac, block);
            level[component] = level[component].wrapping_add(change);
            block[0] = level[component];
            chunk.last.push(last);
        }
        chunk.mcus += 1;
    }

    /// Reads from a bit that may be the wrong one until an MCU begins at
    /// `goal` or after it.
    fn fall_in_step(&self, bits: &mut Bits, goal: usize) {
        let mut unused = [0; 64];
        while bits.position() < goal {
            for &(_, dc, ac) in &self.0 {
                let (_, last) = bits.block::<false>(dc, ac, &mut unused);
                if last > 63 {
                    bits.seek(bits.position() + 1);
                    break;
                }
            }
        }
    }

    /// Bytes that no MCU exceeds, their stuffing included.
    fn longest(&self) -> usize {
        self.0.len() * 512
    }
}

/// The next place a cut can be: not between an FF and what belongs to it.
fn whole(data: &[u8], at: usize) -> usize {
    if at > 0 && at < data.len() && data[at - 1] == 0xff {
        at + 1
    } else {
        at
    }
}

/// Cuts data into pieces of about `size` bytes.
fn pieces(data: &[u8], size: usize) -> Vec<Range<usize>> {
    let cuts = (0..data.len()).step_by(size).map(|at| whole(data, at));
    let cuts: Vec<usize> = cuts.chain([data.len()]).collect();
    cuts.windows(2).map(|w| w[0]..w[1]).collect()
}

/// Puts restart intervals together to pieces of about `size` bytes.
fn groups(all: &[Interval], size: usize) -> Vec<Range<usize>> {
    let mut groups = Vec::new();
    let mut first = 0;
    for (i, interval) in all.iter().enumerate() {
        if interval.data.end - all[first].data.start >= size || i + 1 == all.len() {
            groups.push(first..i + 1);
            first = i + 1;
        }
    }
    groups
}

impl Chunk {
    fn reuse(mut self) -> Chunk {
        self.blocks.clear();
        self.last.clear();
        self.spans.clear();
        Chunk {
            blocks: self.blocks,
            last: self.last,
            spans: self.spans,
            ..Chunk::default()
        }
    }

    /// Reads the MCUs that begin in a piece, from the bit `from` where the
    /// first is known to begin there. More than `most` no picture has.
    fn read(
        plan: &Plan,
        data: &[u8],
        piece: Range<usize>,
        from: Option<isize>,
        most: usize,
        clean: &mut Vec<u8>,
        spare: Chunk,
    ) -> Chunk {
        let mut chunk = spare.reuse();
        clean.clear();
        let run_up = whole(data, piece.start.saturating_sub(RUN_UP));
        unstuff(&data[run_up.min(piece.start)..piece.start], clean);
        let base = clean.len() * 8;
        let mut ended = unstuff(&data[piece.clone()], clean).is_some();
        let edge = clean.len() * 8;
        if !ended {
            let tail = data.len().min(piece.end + plan.longest());
            ended = unstuff(&data[piece.end..tail], clean).is_some() || tail == data.len();
        }
        let end = clean.len() * 8;
        clean.extend_from_slice(&[0; 8]);

        let mut bits = Bits::new(clean);
        match from {
            Some(from) => bits.seek(base.saturating_add_signed(from)),
            None => plan.fall_in_step(&mut bits, base),
        }
        chunk.start = bits.position() as isize - base as isize;
        let mut level = [0; 4];
        loop {
            let at = bits.position();
            if ended && spent(clean, at, end) {
                chunk.finished = true;
                break;
            }
            if at >= edge || chunk.mcus == most {
                break;
            }
            plan.read(&mut bits, &mut chunk, &mut level);
        }
        chunk.end = bits.position() as isize - edge as isize;
        chunk.change = level;
        chunk
    }

    /// Reads restart intervals. What one lacks of its `restart` MCUs is left
    /// out.
    fn intervals(
        plan: &Plan,
        file: &[u8],
        all: &[Interval],
        restart: usize,
        most: usize,
        clean: &mut Vec<u8>,
        spare: Chunk,
    ) -> Chunk {
        let mut chunk = spare.reuse();
        for interval in all.iter().take_while(|i| i.first < most) {
            clean.clear();
            unstuff(&file[interval.data.clone()], clean);
            let end = clean.len() * 8;
            clean.extend_from_slice(&[0; 8]);
            let mut bits = Bits::new(clean);
            let mut level = [0; 4];
            let from = chunk.mcus;
            for _ in interval.first..most.min(interval.first + restart) {
                if spent(clean, bits.position(), end) {
                    break;
                }
                plan.read(&mut bits, &mut chunk, &mut level);
            }
            let mcus = interval.first..interval.first + chunk.mcus - from;
            match chunk.spans.last_mut() {
                Some((last, _)) if last.end == mcus.start => last.end = mcus.end,
                _ => chunk.spans.push((mcus, from)),
            }
        }
        chunk
    }
}
