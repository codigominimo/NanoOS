//! Nano OS Legacy - 32-bit i686 kernel (Phase 4).
//!
//! Boot protocol: Multiboot2.  The kernel validates the hand-off, reports the
//! architecture, CPU and physical memory map, installs the GDT/TSS/IDT, enables
//! 32-bit PAE identity paging, starts the PIT, initialises the frame allocator
//! and heap, mirrors output to VGA text, routes the PS/2 keyboard, creates the
//! idle and shell tasks and starts the round-robin scheduler.

#![no_std]
#![no_main]

use core::panic::PanicInfo;
use core::ptr;

use nano_core::frames::{self, FrameAllocator};
use nano_core::memory::{self, MemoryStats, RegionKind};
use nano_core::{boot, console, cpu, heap, interrupts, keyboard, mouse, paging, println, selftest, shell, task};

const MULTIBOOT2_BOOTLOADER_MAGIC: u32 = 0x36d7_6289;
const MAX_RANGES: usize = 64;

static mut USABLE_RANGES: [(u64, u64); MAX_RANGES] = [(0, 0); MAX_RANGES];
static mut USABLE_COUNT: usize = 0;
static mut MEMORY_STATS: MemoryStats = MemoryStats::new();
static mut FRAME_ALLOCATOR: FrameAllocator = FrameAllocator::empty();

unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
}

// Multiboot2 information request tag: cmdline, bootloader name, basic meminfo,
// memory map, framebuffer and ELF sections.
core::arch::global_asm!(
    r#"
    .section .multiboot_header,"a"
    .align 8
mb_header_start:
    .long 0xE85250D6
    .long 0
    .long mb_header_end - mb_header_start
    .long -(0xE85250D6 + 0 + (mb_header_end - mb_header_start))

    /* Information request tag: cmdline, bootloader name, basic meminfo,
       memory map, framebuffer and ELF sections.  Six u32 requests keep the
       tag 8-byte aligned (8 + 6 * 4 = 32). */
    .short 1, 0
    .long 32
    .long 1, 2, 4, 6, 8, 9

    /* End tag */
    .short 0, 0
    .long 8
mb_header_end:

    .section .text.entry,"ax"
    .global _start
    .type _start,@function
_start:
    cli
    cld
    mov esi, eax
    mov edx, ebx

    /* Zero .bss (including the stack) before Rust code runs. */
    lea edi, [__bss_start]
    lea ecx, [__bss_end]
    sub ecx, edi
    xor eax, eax
    rep stosb

    lea esp, [__stack_top]
    xor ebp, ebp
    push edx
    push esi
    call kernel_main

1:
    cli
    hlt
    jmp 1b
    .size _start, . - _start
"#
);

#[no_mangle]
pub extern "C" fn kernel_main(magic: u32, info: u32) -> ! {
    console::init();
    console::enable_vga_text();

    boot::print_banner("Legacy", "i686 (32-bit)");
    boot::print_key_value("Arch", "i686 / x86 (32-bit)");
    boot::print_key_value("Boot", "Multiboot2");
    boot::print_key_value("Kernel", "Nano Core 0.26.0");

    if magic != MULTIBOOT2_BOOTLOADER_MAGIC {
        println!(
            "[ERROR] Bad Multiboot2 magic: {:#010x} (expected {:#010x})",
            magic, MULTIBOOT2_BOOTLOADER_MAGIC
        );
        nano_core::halt();
    }

    let info_ptr = info as *const u8;
    if info == 0 {
        println!("[ERROR] Multiboot2 information pointer is NULL");
        nano_core::halt();
    }

    unsafe {
        report_bootloader(info_ptr);
        report_platform(info_ptr);
    }

    boot::print_section("CPU");
    cpu::print_cpu_info();

    boot::print_section("Physical memory map (Multiboot2)");
    unsafe {
        report_memory_map(info_ptr);
    }

    unsafe {
        interrupts::init();
    }
    nano_core::rtc::init();

    boot::print_section("Descriptors and interrupts");
    println!("  GDT / TSS   : loaded (code 0x08, data 0x10, TSS 0x18)");
    println!("  IDT         : 256 gates, exceptions and IRQs 0x20-0x2F installed");
    println!("  PIC         : remapped to vectors 0x20-0x2F, IRQ0/IRQ1 unmasked");
    println!("  PIT         : {} Hz", interrupts::frequency_hz());
    interrupts::enable();
    println!("  Interrupts  : enabled");

    boot::print_section("Frame allocator");
    unsafe {
        init_frame_allocator(info_ptr);
    }

    boot::print_section("Virtual memory and heap");
    if !paging::init(allocator(), 0) {
        println!("[ERROR] could not enable paging");
        nano_core::halt();
    }
    paging::print_status();
    if !heap::init(allocator(), 0) {
        println!("[ERROR] could not initialise the kernel heap");
        nano_core::halt();
    }
    heap::print_stats();

    boot::print_section("Hardware detection");
    nano_core::modules::detect(false);

    boot::print_section("Input and display");
    keyboard::init();
    mouse::init();
    let routed = interrupts::route_keyboard();
    keyboard::print_status();
    println!("  Routing     : PS/2 IRQ1 -> vector 0x21 via PIC");
    if !routed {
        println!("  [WARN] keyboard interrupt could not be routed");
    }
    let mouse_routed = interrupts::route_mouse();
    mouse::print_status();
    println!("  Routing     : PS/2 mouse IRQ12 -> vector 0x2C via PIC");
    if !mouse_routed {
        println!("  [WARN] mouse interrupt could not be routed");
    }
    let serial_routed = interrupts::route_serial();
    console::enable_rx_interrupt();
    println!("  Serial      : COM1 IRQ4 -> vector 0x24 via PIC, RX + THRE TX interrupts on");
    if !serial_routed {
        println!("  [WARN] serial interrupt could not be routed");
    }
    console::print_display_status();

    boot::print_section("Kernel tasks");
    println!(
        "  Scheduler   : round-robin, quantum 1 tick ({} ms)",
        1000 / interrupts::frequency_hz()
    );
    println!(
        "  Stacks      : {} KiB per task (heap), {} slots",
        task::STACK_SIZE / 1024,
        task::MAX_TASKS
    );
    println!("  Blocking    : yield, sleep-until-tick, FIFO/timed wait queues, per-task join, sleeping/timed-lock mutex, orphan reaper, reap, idle task");
    if task::spawn_idle("idle", task::idle_loop).is_none() {
        println!("[ERROR] could not create the idle task");
        nano_core::halt();
    }
    if task::spawn("shell", shell_entry).is_none() {
        println!("[ERROR] could not create the shell task");
        nano_core::halt();
    }


    boot::print_section("Modules");
    let command_line = unsafe { command_line(info_ptr) };
    nano_core::modules::activate(command_line);
    if nano_core::modules::active("core.store") {
        nano_core::store::print_status();
    }

    println!();
    println!("Nano OS Phase 26 ready");
    println!("Type 'help' for commands. Serial console is COM1 (115200 8N1).");
    task::start()
}

fn shell_entry() {
    shell::run(&SHELL_HOOKS)
}

static SHELL_HOOKS: shell::Hooks = shell::Hooks {
    cpu: shell_cpu,
    memory: shell_memory,
    frames: shell_frames,
    allocate: shell_allocate,
    selftest: shell_selftest,
};

fn allocator() -> &'static mut FrameAllocator {
    unsafe { &mut *ptr::addr_of_mut!(FRAME_ALLOCATOR) }
}

unsafe fn init_frame_allocator(info: *const u8) {
    let kernel_start = ptr::addr_of!(__kernel_start) as u64;
    let kernel_end = ptr::addr_of!(__kernel_end) as u64;

    let mut reserved = [(0u64, 0u64); 4];
    let mut reserved_count = 0usize;
    reserved[reserved_count] = (kernel_start, kernel_end - kernel_start);
    reserved_count += 1;

    let info_size = read_u32(info) as u64;
    reserved[reserved_count] = (info as u64, info_size);
    reserved_count += 1;

    let usable = &*ptr::addr_of!(USABLE_RANGES);
    let count = *ptr::addr_of!(USABLE_COUNT);
    let allocator = allocator();
    allocator.init(&usable[..count], &reserved[..reserved_count]);
    frames::print_stats(&allocator.stats());
}

fn shell_cpu() {
    cpu::print_cpu_info();
}

fn shell_memory() {
    let stats = unsafe { &*ptr::addr_of!(MEMORY_STATS) };
    memory::print_stats(stats);
}

fn shell_frames() {
    frames::print_stats(&allocator().stats());
}

fn shell_allocate(count: usize) {
    frames::allocate_report(allocator(), count);
}

fn frame_selftest() -> bool {
    frames::run_selftest(allocator(), 0)
}

fn paging_selftest() -> bool {
    paging::run_selftest(allocator(), 0, 0, 0)
}

fn shell_selftest() -> bool {
    selftest::run(frame_selftest, paging_selftest)
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    nano_core::panic(info)
}

unsafe fn read_u32(address: *const u8) -> u32 {
    ptr::read_unaligned(address as *const u32)
}

unsafe fn read_u64(address: *const u8) -> u64 {
    ptr::read_unaligned(address as *const u64)
}

unsafe fn read_str(address: *const u8, max_len: usize) -> &'static str {
    let mut len = 0;
    while len < max_len && *address.add(len) != 0 {
        len += 1;
    }
    core::str::from_utf8(core::slice::from_raw_parts(address, len)).unwrap_or("<invalid UTF-8>")
}

/// Walk the Multiboot2 tag list, invoking `f` for every tag.
unsafe fn for_each_tag(info: *const u8, mut f: impl FnMut(u32, *const u8, u32)) {
    let total_size = read_u32(info) as usize;
    if total_size < 16 {
        return;
    }

    let mut offset = 8usize;
    while offset + 8 <= total_size {
        let tag = info.add(offset);
        let kind = read_u32(tag);
        let size = read_u32(tag.add(4)) as usize;
        if kind == 0 || size < 8 || offset + size > total_size {
            break;
        }
        f(kind, tag, size as u32);
        offset += (size + 7) & !7;
    }
}

/// The Multiboot2 command line (tag 1), or an empty string.
unsafe fn command_line(info: *const u8) -> &'static str {
    let mut line = "";
    for_each_tag(info, |kind, tag, size| {
        if kind == 1 {
            line = read_str(tag.add(8), size as usize - 8);
        }
    });
    line
}

unsafe fn report_bootloader(info: *const u8) {
    let mut loader_reported = false;
    let mut cmdline_reported = false;

    for_each_tag(info, |kind, tag, size| match kind {
        1 => {
            let text = read_str(tag.add(8), size as usize - 8);
            if text.is_empty() {
                boot::print_key_value("Cmdline", "(none)");
            } else {
                boot::print_key_value("Cmdline", text);
            }
            cmdline_reported = true;
        }
        // Multiboot2 information tag 2 is the boot loader name; tag 5 is the
        // BIOS boot device tag.
        2 => {
            let text = read_str(tag.add(8), size as usize - 8);
            boot::print_key_value("Bootloader", text);
            loader_reported = true;
        }
        _ => {}
    });

    if !loader_reported {
        boot::print_key_value("Bootloader", "Multiboot2-compatible loader");
    }
    if !cmdline_reported {
        boot::print_key_value("Cmdline", "(none)");
    }
}

unsafe fn report_platform(info: *const u8) {
    for_each_tag(info, |kind, tag, size| match kind {
        4 => {
            if size >= 16 {
                let lower_kib = read_u32(tag.add(8));
                let upper_kib = read_u32(tag.add(12));
                println!();
                println!("Basic memory (Multiboot2):");
                println!(
                    "  Lower memory: {} KiB   Upper memory: {} KiB",
                    lower_kib, upper_kib
                );
            }
        }
        8 => {
            if size >= 32 {
                let address = read_u64(tag.add(8));
                let pitch = read_u32(tag.add(16));
                let width = read_u32(tag.add(20));
                let height = read_u32(tag.add(24));
                let bpp = *tag.add(28);
                let framebuffer_type = *tag.add(29);
                println!();
                println!("Framebuffer (Multiboot2):");
                println!(
                    "  {}x{} @ {} bpp, pitch {}, address {:#018x}, type {}",
                    width, height, bpp, pitch, address, framebuffer_type
                );
                println!("  (VGA text mirror active; the Nano GUI console is Modern-only.)");
            }
        }
        _ => {}
    });
}

unsafe fn report_memory_map(info: *const u8) {
    let mut found = false;
    let mut stats = MemoryStats::new();
    let usable_ranges = ptr::addr_of_mut!(USABLE_RANGES);
    let mut usable_count = 0usize;

    for_each_tag(info, |kind, tag, size| {
        if kind != 6 || size < 16 {
            return;
        }
        let entry_size = read_u32(tag.add(8)) as usize;
        let entry_version = read_u32(tag.add(12));
        if entry_size < 24 {
            println!("  [ERROR] Invalid Multiboot2 mmap entry size {}", entry_size);
            return;
        }

        let entry_count = (size as usize - 16) / entry_size;
        println!(
            "  {} entries, entry size {}, version {}",
            entry_count, entry_size, entry_version
        );
        memory::print_header();

        let mut index = 0u32;
        for entry_index in 0..entry_count {
            let entry = tag.add(16 + entry_index * entry_size);
            let base = read_u64(entry);
            let length = read_u64(entry.add(8));
            let region_type = read_u32(entry.add(16));
            let region_kind = RegionKind::from_multiboot(region_type);
            memory::print_entry(index, base, length, region_kind);
            stats.add(region_kind, length);
            if region_kind == RegionKind::Usable && usable_count < MAX_RANGES {
                (*usable_ranges)[usable_count] = (base, length);
                usable_count += 1;
            }
            index += 1;
        }
        found = true;
    });

    *ptr::addr_of_mut!(USABLE_COUNT) = usable_count;
    *ptr::addr_of_mut!(MEMORY_STATS) = stats;

    if !found {
        println!("  [WARN] Bootloader did not provide a memory map.");
        return;
    }

    println!();
    memory::print_stats(&stats);
}
