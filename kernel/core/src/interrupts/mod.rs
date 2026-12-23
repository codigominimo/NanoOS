//! Descriptor tables, interrupt controllers and the periodic timer.
//!
//! Each architecture module installs its own GDT, TSS and IDT and forwards
//! interrupts to [`dispatch`].  The 8259 PIC and 8254 PIT programming is shared
//! because both targets use the same legacy hardware.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[cfg(target_arch = "x86")]
mod x86;
#[cfg(target_arch = "x86_64")]
mod x86_64;
#[cfg(target_arch = "x86_64")]
mod apic;

#[cfg(target_arch = "x86")]
use x86 as arch;
#[cfg(target_arch = "x86_64")]
use x86_64 as arch;

/// PIT tick rate.  1_193_182 / 100 = 11_931, an error below 0.01 %.
pub const TIMER_HZ: u32 = 100;

static TICKS: AtomicU32 = AtomicU32::new(0);
static TICKS_HIGH: AtomicU32 = AtomicU32::new(0);
static BREAKPOINT_HIT: AtomicBool = AtomicBool::new(false);

pub fn ticks() -> u32 {
    TICKS.load(Ordering::Relaxed)
}

/// 64-bit monotonic timer tick counter.
///
/// The low 32 bits live in [`ticks`]; the high half is advanced by the timer
/// when the low half wraps (about every 497 days at 100 Hz).  Reading the pair
/// disables interrupts for the two loads so a tick cannot split the value.
pub fn ticks64() -> u64 {
    let restore = enabled();
    disable();
    let high = TICKS_HIGH.load(Ordering::Acquire);
    let low = TICKS.load(Ordering::Relaxed);
    if restore {
        enable();
    }
    ((high as u64) << 32) | low as u64
}

pub fn frequency_hz() -> u32 {
    TIMER_HZ
}

/// Name of the active periodic tick source.
pub fn timer_name() -> &'static str {
    if apic_active() {
        "APIC timer"
    } else {
        "PIC/PIT timer"
    }
}

#[cfg(target_arch = "x86_64")]
pub fn init_apic_timer() -> bool {
    apic::init()
}

#[cfg(target_arch = "x86")]
pub fn init_apic_timer() -> bool {
    false
}

#[cfg(target_arch = "x86_64")]
fn apic_active() -> bool {
    apic::active()
}

#[cfg(target_arch = "x86")]
fn apic_active() -> bool {
    false
}

#[cfg(target_arch = "x86_64")]
fn apic_eoi() {
    apic::eoi();
}

#[cfg(target_arch = "x86")]
fn apic_eoi() {}

/// Route IRQ1 (PS/2 keyboard, vector 0x21) to the CPU.  On Modern with an
/// active local APIC the IOAPIC redirection entry is programmed (edge
/// triggered, like the 8259 wiring) and the 8259 stays masked; otherwise the
/// PIC line is unmasked.  The shell also polls the controller, so input never
/// depends on an edge being delivered.
pub fn route_keyboard() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if apic_active() {
            return apic::route_irq(1, 33, false);
        }
    }
    unsafe {
        pic::unmask(1);
    }
    true
}

/// Route IRQ12 (PS/2 auxiliary/mouse, vector 0x2C) to the CPU.
pub fn route_mouse() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if apic_active() {
            return apic::route_irq(12, 44, false);
        }
    }
    unsafe {
        // IRQ12 arrives through the slave 8259, which needs the cascade line.
        pic::unmask(2);
        pic::unmask(12);
    }
    true
}

/// Route IRQ4 (COM1 receive and THRE transmit, vector 0x24) to the CPU,
/// mirroring [`route_keyboard`]: IOAPIC pin 4 on Modern, PIC line 4 on Legacy.
pub fn route_serial() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if apic_active() {
            return apic::route_irq(4, 36, false);
        }
    }
    unsafe {
        pic::unmask(4);
    }
    true
}

/// Install descriptor tables and program the PIC and PIT.  Interrupts stay
/// disabled until [`enable`] is called.
pub unsafe fn init() {
    arch::init();
    pic::init();
    pit::init(TIMER_HZ);
}

#[inline]
pub fn enable() {
    unsafe {
        core::arch::asm!("sti", options(nomem, nostack, preserves_flags));
    }
}

/// Point the TSS ring-0 stack at `top`; called by the scheduler on switches.
pub fn set_kernel_stack(top: u64) {
    arch::set_kernel_stack(top);
}

#[inline]
pub fn disable() {
    unsafe {
        core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
    }
}

/// Whether maskable interrupts are currently enabled (EFLAGS.IF).
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub fn enabled() -> bool {
    #[cfg(target_arch = "x86")]
    let flags: u32;
    #[cfg(target_arch = "x86_64")]
    let flags: u64;
    unsafe {
        #[cfg(target_arch = "x86")]
        core::arch::asm!("pushfd; pop {}", out(reg) flags, options(nomem, nostack));
        #[cfg(target_arch = "x86_64")]
        core::arch::asm!("pushfq; pop {}", out(reg) flags, options(nomem, nostack));
    }
    flags & (1 << 9) != 0
}

#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
pub fn enabled() -> bool {
    false
}

fn on_timer_tick() {
    let previous = TICKS.fetch_add(1, Ordering::Relaxed);
    if previous == u32::MAX {
        TICKS_HIGH.fetch_add(1, Ordering::Release);
    }
}

/// Busy-wait until `count` timer ticks have elapsed.  Returns false if the
/// tick counter does not advance (for example when interrupts are disabled),
/// so a self-test can fail instead of hanging forever.
pub fn wait_ticks(count: u32) -> bool {
    let start = ticks();
    let mut spins: u64 = 0;
    while ticks().wrapping_sub(start) < count {
        spins += 1;
        if spins > 400_000_000 {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// Execute `int3` and report whether the IDT handler ran.
pub fn test_breakpoint() -> bool {
    BREAKPOINT_HIT.store(false, Ordering::Relaxed);
    unsafe {
        core::arch::asm!("int3", options(nostack, preserves_flags));
    }
    BREAKPOINT_HIT.load(Ordering::Relaxed)
}

fn note_breakpoint() {
    BREAKPOINT_HIT.store(true, Ordering::Relaxed);
}

/// Common C entry point called by the assembly stubs with a pointer to the
/// saved register frame.
pub(crate) fn dispatch(frame_address: usize, vector: u32, error: u32, instruction_pointer: u64) {
    match vector {
        3 => note_breakpoint(),
        32..=47 => {
            if vector == 32 {
                on_timer_tick();
            }
            // Every deliverable on the local APIC must be acknowledged there,
            // whatever the vector: leaving an in-service bit set blocks the
            // timer and all lower-or-equal priority interrupts.  With the 8259
            // in charge the PIC gets the EOI instead.
            if apic_active() {
                apic_eoi();
            } else {
                unsafe {
                    pic::eoi(vector - 32);
                }
            }
            if vector == 32 {
                crate::rtc::on_tick();
                crate::input::poll_devices();
                crate::mouse::poll();
                crate::task::on_timer(frame_address);
            }
            if vector == 33 {
                crate::keyboard::on_irq();
                crate::input::notify();
            }
            if vector == 36 {
                crate::console::on_irq();
                crate::input::notify();
            }
            if vector == 44 {
                crate::mouse::on_irq();
            }
        }
        // System call gate (DPL 3).
        128 => arch::on_syscall(frame_address),
        // Spurious local APIC interrupt: no EOI is required.
        0xFF => {}
        0..=31 => {
            // An exception raised while executing ring-3 code terminates only
            // that user task.  The kernel switches back to its own address
            // space, records a negative (fault) exit status, wakes joiners and
            // parks until the timer schedules the next task.  Kernel faults
            // still stop the machine.
            if arch::frame_from_user(frame_address) && crate::task::current_is_user() {
                let fault_address = if vector == 14 { arch::fault_address() } else { 0 };
                crate::task::terminate_user_fault(vector, error, instruction_pointer, fault_address);
            }
            crate::println!();
            crate::println!(
                "[EXCEPTION] vector {} (error {:#010x}) at {:#018x}",
                vector,
                error,
                instruction_pointer
            );
            crate::println!("System halted.");
            crate::halt();
        }
        _ => {
            crate::println!();
            crate::println!("[INTERRUPT] unexpected vector {}", vector);
            crate::println!("System halted.");
            crate::halt();
        }
    }
}

mod pic {
    use crate::port::{io_wait, outb};

    const MASTER: u16 = 0x20;
    const SLAVE: u16 = 0xA0;

    /// Remap the 8259 pair to vectors 0x20..0x2F and unmask IRQ0 (PIT) and
    /// IRQ1 (keyboard).
    pub unsafe fn init() {
        outb(MASTER, 0x11);
        io_wait();
        outb(SLAVE, 0x11);
        io_wait();
        outb(MASTER + 1, 0x20);
        io_wait();
        outb(SLAVE + 1, 0x28);
        io_wait();
        outb(MASTER + 1, 0x04);
        io_wait();
        outb(SLAVE + 1, 0x02);
        io_wait();
        outb(MASTER + 1, 0x01);
        io_wait();
        outb(SLAVE + 1, 0x01);
        io_wait();

        outb(MASTER + 1, 0xFC); // IRQ0 and IRQ1
        outb(SLAVE + 1, 0xFF); // cascade carries nothing
    }

    /// Unmask one IRQ line, keeping the other mask bits unchanged.
    pub unsafe fn unmask(irq: u32) {
        let port = if irq < 8 { MASTER + 1 } else { SLAVE + 1 };
        let bit = 1u8 << (irq % 8);
        let value = crate::port::inb(port) & !bit;
        outb(port, value);
    }

    pub unsafe fn eoi(irq: u32) {
        if irq >= 8 {
            outb(SLAVE, 0x20);
        }
        outb(MASTER, 0x20);
    }

    /// Mask every 8259 line.  Used when the local APIC timer takes over.
    #[cfg(target_arch = "x86_64")]
    pub unsafe fn mask_all() {
        outb(MASTER + 1, 0xFF);
        outb(SLAVE + 1, 0xFF);
    }
}

mod pit {
    use crate::port::outb;

    const PIT_FREQUENCY: u32 = 1_193_182;

    pub unsafe fn init(hz: u32) {
        let divisor = (PIT_FREQUENCY / hz) as u16;
        outb(0x43, 0x36); // channel 0, lobyte/hibyte, mode 3
        outb(0x40, (divisor & 0xFF) as u8);
        outb(0x40, (divisor >> 8) as u8);
    }
}
