//! Damaged files, made from good ones: whatever a file holds, a reader gives
//! a picture or an error, in reasonable time.

use crate::color::Named;
use crate::picture::Picture;
use crate::read::{Ask, Error, Input};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Numbers that look random and are the same every time.
struct Chance(u64);

impl Chance {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, end: usize) -> usize {
        (self.next() % end.max(1) as u64) as usize
    }
}

type Said = Option<[usize; 2]>;

/// A copy with something wrong with it, what depending on `seed`.
pub fn damaged(good: &[u8], seed: u64) -> Vec<u8> {
    let mut chance = Chance(seed);
    let mut bytes = good.to_vec();
    if bytes.is_empty() {
        return bytes;
    }
    for _ in 0..=chance.below(3) {
        let len = bytes.len();
        if len == 0 {
            break;
        }
        // Half the time near the start, where the sizes and offsets are.
        let near = if chance.below(2) == 0 {
            len.min(512)
        } else {
            len
        };
        let at = chance.below(near);
        let some = 1 + chance.below(64.min(len - at));
        match chance.below(8) {
            0 => bytes.truncate(at),
            1 => bytes[at] = chance.next() as u8,
            2 => bytes[at] ^= 1 << chance.below(8),
            3 => bytes[at..at + some].fill(0),
            4 => bytes[at..at + some].fill(0xff),
            5 => bytes[at..at + some].fill_with(|| chance.next() as u8),
            6 => drop(bytes.drain(at..at + some)),
            _ => {
                // The numbers sizes go wrong at.
                let four = [
                    0,
                    1,
                    0x7fff_ffff,
                    0x8000_0000,
                    0xffff_ffff,
                    0xffff,
                    0x1_0000,
                ];
                let value: u32 = four[chance.below(four.len())];
                let value = if chance.below(2) == 0 {
                    value.to_le_bytes()
                } else {
                    value.to_be_bytes()
                };
                let end = (at + 4).min(len);
                bytes[at..end].copy_from_slice(&value[..end - at]);
            }
        }
    }
    bytes
}

/// Reads a file the way the app does, early picture first, which may have said
/// how large the real one is. `Err` is a panic.
pub fn read(bytes: Vec<u8>, end: &str) -> Result<Result<(Picture, Said), Error>, ()> {
    let input = Input {
        bytes: Arc::new(bytes),
        end: end.into(),
    };
    let stop = AtomicBool::new(false);
    let ask = Ask {
        page: 0,
        untagged: Named::Srgb,
        stop: &stop,
    };
    catch_unwind(AssertUnwindSafe(|| {
        let said = input.early_here(&ask).and_then(|early| early.real);
        let picture = input.read_here(&ask).map(Picture::ready)?;
        // Read by the window, once it is needed.
        picture.gain.as_ref().and_then(|gain| gain.stops(&stop));
        Ok((picture, said))
    }))
    .map_err(|_| ())
}

/// Memory in use, and the most there was, so that a file that takes a lot of
/// it is found.
#[cfg(feature = "lab")]
mod memory {
    #[cfg(target_os = "macos")]
    use crate::memory::Returned as System;
    #[cfg(not(target_os = "macos"))]
    use std::alloc::System;
    use std::alloc::{GlobalAlloc, Layout};
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    #[global_allocator]
    static COUNTED: Counted = Counted;
    static NOW: AtomicUsize = AtomicUsize::new(0);
    static MOST: AtomicUsize = AtomicUsize::new(0);

    struct Counted;

    fn more(size: usize) {
        MOST.fetch_max(NOW.fetch_add(size, Relaxed) + size, Relaxed);
    }

    unsafe impl GlobalAlloc for Counted {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            more(layout.size());
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            more(layout.size());
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
            NOW.fetch_sub(layout.size(), Relaxed);
            unsafe { System.dealloc(at, layout) }
        }

        unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            more(size);
            NOW.fetch_sub(layout.size(), Relaxed);
            unsafe { System.realloc(at, layout, size) }
        }
    }

    /// The most since it was last asked for, in megabytes.
    pub fn most() -> usize {
        MOST.swap(NOW.load(Relaxed), Relaxed) >> 20
    }
}

/// `--break COUNT files...`, `--break FROM..TO files...` for some of them
/// again, or `--break none files...` for the files as they are: says which
/// copies a reader panicked on, was slow at or took much memory for.
#[cfg(feature = "lab")]
pub fn command(words: &[std::ffi::OsString]) -> std::process::ExitCode {
    use std::time::Instant;
    // Looking for panics, none of them belongs in the log.
    drop(std::panic::take_hook());
    let seeds = words.first().and_then(|w| w.to_str()).unwrap_or_default();
    let whole = seeds == "none";
    let seeds = match seeds.split_once("..") {
        _ if whole => 0..1,
        Some((from, to)) => from.parse().unwrap_or(0)..to.parse().unwrap_or(0),
        None => 0..seeds.parse().unwrap_or(1000),
    };
    let mut bad = 0;
    for path in words.iter().skip(1).map(std::path::Path::new) {
        let Ok(good) = std::fs::read(path) else {
            eprintln!("{}: can't be read", path.display());
            bad += 1;
            continue;
        };
        let end = path.extension().unwrap_or_default().to_string_lossy();
        let (mut fine, mut wrong) = (0, 0);
        let (mut slowest, mut hungriest) = ((0.0, 0), (0, 0));
        for seed in seeds.clone() {
            // Named beforehand, as a crash leaves no time after.
            if std::env::var_os("LIGHTCHECK_SEEDS").is_some() {
                eprintln!("{} {seed}", path.display());
            }
            let bytes = if whole {
                good.clone()
            } else {
                damaged(&good, seed)
            };
            memory::most();
            let start = Instant::now();
            match read(bytes, &end.to_lowercase()) {
                Ok(Ok((picture, said))) => {
                    fine += 1;
                    let off = |size: [usize; 2]| size[0].abs_diff(picture.size[0]) > 1;
                    if whole && said.is_some_and(off) {
                        bad += 1;
                        eprintln!("{}: {said:?} but {:?}", path.display(), picture.size);
                    }
                }
                Ok(Err(_)) => wrong += 1,
                Err(()) => {
                    bad += 1;
                    eprintln!("{}: panicked on {seed}", path.display());
                }
            }
            let took = start.elapsed().as_secs_f64();
            if took > slowest.0 {
                slowest = (took, seed);
            }
            hungriest = hungriest.max((memory::most(), seed));
        }
        println!(
            "{}: {fine} read, {wrong} refused, slowest {:.2} s ({}), most {} MB ({})",
            path.display(),
            slowest.0,
            slowest.1,
            hungriest.0,
            hungriest.1
        );
    }
    if bad == 0 {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Every picture in testdata, by its path there.
    fn samples() -> Vec<std::path::PathBuf> {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        let mut found: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| crate::read::known(path))
            .collect();
        found.sort();
        found
    }

    #[test]
    fn every_sample_is_read() {
        for path in samples() {
            let end = path.extension().unwrap().to_string_lossy().to_lowercase();
            let result = read(std::fs::read(&path).unwrap(), &end);
            let read = result.expect("no panic");
            let (picture, said) = read.unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert!(!picture.short, "{} is whole", path.display());
            assert!(said.is_none_or(|size| size == picture.size));
        }
    }

    #[test]
    fn one_that_ends_early_says_so() {
        // From how many tenths on the picture itself is there, and only others,
        // what is said about it, or nothing at all is missing.
        let whole = [
            ("dds-bc7-cube.dds", 6),
            ("dicom-frames.dcm", 9),
            ("fits-rgb.fits", 9),
            ("jpeg-two-views.mpo", 6),
            ("jxl-boxes.jxl", 9),
            ("psd-alpha-16.psd", 6),
            ("psd-alpha.psd", 6),
            ("webp-lossy.webp", 9),
        ];
        for path in samples() {
            let end = path.extension().unwrap().to_string_lossy().to_lowercase();
            let good = std::fs::read(&path).unwrap();
            for part in [3, 6, 9] {
                let cut = good[..good.len() * part / 10].to_vec();
                if let Ok(Ok((picture, _))) = read(cut, &end) {
                    let there =
                        |(name, from): &(&str, usize)| path.ends_with(name) && part >= *from;
                    let short = !whole.iter().any(there);
                    assert_eq!(picture.short, short, "{} {part}", path.display());
                }
            }
        }
    }

    /// Greys, with what is said about them after them.
    fn tiff(pixels: &[u8], side: u32, size: u32) -> Vec<u8> {
        let tags = [
            (256u16, side),
            (257, side),
            (258, 8),
            (259, 1),
            (262, 1),
            (273, 8),
            (277, 1),
            (279, size),
            (317, 2),
        ];
        let mut file = b"II\x2a\0".to_vec();
        file.extend((8 + pixels.len() as u32).to_le_bytes());
        file.extend(pixels);
        file.extend((tags.len() as u16).to_le_bytes());
        for (tag, value) in tags {
            file.extend(tag.to_le_bytes());
            file.extend([4, 0, 1, 0, 0, 0]);
            file.extend(value.to_le_bytes());
        }
        file.extend([0; 4]);
        file
    }

    #[test]
    fn a_tiff_that_ends_in_its_tags_says_so() {
        let mut file = tiff(&[100, 1, 100, 1], 2, 4);
        let (whole, _) = read(file.clone(), "tif").unwrap().unwrap();
        // Without the last one, each pixel would be taken for all of its grey.
        file.truncate(file.len() - 5);
        let (cut, _) = read(file, "tif").unwrap().unwrap();
        assert_eq!([whole.short, cut.short], [false, true]);
    }

    #[test]
    fn a_damaged_file_is_an_error_and_never_a_crash() {
        for path in samples() {
            let end = path.extension().unwrap().to_string_lossy().to_lowercase();
            let good = std::fs::read(&path).unwrap();
            for seed in 0..60 {
                let result = read(damaged(&good, seed), &end);
                assert!(result.is_ok(), "{} panics on {seed}", path.display());
            }
        }
    }

    /// Or a few hundred bytes would take gigabytes of memory.
    #[test]
    fn a_small_file_is_not_believed_to_hold_a_huge_picture() {
        let side = 28_000u32;
        let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/xcf-layers.png");
        let mut png = std::fs::read(sample).unwrap();
        png[16..20].copy_from_slice(&side.to_be_bytes());
        png[20..24].copy_from_slice(&side.to_be_bytes());

        let tiff = tiff(&[], side, 8);
        for (bytes, end) in [(png, "png"), (tiff, "tif")] {
            let Ok(Err(e)) = read(bytes, end) else {
                panic!("{end} is believed");
            };
            assert!(e.to_string().contains("28000 by 28000"), "{end}: {e}");
        }
    }
}
