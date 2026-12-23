# Nano OS - Phase 1 report

**Milestone:** minimal boot and hardware diagnostic
**Date:** 2026-12-12
**Status:** complete and tested on QEMU 11.1.0 (TCG)

This report records what was actually built, how it was tested, the measured
files and boot times, the problems found during bring-up, and the limitations
that remain before Phase 2.

## 1. Deliverables

| Artifact | Description | Size |
| --- | --- | --- |
| `dist/NanoOS-Legacy.iso` | i686 BIOS ISO (El Torito, Limine + Multiboot2) | 768,000 bytes (375 sectors) |
| `dist/NanoOS-Modern.iso` | x86-64 BIOS + UEFI x64 ISO (El Torito hybrid) | 9,152,512 bytes (4,469 sectors) |
| `nano-kernel-legacy` | Legacy kernel ELF (i686) | 24,864 bytes |
| `nano-kernel-modern` | Modern kernel ELF (x86-64) | 21,320 bytes |
| Embedded `BOOTX64.EFI` | Limine UEFI loader inside the Modern ISO | 405,504 bytes |
| Embedded FAT16 image | UEFI El Torito volume (`EFI/BOOT/BOOTX64.EFI`, config, kernel) | 8,388,608 bytes |

The ISO sizes include the 300 KiB trailing pad described in section 5. The
kernel sizes are stripped release builds.

## 2. Test environment

| Component | Version |
| --- | --- |
| Host | Windows, PowerShell 5.1 |
| Rust toolchain | `nightly-2026-12-01` |
| rustc | `1.102.0-nightly (75a3786af 2025-11-30)` |
| Cargo | `1.102.0-nightly (39eba940b 2025-11-27)` |
| QEMU | 11.1.0 (`v11.1.0-12130-ge470268ff4`) |
| UEFI firmware | OVMF/edk2 `edk2-x86_64-code.fd` + `edk2-i386-vars.fd` |
| Bootloader | Limine 12.11.3 (vendored, BSD-2-Clause) |

No host GRUB, xorriso, mkisofs, libc, Python or external linker was used. The
ISO and FAT images are produced by `tools/image-builder` in Rust.

## 3. Test matrix and results

Command:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/test.ps1
```

| # | Edition | Firmware | Architecture | Boot path | Result |
| --- | --- | --- | --- | --- | --- |
| 1 | Legacy | SeaBIOS | i686 (32-bit) | El Torito -> Limine -> Multiboot2 | **PASS** |
| 2 | Modern | SeaBIOS | x86-64 | El Torito -> Limine -> native protocol | **PASS** |
| 3 | Modern | UEFI x64 (OVMF) | x86-64 | El Torito EFI -> Limine -> native protocol | **PASS** |

Every case produced QEMU exit code **33** (the kernel reported success through
`isa-debug-exit`) and the expected serial diagnostics.

The image-builder unit suite also passes:

```text
running 9 tests
test result: ok. 9 passed; 0 failed
```

Covered: both-endian ISO fields, El Torito validation checksum, directory-record
packing, ISO identifier validation, FAT 8.3 name generation, VFAT LFN checksum,
and FAT16 image construction.

### Measured boot wall time (headless, including QEMU startup)

| Configuration | Wall time |
| --- | --- |
| Legacy / BIOS | 1.93 s |
| Modern / BIOS | 1.95 s |
| Modern / UEFI | 5.41 s |

These are end-to-end times for `scripts/run-qemu.ps1 -Headless`, including QEMU
process start, firmware, bootloader, kernel diagnostics and exit. They are
single-sample measurements on one host, not a benchmark.

## 4. Observed diagnostics

### Legacy (i686, Multiboot2)

```text
multiboot2: Loading executable `boot():/NANOKL.ELF`...

============================================================
  Nano OS 0.1.0
  Legacy / i686 (32-bit)
  Phase 1 - minimal boot and hardware diagnostic
============================================================

  Arch        : i686 / x86 (32-bit)
  Boot        : Multiboot2
  Kernel      : Nano Core 0.1.0
  Cmdline     : (none)
  Bootloader  : Limine 12.11.3

Framebuffer (Multiboot2):
  80x25 @ 16 bpp, pitch 160, address 0x00000000000b8000, type 2

Basic memory (Multiboot2):
  Lower memory: 639 KiB   Upper memory: 64384 KiB

CPU
------------------------------------------------------------
CPU
  Vendor      : GenuineIntel
  CPUID max   : 0x00000004
  Model       : QEMU Virtual CPU version 2.5+
  Family      : 6  Model: 6  Stepping: 3
  Logical CPUs: 1
  Features    : fpu pse tsc msr pae cx8 apic mtrr mca pat pse36 mmx fxsr sse sse2
  Extensions  : sse3
  Extended    : none

Physical memory map (Multiboot2)
------------------------------------------------------------
  6 entries, entry size 24, version 0
  Idx  Base                Length              Type                Size
  ---  ------------------  ------------------  ------------------  --------
    0  0x0000000000000000  0x000000000009fc00  usable             639.0 KiB
    1  0x000000000009fc00  0x0000000000000400  reserved           1.0 KiB
    2  0x00000000000f0000  0x0000000000010000  reserved           64.0 KiB
    3  0x0000000000100000  0x0000000003ee0000  usable             62.8 MiB
    4  0x0000000003fe0000  0x0000000000020000  reserved           128.0 KiB
    5  0x00000000fffc0000  0x0000000000040000  reserved           256.0 KiB

  Regions     : 6
  Usable      : 66583552 (63.4 MiB)
  Reserved    : 459776 (449.0 KiB)
  Other       : 0 (0 B)
  Total       : 67043328 (63.9 MiB)

Nano OS Phase 1 boot OK
System halted. Use Ctrl+Alt+Q / close QEMU to exit.
```

Run with `-m 64`, so the report shows the expected 64 MiB QEMU guest.

### Modern (x86-64, UEFI excerpt)

```text
BdsDxe: loading Boot0001 "UEFI QEMU DVD-ROM QM00005 " ...
BdsDxe: starting Boot0001 "UEFI QEMU DVD-ROM QM00005 " ...
limine: Loading executable `boot():/NANOKM.ELF`...

============================================================
  Nano OS 0.1.0
  Modern / x86-64 (64-bit)
  Phase 1 - minimal boot and hardware diagnostic
============================================================

  Arch        : x86-64 / AMD64 (64-bit)
  Boot        : Limine protocol (base revision 6)
  Kernel      : Nano Core 0.1.0
  Bootloader  : Limine 12.11.3
  Firmware    : UEFI 64-bit
  Cmdline     : (none)
  HHDM offset : 0xffff800000000000

CPU
------------------------------------------------------------
CPU
  Vendor      : AuthenticAMD
  CPUID max   : 0x0000000d
  Model       : QEMU Virtual CPU version 2.5+
  Family      : 15  Model: 107  Stepping: 1
  Logical CPUs: 1
  Features    : fpu pse tsc msr pae cx8 apic mtrr pge mca cmov pat pse36 clflush mmx fxsr sse sse2
  Extensions  : sse3 cx16
  Modern      : none
  Extended    : syscall nx longmode

Physical memory map (Limine)
------------------------------------------------------------
  34 entries
  ...

  Regions     : 34
  Usable      : 213835776 (203.9 MiB)
  Reserved    : 13158072320 (12.2 GiB)
  Other       : 57761792 (55.0 MiB)
  Total       : 13429669888 (12.5 GiB)

Graphics / address space
------------------------------------------------------------
  Framebuffer : 0xffff800080000000  1280x800  32 bpp  pitch 5120
  Colour model: memory model 1, RGB masks 8/8/8 shifts 16/8/0
  Kernel      : physical 0x000000000dcfa000, virtual 0xffffffff80000000

Nano OS Phase 1 boot OK
System halted. Use Ctrl+Alt+Q / close QEMU to exit.
```

Notes:

- The Modern run used `-m 256`; 203.9 MiB is usable because firmware, ACPI and
  the framebuffer reserve the rest. The 12 GiB "reserved" entry is QEMU's PCI
  MMIO window, not installed RAM, so the reported total is the sum of all memory
  map regions rather than a RAM-size measurement.
- The Modern BIOS run reports `Firmware: x86 BIOS (legacy)` and otherwise the
  same platform data, loaded through the same kernel.

## 5. Engineering notes: defects found and fixed

These were found by testing, not assumed:

1. **El Torito validation entry byte order.** The key was initially written as
   `0x55AA` little-endian, producing bytes `AA 55`. SeaBIOS rejected the catalog
   (`code 000a`). The correct on-disk bytes are `55 AA`.
2. **El Torito system identifier termination.** SeaBIOS uses `strcmp` against
   `"CD001\001EL TORITO SPECIFICATION"`, so the 23-character identifier must be
   followed by NUL bytes, not spaces. Space padding made SeaBIOS reject the boot
   record (`code 0005`).
3. **Limine stage 3 is an external file.** `limine-bios-cd.bin` contains only
   stage 1/stage 2 in Limine 12.11.3; BIOS CD boot also needs `limine-bios.sys`
   on the volume. Without it Limine panics with "Stage 3 file not found".
4. **ISO trailing padding.** With no trailing slack, Limine's block reads that
   straddle the end of the optical image fail (`iso9660: failed to read file
   data`). The builder now appends 300 KiB and declares it in the volume size.
5. **ELF RELRO page conflict.** The first Modern link produced a `GNU_RELRO`
   segment sharing a page with `.rodata`. Limine refuses such files. Modern now
   links with `-z norelro`, and `.data.rel.ro`/`.got` are placed in `.data`.
6. **Multiboot2 tag mix-up.** Legacy initially read tag 5 as the bootloader
   name; tag 5 is the BIOS boot device. The bootloader name is tag 2. The report
   now shows `Limine 12.11.3`.
7. **Logical CPU count.** `CPUID.1:EBX[23:16]` is only valid when the HTT flag
   is set; the kernel now reports one logical CPU otherwise instead of the raw
   zero.

## 6. Limitations

Phase 1 is a diagnostic milestone, not a usable OS:

- No GDT/IDT/TSS, interrupts, exceptions, PIC/APIC, PIT or SMP startup.
- No physical or virtual memory manager; the memory map is only reported.
- No allocator, scheduler, processes, syscalls or user mode.
- No input drivers (serial receive, keyboard, mouse) and no shell.
- Modern draws nothing on screen; the framebuffer is reported but untouched.
  Legacy mirrors text to VGA but has a minimal text console.
- Legacy uses Limine/Multiboot2 rather than GRUB. This is a documented deviation
  from the original phase plan; GRUB was not tested.
- The ISO writer supports only a flat root directory, 8.3-style uppercase
  filenames, ISO 9660 Level 2 identifiers, and a fixed-volume FAT16 UEFI image.
  Rock Ridge and Joliet are not implemented.
- Tested only in QEMU TCG. KVM, Hyper-V, real hardware, USB boot, network boot
  and Secure Boot are untested. Secure Boot is unsupported.
- Boot-time numbers are single samples and include QEMU process startup.

## 7. Recommended next task: Phase 2

Phase 2 should establish a stable kernel execution environment:

1. **Descriptor tables and exceptions:** load a GDT, build an IDT, install
   handlers for faults and a TSS for double-fault/IST handling.
2. **Interrupt controller and timer:** remap the 8259 PIC (or initialise the
   local APIC), program the PIT, and expose a monotonic tick counter.
3. **Physical memory manager:** build a frame allocator from the bootloader
   memory map (Legacy Multiboot2 and Modern Limine), with a test that allocates
   and frees frames.
4. **Serial input:** polling receive on COM1 and a minimal kernel command loop
   (`help`, `cpu`, `mem`, `ticks`) so both editions are interactive.
5. **Testing:** extend `scripts/test.ps1` with interrupt/timer checks and
   allocator invariants, keeping the exit-code-33 contract.

Only after that should paging, heap allocation and the GUI phases build on top.
