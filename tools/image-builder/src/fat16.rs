//! Minimal FAT16 image writer used for the UEFI El Torito boot image.
//!
//! The UEFI firmware needs a FAT volume containing `EFI/BOOT/BOOTX64.EFI` and
//! the Limine configuration.  This writer creates a deterministic 8 MiB FAT16
//! image with 1 KiB clusters and VFAT long names for `limine.conf`.

const SECTOR_SIZE: usize = 512;
/// Size of the normal image; also the installed system partition (8 MiB).
pub const DEFAULT_SECTORS: usize = 16 * 1024;
const SECTORS_PER_CLUSTER: usize = 2; // 1 KiB clusters
const RESERVED_SECTORS: usize = 1;
const NUM_FATS: usize = 2;
const ROOT_ENTRIES: usize = 512;
const ROOT_DIR_SECTORS: usize = ROOT_ENTRIES * 32 / SECTOR_SIZE;
const CLUSTER_SIZE: usize = SECTORS_PER_CLUSTER * SECTOR_SIZE;

pub struct FatInputFile {
    pub path: String,
    pub data: Vec<u8>,
}

struct Node {
    name: String,
    short: [u8; 11],
    long: Option<String>,
    is_dir: bool,
    data: Vec<u8>,
    children: Vec<Node>,
    first_cluster: u16,
}

impl Node {
    fn directory(name: &str) -> Self {
        Self {
            name: name.to_string(),
            short: [b' '; 11],
            long: None,
            is_dir: true,
            data: Vec::new(),
            children: Vec::new(),
            first_cluster: 0,
        }
    }

    fn file(name: &str, data: Vec<u8>) -> Self {
        Self {
            name: name.to_string(),
            short: [b' '; 11],
            long: None,
            is_dir: false,
            data,
            children: Vec::new(),
            first_cluster: 0,
        }
    }
}

fn round_up(value: usize, alignment: usize) -> usize {
    (value + alignment - 1) / alignment * alignment
}

fn split_path(path: &str) -> Result<Vec<&str>, String> {
    let components: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|component| !component.is_empty() && *component != ".")
        .collect();
    if components.is_empty() {
        return Err(format!("empty FAT path '{}'", path));
    }
    Ok(components)
}

fn insert_path(root: &mut Node, path: &str, data: Vec<u8>) -> Result<(), String> {
    let components = split_path(path)?;
    let mut current = root;
    for (index, component) in components.iter().enumerate() {
        let last = index + 1 == components.len();
        if last {
            if current.children.iter().any(|child| child.name.eq_ignore_ascii_case(component)) {
                return Err(format!("duplicate FAT path '{}'", path));
            }
            current.children.push(Node::file(component, data));
            return Ok(());
        }

        let position = current
            .children
            .iter()
            .position(|child| child.name.eq_ignore_ascii_case(component));
        let child_index = match position {
            Some(index) => {
                if !current.children[index].is_dir {
                    return Err(format!("'{}' is a file but '{}' needs a directory", component, path));
                }
                index
            }
            None => {
                current.children.push(Node::directory(component));
                current.children.len() - 1
            }
        };
        current = &mut current.children[child_index];
    }
    Ok(())
}

fn valid_short_character(byte: u8) -> bool {
    matches!(
        byte,
        b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'~' | b'!' | b'#' | b'%' | b'&' | b'\'' | b'('
            | b')' | b'@' | b'^' | b'`' | b'{' | b'}' | b'.'
    )
}

fn format_short(short: &[u8; 11]) -> String {
    let base = core::str::from_utf8(&short[0..8]).unwrap_or("").trim_end();
    let ext = core::str::from_utf8(&short[8..11]).unwrap_or("").trim_end();
    if ext.is_empty() {
        base.to_string()
    } else {
        format!("{}.{}", base, ext)
    }
}

fn make_short_name(
    name: &str,
    is_dir: bool,
    used: &mut Vec<[u8; 11]>,
) -> Result<([u8; 11], Option<String>), String> {
    let upper = name.to_ascii_uppercase();
    let (raw_base, raw_ext) = if is_dir {
        (upper.as_str(), "")
    } else if let Some(dot) = upper.rfind('.') {
        (&upper[..dot], &upper[dot + 1..])
    } else {
        (upper.as_str(), "")
    };

    let mut base: Vec<u8> = raw_base
        .bytes()
        .map(|byte| if valid_short_character(byte) && byte != b'.' { byte } else { b'_' })
        .take(8)
        .collect();
    if base.is_empty() {
        base.push(b'F');
    }
    let ext: Vec<u8> = raw_ext
        .bytes()
        .map(|byte| if valid_short_character(byte) && byte != b'.' { byte } else { b'_' })
        .take(3)
        .collect();

    let mut counter = 0u32;
    loop {
        let mut candidate = [b' '; 11];
        if counter == 0 {
            candidate[..base.len()].copy_from_slice(&base);
        } else {
            let suffix = format!("~{}", counter);
            let keep = 8usize.saturating_sub(suffix.len());
            candidate[..keep].copy_from_slice(&base[..keep.min(base.len())]);
            candidate[keep..keep + suffix.len()].copy_from_slice(suffix.as_bytes());
        }
        candidate[8..8 + ext.len()].copy_from_slice(&ext);

        if !used.iter().any(|existing| existing == &candidate) {
            let displayed = format_short(&candidate);
            let needs_long = !displayed.eq_ignore_ascii_case(name);

            // If a long name is required, prefer a visible ~1 suffix rather
            // than silently truncating the short name.  This is the same
            // convention used by Windows and avoids any ambiguity if a reader
            // ignores the LFN entry.
            if needs_long && counter == 0 {
                counter = 1;
                continue;
            }

            used.push(candidate);
            let long = if needs_long {
                Some(name.to_string())
            } else {
                None
            };
            return Ok((candidate, long));
        }

        counter += 1;
        if counter > 999 {
            return Err(format!("could not generate a unique 8.3 name for '{}'", name));
        }
    }
}

fn assign_names(node: &mut Node) -> Result<(), String> {
    let mut used = Vec::new();
    for child in &mut node.children {
        let (short, long) = make_short_name(&child.name, child.is_dir, &mut used)?;
        child.short = short;
        child.long = long;
    }
    node.children.sort_by(|a, b| a.short.cmp(&b.short));
    for child in &mut node.children {
        if child.is_dir {
            assign_names(child)?;
        }
    }
    Ok(())
}

fn lfn_entry_count(long: &Option<String>) -> usize {
    match long {
        Some(name) => name.encode_utf16().count().div_ceil(13),
        None => 0,
    }
}

fn directory_entry_count(node: &Node) -> usize {
    let mut entries = if node.first_cluster == 0 && node.name.is_empty() {
        0 // root: no "." and ".."
    } else {
        2
    };
    for child in &node.children {
        entries += 1 + lfn_entry_count(&child.long);
    }
    entries
}

fn fat_date() -> u16 {
    // 2026-01-01
    ((2026u16 - 1980) << 9) | (1 << 5) | 1
}

fn short_entry(short: &[u8; 11], attr: u8, first_cluster: u16, size: u32) -> [u8; 32] {
    let mut entry = [0u8; 32];
    entry[0..11].copy_from_slice(short);
    entry[11] = attr;
    entry[12] = 0;
    entry[13] = 0;
    entry[14..16].copy_from_slice(&0u16.to_le_bytes());
    entry[16..18].copy_from_slice(&fat_date().to_le_bytes());
    entry[18..20].copy_from_slice(&fat_date().to_le_bytes());
    entry[20..22].copy_from_slice(&0u16.to_le_bytes());
    entry[22..24].copy_from_slice(&0u16.to_le_bytes());
    entry[24..26].copy_from_slice(&fat_date().to_le_bytes());
    entry[26..28].copy_from_slice(&first_cluster.to_le_bytes());
    entry[28..32].copy_from_slice(&size.to_le_bytes());
    entry
}

fn lfn_checksum(short: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for &byte in short {
        sum = sum.rotate_right(1).wrapping_add(byte);
    }
    sum
}

fn lfn_entries(name: &str, short: &[u8; 11]) -> Vec<[u8; 32]> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let count = units.len().div_ceil(13);
    let checksum = lfn_checksum(short);
    let mut entries = Vec::with_capacity(count);

    for sequence in (1..=count).rev() {
        let mut entry = [0u8; 32];
        entry[0] = sequence as u8 | if sequence == count { 0x40 } else { 0 };
        entry[11] = 0x0F;
        entry[12] = 0;
        entry[13] = checksum;

        for index in 0..13 {
            let source = (sequence - 1) * 13 + index;
            let value = if source < units.len() {
                units[source]
            } else if sequence < count {
                0xFFFF
            } else {
                0x0000
            };
            let offset = match index {
                0..=4 => 1 + index * 2,
                5..=10 => 14 + (index - 5) * 2,
                11..=12 => 28 + (index - 11) * 2,
                _ => unreachable!(),
            };
            entry[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }
        entries.push(entry);
    }
    entries
}

struct FatImage {
    image: Vec<u8>,
    fat: Vec<u16>,
    next_cluster: u16,
    data_start_sector: usize,
    sectors_per_fat: usize,
    cluster_count: usize,
    total_sectors: usize,
}

impl FatImage {
    fn new(total_sectors: usize) -> Self {
        let estimated_clusters =
            (total_sectors - RESERVED_SECTORS - ROOT_DIR_SECTORS) / SECTORS_PER_CLUSTER;
        let fat_bytes = (estimated_clusters + 2) * 2;
        let sectors_per_fat = fat_bytes.div_ceil(SECTOR_SIZE);
        let data_start_sector = RESERVED_SECTORS + NUM_FATS * sectors_per_fat + ROOT_DIR_SECTORS;
        let cluster_count = (total_sectors - data_start_sector) / SECTORS_PER_CLUSTER;
        let mut fat = vec![0u16; cluster_count + 2];
        fat[0] = 0xFFF8;
        fat[1] = 0xFFFF;

        Self {
            image: vec![0u8; total_sectors * SECTOR_SIZE],
            total_sectors,
            fat,
            next_cluster: 2,
            data_start_sector,
            sectors_per_fat,
            cluster_count,
        }
    }

    fn allocate(&mut self, count: usize) -> Result<u16, String> {
        if count == 0 {
            return Ok(0);
        }
        let start = self.next_cluster as usize;
        let end = start + count;
        if end > self.cluster_count + 2 {
            return Err("FAT16 image is full".into());
        }
        for index in start..end {
            self.fat[index] = if index + 1 < end {
                (index + 1) as u16
            } else {
                0xFFFF
            };
        }
        self.next_cluster = end as u16;
        Ok(start as u16)
    }

    fn cluster_offset(&self, cluster: u16) -> usize {
        (self.data_start_sector + (cluster as usize - 2) * SECTORS_PER_CLUSTER) * SECTOR_SIZE
    }

    fn write_clusters(&mut self, start: u16, data: &[u8]) {
        if start == 0 {
            return;
        }
        let mut cluster = start;
        let mut written = 0usize;
        while written < data.len() {
            let offset = self.cluster_offset(cluster);
            let count = (data.len() - written).min(CLUSTER_SIZE);
            self.image[offset..offset + count].copy_from_slice(&data[written..written + count]);
            written += count;
            cluster = self.fat[cluster as usize];
        }
    }

    fn write_boot_sector(&mut self, volume_label: &str) {
        let total_sectors = self.total_sectors as u16;
        let sector = &mut self.image[0..SECTOR_SIZE];
        sector[0] = 0xEB;
        sector[1] = 0x3C;
        sector[2] = 0x90;
        sector[3..11].copy_from_slice(b"NANO OS ");
        sector[11..13].copy_from_slice(&(SECTOR_SIZE as u16).to_le_bytes());
        sector[13] = SECTORS_PER_CLUSTER as u8;
        sector[14..16].copy_from_slice(&(RESERVED_SECTORS as u16).to_le_bytes());
        sector[16] = NUM_FATS as u8;
        sector[17..19].copy_from_slice(&(ROOT_ENTRIES as u16).to_le_bytes());
        sector[19..21].copy_from_slice(&total_sectors.to_le_bytes());
        sector[21] = 0xF8;
        sector[22..24].copy_from_slice(&(self.sectors_per_fat as u16).to_le_bytes());
        sector[24..26].copy_from_slice(&32u16.to_le_bytes());
        sector[26..28].copy_from_slice(&64u16.to_le_bytes());
        sector[28..32].copy_from_slice(&0u32.to_le_bytes());
        sector[32..36].copy_from_slice(&0u32.to_le_bytes());
        sector[36] = 0x80;
        sector[37] = 0;
        sector[38] = 0x29;
        sector[39..43].copy_from_slice(&0x4E41_4E4Fu32.to_le_bytes());
        let mut label = [b' '; 11];
        let upper = volume_label.to_ascii_uppercase();
        let bytes = upper.as_bytes();
        let count = bytes.len().min(11);
        label[..count].copy_from_slice(&bytes[..count]);
        sector[43..54].copy_from_slice(&label);
        sector[54..62].copy_from_slice(b"FAT16   ");
        sector[510] = 0x55;
        sector[511] = 0xAA;
    }

    fn write_fat(&mut self) {
        let fat_bytes: Vec<u8> = self
            .fat
            .iter()
            .flat_map(|entry| entry.to_le_bytes())
            .collect();
        let fat_byte_len = self.sectors_per_fat * SECTOR_SIZE;
        for copy in 0..NUM_FATS {
            let offset = (RESERVED_SECTORS + copy * self.sectors_per_fat) * SECTOR_SIZE;
            let count = fat_bytes.len().min(fat_byte_len);
            self.image[offset..offset + count].copy_from_slice(&fat_bytes[..count]);
        }
    }

    fn root_offset(&self) -> usize {
        (RESERVED_SECTORS + NUM_FATS * self.sectors_per_fat) * SECTOR_SIZE
    }
}

fn write_directory_data(image: &mut FatImage, node: &mut Node, parent_cluster: u16, is_root: bool) -> Result<(), String> {
    let mut data = Vec::new();

    if is_root {
        let mut label = [b' '; 11];
        label[..7].copy_from_slice(b"NANO_OS");
        data.extend_from_slice(&short_entry(&label, 0x08, 0, 0));
    } else {
        let dot = short_entry(b".          ", 0x10, node.first_cluster, 0);
        let dotdot = short_entry(b"..         ", 0x10, parent_cluster, 0);
        data.extend_from_slice(&dot);
        data.extend_from_slice(&dotdot);
    }

    for child in &node.children {
        if let Some(long) = &child.long {
            for entry in lfn_entries(long, &child.short) {
                data.extend_from_slice(&entry);
            }
        }
        let attr = if child.is_dir { 0x10 } else { 0x20 };
        let entry = short_entry(
            &child.short,
            attr,
            child.first_cluster,
            if child.is_dir { 0 } else { child.data.len() as u32 },
        );
        data.extend_from_slice(&entry);
    }

    let padded = round_up(data.len(), CLUSTER_SIZE);
    data.resize(padded, 0);

    if is_root {
        let root_offset = image.root_offset();
        let capacity = ROOT_DIR_SECTORS * SECTOR_SIZE;
        if data.len() > capacity {
            return Err("root directory has too many entries for the FAT16 root area".into());
        }
        image.image[root_offset..root_offset + data.len()].copy_from_slice(&data);
    } else {
        image.write_clusters(node.first_cluster, &data);
    }
    Ok(())
}

fn allocate_tree(image: &mut FatImage, node: &mut Node, parent_cluster: u16, is_root: bool) -> Result<(), String> {
    if node.is_dir {
        let entries = directory_entry_count(node);
        let data_size = round_up(entries * 32, CLUSTER_SIZE);
        if is_root {
            node.first_cluster = 0;
        } else {
            let clusters = data_size.div_ceil(CLUSTER_SIZE);
            node.first_cluster = image.allocate(clusters)?;
        }

        for child in &mut node.children {
            allocate_tree(image, child, node.first_cluster, false)?;
        }
        write_directory_data(image, node, parent_cluster, is_root)?;
    } else {
        let clusters = node.data.len().div_ceil(CLUSTER_SIZE);
        node.first_cluster = image.allocate(clusters)?;
        let data = node.data.clone();
        image.write_clusters(node.first_cluster, &data);
    }
    Ok(())
}

/// Build the FAT16 image from a flat list of paths (for example
/// `EFI/BOOT/BOOTX64.EFI`).
pub fn build(
    files: &[FatInputFile],
    volume_label: &str,
    total_sectors: usize,
) -> Result<Vec<u8>, String> {
    let mut root = Node::directory("");
    for file in files {
        insert_path(&mut root, &file.path, file.data.clone())?;
    }
    assign_names(&mut root)?;

    // Keeps the cluster count inside the FAT16 range.
    if !(DEFAULT_SECTORS..=usize::from(u16::MAX)).contains(&total_sectors) {
        return Err(format!("unsupported FAT16 size: {} sectors", total_sectors));
    }
    let mut image = FatImage::new(total_sectors);
    image.write_boot_sector(volume_label);
    allocate_tree(&mut image, &mut root, 0, true)?;
    image.write_fat();
    Ok(image.image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_name_is_83() {
        let mut used = Vec::new();
        let (short, long) = make_short_name("NANOKM.ELF", false, &mut used).unwrap();
        assert_eq!(&short[..8], b"NANOKM  ");
        assert_eq!(&short[8..], b"ELF");
        assert!(long.is_none());
    }

    #[test]
    fn long_config_name_gets_lfn() {
        let mut used = Vec::new();
        let (short, long) = make_short_name("limine.conf", false, &mut used).unwrap();
        assert_eq!(&short[..8], b"LIMINE~1");
        assert_eq!(&short[8..], b"CON");
        assert_eq!(long.as_deref(), Some("limine.conf"));
    }

    #[test]
    fn lfn_checksum_matches_reference_algorithm() {
        let short = *b"LIMINE~1CON";
        // Independent reference implementation.
        let mut expected = 0u8;
        for byte in short {
            expected = (expected >> 1)
                .wrapping_add((expected & 1) << 7)
                .wrapping_add(byte);
        }
        assert_eq!(lfn_checksum(&short), expected);
    }

    #[test]
    fn builds_a_fat_image_with_efi_files() {
        let files = vec![
            FatInputFile {
                path: "EFI/BOOT/BOOTX64.EFI".into(),
                data: vec![0x4D, 0x5A, 0x90],
            },
            FatInputFile {
                path: "LIMINE.CONF".into(),
                data: b"timeout: 0\n".to_vec(),
            },
            FatInputFile {
                path: "NANOKM.ELF".into(),
                data: vec![0x7F, b'E', b'L', b'F'],
            },
        ];
        let image = build(&files, "NANO_OS", DEFAULT_SECTORS).unwrap();
        assert_eq!(image.len(), DEFAULT_SECTORS * SECTOR_SIZE);
        assert_eq!(&image[510..512], &[0x55, 0xAA]);
        assert_eq!(&image[54..62], b"FAT16   ");
    }
}
