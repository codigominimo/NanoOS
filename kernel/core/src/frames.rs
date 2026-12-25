//! Physical frame allocator.
//!
//! A bitmap covers the first 4 GiB of physical address space.  Frames inside a
//! bootloader "usable" region are marked present; the kernel image and other
//! reserved ranges are then removed.  Frames below 1 MiB are never handed out
//! because real-mode data, the VGA window and firmware structures live there.

use crate::println;

pub const FRAME_SIZE: u64 = 4096;
pub const MAX_PHYSICAL: u64 = 4 * 1024 * 1024 * 1024;
pub const MAX_FRAMES: usize = (MAX_PHYSICAL / FRAME_SIZE) as usize;
const WORDS: usize = MAX_FRAMES / 64;

#[derive(Clone, Copy)]
pub struct FrameStats {
    pub total: u64,
    pub free: u64,
    pub used: u64,
    pub frame_size: u64,
}

pub struct FrameAllocator {
    present: [u64; WORDS],
    free: [u64; WORDS],
    managed: u64,
    free_count: u64,
    hint: usize,
}

impl FrameAllocator {
    pub const fn empty() -> Self {
        Self {
            present: [0; WORDS],
            free: [0; WORDS],
            managed: 0,
            free_count: 0,
            hint: 0,
        }
    }

    /// Mark usable ranges present, then remove reserved ranges (kernel image,
    /// boot structures, framebuffer, ...).
    pub fn init(&mut self, usable: &[(u64, u64)], reserved: &[(u64, u64)]) {
        self.present = [0; WORDS];
        self.free = [0; WORDS];
        self.managed = 0;
        self.free_count = 0;
        self.hint = 0;

        for &(base, length) in usable {
            let (first, last) = usable_range(base, length);
            for frame in first..last {
                self.mark_present(frame);
                self.mark_free(frame);
            }
        }

        for &(base, length) in reserved {
            let (first, last) = raw_range(base, length);
            for frame in first..last {
                self.clear_present(frame);
            }
        }
    }

    pub fn allocate(&mut self) -> Option<u64> {
        if self.free_count == 0 {
            return None;
        }

        let mut word = self.hint / 64;
        for _ in 0..WORDS {
            let bits = self.free[word];
            if bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let frame = word * 64 + bit;
                if frame < MAX_FRAMES {
                    self.free[word] &= !(1u64 << bit);
                    self.free_count -= 1;
                    self.hint = frame + 1;
                    if self.hint >= MAX_FRAMES {
                        self.hint = 0;
                    }
                    return Some(frame as u64 * FRAME_SIZE);
                }
            }
            word += 1;
            if word == WORDS {
                word = 0;
            }
        }
        None
    }

    /// Allocate `count` physically contiguous frames.  Used by the heap, which
    /// needs one linear block per growth step.  Returns the base address of the
    /// first frame.
    pub fn allocate_contiguous(&mut self, count: usize) -> Option<u64> {
        if count == 0 || count as u64 > self.free_count {
            return None;
        }

        let mut run = 0usize;
        let mut start = 0usize;
        let mut frame = self.hint;
        for _ in 0..MAX_FRAMES {
            if frame >= MAX_FRAMES {
                frame = 0;
            }
            if self.is_free(frame) {
                if run == 0 {
                    start = frame;
                }
                run += 1;
                if run == count {
                    for used in start..start + count {
                        self.free[used / 64] &= !(1u64 << (used % 64));
                    }
                    self.free_count -= count as u64;
                    self.hint = start + count;
                    if self.hint >= MAX_FRAMES {
                        self.hint = 0;
                    }
                    return Some(start as u64 * FRAME_SIZE);
                }
            } else {
                run = 0;
            }
            frame += 1;
        }
        None
    }

    pub fn deallocate(&mut self, address: u64) -> bool {
        if address % FRAME_SIZE != 0 {
            return false;
        }
        let frame = (address / FRAME_SIZE) as usize;
        if frame >= MAX_FRAMES || !self.is_present(frame) || self.is_free(frame) {
            return false;
        }
        self.set_free_bit(frame);
        self.free_count += 1;
        if frame < self.hint {
            self.hint = frame;
        }
        true
    }

    pub fn stats(&self) -> FrameStats {
        FrameStats {
            total: self.managed,
            free: self.free_count,
            used: self.managed - self.free_count,
            frame_size: FRAME_SIZE,
        }
    }

    fn is_present(&self, frame: usize) -> bool {
        self.present[frame / 64] & (1u64 << (frame % 64)) != 0
    }

    fn is_free(&self, frame: usize) -> bool {
        self.free[frame / 64] & (1u64 << (frame % 64)) != 0
    }

    fn mark_present(&mut self, frame: usize) {
        if !self.is_present(frame) {
            self.present[frame / 64] |= 1u64 << (frame % 64);
            self.managed += 1;
        }
    }

    fn mark_free(&mut self, frame: usize) {
        if self.is_present(frame) && !self.is_free(frame) {
            self.free[frame / 64] |= 1u64 << (frame % 64);
            self.free_count += 1;
        }
    }

    fn set_free_bit(&mut self, frame: usize) {
        self.free[frame / 64] |= 1u64 << (frame % 64);
    }

    fn clear_present(&mut self, frame: usize) {
        if self.is_free(frame) {
            self.free[frame / 64] &= !(1u64 << (frame % 64));
            self.free_count -= 1;
        }
        if self.is_present(frame) {
            self.present[frame / 64] &= !(1u64 << (frame % 64));
            self.managed -= 1;
        }
    }
}

fn usable_range(base: u64, length: u64) -> (usize, usize) {
    raw_range(base.max(0x10_0000), length)
}

fn raw_range(base: u64, length: u64) -> (usize, usize) {
    let end = base.saturating_add(length).min(MAX_PHYSICAL);
    if base >= end {
        return (0, 0);
    }
    let first = ((base + FRAME_SIZE - 1) / FRAME_SIZE) as usize;
    let last = (end / FRAME_SIZE) as usize;
    (first.min(MAX_FRAMES), last.min(MAX_FRAMES))
}

pub fn print_stats(stats: &FrameStats) {
    println!(
        "  Frames      : {} total, {} free, {} used ({} bytes each)",
        stats.total, stats.free, stats.used, stats.frame_size
    );
    println!(
        "  Managed RAM : {}",
        crate::memory::ByteSize(stats.total * stats.frame_size)
    );
}

/// Allocate up to 64 frames, print their addresses and free them again.
pub fn allocate_report(allocator: &mut FrameAllocator, count: usize) -> bool {
    let count = count.min(64);
    let mut frames = [0u64; 64];
    let mut allocated = 0usize;

    for slot in frames.iter_mut().take(count) {
        match allocator.allocate() {
            Some(address) => {
                *slot = address;
                allocated += 1;
            }
            None => {
                println!("  Allocator exhausted after {} frames.", allocated);
                break;
            }
        }
    }

    for (index, address) in frames.iter().take(allocated).enumerate() {
        println!("  frame {:>2}: {:#010x}", index, address);
    }

    let mut ok = true;
    for address in frames.iter().take(allocated) {
        if !allocator.deallocate(*address) {
            ok = false;
        }
    }

    println!(
        "  Allocated {} frame(s), freed {}.",
        allocated,
        if ok { "all" } else { "with errors" }
    );
    ok && allocated == count
}

/// Allocate frames, verify that they are real, writable memory, free them and
/// check reuse.  `physical_offset` is 0 when physical memory is identity
/// mapped (Legacy) and the HHDM base on Modern.
pub fn run_selftest(allocator: &mut FrameAllocator, physical_offset: u64) -> bool {
    const COUNT: usize = 8;
    let mut frames = [0u64; COUNT];
    let mut ok = true;

    for slot in frames.iter_mut() {
        match allocator.allocate() {
            Some(address) => *slot = address,
            None => {
                println!("  [3/26] frame allocator     : FAIL (exhausted)");
                return false;
            }
        }
    }

    for i in 0..COUNT {
        if frames[i] % FRAME_SIZE != 0 {
            ok = false;
        }
        for j in (i + 1)..COUNT {
            if frames[i] == frames[j] {
                ok = false;
            }
        }
    }

    for (index, address) in frames.iter().enumerate() {
        let pointer = (address + physical_offset) as *mut u32;
        unsafe { pointer.write_volatile(0xA5A5_0000 | index as u32) };
    }
    for (index, address) in frames.iter().enumerate() {
        let pointer = (address + physical_offset) as *const u32;
        let value = unsafe { pointer.read_volatile() };
        if value != (0xA5A5_0000 | index as u32) {
            ok = false;
        }
    }

    for address in frames {
        if !allocator.deallocate(address) {
            ok = false;
        }
    }

    let reused = allocator.allocate();
    let reused_ok = reused.map(|address| frames.contains(&address)).unwrap_or(false);
    if let Some(address) = reused {
        allocator.deallocate(address);
    }

    let passed = ok && reused_ok;
    println!(
        "  [3/26] frame allocator     : {} ({} frames, pattern verified, freed, {})",
        if passed { "PASS" } else { "FAIL" },
        COUNT,
        if reused_ok { "reused" } else { "not reused" }
    );
    passed
}

/// One-line summary used by the boot report.
pub fn summary(allocator: &FrameAllocator) -> FrameStats {
    allocator.stats()
}
