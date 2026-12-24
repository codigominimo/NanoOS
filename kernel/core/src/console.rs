//! Early boot consoles.
//!
//! Serial output (COM1, 115200 8N1) is the primary diagnostic channel for both
//! kernels and is what the automated QEMU tests assert on.  The Legacy kernel
//! additionally mirrors output to VGA text memory when Limine leaves the
//! machine in text mode.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::port::{inb, outb};
use crate::sync::SpinLock;

const COM1: u16 = 0x3F8;

/// Initialise COM1.  Safe to call more than once.
pub fn init() {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    unsafe {
        outb(COM1 + 1, 0x00); // disable UART interrupts
        outb(COM1 + 3, 0x80); // enable DLAB
        outb(COM1 + 0, 0x01); // divisor 1 -> 115200 baud
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x03); // 8 data bits, no parity, 1 stop bit
        outb(COM1 + 2, 0xC7); // enable and clear FIFOs
        outb(COM1 + 4, 0x0B); // DTR, RTS, OUT2
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn serial_put(byte: u8) {
    unsafe {
        // Bounded wait: if no UART is present we must not hang the kernel.
        let mut spins = 0u32;
        while (inb(COM1 + 5) & 0x20) == 0 {
            spins = spins.wrapping_add(1);
            if spins == 2_000_000 {
                return;
            }
            core::hint::spin_loop();
        }
        outb(COM1, byte);
    }
}

#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
fn serial_put(_byte: u8) {}

/// Ring buffer drained by the COM1 THRE (transmitter holding register empty)
/// interrupt once the serial route has been enabled.  Before that point
/// output goes through the direct polled `serial_put` path so early boot
/// messages are never lost.
struct TxRing {
    buffer: [u8; 4096],
    head: usize,
    tail: usize,
    queued: u32,
    sent_irq: u32,
    sent_polled: u32,
    irqs: u32,
    high_water: u32,
}

impl TxRing {
    const fn new() -> Self {
        Self {
            buffer: [0; 4096],
            head: 0,
            tail: 0,
            queued: 0,
            sent_irq: 0,
            sent_polled: 0,
            irqs: 0,
            high_water: 0,
        }
    }

    fn len(&self) -> usize {
        if self.head >= self.tail {
            self.head - self.tail
        } else {
            self.buffer.len() - self.tail + self.head
        }
    }

    fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    fn push(&mut self, byte: u8) -> bool {
        let next = (self.head + 1) % self.buffer.len();
        if next == self.tail {
            return false;
        }
        self.buffer[self.head] = byte;
        self.head = next;
        self.queued = self.queued.wrapping_add(1);
        let used = self.len() as u32;
        if used > self.high_water {
            self.high_water = used;
        }
        true
    }

    fn pop(&mut self) -> Option<u8> {
        if self.is_empty() {
            return None;
        }
        let byte = self.buffer[self.tail];
        self.tail = (self.tail + 1) % self.buffer.len();
        Some(byte)
    }
}

static TX: SpinLock<TxRing> = SpinLock::new(TxRing::new());
static TX_ENABLED: AtomicBool = AtomicBool::new(false);

/// Counters for the `input` command and the serial self-test.
#[derive(Clone, Copy)]
pub struct TxStats {
    pub enabled: bool,
    pub queued: u32,
    pub sent_irq: u32,
    pub sent_polled: u32,
    pub irqs: u32,
    pub pending: u32,
    pub high_water: u32,
}

pub fn tx_stats() -> TxStats {
    let tx = TX.lock();
    TxStats {
        enabled: TX_ENABLED.load(Ordering::Acquire),
        queued: tx.queued,
        sent_irq: tx.sent_irq,
        sent_polled: tx.sent_polled,
        irqs: tx.irqs,
        pending: tx.len() as u32,
        high_water: tx.high_water,
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn wait_thre() -> bool {
    let mut spins = 0u32;
    while unsafe { inb(COM1 + 5) } & 0x20 == 0 {
        spins = spins.wrapping_add(1);
        if spins == 2_000_000 {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn serial_write_byte(byte: u8) {
    if !TX_ENABLED.load(Ordering::Acquire) {
        serial_put(byte);
        return;
    }
    let mut spins = 0u32;
    loop {
        let accepted = {
            let mut tx = TX.lock();
            let was_empty = tx.is_empty();
            if tx.push(byte) {
                if was_empty {
                    // Enable THRE interrupts (bit 1) alongside receive (bit 0).
                    unsafe {
                        outb(COM1 + 1, 0x03);
                    }
                }
                true
            } else {
                false
            }
        };
        if accepted {
            return;
        }
        // Ring full: let IRQ4 drain it when interrupts are running; in a
        // masked context (fault shutdown, early panic) poll the UART directly.
        if crate::interrupts::enabled() {
            spins = spins.wrapping_add(1);
            if spins >= 1_000_000 {
                // Bounded fallback for a missing or misrouted UART interrupt.
                poll_tx_drain();
                spins = 0;
            }
            core::hint::spin_loop();
        } else {
            poll_tx_drain();
        }
    }
}

#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
fn serial_write_byte(_byte: u8) {}

/// Poll the UART and transmit every queued byte synchronously.  Used only
/// when interrupts are masked or the ring is full in a masked context.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn poll_tx_drain() {
    let mut tx = TX.lock();
    while let Some(byte) = tx.pop() {
        if wait_thre() {
            unsafe {
                outb(COM1, byte);
            }
        }
        tx.sent_polled = tx.sent_polled.wrapping_add(1);
    }
    // Leave only the receive interrupt enabled.
    unsafe {
        outb(COM1 + 1, 0x01);
    }
}

/// Wait until the queued transmit bytes have been handed to the UART and the
/// transmitter shift register is empty (LSR bit 6).  Called before halting or
/// writing the debug-exit port so the last output is visible.
pub fn flush_tx() {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if TX_ENABLED.load(Ordering::Acquire) {
            let mut spins = 0u32;
            loop {
                let empty = TX.lock().is_empty();
                if empty {
                    break;
                }
                if crate::interrupts::enabled() {
                    spins = spins.wrapping_add(1);
                    if spins >= 1_000_000 {
                        // Missing IRQ4 must not hang halted/exit output.
                        poll_tx_drain();
                        break;
                    }
                    core::hint::spin_loop();
                } else {
                    poll_tx_drain();
                }
            }
        }
        let mut spins = 0u32;
        while unsafe { inb(COM1 + 5) } & 0x40 == 0 {
            spins = spins.wrapping_add(1);
            if spins == 5_000_000 {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

struct SerialWriter;

impl Write for SerialWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            put_byte(byte);
        }
        Ok(())
    }
}

/// Print a formatted argument list to the active console(s).
pub fn _print(args: fmt::Arguments<'_>) {
    let _ = SerialWriter.write_fmt(args);
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::console::_print(format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! println {
    () => {
        $crate::console::_print(format_args!("\r\n"))
    };
    ($($arg:tt)*) => {
        $crate::console::_print(format_args!("{}\r\n", format_args!($($arg)*)))
    };
}

// ---------------------------------------------------------------------------
// Legacy VGA text console
// ---------------------------------------------------------------------------

#[cfg(target_arch = "x86")]
mod vga {
    use core::ptr;

    const VGA_ADDRESS: usize = 0xB8000;
    const VGA_COLUMNS: usize = 80;
    const VGA_ROWS: usize = 25;
    const VGA_ATTRIBUTE: u8 = 0x0F; // light grey on black

    static mut ENABLED: bool = false;
    static mut ROW: usize = 0;
    static mut COLUMN: usize = 0;

    pub fn enable() {
        unsafe {
            ENABLED = true;
            ROW = 0;
            COLUMN = 0;
            clear_screen();
        }
    }

    fn clear_screen() {
        unsafe {
            for cell in 0..(VGA_COLUMNS * VGA_ROWS) {
                write_cell(cell, b' ', VGA_ATTRIBUTE);
            }
        }
    }

    unsafe fn write_cell(cell: usize, character: u8, attribute: u8) {
        let address = (VGA_ADDRESS + cell * 2) as *mut u16;
        ptr::write_volatile(address, (attribute as u16) << 8 | character as u16);
    }

    unsafe fn scroll() {
        for row in 1..VGA_ROWS {
            for column in 0..VGA_COLUMNS {
                let from = row * VGA_COLUMNS + column;
                let to = (row - 1) * VGA_COLUMNS + column;
                let source = ptr::read_volatile((VGA_ADDRESS + from * 2) as *const u16);
                ptr::write_volatile((VGA_ADDRESS + to * 2) as *mut u16, source);
            }
        }
        for column in 0..VGA_COLUMNS {
            write_cell((VGA_ROWS - 1) * VGA_COLUMNS + column, b' ', VGA_ATTRIBUTE);
        }
    }

    pub fn put(byte: u8) {
        unsafe {
            if !ENABLED {
                return;
            }
            match byte {
                b'\r' => COLUMN = 0,
                b'\n' => {
                    COLUMN = 0;
                    ROW += 1;
                }
                0x08 => {
                    if COLUMN > 0 {
                        COLUMN -= 1;
                        write_cell(ROW * VGA_COLUMNS + COLUMN, b' ', VGA_ATTRIBUTE);
                    }
                }
                byte => {
                    write_cell(ROW * VGA_COLUMNS + COLUMN, byte, VGA_ATTRIBUTE);
                    COLUMN += 1;
                    if COLUMN == VGA_COLUMNS {
                        COLUMN = 0;
                        ROW += 1;
                    }
                }
            }
            if ROW >= VGA_ROWS {
                scroll();
                ROW = VGA_ROWS - 1;
            }
        }
    }

    pub fn print_status() {
        let enabled = unsafe { ENABLED };
        crate::println!(
            "  Display     : VGA text 80x25, {}",
            if enabled { "mirrored" } else { "not initialised" }
        );
    }

    /// Write and read back the bottom-right cell, then restore it.
    pub fn run_selftest() -> bool {
        let enabled = unsafe { ENABLED };
        let cell = (VGA_ROWS - 1) * VGA_COLUMNS + (VGA_COLUMNS - 1);
        let address = (VGA_ADDRESS + cell * 2) as *mut u16;
        let expected = (VGA_ATTRIBUTE as u16) << 8 | b'X' as u16;
        let original = unsafe { ptr::read_volatile(address) };
        unsafe {
            ptr::write_volatile(address, expected);
        }
        let readback = unsafe { ptr::read_volatile(address) };
        unsafe {
            ptr::write_volatile(address, original);
        }
        let passed = enabled && readback == expected;
        crate::println!(
            "  [10/25] display console     : {} (VGA text 80x25, cell {})",
            if passed { "PASS" } else { "FAIL" },
            if readback == expected { "ok" } else { "error" }
        );
        passed
    }
}

/// Enable mirrored VGA text output.  Only meaningful on the 32-bit Legacy
/// kernel; on Modern the VGA window may not be mapped by the bootloader.
pub fn enable_vga_text() {
    #[cfg(target_arch = "x86")]
    vga::enable();
}

pub fn put_byte(byte: u8) {
    serial_write_byte(byte);
    #[cfg(target_arch = "x86")]
    vga::put(byte);
    #[cfg(target_arch = "x86_64")]
    crate::framebuffer::put(byte);
}

/// Report the active text display (VGA text on Legacy, framebuffer on Modern).
pub fn print_display_status() {
    #[cfg(target_arch = "x86")]
    vga::print_status();
    #[cfg(target_arch = "x86_64")]
    crate::framebuffer::print_status();
}

/// Display self-test used by the Phase 4 `selftest` command.
pub fn run_display_selftest() -> bool {
    #[cfg(target_arch = "x86")]
    {
        vga::run_selftest()
    }
    #[cfg(target_arch = "x86_64")]
    {
        crate::framebuffer::run_selftest()
    }
}

/// Non-blocking read from COM1.  Returns `None` when the receive FIFO and the
/// driver ring are both empty.
pub fn try_read_byte() -> Option<u8> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(byte) = RX.lock().pop() {
            return Some(byte);
        }
        // Safety net for the window before the receive interrupt is enabled.
        unsafe {
            if inb(COM1 + 5) & 0x01 != 0 {
                return Some(inb(COM1));
            }
        }
        None
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        None
    }
}

/// Whether a byte is waiting in the driver ring or in the UART FIFO.
pub fn has_byte() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        !RX.lock().is_empty() || unsafe { inb(COM1 + 5) & 0x01 != 0 }
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

/// Ring fed by the COM1 receive interrupt and drained by the shell.
struct RxRing {
    buffer: [u8; 64],
    head: usize,
    tail: usize,
    received: u32,
    dropped: u32,
}

impl RxRing {
    const fn new() -> Self {
        Self {
            buffer: [0; 64],
            head: 0,
            tail: 0,
            received: 0,
            dropped: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    fn push(&mut self, byte: u8) {
        let next = (self.head + 1) % self.buffer.len();
        if next == self.tail {
            self.dropped += 1;
            return;
        }
        self.buffer[self.head] = byte;
        self.head = next;
        self.received += 1;
    }

    fn pop(&mut self) -> Option<u8> {
        if self.is_empty() {
            return None;
        }
        let byte = self.buffer[self.tail];
        self.tail = (self.tail + 1) % self.buffer.len();
        Some(byte)
    }
}

static RX: SpinLock<RxRing> = SpinLock::new(RxRing::new());

/// Turn on the "received data available" interrupt (IER bit 0) and switch
/// console output to the interrupt-driven transmit ring (THRE, IER bit 1 is
/// enabled on demand when bytes are queued).
pub fn enable_rx_interrupt() {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    unsafe {
        outb(COM1 + 1, 0x01);
    }
    TX_ENABLED.store(true, Ordering::Release);
}

/// Transmit every queued byte while the UART holds THRE, then let the ring
/// empty and disable the THRE interrupt so it cannot storm.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn tx_irq() {
    let mut tx = TX.lock();
    tx.irqs = tx.irqs.wrapping_add(1);
    loop {
        let lsr = unsafe { inb(COM1 + 5) };
        if lsr & 0x20 == 0 {
            break;
        }
        let Some(byte) = tx.pop() else {
            break;
        };
        unsafe {
            outb(COM1, byte);
        }
        tx.sent_irq = tx.sent_irq.wrapping_add(1);
    }
    if tx.is_empty() {
        unsafe {
            outb(COM1 + 1, 0x01);
        }
    }
}

/// Drain the receive FIFO into the driver ring.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn rx_irq() {
    let mut ring = RX.lock();
    for _ in 0..64 {
        if unsafe { inb(COM1 + 5) } & 0x01 == 0 {
            break;
        }
        let byte = unsafe { inb(COM1) };
        ring.push(byte);
    }
}

/// COM1 interrupt handler (IRQ4, vector 0x24).
///
/// Reads the interrupt identification register to acknowledge the UART and
/// dispatches THRE (transmit) and receive/line-status interrupts until the
/// controller reports no pending interrupt.  Draining the receive FIFO
/// completely lets an edge-triggered IOAPIC entry deliver the next byte as a
/// fresh edge; the transmit path disables THRE once the ring is empty.
pub fn on_irq() {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    unsafe {
        for _ in 0..64 {
            let iir = inb(COM1 + 2);
            if iir & 0x01 != 0 {
                break;
            }
            // IIR bits 3:1 hold the raw interrupt ID: 0x2 THRE, 0x4 received
            // data, 0xC character timeout, 0x6 line status, 0x0 modem status.
            match iir & 0x0F {
                0x2 => tx_irq(),
                0x4 | 0xC => rx_irq(),
                0x6 => {
                    let _ = inb(COM1 + 5);
                    rx_irq();
                }
                0x0 => {
                    let _ = inb(COM1 + 6);
                }
                _ => break,
            }
        }
    }
}

/// Receive counters: (bytes received by the interrupt, bytes dropped).
pub fn rx_counters() -> (u32, u32) {
    let ring = RX.lock();
    (ring.received, ring.dropped)
}

/// Serial self-test: bytes must have arrived through IRQ4 and console output
/// must have been drained by THRE interrupts rather than only polled writes.
pub fn run_serial_selftest() -> bool {
    let (received, dropped) = rx_counters();
    let tx = tx_stats();
    let passed = received > 0 && dropped == 0 && tx.enabled && tx.sent_irq > 0 && tx.irqs > 0;
    crate::println!(
        "  [11/25] serial console     : {} (COM1 115200 8N1, {} RX bytes, {} TX by IRQ4, {} THRE interrupts, {} pending)",
        if passed { "PASS" } else { "FAIL" },
        received,
        tx.sent_irq,
        tx.irqs,
        tx.pending
    );
    passed
}

/// Set when a line was terminated by CR; a following LF (common on serial
/// terminals sending CRLF) is then ignored instead of producing an empty
/// command.
static SKIP_LF: AtomicBool = AtomicBool::new(false);

/// Blocking line editor: sleeps on the input wait queue until COM1 or the PS/2
/// keyboard delivers a byte, echoes characters, handles backspace and returns
/// after CR or LF without the terminator byte.
///
/// The task really blocks, so the idle task halts the CPU while the shell waits
/// and the GUI task keeps refreshing the screen.  Input is delivered by the
/// device interrupts; [`crate::input::poll_devices`] runs from the timer as a
/// fallback, so a missed edge cannot freeze the prompt.
pub fn read_line(buffer: &mut [u8]) -> usize {
    let mut len = 0usize;
    loop {
        let (_, byte) = crate::input::read();

        if SKIP_LF.swap(false, Ordering::Relaxed) && byte == b'\n' {
            continue;
        }

        match byte {
            b'\r' => {
                SKIP_LF.store(true, Ordering::Relaxed);
                put_byte(b'\r');
                put_byte(b'\n');
                return len;
            }
            b'\n' => {
                put_byte(b'\r');
                put_byte(b'\n');
                return len;
            }
            0x08 | 0x7F => {
                if len > 0 {
                    len -= 1;
                    put_byte(0x08);
                    put_byte(b' ');
                    put_byte(0x08);
                }
            }
            0x20..=0x7E => {
                if len + 1 < buffer.len() {
                    buffer[len] = byte;
                    len += 1;
                    put_byte(byte);
                }
            }
            _ => {}
        }
    }
}
