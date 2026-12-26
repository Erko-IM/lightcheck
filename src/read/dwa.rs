//! DWA, the packing of OpenEXR's that loses detail, as JPEG does: squares of
//! eight pixels as waves, kept as half floats. Which channels that is done to
//! goes by their names; alpha is kept as it was, in runs.

use super::bytes::Bytes;
use super::exr::{Kind, Plane, add_up, runs};
use super::{inflate, piz};
use half::f16;
use std::sync::LazyLock;

/// How a channel is packed.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Whole,
    /// As waves, and if it is red, green or blue, which.
    Waves(Option<usize>),
    Runs,
}

/// Unpacks `planes`, which lie one after the other in `out`.
pub fn unpack(data: &[u8], planes: &[Plane], out: &mut [u16]) -> Option<()> {
    let mut data = Bytes(data);
    let mut sizes = [0usize; 11];
    // No list in it is longer than this.
    let side = |size: usize| size.next_multiple_of(8);
    let most: usize = planes
        .iter()
        .map(|p| side(p.width) * side(p.height) * 8)
        .sum();
    for size in &mut sizes {
        *size = u64::from_le_bytes(data.array()?).try_into().ok()?;
        if *size > most.max(1 << 16) {
            return None;
        }
    }
    let [
        version,
        whole_size,
        whole,
        waves,
        flat,
        packed,
        packed_size,
        runs_size,
        ..,
    ] = sizes;
    let [.., waves_count, flat_count, waves_packing] = sizes;
    let ways = ways(version, &mut data, planes)?;

    let whole = inflated(data.take(whole)?, whole_size)?;
    let waves = data.take(waves)?;
    let mut steep = vec![0u16; waves_count];
    if waves_packing == 0 {
        piz::decode(waves, &mut steep)?;
    } else {
        let bytes = inflated(waves, waves_count * 2)?;
        for (out, &bytes) in steep.iter_mut().zip(bytes.as_chunks().0) {
            *out = u16::from_le_bytes(bytes);
        }
    }
    let mut steps = inflated(data.take(flat)?, flat_count * 2)?;
    let mut flat = vec![0u16; flat_count];
    add_up(&mut steps, bytemuck::cast_slice_mut(&mut flat));
    let packed = inflated(data.take(packed)?, packed_size)?;
    let mut kept = vec![0; runs_size];
    runs(&packed, &mut kept);

    let mut rest = out;
    let mut outs = Vec::new();
    for plane in planes {
        let (own, after) = rest.split_at_mut_checked(plane.size())?;
        outs.push(own);
        rest = after;
    }
    let (mut whole, mut kept) = (Bytes(&whole), Bytes(&kept));
    for ((plane, way), out) in planes.iter().zip(&ways).zip(&mut outs) {
        let count = plane.width * plane.height;
        match way {
            Way::Whole => {
                let raw = whole.take(out.len() * 2)?;
                bytemuck::cast_slice_mut(out).copy_from_slice(raw);
            }
            Way::Runs => {
                // All the lowest bytes, then all the next.
                let raw = kept.take(out.len() * 2)?;
                let words = plane.channel.kind.words();
                for (i, out) in out.iter_mut().enumerate() {
                    let (x, word) = (i / words, i % words);
                    let byte = |b: usize| raw[(word * 2 + b) * count + x];
                    *out = u16::from_le_bytes([byte(0), byte(1)]);
                }
            }
            Way::Waves(_) => {}
        }
    }

    // Red, green and blue of a layer were mixed, and come before all else.
    let mut waves = Waves {
        flat: &flat,
        steep: &steep,
    };
    let mut done = vec![false; planes.len()];
    for i in 0..planes.len() {
        let layer = |i: usize| planes[i].channel.name.rsplit_once('.').map(|name| name.0);
        let find = |color| {
            (0..planes.len()).rfind(|&c| layer(c) == layer(i) && ways[c] == Way::Waves(Some(color)))
        };
        let (Some(r), Some(g), Some(b)) = (find(0), find(1), find(2)) else {
            continue;
        };
        let size = |i: usize| (planes[i].width, planes[i].height);
        if done[r] || size(r) != size(g) || size(r) != size(b) {
            continue;
        }
        let colors = outs.get_disjoint_mut([r, g, b]).ok()?;
        waves.channels([r, g, b].map(|i| &planes[i]), colors)?;
        (done[r], done[g], done[b]) = (true, true, true);
    }
    for (i, plane) in planes.iter().enumerate() {
        if !done[i] && matches!(ways[i], Way::Waves(_)) {
            waves.channels([plane], [&mut outs[i]])?;
        }
    }
    Some(())
}

/// How each channel is packed, as the file says or the first version had it.
fn ways(version: usize, data: &mut Bytes, planes: &[Plane]) -> Option<Vec<Way>> {
    let name = |plane: &Plane| {
        let name = plane.channel.name;
        name.rsplit_once('.')
            .map_or(name, |name| name.1)
            .to_string()
    };
    if version < 2 {
        let way = |plane: &Plane| match (name(plane).to_lowercase().as_str(), plane.channel.kind) {
            ("a", _) => Way::Runs,
            (_, Kind::Whole) => Way::Whole,
            ("r" | "red", _) => Way::Waves(Some(0)),
            ("g" | "grn" | "green", _) => Way::Waves(Some(1)),
            ("b" | "blu" | "blue", _) => Way::Waves(Some(2)),
            ("y" | "by" | "ry", _) => Way::Waves(None),
            _ => Way::Whole,
        };
        return Some(planes.iter().map(way).collect());
    }
    let size = usize::from(u16::from_le_bytes(data.array()?));
    let mut rules = Bytes(data.take(size.checked_sub(2)?)?);
    let mut ways = vec![Way::Whole; planes.len()];
    while !rules.0.is_empty() {
        let end = rules.0.iter().position(|&b| b == 0)?;
        let suffix = std::str::from_utf8(rules.take(end)?).ok()?;
        let [_, how, kind] = rules.array()?;
        let way = match how >> 2 & 3 {
            0 => Way::Whole,
            1 => Way::Waves(usize::from(how >> 4).checked_sub(1)),
            _ => Way::Runs,
        };
        let kind = [Kind::Whole, Kind::Half, Kind::Float].get(usize::from(kind))?;
        for (plane, own) in planes.iter().zip(&mut ways) {
            let name = name(plane);
            let same = name == suffix || how & 1 == 1 && name.eq_ignore_ascii_case(suffix);
            if same && plane.channel.kind == *kind {
                *own = way;
            }
        }
    }
    // Whole numbers can't be waves.
    let wrong = |(plane, way): (&Plane, &Way)| {
        plane.channel.kind == Kind::Whole && matches!(way, Way::Waves(_))
    };
    (!planes.iter().zip(&ways).any(wrong)).then_some(ways)
}

fn inflated(data: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut out = vec![0; size];
    if size > 0 {
        inflate::small(data, &mut out).ok()?;
    }
    Some(out)
}

/// Where each number of a square goes: diagonal by diagonal.
const ORDER: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// What is left of the waves of all channels: the average of each square, and
/// everything else.
struct Waves<'a> {
    flat: &'a [u16],
    steep: &'a [u16],
}

impl Waves<'_> {
    /// One channel, or three that are brightness and two differences from it.
    fn channels<const N: usize>(
        &mut self,
        planes: [&Plane; N],
        mut outs: [&mut &mut [u16]; N],
    ) -> Option<()> {
        let (width, height) = (planes[0].width, planes[0].height);
        let across = width.div_ceil(8);
        let count = across * height.div_ceil(8);
        let (flat, rest) = self.flat.split_at_checked(count * N)?;
        self.flat = rest;
        let curve = N == 3 || !planes[0].channel.even;
        for i in 0..count {
            let mut squares = [[0f32; 64]; N];
            for (c, square) in squares.iter_mut().enumerate() {
                square[0] = f16::from_bits(flat[c * count + i]).to_f32();
                self.square(square)?;
            }
            if let [first, second, third] = &mut squares[..] {
                for ((a, b), c) in first.iter_mut().zip(second).zip(third) {
                    let (light, blue, red) = (*a, *b, *c);
                    *a = light + 1.5747 * red;
                    *b = light - 0.1873 * blue - 0.4682 * red;
                    *c = light + 1.8556 * blue;
                }
            }
            let (left, top) = (i % across * 8, i / across * 8);
            for ((square, plane), out) in squares.iter().zip(planes).zip(outs.iter_mut()) {
                let words = plane.channel.kind.words();
                for (y, row) in (top..height).zip(square.as_chunks::<8>().0) {
                    for (x, &value) in (left..width).zip(row) {
                        let mut value = f16::from_f32(value);
                        if curve {
                            value = LIGHT[usize::from(value.to_bits())];
                        }
                        let at = (y * width + x) * words;
                        if words == 1 {
                            out[at] = value.to_bits();
                        } else {
                            let bits = value.to_f32().to_bits();
                            (out[at], out[at + 1]) = (bits as u16, (bits >> 16) as u16);
                        }
                    }
                }
            }
        }
        Some(())
    }

    /// Fills a square that has its average in it already.
    fn square(&mut self, square: &mut [f32; 64]) -> Option<()> {
        let (mut at, mut plain) = (1, true);
        while at < 64 {
            let (&value, rest) = self.steep.split_first()?;
            self.steep = rest;
            match value.to_be_bytes() {
                [0xff, 0] => break,
                [0xff, zeros] => at += usize::from(zeros),
                _ => {
                    square[ORDER[at]] = f16::from_bits(value).to_f32();
                    (at, plain) = (at + 1, false);
                }
            }
        }
        if plain {
            *square = [square[0] / 8.0; 64];
        } else {
            for row in 0..8 {
                line(square, row * 8, 1);
            }
            for column in 0..8 {
                line(square, column, 8);
            }
        }
        Some(())
    }
}

/// Waves back to values, along one row or column.
fn line(square: &mut [f32; 64], start: usize, step: usize) {
    // Half the cosine of each sixteenth of a half turn.
    const C: [f32; 8] = [
        0.5,
        0.490_392_65,
        0.461_939_77,
        0.415_734_8,
        0.353_553_4,
        0.277_785_12,
        0.191_341_72,
        0.097_545_16,
    ];
    let v: [f32; 8] = std::array::from_fn(|i| square[start + i * step]);
    let (sum, difference) = (C[4] * (v[0] + v[4]), C[4] * (v[0] - v[4]));
    let (outer, inner) = (C[2] * v[2] + C[6] * v[6], C[6] * v[2] - C[2] * v[6]);
    let even = [
        sum + outer,
        difference + inner,
        difference - inner,
        sum - outer,
    ];
    let odd = [
        C[1] * v[1] + C[3] * v[3] + C[5] * v[5] + C[7] * v[7],
        C[3] * v[1] - C[7] * v[3] - C[1] * v[5] - C[5] * v[7],
        C[5] * v[1] - C[1] * v[3] + C[7] * v[5] + C[3] * v[7],
        C[7] * v[1] - C[5] * v[3] + C[3] * v[5] - C[1] * v[7],
    ];
    for i in 0..4 {
        square[start + i * step] = even[i] + odd[i];
        square[start + (7 - i) * step] = even[i] - odd[i];
    }
}

/// What is packed is near to even steps for the eye, and this is it as light,
/// by its bits.
static LIGHT: LazyLock<Vec<f16>> = LazyLock::new(|| {
    let light = |bits: u16| {
        let value = f16::from_bits(bits).to_f32();
        let size = value.abs();
        if !value.is_finite() {
            return f16::ZERO;
        }
        let light = if size <= 1.0 {
            size.powf(2.2)
        } else {
            // e to the power of 2.2, so that the two halves meet smoothly.
            9.025_013_f32.powf(size - 1.0)
        };
        f16::from_f32(light.copysign(value))
    };
    (0..=u16::MAX).map(light).collect()
});
