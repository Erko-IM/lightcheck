//! Large blocks of memory, a few of which are kept for the next picture.
//!
//! The system clears each page of a new block when it is first touched, which
//! for a large picture takes as long as unpacking it does. So what the last
//! ones were in is used again, and goes back to the system once nothing has
//! been read for a while. macOS would hold on to all of it, and the pictures of
//! a folder looked through are gigabytes.

use std::alloc::{GlobalAlloc, Layout, System};
use std::mem::MaybeUninit;
use std::sync::{Mutex, MutexGuard, PoisonError};

pub struct Kept;

#[cfg(not(feature = "lab"))]
#[global_allocator]
static MEMORY: Kept = Kept;

/// Only pictures and files take this much at once.
const LARGE: usize = 4 << 20;
/// Whether a block is one of those, for which it can't have to begin more evenly
/// than they do.
fn large(layout: Layout) -> bool {
    layout.size() >= LARGE && layout.align() <= system::ALIGNED
}

/// How many are kept at most, and how much of them: a file and what it is
/// unpacked to, twice.
const COUNT: usize = 8;
const MOST: usize = 768 << 20;

/// Threads that clear one. Memory isn't any faster with more.
const CLEARING: usize = 4;

/// Blocks nobody uses, with their sizes, the one longest here first.
struct Shelf {
    blocks: [(usize, usize); COUNT],
    count: usize,
}

static SHELF: Mutex<Shelf> = Mutex::new(Shelf {
    blocks: [(0, 0); COUNT],
    count: 0,
});

fn shelf() -> MutexGuard<'static, Shelf> {
    SHELF.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a block for so much really has, so that one for a picture is also right
/// for others of nearly its size.
fn rounded(size: usize) -> usize {
    size.checked_next_power_of_two()
        .and_then(|above| size.checked_next_multiple_of(above / 8))
        .unwrap_or(size)
}

impl Shelf {
    fn held(&self) -> usize {
        self.blocks[..self.count].iter().map(|(_, size)| size).sum()
    }

    fn find(&self, size: usize) -> Option<usize> {
        self.blocks[..self.count]
            .iter()
            .rposition(|(_, held)| *held == size)
    }

    fn remove(&mut self, i: usize) -> (usize, usize) {
        let block = self.blocks[i];
        self.blocks.copy_within(i + 1..self.count, i);
        self.count -= 1;
        block
    }

    /// Takes one on, and gives back what there is no more room for.
    fn put(&mut self, at: usize, size: usize) -> [Option<(usize, usize)>; COUNT] {
        let mut gone = [None; COUNT];
        if size > MOST {
            gone[0] = Some((at, size));
            return gone;
        }
        for gone in &mut gone {
            if self.count < COUNT && self.held() + size <= MOST {
                break;
            }
            *gone = Some(self.remove(0));
        }
        self.blocks[self.count] = (at, size);
        self.count += 1;
        gone
    }
}

/// Gives all that is kept back to the system, and says whether there was any.
pub fn give_back() -> bool {
    let mut any = false;
    loop {
        let mut shelf = shelf();
        if shelf.count == 0 {
            return any;
        }
        let (at, size) = shelf.remove(0);
        drop(shelf);
        // SAFETY: it is from there, and nobody has it any more.
        unsafe { system::free(at as *mut u8, size) };
        any = true;
    }
}

/// So many zeros, or nothing if there is no room for them.
pub fn zeros<T: bytemuck::Zeroable + Send>(count: usize) -> Option<Vec<T>> {
    let size = count.checked_mul(size_of::<T>())?;
    if size < LARGE || shelf().find(rounded(size)).is_none() {
        // The system has those.
        return bytemuck::allocation::try_zeroed_vec(count).ok();
    }
    let mut all: Vec<T> = Vec::new();
    all.try_reserve_exact(count).ok()?;
    let room = &mut all.spare_capacity_mut()[..count];
    // Threads of its own: one of rayon's that waits takes on other work, and
    // whoever wants this room may hold a lock that work is waiting for.
    std::thread::scope(|threads| {
        for some in room.chunks_mut(count.div_ceil(CLEARING)) {
            threads.spawn(|| some.fill_with(MaybeUninit::zeroed));
        }
    });
    // SAFETY: each is all zeros, which is one there can be.
    unsafe { all.set_len(count) };
    Some(all)
}

// SAFETY: its layout says which of the two a block is from, and how large it
// really is.
unsafe impl GlobalAlloc for Kept {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !large(layout) {
            return unsafe { System.alloc(layout) };
        }
        let size = rounded(layout.size());
        let mut shelf = shelf();
        if let Some(i) = shelf.find(size) {
            return shelf.remove(i).0 as *mut u8;
        }
        drop(shelf);
        unsafe { system::zeros(size) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if !large(layout) {
            return unsafe { System.alloc_zeroed(layout) };
        }
        unsafe { system::zeros(rounded(layout.size())) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        if !large(layout) {
            return unsafe { System.dealloc(at, layout) };
        }
        let gone = shelf().put(at as usize, rounded(layout.size()));
        for (at, size) in gone.into_iter().flatten() {
            unsafe { system::free(at as *mut u8, size) };
        }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let wanted = unsafe { Layout::from_size_align_unchecked(size, layout.align()) };
        match (large(layout), large(wanted)) {
            (false, false) => return unsafe { System.realloc(at, layout, size) },
            (true, true) if rounded(layout.size()) == rounded(size) => return at,
            _ => {}
        }
        unsafe {
            let new = self.alloc(wanted);
            if !new.is_null() {
                std::ptr::copy_nonoverlapping(at, new, layout.size().min(size));
                self.dealloc(at, layout);
            }
            new
        }
    }
}

/// Large blocks straight from the system, as its allocator would keep them.
#[cfg(target_os = "macos")]
mod system {
    use std::ffi::{c_int, c_void};

    unsafe extern "C" {
        fn mmap(
            at: *mut c_void,
            size: usize,
            access: c_int,
            kind: c_int,
            file: c_int,
            from: i64,
        ) -> *mut c_void;
        fn munmap(at: *mut c_void, size: usize) -> c_int;
    }

    /// They begin on a page of their own.
    pub const ALIGNED: usize = 4096;

    /// Zeros, or null if there is no room.
    pub unsafe fn zeros(size: usize) -> *mut u8 {
        const READ_AND_WRITE: c_int = 0x1 | 0x2;
        const PRIVATE_AND_NO_FILE: c_int = 0x2 | 0x1000;
        let nowhere = std::ptr::null_mut();
        let at = unsafe { mmap(nowhere, size, READ_AND_WRITE, PRIVATE_AND_NO_FILE, -1, 0) };
        if at as isize == -1 { nowhere } else { at }.cast()
    }

    pub unsafe fn free(at: *mut u8, size: usize) {
        unsafe { munmap(at.cast(), size) };
    }
}

/// Elsewhere its allocator gives large ones back by itself.
#[cfg(not(target_os = "macos"))]
mod system {
    use std::alloc::{GlobalAlloc, Layout, System};

    pub const ALIGNED: usize = 16;

    pub unsafe fn zeros(size: usize) -> *mut u8 {
        unsafe { System.alloc_zeroed(Layout::from_size_align_unchecked(size, ALIGNED)) }
    }

    pub unsafe fn free(at: *mut u8, size: usize) {
        unsafe { System.dealloc(at, Layout::from_size_align_unchecked(size, ALIGNED)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rayon::prelude::*;
    use std::time::{Duration, Instant};

    #[test]
    fn zeros_are_zeros_whatever_was_there_before() {
        for count in [LARGE, LARGE + 1, 9 << 20, LARGE, 9 << 20] {
            let mut all: Vec<u32> = zeros(count / 4).unwrap();
            assert!(all.len() == count / 4 && all.iter().all(|&v| v == 0));
            all.fill(7);
            // One that grows keeps what is in it.
            all.reserve_exact(count);
            assert!(all.iter().all(|&v| v == 7));
            all.shrink_to_fit();
            assert!(all.iter().all(|&v| v == 7));
        }
        assert!(zeros::<u64>(usize::MAX / 4).is_none());
    }

    #[test]
    fn no_more_is_kept_than_there_is_room_for() {
        let mut shelf = Shelf {
            blocks: [(0, 0); COUNT],
            count: 0,
        };
        let mut put = |at: usize, size: usize| {
            let gone = shelf
                .put(at, size)
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            assert!(shelf.held() <= MOST);
            (gone, shelf.count)
        };
        for i in 1..=COUNT {
            assert_eq!(put(i, LARGE), (vec![], i));
        }
        // The oldest make room, for one more and then for a large one.
        assert_eq!(put(20, LARGE), (vec![(1, LARGE)], COUNT));
        assert_eq!(put(21, MOST - LARGE).0.len(), COUNT - 1);
        assert_eq!(put(22, MOST + 1), (vec![(22, MOST + 1)], 2));
        assert_eq!(shelf.find(LARGE), Some(0));
        assert_eq!(shelf.remove(0), (20, LARGE));
        assert_eq!((shelf.find(LARGE), shelf.count), (None, 1));
    }

    #[test]
    fn a_block_is_right_for_others_of_nearly_its_size() {
        for size in [LARGE, LARGE + 1, 135 << 20, (200 << 20) + 12_345] {
            let whole = rounded(size);
            assert!(whole >= size && whole - size <= size / 4 && rounded(whole) == whole);
        }
        assert_eq!(rounded(135_000_000), rounded(134_945_968));
        assert_eq!(rounded(usize::MAX), usize::MAX);
    }

    /// Room is asked for by whoever is first at something the others then wait
    /// for, too, as the tiles of one picture do.
    #[test]
    fn a_lock_can_be_held_while_there_is_room_made() {
        let (done, over) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build();
            let pool = pool.unwrap();
            let lock = Mutex::new(());
            for _ in 0..100 {
                let tiles = (0..32).into_par_iter().with_max_len(1);
                pool.install(|| {
                    tiles.for_each(|i: u32| {
                        let began = Instant::now();
                        while began.elapsed() < Duration::from_micros(u64::from(i) % 5 * 50) {}
                        let held = lock.lock().unwrap();
                        // It goes back to the shelf, for the next one.
                        drop(zeros::<u8>(LARGE * 4));
                        drop(held);
                    });
                });
            }
            done.send(()).unwrap();
        });
        let all = over.recv_timeout(Duration::from_secs(60));
        assert!(all.is_ok(), "they wait for each other");
    }
}
