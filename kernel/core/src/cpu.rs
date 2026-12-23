//! CPU identification through CPUID.
//!
//! CPUID is architectural on every i686 and x86-64 processor, which is the
//! minimum supported class for Nano OS.

use crate::{print, println};

#[cfg(target_arch = "x86")]
use core::arch::x86::__cpuid_count;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::__cpuid_count;

#[inline]
fn cpuid(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
    let result = __cpuid_count(leaf, subleaf);
    (result.eax, result.ebx, result.ecx, result.edx)
}

fn store_u32_le(buffer: &mut [u8], offset: usize, value: u32) {
    let bytes = value.to_le_bytes();
    buffer[offset..offset + 4].copy_from_slice(&bytes);
}

fn trim_ascii(bytes: &[u8]) -> &str {
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == b' ' || bytes[end - 1] == 0) {
        end -= 1;
    }
    core::str::from_utf8(&bytes[..end]).unwrap_or("<invalid>")
}

fn vendor_string() -> [u8; 12] {
    let (_, ebx, ecx, edx) = cpuid(0, 0);
    let mut vendor = [0u8; 12];
    store_u32_le(&mut vendor, 0, ebx);
    store_u32_le(&mut vendor, 4, edx);
    store_u32_le(&mut vendor, 8, ecx);
    vendor
}

fn brand_string() -> Option<[u8; 48]> {
    let (max_extended, _, _, _) = cpuid(0x8000_0000, 0);
    if max_extended < 0x8000_0004 {
        return None;
    }

    let mut brand = [0u8; 48];
    for (index, leaf) in (0x8000_0002..=0x8000_0004).enumerate() {
        let (eax, ebx, ecx, edx) = cpuid(leaf, 0);
        let offset = index * 16;
        store_u32_le(&mut brand, offset, eax);
        store_u32_le(&mut brand, offset + 4, ebx);
        store_u32_le(&mut brand, offset + 8, ecx);
        store_u32_le(&mut brand, offset + 12, edx);
    }
    Some(brand)
}

fn print_flags(label: &str, value: u32, names: &[(u8, &str)]) {
    print!("  {:<12}:", label);
    let mut any = false;
    for &(bit, name) in names {
        if value & (1u32 << bit) != 0 {
            print!(" {}", name);
            any = true;
        }
    }
    if !any {
        print!(" none");
    }
    println!();
}

const BASIC_EDX_FLAGS: &[(u8, &str)] = &[
    (0, "fpu"),
    (3, "pse"),
    (4, "tsc"),
    (5, "msr"),
    (6, "pae"),
    (8, "cx8"),
    (9, "apic"),
    (11, "mtrr"),
    (12, "pge"),
    (13, "mca"),
    (14, "cmov"),
    (15, "pat"),
    (16, "pse36"),
    (19, "clflush"),
    (23, "mmx"),
    (24, "fxsr"),
    (25, "sse"),
    (26, "sse2"),
    (28, "htt"),
];

const BASIC_ECX_FLAGS: &[(u8, &str)] = &[
    (0, "sse3"),
    (1, "pclmul"),
    (3, "monitor"),
    (5, "vmx"),
    (9, "ssse3"),
    (12, "fma"),
    (13, "cx16"),
    (19, "sse4.1"),
    (20, "sse4.2"),
    (21, "x2apic"),
    (22, "movbe"),
    (23, "popcnt"),
    (25, "aes"),
    (26, "xsave"),
    (28, "avx"),
    (29, "f16c"),
    (30, "rdrand"),
];

const EXTENDED_EDX_FLAGS: &[(u8, &str)] = &[
    (11, "syscall"),
    (20, "nx"),
    (26, "pdpe1gb"),
    (27, "rdtscp"),
    (29, "longmode"),
];

/// Print a compact but useful CPU report.
pub fn print_cpu_info() {
    let (max_basic, _, _, _) = cpuid(0, 0);
    let vendor = vendor_string();

    println!("CPU");
    println!("  Vendor      : {}", trim_ascii(&vendor));
    println!("  CPUID max   : {:#010x}", max_basic);

    if let Some(brand) = brand_string() {
        let text = trim_ascii(&brand);
        if !text.is_empty() {
            println!("  Model       : {}", text);
        }
    }

    if max_basic >= 1 {
        let (eax, ebx, ecx, edx) = cpuid(1, 0);
        let stepping = eax & 0x0F;
        let base_model = (eax >> 4) & 0x0F;
        let base_family = (eax >> 8) & 0x0F;
        let extended_model = (eax >> 16) & 0x0F;
        let extended_family = (eax >> 20) & 0xFF;

        let family = if base_family == 0x0F {
            base_family + extended_family
        } else {
            base_family
        };
        let model = if base_family == 0x06 || base_family == 0x0F {
            (extended_model << 4) | base_model
        } else {
            base_model
        };
        // CPUID.1:EBX[23:16] is only meaningful when the HTT flag is set;
        // otherwise the package contains a single logical processor.
        let logical = if edx & (1 << 28) != 0 {
            let reported = (ebx >> 16) & 0xFF;
            if reported == 0 { 1 } else { reported }
        } else {
            1
        };

        println!(
            "  Family      : {}  Model: {}  Stepping: {}",
            family, model, stepping
        );
        println!("  Logical CPUs: {}", logical);
        print_flags("Features", edx, BASIC_EDX_FLAGS);
        print_flags("Extensions", ecx, BASIC_ECX_FLAGS);

        if max_basic >= 7 {
            let (_, ebx7, ecx7, _) = cpuid(7, 0);
            let mut printed = false;
            print!("  Modern      :");
            for (bit, name) in [(3u8, "bmi1"), (5, "avx2"), (8, "bmi2"), (16, "avx512f")] {
                if ebx7 & (1u32 << bit) != 0 {
                    print!(" {}", name);
                    printed = true;
                }
            }
            for (bit, name) in [(29u8, "sha")] {
                if ecx7 & (1u32 << bit) != 0 {
                    print!(" {}", name);
                    printed = true;
                }
            }
            if !printed {
                print!(" none");
            }
            println!();
        }
    }

    let (max_extended, _, _, _) = cpuid(0x8000_0000, 0);
    if max_extended >= 0x8000_0001 {
        let (_, _, _, edx) = cpuid(0x8000_0001, 0);
        print_flags("Extended", edx, EXTENDED_EDX_FLAGS);
    }
}
