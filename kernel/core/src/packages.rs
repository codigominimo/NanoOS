//! Local packages: `tool.*` modules kept in the package slots of an installed
//! disk.  Their manifests join the catalog at boot; their code is read,
//! verified and loaded only while the module is active.

use core::ptr;

use nano_module::abi::ToolEntry;
use nano_module::layout::{self, SECTOR};
use nano_module::{image, package};

use crate::desktop::{self, KEY};
use crate::{ata, heap, println};

const SLOTS: usize = layout::PACKAGE_SLOTS as usize;

#[derive(Clone, Copy)]
struct Slot {
    manifest: [u8; package::MAX_MANIFEST],
    length: usize,
    /// Pages mapped while loaded, and the entry offset.
    pages: usize,
    entry: usize,
}

static mut TABLE: [Slot; SLOTS] = [Slot {
    manifest: [0; package::MAX_MANIFEST],
    length: 0,
    pages: 0,
    entry: 0,
}; SLOTS];

fn slot(index: usize) -> &'static mut Slot {
    unsafe { &mut (*ptr::addr_of_mut!(TABLE))[index] }
}

/// Run `with` on the verified package in disk slot `index`.
fn with_package<T>(
    index: usize,
    with: impl FnOnce(package::Package<'_>) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let first = layout::DATA_START + layout::PACKAGE_OFFSET + index as u32 * layout::PACKAGE_SECTORS;
    let mut header = [0; SECTOR];
    if !ata::read_sector(first, &mut header) {
        return Err("cannot read the package from disk");
    }
    let length = package::length(&header).map_err(|error| error.message())?;
    if length > layout::PACKAGE_SECTORS as usize * SECTOR {
        return Err("the package is too large");
    }
    let buffer = heap::alloc(length, 8);
    if buffer.is_null() {
        return Err("not enough heap to read the package");
    }
    // A fresh allocation of `length` bytes, released before returning.
    let bytes = unsafe { core::slice::from_raw_parts_mut(buffer, length) };
    let result = if desktop::read_sectors(first, bytes) {
        package::parse(bytes, KEY)
            .map_err(|error| error.message())
            .and_then(with)
    } else {
        Err("cannot read the package from disk")
    };
    heap::dealloc(buffer);
    result
}

/// The manifests of every acceptable package on the installed disk.
pub(crate) fn scan(mut found: impl FnMut(&'static str)) {
    if !crate::installer::installed() {
        return;
    }
    for index in 0..SLOTS {
        let first = layout::DATA_START + layout::PACKAGE_OFFSET + index as u32 * layout::PACKAGE_SECTORS;
        let mut header = [0; SECTOR];
        // An empty slot is not worth a warning.
        if !ata::read_sector(first, &mut header) || !header.starts_with(package::MAGIC) {
            continue;
        }
        let kept = with_package(index, |package| {
            let entry = slot(index);
            entry.length = package.manifest.len();
            entry.manifest[..entry.length].copy_from_slice(package.manifest.as_bytes());
            Ok(())
        });
        match kept {
            // Copied from a `str` above and never changed afterwards.
            Ok(()) => found(unsafe {
                let entry = slot(index);
                core::str::from_utf8_unchecked(&entry.manifest[..entry.length])
            }),
            Err(error) => println!("  [WARN] package slot {}: {}", index, error),
        }
    }
}

fn find(name: &str) -> Option<usize> {
    (0..SLOTS).find(|&index| {
        let entry = slot(index);
        core::str::from_utf8(&entry.manifest[..entry.length])
            .ok()
            .and_then(|text| nano_module::manifest::Manifest::parse(text).ok())
            .is_some_and(|manifest| manifest.name == name)
    })
}

/// Load the code of an installed package.
pub(crate) fn start(name: &str) -> Result<(), &'static str> {
    let index = find(name).ok_or("no code for this module in the image or on disk")?;
    if slot(index).pages != 0 {
        return Ok(());
    }
    let (pages, entry) = with_package(index, |package| {
        // The disk may have changed since the scan: the signature was checked
        // again, and the manifest must still be the one in the catalog.
        let known = slot(index);
        if package.manifest.as_bytes() != &known.manifest[..known.length] {
            return Err("the package changed since boot");
        }
        let module = image::parse(package.module, KEY).map_err(|error| error.message())?;
        Ok((desktop::place(desktop::tool_base(index), &module)?, module.entry))
    })?;
    slot(index).pages = pages;
    slot(index).entry = entry;
    println!(
        "  Package     : {} loaded, {} KiB",
        name,
        pages * image::PAGE / 1024
    );
    Ok(())
}

pub(crate) fn stop(name: &str) -> Result<(), &'static str> {
    let index = find(name).ok_or("module has no stop routine")?;
    let pages = core::mem::take(&mut slot(index).pages);
    desktop::release(desktop::tool_base(index), pages);
    Ok(())
}

/// The `run NAME TEXT` command.
pub fn run<'a>(mut words: impl Iterator<Item = &'a str>) {
    let Some(name) = words.next() else {
        println!("  Usage: run NAME [TEXT]");
        return;
    };
    let input = words.next().unwrap_or("");
    if words.next().is_some() {
        println!("  Usage: run NAME [TEXT] (single word)");
        return;
    }
    let Some(index) = find(name).filter(|&index| slot(index).pages != 0) else {
        println!("  run {}: not an active package module", name);
        return;
    };
    // `parse` checked the entry is inside the module's executable pages, and
    // only signed tool packages reach this table.
    let entry: ToolEntry = unsafe {
        core::mem::transmute(desktop::tool_base(index) + slot(index).entry as u64)
    };
    let mut output = [0; 256];
    let length = entry(input.as_ptr(), input.len(), output.as_mut_ptr(), output.len());
    let text = core::str::from_utf8(&output[..length.min(output.len())]).unwrap_or("");
    println!("  {}", text);
}
