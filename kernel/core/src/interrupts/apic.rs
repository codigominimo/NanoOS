//! Local APIC and IOAPIC support for Nano OS Modern.
//!
//! Phase 3 switches the Modern timer to the local APIC timer:
//!
//! 1. Map the LAPIC (`0xFEE00000`) and IOAPIC (`0xFEC00000`) MMIO pages with
//!    caching disabled.
//! 2. Enable the local APIC through `IA32_APIC_BASE` and its spurious-vector
//!    register.
//! 3. Calibrate the LAPIC timer against ten PIT ticks (100 ms) in one-shot
//!    mode, then start it in periodic mode with vector 32.
//! 4. Mask the 8259 PIC and send EOIs to the LAPIC instead of the PIC.
//!
//! The IOAPIC is initialised with all redirection entries masked; the timer
//! still uses the local APIC timer directly and ISA lines are routed later by
//! `route_irq` (IRQ1 for the PS/2 keyboard).  If the CPU does not advertise an
//! APIC, or calibration fails, the kernel keeps the PIC/PIT path.

use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::paging::{self, NO_CACHE, WRITABLE, WRITE_THROUGH};

const LAPIC_PHYS: u64 = 0xFEE0_0000;
const IOAPIC_PHYS: u64 = 0xFEC0_0000;

/// Two pages in the unused scratch PML4 slot.  `SCRATCH_BASE` itself is used
/// by the paging self-test.
const LAPIC_VIRT: u64 = 0xffff_c900_0000_1000;
const IOAPIC_VIRT: u64 = 0xffff_c900_0000_2000;

const IA32_APIC_BASE: u32 = 0x1B;

const LAPIC_ID: u32 = 0x20;
const LAPIC_VERSION: u32 = 0x30;
const LAPIC_TPR: u32 = 0x80;
const LAPIC_EOI: u32 = 0xB0;
const LAPIC_SPURIOUS: u32 = 0xF0;
const LAPIC_TIMER_LVT: u32 = 0x320;
const LAPIC_TIMER_INITIAL: u32 = 0x380;
const LAPIC_TIMER_CURRENT: u32 = 0x390;
const LAPIC_TIMER_DIVIDE: u32 = 0x3E0;

const TIMER_VECTOR: u32 = 32;
const SPURIOUS_VECTOR: u32 = 0xFF;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static LOCAL_APIC_ID: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Program an IOAPIC redirection entry for a legacy ISA IRQ.
///
/// ISA lines are treated as active-high, fixed-delivery and
/// physical-destination, which matches QEMU's i8259 wiring.  No ACPI MADT is
/// parsed, so the ISA IRQ number is used directly as the GSI.
///
/// `level` selects the trigger mode.  The PIT (edge) fires once per transition;
/// a level entry is re-delivered after the local APIC EOI while the line is
/// still asserted, which only suits sources that deassert on service.
pub fn route_irq(gsi: u32, vector: u8, level: bool) -> bool {
    if !active() || gsi >= 24 {
        return false;
    }
    let id = LOCAL_APIC_ID.load(Ordering::Relaxed);
    let low = 0x10 + gsi * 2;
    let mut entry = vector as u32; // fixed delivery, physical destination
    if level {
        entry |= 1 << 14; // level-triggered, active high
    }
    ioapic_write(low, entry);
    ioapic_write(low + 1, id << 24);
    true
}

unsafe fn lapic_read(offset: u32) -> u32 {
    ptr::read_volatile((LAPIC_VIRT + offset as u64) as *const u32)
}

unsafe fn lapic_write(offset: u32, value: u32) {
    ptr::write_volatile((LAPIC_VIRT + offset as u64) as *mut u32, value);
}

fn ioapic_read(register: u32) -> u32 {
    unsafe {
        ptr::write_volatile(IOAPIC_VIRT as *mut u32, register);
        ptr::read_volatile((IOAPIC_VIRT + 0x10) as *const u32)
    }
}

fn ioapic_write(register: u32, value: u32) {
    unsafe {
        ptr::write_volatile(IOAPIC_VIRT as *mut u32, register);
        ptr::write_volatile((IOAPIC_VIRT + 0x10) as *mut u32, value);
    }
}

fn read_msr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;
    unsafe {
        core::arch::asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack)
        );
    }
    ((high as u64) << 32) | low as u64
}

fn write_msr(msr: u32, value: u64) {
    unsafe {
        core::arch::asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nomem, nostack)
        );
    }
}

/// Turn the local APIC off again so the 8259 can deliver IRQ0 if APIC
/// calibration or timer setup fails.
fn disable_local_apic() {
    let value = read_msr(IA32_APIC_BASE);
    write_msr(IA32_APIC_BASE, value & !(1 << 11) & !(1 << 10));
}

fn rdtsc() -> u64 {
    let low: u32;
    let high: u32;
    unsafe {
        core::arch::asm!(
            "lfence; rdtsc",
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((high as u64) << 32) | low as u64
}

fn tsc_supported() -> bool {
    let leaf = core::arch::x86_64::__cpuid_count(1, 0);
    leaf.edx & (1 << 4) != 0
}

fn interrupts_enabled() -> bool {
    let flags: u64;
    unsafe {
        core::arch::asm!("pushfq; pop {}", out(reg) flags, options(nomem, nostack));
    }
    flags & (1 << 9) != 0
}

/// Measure the TSC delta for ten PIT ticks.  The first loop waits for a tick
/// edge so the measurement starts just after an interrupt, which removes the
/// phase error of simply calling `wait_ticks(10)`.
fn measure_tsc_100ms() -> Option<u64> {
    let first = crate::interrupts::ticks();
    let mut spins = 0u64;
    while crate::interrupts::ticks() == first {
        core::hint::spin_loop();
        spins += 1;
        if spins > 500_000_000 {
            return None;
        }
    }

    let start_tsc = rdtsc();
    let start_tick = crate::interrupts::ticks();
    spins = 0;
    while crate::interrupts::ticks().wrapping_sub(start_tick) < 10 {
        core::hint::spin_loop();
        spins += 1;
        if spins > 1_000_000_000 {
            return None;
        }
    }
    let end_tsc = rdtsc();
    Some(end_tsc.wrapping_sub(start_tsc))
}

/// Try to start the local APIC timer at 100 Hz.  Returns true on success; on
/// failure the PIC/PIT pairing keeps running unchanged.
pub fn init() -> bool {
    if !super::x86_64::apic_supported() {
        crate::println!("  Local APIC  : not advertised by CPUID; keeping PIC/PIT");
        return false;
    }

    let flags = WRITABLE | NO_CACHE | WRITE_THROUGH;
    if !paging::map_page(LAPIC_VIRT, LAPIC_PHYS, flags)
        || !paging::map_page(IOAPIC_VIRT, IOAPIC_PHYS, flags)
    {
        crate::println!("  Local APIC  : could not map MMIO; keeping PIC/PIT");
        return false;
    }

    if !tsc_supported() {
        crate::println!("  Local APIC  : no TSC for calibration; keeping PIC/PIT");
        return false;
    }
    if !interrupts_enabled() {
        crate::println!("  Local APIC  : calibration needs interrupts; keeping PIC/PIT");
        return false;
    }
    let Some(tsc_period) = measure_tsc_100ms() else {
        crate::println!("  Local APIC  : TSC calibration timeout; keeping PIC/PIT");
        return false;
    };

    unsafe {
        // Re-enable the local APIC in xAPIC mode at its architectural base.
        let base = read_msr(IA32_APIC_BASE);
        let enabled = (base | (1 << 11)) & !(1 << 10);

        // Map the architectural base if firmware moved it.
        let physical_base = base & 0x000F_FFFF_FFFF_F000;
        if physical_base != LAPIC_PHYS && physical_base != 0 {
            if !paging::map_page(LAPIC_VIRT, physical_base, flags) {
                crate::println!("  Local APIC  : non-default base; keeping PIC/PIT");
                return false;
            }
        }

        write_msr(IA32_APIC_BASE, enabled);

        lapic_write(LAPIC_SPURIOUS, 0x100 | SPURIOUS_VECTOR);
        lapic_write(LAPIC_TPR, 0);
        lapic_write(LAPIC_EOI, 0);

        let id = lapic_read(LAPIC_ID) >> 24;
        LOCAL_APIC_ID.store(id, Ordering::Relaxed);
        let version = lapic_read(LAPIC_VERSION) & 0xFF;

        // Initialise the IOAPIC and mask every redirection entry.  Interrupts
        // stay on the LAPIC timer, but the IOAPIC is left in a quiescent state
        // instead of carrying firmware routing.
        let ioapic_id = ioapic_read(0x00) >> 24;
        let ioapic_version = ioapic_read(0x01);
        let ioapic_entries = ((ioapic_version >> 16) & 0xFF) + 1;
        for entry in 0..ioapic_entries {
            let low = 0x10 + entry * 2;
            ioapic_write(low, 0x0001_0000); // masked, vector 0
            ioapic_write(low + 1, 0);
        }

        // Calibrate in one-shot mode with the TSC interval measured from ten
        // PIT tick edges while the PIC/PIT was still active.
        lapic_write(LAPIC_TIMER_DIVIDE, 0x3); // divide by 16
        lapic_write(LAPIC_TIMER_LVT, TIMER_VECTOR); // one-shot, unmasked
        lapic_write(LAPIC_TIMER_INITIAL, 0xFFFF_FFFF);
        let tsc_start = rdtsc();
        let started = lapic_read(LAPIC_TIMER_CURRENT);

        let mut spins = 0u64;
        while rdtsc().wrapping_sub(tsc_start) < tsc_period {
            core::hint::spin_loop();
            spins += 1;
            if spins > 2_000_000_000 {
                lapic_write(LAPIC_TIMER_INITIAL, 0);
                lapic_write(LAPIC_TIMER_LVT, 1 << 16);
                disable_local_apic();
                crate::println!("  Local APIC  : calibration timeout; keeping PIC/PIT");
                return false;
            }
        }

        let remaining = lapic_read(LAPIC_TIMER_CURRENT);
        lapic_write(LAPIC_TIMER_INITIAL, 0);
        lapic_write(LAPIC_TIMER_LVT, 1 << 16);

        let counts = started.wrapping_sub(remaining);
        if counts < 1000 || counts > 0xFFFF_0000 {
            disable_local_apic();
            crate::println!(
                "  Local APIC  : implausible calibration ({} counts); keeping PIC/PIT",
                counts
            );
            return false;
        }

        // `counts` is the number of LAPIC ticks in 100 ms.  Scale that interval
        // to the one-tick period used by the kernel timer.
        let period = ((counts as u64 * 10) / crate::interrupts::TIMER_HZ as u64) as u32;
        if period < 1000 {
            disable_local_apic();
            crate::println!("  Local APIC  : period too short; keeping PIC/PIT");
            return false;
        }

        // Mask the 8259 pair, publish the new EOI target, then let the APIC
        // timer raise vector 32 every 10 ms.
        super::pic::mask_all();
        ACTIVE.store(true, Ordering::Release);
        lapic_write(LAPIC_TIMER_LVT, TIMER_VECTOR | (1 << 17)); // periodic
        lapic_write(LAPIC_TIMER_INITIAL, period);

        crate::println!(
            "  Local APIC  : id {}, version {:#04x}, timer calibrated to {} counts/100 ms ({} per tick)",
            id,
            version,
            counts,
            period
        );
        crate::println!(
            "  IOAPIC      : id {}, version {:#04x}, {} redirection entries (masked until a line is routed)",
            ioapic_id,
            ioapic_version & 0xFF,
            ioapic_entries
        );
    }

    true
}

pub fn eoi() {
    unsafe {
        lapic_write(LAPIC_EOI, 0);
    }
}
