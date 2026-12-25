//! Binary contract between the kernel and a loadable module, version 1.
//!
//! Only `repr(C)` data and `extern "C"` function pointers cross the boundary.
//! The kernel serialises every call into a module, so a module needs no locks.
//! Colours passed to drawing functions are raw pixels obtained from `pack`.

pub const ABI_VERSION: u32 = 1;

/// Size of the text buffer used by `describe` and `selftest`.
pub const TEXT_BYTES: usize = 2048;

/// `describe` selectors.
pub const DESCRIBE_DISPLAY: u32 = 0;
pub const DESCRIBE_INPUT: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ScreenInfo {
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
    pub address: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ConsoleState {
    pub column: u32,
    pub row: u32,
    pub scrolls: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MouseEvent {
    pub dx: i32,
    pub dy: i32,
    pub buttons: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct KeyEvent {
    pub code: u8,
    pub extended: bool,
    pub pressed: bool,
    pub repeat: bool,
    /// Decoded ASCII character, or 0 for none.
    pub character: u8,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub caps: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Name {
    pub bytes: [u8; 16],
    pub length: u8,
}

impl Name {
    pub fn new(text: &str) -> Self {
        let mut name = Self::default();
        let length = text.len().min(name.bytes.len());
        name.bytes[..length].copy_from_slice(&text.as_bytes()[..length]);
        name.length = length as u8;
        name
    }

    pub fn as_str(&self) -> &str {
        let length = usize::from(self.length).min(self.bytes.len());
        core::str::from_utf8(&self.bytes[..length]).unwrap_or("")
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Stats {
    pub ticks: u64,
    pub switches: u64,
    pub tasks: u32,
    pub task_slots: u32,
    pub serial_bytes: u32,
    pub keyboard_bytes: u32,
    pub serial_rx: u32,
    pub serial_dropped: u32,
    pub waiters: u32,
    pub input_mask: u32,
    pub blocks: u32,
    pub running: Name,
    pub timer: Name,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TaskInfo {
    pub name: Name,
    pub state: Name,
}

/// Services the kernel offers to a module.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct KernelApi {
    pub version: u32,
    pub size: u32,
    pub screen: extern "C" fn(*mut ScreenInfo),
    pub pack: extern "C" fn(u8, u8, u8) -> u32,
    pub fill: extern "C" fn(u32, u32, u32, u32, u32),
    pub text: extern "C" fn(u32, u32, *const u8, usize, u32, u32),
    pub read_pixel: extern "C" fn(u32, u32) -> u32,
    pub write_pixel: extern "C" fn(u32, u32, u32),
    /// Confine the console to a pixel area of `columns` x `rows` cells.
    pub console_area: extern "C" fn(u32, u32, u32, u32),
    pub console_state: extern "C" fn(*mut ConsoleState),
    pub mouse: extern "C" fn(*mut MouseEvent) -> bool,
    pub key: extern "C" fn(*mut KeyEvent) -> bool,
    pub stats: extern "C" fn(*mut Stats),
    pub task: extern "C" fn(u32, *mut TaskInfo) -> bool,
}

/// Entry points a module offers to the kernel.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ModuleApi {
    pub version: u32,
    pub size: u32,
    pub init: extern "C" fn() -> bool,
    pub poll: extern "C" fn(),
    pub refresh: extern "C" fn(),
    pub hide_pointer: extern "C" fn(),
    pub show_pointer: extern "C" fn(),
    /// Write a report into the buffer and return its length.
    pub describe: extern "C" fn(u32, *mut u8, usize) -> usize,
    /// Run the module self-test, writing its report line into the buffer.
    pub selftest: extern "C" fn(*mut u8, usize, *mut bool) -> usize,
}

/// The function at a module's entry point.  Returns false if it cannot run
/// against the offered ABI.
pub type Entry = extern "C" fn(*const KernelApi, *mut ModuleApi) -> bool;

/// Entry of a `tool.*` module: text in, text out, no kernel services.  Returns
/// the number of bytes written to the output.
pub type ToolEntry = extern "C" fn(*const u8, usize, *mut u8, usize) -> usize;
