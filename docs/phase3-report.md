# Nano OS - Phase 3 report

**Milestone:** paging, kernel heap, kernel tasks and APIC support
**Date:** 2026-12-14
**Status:** complete and tested on QEMU 11.1.0 (TCG)

This report records what Phase 3 added, how it was tested, the measured
artifacts and boot times, the defects found during bring-up, and what remains
before Phase 4.

## 1. Deliverables

| Artifact | Description | Size |
| --- | --- | --- |
| `dist/NanoOS-Legacy.iso` | i686 BIOS ISO (El Torito, Limine + Multiboot2) | 780,288 bytes |
| `dist/NanoOS-Modern.iso` | x86-64 BIOS + UEFI x64 ISO (El Torito hybrid) | 9,172,992 bytes |
| `nano-kernel-legacy` | Legacy kernel ELF (i686) | 37,372 bytes |
| `nano-kernel-modern` | Modern kernel ELF (x86-64) | 42,104 bytes |

The kernel sizes are stripped release builds. The ISO sizes include the 300 KiB
trailing pad required by Limine's optical reads.

New or substantially extended code in this phase:

- `kernel/core/src/paging/mod.rs` - shared paging flags, constants and API.
- `kernel/core/src/paging/x86.rs` - static PAE tables and a 4 GiB identity map.
- `kernel/core/src/paging/x86_64.rs` - 4-level walker and 4 KiB map/unmap.
- `kernel/core/src/heap.rs` - first-fit free-list allocator and its self-test.
- `kernel/core/src/frames.rs` - `allocate_contiguous` for heap growth.
- `kernel/core/src/task/mod.rs` - task table, round-robin scheduler, synthetic
  frames and heap-allocated task stacks.
- `kernel/core/src/interrupts/apic.rs` - LAPIC/IOAPIC bring-up and timer
  calibration.
- `kernel/core/src/selftest.rs` - seven-check self-test driver.
- `kernel/core/src/shell.rs` - `paging` and `heap` commands.
- Boot wiring in both kernels, plus `test.ps1` and `README.md` updates.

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
`nano> `, sends `selftest`, `paging`, `heap`, `tasks` and `exit`, captures the
full serial log, and checks the QEMU exit code and required strings.

| # | Edition | Firmware | Architecture | Boot path | Result |
| --- | --- | --- | --- | --- | --- |
| 1 | Legacy | SeaBIOS | i686 (32-bit) | El Torito -> Limine -> Multiboot2 | **PASS** |
| 2 | Modern | SeaBIOS | x86-64 | El Torito -> Limine -> native protocol | **PASS** |
| 3 | Modern | UEFI x64 (OVMF) | x86-64 | El Torito EFI -> Limine -> native protocol | **PASS** |

Each case returned QEMU exit code **33** and all seven self-test checks passed.
Legacy reports the PIC/PIT timer, Modern reports the calibrated APIC timer:

```text
  [1/7] PIC/PIT timer       : PASS (5 ticks observed)
  [2/7] IDT breakpoint      : PASS (int3 returned)
  [3/7] frame allocator     : PASS (8 frames, pattern verified, freed, reused)
  [4/7] paging              : PASS (PAE, 4 GiB identity, 2 MiB pages)
  [5/7] heap allocator      : PASS (32 + 1024 + 4096 + 16384 B, alignment verified, balanced)
  [6/7] context switch      : PASS (A: 5 runs/4 loops, B: 5 runs/4 loops)
  [7/7] serial console      : PASS (command received)
PHASE3 SELFTEST PASS
```

Modern differs in two lines:

```text
  [1/7] APIC timer          : PASS (5 ticks observed)
  [4/7] paging              : PASS (4-level, kernel mapped, scratch page mapped/unmapped)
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
| Legacy / BIOS | 2.81 s |
| Modern / BIOS | 2.87 s |
| Modern / UEFI | 6.25 s |

These are single-sample measurements on one host, not a benchmark. The UEFI
case includes OVMF firmware startup.

### Timer accuracy against wall time

Two `ticks` reads separated by a deliberate five-second wait:

| Configuration | Ticks advanced | Wall time | Implied rate |
| --- | --- | --- | --- |
| Legacy / BIOS | 504 | 5.04 s | 100 Hz |
| Modern / BIOS | 499 and 500 (two runs) | 5.05 s / 5.01 s | 100 Hz |

The Modern number is important because it validates the LAPIC calibration and
the one-tick reload value, not just the PIT programming.

## 4. Observed diagnostics

### Legacy (i686, Multiboot2)

```text
============================================================
  Nano OS 0.3.0
  Legacy / i686 (32-bit)
  Phase 3 - paging, heap, tasks and APIC
============================================================

  Arch        : i686 / x86 (32-bit)
  Boot        : Multiboot2
  Kernel      : Nano Core 0.3.0
  Bootloader  : Limine 12.11.3
...
Descriptors and interrupts
------------------------------------------------------------
  GDT / TSS   : loaded (code 0x08, data 0x10, TSS 0x18)
  IDT         : 256 gates, exceptions and IRQs 0x20-0x2F installed
  PIC         : remapped to vectors 0x20-0x2F, IRQ0 unmasked
  PIT         : 100 Hz
  Interrupts  : enabled

Frame allocator
------------------------------------------------------------
  Frames      : 16008 total, 16008 free, 0 used (4096 bytes each)
  Managed RAM : 62.5 MiB

Virtual memory and heap
------------------------------------------------------------
  Paging      : enabled (PAE on, 4 GiB identity, 2 MiB pages)
  Heap        : 256.0 KiB total, 0 B used, 256.0 KiB free, 1 chunks
  Requests    : 0 allocations, 0 frees, peak 0 B

Kernel tasks
------------------------------------------------------------
  Scheduler   : round-robin, quantum 1 tick (10 ms)
  Stacks      : 16 KiB per task, 6 slots
```

Run with `-m 64`. The 16,008 frames are what remains after removing the kernel
image, the Multiboot2 information block and memory below 1 MiB.

### Modern (x86-64, BIOS)

```text
  Firmware    : x86 BIOS (legacy)
  Kernel      : physical 0x000000000ff09000, virtual 0xffffffff80000000
...
  Frames      : 65051 total, 65051 free, 0 used (4096 bytes each)
  Managed RAM : 254.1 MiB

Virtual memory and heap
------------------------------------------------------------
  Paging      : enabled (4-level, CR3 0x000000000ff9e000, HHDM 0xffff800000000000)
  Heap        : 256.0 KiB total, 0 B used, 256.0 KiB free, 1 chunks

Timer and interrupt controller
------------------------------------------------------------
  Local APIC  : id 0, version 0x14, timer calibrated to 6230606 counts/100 ms (623060 per tick)
  IOAPIC      : id 0, version 0x20, 24 redirection entries masked
  Tick source : APIC timer
  Frequency   : 100 Hz
```

Run with `-m 256`. The calibrated count varies slightly between boots
(6.23-6.34 million counts per 100 ms), which is about 62-63 MHz after the
divide-by-16 prescaler.

### Modern (x86-64, UEFI x64)

The UEFI run reports `Firmware: UEFI 64-bit`, 51,962 frames (202.9 MiB, lower
than BIOS because OVMF keeps more memory), the same APIC and IOAPIC lines, and
the same seven passing checks.

## 5. Engineering notes: defects found and fixed

These were found by testing the APIC path, not assumed:

1. **CPUID APIC bit disappeared after PIC setup.** Modern's PIC bring-up
   deliberately clears `IA32_APIC_BASE.EN` so IRQ0 reaches the CPU. QEMU then
   clears CPUID.1:EDX[9], so a later `cpu_has_apic()` returned false even though
   the boot report (sampled earlier) listed `apic`. The kernel now samples CPUID
   inside `disable_local_apic()`, before the enable bit is cleared, and publishes
   the answer through `APIC_SUPPORTED` in `interrupts/x86_64.rs`. This was the
   direct cause of `Local APIC : not advertised by CPUID` despite a CPU feature
   report containing `apic`.
2. **Calibration deadlock while enabling the APIC.** The first implementation
   measured 100 ms with `wait_ticks(10)`, i.e. it depended on PIT IRQ0. Bringing
   the LAPIC up can make that line quiescent, so the wait never completed and the
   run hit the harness timeout with no prompt. Calibration now measures ten PIT
   tick edges with `RDTSC` *before* touching the APIC, then times a one-shot LAPIC
   countdown with `RDTSC`, so no interrupt delivery is required.
3. **APIC timer ran ten times too slowly.** The periodic reload was programmed
   with the whole 100 ms count instead of the 10 ms period, so the kernel claimed
   100 Hz while wall time advanced only 50 ticks in 5 s. The reload is now scaled
   from the calibration to one `TIMER_HZ` period.
4. **Integer-division truncation in the scale.** `counts / TIMER_HZ * 10`
   divided first and produced zero; a guard then reported `period too short` and
   fell back unnecessarily. The expression is now
   `(counts as u64 * 10) / TIMER_HZ` with a minimum-value guard before enabling
   the timer.

Other implementation points worth recording:

- **Heap growth needs physically contiguous frames.** The heap starts from a
  256 KiB chunk assembled from 64 contiguous frames; growth requests another
  64-frame run and fails cleanly at the 4 MiB ceiling. Adding
  `FrameAllocator::allocate_contiguous` was a prerequisite for a working heap.
- **Task stacks live on the heap.** Each task gets a 16 KiB heap block instead
  of a static `.bss` array, so finished tasks can release and later reuse their
  stacks through the slot table.
- **Legacy page tables are static.** The PAE PDPT and four page directories are
  `.bss` arrays, filled before `CR4.PAE` and `CR0.PG` are set. Because the map is
  a complete 4 GiB identity map with 2 MiB pages, the frame allocator, VGA
  window, Multiboot2 block and heap frames remain reachable without further
  mapping work.
- **Modern keeps Limine's tables.** The mapper adds 4 KiB mappings and allocates
  intermediate tables from the frame allocator through the HHDM. The scratch
  self-test frame and the page-table intermediates are intentionally retained,
  which is why the `heap`/`frames` counters do not return exactly to the boot
  values after a self-test.

## 6. Limitations

Phase 3 provides an execution environment, not a usable OS:

- **Legacy paging is an identity map only.** 4 GiB, 2 MiB pages, all present and
  writable. No user mappings, no NX protection, no fault recovery.
- **Modern paging reuses Limine's tables.** Huge pages are never split and
  intermediate tables are never freed. One address space, no TLB shootdown.
- **Tasks are kernel threads.** Ring 0, shared address space, no isolation.
- **At most six tasks**, each with a fixed 16 KiB heap stack. A finished task
  keeps its slot and stack until a later `spawn` reuses them; there is no join or
  destroy.
- **No blocking primitives.** A task is only preempted; `wait_ticks` busy-waits
  and there is no `yield`, mutex, condition variable or idle task.
- **Strict round-robin, 10 ms quantum.** No priorities or fairness accounting.
- **One global heap.** No per-CPU caches, no allocation from interrupt context,
  no guard pages or redzones, 4 MiB ceiling and a requirement for physically
  contiguous growth runs.
- **APIC scope.** Single CPU, LAPIC timer only. The IOAPIC is initialised and its
  24 redirection entries are masked; no external line is routed because there are
  no device drivers. No ACPI MADT parsing: `0xFEE00000` and `0xFEC00000` are
  assumed. TSC calibration assumes a stable TSC.
- **APIC fallback was exercised only on Legacy.** The Modern APIC-absent,
  no-TSC, calibration-timeout and implausible-calibration paths are implemented,
  but the tested QEMU matrix always calibrated successfully; the earlier
  CPUID-missing fallback was observed, then removed as a false negative.
- The frame allocator manages only the first 4 GiB of physical address space.
- Single CPU only. No SMP, per-CPU data or CPU hotplug.
- The only interrupt sources are the PIT (Legacy) and the local APIC timer
  (Modern). Serial input is polled; there is no keyboard or mouse driver.
- Legacy `#DF` recovery is limited because the 32-bit TSS has no IST.
- The shell supports backspace and 127-character lines, but no history, cursor
  movement or tab completion.
- Modern has no on-screen text; the linear framebuffer is reported but untouched
  until the GUI phase.
- The ISO writer supports one flat directory with short uppercase names; no
  Rock Ridge, Joliet, multi-extent files or nested directories.
- Tested only under QEMU TCG (Legacy BIOS, Modern BIOS, Modern UEFI x64). Real
  hardware, KVM/Hyper-V and Secure Boot are untested. Secure Boot is unsupported.
- Legacy still boots through Limine/Multiboot2 rather than GRUB; GRUB is not part
  of the build and was not tested.
- The Legacy Multiboot2 map is the raw firmware E820 map, so Limine's top-down
  allocations are not marked reserved. Nano OS allocates bottom-up from 1 MiB and
  the tested heap stays well below Limine's structures; long-lived allocations
  must not assume the top of RAM is free.

## 7. Recommended next task: Phase 4

Phase 3 built the execution environment. The next milestone should make it
visible and interactive:

1. **Framebuffer console:** take ownership of the linear framebuffer, draw a
   built-in bitmap font, add scrolling and a text window, and mirror the serial
   log on screen.
2. **Input:** add a PS/2 keyboard driver (IRQ1) or a polled USB HID path, and
   route IRQ1 through the IOAPIC on Modern.
3. **Blocking primitives:** add `yield`, sleep-until-tick and a wait queue so the
   shell and future GUI tasks stop busy-waiting.
4. **Task lifecycle:** add explicit join/destroy, stack reclamation and an idle
   task.
5. **GUI foundation:** introduce a small compositor or terminal widget while
   keeping serial output as the deterministic test channel.

Per-process address spaces and user mode should follow once the GUI foundation
is stable.
