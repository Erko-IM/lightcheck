//! Huffman tables and the bit reader. A scan's bytes are first freed of their
//! stuffing (FF 00 becomes FF), so that reading ahead is one unaligned load.
//!
//! Nothing here fails. Bits that are no code count as a zero, as libjpeg has
//! it, so that a damaged picture goes on as well as it can.

use memchr::memchr;
use std::hint::select_unpredictable;

/// Bits looked up at once. A code and the value bits after it that fit are
/// one lookup.
const LOOK: u32 = 11;

/// Where the k-th coefficient of a block belongs, in rows. The entries past
/// the 64th take what a broken or an end-of-block code would write.
const NATURAL: [u8; 256] = {
    let zigzag: [u8; 64] = [
        0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27,
        20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
        58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
    ];
    let mut all = [63; 256];
    let mut i = 0;
    while i < 64 {
        all[i] = zigzag[i];
        i += 1;
    }
    all
};

#[inline(always)]
pub fn natural(k: usize) -> usize {
    (NATURAL[k & 255] & 63) as usize
}

/// How far an end-of-block code moves the coefficient index, at least: so far
/// that it can't be mistaken for a run past the block's end. In a progressive
/// scan one code ends many blocks, and the length of the number that says how
/// many is added.
pub const END: u32 = 128;

/// The step of a brightness that is half the range of 16 bits away, which has
/// no value of its own.
pub const HALF: u32 = 2;

pub struct Table {
    /// For the next bits: how many a code and its value take together, how far
    /// the coefficient index moves, and the length of each of the two. 0
    /// where the code is longer than the lookup.
    fast: Box<[[u8; 4]; 1 << LOOK]>,
    /// The same for the coefficients of a block, two at once where the bits hold
    /// a second one, as they mostly do. Empty for a brightness.
    twice: Box<[Twice]>,
    /// The first code too large for each length, moved to the top of 16 bits.
    limit: [u32; 17],
    offset: [i32; 17],
    symbols: [u8; 256],
    dc: bool,
    /// The most bits a value of a coefficient has.
    most: u8,
}

/// Two coefficients, or the same one twice: what they are, how far the index has
/// moved at each, and how many bits are behind it then. No bits where the first
/// is longer than the lookup.
#[derive(Clone, Copy, Default)]
#[repr(align(8))]
struct Twice {
    value: [i16; 2],
    step: [u8; 2],
    bits: [u8; 2],
}

impl Table {
    /// `counts` says how many codes there are of each length. `None` if there
    /// can't be that many. `deep` is for samples of more than 8 bits.
    pub fn new(counts: &[u8; 16], symbols: &[u8], dc: bool, deep: bool) -> Option<Table> {
        let mut table = Table {
            fast: Box::new([[0; 4]; 1 << LOOK]),
            twice: Box::default(),
            limit: [0; 17],
            offset: [0; 17],
            symbols: [0; 256],
            dc,
            most: if deep { 14 } else { 10 },
        };
        table
            .symbols
            .get_mut(..symbols.len())?
            .copy_from_slice(symbols);
        let (mut code, mut index) = (0u32, 0usize);
        for length in 1..=16u32 {
            table.offset[length as usize] = index as i32 - code as i32;
            for _ in 0..counts[length as usize - 1] {
                let entry = table.entry(*symbols.get(index)?, length);
                if length <= LOOK {
                    let same = 1 << (LOOK - length);
                    let first = code as usize * same;
                    table.fast.get_mut(first..first + same)?.fill(entry);
                }
                code += 1;
                index += 1;
            }
            if code > 1 << length {
                return None;
            }
            table.limit[length as usize] = code << (16 - length);
            code <<= 1;
        }
        if !dc {
            table.twice = (0..1 << LOOK).map(|bits| table.two(bits)).collect();
        }
        Some(table)
    }

    /// What the next bits hold.
    fn two(&self, bits: usize) -> Twice {
        let one = |bits: usize| {
            let [both, step, length, size] = self.fast[bits].map(u32::from);
            let value = value((bits as u64) << (64 - LOOK) << length, size);
            (both != 0 && both <= LOOK).then_some((value, step as u8, both as u8))
        };
        let Some(first) = one(bits) else {
            return Twice::default();
        };
        let rest = bits << first.2 & ((1 << LOOK) - 1);
        let next = one(rest).filter(|next| {
            // What comes after the end of a block is the next one's.
            first.1 < PAST && u32::from(first.2 + next.2) <= LOOK
        });
        let second = next.map_or(first, |next| (next.0, first.1 + next.1, first.2 + next.2));
        Twice {
            value: [first.0, second.0],
            step: [first.1, second.1],
            bits: [first.2, second.2],
        }
    }

    fn entry(&self, symbol: u8, length: u32) -> [u8; 4] {
        let length = length as u8;
        let (run, size, most) = match symbol {
            // Without a value: `HALF`, which only lossless pictures have.
            16 if self.dc => return [length, HALF as u8, length, 0],
            _ if self.dc => (0, symbol, 15),
            _ => (symbol >> 4, symbol & 15, self.most),
        };
        // No picture has values this long, and reading them would outrun the
        // refills.
        if size > most {
            return nothing(length);
        }
        let step = if size == 0 && !self.dc && run != 15 {
            END as u8 + run
        } else {
            run + 1
        };
        [length + size, step, length, size]
    }

    /// The entry of a code longer than the lookup, or of what is no code.
    #[cold]
    #[inline(never)]
    fn long(&self, ahead: u64) -> [u8; 4] {
        let top = (ahead >> 48) as u32;
        match (1..=16).find(|&length| top < self.limit[length]) {
            Some(length) => {
                let index = (top >> (16 - length)) as i32 + self.offset[length];
                self.entry(self.symbols[index as usize & 255], length as u32)
            }
            None => nothing(17),
        }
    }
}

/// A step that leads past the end of any block.
const PAST: u8 = 64;

/// The entry of what makes no sense: a zero, past the block's end.
fn nothing(length: u8) -> [u8; 4] {
    [length, PAST, length, 0]
}

/// Whether a marker ends a scan's data. Any other that turns up there, but
/// for restarts, is damage.
pub fn ends(marker: u8) -> bool {
    matches!(marker, 0xc4 | 0xd8..=0xdd | 0xe0..=0xef | 0xfe)
}

/// Copies data without its stuffing, up to the marker that ends it, and
/// returns where that is.
pub fn unstuff(data: &[u8], clean: &mut Vec<u8>) -> Option<usize> {
    let mut from = 0;
    while let Some(found) = memchr(0xff, &data[from..]) {
        let at = from + found;
        clean.extend_from_slice(&data[from..at]);
        from = match data.get(at + 1) {
            Some(0) => {
                clean.push(0xff);
                at + 2
            }
            Some(0xff) => at + 1,
            Some(&marker) if !ends(marker) => at + 2,
            _ => return Some(at),
        };
    }
    clean.extend_from_slice(&data[from..]);
    None
}

/// Whether what is left of unstuffed data from bit `at` on is nothing, or
/// only what fills its last byte: ones, as no code is.
pub fn spent(clean: &[u8], at: usize, end: usize) -> bool {
    at >= end || end - at < 8 && clean[at / 8] | !(0xff >> (at % 8)) == 0xff
}

/// What the first bits stand for, as many as `size`: values that begin with a 0
/// are negative (T.81, F.2.2.1).
#[inline(always)]
fn value(ahead: u64, size: u32) -> i16 {
    let negative = !((ahead as i64) >> 63) as i32;
    let value = (ahead >> 1 >> (63 - size)) as i32 + (negative & (1 - (1 << size)));
    value as i16
}

pub struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    /// The next bits, from the top.
    ahead: u64,
    count: u32,
}

impl<'a> Bits<'a> {
    /// `data` ends in 8 bytes that aren't part of the scan.
    pub fn new(data: &'a [u8]) -> Bits<'a> {
        let mut bits = Bits {
            data,
            at: 0,
            ahead: 0,
            count: 0,
        };
        bits.refill();
        bits
    }

    pub fn seek(&mut self, bit: usize) {
        (self.at, self.ahead, self.count) = (bit / 8, 0, 0);
        self.refill();
        self.skip(bit as u32 % 8);
    }

    #[inline(always)]
    pub fn position(&self) -> usize {
        self.at * 8 - self.count as usize
    }

    #[inline(always)]
    fn skip(&mut self, bits: u32) {
        self.ahead <<= bits & 63;
        self.count = self.count.wrapping_sub(bits);
    }

    /// Tops the bits read ahead up to at least 56. Past the end there are
    /// only zeros: whoever reads checks the position.
    #[inline(always)]
    pub fn refill(&mut self) {
        let next = match self.data.get(self.at..self.at + 8) {
            Some(b) => u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            None => 0,
        };
        self.ahead |= next >> (self.count & 63);
        self.at += (63 - (self.count & 63) as usize) >> 3;
        self.count |= 56;
    }

    /// Refills if fewer than so many bits are read ahead. Where little is read
    /// at a time this is quicker, as the next code needn't wait for it.
    #[inline(always)]
    pub fn need(&mut self, bits: u32) {
        if self.count < bits {
            self.refill();
        }
    }

    /// The next bits as a number, at most 32 of them and no more than the last
    /// refill left.
    #[inline(always)]
    pub fn take(&mut self, bits: u32) -> u32 {
        let value = (self.ahead >> 1 >> (63 - bits)) as u32;
        self.skip(bits);
        value
    }

    /// One code and its value: the value, and how far the index moves. Takes
    /// 31 bits at most, or 26 for anything but a brightness.
    #[inline(always)]
    pub fn symbol(&mut self, table: &Table) -> (i16, u32) {
        let mut entry = table.fast[(self.ahead >> (64 - LOOK)) as usize];
        if entry[0] == 0 {
            entry = table.long(self.ahead);
        }
        let [both, step, length, size] = entry.map(u32::from);
        let value = value(self.ahead << length, size);
        self.skip(both);
        (value, step)
    }

    /// Reads a block of 8 bit samples: how far its brightness is from the block
    /// before it, and the index of its last coefficient, or 64 where the data
    /// makes no sense. The block's own brightness is the caller's to fill in.
    #[inline(always)]
    pub fn block<const KEEP: bool>(
        &mut self,
        dc: &Table,
        ac: &Table,
        block: &mut [i16; 64],
    ) -> (i16, u8) {
        self.refill();
        let (change, _) = self.symbol(dc);
        let mut k = 0;
        loop {
            self.refill();
            // There are bits for this many.
            for _ in 0..4 {
                let two = &ac.twice[(self.ahead >> (64 - LOOK)) as usize];
                if two.bits[0] == 0 {
                    self.refill();
                    let (value, step) = self.symbol(ac);
                    let at = k + step;
                    if KEEP {
                        block[natural(at as usize)] = value;
                    }
                    if at >= 63 {
                        return (change, if at >= END { k } else { at.min(64) } as u8);
                    }
                    k = at;
                    break;
                }
                let at = two.step.map(|step| k + u32::from(step));
                if KEEP {
                    // The second goes first: if the block ends with the one
                    // before it, it is none of this block's, and is written over.
                    block[natural(at[1] as usize)] = two.value[1];
                    block[natural(at[0] as usize)] = two.value[0];
                }
                if at[1] >= 63 {
                    // Which of the two it was can't be foreseen.
                    let first = at[0] >= 63;
                    let bits = select_unpredictable(first, two.bits[0], two.bits[1]);
                    let (before, k) = select_unpredictable(first, (k, at[0]), (at[0], at[1]));
                    self.skip(bits.into());
                    let last = if k >= END { before } else { k.min(64) };
                    return (change, last as u8);
                }
                self.skip(two.bits[1].into());
                k = at[1];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read two at a time, a block is what it is read one at a time, also from
    /// data that makes no sense.
    #[test]
    fn two_at_once_are_what_they_are_one_by_one() {
        // As many codes of each length as T.81 suggests, for every run and
        // size there is, the small ones first.
        let counts = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
        let runs = (0..16).flat_map(|run| (1..=10).map(move |size| run << 4 | size));
        let mut symbols: Vec<u8> = runs.chain([0x00, 0xf0]).collect();
        symbols.sort_by_key(|symbol| (symbol >> 4) + (symbol & 15) * 2);
        // And one with two that there can't be: a value too long, and the end
        // of many blocks.
        let mut wrong = symbols.clone();
        wrong[..4].copy_from_slice(&[0xf0, 0x01, 0x0f, 0xe0]);
        let tables = [symbols, wrong];
        let tables = tables.map(|all| Table::new(&counts, &all, false, false).unwrap());
        let sizes: Vec<u8> = (0..12).collect();
        let dc = Table::new(
            &[0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0],
            &sizes,
            true,
            false,
        );
        let dc = dc.unwrap();
        let mut seed = 1u64;
        let mut noise = move || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 56) as u8
        };
        // Bits as they come, and more ones, which stand for longer codes.
        let mut data: Vec<u8> = (0..100_000).map(|_| noise()).collect();
        data.extend((0..100_000).map(|_| noise() | noise() & 0x7f));
        let end = data.len() * 8 - 64;
        let (mut full, mut paired) = (0, 0);
        for ac in tables {
            let (mut twice, mut once) = (Bits::new(&data), Bits::new(&data));
            while twice.position() < end {
                let mut got = [0; 64];
                let change = twice.block::<true>(&dc, &ac, &mut got);
                let mut want = [0; 64];
                once.refill();
                let (first, _) = once.symbol(&dc);
                let (mut k, mut last) = (0, 0);
                while k < 63 {
                    once.refill();
                    let (value, step) = once.symbol(&ac);
                    paired += usize::from(step < END);
                    last = k;
                    k += step;
                    want[natural(k as usize)] = value;
                }
                let last = if k >= END { last } else { k.min(64) };
                full += usize::from(k == 63);
                assert_eq!((change, got), ((first, last as u8), want));
                assert_eq!(twice.position(), once.position());
            }
        }
        assert!(full > 20 && paired > 50_000, "{full} {paired}");
    }
}
