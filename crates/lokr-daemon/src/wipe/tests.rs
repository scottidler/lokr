#![allow(clippy::unwrap_used)]

use std::alloc::System;
use std::sync::Mutex;

use super::*;

/// One block the inner allocator was asked to free: its size and whether every byte was 0.
#[derive(Debug, PartialEq, Eq)]
struct Freed {
    size: usize,
    all_zero: bool,
}

/// An inner allocator over `System` that inspects each block as it is freed, and can refuse one
/// allocation size to model a failed grow.
struct Recording {
    freed: Mutex<Vec<Freed>>,
    refuse_size: Option<usize>,
}

impl Recording {
    fn new(refuse_size: Option<usize>) -> Self {
        Self {
            freed: Mutex::new(Vec::new()),
            refuse_size,
        }
    }

    fn freed(&self) -> Vec<Freed> {
        std::mem::take(&mut *self.freed.lock().unwrap())
    }
}

// SAFETY: forwards to `System`; `dealloc` reads the block before freeing it, which it still owns.
unsafe impl GlobalAlloc for Recording {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if self.refuse_size == Some(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's contract is passed through.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` is a live block of `layout.size()` bytes until the free below.
        let all_zero = unsafe { std::slice::from_raw_parts(ptr, layout.size()) }
            .iter()
            .all(|&b| b == 0);
        self.freed.lock().unwrap().push(Freed {
            size: layout.size(),
            all_zero,
        });
        // SAFETY: as above.
        unsafe { System.dealloc(ptr, layout) }
    }
}

const SECRET: u8 = 0xA5;

fn layout(size: usize) -> Layout {
    Layout::from_size_align(size, 8).unwrap()
}

/// A block of `size` bytes from `alloc`, every byte `SECRET`.
fn filled(alloc: &WipeOnFree<Recording>, size: usize) -> *mut u8 {
    // SAFETY: a non-zero layout; the block is written within its size.
    unsafe {
        let ptr = alloc.alloc(layout(size));
        assert!(!ptr.is_null());
        ptr.write_bytes(SECRET, size);
        ptr
    }
}

fn holds_secret(ptr: *const u8, size: usize) -> bool {
    // SAFETY: callers pass a live block of at least `size` bytes.
    unsafe { std::slice::from_raw_parts(ptr, size) }
        .iter()
        .all(|&b| b == SECRET)
}

#[test]
fn a_plain_free_is_zeroed_before_the_inner_free() {
    let alloc = WipeOnFree(Recording::new(None));
    for size in [1, 32, 4096, 1 << 20] {
        let ptr = filled(&alloc, size);
        // SAFETY: freed once, with the layout it was allocated with.
        unsafe { alloc.dealloc(ptr, layout(size)) };
        assert_eq!(alloc.0.freed(), [Freed { size, all_zero: true }]);
    }
}

#[test]
fn a_grow_zeroes_the_old_block_and_keeps_the_bytes() {
    let alloc = WipeOnFree(Recording::new(None));
    let ptr = filled(&alloc, 64);
    // SAFETY: `ptr` is live for `layout(64)`; the new block is freed with its own layout.
    unsafe {
        let grown = alloc.realloc(ptr, layout(64), 4096);
        assert!(!grown.is_null());
        assert!(holds_secret(grown, 64), "the grow lost the block's bytes");
        assert_eq!(
            alloc.0.freed(),
            [Freed {
                size: 64,
                all_zero: true
            }]
        );
        alloc.dealloc(grown, layout(4096));
    }
    assert_eq!(
        alloc.0.freed(),
        [Freed {
            size: 4096,
            all_zero: true
        }]
    );
}

#[test]
fn a_shrink_zeroes_the_old_block_and_keeps_the_bytes() {
    let alloc = WipeOnFree(Recording::new(None));
    let ptr = filled(&alloc, 4096);
    // SAFETY: as in the grow test.
    unsafe {
        let shrunk = alloc.realloc(ptr, layout(4096), 16);
        assert!(!shrunk.is_null());
        assert!(holds_secret(shrunk, 16), "the shrink lost the block's bytes");
        assert_eq!(
            alloc.0.freed(),
            [Freed {
                size: 4096,
                all_zero: true
            }]
        );
        alloc.dealloc(shrunk, layout(16));
    }
    assert_eq!(
        alloc.0.freed(),
        [Freed {
            size: 16,
            all_zero: true
        }]
    );
}

#[test]
fn a_failed_grow_leaves_the_old_block_intact_and_unfreed() {
    let alloc = WipeOnFree(Recording::new(Some(8192)));
    let ptr = filled(&alloc, 128);
    // SAFETY: a failed realloc leaves `ptr` live for `layout(128)`, freed once below.
    unsafe {
        let grown = alloc.realloc(ptr, layout(128), 8192);
        assert!(grown.is_null());
        assert!(alloc.0.freed().is_empty(), "a failed grow freed the old block");
        assert!(holds_secret(ptr, 128), "a failed grow changed the old block");
        alloc.dealloc(ptr, layout(128));
    }
    assert_eq!(
        alloc.0.freed(),
        [Freed {
            size: 128,
            all_zero: true
        }]
    );
}
