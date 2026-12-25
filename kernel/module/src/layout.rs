//! On-disk layout of an installed system and the saved module selection.
//!
//! An installed disk has an MBR with two partitions: a UEFI system partition
//! holding the boot loader and kernel, and a Nano data partition holding the
//! snapshot store followed by one sector with the selected modules.

pub const SECTOR: usize = 512;

pub const ESP_START: u32 = 2048;
pub const ESP_SECTORS: u32 = 16 * 1024;
pub const DATA_START: u32 = ESP_START + ESP_SECTORS;
pub const DATA_SECTORS: u32 = PACKAGE_OFFSET + PACKAGE_SLOTS * PACKAGE_SECTORS;
/// Data partition sizes written by earlier installers: without a module area
/// and without package slots.
const OLD_DATA_SECTORS: [u32; 2] = [2600, 3112];
/// Where the loadable module is kept, relative to the data partition.
pub const MODULE_OFFSET: u32 = 2600;
pub const MODULE_SECTORS: u32 = 512;
/// Slots for local packages, after the module.
pub const PACKAGE_OFFSET: u32 = MODULE_OFFSET + MODULE_SECTORS;
pub const PACKAGE_SLOTS: u32 = 4;
pub const PACKAGE_SECTORS: u32 = 64;
/// Smallest disk the installer accepts.
pub const MIN_DISK_SECTORS: u32 = DATA_START + DATA_SECTORS;
/// Sector of the saved selection, relative to the data partition.  It follows
/// the snapshot store, which uses the sectors before it.
pub const CONFIG_OFFSET: u32 = 2592;

const ESP_TYPE: u8 = 0xEF;
const DATA_TYPE: u8 = 0x7F;
const TABLE: usize = 446;

const CONFIG_MAGIC: &[u8; 8] = b"NANOCFG1";
const CONFIG_TEXT: usize = 10;
const CONFIG_CHECK: usize = SECTOR - 4;
pub const CONFIG_MAX: usize = CONFIG_CHECK - CONFIG_TEXT;

fn entry(out: &mut [u8], kind: u8, start: u32, sectors: u32) {
    out[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    out[4] = kind;
    out[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    out[8..12].copy_from_slice(&start.to_le_bytes());
    out[12..16].copy_from_slice(&sectors.to_le_bytes());
}

/// The partition table of an installed disk.
pub fn mbr() -> [u8; SECTOR] {
    table(DATA_SECTORS)
}

fn table(data_sectors: u32) -> [u8; SECTOR] {
    let mut sector = [0; SECTOR];
    entry(&mut sector[TABLE..TABLE + 16], ESP_TYPE, ESP_START, ESP_SECTORS);
    entry(&mut sector[TABLE + 16..TABLE + 32], DATA_TYPE, DATA_START, data_sectors);
    sector[510] = 0x55;
    sector[511] = 0xAA;
    sector
}

/// Whether `sector` is a partition table written by an installer.  Other disks
/// are never treated as installed.
pub fn is_installed(sector: &[u8; SECTOR]) -> bool {
    [DATA_SECTORS]
        .iter()
        .chain(&OLD_DATA_SECTORS)
        .any(|&sectors| sector[TABLE..] == table(sectors)[TABLE..])
}

fn checksum(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811C_9DC5, |hash, &byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

/// Encode a comma-separated module list.  `None` if it does not fit.
pub fn encode_config(modules: &str) -> Option<[u8; SECTOR]> {
    if modules.len() > CONFIG_MAX {
        return None;
    }
    let mut sector = [0; SECTOR];
    sector[..8].copy_from_slice(CONFIG_MAGIC);
    sector[8..10].copy_from_slice(&(modules.len() as u16).to_le_bytes());
    sector[CONFIG_TEXT..CONFIG_TEXT + modules.len()].copy_from_slice(modules.as_bytes());
    let check = checksum(&sector[..CONFIG_CHECK]);
    sector[CONFIG_CHECK..].copy_from_slice(&check.to_le_bytes());
    Some(sector)
}

/// The saved module list, or `None` if the sector is not a valid selection.
pub fn decode_config(sector: &[u8; SECTOR]) -> Option<&str> {
    let check = checksum(&sector[..CONFIG_CHECK]);
    if &sector[..8] != CONFIG_MAGIC || sector[CONFIG_CHECK..] != check.to_le_bytes() {
        return None;
    }
    let length = usize::from(u16::from_le_bytes([sector[8], sector[9]]));
    if length > CONFIG_MAX {
        return None;
    }
    core::str::from_utf8(&sector[CONFIG_TEXT..CONFIG_TEXT + length]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_partition_table_counts_as_installed() {
        assert!(is_installed(&mbr()));
        for sectors in OLD_DATA_SECTORS {
            assert!(is_installed(&table(sectors)));
        }
        assert!(!is_installed(&[0; SECTOR]));
        let mut other = mbr();
        other[TABLE + 4] = 0x83;
        assert!(!is_installed(&other));
    }

    #[test]
    fn config_round_trips_and_rejects_damage() {
        for text in ["", "desktop", "desktop,core.store"] {
            assert_eq!(decode_config(&encode_config(text).unwrap()), Some(text));
        }
        let mut damaged = encode_config("desktop").unwrap();
        damaged[CONFIG_TEXT] ^= 1;
        assert_eq!(decode_config(&damaged), None);
        assert_eq!(decode_config(&[0; SECTOR]), None);
    }
}
