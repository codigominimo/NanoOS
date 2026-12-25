//! Linear-framebuffer window manager and text console for Nano OS Modern.
//!
//! Limine hands the kernel a linear framebuffer with an RGB mask description.
//! Phase 4 turned the whole screen into one terminal; Phase 5 introduces the
//! GUI foundation: a desktop with a header and footer plus three framed
//! windows.
//!
//! * the **console** window owns the byte stream produced by `println!`;
//! * the **system** and **tasks** windows are composed by a background GUI task
//!   and refreshed with row-level damage tracking: a row is only repainted when
//!   its text actually changed, and the counters in `display` show how many
//!   rows were repainted versus skipped.
//!
//! Everything is static: no heap, no interrupts and no allocation, so the
//! module can run before the frame allocator exists and can be mirrored from
//! every `println!`.  Serial output remains the authoritative test channel.

use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::font8x16;
use crate::sync::SpinLock;

pub const CELL_WIDTH: usize = 8;
pub const CELL_HEIGHT: usize = 16;

/// Framebuffer geometry and colour layout as reported by the bootloader.
#[derive(Clone, Copy)]
pub struct Info {
    pub address: usize,
    pub width: usize,
    pub height: usize,
    pub pitch: usize,
    pub bpp: u16,
    pub red_mask_size: u8,
    pub red_mask_shift: u8,
    pub green_mask_size: u8,
    pub green_mask_shift: u8,
    pub blue_mask_size: u8,
    pub blue_mask_shift: u8,
}

/// Rectangle in pixels.  All drawing clamps to the screen.
#[derive(Clone, Copy)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Rect {
    const fn new(x: usize, y: usize, width: usize, height: usize) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    const EMPTY: Rect = Rect::new(0, 0, 0, 0);

    fn inset(&self, amount: usize) -> Rect {
        Rect {
            x: self.x + amount,
            y: self.y + amount,
            width: self.width.saturating_sub(amount * 2),
            height: self.height.saturating_sub(amount * 2),
        }
    }
}

// Palette ---------------------------------------------------------------

const DESKTOP: (u8, u8, u8) = (8, 12, 24);
const HEADER_BACKGROUND: (u8, u8, u8) = (24, 36, 64);
const HEADER_FOREGROUND: (u8, u8, u8) = (180, 220, 255);
const FOOTER_BACKGROUND: (u8, u8, u8) = (14, 20, 36);
const FOOTER_FOREGROUND: (u8, u8, u8) = (120, 150, 190);
const WINDOW_BACKGROUND: (u8, u8, u8) = (10, 15, 28);
const WINDOW_BORDER: (u8, u8, u8) = (56, 82, 128);
const TITLE_BACKGROUND: (u8, u8, u8) = (30, 46, 82);
const TITLE_FOREGROUND: (u8, u8, u8) = (196, 224, 255);
const FOCUS_TITLE_BACKGROUND: (u8, u8, u8) = (46, 84, 148);
const FOCUS_TITLE_FOREGROUND: (u8, u8, u8) = (245, 250, 255);
const TEXT: (u8, u8, u8) = (214, 226, 248);
const CURSOR: (u8, u8, u8) = (90, 140, 220);
const POINTER_FILL: (u8, u8, u8) = (250, 252, 255);
const POINTER_OUTLINE: (u8, u8, u8) = (8, 10, 18);

// Windows ---------------------------------------------------------------

pub const WINDOW_COUNT: usize = 3;
const CONSOLE_WINDOW: usize = 0;
const SYSTEM_WINDOW: usize = 1;
const TASKS_WINDOW: usize = 2;

#[derive(Clone, Copy)]
struct Window {
    rect: Rect,
    /// Area below the title bar, inside the border.
    content: Rect,
    title: &'static str,
    columns: usize,
    rows: usize,
}

impl Window {
    const EMPTY: Window = Window {
        rect: Rect::EMPTY,
        content: Rect::EMPTY,
        title: "",
        columns: 0,
        rows: 0,
    };

    fn is_valid(&self) -> bool {
        self.columns > 0 && self.rows > 0
    }
}

/// Low-level drawing surface.
struct Screen {
    address: usize,
    width: usize,
    height: usize,
    pitch: usize,
    bpp: u16,
    red_mask_size: u8,
    red_mask_shift: u8,
    green_mask_size: u8,
    green_mask_shift: u8,
    blue_mask_size: u8,
    blue_mask_shift: u8,
    windows: [Window; WINDOW_COUNT],
    enabled: bool,
}

impl Screen {
    const fn empty() -> Self {
        Self {
            address: 0,
            width: 0,
            height: 0,
            pitch: 0,
            bpp: 0,
            red_mask_size: 0,
            red_mask_shift: 0,
            green_mask_size: 0,
            green_mask_shift: 0,
            blue_mask_size: 0,
            blue_mask_shift: 0,
            windows: [Window::EMPTY; WINDOW_COUNT],
            enabled: false,
        }
    }

    fn bytes_per_pixel(&self) -> usize {
        (self.bpp / 8) as usize
    }

    fn pack(&self, colour: (u8, u8, u8)) -> u32 {
        let (red, green, blue) = colour;
        component(red, self.red_mask_size, self.red_mask_shift)
            | component(green, self.green_mask_size, self.green_mask_shift)
            | component(blue, self.blue_mask_size, self.blue_mask_shift)
    }

    unsafe fn write_pixel(&self, x: usize, y: usize, colour: u32) {
        if x >= self.width || y >= self.height {
            return;
        }
        let offset = y * self.pitch + x * self.bytes_per_pixel();
        let base = self.address as *mut u8;
        match self.bpp {
            32 => ptr::write_volatile(base.add(offset) as *mut u32, colour),
            24 => {
                ptr::write_volatile(base.add(offset), colour as u8);
                ptr::write_volatile(base.add(offset + 1), (colour >> 8) as u8);
                ptr::write_volatile(base.add(offset + 2), (colour >> 16) as u8);
            }
            _ => {}
        }
    }

    unsafe fn read_pixel(&self, x: usize, y: usize) -> u32 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        let offset = y * self.pitch + x * self.bytes_per_pixel();
        let base = self.address as *const u8;
        match self.bpp {
            32 => ptr::read_volatile(base.add(offset) as *const u32),
            24 => {
                ptr::read_volatile(base.add(offset)) as u32
                    | ((ptr::read_volatile(base.add(offset + 1)) as u32) << 8)
                    | ((ptr::read_volatile(base.add(offset + 2)) as u32) << 16)
            }
            _ => 0,
        }
    }

    fn fill(&self, rect: Rect, colour: u32) {
        for row in rect.y..(rect.y + rect.height).min(self.height) {
            for column in rect.x..(rect.x + rect.width).min(self.width) {
                unsafe { self.write_pixel(column, row, colour) };
            }
        }
    }

    fn draw_glyph(&self, x: usize, y: usize, character: u8, fg: u32, bg: u32) {
        let glyph = if (font8x16::FIRST..=126).contains(&character) {
            &font8x16::GLYPHS[(character - font8x16::FIRST) as usize]
        } else {
            &font8x16::GLYPHS[(b'?' - font8x16::FIRST) as usize]
        };
        for line in 0..font8x16::HEIGHT {
            let bits = glyph[line];
            for pixel in 0..font8x16::WIDTH {
                let colour = if bits & (1 << pixel) != 0 { fg } else { bg };
                unsafe { self.write_pixel(x + pixel, y + line, colour) };
            }
        }
    }

    /// Draw `text` at an arbitrary pixel position, at most `max_chars` glyphs.
    fn draw_text(&self, x: usize, y: usize, text: &str, max_chars: usize, fg: u32, bg: u32) {
        for (index, byte) in text.bytes().enumerate() {
            if index >= max_chars {
                break;
            }
            self.draw_glyph(x + index * CELL_WIDTH, y, byte, fg, bg);
        }
    }
}

fn component(value: u8, size: u8, shift: u8) -> u32 {
    if size == 0 {
        return 0;
    }
    let value = if size >= 8 {
        value as u32
    } else {
        (value as u32) >> (8 - size)
    };
    (value & ((1u32 << size) - 1)) << shift
}

// Line builder ----------------------------------------------------------

const LINE_CAPACITY: usize = 200;

/// Fixed-capacity ASCII line.  `Copy` so it can be cached and diffed.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Line {
    bytes: [u8; LINE_CAPACITY],
    len: usize,
}

impl Line {
    const EMPTY: Line = Line {
        bytes: [0; LINE_CAPACITY],
        len: 0,
    };

    fn push_byte(&mut self, byte: u8) {
        if self.len < LINE_CAPACITY {
            self.bytes[self.len] = byte;
            self.len += 1;
        }
    }

    fn push_str(&mut self, text: &str) {
        for byte in text.bytes() {
            self.push_byte(byte);
        }
    }

    fn push_usize(&mut self, mut value: usize) {
        let mut digits = [0u8; 20];
        let mut count = 0;
        if value == 0 {
            self.push_byte(b'0');
            return;
        }
        while value > 0 {
            digits[count] = b'0' + (value % 10) as u8;
            value /= 10;
            count += 1;
        }
        for index in 0..count {
            self.push_byte(digits[count - index - 1]);
        }
    }

    /// Append the low eight bits of `mask` as `0`/`1` characters.
    fn push_mask(&mut self, mask: u32) {
        for bit in (0..8).rev() {
            self.push_byte(if mask & (1 << bit) != 0 { b'1' } else { b'0' });
        }
    }

    /// Append spaces until the line is `columns` characters wide.
    fn pad(&mut self, columns: usize) {
        while self.len < columns && self.len < LINE_CAPACITY {
            self.push_byte(b' ');
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

// Status windows --------------------------------------------------------

const STATUS_LINES: usize = 24;

/// Deferred text surface with a per-row cache.
struct StatusWindow {
    lines: [Line; STATUS_LINES],
    cache: [Line; STATUS_LINES],
    count: usize,
    /// Rows painted by the previous flush; used to erase the tail when the
    /// window shrinks (for example when self-test tasks are reaped).
    drawn: usize,
    /// Rows repainted by the last refresh.
    repainted: u32,
    /// Rows whose text did not change.
    skipped: u32,
}

impl StatusWindow {
    const fn new() -> Self {
        Self {
            lines: [Line::EMPTY; STATUS_LINES],
            cache: [Line::EMPTY; STATUS_LINES],
            count: 0,
            drawn: 0,
            repainted: 0,
            skipped: 0,
        }
    }

    fn reset(&mut self) {
        self.count = 0;
        self.repainted = 0;
        self.skipped = 0;
    }

    fn add(&mut self, text: &str) {
        if self.count >= STATUS_LINES {
            return;
        }
        let mut line = Line::EMPTY;
        line.push_str(text);
        self.lines[self.count] = line;
        self.count += 1;
    }

    fn add_line(&mut self, line: Line) {
        if self.count >= STATUS_LINES {
            return;
        }
        self.lines[self.count] = line;
        self.count += 1;
    }

    fn add_kv(&mut self, key: &str, value: usize) {
        if self.count >= STATUS_LINES {
            return;
        }
        let mut line = Line::EMPTY;
        line.push_str(key);
        line.push_usize(value);
        self.lines[self.count] = line;
        self.count += 1;
    }
}

static SYSTEM_WINDOW_DATA: SpinLock<StatusWindow> = SpinLock::new(StatusWindow::new());
static TASKS_WINDOW_DATA: SpinLock<StatusWindow> = SpinLock::new(StatusWindow::new());

// Console ---------------------------------------------------------------

struct Console {
    column: usize,
    row: usize,
    cursor_drawn: bool,
    scrolls: u32,
}

impl Console {
    const fn empty() -> Self {
        Self {
            column: 0,
            row: 0,
            cursor_drawn: false,
            scrolls: 0,
        }
    }
}

static mut SCREEN: Screen = Screen::empty();
static mut CONSOLE: Console = Console::empty();

/// Serialises screen updates between tasks; interrupts are disabled while it
/// is held, so the timer and device interrupts cannot observe a half-drawn
/// pointer or title bar.
static DRAW_LOCK: SpinLock<()> = SpinLock::new(());

const CURSOR_WIDTH: usize = 11;
const CURSOR_HEIGHT: usize = 16;
const CURSOR_SHAPE: [u16; CURSOR_HEIGHT] = [
    0b00000000001,
    0b00000000011,
    0b00000000111,
    0b00000001111,
    0b00000011111,
    0b00000111111,
    0b00001111111,
    0b00011111111,
    0b00111111111,
    0b01111111111,
    0b11111111111,
    0b11111100111,
    0b11110000111,
    0b11100000111,
    0b11000000111,
    0b10000000111,
];

const ROUTED_KEY_CAPACITY: usize = 32;

/// A line committed by the focused window's editor and not yet consumed.
#[derive(Clone, Copy)]
pub struct EditedLine {
    buffer: [u8; ROUTED_KEY_CAPACITY],
    length: usize,
}

impl EditedLine {
    pub fn as_bytes(&self) -> &[u8] {
        &self.buffer[..self.length]
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }
}

/// Per-window key line editor state.  Printable keys insert at the cursor,
/// Backspace/Delete remove, Left/Right/Home/End move the cursor, Tab inserts
/// spaces to the next tab stop, Escape clears the line and Enter commits the
/// line for a consumer to collect with [`take_line`].
#[derive(Clone, Copy)]
struct WindowKeys {
    line: [u8; ROUTED_KEY_CAPACITY],
    length: usize,
    cursor: usize,
    routed: u32,
    edits: u32,
    committed: u32,
    consumed: u32,
    has_line: bool,
    last_line: [u8; ROUTED_KEY_CAPACITY],
    last_line_length: usize,
    last_key: u8,
}

impl WindowKeys {
    const EMPTY: Self = Self {
        line: [0; ROUTED_KEY_CAPACITY],
        length: 0,
        cursor: 0,
        routed: 0,
        edits: 0,
        committed: 0,
        consumed: 0,
        has_line: false,
        last_line: [0; ROUTED_KEY_CAPACITY],
        last_line_length: 0,
        last_key: 0,
    };

    fn insert(&mut self, byte: u8) -> bool {
        if self.length >= ROUTED_KEY_CAPACITY {
            return false;
        }
        let mut index = self.length;
        while index > self.cursor {
            self.line[index] = self.line[index - 1];
            index -= 1;
        }
        self.line[self.cursor] = byte;
        self.length += 1;
        self.cursor += 1;
        true
    }

    fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let mut index = self.cursor - 1;
        while index + 1 < self.length {
            self.line[index] = self.line[index + 1];
            index += 1;
        }
        self.length -= 1;
        self.line[self.length] = 0;
        self.cursor -= 1;
        true
    }

    fn delete(&mut self) -> bool {
        if self.cursor >= self.length {
            return false;
        }
        let mut index = self.cursor;
        while index + 1 < self.length {
            self.line[index] = self.line[index + 1];
            index += 1;
        }
        self.length -= 1;
        self.line[self.length] = 0;
        true
    }

    fn submit(&mut self) {
        let mut index = 0;
        while index < ROUTED_KEY_CAPACITY {
            self.last_line[index] = if index < self.length {
                self.line[index]
            } else {
                0
            };
            index += 1;
        }
        self.last_line_length = self.length;
        self.has_line = true;
        self.committed = self.committed.wrapping_add(1);
        self.length = 0;
        self.cursor = 0;
    }

    fn consume(&mut self) -> Option<EditedLine> {
        if !self.has_line {
            return None;
        }
        let mut buffer = [0u8; ROUTED_KEY_CAPACITY];
        let mut index = 0;
        while index < self.last_line_length {
            buffer[index] = self.last_line[index];
            index += 1;
        }
        self.has_line = false;
        self.last_line_length = 0;
        self.consumed = self.consumed.wrapping_add(1);
        Some(EditedLine {
            buffer,
            length: index,
        })
    }
}

#[derive(Clone, Copy)]
struct Pointer {
    x: usize,
    y: usize,
    visible: bool,
    drawn: bool,
    focus: usize,
    last_buttons: u8,
    clicks_total: u32,
    clicks: [u32; WINDOW_COUNT],
    mouse_events: u32,
    key_events: u32,
    moves: u32,
    last_key: crate::keyboard::KeyEvent,
    /// Line editor state and routed-key counters per window.
    keys: [WindowKeys; WINDOW_COUNT],
    last_routed: u8,
}

impl Pointer {
    const fn new() -> Self {
        Self {
            x: 0,
            y: 0,
            visible: false,
            drawn: false,
            focus: CONSOLE_WINDOW,
            last_buttons: 0,
            clicks_total: 0,
            clicks: [0; WINDOW_COUNT],
            mouse_events: 0,
            key_events: 0,
            moves: 0,
            last_key: crate::keyboard::KeyEvent::EMPTY,
            keys: [WindowKeys::EMPTY; WINDOW_COUNT],
            last_routed: 0,
        }
    }
}

static mut POINTER: Pointer = Pointer::new();
static mut POINTER_SAVE: [u32; CURSOR_WIDTH * CURSOR_HEIGHT] =
    [0; CURSOR_WIDTH * CURSOR_HEIGHT];

static REFRESH_FRAMES: AtomicU32 = AtomicU32::new(0);
static ROWS_REPAINTED: AtomicU32 = AtomicU32::new(0);
static ROWS_SKIPPED: AtomicU32 = AtomicU32::new(0);

fn screen() -> &'static mut Screen {
    unsafe { &mut *ptr::addr_of_mut!(SCREEN) }
}

fn console() -> &'static mut Console {
    unsafe { &mut *ptr::addr_of_mut!(CONSOLE) }
}

fn pointer() -> &'static mut Pointer {
    unsafe { &mut *ptr::addr_of_mut!(POINTER) }
}

fn pointer_snapshot() -> Pointer {
    let _guard = DRAW_LOCK.lock();
    *pointer()
}

// Layout ----------------------------------------------------------------

const MARGIN: usize = 8;
const GAP: usize = 8;
const HEADER_HEIGHT: usize = CELL_HEIGHT;
const FOOTER_HEIGHT: usize = CELL_HEIGHT;

fn build_window(rect: Rect, title: &'static str) -> Window {
    let inner = rect.inset(1);
    let title_bar = CELL_HEIGHT;
    let content = Rect {
        x: inner.x,
        y: inner.y + title_bar,
        width: inner.width,
        height: inner.height.saturating_sub(title_bar),
    };
    let columns = content.width / CELL_WIDTH;
    let rows = content.height / CELL_HEIGHT;
    Window {
        rect,
        content,
        title,
        columns,
        rows: rows.max(1),
    }
}

fn draw_title_bar(screen: &Screen, window: &Window, focused: bool) {
    let background = screen.pack(if focused {
        FOCUS_TITLE_BACKGROUND
    } else {
        TITLE_BACKGROUND
    });
    let foreground = screen.pack(if focused {
        FOCUS_TITLE_FOREGROUND
    } else {
        TITLE_FOREGROUND
    });
    let title_row = Rect::new(
        window.rect.x + 1,
        window.rect.y + 1,
        window.rect.width - 2,
        CELL_HEIGHT,
    );
    screen.fill(title_row, background);
    screen.draw_text(
        title_row.x + 4,
        title_row.y,
        window.title,
        window.columns.saturating_sub(1),
        foreground,
        background,
    );
}

fn draw_window_frame(screen: &Screen, window: &Window, focused: bool) {
    let border = screen.pack(WINDOW_BORDER);
    let background = screen.pack(WINDOW_BACKGROUND);

    screen.fill(window.rect, border);
    screen.fill(window.rect.inset(1), background);
    draw_title_bar(screen, window, focused);
}

fn draw_header(screen: &Screen) {
    let background = screen.pack(HEADER_BACKGROUND);
    let foreground = screen.pack(HEADER_FOREGROUND);
    screen.fill(Rect::new(0, 0, screen.width, HEADER_HEIGHT), background);

    let mut line = Line::EMPTY;
    line.push_str("Nano OS 0.23.0   |   Nano GUI windows + pointer + keys   |   Modern x86-64   |   ");
    line.push_usize(WINDOW_COUNT);
    line.push_str(" windows");
    screen.draw_text(
        MARGIN,
        0,
        line.as_str(),
        screen.width / CELL_WIDTH,
        foreground,
        background,
    );
}

fn draw_footer(screen: &Screen) {
    let background = screen.pack(FOOTER_BACKGROUND);
    let foreground = screen.pack(FOOTER_FOREGROUND);
    let y = screen.height - FOOTER_HEIGHT;
    screen.fill(Rect::new(0, y, screen.width, FOOTER_HEIGHT), background);

    let mut line = Line::EMPTY;
    line.push_str("COM1 IRQ4 115200 8N1   |   PS/2 keyboard IRQ1   |   ");
    line.push_usize(screen.width);
    line.push_byte(b'x');
    line.push_usize(screen.height);
    line.push_byte(b'x');
    line.push_usize(screen.bpp as usize);
    line.push_str(" bpp   |   row-damage + save-under pointer");
    screen.draw_text(
        MARGIN,
        y,
        line.as_str(),
        screen.width / CELL_WIDTH,
        foreground,
        background,
    );
}

// Console drawing -------------------------------------------------------

fn console_origin(window: &Window) -> (usize, usize) {
    (window.content.x, window.content.y)
}

fn fill_cell(screen: &Screen, window: &Window, column: usize, row: usize, bg: u32) {
    let (ox, oy) = console_origin(window);
    screen.fill(
        Rect::new(
            ox + column * CELL_WIDTH,
            oy + row * CELL_HEIGHT,
            CELL_WIDTH,
            CELL_HEIGHT,
        ),
        bg,
    );
}

fn draw_cell(screen: &Screen, window: &Window, column: usize, row: usize, byte: u8, bg: u32) {
    let (ox, oy) = console_origin(window);
    screen.draw_glyph(
        ox + column * CELL_WIDTH,
        oy + row * CELL_HEIGHT,
        byte,
        screen.pack(TEXT),
        bg,
    );
}

fn clear_console_window(screen: &Screen, window: &Window) {
    screen.fill(window.content, screen.pack(WINDOW_BACKGROUND));
}

fn erase_cursor(screen: &Screen, window: &Window, console: &mut Console) {
    if !console.cursor_drawn {
        return;
    }
    let (ox, oy) = console_origin(window);
    let x = ox + console.column * CELL_WIDTH;
    let y = oy + console.row * CELL_HEIGHT + CELL_HEIGHT - 2;
    screen.fill(
        Rect::new(x, y, CELL_WIDTH, 2),
        screen.pack(WINDOW_BACKGROUND),
    );
    console.cursor_drawn = false;
}

fn draw_cursor(screen: &Screen, window: &Window, console: &mut Console) {
    let (ox, oy) = console_origin(window);
    let x = ox + console.column * CELL_WIDTH;
    let y = oy + console.row * CELL_HEIGHT + CELL_HEIGHT - 2;
    screen.fill(Rect::new(x, y, CELL_WIDTH, 2), screen.pack(CURSOR));
    console.cursor_drawn = true;
}

// Pointer, focus and click dispatch --------------------------------------

fn pointer_shape_bit(column: usize, row: usize) -> bool {
    row < CURSOR_HEIGHT && column < CURSOR_WIDTH && CURSOR_SHAPE[row] & (1 << column) != 0
}

fn pointer_edge(column: usize, row: usize) -> bool {
    const OFFSETS: [(isize, isize); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];
    for (dx, dy) in OFFSETS {
        let neighbour_column = column as isize + dx;
        let neighbour_row = row as isize + dy;
        let inside = neighbour_column >= 0
            && neighbour_row >= 0
            && pointer_shape_bit(neighbour_column as usize, neighbour_row as usize);
        if !inside {
            return true;
        }
    }
    false
}

/// Save the pixels under the arrow and draw it at the pointer position.
fn pointer_draw(screen: &Screen, pointer: &mut Pointer) {
    if !pointer.visible || pointer.drawn {
        return;
    }
    let outline = screen.pack(POINTER_OUTLINE);
    let fill = screen.pack(POINTER_FILL);
    let save = unsafe { &mut *ptr::addr_of_mut!(POINTER_SAVE) };
    for row in 0..CURSOR_HEIGHT {
        for column in 0..CURSOR_WIDTH {
            if !pointer_shape_bit(column, row) {
                continue;
            }
            let x = pointer.x + column;
            let y = pointer.y + row;
            if x >= screen.width || y >= screen.height {
                continue;
            }
            let index = row * CURSOR_WIDTH + column;
            save[index] = unsafe { screen.read_pixel(x, y) };
            let colour = if pointer_edge(column, row) { outline } else { fill };
            unsafe { screen.write_pixel(x, y, colour) };
        }
    }
    pointer.drawn = true;
}

/// Restore the pixels saved underneath the arrow.
fn pointer_erase(screen: &Screen, pointer: &mut Pointer) {
    if !pointer.drawn {
        return;
    }
    let save = unsafe { &*ptr::addr_of!(POINTER_SAVE) };
    for row in 0..CURSOR_HEIGHT {
        for column in 0..CURSOR_WIDTH {
            if !pointer_shape_bit(column, row) {
                continue;
            }
            let x = pointer.x + column;
            let y = pointer.y + row;
            if x >= screen.width || y >= screen.height {
                continue;
            }
            let colour = save[row * CURSOR_WIDTH + column];
            unsafe { screen.write_pixel(x, y, colour) };
        }
    }
    pointer.drawn = false;
}

fn window_at(screen: &Screen, x: usize, y: usize) -> Option<usize> {
    for index in (0..WINDOW_COUNT).rev() {
        let window = &screen.windows[index];
        if window.rect.width > 0
            && window.rect.height > 0
            && x >= window.rect.x
            && x < window.rect.x + window.rect.width
            && y >= window.rect.y
            && y < window.rect.y + window.rect.height
        {
            return Some(index);
        }
    }
    None
}

fn set_focus(screen: &Screen, pointer: &mut Pointer, index: usize) {
    if index >= WINDOW_COUNT || index == pointer.focus {
        return;
    }
    let previous = pointer.focus;
    pointer.focus = index;
    if previous < WINDOW_COUNT {
        draw_title_bar(screen, &screen.windows[previous], false);
    }
    draw_title_bar(screen, &screen.windows[index], true);
}

fn click_at(screen: &Screen, pointer: &mut Pointer) {
    let Some(index) = window_at(screen, pointer.x, pointer.y) else {
        return;
    };
    pointer.clicks_total = pointer.clicks_total.wrapping_add(1);
    pointer.clicks[index] = pointer.clicks[index].wrapping_add(1);
    set_focus(screen, pointer, index);
}

fn apply_mouse_event(screen: &Screen, pointer: &mut Pointer, event: crate::mouse::Event) {
    pointer.mouse_events = pointer.mouse_events.wrapping_add(1);
    if event.dx != 0 || event.dy != 0 {
        pointer.moves = pointer.moves.wrapping_add(1);
    }
    // PS/2 reports positive dy upward; screen coordinates grow downward.
    let maximum_x = screen.width.saturating_sub(1) as isize;
    let maximum_y = screen.height.saturating_sub(1) as isize;
    pointer.x = (pointer.x as isize + event.dx as isize).clamp(0, maximum_x) as usize;
    pointer.y = (pointer.y as isize - event.dy as isize).clamp(0, maximum_y) as usize;

    let pressed = event.buttons & !pointer.last_buttons;
    if pressed & crate::mouse::BUTTON_LEFT != 0 {
        click_at(screen, pointer);
    }
    pointer.last_buttons = event.buttons;
}

/// Apply one pressed key event to a window's line editor.  Returns true when
/// the event was accepted as a text or editing action.
fn route_key(keys: &mut WindowKeys, event: crate::keyboard::KeyEvent) -> bool {
    if let Some(character) = event.character {
        match character {
            0x20..=0x7E => {
                let _ = keys.insert(character);
                keys.last_key = character;
                return true;
            }
            0x08 => {
                keys.backspace();
                keys.edits = keys.edits.wrapping_add(1);
                keys.last_key = 0x08;
                return true;
            }
            b'\r' | b'\n' => {
                keys.submit();
                keys.last_key = b'\r';
                return true;
            }
            b'\t' => {
                let spaces = 4 - (keys.cursor % 4);
                for _ in 0..spaces {
                    if !keys.insert(b' ') {
                        break;
                    }
                }
                keys.edits = keys.edits.wrapping_add(1);
                keys.last_key = b'\t';
                return true;
            }
            _ => {}
        }
    }
    if event.extended {
        match event.code {
            0x4B => {
                if keys.cursor > 0 {
                    keys.cursor -= 1;
                }
                keys.edits = keys.edits.wrapping_add(1);
                keys.last_key = event.code;
                true
            }
            0x4D => {
                if keys.cursor < keys.length {
                    keys.cursor += 1;
                }
                keys.edits = keys.edits.wrapping_add(1);
                keys.last_key = event.code;
                true
            }
            0x47 => {
                keys.cursor = 0;
                keys.edits = keys.edits.wrapping_add(1);
                keys.last_key = event.code;
                true
            }
            0x4F => {
                keys.cursor = keys.length;
                keys.edits = keys.edits.wrapping_add(1);
                keys.last_key = event.code;
                true
            }
            0x53 => {
                keys.delete();
                keys.edits = keys.edits.wrapping_add(1);
                keys.last_key = event.code;
                true
            }
            _ => false,
        }
    } else if event.code == 0x01 {
        keys.length = 0;
        keys.cursor = 0;
        keys.edits = keys.edits.wrapping_add(1);
        keys.last_key = 0x1B;
        true
    } else {
        false
    }
}

fn apply_key_event(screen: &Screen, pointer: &mut Pointer, event: crate::keyboard::KeyEvent) {
    pointer.key_events = pointer.key_events.wrapping_add(1);
    pointer.last_key = event;
    // Alt+Left / Alt+Right cycle keyboard focus across the three windows.
    if event.pressed && !event.repeat && event.alt && event.extended {
        if event.code == 0x4B || event.code == 0x4D {
            let step = if event.code == 0x4D { 1 } else { WINDOW_COUNT - 1 };
            let next = (pointer.focus + step) % WINDOW_COUNT;
            set_focus(screen, pointer, next);
            return;
        }
    }
    // Text and editing actions go to the focused window; Ctrl/Alt chords stay
    // with the window manager.
    if event.pressed && !event.ctrl && !event.alt {
        let focus = pointer.focus;
        if focus < WINDOW_COUNT {
            let (routed, last) = {
                let keys = &mut pointer.keys[focus];
                let routed = route_key(keys, event);
                if routed {
                    keys.routed = keys.routed.wrapping_add(1);
                    (true, keys.last_key)
                } else {
                    (false, 0)
                }
            };
            if routed {
                pointer.last_routed = last;
            }
        }
    }
}

/// Scroll the console content up by one cell row.
///
/// Only this window is touched, so the copy is done scanline by scanline with
/// the window width; the desktop and the other windows are never overwritten.
fn scroll_console(screen: &Screen, window: &Window, console: &mut Console) {
    let bytes_per_pixel = screen.bytes_per_pixel();
    let line_bytes = window.content.width * bytes_per_pixel;
    let rows = window.rows;

    for y in 0..(rows - 1) * CELL_HEIGHT {
        let source_offset = (window.content.y + y + CELL_HEIGHT) * screen.pitch
            + window.content.x * bytes_per_pixel;
        let target_offset =
            (window.content.y + y) * screen.pitch + window.content.x * bytes_per_pixel;
        // The source and destination rows overlap, so `copy_nonoverlapping`
        // would be undefined behaviour here.
        unsafe {
            ptr::copy(
                (screen.address + source_offset) as *const u8,
                (screen.address + target_offset) as *mut u8,
                line_bytes,
            );
        }
    }

    let last = Rect::new(
        window.content.x,
        window.content.y + (rows - 1) * CELL_HEIGHT,
        window.content.width,
        CELL_HEIGHT,
    );
    screen.fill(last, screen.pack(WINDOW_BACKGROUND));
    console.row = rows - 1;
    console.scrolls += 1;
    console.cursor_drawn = false;
}

// Status composition ----------------------------------------------------

fn compose_system(window: &mut StatusWindow) {
    window.reset();

    let ticks = crate::interrupts::ticks();
    let tasks = crate::task::count();
    let input = crate::input::stats();
    let (serial_rx, serial_dropped) = crate::console::rx_counters();

    window.add("Nano Core services");
    window.add("----------------------");
    let mut uptime = Line::EMPTY;
    uptime.push_str("Uptime   : ");
    uptime.push_usize((ticks / 100) as usize);
    uptime.push_str(" s");
    window.add_line(uptime);
    window.add(crate::interrupts::timer_name());
    window.add_kv("Tasks    : ", tasks);
    let mut running = Line::EMPTY;
    running.push_str("Running  : ");
    running.push_str(crate::task::current_name());
    window.lines[window.count] = running;
    window.count += 1;
    window.add_kv("Serial   : ", input.serial_bytes as usize);
    window.add_kv("Keyboard : ", input.keyboard_bytes as usize);
    window.add_kv("IRQ4 rx  : ", serial_rx as usize);
    window.add_kv("Dropped  : ", serial_dropped as usize);
    window.add_kv("Waiters  : ", input.waiters as usize);
    let mut mask = Line::EMPTY;
    mask.push_str("Mask     : ");
    mask.push_mask(input.mask);
    window.add_line(mask);
    window.add_kv("Blocks   : ", input.blocks as usize);
}

fn compose_tasks(window: &mut StatusWindow) {
    window.reset();
    window.add("Kernel task table");
    window.add("----------------------");
    window.add("Idx Name       State");

    for index in 0..crate::task::max_tasks() {
        let Some(info) = crate::task::info(index) else {
            continue;
        };
        let mut line = Line::EMPTY;
        line.push_usize(index);
        line.push_str("   ");
        line.push_str(info.name);
        line.pad(14);
        line.push_str(info.state.name());
        window.lines[window.count] = line;
        window.count += 1;
    }

    window.add("----------------------");
    window.add_kv("Context switches: ", crate::task::switch_count() as usize);
}

// Status flush ----------------------------------------------------------

/// Repaint the rows of `status` that differ from the cached text.
fn flush_status(
    screen: &Screen,
    window: &Window,
    status: &mut StatusWindow,
) -> (u32, u32) {
    let background = screen.pack(WINDOW_BACKGROUND);
    let foreground = screen.pack(TEXT);
    let mut repainted = 0;
    let mut skipped = 0;

    for row in 0..status.count {
        if row >= window.rows {
            break;
        }
        let line = status.lines[row];
        if line == status.cache[row] {
            skipped += 1;
            continue;
        }

        let y = window.content.y + row * CELL_HEIGHT;
        screen.fill(
            Rect::new(
                window.content.x,
                y,
                window.content.width,
                CELL_HEIGHT,
            ),
            background,
        );
        screen.draw_text(
            window.content.x,
            y,
            line.as_str(),
            window.columns,
            foreground,
            background,
        );
        status.cache[row] = line;
        repainted += 1;
    }

    // Erase rows that were painted by an earlier, longer composition.
    for row in status.count..status.drawn {
        if row >= window.rows {
            break;
        }
        let y = window.content.y + row * CELL_HEIGHT;
        screen.fill(
            Rect::new(
                window.content.x,
                y,
                window.content.width,
                CELL_HEIGHT,
            ),
            background,
        );
        status.cache[row] = Line::EMPTY;
        repainted += 1;
    }
    status.drawn = status.count;

    status.repainted = repainted;
    status.skipped = skipped;
    (repainted, skipped)
}

// Public API ------------------------------------------------------------

/// Configure the screen, lay out the desktop and draw every window.
pub fn init(info: Info) -> bool {
    if info.bpp != 32 && info.bpp != 24 {
        return false;
    }
    let bytes_per_pixel = (info.bpp / 8) as usize;
    if info.width < CELL_WIDTH * 60
        || info.height < CELL_HEIGHT * 20
        || info.pitch < info.width * bytes_per_pixel
        || info.address == 0
    {
        return false;
    }

    let screen = screen();
    *screen = Screen {
        address: info.address,
        width: info.width,
        height: info.height,
        pitch: info.pitch,
        bpp: info.bpp,
        red_mask_size: info.red_mask_size,
        red_mask_shift: info.red_mask_shift,
        green_mask_size: info.green_mask_size,
        green_mask_shift: info.green_mask_shift,
        blue_mask_size: info.blue_mask_size,
        blue_mask_shift: info.blue_mask_shift,
        windows: [Window::EMPTY; WINDOW_COUNT],
        enabled: true,
    };

    let area_y = HEADER_HEIGHT + MARGIN;
    let area_height = screen.height - area_y - FOOTER_HEIGHT - MARGIN;
    let right_width = (screen.width / 4).max(240).min(screen.width / 2);
    let console_width = screen
        .width
        .saturating_sub(MARGIN * 2 + GAP + right_width);
    let right_x = MARGIN + console_width + GAP;
    let system_height = area_height.saturating_sub(GAP) / 2;

    screen.windows[CONSOLE_WINDOW] = build_window(
        Rect::new(MARGIN, area_y, console_width, area_height),
        "Console - Nano Core 0.23.0",
    );
    screen.windows[SYSTEM_WINDOW] = build_window(
        Rect::new(right_x, area_y, right_width, system_height),
        "System",
    );
    screen.windows[TASKS_WINDOW] = build_window(
        Rect::new(
            right_x,
            area_y + system_height + GAP,
            right_width,
            area_height.saturating_sub(system_height + GAP),
        ),
        "Tasks",
    );

    let pointer = pointer();
    *pointer = Pointer::new();
    pointer.x = screen.width / 2;
    pointer.y = screen.height / 2;
    pointer.visible = true;
    let focus = pointer.focus;

    let background = screen.pack(DESKTOP);
    screen.fill(Rect::new(0, 0, screen.width, screen.height), background);

    for index in 0..WINDOW_COUNT {
        draw_window_frame(&*screen, &screen.windows[index], index == focus);
    }
    clear_console_window(&*screen, &screen.windows[CONSOLE_WINDOW]);

    let console = console();
    *console = Console {
        column: 0,
        row: 0,
        cursor_drawn: false,
        scrolls: 0,
    };

    draw_header(&*screen);
    draw_footer(&*screen);
    draw_cursor(&*screen, &screen.windows[CONSOLE_WINDOW], console);
    pointer_draw(&*screen, pointer);
    true
}

pub fn is_enabled() -> bool {
    screen().enabled
}

/// Drain queued mouse and typed key events into pointer movement, clicks,
/// focus changes and keyboard routing counters.  Called by the GUI task on
/// Modern; the caller is serialised with console output via `DRAW_LOCK`.
pub fn poll_input() {
    let screen = screen();
    if !screen.enabled {
        return;
    }
    let _guard = DRAW_LOCK.lock();
    let pointer = pointer();
    pointer_erase(&*screen, pointer);
    while let Some(event) = crate::mouse::try_read() {
        apply_mouse_event(&*screen, pointer, event);
    }
    while let Some(event) = crate::keyboard::try_read_event() {
        apply_key_event(&*screen, pointer, event);
    }
    pointer_draw(&*screen, pointer);
}

/// Number of windows the compositor owns.
pub fn window_count() -> usize {
    if screen().enabled {
        WINDOW_COUNT
    } else {
        0
    }
}

/// Mirror one byte of console output into the console window.
pub fn put(byte: u8) {
    let screen = screen();
    if !screen.enabled {
        return;
    }
    let window = &screen.windows[CONSOLE_WINDOW];
    let console = console();
    if !window.is_valid() {
        return;
    }
    let _guard = DRAW_LOCK.lock();
    let pointer = pointer();
    // The console may paint underneath the pointer; remove the arrow first and
    // redraw it above the new contents afterwards.
    pointer_erase(&*screen, pointer);

    let background = screen.pack(WINDOW_BACKGROUND);
    let foreground = screen.pack(TEXT);

    erase_cursor(&*screen, window, console);
    match byte {
        b'\r' => console.column = 0,
        b'\n' => {
            console.column = 0;
            console.row += 1;
        }
        0x08 => {
            if console.column > 0 {
                console.column -= 1;
            } else if console.row > 0 {
                console.row -= 1;
                console.column = window.columns - 1;
            }
            fill_cell(&*screen, window, console.column, console.row, background);
        }
        b'\t' => {
            console.column = ((console.column / 8 + 1) * 8).min(window.columns - 1);
        }
        0x20..=0x7E => {
            draw_cell(&*screen, window, console.column, console.row, byte, background);
            console.column += 1;
            if console.column >= window.columns {
                console.column = 0;
                console.row += 1;
            }
        }
        _ => {}
    }

    if console.row >= window.rows {
        scroll_console(&*screen, window, console);
    }
    draw_cursor(&*screen, window, console);
    pointer_draw(&*screen, pointer);
    let _ = foreground;
}

/// Recompose the status windows and repaint only the rows that changed.
///
/// Called by the GUI task a few times per second.  The console window is drawn
/// immediately by [`put`], so this only touches the two service windows.
pub fn refresh() {
    let screen = screen();
    if !screen.enabled {
        return;
    }
    let _guard = DRAW_LOCK.lock();
    let pointer = pointer();
    pointer_erase(&*screen, pointer);
    REFRESH_FRAMES.fetch_add(1, Ordering::Relaxed);

    {
        let mut status = SYSTEM_WINDOW_DATA.lock();
        compose_system(&mut status);
        let (repainted, skipped) =
            flush_status(&*screen, &screen.windows[SYSTEM_WINDOW], &mut status);
        ROWS_REPAINTED.fetch_add(repainted, Ordering::Relaxed);
        ROWS_SKIPPED.fetch_add(skipped, Ordering::Relaxed);
    }

    {
        let mut status = TASKS_WINDOW_DATA.lock();
        compose_tasks(&mut status);
        let (repainted, skipped) =
            flush_status(&*screen, &screen.windows[TASKS_WINDOW], &mut status);
        ROWS_REPAINTED.fetch_add(repainted, Ordering::Relaxed);
        ROWS_SKIPPED.fetch_add(skipped, Ordering::Relaxed);
    }
    pointer_draw(&*screen, pointer);
}

/// (frames, rows repainted, rows skipped) since boot.
pub fn refresh_counters() -> (u32, u32, u32) {
    (
        REFRESH_FRAMES.load(Ordering::Relaxed),
        ROWS_REPAINTED.load(Ordering::Relaxed),
        ROWS_SKIPPED.load(Ordering::Relaxed),
    )
}

/// Print pointer, focus and routed event diagnostics (Modern console).
pub fn print_pointer_status() {
    let screen = screen();
    if !screen.enabled {
        crate::println!("  GUI pointer : not available (no framebuffer)");
        return;
    }
    let pointer = pointer_snapshot();
    let focus_title = if pointer.focus < WINDOW_COUNT {
        screen.windows[pointer.focus].title
    } else {
        "none"
    };
    crate::println!(
        "  GUI pointer : {},{} {}  focus {} [{}]  {} mouse events ({} moves), {} key events",
        pointer.x,
        pointer.y,
        if pointer.visible { "visible" } else { "hidden" },
        focus_title,
        pointer.focus,
        pointer.mouse_events,
        pointer.moves,
        pointer.key_events
    );
    crate::println!(
        "  GUI clicks  : {} total (console {}, system {}, tasks {}), last buttons {:#05b}",
        pointer.clicks_total,
        pointer.clicks[CONSOLE_WINDOW],
        pointer.clicks[SYSTEM_WINDOW],
        pointer.clicks[TASKS_WINDOW],
        pointer.last_buttons
    );
    if pointer.key_events > 0 {
        crate::println!(
            "  GUI keys    : last code {:#04x} {}, repeat {}, alt {} ctrl {} shift {}",
            pointer.last_key.code,
            if pointer.last_key.pressed { "make" } else { "release" },
            pointer.last_key.repeat,
            if pointer.last_key.alt { "on" } else { "off" },
            if pointer.last_key.ctrl { "on" } else { "off" },
            if pointer.last_key.shift { "on" } else { "off" }
        );
    }
    crate::println!(
        "  GUI routes  : console {}, system {}, tasks {} keys; last {:#04x}",
        pointer.keys[CONSOLE_WINDOW].routed,
        pointer.keys[SYSTEM_WINDOW].routed,
        pointer.keys[TASKS_WINDOW].routed,
        pointer.last_routed
    );
    let focus_keys = if pointer.focus < WINDOW_COUNT {
        pointer.keys[pointer.focus]
    } else {
        WindowKeys::EMPTY
    };
    crate::println!(
        "  GUI edit    : focus {} line {}/{} cursor {}, {} edits, {} committed, {} consumed, last submit {} bytes",
        pointer.focus,
        focus_keys.length,
        ROUTED_KEY_CAPACITY,
        focus_keys.cursor,
        focus_keys.edits,
        focus_keys.committed,
        focus_keys.consumed,
        focus_keys.last_line_length
    );
}

/// Take the line most recently committed in `window`, if a consumer has not
/// collected it yet.  The line editor resets on Enter and queues one line.
pub fn take_line(window: usize) -> Option<EditedLine> {
    let screen = screen();
    if !screen.enabled || window >= WINDOW_COUNT {
        return None;
    }
    let _guard = DRAW_LOCK.lock();
    pointer().keys[window].consume()
}

pub fn print_status() {
    let screen = screen();
    if !screen.enabled {
        crate::println!("  Display     : no linear framebuffer (serial only)");
        return;
    }
    let console = console();
    let console_window = &screen.windows[CONSOLE_WINDOW];
    crate::println!(
        "  Display     : framebuffer {:#x}, {}x{} @ {} bpp",
        screen.address,
        screen.width,
        screen.height,
        screen.bpp
    );
    crate::println!("  Windows     : {} (console with title bars, borders and row damage)", WINDOW_COUNT);
    for (index, window) in screen.windows.iter().enumerate() {
        crate::println!(
            "    [{}] {:<28} at {},{}  {}x{} cells",
            index,
            window.title,
            window.rect.x,
            window.rect.y,
            window.columns,
            window.rows
        );
    }
    let (frames, repainted, skipped) = refresh_counters();
    crate::println!(
        "  Refresh     : {} frames, {} row redraws, {} rows skipped",
        frames,
        repainted,
        skipped
    );
    crate::println!(
        "  Console     : cursor {},{}  scrolls {}  font {}x{}",
        console.column,
        console.row,
        console.scrolls,
        CELL_WIDTH,
        CELL_HEIGHT
    );
    crate::println!(
        "  Console area: {} columns, {} rows ({}x{})",
        console_window.columns,
        console_window.rows,
        console_window.columns * CELL_WIDTH,
        console_window.rows * CELL_HEIGHT
    );
    print_pointer_status();
}

/// Window manager self-test: writable framebuffer, three framed windows, a
/// save-under pointer with focus/click dispatch, and a second refresh that
/// repaints almost nothing because no text changed.
pub fn run_selftest() -> bool {
    let screen = screen();
    if !screen.enabled {
        crate::println!("  [10/26] display windows    : FAIL (no framebuffer)");
        return false;
    }

    let (pixel_ok, pointer_ok, edit_ok) = {
        let _guard = DRAW_LOCK.lock();
        let pointer = pointer();
        let was_drawn = pointer.drawn;
        pointer_erase(&*screen, pointer);

        let console_window = &screen.windows[CONSOLE_WINDOW];
        let x = console_window.content.x + console_window.content.width / 2;
        let y = console_window.content.y + console_window.content.height / 2;
        let original = unsafe { screen.read_pixel(x, y) };
        let colour = screen.pack((255, 0, 255));
        unsafe { screen.write_pixel(x, y, colour) };
        let readback = unsafe { screen.read_pixel(x, y) };
        unsafe { screen.write_pixel(x, y, original) };
        let pixel_ok = readback == colour;

        // Synthetic click inside another window must dispatch to it and move
        // focus.  Then feed a key sequence to its line editor: insert, insert,
        // Backspace, insert, Left, insert at cursor, Delete, Enter.  The
        // committed line must be collectable once and the editor reset.
        let saved = *pointer;
        let start_focus = saved.focus;
        let other = (start_focus + 1) % WINDOW_COUNT;
        let rect = screen.windows[other].rect;
        pointer.x = rect.x + rect.width / 2;
        pointer.y = rect.y + rect.height / 2;
        let before_clicks = pointer.clicks[other];
        click_at(&*screen, pointer);
        let click_ok =
            pointer.focus == other && pointer.clicks[other] == before_clicks + 1;

        pointer.keys[other] = WindowKeys::EMPTY;
        let sequence: [(u8, bool, Option<u8>); 8] = [
            (0x23, false, Some(b'h')),
            (0x17, false, Some(b'i')),
            (0x0E, false, Some(0x08)),
            (0x02, false, Some(b'!')),
            (0x4B, true, None),
            (0x12, false, Some(b'e')),
            (0x53, true, None),
            (0x1C, false, Some(b'\r')),
        ];
        for (code, extended, character) in sequence {
            let event = crate::keyboard::KeyEvent {
                code,
                extended,
                pressed: true,
                repeat: false,
                character,
                shift: false,
                ctrl: false,
                alt: false,
                caps: false,
            };
            apply_key_event(&*screen, pointer, event);
        }
        let consumed = pointer.keys[other].consume();
        let line_ok = consumed.map_or(false, |line| {
            line.as_bytes() == b"he" && line.len() == 2 && !line.is_empty()
        });
        let edit_ok = line_ok
            && pointer.keys[other].consume().is_none()
            && pointer.keys[other].routed == sequence.len() as u32
            && pointer.keys[other].edits == 3
            && pointer.keys[other].committed == 1
            && pointer.keys[other].consumed == 1
            && pointer.keys[other].length == 0
            && pointer.keys[other].cursor == 0
            && pointer.last_routed == b'\r';
        let pointer_ok = click_ok;
        set_focus(&*screen, pointer, start_focus);
        *pointer = saved;
        if was_drawn {
            pointer_draw(&*screen, pointer);
        } else {
            pointer.drawn = false;
        }
        (pixel_ok, pointer_ok, edit_ok)
    };

    let console_window = &screen.windows[CONSOLE_WINDOW];

    // Damage tracking: two consecutive refreshes.  The second one must repaint
    // only the few rows whose text genuinely changed (the uptime line, the
    // running-task line and the context-switch counter), not the whole window.
    // Interrupts stay off across the measurement so the GUI task and the timer
    // cannot refresh or advance the tick counter in between.
    let was_enabled = crate::interrupts::enabled();
    crate::interrupts::disable();
    let (_, repainted_before, _) = refresh_counters();
    refresh();
    let (_, repainted_mid, _) = refresh_counters();
    refresh();
    let (_, repainted_after, _) = refresh_counters();
    if was_enabled {
        crate::interrupts::enable();
    }
    let first = repainted_mid.wrapping_sub(repainted_before);
    let second = repainted_after.wrapping_sub(repainted_mid);
    let stable = second <= 3 && second <= first;

    let windows_ok = window_count() == WINDOW_COUNT;
    let columns_ok = console_window.columns >= 80 && console_window.rows >= 20;
    let passed = pixel_ok && stable && pointer_ok && edit_ok && windows_ok && columns_ok;

    crate::println!(
        "  [10/26] display windows    : {} ({}x{} @ {} bpp, {} windows, {}x{} console, {} then {} redraws, pixel {}, pointer/focus {}, key edit {})",
        if passed { "PASS" } else { "FAIL" },
        screen.width,
        screen.height,
        screen.bpp,
        window_count(),
        console_window.columns,
        console_window.rows,
        first,
        second,
        if pixel_ok { "ok" } else { "error" },
        if pointer_ok { "ok" } else { "error" },
        if edit_ok { "ok" } else { "error" }
    );
    passed
}
