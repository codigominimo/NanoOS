//! 4-level paging for Nano OS Modern.
//!
//! Limine installs the initial tables and maps the kernel and the HHDM.  Nano
//! OS keeps those tables and adds a small mapper: intermediate tables are
//! allocated from the frame allocator and accessed through the HHDM.  The
//! self-test uses a dedicated scratch PML4 slot so live mappings are untouched.

use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::frames::FrameAllocator;

use super::{
    ADDRESS_MASK, HUGE_PAGE, NO_EXECUTE, PAGE_MASK, PRESENT, USER, USER_GUARD_PAGE, WRITABLE,
};

/// PML4 index 402.  Not used by the kernel image (511) or the HHDM (256).
pub const SCRATCH_BASE: u64 = 0xffff_c900_0000_0000;

static mut ALLOCATOR: *mut FrameAllocator = ptr::null_mut();
static mut PHYSICAL_OFFSET: u64 = 0;
static mut KERNEL_ROOT: u64 = 0;
static NX_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Enable IA32_EFER.NXE (bit 11) when CPUID advertises NX (bit 20 of
/// extended leaf 0x8000_0001 EDX).  Without NX, NX PTE bits are never set.
fn enable_nx() -> bool {
    unsafe {
        let max_extended = core::arch::x86_64::__cpuid_count(0x8000_0000, 0).eax;
        if max_extended < 0x8000_0001 {
            return false;
        }
        let features = core::arch::x86_64::__cpuid_count(0x8000_0001, 0).edx;
        if features & (1 << 20) == 0 {
            return false;
        }
        const IA32_EFER: u32 = 0xC000_0080;
        let low: u32;
        let high: u32;
        core::arch::asm!(
            "rdmsr",
            in("ecx") IA32_EFER,
            out("eax") low,
            out("edx") high,
            options(nostack, preserves_flags)
        );
        let enabled_low = low | (1 << 11);
        if enabled_low != low {
            core::arch::asm!(
                "wrmsr",
                in("ecx") IA32_EFER,
                in("eax") enabled_low,
                in("edx") high,
                options(nostack, preserves_flags)
            );
        }
        true
    }
}

pub fn nx_enabled() -> bool {
    NX_ACTIVE.load(Ordering::Relaxed)
}

pub fn init(allocator: &'static mut FrameAllocator, physical_offset: u64) -> bool {
    unsafe {
        *ptr::addr_of_mut!(ALLOCATOR) = allocator as *mut FrameAllocator;
        *ptr::addr_of_mut!(PHYSICAL_OFFSET) = physical_offset;
        *ptr::addr_of_mut!(KERNEL_ROOT) = read_cr3();
    }
    NX_ACTIVE.store(enable_nx(), Ordering::Relaxed);
    true
}

pub fn kernel_root() -> u64 {
    unsafe { *ptr::addr_of!(KERNEL_ROOT) }
}

pub fn phys_to_virt(physical_address: u64) -> u64 {
    physical_address + physical_offset()
}

pub fn allocate_frame() -> Option<u64> {
    let allocator = allocator();
    if allocator.is_null() {
        None
    } else {
        unsafe { (*allocator).allocate() }
    }
}

pub fn deallocate_frame(physical_address: u64) -> bool {
    let allocator = allocator();
    if allocator.is_null() {
        false
    } else {
        unsafe { (*allocator).deallocate(physical_address) }
    }
}

pub fn switch_to(root: u64) {
    let target = if root == 0 { kernel_root() } else { root };
    if target == 0 {
        return;
    }
    unsafe {
        core::arch::asm!("mov cr3, {}", in(reg) target, options(nostack));
    }
}

fn physical_offset() -> u64 {
    unsafe { *ptr::addr_of!(PHYSICAL_OFFSET) }
}

fn allocator() -> *mut FrameAllocator {
    unsafe { *ptr::addr_of!(ALLOCATOR) }
}

fn read_cr3() -> u64 {
    let value: u64;
    unsafe {
        core::arch::asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value & ADDRESS_MASK
}

fn read_cr0() -> u64 {
    let value: u64;
    unsafe {
        core::arch::asm!("mov {}, cr0", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn enabled() -> bool {
    read_cr0() & (1 << 31) != 0
}

unsafe fn table(physical_address: u64) -> *mut u64 {
    (physical_address + physical_offset()) as *mut u64
}

unsafe fn entry(table_address: u64, index: u64) -> u64 {
    ptr::read_volatile(table(table_address).add(index as usize))
}

unsafe fn set_entry(table_address: u64, index: u64, value: u64) {
    ptr::write_volatile(table(table_address).add(index as usize), value);
}

pub fn translate(virtual_address: u64) -> Option<u64> {
    if !enabled() {
        return Some(virtual_address);
    }

    unsafe {
        let pml4 = read_cr3();
        let pml4_entry = entry(pml4, (virtual_address >> 39) & 0x1FF);
        if pml4_entry & PRESENT == 0 {
            return None;
        }

        let pdpt = pml4_entry & ADDRESS_MASK;
        let pdpt_entry = entry(pdpt, (virtual_address >> 30) & 0x1FF);
        if pdpt_entry & PRESENT == 0 {
            return None;
        }
        if pdpt_entry & HUGE_PAGE != 0 {
            let base = pdpt_entry & 0x000F_FFFF_C000_0000;
            return Some(base + (virtual_address & 0x3FFF_FFFF));
        }

        let pd = pdpt_entry & ADDRESS_MASK;
        let pd_entry = entry(pd, (virtual_address >> 21) & 0x1FF);
        if pd_entry & PRESENT == 0 {
            return None;
        }
        if pd_entry & HUGE_PAGE != 0 {
            let base = pd_entry & 0x000F_FFFF_FFE0_0000;
            return Some(base + (virtual_address & 0x1F_FFFF));
        }

        let pt = pd_entry & ADDRESS_MASK;
        let pt_entry = entry(pt, (virtual_address >> 12) & 0x1FF);
        if pt_entry & PRESENT == 0 {
            return None;
        }
        Some((pt_entry & ADDRESS_MASK) + (virtual_address & 0xFFF))
    }
}

/// Return the next-level table, allocating and zeroing one when the entry is
/// empty.  Refuses to split a huge page.
unsafe fn ensure_table(parent: u64, index: u64) -> Option<u64> {
    let value = entry(parent, index);
    if value & PRESENT != 0 {
        if value & HUGE_PAGE != 0 {
            return None;
        }
        return Some(value & ADDRESS_MASK);
    }

    let allocator = allocator();
    if allocator.is_null() {
        return None;
    }
    let frame = (*allocator).allocate()?;
    let pointer = table(frame);
    for slot in 0..512 {
        ptr::write_volatile(pointer.add(slot), 0);
    }
    set_entry(parent, index, frame | PRESENT | WRITABLE);
    Some(frame)
}

pub fn map_page(virtual_address: u64, physical_address: u64, flags: u64) -> bool {
    if virtual_address & 0xFFF != 0
        || physical_address & 0xFFF != 0
        || !enabled()
    {
        return false;
    }

    unsafe {
        let pml4 = read_cr3();
        let Some(pdpt) = ensure_table(pml4, (virtual_address >> 39) & 0x1FF) else {
            return false;
        };
        let Some(pd) = ensure_table(pdpt, (virtual_address >> 30) & 0x1FF) else {
            return false;
        };
        let Some(pt) = ensure_table(pd, (virtual_address >> 21) & 0x1FF) else {
            return false;
        };

        set_entry(
            pt,
            (virtual_address >> 12) & 0x1FF,
            (physical_address & ADDRESS_MASK) | flags | PRESENT,
        );
    }
    invalidate(virtual_address);
    true
}

pub fn unmap_page(virtual_address: u64) -> Option<u64> {
    if virtual_address & 0xFFF != 0 || !enabled() {
        return None;
    }

    unsafe {
        let pml4 = read_cr3();
        let pml4_entry = entry(pml4, (virtual_address >> 39) & 0x1FF);
        if pml4_entry & PRESENT == 0 || pml4_entry & HUGE_PAGE != 0 {
            return None;
        }
        let pdpt_entry = entry(pml4_entry & ADDRESS_MASK, (virtual_address >> 30) & 0x1FF);
        if pdpt_entry & PRESENT == 0 || pdpt_entry & HUGE_PAGE != 0 {
            return None;
        }
        let pd_entry = entry(pdpt_entry & ADDRESS_MASK, (virtual_address >> 21) & 0x1FF);
        if pd_entry & PRESENT == 0 || pd_entry & HUGE_PAGE != 0 {
            return None;
        }
        let pt = pd_entry & ADDRESS_MASK;
        let index = (virtual_address >> 12) & 0x1FF;
        let pt_entry = entry(pt, index);
        if pt_entry & PRESENT == 0 {
            return None;
        }
        set_entry(pt, index, 0);
        invalidate(virtual_address);
        Some(pt_entry & ADDRESS_MASK)
    }
}

fn invalidate(virtual_address: u64) {
    unsafe {
        core::arch::asm!("invlpg [{}]", in(reg) virtual_address, options(nostack, preserves_flags));
    }
}

/// Describe a mapped user page in the 4-level address space `root`.
pub fn user_page(root: u64, virtual_address: u64) -> Option<super::UserPage> {
    if !enabled() || root == 0 || root == kernel_root() || virtual_address >= 0x0000_8000_0000_0000 {
        return None;
    }
    unsafe {
        let mut table_physical = root & ADDRESS_MASK;
        for shift in [39u32, 30, 21] {
            let index = ((virtual_address >> shift) & 0x1FF) as u64;
            let current = entry(table_physical, index);
            if current & PRESENT == 0 || current & USER == 0 || current & HUGE_PAGE != 0 {
                return None;
            }
            table_physical = current & ADDRESS_MASK;
        }
        let index = ((virtual_address >> 12) & 0x1FF) as u64;
        let leaf = entry(table_physical, index);
        if leaf & PRESENT == 0 || leaf & USER == 0 {
            return None;
        }
        Some(super::UserPage {
            physical: (leaf & ADDRESS_MASK) + (virtual_address & 0xFFF),
            writable: leaf & WRITABLE != 0,
            executable: !nx_enabled() || leaf & NO_EXECUTE == 0,
        })
    }
}

/// Remove one user page from `root` and return its physical frame.
pub fn unmap_user_page(root: u64, virtual_address: u64) -> Option<u64> {
    if !enabled()
        || root == 0
        || root == kernel_root()
        || virtual_address >= 0x0000_8000_0000_0000
        || virtual_address & 0xFFF != 0
    {
        return None;
    }
    unsafe {
        let mut table_physical = root & ADDRESS_MASK;
        for shift in [39u32, 30, 21] {
            let index = ((virtual_address >> shift) & 0x1FF) as u64;
            let current = entry(table_physical, index);
            if current & PRESENT == 0 || current & USER == 0 || current & HUGE_PAGE != 0 {
                return None;
            }
            table_physical = current & ADDRESS_MASK;
        }
        let leaf_table = table_physical;
        let leaf_index = (virtual_address >> 12) & 0x1FF;
        let leaf = entry(leaf_table, leaf_index);
        if leaf & PRESENT == 0 || leaf & USER == 0 {
            return None;
        }
        set_entry(leaf_table, leaf_index, 0);
        if root == read_cr3() {
            invalidate(virtual_address);
        }
        Some(leaf & ADDRESS_MASK)
    }
}

/// Create an empty user address space that shares the kernel mappings.
pub fn create_address_space() -> Option<u64> {
    if !enabled() {
        return None;
    }
    let allocator = allocator();
    if allocator.is_null() {
        return None;
    }
    unsafe {
        let root = (*allocator).allocate()?;
        let new_root = table(root);
        for slot in 0..512 {
            ptr::write_volatile(new_root.add(slot), 0);
        }
        let kernel = table(kernel_root());
        for slot in 256..512 {
            ptr::write_volatile(new_root.add(slot), ptr::read_volatile(kernel.add(slot)));
        }
        Some(root)
    }
}

/// Map one 4 KiB user page into `root`, allocating intermediate tables.
pub fn map_user_page(
    root: u64,
    virtual_address: u64,
    physical_address: u64,
    writable: bool,
    executable: bool,
) -> bool {
    if !enabled()
        || virtual_address & 0xFFF != 0
        || physical_address & 0xFFF != 0
        || virtual_address >= 0x0000_8000_0000_0000
        || virtual_address == USER_GUARD_PAGE
    {
        return false;
    }
    let allocator = allocator();
    if allocator.is_null() {
        return false;
    }
    unsafe {
        let mut table_physical = root & ADDRESS_MASK;
        for shift in [39u32, 30, 21] {
            let index = ((virtual_address >> shift) & 0x1FF) as usize;
            let parent = table(table_physical);
            let current = ptr::read_volatile(parent.add(index));
            if current & PRESENT == 0 {
                let Some(frame) = (*allocator).allocate() else {
                    return false;
                };
                let child = table(frame);
                for slot in 0..512 {
                    ptr::write_volatile(child.add(slot), 0);
                }
                ptr::write_volatile(parent.add(index), frame | PRESENT | WRITABLE | USER);
                table_physical = frame;
            } else {
                if current & HUGE_PAGE != 0 {
                    return false;
                }
                if current & USER == 0 {
                    ptr::write_volatile(parent.add(index), current | USER);
                }
                table_physical = current & ADDRESS_MASK;
            }
        }
        let leaf_table = table(table_physical);
        let leaf_index = ((virtual_address >> 12) & 0x1FF) as usize;
        let mut flags = PRESENT | USER;
        if writable {
            flags |= WRITABLE;
        }
        if !executable && nx_enabled() {
            flags |= NO_EXECUTE;
        }
        ptr::write_volatile(
            leaf_table.add(leaf_index),
            (physical_address & ADDRESS_MASK) | flags,
        );
        if root == read_cr3() {
            invalidate(virtual_address);
        }
    }
    true
}

/// Release all user pages and page tables below the low half of `root`.
pub fn destroy_address_space(root: u64) {
    if root == 0 || root == kernel_root() || !enabled() {
        return;
    }
    let allocator = allocator();
    if allocator.is_null() {
        return;
    }
    unsafe {
        let pml4 = table(root);
        for slot in 0..256 {
            let pml4_entry = ptr::read_volatile(pml4.add(slot));
            if pml4_entry & PRESENT == 0 || pml4_entry & HUGE_PAGE != 0 {
                continue;
            }
            let pdpt = pml4_entry & ADDRESS_MASK;
            let pdpt_table = table(pdpt);
            for pdpt_slot in 0..512 {
                let pdpt_entry = ptr::read_volatile(pdpt_table.add(pdpt_slot));
                if pdpt_entry & PRESENT == 0 || pdpt_entry & HUGE_PAGE != 0 {
                    continue;
                }
                let pd = pdpt_entry & ADDRESS_MASK;
                let pd_table = table(pd);
                for pd_slot in 0..512 {
                    let pd_entry = ptr::read_volatile(pd_table.add(pd_slot));
                    if pd_entry & PRESENT == 0 || pd_entry & HUGE_PAGE != 0 {
                        continue;
                    }
                    let pt = pd_entry & ADDRESS_MASK;
                    let pt_table = table(pt);
                    for pt_slot in 0..512 {
                        let pte = ptr::read_volatile(pt_table.add(pt_slot));
                        if pte & PRESENT != 0 {
                            (*allocator).deallocate(pte & ADDRESS_MASK);
                        }
                    }
                    (*allocator).deallocate(pt);
                }
                (*allocator).deallocate(pd);
            }
            (*allocator).deallocate(pdpt);
        }
        (*allocator).deallocate(root);
    }
}

pub fn print_status() {
    crate::println!(
        "  Paging      : {} (4-level, CR3 {:#018x}, HHDM {:#018x})",
        if enabled() { "enabled" } else { "disabled" },
        read_cr3(),
        physical_offset()
    );
}

pub fn run_selftest(
    allocator: &'static mut FrameAllocator,
    physical_offset: u64,
    kernel_virtual: u64,
    kernel_physical: u64,
) -> bool {
    let _ = physical_offset;
    let kernel_ok =
        kernel_virtual != 0 && translate(kernel_virtual) == Some(kernel_physical & PAGE_MASK);

    let Some(frame) = allocator.allocate() else {
        crate::println!("  [4/25] paging              : FAIL (no frame for the scratch page)");
        return false;
    };

    let mapped = map_page(SCRATCH_BASE, frame, WRITABLE);
    let mut data_ok = false;
    let mut translation_ok = false;
    let mut unmapped_ok = false;

    if mapped {
        let pointer = SCRATCH_BASE as *mut u64;
        unsafe {
            pointer.write_volatile(0xDEAD_BEEF_1234_5678);
            data_ok = pointer.read_volatile() == 0xDEAD_BEEF_1234_5678;
        }
        translation_ok = translate(SCRATCH_BASE) == Some(frame);
        unmapped_ok = unmap_page(SCRATCH_BASE) == Some(frame);
    }

    let freed = allocator.deallocate(frame);
    let passed = kernel_ok && mapped && data_ok && translation_ok && unmapped_ok && freed;

    crate::println!(
        "  [4/25] paging              : {} (4-level, kernel {}, scratch page {})",
        if passed { "PASS" } else { "FAIL" },
        if kernel_ok { "mapped" } else { "unmapped" },
        if mapped && data_ok && translation_ok && unmapped_ok {
            "mapped/unmapped"
        } else {
            "error"
        }
    );
    passed
}
