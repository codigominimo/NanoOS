# Nano OS - Phase 6 report

## 1. Objective

Phase 6 crossed the ring-0/ring-3 privilege boundary and added the first
interactive pointing-device and wall-clock services on both Nano OS editions:

- Load a `no_std` ring-3 ELF program from an embedded image and give it a
  private address space, kernel stack and TSS stack.
- Enter user mode through a synthetic `iret` frame and return to the kernel
  through a DPL-3 `int 0x80` system-call gate on i686 and x86-64.
- Validate user pointers against the user window and page tables, and release
  page tables, user frames and task stacks on reap.
- Drive the PS/2 auxiliary mouse on IRQ12 with a pure packet decoder and
  diagnostics.
- Read the CMOS RTC wall clock safely across update-in-progress and BCD/12-hour
  modes.

The two targets and boot paths remain independent:

| Image | Architecture | Firmware / boot protocol |
| --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 | BIOS / Multiboot2 (Limine 12.11.3) |
| `NanoOS-Modern.iso` | x86-64 | BIOS and UEFI x64 / Limine protocol (revision 6) |

## 2. What was implemented

### 2.1 User program and build integration

- Added the workspace member `kernel/user` (`nano-user`), a `#![no_std]
  #![no_main]` program with separate i686 and x86-64 entry stubs.
- Linker scripts `kernel/user/linker-x86.ld` and `linker-x86_64.ld` place
  `.text`, `.rodata`, `.data` and `.bss` at `0x2000_0000` using `PT_LOAD`
  program headers and page alignment.
- `scripts/build.ps1` builds `nano-user` for both targets before the kernels,
  using explicit `RUSTFLAGS` and `rust-lld` with target CPU/model flags. Plain
  `RUSTFLAGS` is required because the per-target flags in `.cargo/config.toml`
  would otherwise be appended after the linker script selection.
- `kernel/core/build.rs` copies the target's `nano-user` executable from
  `target/<triple>/<profile>/nano-user` into `OUT_DIR/nano-user.elf` for
  `include_bytes!`.

### 2.2 ELF loader, address spaces and syscalls

- `kernel/core/src/user.rs` parses ELF32/ELF64 headers with bounds checks,
  validates the entry point and each `PT_LOAD` segment against the fixed user
  window, maps pages, copies file bytes, zeroes BSS and maps a four-page user
  stack at the top of the window.
- `paging::create_address_space`, `map_user_page`, `destroy_address_space`,
  `switch_to` and `phys_to_virt` were added for both targets:
  - Modern copies the kernel PML4 slots, maps user pages with `PRESENT | USER`
    and writes to the active root on schedule.
  - Legacy builds a PAE root with 2 MiB supervisor identity mappings and a
    split 4 KiB window at `0x2000_0000`; `translate` now walks 4 KiB page-table
    entries as well as huge pages.
- The GDT gained ring-3 code/data descriptors (`0x23`/`0x2B` on i686,
  `0x2B`/`0x33` on x86-64). The TSS stack top is updated on every task switch.
- Vector 128 is a DPL-3 interrupt gate with a dedicated assembly stub. The
  dispatcher forwards the saved general registers to
  `user::syscall(number, a, b, c, from_user)` and stores the result in the
  saved accumulator.
- Implemented services:

  | # | Name | Behaviour |
  | --- | --- | --- |
  | 1 | `write` | Validate fd 1/2 and `[ptr, ptr+len)` mapping, copy up to 4096 bytes to COM1 |
  | 2 | `exit` | Record status, switch to the kernel root, mark slot finished, wake joiners, never return |
  | 3 | `getpid` | Return task slot + 1 |
  | 4 | `yield` | Yield once to the scheduler |
  | 5 | `sleep` | Sleep for requested ticks (max 10,000) and return 0 |
  | 6 | `uptime` | Return timer ticks |

  Calls from CPL 0, unknown numbers, invalid descriptors, oversized writes and
  unmapped/out-of-window buffers return `-1` and increment an invalid-call
  counter.

### 2.3 Task subsystem

- `Task` gained `cr3` and `exit_code`; `spawn_user` builds a ring-3 initial
  frame (x86-64: 22-slot privilege-change frame with RIP/CS/RFLAGS/RSP/SS;
  i686: 16-slot frame including useresp/ss) after allocating a 16 KiB kernel
  stack.
- The scheduler updates the TSS kernel stack and CR3 before switching to the
  selected task's saved frame.
- `finish_user` marks a user exit without returning to ring 3; `release_slot`
  destroys the address space and frees the kernel stack when a finished slot
  is reused or reaped.
- `user::run_demo` and `user::run_selftest` spawn the embedded program, join,
  inspect exit status and `reap` the slot.

### 2.4 PS/2 mouse

- `kernel/core/src/mouse.rs` initialises the 8042 auxiliary port, enables the
  controller's IRQ12 bit, keeps keyboard translation and sends `0xF4` to start
  three-byte reporting.
- IRQ12 is routed edge-triggered as vector `0x2C` (PIC cascade on Legacy,
  IOAPIC GSI12 on Modern); the timer polls the aux port as a missed-edge
  fallback.
- The decoder tracks packet sync, sign-extends 9-bit X/Y deltas, drops overflow
  packets, records buttons and queues events in a 32-entry ring. Counters cover
  received bytes, decoded packets, queued/dropped events, button changes and
  cumulative deltas.
- Added the `mouse` shell command and a synthetic hardware-free self-test.

### 2.5 CMOS RTC and shell/diagnostics

- `kernel/core/src/rtc.rs` reads CMOS registers through ports `0x70`/`0x71`,
  waits for UIP clear, performs two equal passes and validates calendar ranges.
  It decodes BCD and binary status-B modes, handles 12/24-hour conversion and
  uses the century byte when present (otherwise 20xx).
- Added `clock` (aliases `date`, `time`) and integrated an RTC check into
  `selftest`.
- Version updated to `0.6.0` everywhere user-visible; window titles and the
  Nano GUI header now report 0.6.0.
- Self-test grew from 11 to 14 checks and now reports `PHASE6 SELFTEST PASS/FAIL`.

## 3. Files touched

- New: `kernel/user/Cargo.toml`, `kernel/user/src/main.rs`,
  `kernel/user/linker-x86.ld`, `kernel/user/linker-x86_64.ld`.
- New: `kernel/core/build.rs`, `kernel/core/src/user.rs`,
  `kernel/core/src/mouse.rs`, `kernel/core/src/rtc.rs`, this report.
- Modified: `Cargo.toml`, `kernel/core/src/lib.rs`,
  `kernel/core/src/selftest.rs`, `kernel/core/src/shell.rs`,
  `kernel/core/src/boot.rs`, `kernel/core/src/framebuffer.rs`,
  `kernel/core/src/task/{mod,x86,x86_64}.rs`,
  `kernel/core/src/interrupts/{mod,x86,x86_64}.rs`,
  `kernel/core/src/paging/{mod,x86,x86_64}.rs`,
  `kernel/modern/src/main.rs`, `kernel/legacy/src/main.rs`,
  `scripts/build.ps1`, `scripts/run-qemu.ps1`, `scripts/test.ps1`, `README.md`.
- Replaced phase counters (`/11` to `/14`, `[12/14]`, `[13/14]`, `[14/14]`)
  across the existing self-tests.

## 4. Verification

### 4.1 Build

`powershell -ExecutionPolicy Bypass -File scripts/build.ps1` completed with no
kernel or user-program warnings. Cargo's only message is the usual future
incompatibility note from the nightly `core` used through `-Z build-std`.
`cargo test -p nano-image-builder --release` passed all 9 unit tests.

### 4.2 Acceptance matrix

`powershell -ExecutionPolicy Bypass -File scripts/test.ps1` ran six QEMU cases
and reported `=== All Phase 6 tests passed ===` (6/6):

| Case | Edition / firmware | Input under test | Result |
| --- | --- | --- | --- |
| 1 | Legacy / BIOS | COM1 command sequence | PASS, exit 33 |
| 2 | Modern / BIOS | COM1 command sequence | PASS, exit 33 |
| 3 | Modern / UEFI x64 | COM1 command sequence | PASS, exit 33 |
| 4 | Legacy / BIOS | PS/2 keyboard via monitor `sendkey` | PASS, exit 33 |
| 5 | Modern / BIOS | PS/2 keyboard via monitor `sendkey` | PASS, exit 33 |
| 6 | Modern / BIOS | PS/2 mouse moves/click via monitor | PASS, exit 33 |

The first three cases typed `selftest`, `display`, `keyboard`, `input`,
`mouse`, `clock`, `user`, `uptime`, `tasks`, `yield`, `sleep` and `exit`, and
required all fourteen self-test checks, the user exit lifecycle, the RTC line,
the VGA/framebuffer reports, the task table and no `SELFTEST FAIL`.

### 4.3 Self-test results

Both targets printed `PHASE6 SELFTEST PASS` with 14 checks. Representative
results from `dist/serial-*.txt`:

- Legacy / BIOS: `[12/14] user mode : PASS (ring 3 ELF, int 0x80, exit 0, 9
  writes, 5 syscalls, 3 rejected, slept 20 ticks, reaped)`, `[13/14] mouse
  input : PASS`, `[14/14] wall clock : PASS (2026-12-16 19:02:12 CMOS RTC)`.
- Modern / BIOS: `[12/14] user mode` identical except PID/slot 4 and 8,944-byte
  ELF, `[13/14] mouse input : PASS`, `[14/14] wall clock : PASS (2026-12-16
  19:02:16 CMOS RTC)`, plus `[10/14] display windows : PASS (1280x800 @ 32 bpp,
  3 windows, 116x45 console, 7 then 0 redraws, pixel ok)`.
- Modern / UEFI: same self-test results, `Firmware : UEFI 64-bit`, framebuffer
  desktop and GUI refresh working.

The ring-3 program printed its own lines on both editions:

```text
  [user] ring-3 program entered via ELF initrd
  [user] pid=4 syscall ABI int 0x80
  [user] slept 22 ticks
  [user] invalid pointers/syscall rejected: yes, exiting with code 0
```

The `user` command reported `User task : slot 3, waiting completed, exit status
0, reaped` on Modern (slot 2 on Legacy). The kernel rejected a kernel-space
pointer (`0x100000`), an out-of-window pointer (`0x20200000`) and unknown
syscall number 99, producing 3 invalid-call increments.

### 4.4 Mouse IRQ12 proof

Case 6 uses QEMU monitor commands `mouse_move 40 25`, `mouse_move 10 -5`,
`mouse_button 1`, `mouse_button 0` before running `mouse`. The serial log
reported:

```text
  Mouse       : present, streaming (PS/2 auxiliary, IRQ12, 3-byte packets)
  Pointer     : dx 50 dy -20, buttons 0b000, last dx 0 dy 0 button 0b000
  Packets     : 4 decoded from 12 bytes, 4 queued, 0 dropped, 2 button changes
```

This exercises actual IRQ12 delivery through the IOAPIC on Modern. On Legacy,
the `qemu-system-i386` headless setup reported `Mouse : not detected` (no
auxiliary device exposed by that QEMU default), so Legacy's decoder is covered
by the synthetic self-test while its packet IRQ path remains unverified on that
emulator setup.

### 4.5 Measured consumption and timing

Artifacts from the verified release build:

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 813,056 bytes |
| `dist/NanoOS-Modern.iso` | 9,218,048 bytes |
| `nano-kernel-legacy` ELF | 70,324 bytes |
| `nano-kernel-modern` ELF | 87,736 bytes |
| `nano-user` i686 ELF | 8,848 bytes |
| `nano-user` x86-64 ELF | 8,944 bytes |

Headless QEMU boot + exit wall time on this host (single samples, including
QEMU startup):

| Configuration | Boot + `exit` | Boot + `selftest` + `exit` |
| --- | --- | --- |
| Legacy / BIOS | 2.26 s | 2.94 s |
| Modern / BIOS | 2.90 s | 3.52 s |
| Modern / UEFI | 6.40 s | 6.77 s |

Additional measured counters from the serial logs:

- GUI refresh after the command sequence: Modern BIOS `10 frames, 59 row
  redraws, 161 rows skipped`; Modern UEFI `9 frames, 55 row redraws, 143 rows
  skipped`.
- Serial input: `32 bytes received by IRQ4, 0 dropped`, `0 from timer polls`,
  `4 blocks, 4 wakeups` on all three configurations.
- Both editions ran the user program with 9 write calls (180 bytes), 3
  rejected invalid calls, 20+ ticks slept and exit status 0.
- RTC returned a valid 2026-12-16 date/time on all three configurations.

## 5. Defects found during bring-up

1. **ELF header check read `e_type` as 32 bits.** Combined with `e_machine`
   this compared `0x003e0002` (or `0x00030002`) against `2`, so every valid ELF
   was rejected as `invalid ELF header`. Fixed to read `e_type` with
   `read_u16(16)`.
2. **i686 paging `translate` did not walk 4 KiB page tables.** `user_buffer`
   validation rejected all `write` pointers in the split user window, producing
   7 invalid calls and no user output on Legacy. Added the PT walk; write calls
   and negative pointer checks then behaved correctly.
3. **Target-scoped `CARGO_TARGET_*_RUSTFLAGS` were appended to the kernel's
   flags.** The user program build needed plain `RUSTFLAGS` so the kernel linker
   script/flags from `.cargo/config.toml` did not override the user linker
   plan. `scripts/build.ps1` sets and clears `RUSTFLAGS` around the two
   `nano-user` builds.
4. **Stale Phase 5 version/window strings.** Updated `framebuffer.rs` title and
   header to 0.6.0; the GUI window report now prints `Console - Nano Core
   0.6.0`.
5. **Self-test check numbering.** Updating from 11 to 14 checks initially
   mislabeled the serial check; labels are now `[11/14]` serial, `[12/14]` user,
   `[13/14]` mouse, `[14/14]` RTC.

## 6. Known limitations

- User mode is intentionally small: one fixed 2 MiB window at
  `0x2000_0000..0x2020_0000`, a four-page user stack, one embedded ELF per
  target, no dynamic linker, no filesystem, no `fork`/`exec`/`waitpid` process
  table and only six system calls. `int 0x80` is used on both targets.
- User buffer checks verify window bounds and mapping, not per-page segment
  read/write permissions. User faults (bad instruction, privileged operation,
  unmapped access) have no dedicated termination path and halt the kernel.
- Legacy kernel paging remains an identity map; only the user window in user
  address spaces is split into 4 KiB pages. There is no NX bit or recoverable
  page fault.
- Modern user address spaces copy kernel PML4 slots and rely on single-CPU
  operation (no TLB shootdown). Intermediate page tables are freed on destroy,
  but huge pages are never split.
- The mouse driver decodes and queues events and its IRQ12 path is verified on
  Modern; nothing consumes the queue yet (no drawn pointer, focus or click
  dispatch). Legacy headless QEMU did not expose an auxiliary mouse device, so
  its hardware IRQ12 path was not exercised; only the decoder self-test ran.
- Keyboard input remains byte-oriented; there is no typed key-event queue,
  modifiers/repeat event API or focus manager.
- The window manager is still three fixed, non-overlapping text windows with
  row-level damage tracking for the two status windows only; no back buffer,
  dragging or widgets.
- RTC is read on demand, with no timezone/DST handling, periodic update, NTP,
  or boot-time latching for monotonic/wall-time correlation. The century byte
  is assumed present or falls back to 20xx.
- Shell has no history, cursor movement or tab completion; diagnostics are
  still COM1-first, and serial transmit is polled.
- Single CPU only; no SMP, ACPI MADT parsing, per-CPU data, USB or PCI
  enumeration. Timers/IRQs are PIT + PIC on Legacy and LAPIC timer + IOAPIC on
  Modern; the PIC/PIT fallback on Modern was not exercised by the matrix.
- The frame allocator covers only the first 4 GiB. Heap growth requires
  physically contiguous frames and is capped at 4 MiB.
- Tested only under QEMU TCG with BIOS (Legacy/Multiboot2, Modern BIOS) and
  OVMF UEFI x64 (Modern). Real hardware, KVM/Hyper-V and Secure Boot are
  untested.

## 7. Recommended next task: Phase 7

1. Turn keyboard scancodes into typed key events (make/release, modifiers,
   repeat), add focus selection and consume the mouse event queue into a drawn
   pointer and window click dispatch.
2. Add user-fault termination (kill task instead of kernel halt), per-task
   permissions and a `waitpid`-like status interface; then support more than
   one embedded program or a small ramfs.
3. Latch the RTC at boot to seed wall time and pair it with monotonic uptime,
   exposing clock queries to user programs.
4. Refine synchronisation and graphics: per-target join queues, a sleeping
   mutex on the wait-queue bitmask, a back buffer with rectangular damage
   regions and movable/overlapping windows.

See `docs/phase5-report.md` for the preceding milestone and `README.md` for the
updated command reference, layout and acceptance test description.
