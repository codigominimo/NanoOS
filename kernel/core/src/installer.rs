//! Disk installation, updates and the persisted module selection.
//!
//! The installer medium hands the kernel a ready-made UEFI system partition
//! image.  Installing and updating copy it to a slot and write the partition
//! table last: an interrupted installation is never mistaken for a finished
//! one, and an interrupted update leaves the previous system booting.

use core::ptr;
use core::sync::atomic::{AtomicU8, Ordering};

use nano_module::layout::{self, Slot, Table, SECTOR};

use crate::{ata, println, store};

static mut IMAGE: Option<&'static [u8]> = None;
/// The slot that was active when the disk was first read: 0 unknown, then A, B.
static BOOTED: AtomicU8 = AtomicU8::new(0);

/// Called by the boot path when the loader supplied an installation image.
pub fn set_image(image: &'static [u8]) {
    unsafe { *ptr::addr_of_mut!(IMAGE) = Some(image) };
}

fn image() -> Option<&'static [u8]> {
    unsafe { *ptr::addr_of!(IMAGE) }
}

fn table() -> Option<Table> {
    let mut sector = [0; SECTOR];
    if !ata::read_sector(0, &mut sector) {
        return None;
    }
    let table = layout::parse_table(&sector)?;
    let slot = if table.active == Slot::A { 1 } else { 2 };
    let _ = BOOTED.compare_exchange(0, slot, Ordering::Relaxed, Ordering::Relaxed);
    Some(table)
}

/// Whether the primary disk carries an installed system.
pub fn installed() -> bool {
    table().is_some()
}

/// The slot this installed system runs from, even after a rollback or update
/// has made another one active for the next boot.
#[cfg(target_arch = "x86_64")]
pub(crate) fn booted_slot() -> Slot {
    if BOOTED.load(Ordering::Relaxed) == 2 {
        Slot::B
    } else {
        Slot::A
    }
}

const CONFIG_LBA: u32 = layout::DATA_START + layout::CONFIG_OFFSET;

/// The saved module list of an installed disk, copied into `buffer`.
pub fn load_selection(buffer: &mut [u8; SECTOR]) -> Option<&str> {
    if !installed() || !ata::read_sector(CONFIG_LBA, buffer) {
        return None;
    }
    layout::decode_config(buffer)
}

/// Save the module list on an installed disk.
pub fn save_selection(modules: &str) -> Result<(), &'static str> {
    let sector = layout::encode_config(modules).ok_or("selection too long")?;
    if ata::write_sector(CONFIG_LBA, &sector) && ata::flush() {
        Ok(())
    } else {
        Err("disk write failed")
    }
}

fn write(lba: u32, data: &[u8; SECTOR]) -> Result<(), &'static str> {
    if ata::write_sector(lba, data) {
        Ok(())
    } else {
        Err("disk write failed")
    }
}

#[cfg(target_arch = "x86_64")]
fn module_file() -> Option<&'static [u8]> {
    crate::desktop::source()
}

/// Loadable modules exist only for x86-64.
#[cfg(not(target_arch = "x86_64"))]
fn module_file() -> Option<&'static [u8]> {
    None
}

/// Write the system partition and module of `slot`, then read the partition
/// back.  Nothing outside the slot is touched.
fn write_system(image: &[u8], slot: Slot) -> Result<(), &'static str> {
    let module = module_file().ok_or("the installer medium has no module file")?;
    if module.len() > layout::MODULE_SECTORS as usize * SECTOR {
        return Err("the module file is too large");
    }
    let start = slot.esp_start();
    for (index, chunk) in image.chunks_exact(SECTOR).enumerate() {
        let mut sector = [0; SECTOR];
        sector.copy_from_slice(chunk);
        write(start + index as u32, &sector)?;
    }
    let area = layout::DATA_START + slot.module_offset();
    for (index, chunk) in module.chunks(SECTOR).enumerate() {
        let mut sector = [0; SECTOR];
        sector[..chunk.len()].copy_from_slice(chunk);
        write(area + index as u32, &sector)?;
    }
    for (first, bytes) in [(start, image), (area, module)] {
        for (index, chunk) in bytes.chunks(SECTOR).enumerate() {
            let mut sector = [0; SECTOR];
            if !ata::read_sector(first + index as u32, &mut sector) || sector[..chunk.len()] != *chunk {
                return Err("verification failed");
            }
        }
    }
    Ok(())
}

/// The single sector that decides what boots.
fn commit(table: Table) -> Result<(), &'static str> {
    if !ata::flush() {
        return Err("disk flush failed");
    }
    write(0, &table.encode())?;
    if ata::flush() {
        Ok(())
    } else {
        Err("disk flush failed")
    }
}

fn erase(image: &[u8], modules: &str) -> Result<(), &'static str> {
    let zero = [0; SECTOR];
    // Invalidate the old partition table before touching anything else.
    write(0, &zero)?;
    // Empty snapshot store: no superblocks until `store format`.
    write(layout::DATA_START, &zero)?;
    write(layout::DATA_START + 1, &zero)?;
    save_selection(modules)?;
    write_system(image, Slot::A)?;
    commit(Table {
        active: Slot::A,
        previous: false,
        data_sectors: layout::DATA_SECTORS,
    })
}

/// Install the medium's system beside the current one and switch to it.  The
/// data partition keeps the store, selection and packages.
fn update(image: &[u8]) -> Result<Table, &'static str> {
    let old = table().ok_or("the disk has no installed system")?;
    let target = old.active.other();
    // Stop offering the slot about to be overwritten.
    commit(Table {
        previous: false,
        ..old
    })?;
    write_system(image, target)?;
    let new = Table {
        active: target,
        // A system that only knows one slot would not recognise the disk.
        previous: old.has_slots(),
        data_sectors: layout::DATA_SECTORS,
    };
    commit(new)?;
    Ok(new)
}

fn rollback() -> Result<Table, &'static str> {
    let current = table().ok_or("the disk has no installed system")?;
    if !current.previous {
        return Err("there is no previous system");
    }
    let new = Table {
        active: current.active.other(),
        ..current
    };
    commit(new)?;
    Ok(new)
}

fn check() -> Result<&'static [u8], &'static str> {
    let image = image().ok_or("not booted from the installer medium")?;
    if image.len() != layout::ESP_SECTORS as usize * SECTOR {
        return Err("the installation image has the wrong size");
    }
    let disk = ata::info().ok_or("no disk (is drv.ata-pio active?)")?;
    if disk.sectors < u64::from(layout::MIN_DISK_SECTORS) {
        return Err("the disk is too small");
    }
    Ok(image)
}

fn describe(table: Table) {
    println!(
        "  Installed   : slot {} active, previous system {}",
        table.active.name(),
        if table.previous { "kept" } else { "none" }
    );
}

/// The `install` commands.
pub fn command<'a>(mut words: impl Iterator<Item = &'a str>) {
    let words = (words.next(), words.next(), words.next());
    match words {
        (Some("disk"), Some("erase"), None) => {
            let mut selection = [0; SECTOR];
            let result = check().and_then(|image| {
                let modules =
                    crate::modules::selection(&mut selection).ok_or("selection too long")?;
                println!("  Installing  : {} KiB to the primary disk...", image.len() / 1024);
                erase(image, modules)
            });
            // Drop the store's cached view of the old disk contents.
            if crate::modules::active("core.store") {
                store::set_enabled(true);
            }
            match result {
                Ok(()) => println!("  install: ok, the disk boots without this medium (UEFI)"),
                Err(error) => println!("  install: failed: {}", error),
            }
        }
        (Some("disk"), Some("update"), None) => match check().and_then(update) {
            Ok(table) => {
                println!("  update: ok, data kept");
                describe(table);
            }
            Err(error) => println!("  update: failed: {}", error),
        },
        (Some("rollback"), None, None) => match rollback() {
            Ok(table) => {
                println!("  rollback: ok, reboot to use it");
                describe(table);
            }
            Err(error) => println!("  rollback: failed: {}", error),
        },
        (Some("status"), None, None) => match table() {
            Some(table) => describe(table),
            None => println!("  Installed   : no"),
        },
        _ => {
            println!("  Usage: install disk erase|update, install status, install rollback");
            println!("  erase destroys the disk; update keeps its data (UEFI boot).");
        }
    }
}
