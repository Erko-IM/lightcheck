//! What Direct3D's compiler makes of the drawing code, kept from one start to
//! the next. Made anew each time, it takes longer than all else about one.

use crate::settings;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{MutexGuard, PoisonError};
use std::{fs, io};

/// By a number for what the compiler was given.
type All = BTreeMap<u64, Vec<u8>>;

const FILE: &str = "drawing.bin";
/// None of what another version has kept is of use to this one.
const HEAD: &[u8] = concat!("lightcheck ", env!("CARGO_PKG_VERSION"), "\n").as_bytes();

/// How many are on the disk.
static SAVED: AtomicUsize = AtomicUsize::new(0);

/// The ones that wgpu goes by, and adds to.
fn all() -> MutexGuard<'static, Option<All>> {
    let all = &wgpu::hal::dx12::COMPILED;
    all.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Has wgpu go by what there is from before, unless it does so already.
pub fn load() {
    let mut all = all();
    if all.is_none() {
        let read = settings::folder().and_then(|folder| fs::read(folder.join(FILE)).ok());
        let read = read.and_then(|bytes| unpacked(&bytes)).unwrap_or_default();
        SAVED.store(read.len(), Ordering::Relaxed);
        *all = Some(read);
    }
}

/// Keeps what was made since.
pub fn save() -> io::Result<()> {
    let all = all();
    let Some(all) = all
        .as_ref()
        .filter(|all| all.len() > SAVED.load(Ordering::Relaxed))
    else {
        return Ok(());
    };
    save_in(&settings::folder().ok_or(io::ErrorKind::NotFound)?, all)?;
    SAVED.store(all.len(), Ordering::Relaxed);
    Ok(())
}

fn save_in(folder: &Path, all: &All) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    // Whole or not at all, also when two windows close at once.
    let new = folder.join(format!("drawing.{}.new", std::process::id()));
    fs::write(&new, packed(all))?;
    fs::rename(&new, folder.join(FILE))
}

/// A number for some bytes, which tells whether they are still the same.
fn sum(bytes: &[u8]) -> [u8; 8] {
    let mut sum = DefaultHasher::new();
    sum.write(bytes);
    sum.finish().to_le_bytes()
}

fn packed(all: &All) -> Vec<u8> {
    let mut body = Vec::new();
    for (number, made) in all {
        body.extend(number.to_le_bytes());
        body.extend((made.len() as u64).to_le_bytes());
        body.extend(made);
    }
    [HEAD, &sum(&body), &body].concat()
}

/// Nothing if any of it isn't as it was written: a driver may take no less than
/// the whole app down over a damaged one.
fn unpacked(bytes: &[u8]) -> Option<All> {
    let (kept, mut body) = bytes.strip_prefix(HEAD)?.split_first_chunk()?;
    if sum(body) != *kept {
        return None;
    }
    let mut all = All::new();
    while !body.is_empty() {
        let (number, rest) = body.split_first_chunk()?;
        let (length, rest) = rest.split_first_chunk()?;
        let length = usize::try_from(u64::from_le_bytes(*length)).ok()?;
        let (made, rest) = rest.split_at_checked(length)?;
        all.insert(u64::from_le_bytes(*number), made.into());
        body = rest;
    }
    Some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_kept_comes_back_whole_or_not_at_all() {
        let all = All::from([(7, vec![1, 2, 3]), (u64::MAX, vec![]), (9, vec![0; 5000])]);
        let bytes = packed(&all);
        assert_eq!(unpacked(&bytes), Some(all));
        assert_eq!(unpacked(&packed(&All::new())), Some(All::new()));
        for i in [0, HEAD.len(), HEAD.len() + 9, bytes.len() - 1] {
            let mut damaged = bytes.clone();
            damaged[i] ^= 1;
            assert_eq!(unpacked(&damaged), None, "byte {i}");
            assert_eq!(unpacked(&bytes[..i]), None, "up to byte {i}");
        }
    }
}
