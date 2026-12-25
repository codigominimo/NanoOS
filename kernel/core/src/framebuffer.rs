//! Linear framebuffer: drawing primitives and the text console of Nano OS
//! Modern.
//!
//! The console fills the whole screen until the `desktop.windows` module is
//! loaded; the module then confines it to a window and draws the rest of the
//! screen through [`crate::desktop`].  Serial output remains the authoritative
//! test channel.

use core::ptr;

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

const BACKGROUND: (u8, u8, u8) = (10, 15, 28);
const TEXT: (u8, u8, u8) = (214, 226, 248);
const CURSOR: (u8, u8, u8) = (90, 140, 220);

const EMPTY_INFO: Info = Info {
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
};

/// The console's pixel origin, size in cells and cursor.
struct Console {
    x: usize,
    y: usize,
    columns: usize,
    rows: usize,
    column: usize,
    row: usize,
    scrolls: u32,
}

static mut INFO: Info = EMPTY_INFO;
static mut CONSOLE: Console = Console {
    x: 0,
    y: 0,
    columns: 0,
    rows: 0,
    column: 0,
    row: 0,
    scrolls: 0,
};

/// Serialises screen updates and every call into the desktop module.
/// Interrupts are disabled while it is held.
pub(crate) static DRAW_LOCK: SpinLock<()> = SpinLock::new(());

fn info() -> Info {
    unsafe { *ptr::addr_of!(INFO) }
}

fn console() -> &'static mut Console {
    unsafe { &mut *ptr::addr_of_mut!(CONSOLE) }
}

fn component(value: u8, size: u8, shift: u8) -> u32 {
    if size == 0 {
        return 0;
    }
    let value = if size >= 8 {
        (value as u32) << (size - 8)
    } else {
        (value >> (8 - size)) as u32
    };
    value << shift
}

pub(crate) fn pack((red, green, blue): (u8, u8, u8)) -> u32 {
    let info = info();
    component(red, info.red_mask_size, info.red_mask_shift)
        | component(green, info.green_mask_size, info.green_mask_shift)
        | component(blue, info.blue_mask_size, info.blue_mask_shift)
}

/// Geometry and address, or `None` without a usable framebuffer.
pub(crate) fn geometry() -> Option<Info> {
    is_enabled().then(info)
}

pub(crate) fn write_pixel(x: usize, y: usize, colour: u32) {
    let info = info();
    if x >= info.width || y >= info.height {
        return;
    }
    let offset = y * info.pitch + x * (info.bpp / 8) as usize;
    let base = info.address as *mut u8;
    // In bounds: `init` checked the pitch and the coordinates are on screen.
    unsafe {
        match info.bpp {
            32 => ptr::write_volatile(base.add(offset) as *mut u32, colour),
            24 => {
                ptr::write_volatile(base.add(offset), colour as u8);
                ptr::write_volatile(base.add(offset + 1), (colour >> 8) as u8);
                ptr::write_volatile(base.add(offset + 2), (colour >> 16) as u8);
            }
            _ => {}
        }
    }
}

pub(crate) fn read_pixel(x: usize, y: usize) -> u32 {
    let info = info();
    if x >= info.width || y >= info.height {
        return 0;
    }
    let offset = y * info.pitch + x * (info.bpp / 8) as usize;
    let base = info.address as *const u8;
    unsafe {
        match info.bpp {
            32 => ptr::read_volatile(base.add(offset) as *const u32),
            24 => {
                ptr::read_volatile(base.add(offset)) as u32
                    | ((ptr::read_volatile(base.add(offset + 1)) as u32) << 8)
                    | ((ptr::read_volatile(base.add(offset + 2)) as u32) << 16)
            }
            _ => 0,
        }
    }
}

pub(crate) fn fill(x: usize, y: usize, width: usize, height: usize, colour: u32) {
    let info = info();
    for row in y..y.saturating_add(height).min(info.height) {
        for column in x..x.saturating_add(width).min(info.width) {
            write_pixel(column, row, colour);
        }
    }
}

pub(crate) fn draw_glyph(x: usize, y: usize, character: u8, fg: u32, bg: u32) {
    let glyph = if (font8x16::FIRST..=126).contains(&character) {
        &font8x16::GLYPHS[(character - font8x16::FIRST) as usize]
    } else {
        &font8x16::GLYPHS[(b'?' - font8x16::FIRST) as usize]
    };
    for line in 0..font8x16::HEIGHT {
        let bits = glyph[line];
        for pixel in 0..font8x16::WIDTH {
            let colour = if bits & (1 << pixel) != 0 { fg } else { bg };
            write_pixel(x + pixel, y + line, colour);
        }
    }
}

fn draw_cursor(visible: bool) {
    let console = console();
    let colour = pack(if visible { CURSOR } else { BACKGROUND });
    fill(
        console.x + console.column * CELL_WIDTH,
        console.y + console.row * CELL_HEIGHT + CELL_HEIGHT - 2,
        CELL_WIDTH,
        2,
        colour,
    );
}

/// Move the console to a pixel area and clear it.  The caller holds
/// [`DRAW_LOCK`] or runs before anything else can draw.
pub(crate) fn set_console_area(x: usize, y: usize, columns: usize, rows: usize) {
    let info = info();
    let columns = columns.min(info.width.saturating_sub(x) / CELL_WIDTH);
    let rows = rows.min(info.height.saturating_sub(y) / CELL_HEIGHT);
    *console() = Console {
        x,
        y,
        columns,
        rows,
        column: 0,
        row: 0,
        scrolls: 0,
    };
    fill(x, y, columns * CELL_WIDTH, rows * CELL_HEIGHT, pack(BACKGROUND));
    if columns > 0 && rows > 0 {
        draw_cursor(true);
    }
}

/// Give the whole screen back to the console.
pub(crate) fn reset_console_area() {
    let info = info();
    fill(0, 0, info.width, info.height, pack(BACKGROUND));
    set_console_area(0, 0, info.width / CELL_WIDTH, info.height / CELL_HEIGHT);
}

/// (column, row, scrolls) of the console.
pub(crate) fn console_state() -> (usize, usize, u32) {
    let console = console();
    (console.column, console.row, console.scrolls)
}

/// Scroll the console area up by one cell row, scanline by scanline so nothing
/// outside it is touched.
fn scroll() {
    let info = info();
    let console = console();
    let bytes_per_pixel = (info.bpp / 8) as usize;
    let line_bytes = console.columns * CELL_WIDTH * bytes_per_pixel;
    for y in 0..(console.rows - 1) * CELL_HEIGHT {
        let source = (console.y + y + CELL_HEIGHT) * info.pitch + console.x * bytes_per_pixel;
        let target = (console.y + y) * info.pitch + console.x * bytes_per_pixel;
        // Source and destination rows overlap, so use a memmove.
        unsafe {
            ptr::copy(
                (info.address + source) as *const u8,
                (info.address + target) as *mut u8,
                line_bytes,
            );
        }
    }
    fill(
        console.x,
        console.y + (console.rows - 1) * CELL_HEIGHT,
        console.columns * CELL_WIDTH,
        CELL_HEIGHT,
        pack(BACKGROUND),
    );
    console.row = console.rows - 1;
    console.scrolls += 1;
}

/// Set up the screen and give it all to the console.
pub fn init(screen: Info) -> bool {
    if screen.bpp != 32 && screen.bpp != 24 {
        return false;
    }
    let bytes_per_pixel = (screen.bpp / 8) as usize;
    if screen.width < CELL_WIDTH * 60
        || screen.height < CELL_HEIGHT * 20
        || screen.pitch < screen.width * bytes_per_pixel
        || screen.address == 0
    {
        return false;
    }
    unsafe { *ptr::addr_of_mut!(INFO) = screen };
    reset_console_area();
    true
}

pub fn is_enabled() -> bool {
    info().address != 0
}

/// Mirror one byte of console output to the screen.
pub fn put(byte: u8) {
    if !is_enabled() {
        return;
    }
    let _guard = DRAW_LOCK.lock();
    let console = console();
    if console.columns == 0 || console.rows == 0 {
        return;
    }
    // The console may paint underneath the pointer; take it off the screen.
    crate::desktop::hide_pointer_locked();
    draw_cursor(false);
    let cell = |column: usize, row: usize, character: u8, x: usize, y: usize| {
        draw_glyph(
            x + column * CELL_WIDTH,
            y + row * CELL_HEIGHT,
            character,
            pack(TEXT),
            pack(BACKGROUND),
        );
    };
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
                console.column = console.columns - 1;
            }
            cell(console.column, console.row, b' ', console.x, console.y);
        }
        b'\t' => console.column = ((console.column / 8 + 1) * 8).min(console.columns - 1),
        0x20..=0x7E => {
            cell(console.column, console.row, byte, console.x, console.y);
            console.column += 1;
            if console.column >= console.columns {
                console.column = 0;
                console.row += 1;
            }
        }
        _ => {}
    }
    if console.row >= console.rows {
        scroll();
    }
    draw_cursor(true);
    crate::desktop::show_pointer_locked();
}

/// Self-test of the bare console, used when no desktop module is loaded.
pub(crate) fn console_selftest() -> bool {
    let Some(screen) = geometry() else {
        crate::println!("  [10/27] display windows    : FAIL (no framebuffer)");
        return false;
    };
    let (pixel_ok, columns, rows) = {
        let _guard = DRAW_LOCK.lock();
        let (x, y) = (screen.width / 2, screen.height / 2);
        let original = read_pixel(x, y);
        let colour = pack((255, 0, 255));
        write_pixel(x, y, colour);
        let readback = read_pixel(x, y);
        write_pixel(x, y, original);
        (readback == colour, console().columns, console().rows)
    };
    let passed = pixel_ok && columns >= 60 && rows >= 20;
    crate::println!(
        "  [10/27] display windows    : {} ({}x{} @ {} bpp, console only, desktop not loaded, {}x{} console, pixel {})",
        if passed { "PASS" } else { "FAIL" },
        screen.width,
        screen.height,
        screen.bpp,
        columns,
        rows,
        if pixel_ok { "ok" } else { "error" }
    );
    passed
}
