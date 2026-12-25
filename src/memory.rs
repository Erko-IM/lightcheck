//! Large blocks of memory on macOS, taken straight from the system and given
//! back to it.
//!
//! Its own allocator holds on to each one a program is done with for as long
//! as the program runs, and the pictures of a folder looked through are
//! gigabytes.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::{c_int, c_void};

pub struct Returned;

#[cfg(not(feature = "lab"))]
#[global_allocator]
static MEMORY: Returned = Returned;

/// Only pictures and files take this much at once.
const LARGE: usize = 4 << 20;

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

/// Zeros, or null if there is no room.
fn take(size: usize) -> *mut u8 {
    const READ_AND_WRITE: c_int = 0x1 | 0x2;
    const PRIVATE_AND_NO_FILE: c_int = 0x2 | 0x1000;
    let nowhere = std::ptr::null_mut();
    // SAFETY: a new block, where the system has room for it.
    let at = unsafe { mmap(nowhere, size, READ_AND_WRITE, PRIVATE_AND_NO_FILE, -1, 0) };
    if at as isize == -1 { nowhere } else { at }.cast()
}

// SAFETY: a size says which of the two a block is from, and it is given back
// with the size it was asked for. The system's begin on a page of their own,
// which is more than anything asks for.
unsafe impl GlobalAlloc for Returned {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() >= LARGE {
            return take(layout.size());
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if layout.size() >= LARGE {
            return take(layout.size());
        }
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        if layout.size() >= LARGE {
            unsafe { munmap(at.cast(), layout.size()) };
            return;
        }
        unsafe { System.dealloc(at, layout) }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if layout.size().max(size) < LARGE {
            return unsafe { System.realloc(at, layout, size) };
        }
        unsafe {
            let new = self.alloc(Layout::from_size_align_unchecked(size, layout.align()));
            if !new.is_null() {
                std::ptr::copy_nonoverlapping(at, new, layout.size().min(size));
                self.dealloc(at, layout);
            }
            new
        }
    }
}
