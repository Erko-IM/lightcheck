//! Black and white the way fax machines pack it (T.4): each row as how long
//! its runs of white and black are, or as how it differs from the one above.

use fax::maps::{Mode, black, mode, white};
use fax::{BitReader, ByteReader};
use std::convert::Infallible;

/// What there is around the rows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Rows {
    /// Each begins on a byte of its own, with nothing in between.
    Bare,
    /// A mark comes before each.
    Marked,
    /// And after the mark a bit that says which of the two ways a row is in.
    Either,
}

/// Unpacks up to `most` rows. `put` gets the places where the colour changes
/// in each, the first from white to black. Says how many rows there were.
pub fn unpack(
    from: &[u8],
    width: u32,
    how: Rows,
    most: usize,
    mut put: impl FnMut(&[u32]),
) -> usize {
    /// Zeros and a one, which is what no code begins with.
    const MARK: u16 = 1;
    // A code at the very end is looked up with bits from past it.
    let bytes = from.iter().copied().chain([0; 4]);
    let Ok(mut bits) = ByteReader::new(bytes.map(Ok::<u8, Infallible>));
    let (mut above, mut row) = (Vec::new(), Vec::new());
    for y in 0..most {
        let mut alone = true;
        if how != Rows::Bare {
            // After damage, this is where it is whole again.
            while let Some(next) = bits.peek(12)
                && next != MARK
            {
                let _ = bits.consume(1);
            }
            let _ = bits.consume(12);
            if how == Rows::Either {
                alone = bits.peek(1) != Some(0);
                let _ = bits.consume(1);
            }
            // Several of them are the end.
            if bits.peek(12).is_none_or(|next| next == MARK) {
                return y;
            }
        }
        row.clear();
        let whole = if alone {
            runs(&mut bits, width, &mut row)
        } else {
            differs(&mut bits, width, &above, &mut row)
        };
        if whole.is_none() {
            if how == Rows::Bare {
                return y;
            }
            // From where it is damaged on it is white.
            row.truncate(row.len() & !1);
        }
        if how == Rows::Bare {
            let _ = bits.consume(bits.bits_to_byte_boundary());
        }
        put(&row);
        std::mem::swap(&mut above, &mut row);
    }
    most
}

/// How long the next run is, which takes a code for the 64s and one for what
/// is left.
fn run(bits: &mut impl BitReader, dark: bool) -> Option<u32> {
    let mut all = 0u32;
    loop {
        let more = if dark {
            black::decode(bits)
        } else {
            white::decode(bits)
        }?;
        all = all.checked_add(more.into())?;
        if more < 64 {
            return Some(all);
        }
    }
}

fn runs(bits: &mut impl BitReader, width: u32, row: &mut Vec<u32>) -> Option<()> {
    let mut at = 0u32;
    while at < width {
        at = at.saturating_add(run(bits, row.len() % 2 == 1)?).min(width);
        row.push(at);
    }
    Some(())
}

fn differs(bits: &mut impl BitReader, width: u32, above: &[u32], row: &mut Vec<u32>) -> Option<()> {
    let mut at = None;
    // The first change in the row above that is further on. Neither ever goes
    // back, and to look from the start each time takes minutes for a wide row
    // of dots.
    let mut near = 0;
    while at.is_none_or(|at| at < width) {
        let dark = row.len() % 2 == 1;
        while at.is_some_and(|at| above.get(near).is_some_and(|&change| change <= at)) {
            near += 1;
        }
        // Where the row above next changes to the other colour, and then back.
        let next = near + usize::from((near % 2 == 1) != dark);
        let place = |i: usize| above.get(i).copied().unwrap_or(width);
        let from = at.unwrap_or(0);
        at = Some(match mode::decode(bits)? {
            Mode::Pass => place(next + 1),
            Mode::Vertical(by) => {
                let to = place(next).saturating_add_signed(by.into());
                row.push(to.clamp(from, width));
                to.clamp(from, width)
            }
            Mode::Horizontal => {
                for dark in [dark, !dark] {
                    let last = row.last().copied().unwrap_or(0).max(from);
                    row.push(last.saturating_add(run(bits, dark)?).min(width));
                }
                row[row.len() - 1]
            }
            Mode::Extension | Mode::EOF => return None,
        });
    }
    Some(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use fax::{BitWriter, Bits, VecWriter};

    /// Rows that repeat, move a little, begin black, and are all white.
    pub fn page(width: usize, rows: usize) -> Vec<Vec<bool>> {
        let row = |y: usize| {
            let seed = y / 3 * 7 + 1;
            let shift = y % 3 * (y % 5);
            (0..width).map(move |x| {
                let x = x + shift;
                y % 11 != 10 && (x / (seed * 5 % 90 + 1) + seed).is_multiple_of(3) && x % 101 < 97
            })
        };
        (0..rows).map(|y| row(y).collect()).collect()
    }

    fn write(to: &mut VecWriter, bits: Option<Bits>) {
        let Ok(()) = to.write(bits.unwrap());
    }

    fn write_run(to: &mut VecWriter, mut count: usize, dark: bool) {
        let code = |count: usize| {
            let count = count as u16;
            if dark {
                black::encode(count)
            } else {
                white::encode(count)
            }
        };
        while count >= 64 {
            let some = count.min(2560) / 64 * 64;
            write(to, code(some));
            count -= some;
        }
        write(to, code(count));
    }

    /// The first place after `at` where a row changes, to the colour given.
    fn change(row: &[bool], at: Option<usize>, to: Option<bool>) -> usize {
        let changes = |x: &usize| row[*x] != (*x > 0 && row[*x - 1]);
        let wanted = |x: &usize| to.is_none_or(|to| row[*x] == to);
        let mut places = at.map_or(0, |at| at + 1)..row.len();
        places
            .find(|x| changes(x) && wanted(x))
            .unwrap_or(row.len())
    }

    pub fn packed(rows: &[Vec<bool>], how: Rows) -> Vec<u8> {
        let mut to = VecWriter::new();
        for (y, row) in rows.iter().enumerate() {
            let alone = how != Rows::Either || y % 4 == 0;
            if how != Rows::Bare {
                write(&mut to, Some(Bits { data: 1, len: 12 }));
            }
            if how == Rows::Either {
                let data = alone.into();
                write(&mut to, Some(Bits { data, len: 1 }));
            }
            let (mut at, mut dark) = (None, false);
            let end = |from: usize, dark: bool| {
                let same = row[from..].iter().take_while(|v| **v == dark);
                from + same.count()
            };
            while at.unwrap_or(0) < row.len() {
                let from = at.unwrap_or(0);
                let next = end(from, dark);
                if alone {
                    write_run(&mut to, next - from, dark);
                    (at, dark) = (Some(next), !dark);
                    continue;
                }
                let above = &rows[y - 1];
                let first = change(above, at, Some(!dark));
                let second = change(above, Some(first), None);
                let by = next as isize - first as isize;
                if second < next {
                    write(&mut to, mode::encode(Mode::Pass));
                    at = Some(second);
                } else if by.abs() <= 3 {
                    write(&mut to, mode::encode(Mode::Vertical(by as i8)));
                    (at, dark) = (Some(next), !dark);
                } else {
                    let last = end(next, !dark);
                    write(&mut to, mode::encode(Mode::Horizontal));
                    write_run(&mut to, next - from, dark);
                    write_run(&mut to, last - next, !dark);
                    at = Some(last);
                }
            }
            if how == Rows::Bare {
                to.pad();
            }
        }
        to.finish()
    }

    fn unpacked(from: &[u8], width: usize, how: Rows, most: usize) -> Vec<Vec<bool>> {
        let mut out = Vec::new();
        let count = unpack(from, width as u32, how, most, |row| {
            let colors = fax::decoder::pels(row, width as u32);
            out.push(colors.map(|color| color == fax::Color::Black).collect());
        });
        assert_eq!(count, out.len());
        out
    }

    #[test]
    fn rows_come_back_however_they_are_packed() {
        for width in [1, 7, 200, 1728, 6000, 70_000] {
            let rows = page(width, 60);
            for how in [Rows::Bare, Rows::Marked, Rows::Either] {
                let packed = packed(&rows, how);
                assert!(unpacked(&packed, width, how, 60) == rows, "{width}");
                // Fewer than there are, and no more than that.
                assert!(unpacked(&packed, width, how, 7) == rows[..7]);
                assert!(unpacked(&packed, width, how, 90).len() == 60, "{width}");
            }
        }
    }

    #[test]
    fn after_damage_it_goes_on_at_the_next_mark() {
        let rows = page(1728, 40);
        let good = packed(&rows, Rows::Marked);
        let mut wrong = good.clone();
        wrong[good.len() / 2..][..2].fill(0xff);
        let got = unpacked(&wrong, 1728, Rows::Marked, 40);
        let same = (0..got.len().min(40))
            .filter(|&y| got[y] == rows[y])
            .count();
        assert!(same >= 38, "{same}");
        for how in [Rows::Bare, Rows::Marked, Rows::Either] {
            let good = packed(&rows, how);
            for i in 0..good.len() {
                let mut wrong = good.clone();
                wrong[i] ^= 0x5a;
                unpacked(&wrong, 1728, how, 40);
                unpacked(&good[..i], 1728, how, 40);
            }
        }
    }

    #[test]
    fn a_wide_row_of_dots_takes_no_longer_than_it_has_dots() {
        let width = 65_000;
        let row: Vec<bool> = (0..width).map(|x| x % 2 == 1).collect();
        let rows = vec![row; 200];
        let packed = packed(&rows, Rows::Either);
        let began = std::time::Instant::now();
        let same = unpacked(&packed, width, Rows::Either, 200) == rows;
        assert!(same && began.elapsed().as_secs() < 20);
    }
}
