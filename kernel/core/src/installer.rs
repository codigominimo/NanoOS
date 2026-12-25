//! Disk installation and the persisted module selection.
//!
//! The installer medium hands the kernel a ready-made UEFI system partition
//! image; installing copies it to the disk and writes the partition table last,
//! so an interrupted installation is never mistaken for a finished one.

use core::ptr;

use nano_module::layout::{self, SECTOR};

use crate::{ata, println, store};

static mut IMAGE: Option<&'static [u8]> = None;

/// Called by the boot path when the loader supplied an installation image.
pub fn set_image(image: &'static [u8]) {
    unsafe { *ptr::addr_of_mut!(IMAGE) = Some(image) };
}

fn image() -> Option<&'static [u8]> {
    unsafe { *ptr::addr_of!(IMAGE) }
}

/// Whether the primary disk carries an installed system.
pub fn installed() -> bool {
    let mut sector = [0; SECTOR];
    ata::read_sector(0, &mut sector) && layout::is_installed(&sector)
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

fn copy(image: &[u8], modules: &str) -> Result<(), &'static str> {
    let zero = [0; SECTOR];
    // Invalidate the old partition table before touching anything else.
    write(0, &zero)?;
    for (index, chunk) in image.chunks_exact(SECTOR).enumerate() {
        let mut sector = [0; SECTOR];
        sector.copy_from_slice(chunk);
        write(layout::ESP_START + index as u32, &sector)?;
    }
    // Empty snapshot store: no superblocks until `store format`.
    write(layout::DATA_START, &zero)?;
    write(layout::DATA_START + 1, &zero)?;
    save_selection(modules)?;
    let module = module_file().ok_or("the installer medium has no module file")?;
    if module.len() > layout::MODULE_SECTORS as usize * SECTOR {
        return Err("the module file is too large");
    }
    for (index, chunk) in module.chunks(SECTOR).enumerate() {
        let mut sector = [0; SECTOR];
        sector[..chunk.len()].copy_from_slice(chunk);
        write(layout::DATA_START + layout::MODULE_OFFSET + index as u32, &sector)?;
    }

    for (index, chunk) in image.chunks_exact(SECTOR).enumerate() {
        let mut sector = [0; SECTOR];
        if !ata::read_sector(layout::ESP_START + index as u32, &mut sector) || sector[..] != *chunk {
            return Err("verification failed");
        }
    }
    write(0, &layout::mbr())?;
    if ata::flush() {
        Ok(())
    } else {
        Err("disk flush failed")
    }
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

/// The `install disk erase` command.
pub fn command<'a>(mut words: impl Iterator<Item = &'a str>) {
    if (words.next(), words.next(), words.next()) != (Some("disk"), Some("erase"), None) {
        println!("  Usage: install disk erase");
        println!("  Erases the primary disk and installs Nano OS on it (UEFI boot).");
        return;
    }
    let mut selection = [0; SECTOR];
    let result = check().and_then(|image| {
        let modules = crate::modules::selection(&mut selection).ok_or("selection too long")?;
        println!("  Installing  : {} KiB to the primary disk...", image.len() / 1024);
        copy(image, modules)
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
