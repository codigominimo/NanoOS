//! PCI enumeration over an abstract configuration space.
//!
//! The walker knows nothing about how configuration registers are reached:
//! x86 ports, PCIe ECAM on ARM/RISC-V or a test table all implement
//! [`ConfigSpace`].

use crate::manifest::Match;

/// Read access to PCI configuration space.
pub trait ConfigSpace {
    /// Read the aligned 32-bit register at `offset`.  An absent function
    /// reads as all ones.
    fn read(&mut self, bus: u8, device: u8, function: u8, offset: u8) -> u32;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Device {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor: u16,
    pub id: u16,
    pub class: u8,
    pub subclass: u8,
    pub interface: u8,
}

impl Device {
    pub const NONE: Device = Device {
        bus: 0,
        device: 0,
        function: 0,
        vendor: 0,
        id: 0,
        class: 0,
        subclass: 0,
        interface: 0,
    };

    pub fn matches(&self, rule: Match<'_>) -> bool {
        match rule {
            Match::PciClass(class, subclass) => {
                self.class == class && subclass.map_or(true, |value| self.subclass == value)
            }
            Match::PciId(vendor, id) => self.vendor == vendor && self.id == id,
            Match::Platform(_) => false,
        }
    }

    pub fn class_name(&self) -> &'static str {
        match (self.class, self.subclass) {
            (0x01, 0x01) => "IDE controller",
            (0x01, 0x06) => "SATA/AHCI controller",
            (0x01, 0x08) => "NVMe controller",
            (0x01, _) => "storage controller",
            (0x02, _) => "network controller",
            (0x03, _) => "display controller",
            (0x04, _) => "multimedia device",
            (0x06, 0x00) => "host bridge",
            (0x06, 0x01) => "ISA bridge",
            (0x06, 0x04) => "PCI bridge",
            (0x06, _) => "bridge",
            (0x0C, 0x03) => "USB controller",
            (0x0C, 0x05) => "SMBus controller",
            _ => "device",
        }
    }
}

/// Result of a scan: how many devices were stored and whether any did not fit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Scan {
    pub found: usize,
    pub truncated: bool,
}

/// Enumerate every function reachable from bus 0, following PCI bridges.
pub fn scan<C: ConfigSpace>(config: &mut C, out: &mut [Device]) -> Scan {
    let mut result = Scan {
        found: 0,
        truncated: false,
    };
    // One bit per bus: queued buses are scanned once even if bridges are
    // misconfigured into a loop.
    let mut pending = [0u64; 4];
    let mut done = [0u64; 4];
    pending[0] = 1;

    loop {
        let next = (0..256usize)
            .find(|bus| pending[bus / 64] & !done[bus / 64] & (1 << (bus % 64)) != 0);
        let Some(bus) = next else {
            return result;
        };
        done[bus / 64] |= 1 << (bus % 64);
        let bus = bus as u8;

        for device in 0..32u8 {
            if config.read(bus, device, 0, 0) & 0xFFFF == 0xFFFF {
                continue;
            }
            let header = (config.read(bus, device, 0, 0x0C) >> 16) as u8;
            let functions = if header & 0x80 != 0 { 8 } else { 1 };
            for function in 0..functions {
                let identity = config.read(bus, device, function, 0);
                if identity & 0xFFFF == 0xFFFF {
                    continue;
                }
                let class = config.read(bus, device, function, 0x08);
                let found = Device {
                    bus,
                    device,
                    function,
                    vendor: identity as u16,
                    id: (identity >> 16) as u16,
                    class: (class >> 24) as u8,
                    subclass: (class >> 16) as u8,
                    interface: (class >> 8) as u8,
                };
                match out.get_mut(result.found) {
                    Some(slot) => {
                        *slot = found;
                        result.found += 1;
                    }
                    None => result.truncated = true,
                }
                let kind = (config.read(bus, device, function, 0x0C) >> 16) as u8 & 0x7F;
                if found.class == 0x06 && found.subclass == 0x04 && kind == 1 {
                    let secondary = (config.read(bus, device, function, 0x18) >> 8) as usize & 0xFF;
                    pending[secondary / 64] |= 1 << (secondary % 64);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (bus, device, function, vendor:id, class:subclass, header type, secondary bus)
    struct Fake(&'static [(u8, u8, u8, u32, u16, u8, u8)]);

    impl ConfigSpace for Fake {
        fn read(&mut self, bus: u8, device: u8, function: u8, offset: u8) -> u32 {
            let Some(entry) = self
                .0
                .iter()
                .find(|e| e.0 == bus && e.1 == device && e.2 == function)
            else {
                return u32::MAX;
            };
            match offset {
                0x00 => entry.3,
                0x08 => (entry.4 as u32) << 16,
                0x0C => (entry.5 as u32) << 16,
                0x18 => (entry.6 as u32) << 8,
                _ => 0,
            }
        }
    }

    #[test]
    fn walks_functions_and_bridges() {
        let mut fake = Fake(&[
            (0, 0, 0, 0x1237_8086, 0x0600, 0, 0),
            (0, 1, 0, 0x7000_8086, 0x0601, 0x80, 0),
            (0, 1, 1, 0x7010_8086, 0x0101, 0, 0),
            (0, 2, 0, 0x0001_1b36, 0x0604, 1, 3),
            (3, 0, 0, 0x100E_8086, 0x0200, 0, 0),
            // Unreachable: no bridge leads to bus 9.
            (9, 0, 0, 0x0001_1234, 0x0300, 0, 0),
        ]);
        let mut devices = [Device::NONE; 8];
        let scan = scan(&mut fake, &mut devices);
        assert_eq!(scan, Scan { found: 5, truncated: false });
        assert_eq!(devices[2].id, 0x7010);
        assert!(devices[2].matches(Match::PciClass(1, Some(1))));
        assert!(devices[2].matches(Match::PciClass(1, None)));
        assert_eq!(devices[4].bus, 3);
        assert_eq!(devices[4].class_name(), "network controller");
    }

    #[test]
    fn reports_truncation_and_survives_bridge_loops() {
        let mut fake = Fake(&[
            (0, 0, 0, 0x0001_1b36, 0x0604, 1, 0),
            (0, 1, 0, 0x100E_8086, 0x0200, 0, 0),
        ]);
        let mut devices = [Device::NONE; 1];
        assert_eq!(
            scan(&mut fake, &mut devices),
            Scan { found: 1, truncated: true }
        );
    }
}
