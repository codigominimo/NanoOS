//! Minimal ATA PIO (LBA28) driver for the primary master disk.
//!
//! Only polled Programmed I/O is used: no DMA, no IDE interrupts and no
//! assumptions about the disk being present.  Every status wait is bounded so
//! a missing, floating or wedged bus cannot hang the kernel.  Accesses are
//! serialised with a spin lock; interrupts stay enabled while the disk works.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::port::{inb, inw, io_wait, outb, outw};

pub const SECTOR_SIZE: usize = 512;

const REG_DATA: u16 = 0x1F0;
const REG_ERROR: u16 = 0x1F1;
const REG_SECTOR_COUNT: u16 = 0x1F2;
const REG_LBA_LOW: u16 = 0x1F3;
const REG_LBA_MID: u16 = 0x1F4;
const REG_LBA_HIGH: u16 = 0x1F5;
const REG_DRIVE: u16 = 0x1F6;
const REG_STATUS: u16 = 0x1F7;
const REG_COMMAND: u16 = 0x1F7;
const REG_ALT_STATUS: u16 = 0x3F6;
const REG_CONTROL: u16 = 0x3F6;

const STATUS_ERR: u8 = 0x01;
const STATUS_DRQ: u8 = 0x08;
const STATUS_DF: u8 = 0x20;
const STATUS_BSY: u8 = 0x80;

const CMD_READ_SECTORS: u8 = 0x20;
const CMD_WRITE_SECTORS: u8 = 0x30;
const CMD_IDENTIFY: u8 = 0xEC;
const CMD_FLUSH_CACHE: u8 = 0xE7;
const CMD_FLUSH_CACHE_EXT: u8 = 0xEA;

const WAIT_LIMIT: u32 = 2_000_000;

#[derive(Clone, Copy)]
pub struct DiskInfo {
    pub sectors: u64,
    pub lba48: bool,
}

struct State {
    initialized: bool,
    present: bool,
    info: DiskInfo,
}

static mut STATE: State = State {
    initialized: false,
    present: false,
    info: DiskInfo {
        sectors: 0,
        lba48: false,
    },
};

static LOCK: AtomicBool = AtomicBool::new(false);

/// Set by the `drv.ata-pio` module.  While clear the ports are never touched.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Start or stop the driver.  Stopping forgets the detected disk, so the next
/// start probes again.
pub fn set_enabled(enabled: bool) {
    lock();
    ENABLED.store(enabled, Ordering::Release);
    unsafe {
        let state = core::ptr::addr_of_mut!(STATE);
        (*state).initialized = false;
        (*state).present = false;
    }
    unlock();
}

fn lock() {
    while LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

fn unlock() {
    LOCK.store(false, Ordering::Release);
}

unsafe fn delay_400ns() {
    let _ = inb(REG_ALT_STATUS);
    let _ = inb(REG_ALT_STATUS);
    let _ = inb(REG_ALT_STATUS);
    let _ = inb(REG_ALT_STATUS);
}

unsafe fn wait_not_busy(limit: u32) -> bool {
    let mut spins = 0u32;
    loop {
        let status = inb(REG_STATUS);
        if status == 0xFF {
            return false;
        }
        if status & STATUS_BSY == 0 {
            return true;
        }
        spins = spins.wrapping_add(1);
        if spins >= limit {
            return false;
        }
        core::hint::spin_loop();
    }
}

unsafe fn wait_drq(limit: u32) -> bool {
    let mut spins = 0u32;
    loop {
        let status = inb(REG_STATUS);
        if status == 0xFF {
            return false;
        }
        if status & (STATUS_ERR | STATUS_DF) != 0 {
            return false;
        }
        if status & STATUS_BSY == 0 && status & STATUS_DRQ != 0 {
            return true;
        }
        spins = spins.wrapping_add(1);
        if spins >= limit {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// IDENTIFY the primary master.  Returns `None` when no ATA disk answers.
unsafe fn identify() -> Option<DiskInfo> {
    outb(REG_CONTROL, 0x02);
    outb(REG_CONTROL, 0x00);
    outb(REG_DRIVE, 0xA0);
    delay_400ns();

    outb(REG_SECTOR_COUNT, 0);
    outb(REG_LBA_LOW, 0);
    outb(REG_LBA_MID, 0);
    outb(REG_LBA_HIGH, 0);
    outb(REG_COMMAND, CMD_IDENTIFY);

    let status = inb(REG_STATUS);
    if status == 0 || status == 0xFF {
        return None;
    }
    if !wait_not_busy(WAIT_LIMIT) {
        return None;
    }
    // Non-zero LBA mid/high after IDENTIFY identifies ATAPI/SATA/other
    // devices rather than a plain ATA disk.
    if inb(REG_LBA_MID) != 0 || inb(REG_LBA_HIGH) != 0 {
        return None;
    }
    if !wait_drq(WAIT_LIMIT) {
        return None;
    }

    let mut words = [0u16; 256];
    let mut index = 0usize;
    while index < 256 {
        words[index] = inw(REG_DATA);
        index += 1;
    }
    let _ = inb(REG_STATUS);

    let lba28 = (words[60] as u64) | ((words[61] as u64) << 16);
    let lba48 = (words[100] as u64)
        | ((words[101] as u64) << 16)
        | ((words[102] as u64) << 32)
        | ((words[103] as u64) << 48);
    let sectors = if lba48 != 0 { lba48 } else { lba28 };
    if sectors == 0 {
        return None;
    }
    let lba48_supported = (words[83] & 0x0400) != 0 && lba48 != 0;
    Some(DiskInfo {
        sectors,
        lba48: lba48_supported,
    })
}

fn ensure_initialized() {
    if !ENABLED.load(Ordering::Acquire) {
        return;
    }
    let already = unsafe {
        let state = core::ptr::addr_of!(STATE);
        (*state).initialized
    };
    if already {
        return;
    }
    lock();
    let initialized = unsafe { (*core::ptr::addr_of!(STATE)).initialized };
    if !initialized {
        unsafe {
            let state = core::ptr::addr_of_mut!(STATE);
            match identify() {
                Some(info) => {
                    (*state).present = true;
                    (*state).info = info;
                }
                None => {
                    (*state).present = false;
                    (*state).info = DiskInfo {
                        sectors: 0,
                        lba48: false,
                    };
                }
            }
            (*state).initialized = true;
        }
    }
    unlock();
}

/// Whether a usable ATA primary master is present.
pub fn present() -> bool {
    ensure_initialized();
    unsafe { (*core::ptr::addr_of!(STATE)).present }
}

/// Geometry of the detected primary master, or `None` when absent.
pub fn info() -> Option<DiskInfo> {
    ensure_initialized();
    unsafe {
        let state = &*core::ptr::addr_of!(STATE);
        if state.present {
            Some(state.info)
        } else {
            None
        }
    }
}

fn select_lba(lba: u32) -> bool {
    if lba >= (1 << 28) {
        return false;
    }
    unsafe {
        outb(REG_DRIVE, 0xE0 | ((lba >> 24) as u8 & 0x0F));
        delay_400ns();
    }
    true
}

unsafe fn read_sector_locked(lba: u32, out: &mut [u8; SECTOR_SIZE]) -> bool {
    if !select_lba(lba) || !wait_not_busy(WAIT_LIMIT) {
        return false;
    }
    outb(REG_SECTOR_COUNT, 1);
    outb(REG_LBA_LOW, lba as u8);
    outb(REG_LBA_MID, (lba >> 8) as u8);
    outb(REG_LBA_HIGH, (lba >> 16) as u8);
    outb(REG_COMMAND, CMD_READ_SECTORS);
    if !wait_drq(WAIT_LIMIT) {
        return false;
    }
    let mut index = 0usize;
    while index < 256 {
        let word = inw(REG_DATA);
        let offset = index * 2;
        out[offset] = word as u8;
        out[offset + 1] = (word >> 8) as u8;
        index += 1;
    }
    wait_not_busy(WAIT_LIMIT)
}

unsafe fn write_sector_locked(lba: u32, data: &[u8; SECTOR_SIZE]) -> bool {
    if !select_lba(lba) || !wait_not_busy(WAIT_LIMIT) {
        return false;
    }
    outb(REG_SECTOR_COUNT, 1);
    outb(REG_LBA_LOW, lba as u8);
    outb(REG_LBA_MID, (lba >> 8) as u8);
    outb(REG_LBA_HIGH, (lba >> 16) as u8);
    outb(REG_COMMAND, CMD_WRITE_SECTORS);
    if !wait_drq(WAIT_LIMIT) {
        return false;
    }
    let mut index = 0usize;
    while index < 256 {
        let offset = index * 2;
        let word = (data[offset] as u16) | ((data[offset + 1] as u16) << 8);
        outw(REG_DATA, word);
        index += 1;
    }
    wait_not_busy(WAIT_LIMIT)
}

/// Read one 512-byte sector from the primary master.
pub fn read_sector(lba: u32, out: &mut [u8; SECTOR_SIZE]) -> bool {
    ensure_initialized();
    if !present() {
        return false;
    }
    lock();
    let ok = unsafe { read_sector_locked(lba, out) };
    unlock();
    ok
}

/// Write one 512-byte sector to the primary master.  Call [`flush`] after a
/// batch to ask the drive to commit its cache.
pub fn write_sector(lba: u32, data: &[u8; SECTOR_SIZE]) -> bool {
    ensure_initialized();
    if !present() {
        return false;
    }
    lock();
    let ok = unsafe { write_sector_locked(lba, data) };
    unlock();
    ok
}

/// Flush the drive's write cache.
pub fn flush() -> bool {
    ensure_initialized();
    if !present() {
        return false;
    }
    lock();
    let ok = unsafe {
        if !wait_not_busy(WAIT_LIMIT) {
            false
        } else {
            let lba48 = (*core::ptr::addr_of!(STATE)).info.lba48;
            // Prefer FLUSH CACHE EXT when the drive advertises LBA48, then
            // fall back to the legacy command on failure.
            let mut ok = false;
            if lba48 {
                outb(REG_COMMAND, CMD_FLUSH_CACHE_EXT);
                ok = wait_not_busy(WAIT_LIMIT);
            }
            if !ok {
                outb(REG_COMMAND, CMD_FLUSH_CACHE);
                ok = wait_not_busy(WAIT_LIMIT);
            }
            ok
        }
    };
    unlock();
    ok
}

/// Error register value for diagnostics after a failed operation.
pub fn last_error() -> u8 {
    unsafe { inb(REG_ERROR) }
}

/// Delay hook kept here so callers do not need direct port access.
pub fn bus_delay() {
    unsafe { io_wait() }
}
