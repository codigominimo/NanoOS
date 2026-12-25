//! Minimal ISO 9660 + El Torito image writer.
//!
//! It produces a BIOS-bootable CD image (El Torito no-emulation entry) and,
//! when given a FAT image, a hybrid image with an EFI El Torito entry.  Nano OS
//! The writer only needs a flat root directory; that keeps the writer small and
//! auditable while still producing a standards-shaped ISO 9660 volume.

const SECTOR: usize = 2048;
const PVD_LBA: u32 = 16;
const BOOT_RECORD_LBA: u32 = 17;
const TERMINATOR_LBA: u32 = 18;
const PATH_TABLE_L_LBA: u32 = 19;
const PATH_TABLE_M_LBA: u32 = 20;
const BOOT_CATALOG_LBA: u32 = 21;
const FIRST_DATA_LBA: u32 = 22;

/// Trailing padding.  Optical drives report no usable sector count to the
/// bootloader, so a read whose block straddles the end of the image fails.
/// xorriso pads images with 300 KiB for the same reason; Nano OS does the
/// same and declares the padding as part of the volume.
const PAD_SECTORS: u32 = 150;

pub struct RootFile {
    pub name: String,
    pub data: Vec<u8>,
}

pub struct IsoOptions<'a> {
    pub volume_id: &'a str,
    pub bios_boot: &'a [u8],
    pub efi_boot: Option<&'a [u8]>,
}

fn sectors_for(bytes: usize) -> u32 {
    ((bytes + SECTOR - 1) / SECTOR) as u32
}

fn round_up(value: usize, alignment: usize) -> usize {
    (value + alignment - 1) / alignment * alignment
}

fn write_u16_le(target: &mut [u8], offset: usize, value: u16) {
    target[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32_le(target: &mut [u8], offset: usize, value: u32) {
    target[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u32_be(target: &mut [u8], offset: usize, value: u32) {
    target[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

fn both_u16(value: u16) -> [u8; 4] {
    let le = value.to_le_bytes();
    let be = value.to_be_bytes();
    [le[0], le[1], be[0], be[1]]
}

fn both_u32(value: u32) -> [u8; 8] {
    let le = value.to_le_bytes();
    let be = value.to_be_bytes();
    [le[0], le[1], le[2], le[3], be[0], be[1], be[2], be[3]]
}

fn append_both_u16(target: &mut Vec<u8>, value: u16) {
    target.extend_from_slice(&both_u16(value));
}

fn append_both_u32(target: &mut Vec<u8>, value: u32) {
    target.extend_from_slice(&both_u32(value));
}

fn fixed_date() -> [u8; 7] {
    // 2026-01-01 00:00:00 UTC
    [126, 1, 1, 0, 0, 0, 0]
}

/// Convert a file name to an ISO 9660 identifier.  Nano OS uses ISO level 2
/// names (up to 30 characters) because Limine looks for `limine.conf` by name.
fn iso_identifier(name: &str) -> Result<String, String> {
    if name.is_empty() {
        return Err("empty ISO file name".into());
    }

    let mut identifier = String::with_capacity(name.len() + 2);
    for byte in name.bytes() {
        let upper = byte.to_ascii_uppercase();
        match upper {
            b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.' => identifier.push(upper as char),
            _ => return Err(format!(
                "file name '{}' contains a character not allowed by the ISO writer",
                name
            )),
        }
    }

    if identifier.len() > 30 {
        return Err(format!("ISO file name '{}' exceeds 30 characters", name));
    }
    if identifier.matches('.').count() > 1 {
        return Err(format!("ISO file name '{}' has more than one dot", name));
    }
    Ok(identifier)
}

fn directory_record(name: &[u8], extent: u32, size: u32, is_directory: bool) -> Vec<u8> {
    let mut record = Vec::with_capacity(33 + name.len() + 1);
    record.push(0); // length, filled below
    record.push(0); // extended attribute length
    append_both_u32(&mut record, extent);
    append_both_u32(&mut record, size);
    record.extend_from_slice(&fixed_date());
    record.push(if is_directory { 0x02 } else { 0x00 });
    record.push(0); // file unit size
    record.push(0); // interleave gap size
    append_both_u16(&mut record, 1); // volume sequence number
    record.push(name.len() as u8);
    record.extend_from_slice(name);
    if name.len() % 2 == 0 {
        record.push(0);
    }
    record[0] = record.len() as u8;
    record
}

fn file_identifier(name: &str) -> Vec<u8> {
    let mut identifier = name.as_bytes().to_vec();
    identifier.extend_from_slice(b";1");
    identifier
}

fn layout_directory(records: &[Vec<u8>]) -> (Vec<u8>, u32) {
    let mut data = Vec::new();
    for record in records {
        if data.len() % SECTOR + record.len() > SECTOR {
            data.resize(round_up(data.len(), SECTOR), 0);
        }
        data.extend_from_slice(record);
    }
    let size = round_up(data.len(), SECTOR);
    data.resize(size, 0);
    (data, size as u32)
}

fn sum16(bytes: &[u8]) -> u16 {
    let mut sum = 0u16;
    let mut chunks = bytes.chunks_exact(2);
    for chunk in &mut chunks {
        sum = sum.wrapping_add(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    if let Some(&last) = chunks.remainder().first() {
        sum = sum.wrapping_add(last as u16);
    }
    sum
}

fn boot_info_checksum(bytes: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut chunks = bytes.chunks_exact(4);
    for chunk in &mut chunks {
        sum = sum.wrapping_add(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    let remainder = chunks.remainder();
    if !remainder.is_empty() {
        let mut word = [0u8; 4];
        word[..remainder.len()].copy_from_slice(remainder);
        sum = sum.wrapping_add(u32::from_le_bytes(word));
    }
    sum
}

fn patch_bios_boot_info(image: &mut [u8], boot_lba: u32) -> Result<(), String> {
    if image.len() < 64 {
        return Err("limine-bios-cd.bin is too short for a boot information table".into());
    }
    let length = image.len() as u32;
    write_u32_le(image, 8, PVD_LBA);
    write_u32_le(image, 12, boot_lba);
    write_u32_le(image, 16, length);
    write_u32_le(image, 20, 0);
    let checksum = boot_info_checksum(&image[64..]);
    write_u32_le(image, 20, checksum);
    Ok(())
}

fn build_pvd(
    volume_id: &str,
    total_sectors: u32,
    root_lba: u32,
    root_size: u32,
    path_table_size: u32,
) -> Result<Vec<u8>, String> {
    let mut pvd = vec![0u8; SECTOR];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");
    pvd[6] = 1;

    let system_id = b"NANO OS";
    pvd[8..8 + system_id.len()].copy_from_slice(system_id);

    let volume = volume_id.to_ascii_uppercase();
    if volume.len() > 32 {
        return Err("ISO volume id is longer than 32 characters".into());
    }
    for byte in volume.bytes() {
        if !(byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_') {
            return Err("ISO volume id must contain only A-Z, 0-9 and _".into());
        }
    }
    let mut padded = [b' '; 32];
    padded[..volume.len()].copy_from_slice(volume.as_bytes());
    pvd[40..72].copy_from_slice(&padded);

    pvd[80..88].copy_from_slice(&both_u32(total_sectors));
    pvd[120..124].copy_from_slice(&both_u16(1));
    pvd[124..128].copy_from_slice(&both_u16(1));
    pvd[128..132].copy_from_slice(&both_u16(SECTOR as u16));
    pvd[132..140].copy_from_slice(&both_u32(path_table_size));
    write_u32_le(&mut pvd, 140, PATH_TABLE_L_LBA);
    write_u32_be(&mut pvd, 148, PATH_TABLE_M_LBA);

    let root_record = directory_record(&[0], root_lba, root_size, true);
    pvd[156..156 + root_record.len()].copy_from_slice(&root_record);

    let identity = b"NANO OS";
    pvd[190..190 + identity.len()].copy_from_slice(identity);
    pvd[318..318 + identity.len()].copy_from_slice(identity);
    pvd[446..446 + identity.len()].copy_from_slice(identity);
    pvd[574..574 + identity.len()].copy_from_slice(identity);

    let date = b"2026010100000000";
    for offset in [813usize, 830, 847, 864] {
        pvd[offset..offset + date.len()].copy_from_slice(date);
        pvd[offset + 16] = 0;
    }
    pvd[881] = 1;

    Ok(pvd)
}

fn build_boot_record() -> Vec<u8> {
    let mut record = vec![0u8; SECTOR];
    record[0] = 0;
    record[1..6].copy_from_slice(b"CD001");
    record[6] = 1;

    let mut system = [0u8; 32];
    system[..23].copy_from_slice(b"EL TORITO SPECIFICATION");
    record[7..39].copy_from_slice(&system);
    let mut identifier = [b' '; 32];
    identifier[..7].copy_from_slice(b"NANO OS");
    record[39..71].copy_from_slice(&identifier);
    write_u32_le(&mut record, 71, BOOT_CATALOG_LBA);
    record
}

fn build_boot_catalog(bios_lba: u32, efi: Option<(u32, u32)>) -> Vec<u8> {
    let mut catalog = vec![0u8; SECTOR];

    // Validation entry.
    catalog[0] = 0x01;
    catalog[1] = 0x00; // x86 platform
    let mut identifier = [b' '; 24];
    identifier[..12].copy_from_slice(b"NANO OS BIOS");
    catalog[4..28].copy_from_slice(&identifier);
    write_u16_le(&mut catalog, 30, 0xAA55);
    let checksum = 0u16.wrapping_sub(sum16(&catalog[0..32]));
    write_u16_le(&mut catalog, 28, checksum);

    // Default (BIOS) entry.
    catalog[32] = 0x88; // bootable
    catalog[33] = 0x00; // no emulation
    write_u16_le(&mut catalog, 34, 0); // load segment (0 -> 0x7C00)
    write_u16_le(&mut catalog, 38, 4); // 4 x 512-byte sectors
    write_u32_le(&mut catalog, 40, bios_lba);

    if let Some((efi_lba, efi_sectors)) = efi {
        // EFI section header.
        catalog[64] = 0x91; // final section header
        catalog[65] = 0xEF; // EFI platform
        write_u16_le(&mut catalog, 66, 1);
        let mut efi_id = [b' '; 28];
        efi_id[..12].copy_from_slice(b"NANO OS UEFI");
        catalog[68..96].copy_from_slice(&efi_id);

        // EFI boot entry.
        catalog[96] = 0x88;
        catalog[97] = 0x00;
        write_u16_le(&mut catalog, 98, 0);
        write_u16_le(&mut catalog, 102, efi_sectors as u16);
        write_u32_le(&mut catalog, 104, efi_lba);
    }

    catalog
}

fn build_path_table(root_lba: u32, big_endian: bool) -> Vec<u8> {
    let mut table = Vec::with_capacity(10);
    table.push(1); // root name length
    table.push(0); // extended attribute length
    if big_endian {
        table.extend_from_slice(&root_lba.to_be_bytes());
        table.extend_from_slice(&1u16.to_be_bytes());
    } else {
        table.extend_from_slice(&root_lba.to_le_bytes());
        table.extend_from_slice(&1u16.to_le_bytes());
    }
    table.push(0); // root name
    table.push(0); // pad to even
    table
}

/// Build the ISO image.
pub fn build(files: &[RootFile], options: &IsoOptions<'_>) -> Result<Vec<u8>, String> {
    if options.bios_boot.is_empty() {
        return Err("BIOS boot image is empty".into());
    }
    if let Some(efi) = options.efi_boot {
        if efi.is_empty() {
            return Err("EFI boot image is empty".into());
        }
    }

    let mut normalized = Vec::with_capacity(files.len());
    for file in files {
        let identifier = iso_identifier(&file.name)?;
        normalized.push((file_identifier(&identifier), file.data.clone()));
    }
    normalized.sort_by(|a, b| a.0.cmp(&b.0));

    // Names 0x00 and 0x01 are reserved for "." and "..".
    let mut records_without_lba = Vec::with_capacity(normalized.len() + 2);
    records_without_lba.push(directory_record(&[0], 0, 0, true));
    records_without_lba.push(directory_record(&[1], 0, 0, true));
    for (name, data) in &normalized {
        records_without_lba.push(directory_record(name, 0, data.len() as u32, false));
    }
    let (_, root_size) = layout_directory(&records_without_lba);

    let bios_lba = FIRST_DATA_LBA;
    let bios_sectors = sectors_for(options.bios_boot.len());
    let mut next_lba = bios_lba + bios_sectors;

    let efi = if let Some(efi) = options.efi_boot {
        let lba = next_lba;
        let sectors = sectors_for(efi.len());
        next_lba += sectors;
        Some((lba, sectors, efi))
    } else {
        None
    };

    let root_lba = next_lba;
    next_lba += sectors_for(root_size as usize);

    let mut file_lbas = Vec::with_capacity(normalized.len());
    for (_, data) in &normalized {
        file_lbas.push(next_lba);
        next_lba += sectors_for(data.len());
    }

    let total_sectors = next_lba + PAD_SECTORS;
    let mut image = vec![0u8; total_sectors as usize * SECTOR];

    // Volume descriptors.
    let path_table_size = 10u32;
    let pvd = build_pvd(
        options.volume_id,
        total_sectors,
        root_lba,
        root_size,
        path_table_size,
    )?;
    image[PVD_LBA as usize * SECTOR..(PVD_LBA as usize + 1) * SECTOR].copy_from_slice(&pvd);
    image[BOOT_RECORD_LBA as usize * SECTOR..(BOOT_RECORD_LBA as usize + 1) * SECTOR]
        .copy_from_slice(&build_boot_record());
    image[TERMINATOR_LBA as usize * SECTOR + 0] = 0xFF;
    image[TERMINATOR_LBA as usize * SECTOR + 1..TERMINATOR_LBA as usize * SECTOR + 6]
        .copy_from_slice(b"CD001");
    image[TERMINATOR_LBA as usize * SECTOR + 6] = 1;

    let path_l = build_path_table(root_lba, false);
    let path_m = build_path_table(root_lba, true);
    image[PATH_TABLE_L_LBA as usize * SECTOR..PATH_TABLE_L_LBA as usize * SECTOR + path_l.len()]
        .copy_from_slice(&path_l);
    image[PATH_TABLE_M_LBA as usize * SECTOR..PATH_TABLE_M_LBA as usize * SECTOR + path_m.len()]
        .copy_from_slice(&path_m);

    // Boot catalog and boot images.
    // The EFI entry counts 512-byte sectors; firmware limits the volume to it.
    let catalog = build_boot_catalog(
        bios_lba,
        efi.map(|(lba, _, boot)| (lba, (boot.len() / 512) as u32)),
    );
    image[BOOT_CATALOG_LBA as usize * SECTOR..(BOOT_CATALOG_LBA as usize + 1) * SECTOR]
        .copy_from_slice(&catalog);

    let mut bios_image = options.bios_boot.to_vec();
    patch_bios_boot_info(&mut bios_image, bios_lba)?;
    let bios_offset = bios_lba as usize * SECTOR;
    image[bios_offset..bios_offset + bios_image.len()].copy_from_slice(&bios_image);

    if let Some((efi_lba, _, efi_image)) = efi {
        let efi_offset = efi_lba as usize * SECTOR;
        image[efi_offset..efi_offset + efi_image.len()].copy_from_slice(efi_image);
    }

    // Root directory records, now with real extents.
    let mut records = Vec::with_capacity(normalized.len() + 2);
    records.push(directory_record(&[0], root_lba, root_size, true));
    records.push(directory_record(&[1], root_lba, root_size, true));
    for ((name, data), lba) in normalized.iter().zip(file_lbas.iter()) {
        records.push(directory_record(name, *lba, data.len() as u32, false));
    }
    let (root_data, actual_root_size) = layout_directory(&records);
    if actual_root_size != root_size {
        return Err("internal error: root directory size changed".into());
    }
    let root_offset = root_lba as usize * SECTOR;
    image[root_offset..root_offset + root_data.len()].copy_from_slice(&root_data);

    // File contents.
    for ((_, data), lba) in normalized.iter().zip(file_lbas.iter()) {
        let offset = *lba as usize * SECTOR;
        image[offset..offset + data.len()].copy_from_slice(data);
    }

    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_endian_u16() {
        assert_eq!(both_u16(0x1234), [0x34, 0x12, 0x12, 0x34]);
    }

    #[test]
    fn both_endian_u32() {
        assert_eq!(
            both_u32(0x1234_5678),
            [0x78, 0x56, 0x34, 0x12, 0x12, 0x34, 0x56, 0x78]
        );
    }

    #[test]
    fn identifier_is_uppercased_and_validated() {
        assert_eq!(iso_identifier("limine.conf").unwrap(), "LIMINE.CONF");
        assert!(iso_identifier("a/b").is_err());
        assert!(iso_identifier("a.b.c").is_err());
    }

    #[test]
    fn validation_checksum_is_zero() {
        let catalog = build_boot_catalog(22, None);
        assert_eq!(sum16(&catalog[0..32]), 0);
    }

    #[test]
    fn records_stay_within_sector() {
        let records = vec![directory_record(&[0], 1, 2048, true); 100];
        let (data, size) = layout_directory(&records);
        assert_eq!(data.len() as u32, size);
        assert_eq!(size % SECTOR as u32, 0);
    }
}
