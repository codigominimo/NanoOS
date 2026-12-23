//! Merged input stream: COM1 (IRQ4) and the PS/2 keyboard (IRQ1).
//!
//! Both device drivers keep their own small receive buffer; this module presents
//! them as a single stream and owns the wait queue the shell sleeps on.  When a
//! device interrupt stores a byte it calls [`notify`], which wakes the shell
//! task.  The timer also drains the keyboard controller once per tick and wakes
//! the shell if data appeared, so input stays live even if an interrupt edge is
//! lost; that path is counted separately so `input` can prove which one ran.
//!
//! Reading is non-destructive until a byte is actually returned, so the
//! wait-queue condition ("something is available") cannot lose a byte.

use core::sync::atomic::{AtomicU32, Ordering};

use crate::sync::WaitQueue;
use crate::{console, keyboard};

/// Which device produced a byte.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Serial,
    Keyboard,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Self::Serial => "COM1",
            Self::Keyboard => "PS/2",
        }
    }
}

static WAIT: WaitQueue = WaitQueue::new();
static SERIAL_BYTES: AtomicU32 = AtomicU32::new(0);
static KEYBOARD_BYTES: AtomicU32 = AtomicU32::new(0);
/// Wake-ups triggered by the timer's device poll rather than an interrupt.
static POLL_WAKES: AtomicU32 = AtomicU32::new(0);

/// Diagnostics for the `input` command.
pub struct Stats {
    pub serial_bytes: u32,
    pub keyboard_bytes: u32,
    pub poll_wakes: u32,
    pub waiters: u32,
    pub mask: u32,
    pub blocks: u32,
    pub wakeups: u32,
}

pub fn stats() -> Stats {
    Stats {
        serial_bytes: SERIAL_BYTES.load(Ordering::Relaxed),
        keyboard_bytes: KEYBOARD_BYTES.load(Ordering::Relaxed),
        poll_wakes: POLL_WAKES.load(Ordering::Relaxed),
        waiters: WAIT.waiters().count_ones(),
        mask: WAIT.waiters(),
        blocks: WAIT.blocks(),
        wakeups: WAIT.wakeups(),
    }
}

/// True when either device already has a byte waiting.  Used as the wait
/// condition, so it must not consume the byte.
pub fn has_input() -> bool {
    console::has_byte() || keyboard::has_byte()
}

/// Non-blocking read.  COM1 is served first because the automated tests drive
/// the shell over serial and must never be starved by a stuck keyboard.
pub fn try_read() -> Option<(Source, u8)> {
    if let Some(byte) = console::try_read_byte() {
        SERIAL_BYTES.fetch_add(1, Ordering::Relaxed);
        return Some((Source::Serial, byte));
    }
    if let Some(byte) = keyboard::try_read_byte() {
        KEYBOARD_BYTES.fetch_add(1, Ordering::Relaxed);
        return Some((Source::Keyboard, byte));
    }
    None
}

/// Blocking read: sleeps on the wait queue until a device produces a byte.
pub fn read() -> (Source, u8) {
    loop {
        if let Some(value) = try_read() {
            return value;
        }
        // Drain the controller as well: the 8042 can hold a byte without an
        // interrupt edge being delivered under emulation.
        keyboard::poll();
        if let Some(value) = try_read() {
            return value;
        }
        WAIT.wait_until(has_input);
    }
}

/// Called from a device interrupt after it stored a byte.
pub fn notify() {
    WAIT.wake_all();
}

/// Called once per timer tick.  Drains the keyboard controller and wakes the
/// shell if that produced a byte, which covers a missed IRQ edge.
///
/// Without a framebuffer consumer (Legacy always, Modern serial-only) the
/// typed event queues are drained here so device interrupts cannot overflow
/// them; Modern's GUI task calls `framebuffer::poll_input` instead.
pub fn poll_devices() {
    let before = has_input();
    keyboard::poll();
    if !before && has_input() {
        POLL_WAKES.fetch_add(1, Ordering::Relaxed);
        WAIT.wake_all();
    }
    #[cfg(target_arch = "x86")]
    drain_typed_events();
    #[cfg(target_arch = "x86_64")]
    if !crate::framebuffer::is_enabled() {
        drain_typed_events();
    }
}

fn drain_typed_events() {
    while crate::keyboard::try_read_event().is_some() {}
    while crate::mouse::try_read().is_some() {}
}

/// Print the input subsystem state.  Used by the `input` shell command.
pub fn print_status() {
    let stats = stats();
    crate::println!(
        "  Input       : {} serial bytes, {} keyboard bytes",
        stats.serial_bytes,
        stats.keyboard_bytes
    );
    crate::println!(
        "  Wait queue  : {} waiters (mask {:#010b}), {} blocks, {} wakeups ({} from timer polls)",
        stats.waiters,
        stats.mask,
        stats.blocks,
        stats.wakeups,
        stats.poll_wakes
    );
}
