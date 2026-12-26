//! TIFF's LZW. Every string in its table is a stretch of what has already
//! come out, one byte longer than the one that came before it.
//!
//! In a photo most are a few bytes, one as likely as the next, and to ask of
//! each what kind it is would take longer than anything else here. So the
//! table has the bytes of a short one themselves, which are written the same
//! way whatever they are. Of a long one it has where it starts and how long it
//! is, and writing it is a copy.

const CLEAR: usize = 256;
const END: usize = 257;

/// A string: up to seven bytes with the first one lowest, or the place where
/// a longer one starts and, 32 bits up, its length. The highest byte is how
/// many bytes there are, or `LONG`.
type Entry = u64;
const LONG: u64 = 255;

/// The string that starts at `start`, and another byte.
#[inline(always)]
fn longer(entry: Entry, start: usize, byte: u64) -> Entry {
    let count = entry >> 56;
    if count < 7 {
        (entry | byte << (count * 8)) + (1 << 56)
    } else {
        let count = if count == LONG {
            entry >> 32 & 0xff_ffff
        } else {
            count
        };
        start as u64 | (count + 1) << 32 | LONG << 56
    }
}

/// Fills `to` as far as `from` goes, and says how far that was. Damaged data
/// gives what comes before the damage, and `None` where that is nothing.
pub fn decode(from: &[u8], to: &mut [u8]) -> Option<usize> {
    let mut table = [0 as Entry; 4096];
    for (byte, entry) in table.iter_mut().enumerate().take(CLEAR) {
        *entry = byte as u64 | 1 << 56;
    }
    let (mut next, mut width) = (END + 1, 9u32);
    let (mut bits, mut held) = (0u64, 0u32);
    let (mut at, mut out) = (0, 0);
    // The last string and where it is, once there is one.
    let (mut last, mut start): (Entry, usize) = (0, 0);
    while out < to.len() {
        // Four codes at a time, as long as nothing is special about them.
        'quick: while last != 0
            && let Some(eight) = from.get(at..at + 8)
        {
            // A byte that only partly fits comes again next time, and lands
            // on its own bits.
            bits |= u64::from_be_bytes(eight.try_into().ok()?) >> held;
            at += (63 - held as usize) / 8;
            held |= 56;
            for _ in 0..4 {
                let code = (bits >> (64 - width)) as usize;
                // Codes grow a bit one entry before they have to.
                if code >= next || code & !1 == CLEAR || next + 2 >= 1 << width {
                    break 'quick;
                }
                let entry = table[code % 4096];
                let first;
                let count = (entry >> 56) as usize;
                if count <= 7 {
                    let Some(room) = to.get_mut(out..out + 8) else {
                        break 'quick;
                    };
                    room.copy_from_slice(&entry.to_le_bytes());
                    first = entry & 255;
                    table[next % 4096] = longer(last, start, first);
                    (last, start) = (entry, out);
                    out += count;
                } else {
                    let (place, count) =
                        (entry as u32 as usize, (entry >> 32 & 0xff_ffff) as usize);
                    first = u64::from(to[place]);
                    table[next % 4096] = longer(last, start, first);
                    (last, start) = (entry, out);
                    out = copy(to, place, out, count);
                    if out == to.len() {
                        break 'quick;
                    }
                }
                next += 1;
                bits <<= width;
                held -= width;
            }
        }
        while held <= 56 && at < from.len() {
            bits |= u64::from(from[at]) << (56 - held);
            at += 1;
            held += 8;
        }
        if held < width || out >= to.len() {
            break;
        }
        let code = (bits >> (64 - width)) as usize;
        bits <<= width;
        held -= width;
        if code == CLEAR {
            (next, width, last) = (END + 1, 9, 0);
            continue;
        }
        if code == END {
            break;
        }
        if code > next || code == next && last == 0 {
            if out == 0 {
                return None;
            }
            break;
        }
        let first = |entry: Entry, to: &[u8]| {
            if entry >> 56 == LONG {
                u64::from(to[entry as u32 as usize])
            } else {
                entry & 255
            }
        };
        // The string about to be added may be the one that is asked for: the
        // last one and its own first byte again.
        let entry = if code == next {
            longer(last, start, first(last, to))
        } else {
            table[code % 4096]
        };
        if last != 0 && next < 4096 {
            table[next] = longer(last, start, first(entry, to));
            next += 1;
            if next >= (1 << width) - 1 && width < 12 {
                width += 1;
            }
        }
        (last, start) = (entry, out);
        if entry >> 56 == LONG {
            out = copy(
                to,
                entry as u32 as usize,
                out,
                (entry >> 32 & 0xff_ffff) as usize,
            );
        } else {
            let bytes = entry.to_le_bytes().into_iter().take((entry >> 56) as usize);
            to[out..]
                .iter_mut()
                .zip(bytes)
                .for_each(|(to, byte)| *to = byte);
            out = (out + (entry >> 56) as usize).min(to.len());
        }
    }
    // What was written past the last string.
    let over = to.len().min(out + 8);
    to[out..over].fill(0);
    Some(out)
}

/// Copies `length` bytes forward from `from` to `out`, as many as fit, and
/// gives where they end. The two may touch or overlap by all but one byte.
#[inline(always)]
fn copy(to: &mut [u8], from: usize, out: usize, length: usize) -> usize {
    if out - from >= 8 && out + length + 8 <= to.len() {
        let mut done = 0;
        while done < length {
            let eight: [u8; 8] = to[from + done..][..8].try_into().expect("eight bytes");
            to[out + done..][..8].copy_from_slice(&eight);
            done += 8;
        }
        return out + length;
    }
    let end = (out + length).min(to.len());
    for i in 0..end - out {
        to[out + i] = to[from + i];
    }
    end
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

    /// As in the last strip of a picture, which may hold rows below its end.
    #[test]
    fn what_there_is_no_room_for_is_left_out() {
        let photo = (0..6000u32).map(|i| ((i * i) >> 9) as u8 & 7);
        let page = (0..6000u32).map(|i| if i % 1900 < 1500 { 255 } else { (i / 5) as u8 });
        // Here a string made of the last two is asked for right after them.
        let weave = (0..6000u32).map(|i| (i % 7 * i % 3) as u8);
        for data in [
            vec![5; 6000],
            page.collect(),
            photo.collect(),
            weave.collect(),
        ] {
            let packed = Encoder::with_tiff_size_switch(BitOrder::Msb, 8)
                .encode(&data)
                .unwrap();
            for room in 0..data.len() {
                let mut out = vec![0; room];
                assert_eq!(decode(&packed, &mut out), Some(room));
                assert!(out == data[..room], "{room}");
            }
        }
    }

    #[test]
    fn a_table_that_is_never_cleared_stays_as_it_is_once_full() {
        // Single bytes, and in between the strings those have made.
        let (mut packed, mut bits, mut held) = (Vec::new(), 0u64, 0);
        let mut put = |code: usize, width: u32| {
            bits = bits << width | code as u64;
            held += width;
            while held >= 8 {
                held -= 8;
                packed.push((bits >> held) as u8);
            }
        };
        put(CLEAR, 9);
        let (mut next, mut width) = (END + 1, 9);
        let mut strings: Vec<Vec<u8>> = (0..=255).map(|byte| vec![byte]).collect();
        strings.extend([Vec::new(), Vec::new()]);
        let (mut want, mut last) = (Vec::new(), Vec::new());
        for i in 0..20_000usize {
            // Strings that are only being made, each longer than the last,
            // then the newest, any, and a byte.
            let code = match i % 64 {
                1..40 if next < 4096 => next,
                40..46 if next > END + 1 => next - 1,
                46..56 if next > END + 1 => END + 1 + i * 31 % (next - END - 1),
                _ => i * 7 % 256,
            };
            put(code, width);
            let string = strings.get(code).cloned().unwrap_or_else(|| {
                let mut string: Vec<u8> = last.clone();
                string.push(last[0]);
                string
            });
            want.extend(&string);
            if i > 0 && next < 4096 {
                last.push(string[0]);
                strings.push(last);
                next += 1;
                if next >= (1 << width) - 1 && width < 12 {
                    width += 1;
                }
            }
            last = string;
        }
        put(END, width);
        put(0, 7);
        assert!(strings.iter().any(|string| string.len() > 30));
        let mut out = vec![0; want.len()];
        assert_eq!(decode(&packed, &mut out), Some(want.len()));
        assert!(out == want);
    }

    #[test]
    fn nonsense_ends_without_harm() {
        let photo: Vec<u8> = (0..5000u32).map(|i| ((i * i) >> 9) as u8 & 7).collect();
        for data in [vec![5; 5000], photo] {
            let packed = Encoder::with_tiff_size_switch(BitOrder::Msb, 8)
                .encode(&data)
                .unwrap();
            for i in 0..packed.len() {
                for change in [0x5a, 0x01, 0x80, 0xff] {
                    let mut broken = packed.clone();
                    broken[i] ^= change;
                    let mut out = vec![0; 5000];
                    let n = decode(&broken, &mut out);
                    // Codes are looked up from two bytes on.
                    let before = i.saturating_sub(2) / 2;
                    assert!(before == 0 || n.is_some_and(|n| n >= before));
                    assert!(out[..before] == data[..before], "{i} {change}");
                    // What is whole comes out, and nothing after it.
                    let mut out = vec![9; 5000];
                    let n = decode(&packed[..i], &mut out).unwrap();
                    assert!(out[..n] == data[..n]);
                }
            }
        }
    }
}
