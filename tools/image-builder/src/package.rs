//! Build signed `.npk` packages and copy them into the package slots of an
//! installed disk image.

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};

use nano_module::layout::{self, SECTOR};
use nano_module::manifest::Manifest;
use nano_module::{ed25519, package};

use crate::pack;

fn read(path: &str) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("cannot read '{}': {}", path, error))
}

pub fn make(manifest: &str, elf: &str, seed: &[u8; 32], output: &str) -> Result<(), String> {
    let text = read(manifest)?;
    let module = pack::pack(&read(elf)?, seed)?;
    let mut file = package::MAGIC.to_vec();
    file.extend_from_slice(&(text.len() as u32).to_le_bytes());
    file.extend_from_slice(&(module.len() as u32).to_le_bytes());
    file.extend_from_slice(&text);
    file.extend_from_slice(&module);
    let signature = ed25519::sign(seed, &file);
    file.extend_from_slice(&signature);
    // Fail here rather than at boot.
    package::parse(&file, &ed25519::public_key(seed))
        .map_err(|error| error.message().to_string())?;
    if file.len() > layout::PACKAGE_SECTORS as usize * SECTOR {
        return Err("the package does not fit in a disk slot".into());
    }
    fs::write(output, &file).map_err(|error| format!("cannot write '{}': {}", output, error))?;
    println!("Package       : {} ({} bytes)", output, file.len());
    Ok(())
}

/// The module name a package file or slot declares, without checking it.
fn name(bytes: &[u8]) -> Option<&str> {
    package::length(bytes).ok()?;
    let length = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize;
    let text = std::str::from_utf8(bytes.get(package::HEADER..package::HEADER + length)?).ok()?;
    Some(Manifest::parse(text).ok()?.name)
}

pub fn add(disk: &str, path: &str) -> Result<(), String> {
    let file = read(path)?;
    let wanted = name(&file).ok_or_else(|| format!("'{}' is not a package", path))?;
    let io = |error: std::io::Error| format!("cannot update '{}': {}", disk, error);
    let mut image = OpenOptions::new().read(true).write(true).open(disk).map_err(io)?;
    let mut table = [0; SECTOR];
    image.read_exact(&mut table).map_err(io)?;
    if !layout::parse_table(&table).is_some_and(|table| table.has_package_slots()) {
        return Err(format!("'{}' is not an installed disk with package slots", disk));
    }
    let size = layout::PACKAGE_SECTORS as usize * SECTOR;
    let start = |slot: u32| {
        u64::from(layout::DATA_START + layout::PACKAGE_OFFSET + slot * layout::PACKAGE_SECTORS)
            * SECTOR as u64
    };
    // Replace the same module, else take the first free slot.
    let mut free = None;
    let mut chosen = None;
    let mut current = vec![0; size];
    for slot in 0..layout::PACKAGE_SLOTS {
        image.seek(SeekFrom::Start(start(slot))).map_err(io)?;
        image.read_exact(&mut current).map_err(io)?;
        match name(&current) {
            Some(found) if found == wanted => chosen = chosen.or(Some(slot)),
            Some(_) => {}
            None => free = free.or(Some(slot)),
        }
    }
    let slot = chosen.or(free).ok_or("every package slot is taken")?;
    let mut padded = file.clone();
    padded.resize(size, 0);
    image.seek(SeekFrom::Start(start(slot))).map_err(io)?;
    image.write_all(&padded).map_err(io)?;
    println!("Package       : {} added to slot {} of {}", wanted, slot, disk);
    Ok(())
}
