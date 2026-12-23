//! Paging support.
//!
//! Legacy (i686) enables 32-bit PAE paging with 2 MiB pages and a complete
//! identity map of the first 4 GiB.  That keeps every physical address the
//! kernel already uses (kernel image, boot information, VGA, framebuffer and
//! heap frames) valid without relocating anything.
//!
//! Modern (x86-64) keeps the 4-level tables installed by Limine.  It can walk
//! them, map and unmap 4 KiB pages, and allocate intermediate tables from the
//! frame allocator through the HHDM.  A dedicated scratch PML4 slot is used by
//! the self-test so the live kernel mappings are never disturbed.

pub const PAGE_SIZE: u64 = 4096;
pub const PAGE_MASK: u64 = !(PAGE_SIZE - 1);

pub const PRESENT: u64 = 1 << 0;
pub const WRITABLE: u64 = 1 << 1;
pub const USER: u64 = 1 << 2;
pub const WRITE_THROUGH: u64 = 1 << 3;
pub const NO_CACHE: u64 = 1 << 4;
pub const HUGE_PAGE: u64 = 1 << 7;
/// Execute-disable bit shared by PAE (with NX enabled) and 4-level paging.
pub const NO_EXECUTE: u64 = 1 << 63;
/// Physical-address bits in a page-table entry.  Unlike `PAGE_MASK`, this
/// excludes flag bits such as NX in bit 63.
pub const ADDRESS_MASK: u64 = 0x000F_FFFF_FFFF_F000;

#[cfg(target_arch = "x86")]
mod x86;
#[cfg(target_arch = "x86_64")]
mod x86_64;

#[cfg(target_arch = "x86")]
use x86 as arch;
#[cfg(target_arch = "x86_64")]
use x86_64 as arch;

/// Base and end of the fixed virtual window where user ELF segments and
/// stacks are mapped.  Both editions use the same 2 MiB region; Legacy splits
/// that window out of its identity map with 4 KiB pages.
pub const USER_WINDOW_BASE: u64 = 0x2000_0000;
pub const USER_WINDOW_END: u64 = 0x2020_0000;
pub const USER_STACK_TOP: u64 = USER_WINDOW_END - PAGE_SIZE;
pub const USER_STACK_PAGES: usize = 4;
/// Explicit unmapped guard page directly below the four-page user stack.
pub const USER_GUARD_PAGE: u64 =
    USER_STACK_TOP - (USER_STACK_PAGES as u64) * PAGE_SIZE - PAGE_SIZE;
/// Base of the per-process growable heap.  ELF segments must end below this
/// address; the heap grows upward and stops at the guard page.
pub const USER_HEAP_BASE: u64 = 0x2010_0000;
/// Exclusive upper bound of the heap (the guard page itself is never mapped).
pub const USER_HEAP_LIMIT: u64 = USER_GUARD_PAGE;

/// Permissions and translation of one mapped user page.
#[derive(Clone, Copy)]
pub struct UserPage {
    pub physical: u64,
    pub writable: bool,
    pub executable: bool,
}

/// Prepare paging for the platform.  Legacy installs its own tables; Modern
/// only records the frame allocator and the HHDM offset.
pub fn init(allocator: &'static mut crate::frames::FrameAllocator, physical_offset: u64) -> bool {
    arch::init(allocator, physical_offset)
}

pub fn enabled() -> bool {
    arch::enabled()
}

/// Translate a virtual address in the active tables to a physical address.
pub fn translate(virtual_address: u64) -> Option<u64> {
    arch::translate(virtual_address)
}

/// Describe a mapped user page in `root` (present, user-accessible leaf).
pub fn user_page(root: u64, virtual_address: u64) -> Option<UserPage> {
    arch::user_page(root, virtual_address)
}

/// Unmap one user page from `root` and return its physical frame.
pub fn unmap_user_page(root: u64, virtual_address: u64) -> Option<u64> {
    arch::unmap_user_page(root, virtual_address)
}

/// Map one 4 KiB page.  Modern only.
pub fn map_page(virtual_address: u64, physical_address: u64, flags: u64) -> bool {
    arch::map_page(virtual_address, physical_address, flags)
}

/// Unmap one 4 KiB page and return the physical address it pointed to.
pub fn unmap_page(virtual_address: u64) -> Option<u64> {
    arch::unmap_page(virtual_address)
}

pub fn kernel_root() -> u64 {
    arch::kernel_root()
}

/// Switch address spaces.  `root == 0` selects the kernel page tables.
pub fn switch_to(root: u64) {
    arch::switch_to(root)
}

pub fn phys_to_virt(physical_address: u64) -> u64 {
    arch::phys_to_virt(physical_address)
}

pub fn allocate_frame() -> Option<u64> {
    arch::allocate_frame()
}

pub fn deallocate_frame(physical_address: u64) -> bool {
    arch::deallocate_frame(physical_address)
}

pub fn create_address_space() -> Option<u64> {
    arch::create_address_space()
}

/// Deep-copy the mapped user pages of `source_root` into a fresh address
/// space.  Every present page in the user window (except the guard page) gets
/// a new physical frame with the same contents and permissions.  On any
/// allocation or mapping failure the partial copy is destroyed and `None` is
/// returned, leaving the source address space untouched.
pub fn clone_address_space(source_root: u64) -> Option<u64> {
    if source_root == 0 || source_root == kernel_root() {
        return None;
    }
    let new_root = create_address_space()?;
    let mut page = USER_WINDOW_BASE;
    while page < USER_WINDOW_END {
        if page != USER_GUARD_PAGE {
            if let Some(info) = user_page(source_root, page) {
                let Some(frame) = allocate_frame() else {
                    destroy_address_space(new_root);
                    return None;
                };
                let source = phys_to_virt(info.physical & PAGE_MASK) as *const u8;
                let destination = phys_to_virt(frame) as *mut u8;
                unsafe {
                    core::ptr::copy_nonoverlapping(source, destination, PAGE_SIZE as usize);
                }
                if !map_user_page(
                    new_root,
                    page,
                    frame,
                    info.writable,
                    info.executable,
                ) {
                    deallocate_frame(frame);
                    destroy_address_space(new_root);
                    return None;
                }
            }
        }
        page += PAGE_SIZE;
    }
    Some(new_root)
}

pub fn map_user_page(
    root: u64,
    virtual_address: u64,
    physical_address: u64,
    writable: bool,
    executable: bool,
) -> bool {
    arch::map_user_page(root, virtual_address, physical_address, writable, executable)
}

/// Whether the CPU has NX enabled for user page tables.
pub fn nx_enabled() -> bool {
    arch::nx_enabled()
}

pub fn destroy_address_space(root: u64) {
    arch::destroy_address_space(root)
}

pub fn print_status() {
    arch::print_status();
}

/// Platform paging self-test.  `kernel_virtual` and `kernel_physical` are the
/// Limine executable addresses on Modern and are ignored on Legacy.
pub fn run_selftest(
    allocator: &'static mut crate::frames::FrameAllocator,
    physical_offset: u64,
    kernel_virtual: u64,
    kernel_physical: u64,
) -> bool {
    arch::run_selftest(allocator, physical_offset, kernel_virtual, kernel_physical)
}
