//! PS/2 auxiliary (mouse) driver on IRQ12 / vector 0x2C.
//!
//! The 8042 controller is programmed to enable the auxiliary port and its
//! interrupt; the mouse is switched into its default three-byte packet mode
//! (`0xF4` = enable data reporting).  Each packet carries button state and
//! two signed nine-bit deltas.  The interrupt handler decodes complete packets
//! and queues [`Event`]s for the GUI and the `mouse` diagnostics; the timer
//! also polls the controller as a safety net for missed edges, mirroring the
//! keyboard driver.
//!
//! The decoder is a plain state machine so the self-test can feed synthetic
//! packets without touching the hardware.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::port::{inb, outb};
use crate::sync::SpinLock;

const DATA_PORT: u16 = 0x60;
const STATUS_PORT: u16 = 0x64;
const COMMAND_PORT: u16 = 0x64;

const STATUS_OUTPUT_FULL: u8 = 0x01;
const STATUS_INPUT_FULL: u8 = 0x02;
const STATUS_AUX_DATA: u8 = 0x20;

const QUEUE_SIZE: usize = 32;

/// One decoded mouse event.  `dy` is positive when the mouse moves up (as the
/// PS/2 protocol reports it); callers drawing on a screen invert it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub dx: i32,
    pub dy: i32,
    pub buttons: u8,
}

pub const BUTTON_LEFT: u8 = 1 << 0;
pub const BUTTON_RIGHT: u8 = 1 << 1;
pub const BUTTON_MIDDLE: u8 = 1 << 2;

/// Incremental PS/2 packet decoder: three bytes per movement packet.
#[derive(Clone, Copy, Default)]
pub struct Decoder {
    packet: [u8; 3],
    index: usize,
    buttons: u8,
    packets: u32,
}

impl Decoder {
    pub const fn new() -> Self {
        Self {
            packet: [0; 3],
            index: 0,
            buttons: 0,
            packets: 0,
        }
    }

    pub fn buttons(&self) -> u8 {
        self.buttons
    }

    /// Feed one byte from the auxiliary port.  Returns an event when a
    /// complete, non-overflowing packet has been assembled.
    pub fn feed(&mut self, byte: u8) -> Option<Event> {
        if self.index == 0 {
            // Byte 0 always has bit 3 set; any other byte means we lost sync.
            if byte & 0x08 == 0 {
                return None;
            }
            self.packet[0] = byte;
            self.index = 1;
            return None;
        }
        self.packet[self.index] = byte;
        self.index += 1;
        if self.index < 3 {
            return None;
        }
        self.index = 0;

        let flags = self.packet[0];
        if flags & 0xC0 != 0 {
            // X or Y overflow: drop the movement but keep the button state.
            return None;
        }
        let mut dx = self.packet[1] as i32;
        if flags & 0x10 != 0 {
            dx -= 256;
        }
        let mut dy = self.packet[2] as i32;
        if flags & 0x20 != 0 {
            dy -= 256;
        }
        self.buttons = flags & 0x07;
        self.packets = self.packets.wrapping_add(1);
        Some(Event {
            dx,
            dy,
            buttons: self.buttons,
        })
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

struct MouseState {
    decoder: Decoder,
    queue: [Event; QUEUE_SIZE],
    head: usize,
    tail: usize,
    received: u32,
    pushed: u32,
    dropped: u32,
    last: Event,
    total_dx: i64,
    total_dy: i64,
    button_changes: u32,
}

impl MouseState {
    const fn new() -> Self {
        Self {
            decoder: Decoder::new(),
            queue: [Event {
                dx: 0,
                dy: 0,
                buttons: 0,
            }; QUEUE_SIZE],
            head: 0,
            tail: 0,
            received: 0,
            pushed: 0,
            dropped: 0,
            last: Event {
                dx: 0,
                dy: 0,
                buttons: 0,
            },
            total_dx: 0,
            total_dy: 0,
            button_changes: 0,
        }
    }

    fn push_event(&mut self, event: Event) {
        let next = (self.head + 1) % QUEUE_SIZE;
        if next == self.tail {
            self.dropped = self.dropped.wrapping_add(1);
            return;
        }
        self.queue[self.head] = event;
        self.head = next;
        self.pushed = self.pushed.wrapping_add(1);
    }

    fn pop_event(&mut self) -> Option<Event> {
        if self.tail == self.head {
            return None;
        }
        let event = self.queue[self.tail];
        self.tail = (self.tail + 1) % QUEUE_SIZE;
        Some(event)
    }

    fn feed(&mut self, byte: u8) -> Option<Event> {
        self.received = self.received.wrapping_add(1);
        let previous_buttons = self.decoder.buttons();
        let event = self.decoder.feed(byte)?;
        if event.buttons != previous_buttons {
            self.button_changes = self.button_changes.wrapping_add(1);
        }
        self.last = event;
        self.total_dx += event.dx as i64;
        self.total_dy += event.dy as i64;
        self.push_event(event);
        Some(event)
    }
}

static STATE: SpinLock<MouseState> = SpinLock::new(MouseState::new());
static PRESENT: AtomicBool = AtomicBool::new(false);
static CONFIGURED: AtomicBool = AtomicBool::new(false);
static POLL_BYTES: AtomicU32 = AtomicU32::new(0);

unsafe fn wait_input_empty() -> bool {
    for _ in 0..10_000 {
        if inb(STATUS_PORT) & STATUS_INPUT_FULL == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

unsafe fn wait_output_full() -> bool {
    for _ in 0..10_000 {
        if inb(STATUS_PORT) & STATUS_OUTPUT_FULL != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

unsafe fn drain_output() {
    for _ in 0..16 {
        if inb(STATUS_PORT) & STATUS_OUTPUT_FULL == 0 {
            break;
        }
        let _ = inb(DATA_PORT);
    }
}

unsafe fn write_command(command: u8) -> bool {
    if wait_input_empty() {
        outb(COMMAND_PORT, command);
        true
    } else {
        false
    }
}

unsafe fn write_data(byte: u8) -> bool {
    if wait_input_empty() {
        outb(DATA_PORT, byte);
        true
    } else {
        false
    }
}

unsafe fn read_ack() -> Option<u8> {
    if wait_output_full() {
        Some(inb(DATA_PORT))
    } else {
        None
    }
}

/// Program the 8042 for the auxiliary port and enable mouse reporting.
pub fn init() {
    unsafe {
        drain_output();

        // Enable the auxiliary port in the controller command byte.
        if !write_command(0xA8) {
            return;
        }
        if !write_command(0x20) {
            return;
        }
        let Some(mut configuration) = read_ack() else {
            return;
        };
        if configuration == 0xFF {
            return;
        }
        configuration |= 0x02; // IRQ12 enable
        configuration &= !0x20; // auxiliary clock enable
        configuration |= 0x40; // keep keyboard translation
        if !write_command(0x60) || !write_data(configuration) {
            return;
        }

        // Ask the mouse to start streaming packets.
        if !write_command(0xD4) || !write_data(0xF4) {
            return;
        }
        let ack = read_ack() == Some(0xFA);
        PRESENT.store(ack, Ordering::Relaxed);
        CONFIGURED.store(true, Ordering::Relaxed);
    }
}

pub fn is_present() -> bool {
    PRESENT.load(Ordering::Relaxed)
}

/// Read and decode every auxiliary byte the controller currently holds.
///
/// Interrupts are masked for the whole drain so the IRQ handler cannot read
/// the same byte between the status check and the data read.
pub fn poll() {
    if !CONFIGURED.load(Ordering::Relaxed) {
        return;
    }
    let was_enabled = crate::interrupts::enabled();
    crate::interrupts::disable();
    let mut state = STATE.lock();
    for _ in 0..16 {
        let status = unsafe { inb(STATUS_PORT) };
        if status & STATUS_OUTPUT_FULL == 0 || status & STATUS_AUX_DATA == 0 {
            break;
        }
        let byte = unsafe { inb(DATA_PORT) };
        state.feed(byte);
    }
    drop(state);
    if was_enabled {
        crate::interrupts::enable();
    }
}

/// IRQ12 handler: acknowledge and drain auxiliary bytes into the decoder.
pub fn on_irq() {
    let mut state = STATE.lock();
    for _ in 0..16 {
        let status = unsafe { inb(STATUS_PORT) };
        if status & STATUS_OUTPUT_FULL == 0 || status & STATUS_AUX_DATA == 0 {
            break;
        }
        let byte = unsafe { inb(DATA_PORT) };
        state.feed(byte);
    }
    POLL_BYTES.fetch_add(1, Ordering::Relaxed);
}

/// Pop the oldest queued event.
pub fn try_read() -> Option<Event> {
    STATE.lock().pop_event()
}

#[derive(Clone, Copy)]
pub struct Stats {
    pub present: bool,
    pub received: u32,
    pub packets: u32,
    pub queued: u32,
    pub dropped: u32,
    pub button_changes: u32,
    pub total_dx: i64,
    pub total_dy: i64,
    pub last: Event,
    pub interrupts: u32,
}

pub fn stats() -> Stats {
    let state = STATE.lock();
    Stats {
        present: is_present(),
        received: state.received,
        packets: state.decoder.packets,
        queued: state.pushed,
        dropped: state.dropped,
        button_changes: state.button_changes,
        total_dx: state.total_dx,
        total_dy: state.total_dy,
        last: state.last,
        interrupts: POLL_BYTES.load(Ordering::Relaxed),
    }
}

pub fn print_status() {
    let stats = stats();
    crate::println!(
        "  Mouse       : {} (PS/2 auxiliary, IRQ12, 3-byte packets)",
        if stats.present {
            "present, streaming"
        } else {
            "not detected"
        }
    );
    crate::println!(
        "  Pointer     : dx {} dy {}, buttons {:#05b}, last dx {} dy {} button {:#05b}",
        stats.total_dx,
        stats.total_dy,
        stats.last.buttons,
        stats.last.dx,
        stats.last.dy,
        stats.last.buttons
    );
    crate::println!(
        "  Packets     : {} decoded from {} bytes, {} queued, {} dropped, {} button changes",
        stats.packets,
        stats.received,
        stats.queued,
        stats.dropped,
        stats.button_changes
    );
}

/// Decoder, queue and button-state self-test with synthetic packets.
pub fn run_selftest() -> bool {
    let mut decoder = Decoder::new();

    // Right 12, up 5 with the left button pressed.
    let p1 = decoder.feed(0x09).is_none()
        && decoder.feed(0x0C).is_none();
    let event1 = decoder.feed(0x05);
    let ok1 = p1
        && event1
            == Some(Event {
                dx: 12,
                dy: 5,
                buttons: BUTTON_LEFT,
            })
        && decoder.buttons() == BUTTON_LEFT;

    // Left -3 (two's complement low byte 0xFD, sign in packet[0] bit 4),
    // down -8 (0xF8 with sign bit 5), left button released.
    let _ = decoder.feed(0x38);
    let _ = decoder.feed(0xFD);
    let event2 = decoder.feed(0xF8);
    let ok2 = event2
        == Some(Event {
            dx: -3,
            dy: -8,
            buttons: 0,
        });

    // Overflow flag drops the packet; a bad sync byte is ignored.
    let mut overflow = Decoder::new();
    let ok3 = overflow.feed(0x49).is_none()
        && overflow.feed(0x01).is_none()
        && overflow.feed(0x02).is_none()
        && overflow.buttons() == 0;
    let mut resync = Decoder::new();
    let ok4 = resync.feed(0x00).is_none()
        && resync.feed(0x08).is_none()
        && resync.feed(0x01).is_none()
        && resync.feed(0x02).is_some();

    // Queue round-trip on a private state instance.
    let mut queue = MouseState::new();
    let injected = [
        0x09, 0x0C, 0x05, // +12 +5 left
        0x08, 0x01, 0x02, // +1 +2 none
    ];
    for byte in injected {
        queue.feed(byte);
    }
    let a = queue.pop_event();
    let b = queue.pop_event();
    let c = queue.pop_event();
    let queue_ok = a.map(|e| (e.dx, e.dy, e.buttons)) == Some((12, 5, BUTTON_LEFT))
        && b.map(|e| (e.dx, e.dy, e.buttons)) == Some((1, 2, 0))
        && c.is_none()
        && queue.pushed == 2
        && queue.dropped == 0;

    let passed = ok1 && ok2 && ok3 && ok4 && queue_ok;
    crate::println!(
        "  [13/25] mouse input        : {} (3-byte decode, buttons, overflow, queue {})",
        if passed { "PASS" } else { "FAIL" },
        if queue_ok { "ok" } else { "error" }
    );
    passed
}
