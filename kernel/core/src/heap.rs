//! Kernel heap allocator.
//!
//! The heap is a first-fit free-list allocator that grows in physically
//! contiguous frame runs obtained from the physical frame allocator.  Each
//! chunk is addressed through the architecture's physical-memory window
//! (identity on Legacy, the Limine HHDM on Modern).
//!
//! Free blocks store a [`FreeBlock`] header at their first byte.  An allocated
//! block stores a [`AllocHeader`] immediately before the returned pointer, so
//! `dealloc` can recover the original block start and size even when alignment
//! inserted padding.  Blocks are kept sorted by address and coalesced on free.
//!
//! The allocator is intentionally small: no per-CPU caches, no size classes and
//! no reentrancy from interrupt context.  A spin lock serialises normal kernel
//! callers; no interrupt handler allocates memory.

use core::alloc::Layout;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::frames::{FrameAllocator, FRAME_SIZE};

const HEADER_SIZE: usize = 2 * size_of::<usize>();
const MIN_BLOCK: usize = HEADER_SIZE + 16;
const INITIAL_FRAMES: usize = 64;
const GROW_FRAMES: usize = 64;
const MAX_BYTES: usize = 4 * 1024 * 1024;

#[repr(C)]
struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

#[repr(C)]
struct AllocHeader {
    block_start: usize,
    size: usize,
}

#[derive(Clone, Copy, Default)]
pub struct HeapStats {
    pub total: usize,
    pub used: usize,
    pub peak: usize,
    pub chunks: u32,
    pub allocations: u64,
    pub frees: u64,
}

struct Heap {
    head: *mut FreeBlock,
    allocator: *mut FrameAllocator,
    physical_offset: u64,
    total: usize,
    used: usize,
    peak: usize,
    chunks: u32,
    allocations: u64,
    frees: u64,
    lock: AtomicBool,
}

impl Heap {
    const fn empty() -> Self {
        Self {
            head: ptr::null_mut(),
            allocator: ptr::null_mut(),
            physical_offset: 0,
            total: 0,
            used: 0,
            peak: 0,
            chunks: 0,
            allocations: 0,
            frees: 0,
            lock: AtomicBool::new(false),
        }
    }

    fn lock(&self) {
        while self
            .lock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    fn unlock(&self) {
        self.lock.store(false, Ordering::Release);
    }

    unsafe fn insert(&mut self, start: usize, size: usize) {
        let mut previous: *mut FreeBlock = ptr::null_mut();
        let mut current = self.head;
        while !current.is_null() && (current as usize) < start {
            previous = current;
            current = (*current).next;
        }

        let node = start as *mut FreeBlock;
        (*node).size = size;
        (*node).next = current;

        if previous.is_null() {
            self.head = node;
        } else {
            (*previous).next = node;
        }

        // Merge with the following block when they touch.
        if !current.is_null() && start + size == current as usize {
            (*node).size += (*current).size;
            (*node).next = (*current).next;
        }

        // Merge with the preceding block when they touch.
        if !previous.is_null() && previous as usize + (*previous).size == start {
            (*previous).size += (*node).size;
            (*previous).next = (*node).next;
        }
    }

    unsafe fn grow(&mut self) -> bool {
        if self.allocator.is_null() || self.total >= MAX_BYTES {
            return false;
        }

        let mut frames = if self.chunks == 0 {
            INITIAL_FRAMES
        } else {
            GROW_FRAMES
        };
        let mut physical = None;
        while frames >= 1 {
            if let Some(address) = (*self.allocator).allocate_contiguous(frames) {
                physical = Some(address);
                break;
            }
            frames /= 2;
        }

        let Some(physical) = physical else {
            return false;
        };
        let start = (physical + self.physical_offset) as usize;
        let size = frames * FRAME_SIZE as usize;
        self.total += size;
        self.chunks += 1;
        self.insert(start, size);
        true
    }

    unsafe fn allocate(&mut self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(1);
        let align = layout.align().max(1);

        loop {
            let mut previous: *mut FreeBlock = ptr::null_mut();
            let mut current = self.head;

            while !current.is_null() {
                let start = current as usize;
                let block_size = (*current).size;
                let payload = align_up(start + HEADER_SIZE, align);
                let need = align_up(payload + size - start, 16);

                if need <= block_size {
                    let remainder = if block_size - need >= MIN_BLOCK {
                        let rest = start + need;
                        let node = rest as *mut FreeBlock;
                        (*node).size = block_size - need;
                        (*node).next = (*current).next;
                        Some(node)
                    } else {
                        None
                    };

                    let next = match remainder {
                        Some(node) => node,
                        None => (*current).next,
                    };
                    if previous.is_null() {
                        self.head = next;
                    } else {
                        (*previous).next = next;
                    }

                    let header = (payload - HEADER_SIZE) as *mut AllocHeader;
                    (*header).block_start = start;
                    (*header).size = if remainder.is_some() { need } else { block_size };

                    self.used += if remainder.is_some() { need } else { block_size };
                    self.peak = self.peak.max(self.used);
                    self.allocations += 1;
                    return payload as *mut u8;
                }

                previous = current;
                current = (*current).next;
            }

            if !self.grow() {
                return ptr::null_mut();
            }
        }
    }

    unsafe fn deallocate(&mut self, pointer: *mut u8) {
        if pointer.is_null() {
            return;
        }
        let header = (pointer as usize - HEADER_SIZE) as *const AllocHeader;
        let start = (*header).block_start;
        let size = (*header).size;
        if size == 0 || start == 0 {
            return;
        }
        self.used = self.used.saturating_sub(size);
        self.frees += 1;
        self.insert(start, size);
    }

    fn stats(&self) -> HeapStats {
        HeapStats {
            total: self.total,
            used: self.used,
            peak: self.peak,
            chunks: self.chunks,
            allocations: self.allocations,
            frees: self.frees,
        }
    }
}

static mut HEAP: Heap = Heap::empty();

fn heap() -> &'static mut Heap {
    unsafe { &mut *ptr::addr_of_mut!(HEAP) }
}

fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// Initialise the heap with an initial contiguous chunk.
///
/// `physical_offset` is 0 when physical memory is identity mapped (Legacy) and
/// the HHDM base on Modern.
pub fn init(allocator: &'static mut FrameAllocator, physical_offset: u64) -> bool {
    let heap = heap();
    heap.lock();
    heap.allocator = allocator as *mut FrameAllocator;
    heap.physical_offset = physical_offset;
    let ok = unsafe { heap.grow() };
    heap.unlock();
    ok
}

/// Allocate `size` bytes aligned to `align`.  Returns null when the heap is
/// exhausted or `align` is not a power of two.
pub fn alloc(size: usize, align: usize) -> *mut u8 {
    if align == 0 || !align.is_power_of_two() || align > FRAME_SIZE as usize {
        return ptr::null_mut();
    }
    let heap = heap();
    heap.lock();
    let pointer = unsafe { heap.allocate(Layout::from_size_align_unchecked(size.max(1), align)) };
    heap.unlock();
    pointer
}

/// Allocate a typed value on the heap.
pub fn alloc_layout(layout: Layout) -> *mut u8 {
    let heap = heap();
    heap.lock();
    let pointer = unsafe { heap.allocate(layout) };
    heap.unlock();
    pointer
}

/// Free a pointer returned by [`alloc`] or [`alloc_layout`].
pub fn dealloc(pointer: *mut u8) {
    let heap = heap();
    heap.lock();
    unsafe { heap.deallocate(pointer) };
    heap.unlock();
}

pub fn stats() -> HeapStats {
    let heap = heap();
    heap.lock();
    let stats = heap.stats();
    heap.unlock();
    stats
}

pub fn print_stats() {
    let stats = stats();
    crate::println!(
        "  Heap        : {} total, {} used, {} free, {} chunks",
        crate::memory::ByteSize(stats.total as u64),
        crate::memory::ByteSize(stats.used as u64),
        crate::memory::ByteSize((stats.total - stats.used) as u64),
        stats.chunks
    );
    crate::println!(
        "  Requests    : {} allocations, {} frees, peak {}",
        stats.allocations,
        stats.frees,
        crate::memory::ByteSize(stats.peak as u64)
    );
}

// ---------------------------------------------------------------------------
// Heap self-test
// ---------------------------------------------------------------------------

/// Exercise the heap with small, large and aligned requests and verify that
/// every byte is writable, that alignment is honoured and that freeing returns
/// the heap to its starting state.
pub fn run_selftest() -> bool {
    const SIZES: [usize; 3] = [32, 1024, 4096];
    let before = stats();
    let mut pointers = [ptr::null_mut::<u8>(); 3];
    let mut ok = true;

    for (index, size) in SIZES.iter().enumerate() {
        let pointer = alloc(*size, 16);
        if pointer.is_null() {
            ok = false;
            break;
        }
        if pointer as usize % 16 != 0 {
            ok = false;
        }
        pointers[index] = pointer;
        for offset in 0..*size {
            unsafe {
                pointer.add(offset).write_volatile((offset as u8).wrapping_add(index as u8));
            }
        }
        for offset in 0..*size {
            let expected = (offset as u8).wrapping_add(index as u8);
            if unsafe { pointer.add(offset).read_volatile() } != expected {
                ok = false;
            }
        }
    }

    // A task-sized request must be served from one contiguous chunk.
    let stack = alloc(crate::task::STACK_SIZE, 16);
    let stack_ok = !stack.is_null() && stack as usize % 16 == 0;
    if stack_ok {
        unsafe { stack.write_volatile(0x5A) };
    } else {
        ok = false;
    }

    for pointer in pointers {
        dealloc(pointer);
    }
    if stack_ok {
        dealloc(stack);
    }

    let after = stats();
    let balanced = after.used == before.used;

    let passed = ok && stack_ok && balanced;
    crate::println!(
        "  [5/23] heap allocator      : {} ({} + {} + {} + {} B, alignment verified, {})",
        if passed { "PASS" } else { "FAIL" },
        SIZES[0],
        SIZES[1],
        SIZES[2],
        crate::task::STACK_SIZE,
        if balanced { "balanced" } else { "leaked" }
    );
    passed
}
