//! Deflate, which PNG and TIFF pack with. A long stream is unpacked in
//! several places at once.
//!
//! Where a block starts can be told from its bits, as chance makes next to
//! none that pass for a start. The 32 KB before it, which it may copy from,
//! can't. So a piece is unpacked into numbers instead of bytes: below 256
//! they are a byte, and from there on a place in what comes before, to be
//! looked up once that is there. Once the last 32 KB are bytes alone, all that
//! follows is too. A piece counts only if the one before it ended exactly
//! where it starts, so a wrong guess costs time and never a wrong byte.

use super::{Ask, Error, broken};
use rayon::prelude::*;

/// How far back a stream can copy from.
const PAST: usize = 1 << 15;
/// Unpacked bytes that are worth a piece of their own.
const PIECE: usize = 2 << 20;

/// What a stream is unpacked into: bytes, or the numbers of a piece.
trait Unit: Copy + Default {
    fn new(byte: u8) -> Self;
}

impl Unit for u8 {
    fn new(byte: u8) -> u8 {
        byte
    }
}

impl Unit for u16 {
    fn new(byte: u8) -> u16 {
        byte.into()
    }
}

/// Unpacks a zlib stream into `out`, as far as both go, and says how far
/// that is. A damaged one gives what comes before the damage, and is an error
/// where that is nothing.
pub fn zlib(from: &[u8], out: &mut [u8], ask: &Ask) -> Result<usize, Error> {
    let piece = from.len() / (out.len() / PIECE).max(1);
    // What packs this well is all copies, which one core makes as fast as
    // memory takes them.
    if piece > PIECE / 20 {
        let starts = starts(from, piece);
        if starts.len() > 1 {
            let there = pieces(from, &starts, out, ask)?;
            if there > 0 {
                return Ok(there);
            }
        }
    }
    through(from, out, || ask.go_on())
}

/// The same for one too small to have others help with.
pub fn small(from: &[u8], out: &mut [u8]) -> Result<(), Error> {
    through(from, out, || Ok(())).map(|_| ())
}

fn through(
    from: &[u8],
    out: &mut [u8],
    go_on: impl Fn() -> Result<(), Error>,
) -> Result<usize, Error> {
    let mut stream = Stream::new(from, 16, &[]);
    if out.len() < SHORT {
        stream.tables.wide = 0;
    }
    while stream.run(out, stream.to + (4 << 20)) == Pause::Goal && stream.to < out.len() {
        go_on()?;
    }
    // One that is only over too soon is not wrong.
    if stream.to == 0 && !out.is_empty() && stream.place() < from.len() * 8 {
        return Err(broken("part of it can't be unpacked"));
    }
    let end = (stream.to + OVER).min(out.len());
    out[stream.to..end].fill(0);
    Ok(stream.to)
}

/// Unpacks a zlib stream that doesn't say how long it gets, up to `most`.
pub fn text(from: &[u8], most: usize) -> Option<Vec<u8>> {
    let mut stream = Stream::new(from, 16, &[]);
    let mut out = Vec::new();
    loop {
        let goal = stream.to + PAST;
        out.resize(goal + LAST, 0);
        match stream.run(&mut out, goal) {
            Pause::Over => break,
            Pause::Goal if stream.to < most => {}
            _ => return None,
        }
    }
    out.truncate(stream.to);
    Some(out)
}

/// Bits looked up at once, from the fewest to the most. A longer code takes a
/// second look. More of them find more literals together, and take longer to
/// fill a table for.
const LITERAL: [usize; 3] = [11, 12, 13];
const DISTANCE: usize = 8;
/// The most of those the processor's nearest memory has room for. Of a PC's
/// that is a third of a Mac's, and two threads share it.
const WIDEST: usize = if cfg!(target_arch = "aarch64") { 2 } else { 1 };

// An entry of a table says in its lowest 6 bits how many bits of the stream
// it takes, and in the next 2 how many literals it stands for. Those are the
// rest of it. One without literals has the bits of its code alone in 4 more,
// then a number: a length, a distance, or where to look on.
const COUNT: u32 = 3 << 6;
const ONE: u32 = 1 << 6;
const END: u32 = 1 << 29;
const MORE: u32 = 1 << 30;
const WRONG: u32 = 1 << 31;

/// As large as second looks can make them. For distances zlib's `enough.c`
/// counts that. Literals have 13 bits looked up at most and codes of up to 15:
/// what is left of those takes four entries for three codes at worst, and there
/// are 288.
struct Tables {
    literal: [u32; (1 << 13) + 288 / 3 * 4],
    distance: [u32; 402],
    /// Which of `LITERAL` they are for.
    wide: usize,
    /// Whether they are those every stream knows without being told.
    fixed: bool,
}

/// What a block goes on with.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Block {
    /// The next one's header.
    Header,
    /// So many bytes as they are.
    Plain(usize),
    Coded,
    Over,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Pause {
    /// As much is unpacked as was asked for.
    Goal,
    /// It has come to where another piece starts.
    Met,
    Over,
    Damaged,
}

/// A stream part of the way through.
struct Stream<'a> {
    from: &'a [u8],
    /// The next byte to take in.
    at: usize,
    bits: u64,
    held: u32,
    /// How much is unpacked.
    to: usize,
    block: Block,
    last: bool,
    /// Where other pieces start, in bits.
    stops: &'a [usize],
    tables: Box<Tables>,
    /// How much was unpacked when the block began.
    began: usize,
}

impl<'a> Stream<'a> {
    fn new(from: &'a [u8], bit: usize, stops: &'a [usize]) -> Stream<'a> {
        let mut stream = Stream {
            from,
            at: bit / 8,
            bits: 0,
            held: 0,
            to: 0,
            block: Block::Header,
            last: false,
            stops,
            tables: Box::new(Tables {
                literal: [0; _],
                distance: [0; _],
                wide: 1,
                fixed: false,
            }),
            began: 0,
        };
        stream.go_to(bit);
        stream
    }

    /// Goes on at another place, where a block starts.
    fn go_to(&mut self, bit: usize) {
        (self.at, self.bits, self.held) = (bit / 8, 0, 0);
        self.fill();
        self.take(bit as u32 % 8);
    }

    /// How many bits are behind it.
    fn place(&self) -> usize {
        self.at * 8 - self.held as usize
    }

    /// Takes in as many whole bytes as there is room for, which makes for at
    /// least 56 bits. A byte that only partly fits comes again next time, and
    /// lands on its own bits.
    fn fill(&mut self) {
        self.bits |= eight(self.from, self.at) << self.held;
        self.at += (63 - self.held as usize) / 8;
        self.held |= 56;
    }

    fn take(&mut self, count: u32) -> usize {
        let value = self.bits & ((1 << count) - 1);
        self.bits >>= count;
        self.held -= count;
        value as usize
    }

    /// Goes on unpacking into `out` until there are `goal` bytes in it or
    /// some more.
    fn run<T: Unit>(&mut self, out: &mut [T], goal: usize) -> Pause {
        let goal = goal.min(out.len());
        loop {
            if self.place() > self.from.len() * 8 {
                return Pause::Damaged;
            }
            match self.block {
                Block::Over => return Pause::Over,
                Block::Header => {
                    while let [stop, rest @ ..] = self.stops
                        && *stop <= self.place()
                    {
                        self.stops = rest;
                        if *stop == self.place() {
                            return Pause::Met;
                        }
                    }
                    if self.last {
                        self.block = Block::Over;
                    } else if self.header().is_none() {
                        return Pause::Damaged;
                    }
                }
                _ if self.to >= goal => return Pause::Goal,
                Block::Plain(left) => {
                    let Some(rest) = self.from.get(self.at..).filter(|rest| !rest.is_empty())
                    else {
                        return Pause::Damaged;
                    };
                    let room = &mut out[self.to..];
                    let some = left.min(rest.len()).min(room.len());
                    for (to, &byte) in room.iter_mut().zip(&rest[..some]) {
                        *to = T::new(byte);
                    }
                    self.to += some;
                    self.at += some;
                    self.block = match left - some {
                        0 => Block::Header,
                        left => Block::Plain(left),
                    };
                }
                Block::Coded => {
                    let fine = match self.tables.wide {
                        0 => self.coded::<T, 11>(out, goal),
                        1 => self.coded::<T, 12>(out, goal),
                        _ => self.coded::<T, 13>(out, goal),
                    };
                    if !fine {
                        return Pause::Damaged;
                    }
                }
            }
        }
    }

    fn header(&mut self) -> Option<()> {
        self.fill();
        // The next block is likely to be about as long as this one.
        self.tables.wide = match self.to - self.began {
            0 => self.tables.wide,
            1..SHORT => 0,
            SHORT..LONG => 1,
            _ => WIDEST,
        };
        self.began = self.to;
        self.last = self.take(1) == 1;
        self.block = match self.take(2) {
            0 => {
                let place = self.place().div_ceil(8);
                (self.at, self.bits, self.held) = (place + 4, 0, 0);
                let [a, b, c, d] = *self.from.get(place..)?.first_chunk()?;
                let size = u16::from_le_bytes([a, b]);
                if size != !u16::from_le_bytes([c, d]) {
                    return None;
                }
                match size {
                    0 => Block::Header,
                    size => Block::Plain(size.into()),
                }
            }
            1 => {
                // These codes have one table, however long the block is.
                self.tables.wide = 0;
                if !self.tables.fixed {
                    let mut lengths = [8; 288 + 32];
                    lengths[144..256].fill(9);
                    lengths[256..280].fill(7);
                    lengths[288..].fill(5);
                    self.tables.build(&lengths[..288], &lengths[288..])?;
                    self.tables.fixed = true;
                }
                Block::Coded
            }
            2 => {
                self.lengths()?;
                Block::Coded
            }
            _ => return None,
        };
        Some(())
    }

    /// The lengths of a block's codes, which are packed with a code of their
    /// own.
    fn lengths(&mut self) -> Option<()> {
        const ORDER: [usize; 19] = [
            16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
        ];
        let (literals, distances) = (self.take(5) + 257, self.take(5) + 1);
        let count = self.take(4) + 4;
        if literals > 286 || distances > 30 {
            return None;
        }
        let mut own = [0; 19];
        for &i in &ORDER[..count] {
            self.fill();
            own[i] = self.take(3) as u8;
        }
        let mut table = [0; 1 << 7];
        let whole = own.iter().filter(|&&l| l > 0).map(|&l| 128 >> l);
        if whole.sum::<u32>() != 128 {
            return None;
        }
        build(&mut table, 7, &own, |symbol, _| (symbol as u32) << 8)?;
        let mut lengths = [0u8; 286 + 30 + 138];
        let mut i = 0;
        while i < literals + distances {
            self.fill();
            let entry = table[self.bits as usize % table.len()];
            self.take(entry & 63);
            let (value, times) = match entry >> 8 {
                length @ 0..16 => (length as u8, 1),
                16 => (*lengths.get(i.wrapping_sub(1))?, self.take(2) + 3),
                17 => (0, self.take(3) + 3),
                _ => (0, self.take(7) + 11),
            };
            lengths[i..i + times].fill(value);
            i += times;
        }
        // Without a code for its end a block has none.
        if i > literals + distances || lengths[256] == 0 {
            return None;
        }
        self.tables.fixed = false;
        let (literal, distance) = lengths[..i].split_at(literals);
        self.tables.build(literal, distance)
    }

    /// Unpacks codes until the block ends or the goal is reached. False if
    /// they make no sense.
    fn coded<T: Unit, const LITERAL: usize>(&mut self, out: &mut [T], goal: usize) -> bool {
        // What changes with every code is kept at hand.
        let (from, tables) = (self.from, &*self.tables);
        let (mut at, mut bits, mut held, mut to) = (self.at, self.bits, self.held, self.to);
        // The next code is looked up before more bits are taken in, and both
        // before a copy, so that none of them waits for another.
        let fine = 'codes: {
            macro_rules! fill {
                () => {
                    bits |= match from.get(at..at + 8) {
                        Some(word) => u64::from_le_bytes(word.try_into().expect("eight bytes")),
                        None if at > from.len() + 8 => break 'codes false,
                        None => eight(from, at),
                    } << held;
                    at += (63 - held as usize) / 8;
                    held |= 56;
                };
            }
            macro_rules! take {
                ($count:expr) => {
                    bits >>= $count;
                    held -= $count;
                };
            }
            macro_rules! look {
                () => {
                    tables.literal[bits as usize % (1 << LITERAL)]
                };
            }
            // Up to three literals, written as four bytes at once.
            macro_rules! put {
                ($entry:expr) => {
                    let four = ($entry >> 8).to_le_bytes().map(T::new);
                    let count = ($entry >> 6 & 3) as usize;
                    match out.get_mut(to..to + 4) {
                        Some(room) => room.copy_from_slice(&four),
                        None => out[to..].iter_mut().zip(four).for_each(|(o, b)| *o = b),
                    }
                    to = (to + count).min(out.len());
                    take!($entry & 63);
                };
            }
            fill!();
            let mut entry = look!();
            loop {
                if to >= goal {
                    break 'codes true;
                }
                if entry & COUNT != 0 {
                    put!(entry);
                    entry = look!();
                    if entry & COUNT != 0 {
                        put!(entry);
                        entry = look!();
                        if entry & COUNT != 0 {
                            put!(entry);
                            entry = look!();
                            fill!();
                            continue;
                        }
                    }
                }
                if entry & (END | MORE | WRONG) != 0 {
                    if entry & MORE != 0 {
                        take!(LITERAL as u32);
                        entry = tables.literal[second(entry, bits)];
                        if entry & COUNT != 0 {
                            put!(entry);
                            entry = look!();
                            fill!();
                            continue;
                        }
                    }
                    if entry & END != 0 {
                        take!(entry & 63);
                        self.block = Block::Header;
                        break 'codes true;
                    }
                    if entry & WRONG != 0 {
                        break 'codes false;
                    }
                }
                let length = number(entry, bits);
                take!(entry & 63);
                entry = tables.distance[bits as usize % (1 << DISTANCE)];
                // The most a distance takes, and the next look.
                if held < 28 + LITERAL as u32 {
                    fill!();
                }
                if entry & MORE != 0 {
                    take!(DISTANCE as u32);
                    entry = tables.distance[second(entry, bits)];
                }
                let distance = number(entry, bits);
                if entry & WRONG != 0 || distance > to {
                    break 'codes false;
                }
                take!(entry & 63);
                entry = look!();
                fill!();
                to = copy(out, to, distance, length);
            }
        };
        (self.at, self.bits, self.held, self.to) = (at, bits, held, to);
        fine
    }
}

/// Unpacked bytes of a block that make up for wider tables.
const SHORT: usize = 40 << 10;
const LONG: usize = 100 << 10;

/// Eight bytes, zeros past the end.
fn eight(from: &[u8], at: usize) -> u64 {
    let rest = from.get(at..).unwrap_or_default();
    let mut word = [0; 8];
    let count = rest.len().min(8);
    word[..count].copy_from_slice(&rest[..count]);
    u64::from_le_bytes(word)
}

/// The number an entry has, with what the bits after its code add to it.
fn number(entry: u32, bits: u64) -> usize {
    let more = (bits & ((1 << (entry & 63)) - 1)) >> (entry >> 8 & 15);
    (entry >> 12 & 0x7fff) as usize + more as usize
}

/// Where a code longer than the bits looked up goes on.
fn second(entry: u32, bits: u64) -> usize {
    (entry >> 12 & 0x7fff) as usize + (bits as usize & ((1 << (entry >> 8 & 15)) - 1))
}

/// How far past its end a copy can write.
const OVER: usize = 32;
/// More than what comes at once can go past a goal.
const LAST: usize = 512;

/// Copies `length` units from `distance` back, as many as fit, and gives
/// where they end.
#[inline(always)]
fn copy<T: Unit>(out: &mut [T], to: usize, distance: usize, length: usize) -> usize {
    let end = to + length;
    let Some(all) = out.get_mut(to - distance..end + OVER) else {
        let end = end.min(out.len());
        for i in to..end {
            out[i] = out[i - distance];
        }
        return end;
    };
    // Most are short, so that one round of these does.
    let mut i = 0;
    if distance >= OVER {
        while i < length {
            let some: [T; OVER] = *all[i..].first_chunk().expect("room for a round");
            all[distance + i..][..OVER].copy_from_slice(&some);
            i += OVER;
        }
    } else if distance >= 8 {
        while i < length {
            for _ in 0..OVER / 8 {
                let some: [T; 8] = *all[i..].first_chunk().expect("room for a round");
                all[distance + i..][..8].copy_from_slice(&some);
                i += 8;
            }
        }
    } else {
        // What comes round and round, as often as it fits into eight.
        let once: [T; 8] = *all.first_chunk().expect("room for a round");
        let some = AGAIN[distance].map(|i| once[usize::from(i) % 8]);
        let step = 8 - 8 % distance;
        while i < length {
            all[distance + i..][..8].copy_from_slice(&some);
            i += step;
        }
    }
    end
}

/// For each distance below eight, which of the units from there on the next
/// eight are.
const AGAIN: [[u8; 8]; 8] = [
    [0; 8],
    [0; 8],
    [0, 1, 0, 1, 0, 1, 0, 1],
    [0, 1, 2, 0, 1, 2, 0, 1],
    [0, 1, 2, 3, 0, 1, 2, 3],
    [0, 1, 2, 3, 4, 0, 1, 2],
    [0, 1, 2, 3, 4, 5, 0, 1],
    [0, 1, 2, 3, 4, 5, 6, 0],
];

impl Tables {
    fn build(&mut self, literal: &[u8], distance: &[u8]) -> Option<()> {
        let index = LITERAL[self.wide];
        build(&mut self.literal, index, literal, |symbol, bits| {
            let symbol = symbol as u32;
            match symbol {
                0..256 => symbol << 8 | ONE,
                256 => END,
                257..265 => (symbol - 254) << 12 | bits << 8,
                265..285 => {
                    let more = (symbol - 261) / 4;
                    (3 + ((4 + (symbol - 257) % 4) << more)) << 12 | bits << 8 | more
                }
                285 => 258 << 12 | bits << 8,
                _ => WRONG,
            }
        })?;
        build(&mut self.distance, DISTANCE, distance, |symbol, bits| {
            let symbol = symbol as u32;
            match symbol {
                0..4 => (symbol + 1) << 12 | bits << 8,
                4..30 => {
                    let more = symbol / 2 - 1;
                    (1 + ((2 + symbol % 2) << more)) << 12 | bits << 8 | more
                }
                _ => WRONG,
            }
        })?;
        // Where the bits looked up hold a second literal and a third, they
        // come with the first. What follows an entry is further down and so
        // has to be a single one still, which is why this goes from the top.
        let least = literal[..256].iter().filter(|&&l| l > 0).min();
        let least = least.map_or(32, |&l| u32::from(l));
        for i in (0..1 << index).rev() {
            let mut entry = self.literal[i];
            if (entry & 63) + least > index as u32 || entry & COUNT == 0 {
                continue;
            }
            for _ in 0..2 {
                let next = self.literal[i >> (entry & 63)];
                let fits = (entry & 63) + (next & 63) <= index as u32;
                if (next & COUNT == ONE) & fits {
                    let more = (next >> 8 & 255) << (8 + (entry >> 6 & 3) * 8);
                    entry = (entry + (next & 63) + ONE) | more;
                }
            }
            self.literal[i] = entry;
        }
        Some(())
    }
}

/// Fills a table for the codes that have the lengths given. `entry` gets a
/// symbol and how many bits its code has where it ends up. `None` if there
/// are no such codes.
fn build(
    table: &mut [u32],
    index: usize,
    lengths: &[u8],
    entry: impl Fn(usize, u32) -> u32,
) -> Option<()> {
    let mut count = [0usize; 16];
    lengths.iter().for_each(|&l| count[usize::from(l)] += 1);
    let used = lengths.len() - count[0];
    count[0] = 0;
    let mut free = 1usize << 15;
    for (length, count) in count.iter().enumerate() {
        free = free.checked_sub(count << (15 - length))?;
    }
    if free > 0 {
        // Every string of bits has to mean something, except where there is
        // one code or none.
        if used > 1 || used != count[1] {
            return None;
        }
        table[..1 << index].fill(WRONG | 1);
    }
    // By length, and those of the same length in order.
    let mut place = [0usize; 17];
    for length in 1..16 {
        place[length + 1] = place[length] + count[length];
    }
    let mut sorted = [0u16; 288];
    for (symbol, &length) in lengths.iter().enumerate().filter(|(_, l)| **l > 0) {
        let place = &mut place[usize::from(length)];
        sorted[*place] = symbol as u16;
        *place += 1;
    }
    let mut symbols = sorted.iter().map(|&s| usize::from(s));
    // Codes count up from their highest bit, which comes first in the stream
    // and so is the lowest here.
    let mut code = 0;
    let next = |code: usize, size: usize| match code ^ (size - 1) {
        0 => code,
        open => {
            let bit = 1 << open.ilog2();
            code & (bit - 1) | bit
        }
    };
    for (length, &many) in count.iter().enumerate().take(index + 1).skip(1) {
        let half = 1 << (length - 1);
        table.copy_within(..half, half);
        for symbol in symbols.by_ref().take(many) {
            table[code] = entry(symbol, length as u32) + length as u32;
            code = next(code, half * 2);
        }
    }
    let (mut first, mut start, mut end) = (usize::MAX, 0, 1 << index);
    for length in index + 1..16 {
        let over = length - index;
        for left in (1..=count[length]).rev() {
            if code % (1 << index) != first {
                first = code % (1 << index);
                start = end;
                // As many bits as the longest code that starts so has more.
                let (mut bits, mut taken) = (over, left);
                while taken < 1 << bits {
                    bits += 1;
                    taken = taken * 2 + count.get(index + bits)?;
                }
                end = start + (1 << bits);
                table[first] = MORE | (start as u32) << 12 | (bits as u32) << 8 | index as u32;
            }
            let value = entry(symbols.next()?, over as u32) + over as u32;
            let slots = table.get_mut(start..end)?;
            slots[code >> index..]
                .iter_mut()
                .step_by(1 << over)
                .for_each(|slot| *slot = value);
            code = next(code, 1 << length);
        }
    }
    Some(())
}

/// Where a zlib stream's blocks start, in bits, one about every `piece`
/// bytes. The first does, and the others look it.
fn starts(from: &[u8], piece: usize) -> Vec<usize> {
    let count = from.len() / piece;
    let more = (1..count).into_par_iter().filter_map(|i| {
        let from = &from[..((i + 1) * piece).min(from.len())];
        start(from, i * piece)
    });
    let mut all = vec![16];
    all.par_extend(more);
    all
}

/// For four lengths of the code that packs the others, 3 bits each, how much
/// of all there is they take up, in 128ths.
const TAKEN: [u16; 1 << 12] = {
    let mut all = [0; 1 << 12];
    let mut i = 0;
    while i < all.len() {
        let mut j = 0;
        while j < 4 {
            all[i] += (128 >> (i >> (j * 3) & 7)) & 127;
            j += 1;
        }
        i += 1;
    }
    all
};

/// The first place from byte `at` on where a block with its own codes looks
/// to start.
fn start(from: &[u8], at: usize) -> Option<usize> {
    let mut stream = Stream::new(from, at * 8, &[]);
    for at in (at..from.len().saturating_sub(16)).step_by(6) {
        let w = eight(from, at);
        // For 48 places at once: not the last block, of the third kind, and
        // with no more codes than there can be.
        let mut open = !w & !(w >> 1) & (w >> 2) & ((1 << 48) - 1);
        open &= !((w >> 4) & (w >> 5) & (w >> 6) & (w >> 7));
        open &= !((w >> 9) & (w >> 10) & (w >> 11) & (w >> 12));
        while open != 0 {
            let bit = at * 8 + open.trailing_zeros() as usize;
            open &= open - 1;
            let count = (eight(from, (bit + 13) / 8) >> ((bit + 13) % 8) & 15) + 4;
            let lengths = eight(from, (bit + 17) / 8) >> ((bit + 17) % 8);
            let lengths = lengths & ((1 << (count * 3)) - 1);
            let taken = |i: usize| TAKEN[(lengths >> (i * 12)) as usize % TAKEN.len()];
            if taken(0) + taken(1) + taken(2) + taken(3) + taken(4) == 128 {
                stream.go_to(bit);
                if stream.header().is_some() {
                    return Some(bit);
                }
            }
        }
    }
    None
}

/// Part of a stream, from one block's start to another's.
struct Piece {
    start: usize,
    end: usize,
    pause: Pause,
    /// Up to where nothing is copied any more from what comes before the
    /// piece. It begins with the 32 KB of that, each a place in itself.
    first: Vec<u16>,
    /// The rest, after the 32 KB before it.
    rest: Vec<u8>,
}

impl Piece {
    /// `about` is how much is likely to come out, and `most` how much can.
    fn new(from: &[u8], start: usize, stops: &[usize], about: usize, most: usize) -> Piece {
        let mut stream = Stream::new(from, start, stops);
        stream.to = PAST;
        let mut first: Vec<u16> = (0..PAST).map(|i| 256 + i as u16).collect();
        let mut rest = Vec::new();
        let mut pause = Pause::Goal;
        let known = |last: &[u16]| last.iter().fold(0, |all, &v| all | v) < 256;
        while pause == Pause::Goal && stream.to - PAST < most {
            let goal = stream.to + PAST;
            first.resize(goal + LAST, 0);
            pause = stream.run(&mut first, goal);
            if pause == Pause::Goal && known(&first[stream.to - PAST..stream.to]) {
                first.truncate(stream.to);
                rest.reserve_exact(PAST + about.min(most) + LAST);
                rest.extend(first[stream.to - PAST..].iter().map(|&v| v as u8));
                rest.resize(PAST + about.min(most) + LAST, 0);
                let done = std::mem::replace(&mut stream.to, PAST) - PAST;
                stream.began = 0;
                pause = stream.run(&mut rest, PAST + about.min(most));
                while pause == Pause::Goal && done + stream.to - PAST < most {
                    let goal = stream.to + (stream.to / 2).max(PAST);
                    rest.resize(goal + LAST, 0);
                    pause = stream.run(&mut rest, goal);
                }
                rest.truncate(stream.to);
                break;
            }
        }
        if rest.is_empty() {
            first.truncate(stream.to);
        }
        Piece {
            start,
            end: stream.place(),
            pause,
            first,
            rest,
        }
    }
}

/// What each number of a piece stands for, given what comes before it.
fn meaning(past: &[u8]) -> Vec<u8> {
    let mut all: Vec<u8> = (0..=255).chain(past.iter().copied()).collect();
    all.resize(1 << 16, 0);
    all
}

fn settle(from: &[u16], meaning: &[u8], to: &mut [u8]) {
    let meaning: &[u8; 1 << 16] = meaning.try_into().expect("one for every number");
    for (to, &number) in to.iter_mut().zip(from) {
        *to = meaning[usize::from(number)];
    }
}

fn pieces(from: &[u8], starts: &[usize], out: &mut [u8], ask: &Ask) -> Result<usize, Error> {
    // As much from each bit as from all of them together, and some more.
    let rate = out.len() as f64 / (from.len() * 8) as f64 * 1.1;
    let most = out.len();
    let all = starts
        .par_iter()
        .enumerate()
        .with_max_len(1)
        .map(|(i, &start)| {
            ask.go_on()?;
            let stops = &starts[i + 1..];
            let end = stops.first().map_or(from.len() * 8, |&stop| stop);
            let about = ((end - start) as f64 * rate) as usize;
            Ok(Piece::new(from, start, stops, about, most))
        })
        .collect::<Result<Vec<Piece>, Error>>()?;
    ask.go_on()?;
    // Those that follow each other, each ending where the next starts.
    let (mut n, mut place) = (0, starts[0]);
    let mut past = vec![0; PAST];
    let (mut settled, mut room) = (Vec::new(), out);
    for piece in all {
        if piece.start != place {
            continue;
        }
        place = piece.end;
        let over = piece.pause != Pause::Met;
        let meaning = meaning(&past);
        match piece.rest.len().checked_sub(PAST) {
            Some(last) => past.copy_from_slice(&piece.rest[last..]),
            None => settle(
                &piece.first[piece.first.len() - PAST..],
                &meaning,
                &mut past,
            ),
        }
        let size = |have: usize, room: &[u8]| have.saturating_sub(PAST).min(room.len());
        let (first, after) = room.split_at_mut(size(piece.first.len(), room));
        let (rest, after) = after.split_at_mut(size(piece.rest.len(), after));
        n += first.len() + rest.len();
        room = after;
        settled.push((piece, meaning, first, rest));
        if over || room.is_empty() {
            break;
        }
    }
    settled
        .into_par_iter()
        .for_each(|(piece, meaning, first, rest)| {
            settle(&piece.first[PAST..], &meaning, first);
            if !rest.is_empty() {
                rest.copy_from_slice(&piece.rest[PAST..][..rest.len()]);
            }
        });
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;
    use flate2::{Compress, Compression, FlushCompress};
    use std::sync::atomic::AtomicBool;

    fn packed(data: &[u8], level: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() * 2 + 1000);
        Compress::new(Compression::new(level), true)
            .compress_vec(data, &mut out, FlushCompress::Finish)
            .unwrap();
        out
    }

    /// Bytes as rows of a photo, a drawing and noise have them.
    fn samples() -> Vec<Vec<u8>> {
        let mut seed = 1u64;
        let mut noise = move || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 56) as u8
        };
        let photo = (0..700_000).map(|_| (noise() & noise() & noise()) ^ (noise() & 3));
        let photo = photo.collect::<Vec<u8>>();
        let drawing = (0..900_000).map(|i| if i % 1301 < 700 { 9 } else { (i / 7 % 5) as u8 });
        let words = (0..600_000).map(|i| photo[i % 97 * 31 + i / 4096 % 50] & 31);
        let runs = (0..900_000usize).map(|i| photo[i / 20]);
        vec![
            Vec::new(),
            vec![7],
            vec![5; 300_000],
            drawing.collect(),
            runs.collect(),
            words.collect(),
            (0..200_000).map(|_| noise()).collect(),
            photo,
        ]
    }

    fn ask(stop: &AtomicBool) -> Ask<'_> {
        Ask {
            page: 0,
            untagged: Named::Srgb,
            stop,
        }
    }

    #[test]
    fn what_another_encoder_packs_comes_back() {
        let stop = AtomicBool::new(false);
        for data in samples() {
            for level in [0, 1, 6, 9] {
                let packed = packed(&data, level);
                let mut out = vec![0; data.len()];
                assert_eq!(zlib(&packed, &mut out, &ask(&stop)), Ok(data.len()));
                assert!(out == data);
                assert!(text(&packed, 1 << 20).unwrap() == data);
            }
        }
    }

    #[test]
    fn every_width_of_table_reads_the_same() {
        let mut seen = [false; LITERAL.len()];
        for data in samples() {
            for level in [1, 9] {
                let packed = packed(&data, level);
                let mut stream = Stream::new(&packed, 16, &[]);
                let mut out = vec![0; data.len()];
                while stream.run(&mut out, stream.to + 1000) == Pause::Goal && stream.to < out.len()
                {
                    seen[stream.tables.wide] = true;
                }
                assert!(out == data);
            }
        }
        assert!(seen[..=WIDEST].iter().all(|&seen| seen), "{seen:?}");
    }

    /// A stream of blocks with the codes that need no table in the file, which
    /// quick encoders write.
    #[test]
    fn blocks_with_the_codes_of_the_standard_come_back() {
        let stop = AtomicBool::new(false);
        let data = samples().pop().unwrap();
        for size in [1000, 45_000, 200_000] {
            let (mut packed, mut bits, mut held) = (vec![0x78, 1], 0u64, 0);
            let mut put = |value: u64, count: u32| {
                bits |= value << held;
                held += count;
                while held >= 8 {
                    packed.push(bits as u8);
                    bits >>= 8;
                    held -= 8;
                }
            };
            let blocks = data.chunks(size);
            let last = blocks.len() - 1;
            for (i, block) in blocks.enumerate() {
                put(u64::from(i == last) | 1 << 1, 3);
                for &byte in block {
                    // Codes go into the stream from their highest bit on.
                    let (code, count) = match u32::from(byte) {
                        byte @ ..144 => (0x30 + byte, 8),
                        byte => (0x190 + byte - 144, 9),
                    };
                    put((code.reverse_bits() >> (32 - count)).into(), count);
                }
                put(0, 7);
            }
            put(0, 7);
            let mut out = vec![0; data.len()];
            assert_eq!(zlib(&packed, &mut out, &ask(&stop)), Ok(data.len()));
            assert!(out == data, "{size}");
        }
    }

    #[test]
    fn one_wrong_from_the_start_is_an_error_and_one_over_too_soon_is_not() {
        let stop = AtomicBool::new(false);
        let data = samples().pop().unwrap();
        let packed = packed(&data, 6);
        let mut out = vec![0; data.len()];
        for n in 0..100 {
            assert!(zlib(&packed[..n], &mut out, &ask(&stop)).is_ok(), "{n}");
            assert!(small(&packed[..n], &mut out).is_ok(), "{n}");
        }
        let mut wrong = packed;
        wrong[2] |= 6;
        assert!(zlib(&wrong, &mut out, &ask(&stop)).is_err());
        assert!(small(&wrong, &mut out).is_err());
    }

    #[test]
    fn in_pieces_it_is_the_same() {
        let stop = AtomicBool::new(false);
        for data in samples().iter().skip(2) {
            for level in [1, 6, 9] {
                let packed = packed(data, level);
                for piece in [2_000, 9_000, 50_000] {
                    let starts = starts(&packed, piece);
                    let mut out = vec![0; data.len()];
                    let n = pieces(&packed, &starts, &mut out, &ask(&stop));
                    assert_eq!(n, Ok(data.len()));
                    assert!(out == *data);
                }
            }
        }
    }

    #[test]
    fn a_wrong_start_costs_nothing_but_time() {
        let stop = AtomicBool::new(false);
        let data = samples().pop().unwrap();
        let packed = packed(&data, 6);
        let mut starts = starts(&packed, 40_000);
        assert!(starts.len() > 5);
        for i in 1..5 {
            starts.push(starts[i] + 1);
            starts.push(starts[i] + 777);
        }
        starts.sort();
        let mut out = vec![0; data.len()];
        let n = pieces(&packed, &starts, &mut out, &ask(&stop));
        assert_eq!(n, Ok(data.len()));
        assert!(out == data);
    }

    #[test]
    fn a_damaged_stream_gives_what_comes_before() {
        let stop = AtomicBool::new(false);
        let data = samples().pop().unwrap();
        let packed = packed(&data, 6);
        let half = &packed[..packed.len() / 2];
        let mut out = vec![0; data.len()];
        let n = zlib(half, &mut out, &ask(&stop)).unwrap();
        assert!(n > data.len() / 3 && out[..n - 100] == data[..n - 100]);
        let starts = starts(half, 20_000);
        let mut again = vec![0; data.len()];
        assert_eq!(pieces(half, &starts, &mut again, &ask(&stop)), Ok(n));
        assert!(again == out);
        for i in 0..3000 {
            let mut wrong = packed[..20_000].to_vec();
            wrong[i * 6] ^= 1 << (i % 8);
            let _ = zlib(&wrong, &mut out[..70_000], &ask(&stop));
        }
    }
}
