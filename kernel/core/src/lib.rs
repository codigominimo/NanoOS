//! Nano Core - architecture independent kernel support for Nano OS.
//!
//! This crate deliberately has no external dependencies.  It contains the
//! facilities shared by both Nano OS kernels: a serial console (with an
//! optional VGA text mirror for Legacy), descriptor tables and interrupt
//! handling, PIC/PIT programming, a physical frame allocator, page-table
//! management, a kernel heap, kernel tasks with a round-robin scheduler, CPUID
//! decoding, memory-map reporting and the serial shell.

#![no_std]

pub mod ata;
pub mod boot;
pub mod console;
pub mod cpu;
#[cfg(target_arch = "x86_64")]
pub mod desktop;
#[cfg(target_arch = "x86_64")]
pub mod packages;
pub mod crc32;
#[cfg(target_arch = "x86_64")]
#[cfg(target_arch = "x86_64")]
pub mod framebuffer;
#[cfg(target_arch = "x86_64")]
#[cfg(target_arch = "x86_64")]
mod font8x16;
pub mod frames;
pub mod heap;
pub mod input;
pub mod installer;
pub mod interrupts;
pub mod keyboard;
pub mod memory;
pub mod modules;
pub mod mouse;
pub mod paging;
pub mod pci;
pub mod port;
pub mod ramfs;
pub mod rtc;
pub mod selftest;
pub mod shell;
pub mod store;
pub mod sync;
pub mod task;
pub mod tmpfs;
pub mod user;

use core::panic::PanicInfo;

/// Human readable Nano OS version.  Kept in one place so both kernels report
/// exactly the same value.
pub const VERSION: &str = "0.30.0";

/// Stop the CPU forever.  Interrupts are disabled first so an interrupt cannot
/// wake the halted core.  Any queued serial bytes are flushed synchronously
/// first so the message that led here is never lost.
pub fn halt() -> ! {
    console::flush_tx();
    unsafe {
        loop {
            core::arch::asm!("cli; hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

/// Signal a successful headless boot to QEMU's `isa-debug-exit` device.
///
/// On real hardware port 0xF4 is not assigned by the architecture; the write is
/// ignored.  Running QEMU without the debug-exit device also ignores it.  The
/// interrupt-driven serial ring is flushed before the emulator exits.
pub fn test_exit(code: u8) -> ! {
    console::flush_tx();
    unsafe {
        port::outb(0xF4, code);
    }
    halt()
}

/// Common panic implementation.  Each kernel installs its own `#[panic_handler]`
/// because a `no_std` binary must own that symbol.
pub fn panic(info: &PanicInfo) -> ! {
    console::_print(format_args!("\r\n[PANIC] {}\r\n", info));
    halt()
}
