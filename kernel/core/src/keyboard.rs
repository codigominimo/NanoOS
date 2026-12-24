//! PS/2 keyboard driver (IRQ1) and scancode-set-1 decoder.
//!
//! The 8042 controller is programmed for port 1 and IRQ1 and keeps the
//! firmware's scancode set 2 with controller translation to set 1, which is the
//! byte stream this decoder understands.  The IRQ handler drains the output
//! buffer, translates make/release codes into typed [`KeyEvent`]s (modifiers,
//! extended keys and an optional ASCII character) and pushes each event into a
//! small queue; characters are also pushed into the byte ring the shell reads.
//! The shell polls the rings from task context, so the interrupt does no
//! formatting or allocation; it also drains the controller directly, so a
//! missed IRQ edge cannot lose input.
//!
//! The decoder is a plain state machine so the self-test can feed synthetic
//! scancodes without touching the hardware.

use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::port::{inb, outb};
use crate::sync::SpinLock;

const DATA_PORT: u16 = 0x60;
const STATUS_PORT: u16 = 0x64;
const COMMAND_PORT: u16 = 0x64;
const BUFFER_SIZE: usize = 64;
const EVENT_QUEUE_SIZE: usize = 64;

const STATUS_OUTPUT_FULL: u8 = 0x01;
const STATUS_INPUT_FULL: u8 = 0x02;
const STATUS_AUX_DATA: u8 = 0x20;

static PRESENT: AtomicBool = AtomicBool::new(false);
static RECEIVED: AtomicU32 = AtomicU32::new(0);
static PUSHED: AtomicU32 = AtomicU32::new(0);
static DROPPED: AtomicU32 = AtomicU32::new(0);

static HEAD: AtomicU32 = AtomicU32::new(0);
static TAIL: AtomicU32 = AtomicU32::new(0);
static mut BUFFER: [u8; BUFFER_SIZE] = [0; BUFFER_SIZE];

/// Last raw controller bytes, for the `keyboard` diagnostic command.
const RAW_HISTORY: usize = 16;
static mut RAW: [u8; RAW_HISTORY] = [0; RAW_HISTORY];
static RAW_COUNT: AtomicU32 = AtomicU32::new(0);

/// One decoded key transition.  `code` is the set-1 scancode without the
/// release bit and without the `0xE0` prefix; `character` is present only for
/// presses that produce text with the recorded modifiers.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: u8,
    pub extended: bool,
    pub pressed: bool,
    /// True when this make code repeats a key that is already held.
    pub repeat: bool,
    pub character: Option<u8>,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub caps: bool,
}

impl KeyEvent {
    pub const EMPTY: Self = Self {
        code: 0,
        extended: false,
        pressed: false,
        repeat: false,
        character: None,
        shift: false,
        ctrl: false,
        alt: false,
        caps: false,
    };

    /// Modifier keys toggle state but do not produce text.
    pub fn modifier(&self) -> bool {
        matches!(self.code, 0x1D | 0x2A | 0x36 | 0x38 | 0x3A)
    }
}

struct EventQueue {
    buffer: [KeyEvent; EVENT_QUEUE_SIZE],
    head: usize,
    tail: usize,
    pushed: u32,
    dropped: u32,
    makes: u32,
    releases: u32,
    last: KeyEvent,
}

impl EventQueue {
    const fn new() -> Self {
        Self {
            buffer: [KeyEvent::EMPTY; EVENT_QUEUE_SIZE],
            head: 0,
            tail: 0,
            pushed: 0,
            dropped: 0,
            makes: 0,
            releases: 0,
            last: KeyEvent::EMPTY,
        }
    }

    fn push(&mut self, event: KeyEvent) {
        if event.pressed {
            self.makes = self.makes.wrapping_add(1);
        } else {
            self.releases = self.releases.wrapping_add(1);
        }
        self.last = event;
        let next = (self.head + 1) % EVENT_QUEUE_SIZE;
        if next == self.tail {
            self.dropped = self.dropped.wrapping_add(1);
            return;
        }
        self.buffer[self.head] = event;
        self.head = next;
        self.pushed = self.pushed.wrapping_add(1);
    }

    fn pop(&mut self) -> Option<KeyEvent> {
        if self.tail == self.head {
            return None;
        }
        let event = self.buffer[self.tail];
        self.tail = (self.tail + 1) % EVENT_QUEUE_SIZE;
        Some(event)
    }

    fn reset(&mut self) {
        *self = Self::new();
    }
}

static EVENTS: SpinLock<EventQueue> = SpinLock::new(EventQueue::new());

#[derive(Clone, Copy)]
pub struct EventStats {
    pub makes: u32,
    pub releases: u32,
    pub queued: u32,
    pub dropped: u32,
    pub last: KeyEvent,
}

pub fn event_stats() -> EventStats {
    let events = EVENTS.lock();
    EventStats {
        makes: events.makes,
        releases: events.releases,
        queued: events.pushed,
        dropped: events.dropped,
        last: events.last,
    }
}

/// Pop the oldest typed key event, if one is waiting.
pub fn try_read_event() -> Option<KeyEvent> {
    EVENTS.lock().pop()
}

fn record_raw(byte: u8) {
    let index = RAW_COUNT.fetch_add(1, Ordering::Relaxed) as usize % RAW_HISTORY;
    unsafe {
        let raw = &mut *ptr::addr_of_mut!(RAW);
        raw[index] = byte;
    }
}

/// Scancode decoder state: modifiers, caps lock, the 0xE0 prefix and one held
/// bit per key code for set-1 make/release tracking (normal and extended keys
/// are tracked separately so multiple keys can be held and repeated).
#[derive(Clone, Copy, Default)]
pub struct Decoder {
    shift: bool,
    ctrl: bool,
    alt: bool,
    caps: bool,
    extended: bool,
    held_normal: [u64; 2],
    held_extended: [u64; 2],
}

impl Decoder {
    pub const fn new() -> Self {
        Self {
            shift: false,
            ctrl: false,
            alt: false,
            caps: false,
            extended: false,
            held_normal: [0; 2],
            held_extended: [0; 2],
        }
    }

    fn held_bit(&self, code: u8, extended: bool) -> bool {
        let map = if extended {
            &self.held_extended
        } else {
            &self.held_normal
        };
        let index = (code & 0x7F) as usize;
        map[index / 64] & (1u64 << (index % 64)) != 0
    }

    fn set_held(&mut self, code: u8, extended: bool, pressed: bool) {
        let map = if extended {
            &mut self.held_extended
        } else {
            &mut self.held_normal
        };
        let index = (code & 0x7F) as usize;
        let bit = 1u64 << (index % 64);
        if pressed {
            map[index / 64] |= bit;
        } else {
            map[index / 64] &= !bit;
        }
    }

    pub fn shift(&self) -> bool {
        self.shift
    }

    pub fn ctrl(&self) -> bool {
        self.ctrl
    }

    pub fn alt(&self) -> bool {
        self.alt
    }

    pub fn caps(&self) -> bool {
        self.caps
    }

    /// Translate one byte from the controller.  Returns an event for every key
    /// make/release code (including modifiers and extended keys); `character`
    /// is set only for presses that produce text.
    pub fn feed(&mut self, byte: u8) -> Option<KeyEvent> {
        if byte == 0xE0 {
            self.extended = true;
            return None;
        }
        if byte == 0xE1 {
            // Pause/Break sends a longer sequence; ignore the whole prefix.
            self.extended = false;
            return None;
        }
        if self.extended {
            self.extended = false;
            let pressed = byte & 0x80 == 0;
            let code = byte & 0x7F;
            let repeat = pressed && self.held_bit(code, true);
            self.set_held(code, true, pressed);
            let mut character = None;
            if pressed {
                character = match code {
                    0x1C => Some(b'\r'), // keypad Enter
                    0x35 => Some(b'/'),  // keypad /
                    0x37 => Some(b'*'),  // Print Screen label, keypad *
                    _ => None,
                };
            }
            if code == 0x1D {
                self.ctrl = pressed;
            } else if code == 0x38 {
                self.alt = pressed;
            }
            return Some(KeyEvent {
                code,
                extended: true,
                pressed,
                repeat,
                character,
                shift: self.shift,
                ctrl: self.ctrl,
                alt: self.alt,
                caps: self.caps,
            });
        }

        let pressed = byte & 0x80 == 0;
        let code = byte & 0x7F;
        let repeat = pressed && self.held_bit(code, false);
        self.set_held(code, false, pressed);
        let mut character = None;
        match code {
            0x2A | 0x36 => self.shift = pressed,
            0x1D => self.ctrl = pressed,
            0x38 => self.alt = pressed,
            0x3A => {
                if pressed {
                    self.caps = !self.caps;
                }
            }
            _ => {
                if pressed {
                    character = normal_key(code, self.shift, self.caps);
                }
            }
        }
        Some(KeyEvent {
            code,
            extended: false,
            pressed,
            repeat,
            character,
            shift: self.shift,
            ctrl: self.ctrl,
            alt: self.alt,
            caps: self.caps,
        })
    }
}

/// Scancode set 1 map for keys that produce text.
fn normal_key(code: u8, shift: bool, caps: bool) -> Option<u8> {
    let letter = |base: u8| Some(if shift ^ caps { base.to_ascii_uppercase() } else { base });
    let pair = |plain: u8, shifted: u8| Some(if shift { shifted } else { plain });

    match code {
        0x02 => pair(b'1', b'!'),
        0x03 => pair(b'2', b'@'),
        0x04 => pair(b'3', b'#'),
        0x05 => pair(b'4', b'$'),
        0x06 => pair(b'5', b'%'),
        0x07 => pair(b'6', b'^'),
        0x08 => pair(b'7', b'&'),
        0x09 => pair(b'8', b'*'),
        0x0A => pair(b'9', b'('),
        0x0B => pair(b'0', b')'),
        0x0C => pair(b'-', b'_'),
        0x0D => pair(b'=', b'+'),
        0x0E => Some(0x08), // Backspace
        0x0F => Some(b'\t'),
        0x10 => letter(b'q'),
        0x11 => letter(b'w'),
        0x12 => letter(b'e'),
        0x13 => letter(b'r'),
        0x14 => letter(b't'),
        0x15 => letter(b'y'),
        0x16 => letter(b'u'),
        0x17 => letter(b'i'),
        0x18 => letter(b'o'),
        0x19 => letter(b'p'),
        0x1A => pair(b'[', b'{'),
        0x1B => pair(b']', b'}'),
        0x1C => Some(b'\r'),
        0x1E => letter(b'a'),
        0x1F => letter(b's'),
        0x20 => letter(b'd'),
        0x21 => letter(b'f'),
        0x22 => letter(b'g'),
        0x23 => letter(b'h'),
        0x24 => letter(b'j'),
        0x25 => letter(b'k'),
        0x26 => letter(b'l'),
        0x27 => pair(b';', b':'),
        0x28 => pair(b'\'', b'"'),
        0x29 => pair(b'`', b'~'),
        0x2B => pair(b'\\', b'|'),
        0x2C => letter(b'z'),
        0x2D => letter(b'x'),
        0x2E => letter(b'c'),
        0x2F => letter(b'v'),
        0x30 => letter(b'b'),
        0x31 => letter(b'n'),
        0x32 => letter(b'm'),
        0x33 => pair(b',', b'<'),
        0x34 => pair(b'.', b'>'),
        0x35 => pair(b'/', b'?'),
        0x39 => Some(b' '),
        _ => None,
    }
}

fn push(byte: u8) {
    let head = HEAD.load(Ordering::Relaxed);
    let tail = TAIL.load(Ordering::Acquire);
    let next = (head as usize + 1) % BUFFER_SIZE;
    if next == tail as usize {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    unsafe {
        let buffer = &mut *ptr::addr_of_mut!(BUFFER);
        buffer[head as usize] = byte;
    }
    HEAD.store(next as u32, Ordering::Release);
    PUSHED.fetch_add(1, Ordering::Relaxed);
}

/// Non-blocking character read from the keyboard ring.
pub fn try_read_byte() -> Option<u8> {
    let tail = TAIL.load(Ordering::Relaxed);
    if tail == HEAD.load(Ordering::Acquire) {
        return None;
    }
    let byte = unsafe {
        let buffer = &*ptr::addr_of!(BUFFER);
        buffer[tail as usize]
    };
    TAIL.store(((tail as usize + 1) % BUFFER_SIZE) as u32, Ordering::Release);
    Some(byte)
}

/// Whether a decoded character is waiting in the ring.
pub fn has_byte() -> bool {
    TAIL.load(Ordering::Relaxed) != HEAD.load(Ordering::Acquire)
}

/// Drop every buffered character.
pub fn clear() {
    let was_enabled = crate::interrupts::enabled();
    crate::interrupts::disable();
    TAIL.store(0, Ordering::Relaxed);
    HEAD.store(0, Ordering::Relaxed);
    if was_enabled {
        crate::interrupts::enable();
    }
}

/// Reset the diagnostic counters, the raw byte history and the event queue.
pub fn clear_diagnostics() {
    let was_enabled = crate::interrupts::enabled();
    crate::interrupts::disable();
    RECEIVED.store(0, Ordering::Relaxed);
    PUSHED.store(0, Ordering::Relaxed);
    DROPPED.store(0, Ordering::Relaxed);
    RAW_COUNT.store(0, Ordering::Relaxed);
    unsafe {
        let raw = &mut *ptr::addr_of_mut!(RAW);
        *raw = [0; RAW_HISTORY];
    }
    EVENTS.lock().reset();
    if was_enabled {
        crate::interrupts::enable();
    }
}

/// IRQ1 handler: drain the controller and feed the global decoder.
pub fn on_irq() {
    let decoder = global_decoder();
    for _ in 0..16 {
        let status = unsafe { inb(STATUS_PORT) };
        // Port 0x60 is shared with the PS/2 mouse (IRQ12).  A byte whose
        // status AUX bit is set belongs to the mouse and must be left for the
        // mouse handler; consuming it here would decode a movement byte as a
        // key stroke (for example 0x08 -> '7').
        if status & STATUS_OUTPUT_FULL == 0 || status & STATUS_AUX_DATA != 0 {
            break;
        }
        let byte = unsafe { inb(DATA_PORT) };
        RECEIVED.fetch_add(1, Ordering::Relaxed);
        record_raw(byte);
        if let Some(event) = decoder.feed(byte) {
            if let Some(character) = event.character {
                push(character);
            }
            EVENTS.lock().push(event);
        }
    }
}

/// Poll the controller from task context.
///
/// The PS/2 interrupt line is level-sensitive: if a second byte arrives after
/// the handler has drained the buffer, an edge-triggered controller may never
/// deliver another interrupt.  Polling here keeps input working regardless of
/// the interrupt configuration and costs one port read per shell iteration.
///
/// Interrupts are masked for the whole drain so the IRQ handler cannot read the
/// same transfer between our status check and our data read (which duplicated
/// the first character of every typed line).
pub fn poll() {
    if !is_present() {
        return;
    }
    let was_enabled = crate::interrupts::enabled();
    crate::interrupts::disable();
    on_irq();
    if was_enabled {
        crate::interrupts::enable();
    }
}

static mut DECODER: Decoder = Decoder::new();

fn global_decoder() -> &'static mut Decoder {
    unsafe { &mut *ptr::addr_of_mut!(DECODER) }
}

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

unsafe fn write_command(command: u8) {
    if wait_input_empty() {
        outb(COMMAND_PORT, command);
    }
}

unsafe fn write_data(byte: u8) {
    if wait_input_empty() {
        outb(DATA_PORT, byte);
    }
}

/// Program the 8042 for port 1 and IRQ1.
///
/// The firmware already leaves the keyboard in scancode set 2 with the
/// controller translating to set 1 (configuration bit 6), which is the layout
/// this decoder expects.  Nano OS deliberately does not send `0xF0`/`0xF4`:
/// changing the keyboard's native set breaks the controller translation pair
/// and makes the host see undecodable bytes.
pub fn init() {
    unsafe {
        write_command(0xAD); // disable keyboard port
        drain_output();

        write_command(0x20); // read configuration byte
        let mut configuration = 0x45;
        if wait_output_full() {
            configuration = inb(DATA_PORT);
            PRESENT.store(configuration != 0xFF, Ordering::Relaxed);
        }

        configuration |= 0x01; // enable IRQ1
        configuration &= !0x10; // enable the port-1 clock
        configuration |= 0x40; // keep set-2 to set-1 translation
        write_command(0x60); // write configuration byte
        write_data(configuration);

        write_command(0xAE); // enable keyboard port
        drain_output();
    }
}

pub fn is_present() -> bool {
    PRESENT.load(Ordering::Relaxed)
}

pub fn print_status() {
    crate::println!(
        "  Keyboard    : {} (PS/2, IRQ1, set-2 keyboard, controller translates to set 1)",
        if is_present() { "controller ready" } else { "not detected" }
    );
    crate::println!(
        "  Input       : {} bytes received, {} characters queued, {} dropped",
        RECEIVED.load(Ordering::Relaxed),
        PUSHED.load(Ordering::Relaxed),
        DROPPED.load(Ordering::Relaxed)
    );
    let events = event_stats();
    crate::println!(
        "  Key events  : {} make, {} release, {} queued, {} dropped",
        events.makes,
        events.releases,
        events.queued,
        events.dropped
    );
    if events.makes + events.releases > 0 {
        crate::println!(
            "  Last event  : code {:#04x} {}, repeat {}, char {:?}, shift {} ctrl {} alt {} caps {}",
            events.last.code,
            if events.last.pressed { "make" } else { "release" },
            events.last.repeat,
            events.last.character.map(|byte| byte as char),
            if events.last.shift { "on" } else { "off" },
            if events.last.ctrl { "on" } else { "off" },
            if events.last.alt { "on" } else { "off" },
            if events.last.caps { "on" } else { "off" }
        );
    }
    let total = RAW_COUNT.load(Ordering::Relaxed);
    if total == 0 {
        return;
    }
    let shown = core::cmp::min(total as usize, RAW_HISTORY);
    let raw = unsafe { &*ptr::addr_of!(RAW) };
    let mut text = [0u8; RAW_HISTORY * 3];
    let mut length = 0usize;
    for index in 0..shown {
        let slot = (total as usize + RAW_HISTORY - shown + index) % RAW_HISTORY;
        let byte = raw[slot];
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        text[length] = HEX[(byte >> 4) as usize];
        text[length + 1] = HEX[(byte & 0xF) as usize];
        text[length + 2] = b' ';
        length += 3;
    }
    if let Ok(line) = core::str::from_utf8(&text[..length]) {
        crate::println!("  Raw bytes   : {}", line.trim_end());
    }
}

/// Decode, modifier, typed-event and ring-buffer self-test with synthetic
/// scancodes.
pub fn run_selftest() -> bool {
    let mut decoder = Decoder::new();
    let mut decoded = [0u8; 16];
    let mut length = 0usize;

    let sequence = [
        0x2A, 0x31, 0xAA, // Shift make, N, Shift release
        0x1E, 0x31, 0x18, // a, n, o
        0x0E, // backspace
        0x2A, 0x02, 0xAA, // Shift + 1 -> '!'
        0x1C, // Enter
    ];
    let mut synthetic_events = 0u32;
    for byte in sequence {
        if let Some(event) = decoder.feed(byte) {
            synthetic_events += 1;
            if let Some(character) = event.character {
                if length < decoded.len() {
                    decoded[length] = character;
                    length += 1;
                }
            }
        }
    }

    let expected = [b'N', b'a', b'n', b'o', 0x08, b'!', b'\r'];
    let decode_ok = length == expected.len() && decoded[..length] == expected;
    let all_events = synthetic_events == sequence.len() as u32;

    // Make/release and modifier state on events.
    let mut mods = Decoder::new();
    let shift_make = mods.feed(0x2A);
    let letter = mods.feed(0x1E);
    let letter_release = mods.feed(0x9E);
    let shift_release = mods.feed(0xAA);
    let ctrl_make = mods.feed(0x1D);
    let ctrl_release = mods.feed(0x9D);
    let modifiers_ok = shift_make
        .map_or(false, |event| event.pressed && event.modifier() && event.shift)
        && letter
            .map_or(false, |event| event.character == Some(b'A') && event.shift)
        && letter_release
            .map_or(false, |event| !event.pressed && event.character.is_none())
        && shift_release.map_or(false, |event| !event.pressed && !event.shift)
        && ctrl_make.map_or(false, |event| event.pressed && event.ctrl)
        && ctrl_release.map_or(false, |event| !event.pressed && !event.ctrl);

    // Caps lock applies to letters only and toggles on the make code.
    let mut caps = Decoder::new();
    let caps_on = caps.feed(0x3A).map_or(false, |event| event.caps)
        && caps.feed(0x1E).and_then(|event| event.character) == Some(b'A');
    let caps_off = caps.feed(0x3A).map_or(false, |event| !event.caps)
        && caps.feed(0x1E).and_then(|event| event.character) == Some(b'a');

    // Extended keys produce events without characters (except keypad Enter).
    let mut extended = Decoder::new();
    let arrow_up = extended.feed(0xE0).is_none()
        && extended
            .feed(0x48)
            .map_or(false, |event| event.extended && event.pressed && event.code == 0x48);
    let keypad_enter = extended
        .feed(0xE0)
        .is_none()
        && extended.feed(0x1C).and_then(|event| event.character) == Some(b'\r');
    let ignored = extended.feed(0xE1).is_none();

    // Held-key tracking covers several simultaneous keys: alternating makes
    // of two held keys both report repeat, releasing one makes its next make
    // fresh while the other stays repeating.
    let mut repeats = Decoder::new();
    let first_make = repeats.feed(0x1E); // a make
    let second_make = repeats.feed(0x30); // b make
    let held_a_make = repeats.feed(0x1E); // a repeat while b is held
    let held_b_make = repeats.feed(0x30); // b repeat while a is held
    let release = repeats.feed(0x9E); // a release
    let fresh_make = repeats.feed(0x1E); // a make again, fresh
    let other_held_make = repeats.feed(0x30); // b still repeating
    let repeat_ok = first_make.map_or(false, |event| event.pressed && !event.repeat)
        && second_make.map_or(false, |event| event.pressed && !event.repeat)
        && held_a_make.map_or(false, |event| event.pressed && event.repeat)
        && held_b_make.map_or(false, |event| event.pressed && event.repeat)
        && release.map_or(false, |event| !event.pressed)
        && fresh_make.map_or(false, |event| event.pressed && !event.repeat)
        && other_held_make.map_or(false, |event| event.pressed && event.repeat);

    // Event queue round-trip on a private queue.
    let mut queue = EventQueue::new();
    let mut source = Decoder::new();
    for byte in [0x1E, 0x9E, 0x1F, 0x9F] {
        if let Some(event) = source.feed(byte) {
            queue.push(event);
        }
    }
    let first = queue.pop();
    let second = queue.pop();
    let third = queue.pop();
    let fourth = queue.pop();
    let event_queue_ok = first.map_or(false, |event| event.pressed && event.character == Some(b'a'))
        && second.map_or(false, |event| !event.pressed && event.code == 0x1E)
        && third.map_or(false, |event| event.pressed && event.character == Some(b's'))
        && fourth.map_or(false, |event| !event.pressed && event.code == 0x1F)
        && queue.pop().is_none()
        && queue.pushed == 4
        && queue.makes == 2
        && queue.releases == 2
        && queue.dropped == 0;

    // Ring buffer round-trip: order preserved, each byte consumed once.  The
    // injected characters are not user input, so the counters are restored.
    clear();
    let pushed_before = PUSHED.load(Ordering::Relaxed);
    for byte in *b"nano" {
        push(byte);
    }
    let mut ring = [0u8; 4];
    let mut ring_ok = true;
    for slot in ring.iter_mut() {
        match try_read_byte() {
            Some(byte) => *slot = byte,
            None => ring_ok = false,
        }
    }
    ring_ok = ring_ok && try_read_byte().is_none() && ring == *b"nano";
    PUSHED.store(pushed_before, Ordering::Relaxed);

    let passed = decode_ok
        && all_events
        && modifiers_ok
        && caps_on
        && caps_off
        && arrow_up
        && keypad_enter
        && ignored
        && repeat_ok
        && event_queue_ok
        && ring_ok;
    crate::println!(
        "  [9/24] keyboard input      : {} (scancode decode, modifiers, multi-key repeat, {} make/release events, ring {})",
        if passed { "PASS" } else { "FAIL" },
        event_queue_ok as u8,
        if ring_ok { "ok" } else { "error" }
    );
    passed
}
