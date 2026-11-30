//! A global allocator wrapper that zeroes every block before it is freed, so a freed copy of a key
//! (sevenz-rust2's cloned `Password` buffers, a cipher's round keys, a request line) does not sit
//! in the heap until something overwrites it. Installed as `#[global_allocator]` in the
//! `lokr-daemon` binary only.
//!
//! Scope: frees through the Rust global allocator. Not stacks, registers, the unused capacity of a
//! live buffer, or statics.

use std::alloc::{GlobalAlloc, Layout};
use std::mem::MaybeUninit;

use zeroize::Zeroize;

/// Wraps `A`; `dealloc` zeroes the block's `layout.size()` bytes, then hands it to `A`.
/// `realloc` is the trait default (alloc, copy, dealloc), so a block that moves is wiped too, and
/// a failed `alloc` inside it leaves the old block untouched.
pub struct WipeOnFree<A: GlobalAlloc>(pub A);

// SAFETY: every method forwards to `A` with the caller's pointer and layout unchanged; `dealloc`
// only writes inside the block it was given, which the caller still owns until `A::dealloc`.
unsafe impl<A: GlobalAlloc> GlobalAlloc for WipeOnFree<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract for `alloc` is passed through to `A`.
        unsafe { self.0.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as `alloc`.
        unsafe { self.0.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was returned by this allocator for `layout`, so it is valid for writes of
        // `layout.size()` bytes until it is freed. The bytes may never have been written, so the
        // slice is of `MaybeUninit<u8>`, never `u8`. `zeroize` writes volatile and fences, so the
        // stores are not removed as dead before the free.
        unsafe {
            std::slice::from_raw_parts_mut(ptr.cast::<MaybeUninit<u8>>(), layout.size()).zeroize();
            self.0.dealloc(ptr, layout);
        }
    }
}

#[cfg(test)]
mod tests;
