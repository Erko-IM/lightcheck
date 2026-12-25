//! Huffman tables and the bit reader. A scan's bytes are first freed of their
//! stuffing (FF 00 becomes FF), so that reading ahead is one unaligned load.
//!
//! Nothing here fails. Bits that are no code count as a zero, as libjpeg has
//! it, so that a damaged picture goes on as well as it can.

use memchr::memchr;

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
    /// The first code too large for each length, moved to the top of 16 bits.
    limit: [u32; 17],
    offset: [i32; 17],
    symbols: [u8; 256],
    dc: bool,
    /// The most bits a value of a coefficient has.
    most: u8,
}

impl Table {
    /// `counts` says how many codes there are of each length. `None` if there
    /// can't be that many. `deep` is for samples of more than 8 bits.
    pub fn new(counts: &[u8; 16], symbols: &[u8], dc: bool, deep: bool) -> Option<Table> {
        let mut table = Table {
            fast: Box::new([[0; 4]; 1 << LOOK]),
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
        Some(table)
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

/// The entry of what makes no sense: a zero, past the block's end.
fn nothing(length: u8) -> [u8; 4] {
    [length, 64, length, 0]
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
        // The value's own bits, then its sign: values that begin with a 0 are
        // negative (T.81, F.2.2.1).
        let value = self.ahead << length;
        let negative = !((value as i64) >> 63) as i32;
        let value = (value >> 1 >> (63 - size)) as i32 + (negative & (1 - (1 << size)));
        self.skip(both);
        (value as i16, step)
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
        let (mut k, mut last) = (0, 0);
        loop {
            // Enough for two.
            self.refill();
            for _ in 0..2 {
                let (value, step) = self.symbol(ac);
                k += step;
                if KEEP {
                    block[natural(k as usize)] = value;
                }
                if k >= 63 {
                    return (change, if k >= END { last } else { k.min(64) as u8 });
                }
                last = k as u8;
            }
        }
    }
}
