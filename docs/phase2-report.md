# Nano OS - Phase 2 report

**Milestone:** interrupts, timer, physical memory and serial shell
**Date:** 2026-12-12
**Status:** complete and tested on QEMU 11.1.0 (TCG)

This report records what was built, how it was tested, the measured artifacts
and boot times, the defects found during bring-up, and what remains before
Phase 3.

## 1. Deliverables

| Artifact | Description | Size |
| --- | --- | --- |
| `dist/NanoOS-Legacy.iso` | i686 BIOS ISO (El Torito, Limine + Multiboot2) | 776,192 bytes |
| `dist/NanoOS-Modern.iso` | x86-64 BIOS + UEFI x64 ISO (El Torito hybrid) | 9,160,704 bytes |
| `nano-kernel-legacy` | Legacy kernel ELF (i686) | 33,056 bytes |
| `nano-kernel-modern` | Modern kernel ELF (x86-64) | 29,520 bytes |
| Embedded `BOOTX64.EFI` | Limine UEFI loader inside the Modern ISO | 405,504 bytes |
| Embedded FAT16 image | UEFI El Torito volume (`EFI/BOOT/BOOTX64.EFI`, config, kernel) | 8,388,608 bytes |

The kernel sizes are stripped release builds. The ISO sizes include the 300 KiB
trailing pad required by Limine's optical reads.

New code in this phase:

- `kernel/core/src/port.rs` - port I/O.
- `kernel/core/src/interrupts/` - GDT/TSS/IDT, PIC and PIT for both targets.
- `kernel/core/src/frames.rs` - 4 KiB frame allocator and its self-test.
- `kernel/core/src/selftest.rs` - Phase 2 self-test driver.
- `kernel/core/src/shell.rs` - serial command shell.
- Serial receive and a line editor in `kernel/core/src/console.rs`.
- Boot-time wiring in both kernels, plus `run-qemu.ps1` and `test.ps1` changes.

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

No host GRUB, xorriso, mkisofs, libc, Python or external linker was used.

## 3. Test matrix and results

Command:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/test.ps1
```

For every case the harness opens QEMU's COM1 on a loopback TCP socket, waits for
`nano> `, sends `selftest` and `exit`, captures the full serial log, and checks
the QEMU exit code and required strings.

| # | Edition | Firmware | Architecture | Boot path | Result |
| --- | --- | --- | --- | --- | --- |
| 1 | Legacy | SeaBIOS | i686 (32-bit) | El Torito -> Limine -> Multiboot2 | **PASS** |
| 2 | Modern | SeaBIOS | x86-64 | El Torito -> Limine -> native protocol | **PASS** |
| 3 | Modern | UEFI x64 (OVMF) | x86-64 | El Torito EFI -> Limine -> native protocol | **PASS** |

Each case returned QEMU exit code **33** and the expected output, including:

```text
  [1/4] PIC/PIT timer       : PASS (5 ticks observed)
  [2/4] IDT breakpoint      : PASS (int3 returned)
  [3/4] frame allocator     : PASS (8 frames, pattern verified, freed, reused)
  [4/4] serial console      : PASS (command received)
PHASE2 SELFTEST PASS
```

The image-builder unit suite also passes:

```text
running 9 tests
test result: ok. 9 passed; 0 failed
```

### Measured boot wall time

Headless runs including QEMU startup, shell interaction, self-test and exit:

| Configuration | Wall time |
| --- | --- |
| Legacy / BIOS | 2.55 s |
| Modern / BIOS | 2.28 s |
| Modern / UEFI | 5.68 s |

These are single-sample measurements on one host, not a benchmark. The UEFI
case includes OVMF firmware startup.

## 4. Observed diagnostics

### Legacy (i686, Multiboot2)

```text
============================================================
  Nano OS 0.2.0
  Legacy / i686 (32-bit)
  Phase 2 - interrupts, timer, memory and shell
============================================================

  Arch        : i686 / x86 (32-bit)
  Boot        : Multiboot2
  Kernel      : Nano Core 0.2.0
  Cmdline     : (none)
  Bootloader  : Limine 12.11.3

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

Descriptors and interrupts
------------------------------------------------------------
  GDT / TSS   : loaded (code 0x08, data 0x10, TSS 0x18)
  IDT         : 256 gates, exceptions and IRQs 0x20-0x2F installed
  PIC         : remapped to vectors 0x20-0x2F, IRQ0 unmasked
  PIT         : 100 Hz
  Interrupts  : enabled

Frame allocator
------------------------------------------------------------
  Frames      : 16016 total, 16016 free, 0 used (4096 bytes each)
  Managed RAM : 62.5 MiB

Nano OS Phase 2 ready
Type 'help' for commands. Serial console is COM1 (115200 8N1).
nano> selftest
...
PHASE2 SELFTEST PASS
nano> exit
Halting. A headless QEMU run exits with code 33.
```

Run with `-m 64`. The allocator reports 16,016 frames (62.5 MiB) after removing
the kernel image, the Multiboot2 information block and memory below 1 MiB.

### Modern (x86-64, BIOS excerpt)

```text
  Kernel      : physical 0x000000000ff0f000, virtual 0xffffffff80000000

Descriptors and interrupts
------------------------------------------------------------
  GDT / TSS   : loaded (code 0x08, data 0x10, TSS 0x18)
  IDT         : 256 gates, exceptions and IRQs 0x20-0x2F installed
  PIC         : remapped to vectors 0x20-0x2F, IRQ0 unmasked
  PIT         : 100 Hz
  Interrupts  : enabled

Frame allocator
------------------------------------------------------------
  Frames      : 65057 total, 65057 free, 0 used (4096 bytes each)
  Managed RAM : 254.1 MiB

Nano OS Phase 2 ready
Type 'help' for commands. Serial console is COM1 (115200 8N1).
nano> selftest
...
PHASE2 SELFTEST PASS
nano> exit
```

Run with `-m 256`. Usable RAM is below installed size because firmware, ACPI,
the framebuffer and the PCI MMIO window occupy part of the address space. The
allocator's 254.1 MiB is the sum of present 4 KiB frames after removing the
kernel and framebuffer ranges.

The UEFI x64 run reports `Firmware: UEFI 64-bit` and produces the same Phase 2
results.

## 5. Engineering notes: defects found and fixed

These were found by testing, not assumed:

1. **LLVM assembler syntax.** The first i686 build mixed AT&T mnemonics with the
   default Intel parser. The 32-bit block now requests `options(att_syntax)`;
   the 64-bit block uses Intel syntax consistently. `iretd` is not accepted by
   the integrated assembler, so the 32-bit path uses `iret`.
2. **Case-sensitive asm symbol.** The Rust declaration was `ISR_TABLE` while the
   assembly exported `isr_table`; linking failed with an undefined symbol.
3. **x86-64 TSS descriptor.** The high half of the TSS base was derived from the
   packed descriptor word instead of the address itself. `ltr` loaded an invalid
   TSS and the CPU faulted before the IDT existed, producing a triple fault.
   The second descriptor slot now receives `tss_address >> 32`.
4. **PIC timer silent on x86-64.** Limine left the local APIC enabled, so the
   8259's IRQ0 did not reach the CPU even though `sti` was executed. x86-64 now
   clears the `IA32_APIC_BASE` global-enable and x2APIC bits at startup and
   uses the legacy PIC. The 32-bit path never had this problem.
5. **`wait=on` for deterministic capture.** The serial TCP chardev uses
   `server=on,wait=on`; the harness connects immediately, so no early firmware
   or kernel output is lost before the socket client attaches.
6. **PowerShell array binding.** `-Commands selftest,exit` arrives as one string
   through `powershell -File`. `run-qemu.ps1` now splits each element on commas,
   accepting both a scalar list and a real PowerShell array.
7. **QEMU exit code.** `Start-Process -PassThru` reported an empty `ExitCode`
   after QEMU exited. Headless runs now use `System.Diagnostics.Process` and call
   `WaitForExit()` before reading `ExitCode`.
8. **Cargo stderr under PowerShell 5.1.** Native stderr became an error record
   and made a successful `build.ps1` return 1. Cargo now runs through `cmd /c`
   with `2>&1`, so stderr is ordinary output and only the real exit code is
   checked.
9. **Legacy memory map omits the bootloader.** Limine's Multiboot2 tag is built
   from the raw firmware E820 map (`get_raw_memmap` returns `e820_map` on BIOS),
   so the kernel sees no `bootloader reclaimable` entries, unlike the native
   Limine protocol used by Modern. The kernel explicitly reserves its own ELF
   image and the information block. Limine allocates its own structures top-down
   from the highest usable region while Nano OS allocates bottom-up from 1 MiB,
   and the shell frees every frame it allocates, so the tested configuration
   never collides. Large retained allocations on Legacy would still need those
   high frames reserved; this is recorded as a Phase 3 task.

## 6. Limitations

Phase 2 is an execution-environment milestone, not a usable OS:

- No page-table manager. The kernel runs on the bootloader's page tables and
  the frame allocator returns physical addresses only.
- No heap allocator, scheduler, threads, processes or user mode.
- The frame allocator covers only the first 4 GiB. Higher physical memory is
  ignored until 64-bit paging is implemented.
- Single CPU. No SMP, APIC timer or IOAPIC. x86-64 disables the local APIC so
  the PIC works.
- Only the PIT raises interrupts. Serial receive is polled; no keyboard, mouse,
  block or network driver.
- No preemption: the shell busy-waits for input.
- Legacy `#DF` handling is limited; the 32-bit TSS has no IST.
- The shell has backspace but no history or cursor editing, and lines are
  limited to 127 characters.
- Interactive serial requires `-serial stdio`; QEMU-window keyboard input is
  not wired to the kernel.
- Modern does not draw text on screen yet; the framebuffer is reported but
  untouched.
- Legacy uses Limine/Multiboot2 rather than GRUB. GRUB was not tested.
- The Legacy Multiboot2 map is the raw E820 map, so Limine's own top-down
  allocations are not marked reserved. Phase 2 reserves its kernel image and
  information block and never retains allocations from the shell, so no
  collision occurs in the tested setup; larger long-lived allocations must not
  assume the top of RAM is free until Phase 3 handles this.
- The ISO writer supports only a flat root directory with short uppercase names.
- Tested only in QEMU TCG. Real hardware, KVM, Hyper-V and Secure Boot are
  untested. Secure Boot is unsupported.

## 7. Recommended next task: Phase 3

Phase 3 should build the virtual-memory and scheduling foundation:

1. **Paging:** construct 32-bit PAE page tables for Legacy and 4-level tables
   for Modern; map the kernel, HHDM, framebuffer and required MMIO; test with a
   deliberate recoverable page fault.
2. **Heap:** implement a `no_std` allocator (bump plus free-list, or linked-list
   allocator) backed by the frame allocator and expose `alloc`/`dealloc`.
3. **Tasks:** add a kernel task abstraction with saved contexts, a kernel stack
   per task and a round-robin scheduler driven by the timer.
4. **APIC:** re-enable the local APIC, program the APIC timer, and add an IOAPIC
   path for Modern while keeping PIC/PIT as a Legacy fallback.
5. **Testing:** extend `selftest` with page-table, heap allocation/free and
   context-switch invariants, keeping the exit-code-33 contract.

Only after that should the GUI phases take ownership of the framebuffer.
