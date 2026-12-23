//! Memory-map reporting helpers shared by both boot protocols.

use core::fmt;

use crate::println;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RegionKind {
    Usable,
    Reserved,
    AcpiReclaimable,
    AcpiNvs,
    BadMemory,
    BootloaderReclaimable,
    Executable,
    Framebuffer,
    ReservedMapped,
    Unknown,
}

impl RegionKind {
    /// Multiboot2 memory-map entry types.
    pub fn from_multiboot(value: u32) -> Self {
        match value {
            1 => Self::Usable,
            2 => Self::Reserved,
            3 => Self::AcpiReclaimable,
            4 => Self::AcpiNvs,
            5 => Self::BadMemory,
            _ => Self::Unknown,
        }
    }

    /// Limine memory-map entry types.
    pub fn from_limine(value: u64) -> Self {
        match value {
            0 => Self::Usable,
            1 => Self::Reserved,
            2 => Self::AcpiReclaimable,
            3 => Self::AcpiNvs,
            4 => Self::BadMemory,
            5 => Self::BootloaderReclaimable,
            6 => Self::Executable,
            7 => Self::Framebuffer,
            8 => Self::ReservedMapped,
            _ => Self::Unknown,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Usable => "usable",
            Self::Reserved => "reserved",
            Self::AcpiReclaimable => "ACPI reclaimable",
            Self::AcpiNvs => "ACPI NVS",
            Self::BadMemory => "bad memory",
            Self::BootloaderReclaimable => "bootloader reclaimable",
            Self::Executable => "kernel/modules",
            Self::Framebuffer => "framebuffer",
            Self::ReservedMapped => "reserved (mapped)",
            Self::Unknown => "unknown",
        }
    }
}

/// A `Display` wrapper that formats a byte count using binary units without
/// floating point (the bare-metal targets are soft-float).
pub struct ByteSize(pub u64);

impl fmt::Display for ByteSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = self.0;
        if bytes >= 1 << 30 {
            let unit = 1u64 << 30;
            let whole = bytes / unit;
            let tenths = (bytes % unit) * 10 / unit;
            write!(f, "{}.{} GiB", whole, tenths)
        } else if bytes >= 1 << 20 {
            let unit = 1u64 << 20;
            let whole = bytes / unit;
            let tenths = (bytes % unit) * 10 / unit;
            write!(f, "{}.{} MiB", whole, tenths)
        } else if bytes >= 1 << 10 {
            let unit = 1u64 << 10;
            let whole = bytes / unit;
            let tenths = (bytes % unit) * 10 / unit;
            write!(f, "{}.{} KiB", whole, tenths)
        } else {
            write!(f, "{} B", bytes)
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct MemoryStats {
    pub usable: u64,
    pub reserved: u64,
    pub other: u64,
    pub regions: u32,
}

impl MemoryStats {
    pub const fn new() -> Self {
        Self {
            usable: 0,
            reserved: 0,
            other: 0,
            regions: 0,
        }
    }

    pub fn add(&mut self, kind: RegionKind, length: u64) {
        self.regions += 1;
        match kind {
            RegionKind::Usable => self.usable = self.usable.saturating_add(length),
            RegionKind::Reserved | RegionKind::BadMemory => {
                self.reserved = self.reserved.saturating_add(length)
            }
            _ => self.other = self.other.saturating_add(length),
        }
    }

    pub fn total(&self) -> u64 {
        self.usable
            .saturating_add(self.reserved)
            .saturating_add(self.other)
    }
}

pub fn print_header() {
    println!("  Idx  Base                Length              Type                Size");
    println!("  ---  ------------------  ------------------  ------------------  --------");
}

pub fn print_entry(index: u32, base: u64, length: u64, kind: RegionKind) {
    println!(
        "  {:>3}  {:#018x}  {:#018x}  {:<18} {}",
        index,
        base,
        length,
        kind.name(),
        ByteSize(length)
    );
}

pub fn print_stats(stats: &MemoryStats) {
    println!("  Regions     : {}", stats.regions);
    println!("  Usable      : {} ({})", stats.usable, ByteSize(stats.usable));
    println!(
        "  Reserved    : {} ({})",
        stats.reserved,
        ByteSize(stats.reserved)
    );
    println!("  Other       : {} ({})", stats.other, ByteSize(stats.other));
    println!(
        "  Total       : {} ({})",
        stats.total(),
        ByteSize(stats.total())
    );
}
