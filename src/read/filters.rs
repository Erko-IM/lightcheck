//! The filters a PNG's rows went through, each made to leave smaller numbers.

use rayon::prelude::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};

/// Rows that a core takes at a time, and bytes across that it is done with in
/// all of them before it goes on.
const ROWS: usize = 24;
const ACROSS: usize = 3 << 10;

/// Rows with their filters in front, back to what they were.
///
/// A row may need the one above, but only as far as it has come itself. So
/// each core takes the next few rows and follows the one that has those above,
/// a little behind it.
pub fn undo(data: &mut [u8], row: usize, pixel: usize) {
    let mut bands = Vec::new();
    let mut before: Option<Receiver<Vec<u8>>> = None;
    let mut rest = data;
    while !rest.is_empty() {
        // A row that starts anew is best: it needs nobody.
        let most = rest.len() / row;
        let anew = (ROWS..(ROWS * 3).min(most)).find(|y| rest[y * row] < 2);
        let (rows, after) = rest.split_at_mut(anew.unwrap_or(ROWS.min(most)) * row);
        rest = after;
        let (done, next) = channel();
        bands.push(Mutex::new(Some((rows, before.replace(next), done))));
    }
    let next = AtomicUsize::new(0);
    let work = || {
        // One that is started has all those before it started too, and each of
        // them on a thread that does nothing else until it is done.
        while let Some(band) = bands.get(next.fetch_add(1, Relaxed)) {
            let Some((rows, above, below)) = band.lock().ok().and_then(|mut band| band.take())
            else {
                return;
            };
            match pixel {
                1 => follow::<1>(rows, row, above, &below),
                2 => follow::<2>(rows, row, above, &below),
                3 => follow::<3>(rows, row, above, &below),
                4 => follow::<4>(rows, row, above, &below),
                6 => follow::<6>(rows, row, above, &below),
                _ => follow::<8>(rows, row, above, &below),
            }
        }
    };
    let hands = rayon::current_num_threads().min(bands.len());
    (0..hands)
        .into_par_iter()
        .with_max_len(1)
        .for_each(|_| work());
}

fn follow<const N: usize>(
    rows: &mut [u8],
    row: usize,
    above: Option<Receiver<Vec<u8>>>,
    below: &Sender<Vec<u8>>,
) {
    let across = ACROSS / N * N;
    let wide = row - 1;
    let filters: Vec<u8> = rows.iter().step_by(row).copied().collect();
    // What starts anew needs nobody.
    let above = above.filter(|_| filters[0] > 1);
    // The last pixel of the part before, of the row above and of each here.
    let mut corner = [0u8; N];
    let mut last = vec![[0u8; N]; filters.len()];
    let nothing = vec![0u8; across];
    for start in (0..wide).step_by(across) {
        let end = (start + across).min(wide);
        let mut got = Vec::new();
        if let Some(above) = &above {
            got = wait(above);
        }
        let mut up: &[u8] = if got.is_empty() {
            &nothing[..end - start]
        } else {
            &got
        };
        let mut upper = corner;
        if let Some(c) = up.last_chunk::<N>() {
            corner = *c;
        }
        for ((line, &filter), last) in rows.chunks_exact_mut(row).zip(&filters).zip(&mut last) {
            let line = &mut line[1 + start..1 + end];
            part::<N>(filter, line, up, *last, upper);
            upper = *last;
            if let Some(c) = line.last_chunk::<N>() {
                *last = *c;
            }
            up = line;
        }
        let _ = below.send(up.to_vec());
    }
}

fn wait(above: &Receiver<Vec<u8>>) -> Vec<u8> {
    for i in 0..2000 {
        if let Ok(part) = above.try_recv() {
            return part;
        }
        if i % 64 == 63 {
            std::thread::yield_now();
        } else {
            std::hint::spin_loop();
        }
    }
    above.recv().unwrap_or_default()
}

/// Part of a row, with the last pixel before it and the one above that.
fn part<const N: usize>(filter: u8, line: &mut [u8], above: &[u8], left: [u8; N], corner: [u8; N]) {
    match filter {
        1 | 3 | 4 if N == 1 => bytes(filter, line, above, left[0], corner[0]),
        1 => each::<N, Eight>(line, above, left, corner, |p, left, _, _| p.plus(left)),
        2 => line
            .iter_mut()
            .zip(above)
            .for_each(|(p, up)| *p = p.wrapping_add(*up)),
        3 => each::<N, Eight>(line, above, left, corner, |p, left, up, _| {
            p.plus(left.middle(up))
        }),
        4 => each::<N, Wide>(line, above, left, corner, |p, left, up, corner| {
            p.plus(nearest(left, up, corner))
        }),
        _ => {}
    }
}

/// The same where a pixel is one byte, with nothing to do at once.
fn bytes(filter: u8, line: &mut [u8], above: &[u8], mut left: u8, corner: u8) {
    let mut corner = i16::from(corner);
    match filter {
        1 => {
            for p in line {
                left = left.wrapping_add(*p);
                *p = left;
            }
        }
        3 => {
            for (p, &up) in line.iter_mut().zip(above) {
                left = p.wrapping_add(((u16::from(left) + u16::from(up)) / 2) as u8);
                *p = left;
            }
        }
        _ => {
            for (p, &up) in line.iter_mut().zip(above) {
                let (a, b) = (i16::from(left), i16::from(up));
                let turn = corner * 3 - (a + b);
                let (low, high) = (a.min(b), a.max(b));
                let near = if high <= turn { low } else { corner };
                let near = if turn <= low { high } else { near };
                left = p.wrapping_add(near as u8);
                *p = left;
                corner = b;
            }
        }
    }
}

/// Eight samples, as many as any pixel has or more, which the processor takes
/// on at once.
trait Samples: Copy {
    fn get(from: &[u8; 8]) -> Self;
    fn put(self, to: &mut [u8; 8]);
    /// The first four of them.
    fn put_half(self, to: &mut [u8; 4]);
    /// Each a byte, and what goes past that is gone.
    fn plus(self, other: Self) -> Self;
}

/// Whichever of the three comes nearest to left + up - corner, said without a
/// branch.
#[inline(always)]
fn nearest(left: Wide, up: Wide, corner: Wide) -> Wide {
    let turn = corner.thrice_less(up).less(left);
    let (low, high) = (left.min(up), left.max(up));
    let near = high.up_to(turn).pick(low, corner);
    turn.up_to(low).pick(high, near)
}

/// Goes from pixel to pixel. Eight bytes are read and written each time, of
/// which the pixel is the first few: the next is read before this one is
/// written, and so is right again once it is written itself. The one after it
/// has to be left as it is, so a pixel is two bytes at least.
#[inline(always)]
fn each<const N: usize, V: Samples>(
    line: &mut [u8],
    above: &[u8],
    left: [u8; N],
    corner: [u8; N],
    what: impl Fn(V, V, V, V) -> V,
) {
    let wide = |pixel: &[u8]| {
        let mut all = [0; 8];
        all[..N].copy_from_slice(&pixel[..N]);
        V::get(&all)
    };
    let (mut left, mut corner) = (wide(&left), wide(&corner));
    let mut at = 0;
    let whole = line.len().min(above.len());
    if let Some(first) = line.first_chunk::<8>()
        && whole >= 16
    {
        let mut next = V::get(first);
        while let (Some(two), Some(up)) = (line.get_mut(at..at + 16), above.get(at..at + 8)) {
            let p = next;
            next = V::get(two[N..N + 8].first_chunk().expect("eight"));
            let up = V::get(up.first_chunk().expect("eight"));
            left = what(p, left, up, corner);
            corner = up;
            // Of a small pixel only four, for the sake of the one after the
            // next.
            if N > 4 {
                left.put(two.first_chunk_mut().expect("eight"));
            } else {
                left.put_half(two.first_chunk_mut().expect("four"));
            }
            at += N;
        }
        // What was written past the last pixel.
        next.put(line[at..at + 8].first_chunk_mut().expect("eight"));
    }
    while at + N <= whole {
        let up = wide(&above[at..]);
        left = what(wide(&line[at..]), left, up, corner);
        corner = up;
        let mut all = [0; 8];
        left.put(&mut all);
        line[at..at + N].copy_from_slice(&all[..N]);
        at += N;
    }
}

use vector::{Eight, Wide};

// SAFETY, in both: numbers in and numbers out, or as many bytes as the
// reference is for, and every processor of its kind has these.
#[cfg(target_arch = "aarch64")]
mod vector {
    use super::Samples;
    use std::arch::aarch64::*;

    /// The lower half counts. Half a vector would be handed on as a whole
    /// number, which takes far longer than what is done with it.
    #[derive(Clone, Copy)]
    pub struct Eight(uint8x16_t);

    impl Samples for Eight {
        #[inline(always)]
        fn get(from: &[u8; 8]) -> Eight {
            unsafe { Eight(vcombine_u8(vld1_u8(from.as_ptr()), vdup_n_u8(0))) }
        }
        #[inline(always)]
        fn put(self, to: &mut [u8; 8]) {
            unsafe { vst1_u8(to.as_mut_ptr(), vget_low_u8(self.0)) }
        }
        #[inline(always)]
        fn put_half(self, to: &mut [u8; 4]) {
            unsafe { vst1q_lane_u32::<0>(to.as_mut_ptr().cast(), vreinterpretq_u32_u8(self.0)) }
        }
        #[inline(always)]
        fn plus(self, other: Eight) -> Eight {
            unsafe { Eight(vaddq_u8(self.0, other.0)) }
        }
    }

    impl Eight {
        /// Halfway to another, rounded down.
        #[inline(always)]
        pub fn middle(self, other: Eight) -> Eight {
            unsafe { Eight(vhaddq_u8(self.0, other.0)) }
        }
    }

    /// Each with room for more than a byte.
    #[derive(Clone, Copy)]
    pub struct Wide(int16x8_t);

    impl Samples for Wide {
        #[inline(always)]
        fn get(from: &[u8; 8]) -> Wide {
            unsafe { Wide(vreinterpretq_s16_u16(vmovl_u8(vld1_u8(from.as_ptr())))) }
        }
        #[inline(always)]
        fn put(self, to: &mut [u8; 8]) {
            unsafe { vst1_u8(to.as_mut_ptr(), vmovn_u16(vreinterpretq_u16_s16(self.0))) }
        }
        #[inline(always)]
        fn put_half(self, to: &mut [u8; 4]) {
            unsafe {
                let all = vreinterpretq_u8_s16(self.0);
                vst1q_lane_u32::<0>(
                    to.as_mut_ptr().cast(),
                    vreinterpretq_u32_u8(vuzp1q_u8(all, all)),
                );
            }
        }
        #[inline(always)]
        fn plus(self, other: Wide) -> Wide {
            unsafe {
                Wide(vreinterpretq_s16_u8(vaddq_u8(
                    vreinterpretq_u8_s16(self.0),
                    vreinterpretq_u8_s16(other.0),
                )))
            }
        }
    }

    impl Wide {
        #[inline(always)]
        pub fn thrice_less(self, other: Wide) -> Wide {
            unsafe { Wide(vsubq_s16(vmulq_n_s16(self.0, 3), other.0)) }
        }
        #[inline(always)]
        pub fn less(self, other: Wide) -> Wide {
            unsafe { Wide(vqsubq_s16(self.0, other.0)) }
        }
        #[inline(always)]
        pub fn min(self, other: Wide) -> Wide {
            unsafe { Wide(vminq_s16(self.0, other.0)) }
        }
        #[inline(always)]
        pub fn max(self, other: Wide) -> Wide {
            unsafe { Wide(vmaxq_s16(self.0, other.0)) }
        }
        /// All ones where it is no more than the other.
        #[inline(always)]
        pub fn up_to(self, other: Wide) -> Wide {
            unsafe { Wide(vreinterpretq_s16_u16(vcleq_s16(self.0, other.0))) }
        }
        #[inline(always)]
        pub fn pick(self, yes: Wide, no: Wide) -> Wide {
            unsafe { Wide(vbslq_s16(vreinterpretq_u16_s16(self.0), yes.0, no.0)) }
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod vector {
    use super::Samples;
    use std::arch::x86_64::*;

    #[derive(Clone, Copy)]
    pub struct Eight(__m128i);

    impl Samples for Eight {
        #[inline(always)]
        fn get(from: &[u8; 8]) -> Eight {
            unsafe { Eight(_mm_loadl_epi64(from.as_ptr().cast())) }
        }
        #[inline(always)]
        fn put(self, to: &mut [u8; 8]) {
            unsafe { _mm_storel_epi64(to.as_mut_ptr().cast(), self.0) }
        }
        #[inline(always)]
        fn put_half(self, to: &mut [u8; 4]) {
            *to = unsafe { _mm_cvtsi128_si32(self.0) }.to_le_bytes();
        }
        #[inline(always)]
        fn plus(self, other: Eight) -> Eight {
            unsafe { Eight(_mm_add_epi8(self.0, other.0)) }
        }
    }

    impl Eight {
        /// Halfway to another, rounded down.
        #[inline(always)]
        pub fn middle(self, other: Eight) -> Eight {
            unsafe {
                let odd = _mm_and_si128(_mm_xor_si128(self.0, other.0), _mm_set1_epi8(1));
                Eight(_mm_sub_epi8(_mm_avg_epu8(self.0, other.0), odd))
            }
        }
    }

    /// Each with room for more than a byte.
    #[derive(Clone, Copy)]
    pub struct Wide(__m128i);

    impl Samples for Wide {
        #[inline(always)]
        fn get(from: &[u8; 8]) -> Wide {
            unsafe {
                Wide(_mm_unpacklo_epi8(
                    _mm_loadl_epi64(from.as_ptr().cast()),
                    _mm_setzero_si128(),
                ))
            }
        }
        #[inline(always)]
        fn put(self, to: &mut [u8; 8]) {
            unsafe { _mm_storel_epi64(to.as_mut_ptr().cast(), _mm_packus_epi16(self.0, self.0)) }
        }
        #[inline(always)]
        fn put_half(self, to: &mut [u8; 4]) {
            *to = unsafe { _mm_cvtsi128_si32(_mm_packus_epi16(self.0, self.0)) }.to_le_bytes();
        }
        #[inline(always)]
        fn plus(self, other: Wide) -> Wide {
            unsafe { Wide(_mm_add_epi8(self.0, other.0)) }
        }
    }

    impl Wide {
        #[inline(always)]
        pub fn thrice_less(self, other: Wide) -> Wide {
            unsafe {
                Wide(_mm_sub_epi16(
                    _mm_add_epi16(self.0, _mm_add_epi16(self.0, self.0)),
                    other.0,
                ))
            }
        }
        #[inline(always)]
        pub fn less(self, other: Wide) -> Wide {
            unsafe { Wide(_mm_subs_epi16(self.0, other.0)) }
        }
        #[inline(always)]
        pub fn min(self, other: Wide) -> Wide {
            unsafe { Wide(_mm_min_epi16(self.0, other.0)) }
        }
        #[inline(always)]
        pub fn max(self, other: Wide) -> Wide {
            unsafe { Wide(_mm_max_epi16(self.0, other.0)) }
        }
        /// All ones where it is no more than the other.
        #[inline(always)]
        pub fn up_to(self, other: Wide) -> Wide {
            unsafe {
                Wide(_mm_xor_si128(
                    _mm_cmpgt_epi16(self.0, other.0),
                    _mm_set1_epi16(-1),
                ))
            }
        }
        #[inline(always)]
        pub fn pick(self, yes: Wide, no: Wide) -> Wide {
            unsafe {
                Wide(_mm_or_si128(
                    _mm_and_si128(self.0, yes.0),
                    _mm_andnot_si128(self.0, no.0),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the standard says it, a byte at a time.
    fn plainly(data: &mut [u8], row: usize, pixel: usize) {
        for y in 0..data.len() / row {
            let filter = data[y * row];
            for x in 1..row {
                let at = |x: Option<usize>, y: Option<usize>| match (x, y) {
                    (Some(x), Some(y)) if x > 0 => i32::from(data[y * row + x]),
                    _ => 0,
                };
                let (left, up) = (x.checked_sub(pixel), y.checked_sub(1));
                let (a, b, c) = (at(left, Some(y)), at(Some(x), up), at(left, up));
                let more = match filter {
                    1 => a,
                    2 => b,
                    3 => (a + b) / 2,
                    4 => {
                        let near = |v: i32| (a + b - c - v).abs();
                        let first = if near(a) <= near(b) { a } else { b };
                        if near(first) <= near(c) { first } else { c }
                    }
                    _ => 0,
                };
                data[y * row + x] = data[y * row + x].wrapping_add(more as u8);
            }
        }
    }

    #[test]
    fn it_is_what_the_standard_says() {
        let mut seed = 1u64;
        let mut noise = move || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 56) as u8
        };
        for pixel in [1, 2, 3, 4, 6, 8] {
            for wide in [1, 2, 3, 5, 9, 31, 700, 3100, 7001] {
                for rows in [1, 2, 23, 24, 25, 130] {
                    // With rows that start anew, without, and one filter only.
                    for filters in [&[0, 1, 2, 3, 4][..], &[2, 3, 4], &[3], &[4]] {
                        let row = 1 + wide * pixel;
                        let mut data: Vec<u8> = (0..rows * row).map(|_| noise()).collect();
                        for line in data.chunks_exact_mut(row) {
                            line[0] = filters[usize::from(line[0]) % filters.len()];
                        }
                        let mut want = data.clone();
                        plainly(&mut want, row, pixel);
                        undo(&mut data, row, pixel);
                        assert!(data == want, "{pixel} {wide} {rows} {filters:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_nearest_neighbour_is_the_one_the_standard_means() {
        // Every left, above and corner there can be: the row above has the
        // last two, and the filter before gives the first.
        for corner in 0..=255u8 {
            let mut data = vec![0];
            data.extend((0..=255u8).flat_map(|up| [corner, up]));
            data.push(4);
            data.extend((0..=255u8).flat_map(|up| [up.wrapping_mul(37), corner ^ up]));
            let mut want = data.clone();
            plainly(&mut want, 513, 1);
            undo(&mut data, 513, 1);
            assert!(data == want, "{corner}");
        }
    }
}
