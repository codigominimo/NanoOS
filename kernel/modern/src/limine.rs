//! Minimal safe-ish bindings for the Limine boot protocol (base revision 6).
//!
//! Only the features needed so far are implemented.  Requests are static
//! structures placed in the `.limine_requests` section; the linker script
//! brackets them with the start/end markers required by the protocol.

use core::ffi::CStr;
use core::ptr;

const COMMON_MAGIC_0: u64 = 0xc7b1_dd30_df4c_8b88;
const COMMON_MAGIC_1: u64 = 0x0a82_e883_a194_f07b;

const BOOTLOADER_INFO_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0xf550_38d8_e2a1_202f,
    0x2794_26fc_f5f5_9740,
];
const CMDLINE_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x4b16_1536_e598_651e,
    0xb390_ad4a_2f1f_303a,
];
const FIRMWARE_TYPE_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x8c2f_75d9_0bef_28a8,
    0x7045_a468_8eac_00c3,
];
const HHDM_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x48dc_f1cb_8ad2_b852,
    0x6398_4e95_9a98_244b,
];
const FRAMEBUFFER_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x9d58_27dc_d881_dd75,
    0xa314_8604_f6fa_b11b,
];
const MEMMAP_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x67cf_3d9d_378a_806f,
    0xe304_acdf_c50c_3c62,
];
const EXECUTABLE_ADDRESS_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x71ba_7686_3cc5_5f63,
    0xb264_4a48_c516_a487,
];

const MODULE_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x3e7e_2797_02be_32af,
    0xca1c_4f3b_d128_0cee,
];

#[repr(C)]
pub struct Request<T> {
    id: [u64; 4],
    revision: u64,
    response: *const T,
}

impl<T> Request<T> {
    const fn new(id: [u64; 4]) -> Self {
        Self {
            id,
            revision: 0,
            response: ptr::null(),
        }
    }
}

#[repr(C)]
pub struct BootloaderInfoResponse {
    revision: u64,
    name: *const u8,
    version: *const u8,
}

#[repr(C)]
pub struct CmdlineResponse {
    revision: u64,
    cmdline: *const u8,
}

#[repr(C)]
pub struct FirmwareTypeResponse {
    revision: u64,
    firmware_type: u64,
}

#[repr(C)]
pub struct HhdmResponse {
    revision: u64,
    offset: u64,
}

#[repr(C)]
pub struct MemmapEntry {
    pub base: u64,
    pub length: u64,
    pub entry_type: u64,
}

#[repr(C)]
pub struct MemmapResponse {
    revision: u64,
    pub entry_count: u64,
    entries: *const *const MemmapEntry,
}

#[repr(C)]
pub struct Framebuffer {
    pub address: *mut u8,
    pub width: u64,
    pub height: u64,
    pub pitch: u64,
    pub bpp: u16,
    pub memory_model: u8,
    pub red_mask_size: u8,
    pub red_mask_shift: u8,
    pub green_mask_size: u8,
    pub green_mask_shift: u8,
    pub blue_mask_size: u8,
    pub blue_mask_shift: u8,
    _unused: [u8; 7],
    pub edid_size: u64,
    pub edid: *mut u8,
}

#[repr(C)]
pub struct FramebufferResponse {
    revision: u64,
    framebuffer_count: u64,
    framebuffers: *const *const Framebuffer,
}

#[repr(C)]
pub struct ExecutableAddressResponse {
    revision: u64,
    pub physical_base: u64,
    pub virtual_base: u64,
}

#[used]
#[link_section = ".limine_requests_start"]
static REQUESTS_START: [u64; 4] = [
    0xf6b8_f4b3_9de7_d1ae,
    0xfab9_1a69_40fc_b9cf,
    0x785c_6ed0_15d3_e316,
    0x181e_920a_7852_b9d9,
];

#[used]
#[link_section = ".limine_requests"]
static mut BASE_REVISION: [u64; 3] = [0xf956_2b2d_5c95_a6c8, 0x6a7b_3849_4453_6bdc, 6];

#[used]
#[link_section = ".limine_requests"]
static mut BOOTLOADER_INFO_REQUEST: Request<BootloaderInfoResponse> =
    Request::new(BOOTLOADER_INFO_ID);

#[used]
#[link_section = ".limine_requests"]
static mut CMDLINE_REQUEST: Request<CmdlineResponse> = Request::new(CMDLINE_ID);

#[used]
#[link_section = ".limine_requests"]
static mut FIRMWARE_TYPE_REQUEST: Request<FirmwareTypeResponse> =
    Request::new(FIRMWARE_TYPE_ID);

#[used]
#[link_section = ".limine_requests"]
static mut HHDM_REQUEST: Request<HhdmResponse> = Request::new(HHDM_ID);

#[used]
#[link_section = ".limine_requests"]
static mut FRAMEBUFFER_REQUEST: Request<FramebufferResponse> = Request::new(FRAMEBUFFER_ID);

#[used]
#[link_section = ".limine_requests"]
static mut MEMMAP_REQUEST: Request<MemmapResponse> = Request::new(MEMMAP_ID);

#[used]
#[link_section = ".limine_requests"]
static mut EXECUTABLE_ADDRESS_REQUEST: Request<ExecutableAddressResponse> =
    Request::new(EXECUTABLE_ADDRESS_ID);

/// Leading fields of a Limine file; only these are used.
#[repr(C)]
struct File {
    revision: u64,
    address: *const u8,
    size: u64,
}

#[repr(C)]
pub struct ModuleResponse {
    revision: u64,
    module_count: u64,
    modules: *const *const File,
}

#[used]
#[link_section = ".limine_requests"]
static mut MODULE_REQUEST: Request<ModuleResponse> = Request::new(MODULE_ID);

#[used]
#[link_section = ".limine_requests_end"]
static REQUESTS_END: [u64; 2] = [0xadc0_e053_1bb1_0d03, 0x9572_709f_3176_4c62];

unsafe fn response<T>(request: *const Request<T>) -> Option<&'static T> {
    (*request).response.as_ref()
}

pub fn base_revision_supported() -> bool {
    unsafe { ptr::read_volatile(ptr::addr_of!(BASE_REVISION[2])) == 0 }
}

pub fn base_revision_requested() -> u64 {
    unsafe { ptr::read_volatile(ptr::addr_of!(BASE_REVISION[2])) }
}

fn cstr(pointer: *const u8) -> Option<&'static str> {
    if pointer.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(pointer as *const core::ffi::c_char) }
        .to_str()
        .ok()
}

pub fn bootloader_name() -> Option<&'static str> {
    unsafe { response(ptr::addr_of!(BOOTLOADER_INFO_REQUEST)) }.and_then(|r| cstr(r.name))
}

pub fn bootloader_version() -> Option<&'static str> {
    unsafe { response(ptr::addr_of!(BOOTLOADER_INFO_REQUEST)) }.and_then(|r| cstr(r.version))
}

pub fn cmdline() -> Option<&'static str> {
    unsafe { response(ptr::addr_of!(CMDLINE_REQUEST)) }.and_then(|r| cstr(r.cmdline))
}

pub fn firmware_type() -> Option<u64> {
    unsafe { response(ptr::addr_of!(FIRMWARE_TYPE_REQUEST)) }.map(|r| r.firmware_type)
}

pub fn hhdm_offset() -> Option<u64> {
    unsafe { response(ptr::addr_of!(HHDM_REQUEST)) }.map(|r| r.offset)
}

pub fn memmap() -> Option<&'static MemmapResponse> {
    unsafe { response(ptr::addr_of!(MEMMAP_REQUEST)) }
}

pub fn memmap_entry(response: &MemmapResponse, index: u64) -> Option<&'static MemmapEntry> {
    if index >= response.entry_count || response.entries.is_null() {
        return None;
    }
    unsafe {
        let entry = *response.entries.add(index as usize);
        entry.as_ref()
    }
}

pub fn framebuffer() -> Option<&'static Framebuffer> {
    let response = unsafe { response(ptr::addr_of!(FRAMEBUFFER_REQUEST)) }?;
    if response.framebuffer_count == 0 || response.framebuffers.is_null() {
        return None;
    }
    unsafe {
        let first = *response.framebuffers;
        first.as_ref()
    }
}

pub fn executable_address() -> Option<&'static ExecutableAddressResponse> {
    unsafe { response(ptr::addr_of!(EXECUTABLE_ADDRESS_REQUEST)) }
}

/// The modules loaded with the kernel.
pub fn modules() -> impl Iterator<Item = &'static [u8]> {
    let response = unsafe { response(ptr::addr_of!(MODULE_REQUEST)) };
    let count = response.map_or(0, |r| if r.modules.is_null() { 0 } else { r.module_count });
    (0..count).filter_map(move |index| unsafe {
        let file = (*response?.modules.add(index as usize)).as_ref()?;
        if file.address.is_null() {
            return None;
        }
        Some(core::slice::from_raw_parts(file.address, file.size as usize))
    })
}
