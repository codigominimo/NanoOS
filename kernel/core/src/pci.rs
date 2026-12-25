//! PCI configuration access through the x86 `0xCF8`/`0xCFC` ports
//! (configuration mechanism #1).  Enumeration itself is portable and lives in
//! [`nano_module::pci`].

use nano_module::pci::ConfigSpace;

use crate::port::{inl, outl};

const ADDRESS: u16 = 0xCF8;
const DATA: u16 = 0xCFC;

pub struct PortConfig;

impl ConfigSpace for PortConfig {
    fn read(&mut self, bus: u8, device: u8, function: u8, offset: u8) -> u32 {
        let address = 0x8000_0000
            | (bus as u32) << 16
            | (device as u32) << 11
            | (function as u32) << 8
            | (offset & 0xFC) as u32;
        // Only the boot path scans, before any other task exists, so the
        // address/data pair cannot be interleaved.
        unsafe {
            outl(ADDRESS, address);
            inl(DATA)
        }
    }
}
