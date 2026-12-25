//! Loader and host for the `desktop.windows` module.
//!
//! The module is position independent.  It is read from the boot loader's
//! copy or from the installed disk, placed in its own virtual region with
//! read-only code and non-executable data, and talks to the kernel only
//! through `nano_module::abi`.  Every call into it is made with the draw lock
//! held.

use core::ptr;

use nano_module::abi::{
    ConsoleState, KernelApi, KeyEvent, ModuleApi, MouseEvent, Name, ScreenInfo, Stats, TaskInfo,
    ABI_VERSION, DESCRIBE_DISPLAY, DESCRIBE_INPUT, TEXT_BYTES,
};
use nano_module::image::{self, PAGE};
use nano_module::layout::{self, SECTOR};

use crate::framebuffer::{self, DRAW_LOCK};
use crate::{ata, heap, paging, println};

/// First bytes of a module file.
pub const MAGIC: &[u8; 4] = image::MAGIC;
/// Modules must be signed with the key this kernel was built with.
pub(crate) const KEY: &[u8; 32] = include_bytes!(concat!(env!("OUT_DIR"), "/module-key.pub"));
/// Its own top-level slot, so every later address space inherits it.
const BASE: u64 = 0xFFFF_C000_0000_0000;

static mut SOURCE: Option<&'static [u8]> = None;
static mut MODULE: Option<ModuleApi> = None;
static mut PAGES: usize = 0;

/// The copy of the module file supplied by the boot loader.
pub fn set_source(file: &'static [u8]) {
    unsafe { *ptr::addr_of_mut!(SOURCE) = Some(file) };
}

pub(crate) fn source() -> Option<&'static [u8]> {
    unsafe { *ptr::addr_of!(SOURCE) }
}

fn module() -> Option<ModuleApi> {
    unsafe { *ptr::addr_of!(MODULE) }
}

pub fn loaded() -> bool {
    module().is_some()
}

// Kernel services ---------------------------------------------------------

extern "C" fn screen_info(out: *mut ScreenInfo) {
    let info = framebuffer::geometry().map_or_else(ScreenInfo::default, |screen| ScreenInfo {
        width: screen.width as u32,
        height: screen.height as u32,
        bpp: u32::from(screen.bpp),
        address: screen.address as u64,
    });
    unsafe { out.write(info) };
}

extern "C" fn pack(red: u8, green: u8, blue: u8) -> u32 {
    framebuffer::pack((red, green, blue))
}

extern "C" fn fill(x: u32, y: u32, width: u32, height: u32, colour: u32) {
    framebuffer::fill(x as usize, y as usize, width as usize, height as usize, colour);
}

extern "C" fn text(x: u32, y: u32, bytes: *const u8, length: usize, fg: u32, bg: u32) {
    // The module passes a readable string of `length` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(bytes, length) };
    for (index, &byte) in bytes.iter().enumerate() {
        let column = x as usize + index * framebuffer::CELL_WIDTH;
        framebuffer::draw_glyph(column, y as usize, byte, fg, bg);
    }
}

extern "C" fn read_pixel(x: u32, y: u32) -> u32 {
    framebuffer::read_pixel(x as usize, y as usize)
}

extern "C" fn write_pixel(x: u32, y: u32, colour: u32) {
    framebuffer::write_pixel(x as usize, y as usize, colour);
}

extern "C" fn console_area(x: u32, y: u32, columns: u32, rows: u32) {
    framebuffer::set_console_area(x as usize, y as usize, columns as usize, rows as usize);
}

extern "C" fn console_state(out: *mut ConsoleState) {
    let (column, row, scrolls) = framebuffer::console_state();
    unsafe {
        out.write(ConsoleState {
            column: column as u32,
            row: row as u32,
            scrolls,
        })
    };
}

extern "C" fn mouse(out: *mut MouseEvent) -> bool {
    let Some(event) = crate::mouse::try_read() else {
        return false;
    };
    unsafe {
        out.write(MouseEvent {
            dx: event.dx,
            dy: event.dy,
            buttons: event.buttons,
        })
    };
    true
}

extern "C" fn key(out: *mut KeyEvent) -> bool {
    let Some(event) = crate::keyboard::try_read_event() else {
        return false;
    };
    unsafe {
        out.write(KeyEvent {
            code: event.code,
            extended: event.extended,
            pressed: event.pressed,
            repeat: event.repeat,
            character: event.character.unwrap_or(0),
            shift: event.shift,
            ctrl: event.ctrl,
            alt: event.alt,
            caps: event.caps,
        })
    };
    true
}

extern "C" fn stats(out: *mut Stats) {
    let input = crate::input::stats();
    let (serial_rx, serial_dropped) = crate::console::rx_counters();
    unsafe {
        out.write(Stats {
            ticks: crate::interrupts::ticks() as u64,
            switches: crate::task::switch_count() as u64,
            tasks: crate::task::count() as u32,
            task_slots: crate::task::max_tasks() as u32,
            serial_bytes: input.serial_bytes as u32,
            keyboard_bytes: input.keyboard_bytes as u32,
            serial_rx: serial_rx as u32,
            serial_dropped: serial_dropped as u32,
            waiters: input.waiters as u32,
            input_mask: input.mask as u32,
            blocks: input.blocks as u32,
            running: Name::new(crate::task::current_name()),
            timer: Name::new(crate::interrupts::timer_name()),
        })
    };
}

extern "C" fn task(index: u32, out: *mut TaskInfo) -> bool {
    let Some(info) = crate::task::info(index as usize) else {
        return false;
    };
    unsafe {
        out.write(TaskInfo {
            name: Name::new(info.name),
            state: Name::new(info.state.name()),
        })
    };
    true
}

static API: KernelApi = KernelApi {
    version: ABI_VERSION,
    size: core::mem::size_of::<KernelApi>() as u32,
    screen: screen_info,
    pack,
    fill,
    text,
    read_pixel,
    write_pixel,
    console_area,
    console_state,
    mouse,
    key,
    stats,
    task,
};

// Loading -----------------------------------------------------------------

fn data_flags() -> u64 {
    if paging::nx_enabled() {
        paging::WRITABLE | paging::NO_EXECUTE
    } else {
        paging::WRITABLE
    }
}

/// Where the package module of disk slot `index` is mapped, clear of the
/// desktop and of each other: a module is at most 1 MiB.
pub(crate) fn tool_base(index: usize) -> u64 {
    BASE + (index as u64 + 1) * 0x20_0000
}

pub(crate) fn release(base: u64, pages: usize) {
    for index in 0..pages {
        if let Some(frame) = paging::unmap_page(base + (index * PAGE) as u64) {
            paging::deallocate_frame(frame);
        }
    }
}

/// Map, copy and relocate a parsed module; returns the pages used.
pub(crate) fn place(base: u64, module: &image::Module<'_>) -> Result<usize, &'static str> {
    let pages = module.memory.div_ceil(PAGE);
    for index in 0..pages {
        let address = base + (index * PAGE) as u64;
        let mapped = paging::allocate_frame().is_some_and(|frame| {
            let mapped = paging::map_page(address, frame, data_flags());
            if !mapped {
                paging::deallocate_frame(frame);
            }
            mapped
        });
        if !mapped {
            release(base, index);
            return Err("not enough memory for the module");
        }
    }
    // The pages above are mapped writable and cover `module.memory` bytes;
    // `image::parse` keeps the data and relocations inside them.
    unsafe {
        let start = base as *mut u8;
        ptr::write_bytes(start, 0, pages * PAGE);
        ptr::copy_nonoverlapping(module.data.as_ptr(), start, module.data.len());
        for offset in module.relocations() {
            let slot = start.add(offset).cast::<u64>();
            slot.write_unaligned(slot.read_unaligned().wrapping_add(base));
        }
    }
    // Code becomes read-only and executable.
    for index in 0..module.text / PAGE {
        let address = base + (index * PAGE) as u64;
        let remapped = paging::translate(address)
            .is_some_and(|frame| paging::map_page(address, frame, 0));
        if !remapped {
            release(base, pages);
            return Err("cannot protect the module code");
        }
    }
    Ok(pages)
}

pub(crate) fn read_sectors(first: u32, out: &mut [u8]) -> bool {
    out.chunks_mut(SECTOR).enumerate().all(|(index, chunk)| {
        let mut sector = [0; SECTOR];
        let read = ata::read_sector(first + index as u32, &mut sector);
        chunk.copy_from_slice(&sector[..chunk.len()]);
        read
    })
}

/// Run `with` on the module file: the boot loader's copy, or else the copy on
/// the installed disk, read into a temporary buffer.
fn with_file<T>(
    with: impl FnOnce(&[u8]) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    if let Some(file) = source() {
        return with(file);
    }
    if !crate::installer::installed() {
        return Err("no module file: not supplied by the boot loader and no installed disk");
    }
    let first = layout::DATA_START + crate::installer::booted_slot().module_offset();
    let mut header = [0; SECTOR];
    if !ata::read_sector(first, &mut header) {
        return Err("cannot read the module from disk");
    }
    let length = image::length(&header).map_err(|error| error.message())?;
    if length > layout::MODULE_SECTORS as usize * SECTOR {
        return Err("the module on disk is too large");
    }
    let buffer = heap::alloc(length, 8);
    if buffer.is_null() {
        return Err("not enough heap to read the module");
    }
    // A fresh allocation of `length` bytes, released before returning.
    let bytes = unsafe { core::slice::from_raw_parts_mut(buffer, length) };
    let result = if read_sectors(first, bytes) {
        with(bytes)
    } else {
        Err("cannot read the module from disk")
    };
    heap::dealloc(buffer);
    result
}

/// Load the module and draw the desktop.
pub fn load() -> Result<(), &'static str> {
    if loaded() {
        return Ok(());
    }
    if framebuffer::geometry().is_none() {
        return Err("no framebuffer");
    }
    let (pages, entry) = with_file(|file| {
        let module = image::parse(file, KEY).map_err(|error| error.message())?;
        Ok((place(BASE, &module)?, module.entry))
    })?;
    // `parse` checked that the entry is inside the executable pages, and the
    // file was produced for this ABI version.
    let entry: nano_module::abi::Entry = unsafe { core::mem::transmute(BASE + entry as u64) };
    let mut api = core::mem::MaybeUninit::<ModuleApi>::uninit();
    if !entry(&API, api.as_mut_ptr()) {
        release(BASE, pages);
        return Err("the module rejected the kernel ABI");
    }
    // A true result means the module filled in the table.
    let api = unsafe { api.assume_init() };
    let started = {
        let _guard = DRAW_LOCK.lock();
        let started = (api.init)();
        if started {
            unsafe {
                *ptr::addr_of_mut!(PAGES) = pages;
                *ptr::addr_of_mut!(MODULE) = Some(api);
            }
        }
        started
    };
    if !started {
        release(BASE, pages);
        return Err("the screen is too small for the desktop");
    }
    println!("  Module      : desktop.windows loaded, {} KiB", pages * PAGE / 1024);
    Ok(())
}

/// Return the screen to the console and free the module's memory.
pub fn unload() {
    let pages = {
        let _guard = DRAW_LOCK.lock();
        unsafe {
            if (*ptr::addr_of_mut!(MODULE)).take().is_none() {
                return;
            }
        }
        framebuffer::reset_console_area();
        unsafe { *ptr::addr_of!(PAGES) }
    };
    release(BASE, pages);
}

// Calls into the module ---------------------------------------------------

/// Only for callers that already hold the draw lock.
pub(crate) fn hide_pointer_locked() {
    if let Some(module) = module() {
        (module.hide_pointer)();
    }
}

pub(crate) fn show_pointer_locked() {
    if let Some(module) = module() {
        (module.show_pointer)();
    }
}

pub fn poll_input() {
    let _guard = DRAW_LOCK.lock();
    if let Some(module) = module() {
        (module.poll)();
    }
}

pub fn refresh() {
    let _guard = DRAW_LOCK.lock();
    if let Some(module) = module() {
        (module.refresh)();
    }
}

/// Ask the module for a report under the lock, then print it without it.
fn print_report(what: u32) -> bool {
    let mut text = [0; TEXT_BYTES];
    let length = {
        let _guard = DRAW_LOCK.lock();
        let Some(module) = module() else {
            return false;
        };
        (module.describe)(what, text.as_mut_ptr(), text.len())
    };
    crate::print!("{}", core::str::from_utf8(&text[..length.min(TEXT_BYTES)]).unwrap_or(""));
    true
}

pub fn print_status() {
    if print_report(DESCRIBE_DISPLAY) {
        return;
    }
    match framebuffer::geometry() {
        Some(screen) => println!(
            "  Display     : framebuffer {:#x}, {}x{} @ {} bpp, text console only",
            screen.address, screen.width, screen.height, screen.bpp
        ),
        None => println!("  Display     : no linear framebuffer (serial only)"),
    }
}

pub fn print_pointer_status() {
    if !print_report(DESCRIBE_INPUT) {
        println!("  GUI pointer : not available (desktop not loaded)");
    }
}

pub fn run_selftest() -> bool {
    let mut text = [0; TEXT_BYTES];
    let mut passed = false;
    let length = {
        let _guard = DRAW_LOCK.lock();
        module().map(|module| (module.selftest)(text.as_mut_ptr(), text.len(), &mut passed))
    };
    match length {
        Some(length) => {
            crate::print!("{}", core::str::from_utf8(&text[..length.min(TEXT_BYTES)]).unwrap_or(""));
            passed
        }
        None => framebuffer::console_selftest(),
    }
}
