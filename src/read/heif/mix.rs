//! Brightness and two colours to red, green and blue in whole numbers, eight
//! pixels at a time.
//!
//! A colour that pixels share is spread over them in whole sixteenths, so
//! nothing is lost that way. The factors of the matrix are rounded, which
//! moves a result by an eighth of a step at most.

use super::planes::{Form, Mix, beside};

/// What samples are multiplied by, and the factors, for a product to have so
/// many bits below one. Ten bits and those of a factor below four then fit into
/// sixteen each, and the sums into 32.
const FINE: i16 = 32;
const FACTOR: f32 = 8192.0;
const BELOW: i32 = 5 + 13;

/// A matrix for samples of ten bits at most.
#[derive(Clone, Copy)]
pub struct Whole {
    zero: [i16; 3],
    rows: [[i16; 3]; 3],
    top: i16,
    /// How many pixels of a row share a colour, and how much the first of them
    /// has of the colour before theirs, and the second of the one after, in
    /// fourths.
    shared: usize,
    sides: [i16; 2],
}

/// Parts of one, none smaller than a fourth, as fourths.
pub fn fourths(part: f32) -> i16 {
    (part * 4.0) as i16
}

impl Whole {
    /// `None` where samples are too large for this.
    pub fn new(mix: &Mix, form: &Form) -> Option<Whole> {
        let Mix { zero, rows } = mix;
        let bits = form.bits;
        let most = f32::from(i16::MAX) / FACTOR;
        let fits = bits.iter().all(|&bits| bits <= 10)
            && rows.iter().flatten().all(|factor| factor.abs() < most);
        fits.then(|| Whole {
            zero: zero.map(|v| v as i16),
            rows: rows.map(|row| row.map(|v| (v * FACTOR).round() as i16)),
            top: (1 << bits[0].max(bits[1])) - 1,
            shared: form.shared[0],
            sides: beside(form.first[0]).map(fourths),
        })
    }

    /// A row of pixels, given their colours as `spread` leaves them. Of a pixel
    /// with a fourth sample that one is lost.
    pub fn row<const B: usize, const C: usize>(
        &self,
        light: &[[u8; B]],
        [blue, red]: [&[i16]; 2],
        out: &mut [[[u8; B]; C]],
    ) {
        let (lights, last_light) = light.as_chunks::<8>();
        let (blues, last_blue) = blue.as_chunks::<8>();
        let (reds, last_red) = red.as_chunks::<8>();
        let (outs, last) = out.as_chunks_mut::<8>();
        for ((out, light), (blue, red)) in outs.iter_mut().zip(lights).zip(blues.iter().zip(reds)) {
            vector::mixed(light, blue, red, self, out);
        }
        // Those that are left, with something after them.
        if !last.is_empty() {
            let (mut light, mut blue, mut red) = ([[0; B]; 8], [0; 8], [0; 8]);
            light[..last_light.len()].copy_from_slice(last_light);
            blue[..last_blue.len()].copy_from_slice(last_blue);
            red[..last_red.len()].copy_from_slice(last_red);
            let mut all = [[[0; B]; C]; 8];
            vector::mixed(&light, &blue, &red, self, &mut all);
            last.copy_from_slice(&all[..last.len()]);
        }
    }

    /// A row of a colour, the first or the second, for `row`, with so many
    /// fourths of the one above or below it mixed in.
    pub fn spread<const B: usize>(
        &self,
        color: usize,
        [here, other]: [&[[u8; B]]; 2],
        part: i16,
        line: &mut Vec<i16>,
        out: &mut [i16],
    ) {
        let zero = self.zero[color];
        line.clear();
        // Beyond the first and the last there are only themselves.
        let mix = |(a, b): (&[u8; B], &[u8; B])| {
            (sample(*a) - zero) * (4 - part) + (sample(*b) - zero) * part
        };
        line.extend(here.iter().zip(other).take(1).map(mix));
        line.extend(here.iter().zip(other).map(mix));
        line.extend_from_within(line.len().saturating_sub(1)..);
        let [before, own, after] = [0, 1, 2].map(|i| line.get(i..).unwrap_or_default());
        if self.shared == 1 {
            for (out, own) in out.iter_mut().zip(own) {
                *out = *own * (FINE / 4);
            }
            return;
        }
        let mix = |own: i16, side: i16, part: i16| (own * (4 - part) + side * part) * (FINE / 16);
        let (pairs, last) = out.as_chunks_mut::<2>();
        for ((pair, own), (before, after)) in
            pairs.iter_mut().zip(own).zip(before.iter().zip(after))
        {
            *pair = [
                mix(*own, *before, self.sides[0]),
                mix(*own, *after, self.sides[1]),
            ];
        }
        if let ([last], Some([before, own, ..])) = (last, line.get(line.len().saturating_sub(3)..))
        {
            *last = mix(*own, *before, self.sides[0]);
        }
    }
}

#[inline(always)]
fn sample<const B: usize>(bytes: [u8; B]) -> i16 {
    let high = if B > 1 { bytes[1] } else { 0 };
    i16::from_le_bytes([bytes[0], high])
}

// SAFETY, in both: numbers in and numbers out, or as many bytes as the
// reference is for, and every processor of its kind has these.
#[cfg(target_arch = "aarch64")]
mod vector {
    use super::{BELOW, Whole};
    use std::arch::aarch64::*;

    /// One colour of eight pixels.
    #[inline(always)]
    fn color(y: int16x8_t, b: int16x8_t, r: int16x8_t, by: [i16; 3], top: i16) -> uint16x8_t {
        const REST: i32 = BELOW - 16;
        unsafe {
            let low = vmull_n_s16(vget_low_s16(y), by[0]);
            let low = vmlal_n_s16(low, vget_low_s16(b), by[1]);
            let low = vmlal_n_s16(low, vget_low_s16(r), by[2]);
            let high = vmull_high_n_s16(y, by[0]);
            let high = vmlal_high_n_s16(high, b, by[1]);
            let high = vmlal_high_n_s16(high, r, by[2]);
            let all = vshrn_high_n_s32::<16>(vshrn_n_s32::<16>(low), high);
            let all = vmaxq_s16(vrshrq_n_s16::<REST>(all), vdupq_n_s16(0));
            vreinterpretq_u16_s16(vminq_s16(all, vdupq_n_s16(top)))
        }
    }

    #[inline(always)]
    pub fn mixed<const B: usize, const C: usize>(
        light: &[[u8; B]; 8],
        blue: &[i16; 8],
        red: &[i16; 8],
        by: &Whole,
        out: &mut [[[u8; B]; C]; 8],
    ) {
        unsafe {
            let light = light.as_ptr().cast::<u8>();
            let light = match B {
                1 => vmovl_u8(vld1_u8(light)),
                _ => vld1q_u16(light.cast()),
            };
            let y = vsubq_s16(vreinterpretq_s16_u16(light), vdupq_n_s16(by.zero[0]));
            let y = vshlq_n_s16::<5>(y);
            let b = vld1q_s16(blue.as_ptr());
            let r = vld1q_s16(red.as_ptr());
            let red = color(y, b, r, by.rows[0], by.top);
            let green = color(y, b, r, by.rows[1], by.top);
            let blue = color(y, b, r, by.rows[2], by.top);
            let to = out.as_mut_ptr().cast::<u8>();
            match (B, C) {
                (1, 3) => {
                    let all = uint8x8x3_t(vmovn_u16(red), vmovn_u16(green), vmovn_u16(blue));
                    vst3_u8(to, all);
                }
                (1, 4) => {
                    let blue = vmovn_u16(blue);
                    let all = uint8x8x4_t(vmovn_u16(red), vmovn_u16(green), blue, blue);
                    vst4_u8(to, all);
                }
                (2, 3) => vst3q_u16(to.cast(), uint16x8x3_t(red, green, blue)),
                (2, 4) => vst4q_u16(to.cast(), uint16x8x4_t(red, green, blue, blue)),
                _ => unreachable!("one byte or two, and three samples or four"),
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod vector {
    use super::{BELOW, Whole};
    use std::arch::x86_64::*;

    /// Half of what is cut off, as the product of these.
    const HALF: [i16; 2] = [1 << 4, 1 << (BELOW - 5)];

    #[inline(always)]
    fn pair(a: i16, b: i16) -> __m128i {
        unsafe { _mm_set1_epi32(i32::from(a) & 0xffff | i32::from(b) << 16) }
    }

    /// One colour of eight pixels.
    #[inline(always)]
    fn color(y: __m128i, b: __m128i, r: __m128i, by: [i16; 3], top: i16) -> __m128i {
        unsafe {
            let (first, second) = (pair(by[0], by[1]), pair(by[2], HALF[1]));
            let half = _mm_set1_epi16(HALF[0]);
            let low = _mm_add_epi32(
                _mm_madd_epi16(_mm_unpacklo_epi16(y, b), first),
                _mm_madd_epi16(_mm_unpacklo_epi16(r, half), second),
            );
            let high = _mm_add_epi32(
                _mm_madd_epi16(_mm_unpackhi_epi16(y, b), first),
                _mm_madd_epi16(_mm_unpackhi_epi16(r, half), second),
            );
            let all = _mm_packs_epi32(_mm_srai_epi32::<BELOW>(low), _mm_srai_epi32::<BELOW>(high));
            _mm_min_epi16(_mm_max_epi16(all, _mm_setzero_si128()), _mm_set1_epi16(top))
        }
    }

    #[inline(always)]
    pub fn mixed<const B: usize, const C: usize>(
        light: &[[u8; B]; 8],
        blue: &[i16; 8],
        red: &[i16; 8],
        by: &Whole,
        out: &mut [[[u8; B]; C]; 8],
    ) {
        // Each pixel as one number of four samples.
        let mut all = [[0u16; 8]; 4];
        unsafe {
            let light = light.as_ptr();
            let light = match B {
                1 => _mm_unpacklo_epi8(_mm_loadl_epi64(light.cast()), _mm_setzero_si128()),
                _ => _mm_loadu_si128(light.cast()),
            };
            let y = _mm_slli_epi16::<5>(_mm_sub_epi16(light, _mm_set1_epi16(by.zero[0])));
            let b = _mm_loadu_si128(blue.as_ptr().cast());
            let r = _mm_loadu_si128(red.as_ptr().cast());
            let red = color(y, b, r, by.rows[0], by.top);
            let green = color(y, b, r, by.rows[1], by.top);
            let blue = color(y, b, r, by.rows[2], by.top);
            let nothing = _mm_setzero_si128();
            let (first, second) = (
                _mm_unpacklo_epi16(red, green),
                _mm_unpacklo_epi16(blue, nothing),
            );
            let (third, fourth) = (
                _mm_unpackhi_epi16(red, green),
                _mm_unpackhi_epi16(blue, nothing),
            );
            _mm_storeu_si128(
                all[0].as_mut_ptr().cast(),
                _mm_unpacklo_epi32(first, second),
            );
            _mm_storeu_si128(
                all[1].as_mut_ptr().cast(),
                _mm_unpackhi_epi32(first, second),
            );
            _mm_storeu_si128(
                all[2].as_mut_ptr().cast(),
                _mm_unpacklo_epi32(third, fourth),
            );
            _mm_storeu_si128(
                all[3].as_mut_ptr().cast(),
                _mm_unpackhi_epi32(third, fourth),
            );
        }
        let pixels = all.as_flattened().as_chunks::<4>().0;
        for (out, pixel) in out.iter_mut().zip(pixels) {
            for (out, v) in out.iter_mut().zip(pixel) {
                out.copy_from_slice(&v.to_le_bytes()[..B]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_numbers_give_what_fractions_do() {
        let mut seed = 1u32;
        let mut noise = move |bits: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> (32 - bits)) as u16
        };
        for bits in [8, 9, 10] {
            for (matrix, full) in [(1, false), (6, true), (9, false), (9, true), (0, true)] {
                let form = Form {
                    gray: false,
                    bits: [bits; 2],
                    shared: [1; 2],
                    first: [true; 2],
                    matrix,
                    full,
                };
                let mix = Mix::new(&form).unwrap();
                let whole = Whole::new(&mix, &form).unwrap();
                let samples = |mut from: Vec<u16>| {
                    // The least and the most there is, too.
                    from.extend([0, (1 << bits) - 1, 0, (1 << bits) - 1, 1 << (bits - 1)]);
                    from.into_iter().map(u16::to_le_bytes).collect::<Vec<_>>()
                };
                let mut plane = || samples((0..3000).map(|_| noise(bits)).collect());
                let (light, blue, red) = (plane(), plane(), plane());
                let count = light.len();
                let mut colors = [vec![0; count], vec![0; count]];
                let mut line = Vec::new();
                for (i, from) in [&blue, &red].into_iter().enumerate() {
                    whole.spread(i + 1, [from, from], 1, &mut line, &mut colors[i]);
                }
                let mut out = vec![[[0u8; 2]; 3]; count];
                whole.row(&light, [&colors[0], &colors[1]], &mut out);
                let mut off = 0;
                for i in 0..count {
                    let v = [light[i], blue[i], red[i]].map(|v| f32::from(u16::from_le_bytes(v)));
                    for (got, m) in out[i].iter().zip(&mix.rows) {
                        let all: f32 = (0..3).map(|c| m[c] * (v[c] - mix.zero[c])).sum();
                        let want = all.clamp(0.0, (1 << bits) as f32 - 1.0);
                        let got = f32::from(u16::from_le_bytes(*got));
                        assert!(
                            (got - want).abs() < 0.626,
                            "{bits} {matrix} {full} {v:?}: {got} {want}"
                        );
                        off += usize::from(got != want.round());
                    }
                }
                assert!(off < count * 3 / 40, "{bits} {matrix} {full}: {off}");
            }
        }
    }
}
