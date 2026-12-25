//! Files that are ZIP archives with whole pictures inside: Krita's and
//! OpenRaster, which carry one of all their layers together, and comic books,
//! where each picture is a page.

use super::{Ask, Error, Input, broken, room};
use crate::picture::Picture;
use flate2::{Decompress, FlushDecompress};
use std::path::Path;
use std::sync::Arc;

const MERGED: &[u8] = b"mergedimage.png";

pub fn knows(bytes: &[u8], end: &str) -> bool {
    bytes.starts_with(b"PK\x03\x04")
        && (end == "cbz" || entries(bytes).any(|entry| entry.name == MERGED))
}

pub fn read(bytes: Arc<Vec<u8>>, ask: &Ask) -> Result<Picture, Error> {
    if let Some(merged) = entries(&bytes).find(|entry| entry.name == MERGED) {
        let layers = entries(&bytes).any(|entry| entry.name == b"stack.xml");
        let mut picture = inner(&merged, "png", ask)?;
        picture.format = if layers { "OpenRaster" } else { "Krita" };
        return Ok(picture);
    }
    let known = |entry: &Entry| {
        let path = Path::new(std::str::from_utf8(entry.name).unwrap_or_default());
        // macOS puts notes on each file next to it, under almost its name.
        super::known(path) && !path.starts_with("__MACOSX")
    };
    let mut pages: Vec<Entry> = entries(&bytes).filter(known).collect();
    pages.sort_by_key(|entry| entry.name.to_ascii_lowercase());
    let page = pages.get(ask.page).or(pages.first());
    let page = page.ok_or_else(|| broken("there is no picture in it"))?;
    let end = Path::new(std::str::from_utf8(page.name).unwrap_or_default()).extension();
    let end = end.unwrap_or_default().to_string_lossy().to_lowercase();
    let mut picture = inner(page, &end, ask)?;
    picture.format = "comic book";
    picture.pages = pages.len();
    Ok(picture)
}

/// Reads a picture in the archive, unless that is an archive again.
fn inner(entry: &Entry, end: &str, ask: &Ask) -> Result<Picture, Error> {
    let bytes = entry
        .unpack()
        .ok_or_else(|| broken("a picture in it is damaged"))?;
    if knows(&bytes, end) {
        return Err(Error::Unknown);
    }
    let input = Input {
        bytes: Arc::new(bytes),
        end: end.into(),
    };
    input.read_here(&Ask { page: 0, ..*ask })
}

struct Entry<'a> {
    name: &'a [u8],
    /// 0 for as it is, 8 for deflated.
    packing: usize,
    packed: &'a [u8],
    size: usize,
}

/// The files in an archive, by the list at its end.
fn entries(bytes: &[u8]) -> impl Iterator<Item = Entry<'_>> {
    // Only a comment can come after what says where the list is.
    let last = bytes.len().saturating_sub(65_557);
    let end = bytes[last..]
        .windows(22)
        .rposition(|w| w.starts_with(b"PK\x05\x06"));
    let list = end.and_then(|end| bytes.get(long(&bytes[last + end..], 16)..));
    let mut list = list.unwrap_or_default();
    std::iter::from_fn(move || {
        let (head, rest) = list.split_first_chunk::<46>()?;
        if !head.starts_with(b"PK\x01\x02") {
            return None;
        }
        let (name, rest) = rest.split_at_checked(short(head, 28))?;
        list = rest.get(short(head, 30) + short(head, 32)..)?;
        // Its own heading repeats the name, and may say more or less.
        let own = bytes.get(long(head, 42)..)?;
        let start = 30 + short(own.first_chunk::<30>()?, 26) + short(own, 28);
        let packed = own.get(start..)?;
        Some(Entry {
            name,
            packing: short(head, 10),
            packed: &packed[..long(head, 20).min(packed.len())],
            size: long(head, 24),
        })
    })
}

fn short(b: &[u8], at: usize) -> usize {
    u16::from_le_bytes([b[at], b[at + 1]]).into()
}

fn long(b: &[u8], at: usize) -> usize {
    short(b, at) | short(b, at + 2) << 16
}

impl Entry<'_> {
    fn unpack(&self) -> Option<Vec<u8>> {
        match self.packing {
            0 => Some(self.packed.to_vec()),
            // Nothing deflates to less than a thousandth of itself.
            8 if self.size / 1100 <= self.packed.len() => {
                let mut out = room(self.size, 1, 1).ok()?;
                let mut inflate = Decompress::new(false);
                let _ = inflate.decompress(self.packed, &mut out, FlushDecompress::Finish);
                (inflate.total_out() == self.size as u64).then_some(out)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::trial::sample;

    #[test]
    fn pages_go_by_their_names_and_all_else_is_left_out() {
        for (page, height) in [30, 20, 10].into_iter().enumerate() {
            let picture = sample("cbz-pages.cbz", page);
            assert_eq!((picture.size, picture.pages), ([40, height], 3));
        }
    }

    #[test]
    fn of_layers_the_picture_is_the_one_of_them_all() {
        let formats = [
            ("ora-merged.ora", "OpenRaster"),
            ("kra-merged.kra", "Krita"),
        ];
        for (name, format) in formats {
            let picture = sample(name, 0);
            assert_eq!((picture.size, picture.format), ([40, 30], format));
        }
    }
}
