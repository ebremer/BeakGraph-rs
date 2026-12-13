//! A global allocator that keeps some freed large blocks for the next
//! allocation of the same size: [`KeepLargeBlocks`].
//!
//! A build compresses each long string of a dictionary as a zstd frame, and
//! the compressor (`ruzstd`) allocates a buffer of some 130 KB for every
//! frame and frees it at once. On Windows the process heap gives a freed
//! block that large back to the system as soon as it holds much free memory,
//! as a build's does, so every frame commits pages, faults them in and
//! decommits them again; a decommit stops every thread of the process to
//! flush its address translations, so on many threads the frames take ten
//! times as long as on one. Keeping a few such blocks makes the next frame's
//! buffer a block already in hand. The command line tool installs it:
//!
//! ```ignore
//! #[global_allocator]
//! static GLOBAL: beakgraph::alloc::KeepLargeBlocks = beakgraph::alloc::KeepLargeBlocks;
//! ```
//!
//! Every block it hands out is the system allocator's, of the very layout
//! asked for, so what it keeps it may hand out again for that layout and
//! give back to the system at any time.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;

/// The sizes of block kept: from 64 KiB to 1 MiB.
const SMALLEST: usize = 64 << 10;
const LARGEST: usize = 1 << 20;
/// At most this many blocks, and these many bytes, kept at once.
const SLOTS: usize = 64;
const BUDGET: usize = 32 << 20;

/// The blocks kept: size, alignment and address of each.
struct Kept {
    blocks: [(usize, usize, usize); SLOTS],
    len: usize,
    bytes: usize,
}

static KEPT: Mutex<Kept> = Mutex::new(Kept { blocks: [(0, 0, 0); SLOTS], len: 0, bytes: 0 });

/// The system allocator, which keeps up to 64 freed blocks of 64 KiB to 1 MiB
/// (32 MiB in all) and hands one out again for an allocation of its exact
/// size and alignment (see the module's documentation for why).
pub struct KeepLargeBlocks;

impl KeepLargeBlocks {
    /// A kept block for `layout`, taken out of the store.
    fn take(layout: Layout) -> Option<*mut u8> {
        if !(SMALLEST..=LARGEST).contains(&layout.size()) {
            return None;
        }
        // Never wait: another thread holding the store means the system allocates.
        let mut kept = KEPT.try_lock().ok()?;
        let len = kept.len;
        let i = kept.blocks[..len].iter().position(|&(size, align, _)| size == layout.size() && align == layout.align())?;
        let (size, _, address) = kept.blocks[i];
        kept.blocks[i] = kept.blocks[len - 1];
        kept.len -= 1;
        kept.bytes -= size;
        Some(address as *mut u8)
    }

    /// Whether `ptr`, a block of `layout`, was kept rather than freed.
    fn keep(ptr: *mut u8, layout: Layout) -> bool {
        if !(SMALLEST..=LARGEST).contains(&layout.size()) {
            return false;
        }
        let Ok(mut kept) = KEPT.try_lock() else { return false };
        if kept.len == SLOTS || kept.bytes + layout.size() > BUDGET {
            return false;
        }
        let len = kept.len;
        kept.blocks[len] = (layout.size(), layout.align(), ptr as usize);
        kept.len += 1;
        kept.bytes += layout.size();
        true
    }
}

// SAFETY: every pointer handed out is one `System` allocated for the same
// layout (a kept block was allocated, and kept, with that very size and
// alignment), so `System` may free or reallocate any of them, and no block
// is handed out twice: one is in the store or in use, never both.
unsafe impl GlobalAlloc for KeepLargeBlocks {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        match Self::take(layout) {
            Some(ptr) => ptr,
            // SAFETY: the caller's contract for `layout` is passed on.
            None => unsafe { System.alloc(layout) },
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        match Self::take(layout) {
            Some(ptr) => {
                // SAFETY: the block holds `layout.size()` bytes and is ours alone.
                unsafe { std::ptr::write_bytes(ptr, 0, layout.size()) };
                ptr
            }
            // SAFETY: as in `alloc`.
            None => unsafe { System.alloc_zeroed(layout) },
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if !Self::keep(ptr, layout) {
            // SAFETY: `ptr` is a block of `layout` from `System` (see above).
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `ptr` is a block of `layout` from `System` (see above).
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_freed_large_block_is_handed_out_again_for_its_layout() {
        let a = KeepLargeBlocks;
        let layout = Layout::from_size_align(130 * 1024 + 7, 8).unwrap();
        // SAFETY: allocations of a non-zero size, each freed once with its layout.
        unsafe {
            let p = a.alloc(layout);
            assert!(!p.is_null());
            p.write(42);
            a.dealloc(p, layout);
            // Another thread of the tests may take it first; when not, it is this one.
            let q = a.alloc_zeroed(layout);
            assert!(!q.is_null());
            assert!(std::slice::from_raw_parts(q, layout.size()).iter().all(|&b| b == 0), "zeroed when asked");
            a.dealloc(q, layout);
            let small = Layout::from_size_align(100, 8).unwrap();
            let s = a.alloc(small);
            a.dealloc(s, small);
            let grown = a.realloc(a.alloc(layout), layout, 2 << 20);
            a.dealloc(grown, Layout::from_size_align(2 << 20, 8).unwrap());
        }
    }
}
