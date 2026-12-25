//! QOI: each pixel as the step from the one before, one seen lately, or a
//! run.

use super::Plan;
use super::sheet::Sheet;
use std::sync::atomic::{AtomicBool, Ordering};

pub fn encode(sheet: &Sheet, _: &Plan, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let samples = sheet.eight()?;
    let mut out = Vec::with_capacity(samples.len() / 2 + 22);
    out.extend(b"qoif");
    out.extend(
        sheet
            .size
            .iter()
            .flat_map(|&side| (side as u32).to_be_bytes()),
    );
    // The colours are sRGB's.
    out.extend([sheet.channels as u8, 0]);
    let mut pixels = Pixels {
        out,
        seen: [[0; 4]; 64],
        last: [0, 0, 0, 255],
        run: 0,
    };
    for row in samples.chunks_exact(sheet.row()) {
        if stop.load(Ordering::Relaxed) {
            return Err("stopped".into());
        }
        if sheet.channels == 4 {
            row.as_chunks().0.iter().for_each(|&p| pixels.add(p));
        } else {
            let all = row.as_chunks().0.iter();
            all.for_each(|&[r, g, b]| pixels.add([r, g, b, 255]));
        }
    }
    pixels.end_run();
    pixels.out.extend([0, 0, 0, 0, 0, 0, 0, 1]);
    Ok(pixels.out)
}

struct Pixels {
    out: Vec<u8>,
    /// Pixels had lately, each at the place its values add up to.
    seen: [[u8; 4]; 64],
    last: [u8; 4],
    run: u8,
}

impl Pixels {
    fn add(&mut self, p: [u8; 4]) {
        if p == self.last {
            self.run += 1;
            if self.run == 62 {
                self.end_run();
            }
            return;
        }
        self.end_run();
        let [r, g, b, a] = p;
        let sum = [(r, 3), (g, 5), (b, 7), (a, 11)].map(|(v, by)| usize::from(v) * by);
        let place = sum.iter().sum::<usize>() % 64;
        let by: [u8; 3] = [0, 1, 2].map(|c| p[c].wrapping_sub(self.last[c]));
        let small = by.map(|by| by.wrapping_add(2));
        // Red and blue mostly go along with green.
        let green = by[1].wrapping_add(32);
        let beside = [by[0], by[2]].map(|by| by.wrapping_sub(green).wrapping_add(40));
        if self.seen[place] == p {
            self.out.push(place as u8);
        } else if a != self.last[3] {
            self.out.extend([0xff, r, g, b, a]);
        } else if small.iter().all(|by| *by < 4) {
            self.out
                .push(0x40 | small[0] << 4 | small[1] << 2 | small[2]);
        } else if green < 64 && beside.iter().all(|by| *by < 16) {
            self.out.extend([0x80 | green, beside[0] << 4 | beside[1]]);
        } else {
            self.out.extend([0xfe, r, g, b]);
        }
        self.seen[place] = p;
        self.last = p;
    }

    fn end_run(&mut self) {
        if self.run > 0 {
            self.out.push(0xc0 | (self.run - 1));
            self.run = 0;
        }
    }
}
