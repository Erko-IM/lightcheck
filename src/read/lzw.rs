//! TIFF's LZW. Every string in its table is a stretch of what has already
//! come out, one byte longer than the one that came before it, so the table
//! holds where each starts and how long it is, and writing one is a copy.

const CLEAR: usize = 256;
const END: usize = 257;

/// Fills `to` as far as `from` goes, and says how far that was. `None` for
/// data that isn't LZW.
pub fn decode(from: &[u8], to: &mut [u8]) -> Option<usize> {
    let mut table = [(0u32, 0u32); 4096];
    let (mut next, mut width) = (END + 1, 9);
    let (mut bits, mut held) = (0u64, 0u32);
    let (mut at, mut out) = (0, 0);
    let mut last: Option<(usize, usize)> = None;
    while out < to.len() {
        if held < width {
            if let Some(eight) = from.get(at..at + 8) {
                // A byte that only partly fits comes again next time, and
                // lands on its own bits.
                bits |= u64::from_be_bytes(eight.try_into().ok()?) >> held;
                let whole = (64 - held) / 8;
                at += whole as usize;
                held += whole * 8;
            } else {
                while held <= 56 && at < from.len() {
                    bits |= u64::from(from[at]) << (56 - held);
                    at += 1;
                    held += 8;
                }
                if held < width {
                    break;
                }
            }
        }
        let code = (bits >> (64 - width)) as usize;
        bits <<= width;
        held -= width;
        let start = out;
        match code {
            0..CLEAR => {
                to[out] = code as u8;
                out += 1;
            }
            CLEAR => {
                (next, width, last) = (END + 1, 9, None);
                continue;
            }
            END => break,
            _ => {
                let (from, length) = if code < next {
                    let (from, length) = table[code];
                    (from as usize, length as usize)
                } else {
                    // The string about to be added: the last one and its own
                    // first byte again.
                    let (from, length) = last.filter(|_| code == next)?;
                    (from, length + 1)
                };
                out += copy(to, from, out, length);
            }
        }
        if let Some((from, length)) = last
            && next < 4096
        {
            table[next] = (from as u32, length as u32 + 1);
            next += 1;
            // Codes grow a bit one entry before they have to.
            if next >= (1 << width) - 1 && width < 12 {
                width += 1;
            }
        }
        last = Some((start, out - start));
    }
    Some(out)
}

/// Copies `length` bytes forward from `from` to `out`, as many as fit. The
/// two may touch or overlap by all but one byte.
fn copy(to: &mut [u8], from: usize, out: usize, length: usize) -> usize {
    if out - from >= length && out + length + 8 <= to.len() {
        let mut done = 0;
        while done < length {
            let eight: [u8; 8] = to[from + done..][..8].try_into().expect("eight bytes");
            to[out + done..][..8].copy_from_slice(&eight);
            done += 8;
        }
        return length;
    }
    let length = length.min(to.len() - out);
    for i in 0..length {
        to[out + i] = to[from + i];
    }
    length
}

#[cfg(test)]
mod tests {
    use super::*;
    use weezl::{BitOrder, encode::Encoder};

    fn there_and_back(data: &[u8]) {
        let packed = Encoder::with_tiff_size_switch(BitOrder::Msb, 8)
            .encode(data)
            .unwrap();
        let mut out = vec![0; data.len()];
        assert_eq!(decode(&packed, &mut out), Some(data.len()));
        assert!(out == data);
    }

    #[test]
    fn what_another_encoder_packs_comes_back() {
        there_and_back(b"");
        there_and_back(b"a");
        there_and_back(&[7; 100_000]);
        there_and_back(
            &(0..200_000u64)
                .map(|i| ((i * i) >> 7) as u8)
                .collect::<Vec<_>>(),
        );
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        there_and_back(&(0..150_000).map(|_| noise()).collect::<Vec<_>>());
        there_and_back(&(0..150_000).map(|_| noise() & 3).collect::<Vec<_>>());
    }

    #[test]
    fn nonsense_ends_without_harm() {
        let packed = Encoder::with_tiff_size_switch(BitOrder::Msb, 8)
            .encode(&[5; 5000])
            .unwrap();
        for i in 0..packed.len() {
            let mut broken = packed.clone();
            broken[i] ^= 0x5a;
            let mut out = vec![0; 5000];
            decode(&broken, &mut out);
            decode(&packed[..i], &mut out);
        }
    }
}
