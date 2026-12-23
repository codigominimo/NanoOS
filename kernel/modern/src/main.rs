//! Nano OS Modern - 64-bit x86-64 kernel (Phase 4).
//!
//! Boot protocol: Limine (base revision 6).  The kernel reports the platform
//! and hardware, installs descriptor tables, initialises 4-level paging, starts
//! the frame allocator and heap, brings up the local APIC timer and IOAPIC
//! (falling back to PIC/PIT), mirrors output to the linear framebuffer, routes
//! the PS/2 keyboard and runs the shell as a scheduled task.

#![no_std]
#![no_main]

use core::panic::PanicInfo;
use core::ptr;

use nano_core::frames::{self, FrameAllocator};
use nano_core::memory::{self, MemoryStats, RegionKind};
use nano_core::{boot, console, cpu, heap, interrupts, keyboard, mouse, paging, println, selftest, shell, task};

mod limine;

const MAX_RANGES: usize = 64;

static mut USABLE_RANGES: [(u64, u64); MAX_RANGES] = [(0, 0); MAX_RANGES];
static mut USABLE_COUNT: usize = 0;
static mut MEMORY_STATS: MemoryStats = MemoryStats::new();
static mut FRAME_ALLOCATOR: FrameAllocator = FrameAllocator::empty();

unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
}

core::arch::global_asm!(
    r#"
    .section .text.entry,"ax"
    .global _start
    .type _start,@function
_start:
    cli
    cld

    /* Zero .bss, which also contains the initial stack. */
    lea rdi, [rip + __bss_start]
    lea rcx, [rip + __bss_end]
    sub rcx, rdi
    xor eax, eax
    rep stosb

    lea rsp, [rip + __stack_top]
    xor rbp, rbp
    call kernel_main

1:
    cli
    hlt
    jmp 1b
    .size _start, . - _start
"#
);

#[no_mangle]
pub extern "C" fn kernel_main() -> ! {
    console::init();
    let framebuffer_ready = init_framebuffer();

    boot::print_banner("Modern", "x86-64 (64-bit)");
    boot::print_key_value("Arch", "x86-64 / AMD64 (64-bit)");
    boot::print_key_value("Boot", "Limine protocol (base revision 6)");
    boot::print_key_value("Kernel", "Nano Core 0.20.0");
    boot::print_key_value(
        "Display",
        if framebuffer_ready {
            "linear framebuffer console"
        } else {
            "serial only"
        },
    );

    if !limine::base_revision_supported() {
        println!();
        println!(
            "[ERROR] Bootloader does not support Limine base revision 6 (tag value {}).",
            limine::base_revision_requested()
        );
        println!("        Rebuild the ISO with the Limine version shipped in boot/limine/.");
        nano_core::halt();
    }

    report_platform();

    boot::print_section("CPU");
    cpu::print_cpu_info();

    boot::print_section("Physical memory map (Limine)");
    report_memory_map();

    boot::print_section("Graphics / address space");
    report_framebuffer();
    report_addresses();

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
    init_frame_allocator();

    boot::print_section("Virtual memory and heap");
    paging::init(allocator(), hhdm_offset());
    paging::print_status();
    if !heap::init(allocator(), hhdm_offset()) {
        println!("[ERROR] could not initialise the kernel heap");
        nano_core::halt();
    }
    heap::print_stats();

    boot::print_section("Persistent snapshot store");
    nano_core::store::print_status();

    boot::print_section("Timer and interrupt controller");
    let apic = interrupts::init_apic_timer();
    println!("  Tick source : {}", interrupts::timer_name());
    println!("  Frequency   : {} Hz", interrupts::frequency_hz());
    if !apic {
        println!("  Fallback    : PIC/PIT (IRQ0, vector 0x20)");
    }

    boot::print_section("Input and display");
    keyboard::init();
    mouse::init();
    let routed = interrupts::route_keyboard();
    keyboard::print_status();
    println!(
        "  Routing     : PS/2 IRQ1 -> vector 0x21 via {}",
        if apic { "IOAPIC" } else { "PIC" }
    );
    if !routed {
        println!("  [WARN] keyboard interrupt could not be routed");
    }
    let mouse_routed = interrupts::route_mouse();
    mouse::print_status();
    println!(
        "  Routing     : PS/2 mouse IRQ12 -> vector 0x2C via {}",
        if apic { "IOAPIC" } else { "PIC" }
    );
    if !mouse_routed {
        println!("  [WARN] mouse interrupt could not be routed");
    }
    let serial_routed = interrupts::route_serial();
    console::enable_rx_interrupt();
    println!(
        "  Serial      : COM1 IRQ4 -> vector 0x24 via {}, RX + THRE TX interrupts on",
        if apic { "IOAPIC" } else { "PIC" }
    );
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
    if framebuffer_ready && task::spawn("gui", gui_entry).is_none() {
        println!("[WARN] could not create the GUI task; windows will not refresh");
    }

    println!();
    println!("Nano OS Phase 20 ready");
    println!("Type 'help' for commands. Serial console is COM1 (115200 8N1).");
    task::start()
}

/// Background GUI task: drain pointer/key events every tick, recompose the
/// status windows ten times a second and leave the CPU to the idle task while
/// sleeping between frames.
fn gui_entry() {
    let mut ticks = 0u32;
    loop {
        task::sleep_ticks(1);
        nano_core::framebuffer::poll_input();
        ticks = ticks.wrapping_add(1);
        if ticks % 10 == 0 {
            nano_core::framebuffer::refresh();
        }
    }
}

/// Hand the Limine framebuffer to the text console.  Returns false when the
/// bootloader did not provide a usable RGB framebuffer.
fn init_framebuffer() -> bool {
    let Some(fb) = limine::framebuffer() else {
        return false;
    };
    nano_core::framebuffer::init(nano_core::framebuffer::Info {
        address: fb.address as usize,
        width: fb.width as usize,
        height: fb.height as usize,
        pitch: fb.pitch as usize,
        bpp: fb.bpp,
        red_mask_size: fb.red_mask_size,
        red_mask_shift: fb.red_mask_shift,
        green_mask_size: fb.green_mask_size,
        green_mask_shift: fb.green_mask_shift,
        blue_mask_size: fb.blue_mask_size,
        blue_mask_shift: fb.blue_mask_shift,
    })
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

fn hhdm_offset() -> u64 {
    limine::hhdm_offset().unwrap_or(0)
}

fn init_frame_allocator() {
    let mut reserved = [(0u64, 0u64); 8];
    let mut reserved_count = 0usize;

    let kernel_start = ptr::addr_of!(__kernel_start) as u64;
    let kernel_end = ptr::addr_of!(__kernel_end) as u64;
    if let Some(address) = limine::executable_address() {
        reserved[reserved_count] = (address.physical_base, kernel_end - kernel_start);
        reserved_count += 1;
    }

    if let Some(framebuffer) = limine::framebuffer() {
        let physical = (framebuffer.address as u64).saturating_sub(hhdm_offset());
        reserved[reserved_count] = (physical, framebuffer.pitch * framebuffer.height);
        reserved_count += 1;
    }

    let usable = unsafe { &*ptr::addr_of!(USABLE_RANGES) };
    let count = unsafe { *ptr::addr_of!(USABLE_COUNT) };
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
    frames::run_selftest(allocator(), hhdm_offset())
}

fn paging_selftest() -> bool {
    let (virtual_base, physical_base) = limine::executable_address()
        .map(|address| (address.virtual_base, address.physical_base))
        .unwrap_or((0, 0));
    paging::run_selftest(allocator(), hhdm_offset(), virtual_base, physical_base)
}

fn shell_selftest() -> bool {
    selftest::run(frame_selftest, paging_selftest)
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    nano_core::panic(info)
}

fn firmware_name(firmware_type: u64) -> &'static str {
    match firmware_type {
        0 => "x86 BIOS (legacy)",
        1 => "UEFI 32-bit",
        2 => "UEFI 64-bit",
        3 => "SBI",
        _ => "unknown",
    }
}

fn report_platform() {
    if let Some(name) = limine::bootloader_name() {
        let version = limine::bootloader_version().unwrap_or("");
        if version.is_empty() {
            boot::print_key_value("Bootloader", name);
        } else {
            println!("  {:<12}: {} {}", "Bootloader", name, version);
        }
    }

    match limine::firmware_type() {
        Some(value) => boot::print_key_value("Firmware", firmware_name(value)),
        None => boot::print_key_value("Firmware", "not reported"),
    }

    match limine::cmdline() {
        Some(cmdline) if !cmdline.is_empty() => boot::print_key_value("Cmdline", cmdline),
        _ => boot::print_key_value("Cmdline", "(none)"),
    }

    if let Some(offset) = limine::hhdm_offset() {
        println!("  {:<12}: {:#018x}", "HHDM offset", offset);
    }
}

fn report_memory_map() {
    let Some(response) = limine::memmap() else {
        println!("  [WARN] Limine did not provide a memory map.");
        return;
    };

    println!("  {} entries", response.entry_count);
    memory::print_header();

    let usable_ranges = ptr::addr_of_mut!(USABLE_RANGES);
    let mut usable_count = 0usize;
    let mut stats = MemoryStats::new();
    for index in 0..response.entry_count {
        let Some(entry) = limine::memmap_entry(response, index) else {
            println!("  [WARN] Null memory-map entry at index {}", index);
            break;
        };
        let kind = RegionKind::from_limine(entry.entry_type);
        memory::print_entry(index as u32, entry.base, entry.length, kind);
        stats.add(kind, entry.length);
        if kind == RegionKind::Usable && usable_count < MAX_RANGES {
            unsafe {
                (*usable_ranges)[usable_count] = (entry.base, entry.length);
            }
            usable_count += 1;
        }
    }

    unsafe {
        *ptr::addr_of_mut!(USABLE_COUNT) = usable_count;
        *ptr::addr_of_mut!(MEMORY_STATS) = stats;
    }

    println!();
    memory::print_stats(&stats);
}

fn report_framebuffer() {
    match limine::framebuffer() {
        Some(fb) => {
            println!(
                "  Framebuffer : {:#018x}  {}x{}  {} bpp  pitch {}",
                fb.address as usize, fb.width, fb.height, fb.bpp, fb.pitch
            );
            println!(
                "  Colour model: memory model {}, RGB masks {}/{}/{} shifts {}/{}/{}",
                fb.memory_model,
                fb.red_mask_size,
                fb.green_mask_size,
                fb.blue_mask_size,
                fb.red_mask_shift,
                fb.green_mask_shift,
                fb.blue_mask_shift
            );
            println!("  Nano GUI console owns this framebuffer (8x16 text cells).");
        }
        None => println!("  Framebuffer : not provided by the bootloader"),
    }
}

fn report_addresses() {
    if let Some(address) = limine::executable_address() {
        println!(
            "  Kernel      : physical {:#018x}, virtual {:#018x}",
            address.physical_base, address.virtual_base
        );
    }
}
