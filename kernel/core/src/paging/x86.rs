//! 32-bit PAE paging for Nano OS Legacy.
//!
//! The kernel runs identity mapped.  Four page directories cover 4 GiB with
//! 2 MiB pages, which is enough for every physical address the frame allocator
//! can return and for the VGA window and framebuffer reported by Multiboot2.

use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use super::{
    ADDRESS_MASK, HUGE_PAGE, NO_EXECUTE, PRESENT, USER, USER_GUARD_PAGE, USER_WINDOW_BASE,
    USER_WINDOW_END, WRITABLE,
};

#[repr(C, align(4096))]
#[derive(Clone, Copy)]
struct PageTable([u64; 512]);

impl PageTable {
    const fn new() -> Self {
        Self([0; 512])
    }
}

static mut PDPT: PageTable = PageTable::new();
static mut PDS: [PageTable; 4] = [PageTable::new(); 4];
static mut KERNEL_ROOT: u64 = 0;
static mut ALLOCATOR: *mut crate::frames::FrameAllocator = ptr::null_mut();
static NX_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Enable IA32_EFER.NXE when CPUID advertises the NX feature (bit 20 of
/// extended leaf 0x8000_0001 EDX).  Without NX, NX PTE bits are never set.
fn enable_nx() -> bool {
    unsafe {
        let max_extended = core::arch::x86::__cpuid_count(0x8000_0000, 0).eax;
        if max_extended < 0x8000_0001 {
            return false;
        }
        let features = core::arch::x86::__cpuid_count(0x8000_0001, 0).edx;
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

fn allocator() -> Option<&'static mut crate::frames::FrameAllocator> {
    unsafe {
        let pointer = *ptr::addr_of!(ALLOCATOR);
        if pointer.is_null() {
            None
        } else {
            Some(&mut *pointer)
        }
    }
}

pub fn init(
    allocator_pointer: &'static mut crate::frames::FrameAllocator,
    _physical_offset: u64,
) -> bool {
    unsafe {
        *ptr::addr_of_mut!(ALLOCATOR) = allocator_pointer as *mut crate::frames::FrameAllocator;
        let pdpt = &mut *ptr::addr_of_mut!(PDPT);
        let pds = &mut *ptr::addr_of_mut!(PDS);

        for (index, pd) in pds.iter_mut().enumerate() {
            pdpt.0[index] = (ptr::addr_of!(*pd) as usize as u64) | PRESENT | WRITABLE;

            for (slot, entry) in pd.0.iter_mut().enumerate() {
                let physical = ((index * 512 + slot) as u64) * 0x20_0000;
                *entry = physical | PRESENT | WRITABLE | HUGE_PAGE;
            }
        }

        let mut cr4: u32;
        core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nostack, preserves_flags));
        cr4 |= 1 << 5; // PAE
        core::arch::asm!("mov cr4, {}", in(reg) cr4, options(nostack));

        NX_ACTIVE.store(enable_nx(), Ordering::Relaxed);

        let pdpt_address = ptr::addr_of!(PDPT) as usize as u32;
        core::arch::asm!("mov cr3, {}", in(reg) pdpt_address, options(nostack));

        let mut cr0: u32;
        core::arch::asm!("mov {}, cr0", out(reg) cr0, options(nostack, preserves_flags));
        cr0 |= 1 << 31; // PG
        core::arch::asm!("mov cr0, {}", in(reg) cr0, options(nostack));

        // Fetch the next instruction through the new tables.
        core::arch::asm!("jmp 2f", "2:", options(nostack));
        *ptr::addr_of_mut!(KERNEL_ROOT) = read_cr3();
    }
    true
}

pub fn kernel_root() -> u64 {
    unsafe { *ptr::addr_of!(KERNEL_ROOT) }
}

pub fn phys_to_virt(physical_address: u64) -> u64 {
    physical_address
}

pub fn allocate_frame() -> Option<u64> {
    allocator()?.allocate()
}

pub fn deallocate_frame(physical_address: u64) -> bool {
    match allocator() {
        Some(allocator) => allocator.deallocate(physical_address),
        None => false,
    }
}

pub fn switch_to(root: u64) {
    let target = if root == 0 { kernel_root() } else { root };
    if target == 0 {
        return;
    }
    let value = target as u32;
    unsafe {
        core::arch::asm!("mov cr3, {}", in(reg) value, options(nostack));
    }
}

/// Create a per-process PAE address space.
///
/// Kernel memory stays identity mapped with supervisor 2 MiB pages.  The 2 MiB
/// window at `0x2000_0000` is split into 4 KiB pages so user pages can be
/// mapped individually with the U/S bit; the window lies above the RAM size
/// used by the 32-bit target, so it never aliases kernel-accessible frames.
pub fn create_address_space() -> Option<u64> {
    let Some(allocator) = allocator() else {
        return None;
    };
    unsafe {
        let pdpt_frame = (*allocator).allocate()?;
        let mut pd_frames = [0u64; 4];
        for frame in pd_frames.iter_mut() {
            match (*allocator).allocate() {
                Some(value) => *frame = value,
                None => {
                    for allocated in pd_frames.iter().filter(|value| **value != 0) {
                        (*allocator).deallocate(*allocated);
                    }
                    (*allocator).deallocate(pdpt_frame);
                    return None;
                }
            }
        }
        let pt_frame = match (*allocator).allocate() {
            Some(value) => value,
            None => {
                for frame in pd_frames {
                    (*allocator).deallocate(frame);
                }
                (*allocator).deallocate(pdpt_frame);
                return None;
            }
        };

        let pt = pt_frame as *mut u64;
        // Start with an empty page table: only paragraphs explicitly mapped
        // by the ELF loader or the stack mapper become user-accessible.  The
        // guard page and unused window slots stay non-present.
        for slot in 0..512 {
            ptr::write_volatile(pt.add(slot), 0);
        }

        let pdpt = pdpt_frame as *mut u64;
        for (pd_index, pd_frame) in pd_frames.iter().enumerate() {
            let pd = *pd_frame as *mut u64;
            for slot in 0..512 {
                if pd_index == 0 && slot == 256 {
                    ptr::write_volatile(pd.add(slot), pt_frame | PRESENT | WRITABLE | USER);
                } else {
                    let physical = ((pd_index * 512 + slot) as u64) * 0x20_0000;
                    ptr::write_volatile(
                        pd.add(slot),
                        physical | PRESENT | WRITABLE | HUGE_PAGE,
                    );
                }
            }
            let mut pdpt_flags = PRESENT | WRITABLE;
            if pd_index == 0 {
                pdpt_flags |= USER;
            }
            ptr::write_volatile(pdpt.add(pd_index), *pd_frame | pdpt_flags);
        }
        Some(pdpt_frame)
    }
}

/// Map one 4 KiB page inside the user window of `root`.
pub fn map_user_page(
    root: u64,
    virtual_address: u64,
    physical_address: u64,
    writable: bool,
    executable: bool,
) -> bool {
    if virtual_address < 0x2000_0000
        || virtual_address >= 0x2020_0000
        || virtual_address == USER_GUARD_PAGE
        || virtual_address & 0xFFF != 0
        || physical_address & 0xFFF != 0
        || root == 0
    {
        return false;
    }
    unsafe {
        let pdpt = root as *mut u64;
        let pdpt_entry = ptr::read_volatile(pdpt);
        if pdpt_entry & PRESENT == 0 {
            return false;
        }
        let pd = (pdpt_entry & ADDRESS_MASK) as *mut u64;
        let pd_entry = ptr::read_volatile(pd.add(256));
        if pd_entry & PRESENT == 0 || pd_entry & HUGE_PAGE != 0 {
            return false;
        }
        let pt = (pd_entry & ADDRESS_MASK) as *mut u64;
        let index = ((virtual_address >> 12) & 0x1FF) as usize;
        let mut flags = PRESENT | USER;
        if writable {
            flags |= WRITABLE;
        }
        if !executable && nx_enabled() {
            flags |= NO_EXECUTE;
        }
        ptr::write_volatile(
            pt.add(index),
            (physical_address & ADDRESS_MASK) | flags,
        );
        if root == read_cr3() {
            let address = virtual_address as u32;
            core::arch::asm!(
                "invlpg [{}]",
                in(reg) address,
                options(nostack, preserves_flags)
            );
        }
    }
    true
}

/// Describe a mapped user page in the PAE address space `root`.
pub fn user_page(root: u64, virtual_address: u64) -> Option<super::UserPage> {
    if root == 0
        || virtual_address < USER_WINDOW_BASE
        || virtual_address >= USER_WINDOW_END
        || virtual_address == USER_GUARD_PAGE
    {
        return None;
    }
    unsafe {
        let pdpt = root as *const u64;
        let pdpt_index = ((virtual_address >> 30) & 3) as usize;
        let pdpte = read_u64(pdpt.add(pdpt_index) as u64);
        if pdpte & PRESENT == 0 || pdpte & USER == 0 || pdpte & HUGE_PAGE != 0 {
            return None;
        }
        let pd = (pdpte & ADDRESS_MASK) as *const u64;
        let pd_index = ((virtual_address >> 21) & 0x1FF) as usize;
        let pde = read_u64(pd.add(pd_index) as u64);
        if pde & PRESENT == 0 || pde & USER == 0 || pde & HUGE_PAGE != 0 {
            return None;
        }
        let pt = (pde & ADDRESS_MASK) as *const u64;
        let pt_index = ((virtual_address >> 12) & 0x1FF) as usize;
        let pte = read_u64(pt.add(pt_index) as u64);
        if pte & PRESENT == 0 || pte & USER == 0 {
            return None;
        }
        Some(super::UserPage {
            physical: (pte & ADDRESS_MASK) + (virtual_address & 0xFFF),
            writable: pte & WRITABLE != 0,
            executable: !nx_enabled() || pte & NO_EXECUTE == 0,
        })
    }
}

/// Remove one user page from `root` and return its physical frame.
pub fn unmap_user_page(root: u64, virtual_address: u64) -> Option<u64> {
    if root == 0
        || virtual_address < USER_WINDOW_BASE
        || virtual_address >= USER_WINDOW_END
        || virtual_address == USER_GUARD_PAGE
        || virtual_address & 0xFFF != 0
    {
        return None;
    }
    unsafe {
        let pdpt = root as *const u64;
        let pdpte = read_u64(pdpt.add(0) as u64);
        if pdpte & PRESENT == 0 || pdpte & USER == 0 || pdpte & HUGE_PAGE != 0 {
            return None;
        }
        let pd = (pdpte & ADDRESS_MASK) as *const u64;
        let pde = read_u64(pd.add(256) as u64);
        if pde & PRESENT == 0 || pde & USER == 0 || pde & HUGE_PAGE != 0 {
            return None;
        }
        let pt = (pde & ADDRESS_MASK) as *mut u64;
        let pt_index = ((virtual_address >> 12) & 0x1FF) as usize;
        let pte = read_u64(pt.add(pt_index) as u64);
        if pte & PRESENT == 0 || pte & USER == 0 {
            return None;
        }
        ptr::write_volatile(pt.add(pt_index), 0);
        if root == read_cr3() {
            let address = virtual_address as u32;
            core::arch::asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags));
        }
        Some(pte & ADDRESS_MASK)
    }
}

/// Free the user pages and page tables of a Legacy address space.
pub fn destroy_address_space(root: u64) {
    if root == 0 || root == kernel_root() {
        return;
    }
    let Some(allocator) = allocator() else {
        return;
    };
    unsafe {
        let pdpt = root as *mut u64;
        for pd_index in 0..4 {
            let pd_entry = ptr::read_volatile(pdpt.add(pd_index));
            if pd_entry & PRESENT == 0 {
                continue;
            }
            let pd = (pd_entry & ADDRESS_MASK) as *mut u64;
            for slot in 0..512 {
                let entry = ptr::read_volatile(pd.add(slot));
                if entry & PRESENT == 0 || entry & HUGE_PAGE != 0 {
                    continue;
                }
                let pt = (entry & ADDRESS_MASK) as *mut u64;
                for pt_slot in 0..512 {
                    let pte = ptr::read_volatile(pt.add(pt_slot));
                    if pte & PRESENT != 0 && pte & USER != 0 {
                        (*allocator).deallocate(pte & ADDRESS_MASK);
                    }
                }
                (*allocator).deallocate(entry & ADDRESS_MASK);
            }
            (*allocator).deallocate(pd_entry & ADDRESS_MASK);
        }
        (*allocator).deallocate(root);
    }
}

pub fn enabled() -> bool {
    let cr0: u32;
    unsafe {
        core::arch::asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
    }
    cr0 & (1 << 31) != 0
}

fn pae_enabled() -> bool {
    let cr4: u32;
    unsafe {
        core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    cr4 & (1 << 5) != 0
}

fn read_cr3() -> u64 {
    let value: u32;
    unsafe {
        core::arch::asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value as u64
}

unsafe fn read_u64(address: u64) -> u64 {
    ptr::read_volatile(address as *const u64)
}

pub fn translate(virtual_address: u64) -> Option<u64> {
    if !enabled() {
        return Some(virtual_address);
    }

    let pdpt = read_cr3() & ADDRESS_MASK;
    let pdpt_index = ((virtual_address >> 30) & 3) as usize;
    let pdpte = unsafe { read_u64(pdpt + (pdpt_index * 8) as u64) };
    if pdpte & PRESENT == 0 {
        return None;
    }

    let pd = pdpte & ADDRESS_MASK;
    let pd_index = ((virtual_address >> 21) & 0x1FF) as usize;
    let pde = unsafe { read_u64(pd + (pd_index * 8) as u64) };
    if pde & PRESENT == 0 {
        return None;
    }

    if pde & HUGE_PAGE != 0 {
        let base = pde & 0x000F_FFFF_FFE0_0000;
        return Some(base + (virtual_address & 0x1F_FFFF));
    }

    let pt = pde & ADDRESS_MASK;
    let pt_index = ((virtual_address >> 12) & 0x1FF) as usize;
    let pte = unsafe { read_u64(pt + (pt_index * 8) as u64) };
    if pte & PRESENT == 0 {
        return None;
    }
    Some((pte & ADDRESS_MASK) + (virtual_address & 0xFFF))
}

pub fn map_page(_virtual_address: u64, _physical_address: u64, _flags: u64) -> bool {
    false
}

pub fn unmap_page(_virtual_address: u64) -> Option<u64> {
    None
}

pub fn print_status() {
    crate::println!(
        "  Paging      : {} (PAE {}, 4 GiB identity, 2 MiB pages)",
        if enabled() { "enabled" } else { "disabled" },
        if pae_enabled() { "on" } else { "off" }
    );
}

pub fn run_selftest(
    _allocator: &'static mut crate::frames::FrameAllocator,
    _physical_offset: u64,
    _kernel_virtual: u64,
    _kernel_physical: u64,
) -> bool {
    let passed = enabled()
        && pae_enabled()
        && translate(0x10_0000) == Some(0x10_0000)
        && translate(0xB_8000) == Some(0xB_8000)
        && translate(0x8000_0000) == Some(0x8000_0000);

    crate::println!(
        "  [4/25] paging              : {} (PAE, 4 GiB identity, 2 MiB pages)",
        if passed { "PASS" } else { "FAIL" }
    );
    passed
}
