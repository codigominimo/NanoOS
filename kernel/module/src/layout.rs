//! On-disk layout of an installed system and the saved module selection.
//!
//! An installed disk has an MBR with a UEFI system partition holding the boot
//! loader and kernel, and a Nano data partition holding the snapshot store, the
//! saved selection, packages and each system's loadable module.  There is room
//! for two systems (slots A and B): an update writes the inactive one and then
//! the partition table, so a single sector decides which system boots.

pub const SECTOR: usize = 512;

pub const ESP_START: u32 = 2048;
pub const ESP_SECTORS: u32 = 16 * 1024;
pub const DATA_START: u32 = ESP_START + ESP_SECTORS;
/// Sector of the saved selection, relative to the data partition.  It follows
/// the snapshot store, which uses the sectors before it.
pub const CONFIG_OFFSET: u32 = 2592;
/// Where the loadable module of slot A is kept, relative to the data partition.
pub const MODULE_OFFSET: u32 = 2600;
pub const MODULE_SECTORS: u32 = 512;
/// Slots for local packages, after the module.
pub const PACKAGE_OFFSET: u32 = MODULE_OFFSET + MODULE_SECTORS;
pub const PACKAGE_SLOTS: u32 = 4;
pub const PACKAGE_SECTORS: u32 = 64;
const PACKAGE_END: u32 = PACKAGE_OFFSET + PACKAGE_SLOTS * PACKAGE_SECTORS;
pub const DATA_SECTORS: u32 = PACKAGE_END + MODULE_SECTORS;
/// Data partition sizes written by installers without a second slot.
const OLD_DATA_SECTORS: [u32; 3] = [2600, 3112, 3368];
/// System partition of slot B, on a 1 MiB boundary past the data.
pub const SLOT_B_START: u32 = 24576;
/// Smallest disk the installer accepts.
pub const MIN_DISK_SECTORS: u32 = SLOT_B_START + ESP_SECTORS;

const ESP_TYPE: u8 = 0xEF;
const DATA_TYPE: u8 = 0x7F;
/// The kept system: not a type the firmware boots by preference.
const PREVIOUS_TYPE: u8 = 0xDA;
const TABLE: usize = 446;

/// One of the two places a system can be installed in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Slot::A => "A",
            Slot::B => "B",
        }
    }

    /// First sector of the system partition.
    pub fn esp_start(self) -> u32 {
        match self {
            Slot::A => ESP_START,
            Slot::B => SLOT_B_START,
        }
    }

    /// Module area, relative to the data partition.
    pub fn module_offset(self) -> u32 {
        match self {
            Slot::A => MODULE_OFFSET,
            Slot::B => PACKAGE_END,
        }
    }
}

/// What a partition table written by an installer says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Table {
    pub active: Slot,
    /// Whether the other slot holds a complete system to go back to.
    pub previous: bool,
    pub data_sectors: u32,
}

impl Table {
    pub fn has_package_slots(&self) -> bool {
        self.data_sectors >= PACKAGE_END
    }

    /// Whether the system that wrote this table knows about two slots.
    pub fn has_slots(&self) -> bool {
        self.data_sectors == DATA_SECTORS
    }

    pub fn encode(&self) -> [u8; SECTOR] {
        let mut sector = [0; SECTOR];
        // Firmware takes the first system partition, so the active one leads.
        entry(&mut sector[TABLE..TABLE + 16], ESP_TYPE, self.active.esp_start(), ESP_SECTORS);
        entry(&mut sector[TABLE + 16..TABLE + 32], DATA_TYPE, DATA_START, self.data_sectors);
        if self.previous {
            let other = self.active.other().esp_start();
            entry(&mut sector[TABLE + 32..TABLE + 48], PREVIOUS_TYPE, other, ESP_SECTORS);
        }
        sector[510] = 0x55;
        sector[511] = 0xAA;
        sector
    }
}

fn entry(out: &mut [u8], kind: u8, start: u32, sectors: u32) {
    out[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    out[4] = kind;
    out[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    out[8..12].copy_from_slice(&start.to_le_bytes());
    out[12..16].copy_from_slice(&sectors.to_le_bytes());
}

/// Read a partition table.  `None` unless it is exactly one an installer
/// writes: other disks are never treated as installed.
pub fn parse_table(sector: &[u8; SECTOR]) -> Option<Table> {
    let sizes = [DATA_SECTORS].into_iter().chain(OLD_DATA_SECTORS);
    for data_sectors in sizes {
        for active in [Slot::A, Slot::B] {
            for previous in [false, true] {
                let table = Table {
                    active,
                    previous,
                    data_sectors,
                };
                // Older installers only knew slot A.
                if !table.has_slots() && (active == Slot::B || previous) {
                    continue;
                }
                if sector[TABLE..] == table.encode()[TABLE..] {
                    return Some(table);
                }
            }
        }
    }
    None
}

pub fn is_installed(sector: &[u8; SECTOR]) -> bool {
    parse_table(sector).is_some()
}

const CONFIG_MAGIC: &[u8; 8] = b"NANOCFG1";
const CONFIG_TEXT: usize = 10;
const CONFIG_CHECK: usize = SECTOR - 4;
pub const CONFIG_MAX: usize = CONFIG_CHECK - CONFIG_TEXT;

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
        for active in [Slot::A, Slot::B] {
            for previous in [false, true] {
                let table = Table {
                    active,
                    previous,
                    data_sectors: DATA_SECTORS,
                };
                assert_eq!(parse_table(&table.encode()), Some(table));
            }
        }
        for data_sectors in OLD_DATA_SECTORS {
            let old = Table {
                active: Slot::A,
                previous: false,
                data_sectors,
            };
            assert_eq!(parse_table(&old.encode()), Some(old));
            let impossible = Table { active: Slot::B, ..old };
            assert!(!is_installed(&impossible.encode()));
        }
        assert!(!is_installed(&[0; SECTOR]));
        let mut other = Table {
            active: Slot::A,
            previous: false,
            data_sectors: DATA_SECTORS,
        }
        .encode();
        other[TABLE + 4] = 0x83;
        assert!(!is_installed(&other));
    }

    #[test]
    fn the_areas_of_both_slots_do_not_overlap() {
        assert!(CONFIG_OFFSET < Slot::A.module_offset());
        assert!(Slot::A.module_offset() + MODULE_SECTORS <= PACKAGE_OFFSET);
        assert!(Slot::B.module_offset() + MODULE_SECTORS <= DATA_SECTORS);
        assert!(DATA_START + DATA_SECTORS <= SLOT_B_START);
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
