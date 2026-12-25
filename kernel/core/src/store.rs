//! Persistent named tmpfs snapshots on the ATA primary master.
//!
//! Layout (512-byte sectors):
//! * sector 0: primary superblock, sector 1: identical backup superblock;
//! * sectors 32..2592: eight fixed 320-sector slots, each able to hold a
//!   maximum-size (`SNAPSHOT_MAX_BYTES`) serialized tmpfs snapshot.
//!
//! The superblock carries a CRC32 over its first 508 bytes (the CRC lives at
//! offset 508) and each slot entry records the snapshot length and payload
//! CRC32.  A load or verify reads the payload from disk, checks the CRC and
//! then asks tmpfs to validate the `N16SNAP1` structure before anything is
//! restored.  If the primary superblock is corrupt the backup at sector 1 is
//! used and the primary is repaired.

use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use nano_module::layout;

use crate::ata::{self, SECTOR_SIZE};
use crate::crc32::crc32;
use crate::{heap, println, tmpfs};

pub const STORE_MAGIC: &[u8; 8] = b"N17STORE";
pub const STORE_VERSION: u32 = 1;
pub const SLOT_COUNT: usize = 8;
pub const SLOT_SECTORS: u32 = 320;
pub const DATA_START: u32 = 32;
pub const PRIMARY_SUPERBLOCK_LBA: u32 = 0;
pub const BACKUP_SUPERBLOCK_LBA: u32 = 1;
pub const NAME_MAX: usize = 32;
pub const REQUIRED_SECTORS: u32 = DATA_START + (SLOT_COUNT as u32) * SLOT_SECTORS;

const ENTRY_OFFSET: usize = 60;
const ENTRY_SIZE: usize = 56;
const CRC_OFFSET: usize = 508;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    NoDisk,
    Unformatted,
    InvalidName,
    NotFound,
    NoSpace,
    Corrupt,
    Io,
    Snapshot,
    RestoreFailed,
}

impl StoreError {
    pub fn text(self) -> &'static str {
        match self {
            StoreError::NoDisk => "no ATA primary master disk",
            StoreError::Unformatted => "disk is not formatted for Nano OS snapshots",
            StoreError::InvalidName => "invalid snapshot name (1..32 of A-Z a-z 0-9 _ - .)",
            StoreError::NotFound => "named snapshot not found",
            StoreError::NoSpace => "no free snapshot slot or out of memory",
            StoreError::Corrupt => "integrity check failed (CRC32 or snapshot structure)",
            StoreError::Io => "ATA disk I/O error",
            StoreError::Snapshot => "could not serialize the live tmpfs tree",
            StoreError::RestoreFailed => "restore refused (open tmpfs descriptors or invalid tree)",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Saved {
    pub slot: usize,
    pub length: usize,
    pub crc: u32,
}

#[derive(Clone, Copy)]
pub struct Loaded {
    pub slot: usize,
    pub length: usize,
    pub crc: u32,
}

#[derive(Clone, Copy)]
pub struct Verified {
    pub slot: usize,
    pub length: usize,
    pub crc: u32,
    pub saved_at: u32,
}

#[derive(Clone, Copy)]
pub struct StoreStatus {
    pub present: bool,
    pub formatted: bool,
    pub recovered: bool,
    pub generation: u32,
    pub disk_sectors: u64,
    pub slot_count: usize,
    pub used_slots: usize,
    pub bytes: usize,
    pub formats: u32,
    pub saves: u32,
    pub loads: u32,
    pub verifies: u32,
    pub deletes: u32,
    pub corrupt: u32,
    pub io_errors: u32,
    pub recoveries: u32,
}

const EMPTY_ENTRY: Entry = Entry {
    state: 0,
    name: [0u8; NAME_MAX],
    name_len: 0,
    data_sectors: 0,
    length: 0,
    crc: 0,
    saved_at: 0,
};

#[derive(Clone, Copy)]
struct Entry {
    state: u8,
    name: [u8; NAME_MAX],
    name_len: usize,
    data_sectors: u32,
    length: u32,
    crc: u32,
    saved_at: u32,
}

impl Entry {
    fn name_bytes(&self) -> &[u8] {
        &self.name[..self.name_len]
    }
}

#[derive(Clone, Copy)]
struct Superblock {
    version: u32,
    total_sectors: u32,
    slot_count: u32,
    slot_sectors: u32,
    data_start: u32,
    generation: u32,
    format_time: u32,
    entries: [Entry; SLOT_COUNT],
}

const EMPTY_SUPERBLOCK: Superblock = Superblock {
    version: STORE_VERSION,
    total_sectors: 0,
    slot_count: SLOT_COUNT as u32,
    slot_sectors: SLOT_SECTORS,
    data_start: DATA_START,
    generation: 0,
    format_time: 0,
    entries: [EMPTY_ENTRY; SLOT_COUNT],
};

struct State {
    loaded: bool,
    formatted: bool,
    recovered: bool,
    superblock: Superblock,
}

static mut STATE: State = State {
    loaded: false,
    formatted: false,
    recovered: false,
    superblock: EMPTY_SUPERBLOCK,
};

static LOCK: AtomicBool = AtomicBool::new(false);
/// Set by the `core.store` module.
static ENABLED: AtomicBool = AtomicBool::new(false);
static FORMATS: AtomicU32 = AtomicU32::new(0);
static SAVES: AtomicU32 = AtomicU32::new(0);
static LOADS: AtomicU32 = AtomicU32::new(0);
static VERIFIES: AtomicU32 = AtomicU32::new(0);
static DELETES: AtomicU32 = AtomicU32::new(0);
static CORRUPT: AtomicU32 = AtomicU32::new(0);
static IO_ERRORS: AtomicU32 = AtomicU32::new(0);
/// First disk sector of the store: 0 on a raw disk, the data partition on an
/// installed one.
static BASE: AtomicU32 = AtomicU32::new(0);

/// Disk LBA of a store-relative sector, for raw access by the self-test.
pub fn absolute(sector: u32) -> u32 {
    BASE.load(Ordering::Relaxed) + sector
}
static RECOVERIES: AtomicU32 = AtomicU32::new(0);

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

/// Start or stop the store.  The cached superblock is dropped either way.
pub fn set_enabled(enabled: bool) {
    lock();
    ENABLED.store(enabled, Ordering::Release);
    unsafe {
        (*ptr::addr_of_mut!(STATE)).loaded = false;
    }
    unlock();
}

/// The disk as seen by the store: none while the module is stopped.
fn disk_present() -> bool {
    ENABLED.load(Ordering::Acquire) && ata::present()
}

fn now_seconds() -> u32 {
    match crate::rtc::correlated_seconds() {
        Some(seconds) if seconds > 0 => seconds.min(u32::MAX as i64) as u32,
        _ => 0,
    }
}

/// Whether a snapshot name is accepted: 1..=32 ASCII letters, digits, `_`,
/// `-` or `.`, with `.` and `..` rejected.
pub fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > NAME_MAX || name == "." || name == ".." {
        return false;
    }
    bytes.iter().all(|&byte| {
        byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' || byte == b'.'
    })
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    let raw = value.to_le_bytes();
    bytes[offset..offset + 4].copy_from_slice(&raw);
}

fn parse_superblock(raw: &[u8; SECTOR_SIZE], disk_sectors: u32) -> Option<Superblock> {
    if &raw[0..8] != STORE_MAGIC {
        return None;
    }
    let stored_crc = read_u32(raw, CRC_OFFSET)?;
    if stored_crc != crc32(&raw[..CRC_OFFSET]) {
        return None;
    }
    let version = read_u32(raw, 8)?;
    let sector_size = read_u32(raw, 12)?;
    let total_sectors = read_u32(raw, 16)?;
    let slot_count = read_u32(raw, 20)?;
    let slot_sectors = read_u32(raw, 24)?;
    let data_start = read_u32(raw, 28)?;
    let generation = read_u32(raw, 32)?;
    let format_time = read_u32(raw, 36)?;
    if version != STORE_VERSION
        || sector_size != SECTOR_SIZE as u32
        || slot_count != SLOT_COUNT as u32
        || slot_sectors != SLOT_SECTORS
        || data_start != DATA_START
        || generation == 0
        || total_sectors < REQUIRED_SECTORS
        || total_sectors > disk_sectors
    {
        return None;
    }

    let mut entries = [EMPTY_ENTRY; SLOT_COUNT];
    let mut index = 0usize;
    while index < SLOT_COUNT {
        let base = ENTRY_OFFSET + index * ENTRY_SIZE;
        let state = raw[base];
        if state > 1 {
            return None;
        }
        if state == 1 {
            let length = read_u32(raw, base + 40)?;
            let data_sectors = read_u32(raw, base + 36)?;
            let crc = read_u32(raw, base + 44)?;
            let saved_at = read_u32(raw, base + 48)?;
            let name_len = raw[base + 1] as usize;
            if name_len == 0 || name_len > NAME_MAX {
                return None;
            }
            let mut name = [0u8; NAME_MAX];
            name[..name_len].copy_from_slice(&raw[base + 4..base + 4 + name_len]);
            let Ok(text) = core::str::from_utf8(&name[..name_len]) else {
                return None;
            };
            if !valid_name(text) {
                return None;
            }
            let needed = ((length as usize) + SECTOR_SIZE - 1) / SECTOR_SIZE;
            if length == 0
                || length as usize > SNAPSHOT_LIMIT
                || needed == 0
                || needed > SLOT_SECTORS as usize
                || data_sectors as usize != needed
            {
                return None;
            }
            for earlier in 0..index {
                if entries[earlier].state == 1
                    && entries[earlier].name_bytes() == &name[..name_len]
                {
                    return None;
                }
            }
            entries[index] = Entry {
                state,
                name,
                name_len,
                data_sectors,
                length,
                crc,
                saved_at,
            };
        }
        index += 1;
    }
    Some(Superblock {
        version,
        total_sectors,
        slot_count,
        slot_sectors,
        data_start,
        generation,
        format_time,
        entries,
    })
}

const SNAPSHOT_LIMIT: usize = 160 * 1024;

fn serialize_superblock(superblock: &Superblock) -> [u8; SECTOR_SIZE] {
    let mut raw = [0u8; SECTOR_SIZE];
    raw[0..8].copy_from_slice(STORE_MAGIC);
    write_u32(&mut raw, 8, superblock.version);
    write_u32(&mut raw, 12, SECTOR_SIZE as u32);
    write_u32(&mut raw, 16, superblock.total_sectors);
    write_u32(&mut raw, 20, superblock.slot_count);
    write_u32(&mut raw, 24, superblock.slot_sectors);
    write_u32(&mut raw, 28, superblock.data_start);
    write_u32(&mut raw, 32, superblock.generation);
    write_u32(&mut raw, 36, superblock.format_time);
    for (index, entry) in superblock.entries.iter().enumerate() {
        let base = ENTRY_OFFSET + index * ENTRY_SIZE;
        raw[base] = entry.state;
        raw[base + 1] = entry.name_len as u8;
        raw[base + 4..base + 4 + NAME_MAX].copy_from_slice(&entry.name);
        write_u32(&mut raw, base + 36, entry.data_sectors);
        write_u32(&mut raw, base + 40, entry.length);
        write_u32(&mut raw, base + 44, entry.crc);
        write_u32(&mut raw, base + 48, entry.saved_at);
    }
    let crc = crc32(&raw[..CRC_OFFSET]);
    write_u32(&mut raw, CRC_OFFSET, crc);
    raw
}

fn read_sector(lba: u32, out: &mut [u8; SECTOR_SIZE]) -> bool {
    if ata::read_sector(absolute(lba), out) {
        true
    } else {
        IO_ERRORS.fetch_add(1, Ordering::Relaxed);
        false
    }
}

fn write_sector(lba: u32, data: &[u8; SECTOR_SIZE]) -> bool {
    if ata::write_sector(absolute(lba), data) {
        true
    } else {
        IO_ERRORS.fetch_add(1, Ordering::Relaxed);
        false
    }
}

fn persist_superblock(superblock: &Superblock) -> bool {
    let raw = serialize_superblock(superblock);
    // Backup first, primary last: an interrupted update leaves at least the
    // previous valid primary or the new valid backup.
    write_sector(BACKUP_SUPERBLOCK_LBA, &raw)
        && write_sector(PRIMARY_SUPERBLOCK_LBA, &raw)
        && if ata::flush() {
            true
        } else {
            IO_ERRORS.fetch_add(1, Ordering::Relaxed);
            false
        }
}

fn usable_disk_sectors() -> Option<u32> {
    let info = if disk_present() { ata::info()? } else { return None };
    let mut first = [0u8; SECTOR_SIZE];
    if !ata::read_sector(0, &mut first) {
        return None;
    }
    if layout::is_installed(&first) {
        BASE.store(layout::DATA_START, Ordering::Relaxed);
        let fits = info.sectors > u64::from(layout::DATA_START + layout::CONFIG_OFFSET);
        return fits.then_some(layout::CONFIG_OFFSET);
    }
    BASE.store(0, Ordering::Relaxed);
    if info.sectors < REQUIRED_SECTORS as u64 {
        return None;
    }
    let max_lba28 = (1u64 << 28) - 1;
    Some(info.sectors.min(max_lba28).min(u32::MAX as u64) as u32)
}

unsafe fn ensure_loaded_locked() -> bool {
    let state = ptr::addr_of_mut!(STATE);
    if (*state).loaded {
        return (*state).formatted;
    }
    (*state).loaded = true;
    (*state).formatted = false;
    (*state).recovered = false;
    (*state).superblock = EMPTY_SUPERBLOCK;
    let Some(disk_sectors) = usable_disk_sectors() else {
        return false;
    };
    if !disk_present() {
        return false;
    }
    let mut primary_raw = [0u8; SECTOR_SIZE];
    let mut backup_raw = [0u8; SECTOR_SIZE];
    let primary_ok = read_sector(PRIMARY_SUPERBLOCK_LBA, &mut primary_raw);
    let backup_ok = read_sector(BACKUP_SUPERBLOCK_LBA, &mut backup_raw);
    let primary = if primary_ok {
        parse_superblock(&primary_raw, disk_sectors)
    } else {
        None
    };
    let backup = if backup_ok {
        parse_superblock(&backup_raw, disk_sectors)
    } else {
        None
    };
    match (primary, backup) {
        (Some(superblock), backup_parsed) => {
            (*state).superblock = superblock;
            (*state).formatted = true;
            (*state).recovered = false;
            if backup_parsed.is_none() {
                // Repair a missing or corrupt backup superblock.
                let raw = serialize_superblock(&superblock);
                let _ = write_sector(BACKUP_SUPERBLOCK_LBA, &raw) && ata::flush();
            }
            true
        }
        (None, Some(superblock)) => {
            (*state).superblock = superblock;
            (*state).formatted = true;
            (*state).recovered = true;
            RECOVERIES.fetch_add(1, Ordering::Relaxed);
            let raw = serialize_superblock(&superblock);
            let _ = write_sector(PRIMARY_SUPERBLOCK_LBA, &raw) && ata::flush();
            true
        }
        (None, None) => false,
    }
}

fn find_slot(superblock: &Superblock, name: &str) -> Option<usize> {
    let bytes = name.as_bytes();
    let mut index = 0usize;
    while index < SLOT_COUNT {
        let entry = &superblock.entries[index];
        if entry.state == 1 && entry.name_bytes() == bytes {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn first_free_slot(superblock: &Superblock) -> Option<usize> {
    let mut index = 0usize;
    while index < SLOT_COUNT {
        if superblock.entries[index].state == 0 {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn slot_base(superblock: &Superblock, slot: usize) -> Option<u32> {
    if slot >= SLOT_COUNT {
        return None;
    }
    let base = superblock
        .data_start
        .checked_add((slot as u32).checked_mul(superblock.slot_sectors)?)?;
    Some(base)
}

fn total_slot_bytes(superblock: &Superblock) -> (usize, usize) {
    let mut used = 0usize;
    let mut bytes = 0usize;
    for entry in superblock.entries.iter() {
        if entry.state == 1 {
            used += 1;
            bytes += entry.length as usize;
        }
    }
    (used, bytes)
}

/// Disk geometry and superblock state, probing lazily on first use.
pub fn status() -> StoreStatus {
    lock();
    let state = ptr::addr_of_mut!(STATE);
    unsafe {
        ensure_loaded_locked();
    }
    let present = disk_present();
    let disk_sectors = if present { ata::info().map_or(0, |info| info.sectors) } else { 0 };
    let formatted = unsafe { (*state).formatted };
    let recovered = unsafe { (*state).recovered };
    let superblock = unsafe { (*state).superblock };
    let (used, bytes) = if formatted {
        total_slot_bytes(&superblock)
    } else {
        (0, 0)
    };
    let result = StoreStatus {
        present,
        formatted,
        recovered,
        generation: if formatted { superblock.generation } else { 0 },
        disk_sectors,
        slot_count: SLOT_COUNT,
        used_slots: used,
        bytes,
        formats: FORMATS.load(Ordering::Relaxed),
        saves: SAVES.load(Ordering::Relaxed),
        loads: LOADS.load(Ordering::Relaxed),
        verifies: VERIFIES.load(Ordering::Relaxed),
        deletes: DELETES.load(Ordering::Relaxed),
        corrupt: CORRUPT.load(Ordering::Relaxed),
        io_errors: IO_ERRORS.load(Ordering::Relaxed),
        recoveries: RECOVERIES.load(Ordering::Relaxed),
    };
    unlock();
    result
}

/// Re-read both superblocks from disk.  Used after external corruption or
/// media changes to exercise backup recovery.
pub fn reload() -> bool {
    lock();
    unsafe {
        let state = ptr::addr_of_mut!(STATE);
        (*state).loaded = false;
        let ok = ensure_loaded_locked();
        unlock();
        ok
    }
}

/// Write a fresh empty superblock to the disk, replacing any snapshots.
pub fn format() -> Result<(), StoreError> {
    lock();
    let result = (|| -> Result<(), StoreError> {
        if !disk_present() {
            return Err(StoreError::NoDisk);
        }
        let Some(disk_sectors) = usable_disk_sectors() else {
            IO_ERRORS.fetch_add(1, Ordering::Relaxed);
            return Err(StoreError::NoDisk);
        };
        let superblock = Superblock {
            version: STORE_VERSION,
            total_sectors: disk_sectors,
            slot_count: SLOT_COUNT as u32,
            slot_sectors: SLOT_SECTORS,
            data_start: DATA_START,
            generation: 1,
            format_time: now_seconds(),
            entries: [EMPTY_ENTRY; SLOT_COUNT],
        };
        if !persist_superblock(&superblock) {
            return Err(StoreError::Io);
        }
        unsafe {
            let state = ptr::addr_of_mut!(STATE);
            (*state).loaded = true;
            (*state).formatted = true;
            (*state).recovered = false;
            (*state).superblock = superblock;
        }
        FORMATS.fetch_add(1, Ordering::Relaxed);
        Ok(())
    })();
    unlock();
    result
}

/// Serialize the live tmpfs tree and store it under `name`, replacing an
/// existing snapshot with the same name or using the first free slot.
pub fn save(name: &str) -> Result<Saved, StoreError> {
    if !valid_name(name) {
        return Err(StoreError::InvalidName);
    }
    lock();
    let result = (|| -> Result<Saved, StoreError> {
        let state = ptr::addr_of_mut!(STATE);
        if !disk_present() {
            return Err(StoreError::NoDisk);
        }
        if !unsafe { ensure_loaded_locked() } {
            return Err(StoreError::Unformatted);
        }
        let mut superblock = unsafe { (*state).superblock };
        let slot = find_slot(&superblock, name)
            .or_else(|| first_free_slot(&superblock))
            .ok_or(StoreError::NoSpace)?;
        let base = slot_base(&superblock, slot).ok_or(StoreError::NoSpace)?;
        let total = tmpfs::snapshot_serialized_size().ok_or(StoreError::Snapshot)?;
        if total > tmpfs::SNAPSHOT_MAX_BYTES {
            return Err(StoreError::Snapshot);
        }
        let raw = heap::alloc(total, 8);
        if raw.is_null() {
            return Err(StoreError::NoSpace);
        }
        let outcome = (|| -> Result<(usize, u32), StoreError> {
            let buffer = unsafe { core::slice::from_raw_parts_mut(raw, total) };
            let written = tmpfs::snapshot_serialize(buffer).ok_or(StoreError::Snapshot)?;
            if written != total {
                return Err(StoreError::Snapshot);
            }
            let crc = crc32(buffer);
            let sectors = (total + SECTOR_SIZE - 1) / SECTOR_SIZE;
            if sectors == 0 || sectors > SLOT_SECTORS as usize {
                return Err(StoreError::Snapshot);
            }
            let mut index = 0usize;
            while index < sectors {
                let mut sector = [0u8; SECTOR_SIZE];
                let start = index * SECTOR_SIZE;
                let count = (total - start).min(SECTOR_SIZE);
                sector[..count].copy_from_slice(&buffer[start..start + count]);
                if !write_sector(base + index as u32, &sector) {
                    return Err(StoreError::Io);
                }
                index += 1;
            }
            if !ata::flush() {
                IO_ERRORS.fetch_add(1, Ordering::Relaxed);
                return Err(StoreError::Io);
            }
            Ok((sectors, crc))
        })();
        heap::dealloc(raw);
        let (sectors, crc) = outcome?;

        let saved_at = now_seconds();
        let entry = &mut superblock.entries[slot];
        *entry = EMPTY_ENTRY;
        entry.state = 1;
        entry.name_len = name.len();
        entry.name[..name.len()].copy_from_slice(name.as_bytes());
        entry.data_sectors = sectors as u32;
        entry.length = total as u32;
        entry.crc = crc;
        entry.saved_at = saved_at;
        superblock.generation = superblock.generation.wrapping_add(1).max(1);
        if !persist_superblock(&superblock) {
            return Err(StoreError::Io);
        }
        unsafe {
            (*state).superblock = superblock;
            (*state).formatted = true;
        }
        SAVES.fetch_add(1, Ordering::Relaxed);
        Ok(Saved {
            slot,
            length: total,
            crc,
        })
    })();
    unlock();
    result
}

fn read_payload(
    superblock: &Superblock,
    slot: usize,
    out: &mut [u8],
) -> Result<(), StoreError> {
    let entry = &superblock.entries[slot];
    let length = entry.length as usize;
    if out.len() != length || entry.state != 1 {
        return Err(StoreError::Corrupt);
    }
    let base = slot_base(superblock, slot).ok_or(StoreError::Corrupt)?;
    let sectors = entry.data_sectors as usize;
    let mut sector = [0u8; SECTOR_SIZE];
    let mut index = 0usize;
    while index < sectors {
        if !read_sector(base + index as u32, &mut sector) {
            return Err(StoreError::Io);
        }
        let start = index * SECTOR_SIZE;
        if start >= length {
            break;
        }
        let count = (length - start).min(SECTOR_SIZE);
        out[start..start + count].copy_from_slice(&sector[..count]);
        index += 1;
    }
    Ok(())
}

/// Verify a named snapshot on disk: read it, check its payload CRC32 and
/// validate the serialized tmpfs structure without modifying the live tree.
pub fn verify(name: &str) -> Result<Verified, StoreError> {
    if !valid_name(name) {
        return Err(StoreError::InvalidName);
    }
    lock();
    let result = (|| -> Result<Verified, StoreError> {
        let state = ptr::addr_of_mut!(STATE);
        if !disk_present() {
            return Err(StoreError::NoDisk);
        }
        if !unsafe { ensure_loaded_locked() } {
            return Err(StoreError::Unformatted);
        }
        let superblock = unsafe { (*state).superblock };
        let slot = find_slot(&superblock, name).ok_or(StoreError::NotFound)?;
        let entry = superblock.entries[slot];
        let total = entry.length as usize;
        if total == 0 || total > tmpfs::SNAPSHOT_MAX_BYTES {
            CORRUPT.fetch_add(1, Ordering::Relaxed);
            return Err(StoreError::Corrupt);
        }
        let raw = heap::alloc(total, 8);
        if raw.is_null() {
            return Err(StoreError::NoSpace);
        }
        let outcome = (|| -> Result<(), StoreError> {
            let buffer = unsafe { core::slice::from_raw_parts_mut(raw, total) };
            if let Err(error) = read_payload(&superblock, slot, buffer) {
                return Err(error);
            }
            if crc32(buffer) != entry.crc || !tmpfs::snapshot_validate(buffer) {
                CORRUPT.fetch_add(1, Ordering::Relaxed);
                return Err(StoreError::Corrupt);
            }
            Ok(())
        })();
        heap::dealloc(raw);
        outcome?;
        VERIFIES.fetch_add(1, Ordering::Relaxed);
        Ok(Verified {
            slot,
            length: total,
            crc: entry.crc,
            saved_at: entry.saved_at,
        })
    })();
    unlock();
    result
}

/// Read, verify and restore a named snapshot over the live tmpfs tree.
pub fn load(name: &str) -> Result<Loaded, StoreError> {
    if !valid_name(name) {
        return Err(StoreError::InvalidName);
    }
    lock();
    let result = (|| -> Result<Loaded, StoreError> {
        let state = ptr::addr_of_mut!(STATE);
        if !disk_present() {
            return Err(StoreError::NoDisk);
        }
        if !unsafe { ensure_loaded_locked() } {
            return Err(StoreError::Unformatted);
        }
        let superblock = unsafe { (*state).superblock };
        let slot = find_slot(&superblock, name).ok_or(StoreError::NotFound)?;
        let entry = superblock.entries[slot];
        let total = entry.length as usize;
        if total == 0 || total > tmpfs::SNAPSHOT_MAX_BYTES {
            CORRUPT.fetch_add(1, Ordering::Relaxed);
            return Err(StoreError::Corrupt);
        }
        let raw = heap::alloc(total, 8);
        if raw.is_null() {
            return Err(StoreError::NoSpace);
        }
        let outcome = (|| -> Result<(), StoreError> {
            let buffer = unsafe { core::slice::from_raw_parts_mut(raw, total) };
            if let Err(error) = read_payload(&superblock, slot, buffer) {
                return Err(error);
            }
            if crc32(buffer) != entry.crc || !tmpfs::snapshot_validate(buffer) {
                CORRUPT.fetch_add(1, Ordering::Relaxed);
                return Err(StoreError::Corrupt);
            }
            if !tmpfs::snapshot_restore_data(buffer) {
                return Err(StoreError::RestoreFailed);
            }
            Ok(())
        })();
        heap::dealloc(raw);
        outcome?;
        LOADS.fetch_add(1, Ordering::Relaxed);
        Ok(Loaded {
            slot,
            length: total,
            crc: entry.crc,
        })
    })();
    unlock();
    result
}

/// Delete a named snapshot, freeing its slot in the superblock.
pub fn delete(name: &str) -> Result<usize, StoreError> {
    if !valid_name(name) {
        return Err(StoreError::InvalidName);
    }
    lock();
    let result = (|| -> Result<usize, StoreError> {
        let state = ptr::addr_of_mut!(STATE);
        if !disk_present() {
            return Err(StoreError::NoDisk);
        }
        if !unsafe { ensure_loaded_locked() } {
            return Err(StoreError::Unformatted);
        }
        let mut superblock = unsafe { (*state).superblock };
        let slot = find_slot(&superblock, name).ok_or(StoreError::NotFound)?;
        superblock.entries[slot] = EMPTY_ENTRY;
        superblock.generation = superblock.generation.wrapping_add(1).max(1);
        if !persist_superblock(&superblock) {
            return Err(StoreError::Io);
        }
        unsafe {
            (*state).superblock = superblock;
        }
        DELETES.fetch_add(1, Ordering::Relaxed);
        Ok(slot)
    })();
    unlock();
    result
}

/// Disk sector of a named snapshot's payload (used by the self-test to
/// simulate media corruption without touching unrelated slots).
pub fn slot_data_sector(name: &str) -> Option<u32> {
    if !valid_name(name) {
        return None;
    }
    lock();
    let state = ptr::addr_of_mut!(STATE);
    if !unsafe { ensure_loaded_locked() } {
        unlock();
        return None;
    }
    let superblock = unsafe { (*state).superblock };
    let result = find_slot(&superblock, name).and_then(|slot| slot_base(&superblock, slot));
    unlock();
    result.map(absolute)
}

/// Number of valid snapshots currently recorded in the superblock.
pub fn valid_slot_count() -> usize {
    lock();
    let state = ptr::addr_of_mut!(STATE);
    let result = if unsafe { ensure_loaded_locked() } {
        total_slot_bytes(unsafe { &(*state).superblock }).0
    } else {
        0
    };
    unlock();
    result
}

/// Print disk/store status for the `store` shell command and boot report.
pub fn print_status() {
    let status = status();
    println!();
    println!("Persistent snapshot store (ATA PIO primary master, CRC32)");
    println!("------------------------------------------------------------");
    if !status.present {
        println!("  Disk        : none detected on the primary IDE channel");
        println!("  Store       : unavailable; tmpfs snapshots remain in-memory only");
        return;
    }
    println!(
        "  Disk        : ATA primary master, {} sectors ({} KiB), LBA28 PIO",
        status.disk_sectors,
        (status.disk_sectors + 1) / 2
    );
    if status.formatted {
        println!(
            "  Store       : formatted, generation {}, {}/{} named snapshots, {} B stored{}",
            status.generation,
            status.used_slots,
            status.slot_count,
            status.bytes,
            if status.recovered {
                "; recovered from backup superblock"
            } else {
                ""
            }
        );
        println!(
            "  Limits      : {} slots x {} sectors, payload <= 163840 B, name <= 32 chars",
            status.slot_count, 320
        );
        println!(
            "  Integrity   : CRC32 superblocks (LBA 0 primary + LBA 1 backup), CRC32 payload, full structure check on verify/load"
        );
    } else {
        println!("  Store       : unformatted (run 'store format' to create the superblock)");
    }
    println!(
        "  Counters    : {} format, {} save, {} load, {} verify, {} delete, {} corrupt, {} I/O errors, {} backup recoveries",
        status.formats,
        status.saves,
        status.loads,
        status.verifies,
        status.deletes,
        status.corrupt,
        status.io_errors,
        status.recoveries
    );
}

/// Print the named snapshot table for `store list`.
pub fn print_list() {
    let status = status();
    println!();
    println!("Persistent named snapshots (CRC32 protected, ATA PIO primary master)");
    println!("------------------------------------------------------------");
    if !status.present {
        println!("  No ATA primary master disk detected.");
        return;
    }
    if !status.formatted {
        println!("  Disk is not formatted (run 'store format').");
        return;
    }
    lock();
    let state = ptr::addr_of_mut!(STATE);
    let superblock = unsafe { (*state).superblock };
    let mut shown = 0usize;
    let mut bytes = 0usize;
    println!("  {:<5} {:<32} {:>9}  {:<10}  saved", "slot", "name", "bytes", "CRC32");
    for (index, entry) in superblock.entries.iter().enumerate() {
        if entry.state != 1 {
            continue;
        }
        let Ok(name) = core::str::from_utf8(entry.name_bytes()) else {
            continue;
        };
        println!(
            "  [{:<2}]  {:<32} {:>9}  {:#010x}  {}",
            index, name, entry.length, entry.crc, entry.saved_at
        );
        shown += 1;
        bytes += entry.length as usize;
    }
    if shown == 0 {
        println!("  (no snapshots)");
    }
    println!(
        "  Total: {} of {} slots used, {} B; generation {}, primary+backup superblocks valid",
        shown, SLOT_COUNT, bytes, superblock.generation
    );
    unlock();
}
