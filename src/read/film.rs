//! Moving pictures, as PNG and GIF have them: each frame is laid over what
//! those before it left, and kept the way the whole looks then.

use super::convert::Space;
use super::{Ask, Error, broken, room};
use crate::color::Source;
use crate::picture::{About, Alpha, Coded, FRAMES, Picture, Sample};
use rayon::prelude::*;
use std::time::Duration;

/// What becomes of a frame's place once it has been shown.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum After {
    #[default]
    Stays,
    Clears,
    /// What was there before it comes back.
    Returns,
}

/// Where a frame goes, how long it is there and what comes after.
#[derive(Clone, Copy, Default, Debug)]
pub struct Place {
    pub at: [usize; 2],
    pub size: [usize; 2],
    pub stays: Duration,
    pub after: After,
}

pub struct Film<'a> {
    ask: &'a Ask<'a>,
    size: [usize; 2],
    space: Space,
    sample: Sample,
    /// 1 or 3.
    colors: usize,
    /// How it looks so far, the alpha after the colours.
    canvas: Vec<u8>,
    /// Frames as they look, to be made pictures of side by side.
    waiting: Vec<(Coded, About)>,
    frames: Vec<Picture>,
    weight: usize,
    cut: bool,
}

impl<'a> Film<'a> {
    pub fn new(
        size: [usize; 2],
        source: Source,
        sample: Sample,
        colors: usize,
        ask: &'a Ask,
    ) -> Result<Film<'a>, Error> {
        let bits = sample.bytes() as u32 * 8;
        Ok(Film {
            ask,
            size,
            space: Space::new(Some(source), colors, bits, ask.untagged)?,
            sample,
            colors,
            canvas: room(size[0], size[1], (colors + 1) * sample.bytes())?,
            waiting: Vec::new(),
            frames: Vec::new(),
            weight: 0,
            cut: false,
        })
    }

    /// Adds a frame, which `lay` draws a row at a time over what is there.
    /// `about` is of use with the first only. False once there is no room for
    /// more.
    pub fn add(
        &mut self,
        place: &Place,
        about: About,
        lay: impl Fn(usize, &mut [u8]) + Sync,
    ) -> Result<bool, Error> {
        self.ask.go_on()?;
        if self.weight >= FRAMES {
            self.cut = true;
            return Ok(false);
        }
        let before = (place.after == After::Returns).then(|| self.canvas.clone());
        self.rows(place, lay);
        // Browsers show a frame this short for longer, so that is how files
        // that say so are meant.
        let stays = if place.stays <= Duration::from_millis(10) {
            Duration::from_millis(100)
        } else {
            place.stays
        };
        self.waiting.push((self.coded(), About { stays, ..about }));
        match before {
            Some(before) => self.canvas = before,
            None if place.after == After::Clears => self.rows(place, |_, row| row.fill(0)),
            None => {}
        }
        // Not so many that they take much memory twice.
        let enough = (64 << 20) / self.canvas.len() + 1;
        if self.waiting.len() >= enough.min(rayon::current_num_threads() * 2) {
            self.develop()?;
        }
        Ok(true)
    }

    /// Makes pictures of the frames that wait.
    fn develop(&mut self) -> Result<(), Error> {
        let done: Vec<Picture> = std::mem::take(&mut self.waiting)
            .into_par_iter()
            .map(|(coded, about)| self.space.picture(self.size, coded, about, self.ask))
            .collect::<Result<_, Error>>()?;
        self.weight += done.iter().map(Picture::weight).sum::<usize>();
        self.frames.extend(done);
        Ok(())
    }

    pub fn done(mut self) -> Result<Picture, Error> {
        self.develop()?;
        let mut frames = self.frames.into_iter();
        let mut first = frames
            .next()
            .ok_or_else(|| broken("there is no picture in it"))?;
        first.next = frames.collect();
        first.cut = self.cut;
        Ok(first)
    }

    fn rows(&mut self, place: &Place, lay: impl Fn(usize, &mut [u8]) + Sync) {
        let pixel = (self.colors + 1) * self.sample.bytes();
        let rows = self.canvas.par_chunks_exact_mut(self.size[0] * pixel);
        rows.skip(place.at[1])
            .take(place.size[1])
            .enumerate()
            .with_min_len(few(place.size[0]))
            .for_each(|(y, row)| lay(y, &mut row[place.at[0] * pixel..][..place.size[0] * pixel]));
    }

    /// How it looks, without the alpha if nothing shows through.
    fn coded(&self) -> Coded {
        let colors = self.colors * self.sample.bytes();
        let pixel = colors + self.sample.bytes();
        let width = self.size[0];
        let solid = |p: &[u8]| p[colors..].iter().all(|&a| a == 255);
        let rows = self.canvas.par_chunks_exact(width * pixel);
        let rows = rows.with_min_len(few(width));
        let pack = |bytes, alpha| Coded::packed(bytes, width, self.sample, self.colors, alpha);
        if !rows.clone().all(|row| row.chunks_exact(pixel).all(solid)) {
            return pack(self.canvas.clone(), Alpha::Straight);
        }
        let mut out = vec![0; self.canvas.len() / pixel * colors];
        out.par_chunks_exact_mut(width * colors)
            .zip(rows)
            .for_each(|(out, row)| match colors {
                1 => bare::<2, 1>(row, out),
                2 => bare::<4, 2>(row, out),
                3 => bare::<4, 3>(row, out),
                _ => bare::<8, 6>(row, out),
            });
        pack(out, Alpha::None)
    }
}

/// How many rows are worth handing to another core.
fn few(width: usize) -> usize {
    (1 << 16) / width.max(1) + 1
}

/// Pixels of `P` bytes without the alpha they end in.
fn bare<const P: usize, const C: usize>(row: &[u8], out: &mut [u8]) {
    let pixels = row.as_chunks::<P>().0;
    for (out, p) in out.as_chunks_mut::<C>().0.iter_mut().zip(pixels) {
        out.copy_from_slice(&p[..C]);
    }
}
