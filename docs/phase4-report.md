# Nano OS - Phase 4 report

**Milestone:** framebuffer console, PS/2 keyboard, blocking primitives, task
lifecycle and GUI foundation
**Date:** 2026-12-15
**Status:** complete and tested on QEMU 11.1.0 (TCG)

This report records what Phase 4 added, how each part was tested, the measured
artifacts and boot times, the defects found during bring-up, and what remains
before Phase 5.

## 1. Deliverables

| Artifact | Description | Size |
| --- | --- | --- |
| `dist/NanoOS-Legacy.iso` | i686 BIOS ISO (El Torito, Limine + Multiboot2) | 792,576 bytes |
| `dist/NanoOS-Modern.iso` | x86-64 BIOS + UEFI x64 ISO (El Torito hybrid) | 9,185,280 bytes |
| `nano-kernel-legacy` | Legacy kernel ELF (i686) | 49,748 bytes |
| `nano-kernel-modern` | Modern kernel ELF (x86-64) | 54,560 bytes |

Kernel sizes are stripped release builds. Legacy grew by 12,376 bytes and Modern
by 12,456 bytes compared with Phase 3, which is the 8x16 font, the console
renderer, the keyboard driver and the new scheduler paths.

New or substantially extended code in this phase:

- `kernel/core/src/framebuffer.rs` - linear-framebuffer text console: 8x16
  cells, header/footer, scrolling, block cursor and a pixel-readback self-test.
- `kernel/core/src/font8x16.rs` - 95 generated glyphs (ASCII 32-126).
- `scripts/generate-font.ps1` - host-side generator (System.Drawing, Consolas
  12 px) that produced that file; not part of the build.
- `kernel/core/src/keyboard.rs` - 8042 bring-up, scancode-set-1 decoder
  (make/release, shift, caps, `0xE0` prefix), 64-byte lock-free ring, IRQ1
  handler, task-context `poll()`, raw-byte history and counters.
- `kernel/core/src/task/mod.rs` - `Sleeping` state, `wake_tick`, idle task,
  `yield_now`, `sleep_ticks`, `join`, `reap`, `wake_sleepers`, dispatch
  counters and the sleep/wakeup self-test.
- `kernel/core/src/interrupts/apic.rs` - `route_irq(gsi, vector, level)` for
  IOAPIC redirection entries.
- `kernel/core/src/interrupts/mod.rs` - `route_keyboard()`, PIC unmask of IRQ1,
  LAPIC EOI for every delivered vector.
- `kernel/core/src/console.rs` - framebuffer routing for output and a line
  editor that polls COM1 and the PS/2 ring.
- `kernel/core/src/shell.rs` - `display`, `keyboard [clear]`, `sleep [n]` and
  `yield` commands, updated `help`/`info` and the `PHASE4 SELFTEST` banner.
- `kernel/core/src/selftest.rs` - ten-check driver.
- `scripts/run-qemu.ps1` - `-SendKeys` path that types into the emulated PS/2
  keyboard through QMP (`human-monitor-command` -> `sendkey`).
- `scripts/test.ps1` - Phase 4 acceptance matrix including two keyboard cases.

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
font generator is a development-time convenience; the kernel only compiles the
generated Rust table.

## 3. Test matrix and results

Command:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/test.ps1
```

For every case the harness opens QEMU's COM1 on a loopback TCP socket, waits for
`nano> `, sends the commands, types on the emulated keyboard when asked,
captures the full serial log, and checks the QEMU exit code and required
strings.

| # | Edition | Firmware | Architecture | Input exercised | Result |
| --- | --- | --- | --- | --- | --- |
| 1 | Legacy | SeaBIOS | i686 (32-bit) | serial | **PASS** |
| 2 | Modern | SeaBIOS | x86-64 | serial | **PASS** |
| 3 | Modern | UEFI x64 (OVMF) | x86-64 | serial | **PASS** |
| 4 | Legacy | SeaBIOS | i686 | PS/2 via IRQ1/PIC | **PASS** |
| 5 | Modern | SeaBIOS | x86-64 | PS/2 via IRQ1/IOAPIC | **PASS** |

Each case returned QEMU exit code **33** and all ten self-test checks passed.
Legacy reports the PIC/PIT timer and VGA display:

```text
Nano OS self-test
------------------------------------------------------------
  [1/10] PIC/PIT timer       : PASS (5 ticks observed)
  [2/10] IDT breakpoint      : PASS (int3 returned)
  [3/10] frame allocator     : PASS (8 frames, pattern verified, freed, reused)
  [4/10] paging              : PASS (PAE, 4 GiB identity, 2 MiB pages)
  [5/10] heap allocator      : PASS (32 + 1024 + 4096 + 16384 B, alignment verified, balanced)
  [6/10] context switch      : PASS (A: 5 runs/4 loops, B: 5 runs/4 loops, reclaimed)
  [7/10] sleep/wakeup        : PASS (slept 6 ticks, 2 schedules, reclaimed)
  [8/10] keyboard input      : PASS (scancode decode, shift, caps, ring ok)
  [9/10] display console     : PASS (VGA text 80x25, cell ok)
  [10/10] serial console     : PASS (command received)
PHASE4 SELFTEST PASS
```

Modern differs in three lines:

```text
  [1/10] APIC timer          : PASS (5 ticks observed)
  [4/10] paging              : PASS (4-level, kernel mapped, scratch page mapped/unmapped)
  [9/10] display console     : PASS (1280x800 @ 32 bpp, 160x50 cells, 72 scrolls, pixel ok)
```

(The scroll counter depends on how much output preceded the test; the geometry,
cell grid and `pixel ok` are stable.)

The image-builder unit suite is unchanged and still passes (`9 passed; 0
failed`).

### Measured boot wall time

Single samples on one host, headless, including QEMU startup and shutdown:

| Configuration | Boot + `exit` | Boot + `selftest` + `tasks` + `exit` |
| --- | --- | --- |
| Legacy / BIOS | 2.40 s | 4.20 s |
| Modern / BIOS | 3.12 s | 4.95 s |
| Modern / UEFI | 5.93 s | 7.80 s |

The self-test now waits on real timer ticks (5-tick timer sample, 6-tick sleep,
scheduled counter tasks), so the second column is dominated by genuine sleeps
rather than by rendering. The UEFI case still includes OVMF firmware startup.

### Measured input behaviour

`keyboard` after typing `help` followed by Enter on the emulated PS/2 keyboard
(nothing sent over serial):

```text
  Keyboard    : controller ready (PS/2, IRQ1, set-2 keyboard, controller translates to set 1)
  Input       : 10 bytes received, 5 characters queued, 0 dropped
  Raw bytes   : 23 A3 12 92 26 A6 19 99 1C 9C
```

That is `h e l p <CR>`: every character produced a make code and its release
code (`0x80 | code`), the set-1 codes match the expected scan codes
(`0x23 0x12 0x26 0x19 0x1C`), and nothing was dropped. A full line typed through
the harness (`help<CR>`, `sleep 3<CR>`, `yield<CR>`) executes as if it had
arrived over serial:

```text
nano> sleep 3
  Slept: 3 ticks requested, 3 observed, awake
```

## 4. Observed diagnostics

### Modern (x86-64, BIOS), new sections

```text
Graphics / address space
------------------------------------------------------------
  Framebuffer : 0xffff8000fd000000  1280x800  32 bpp  pitch 5120
  Colour model: memory model 1, RGB masks 8/8/8 shifts 16/8/0
  Nano GUI console owns this framebuffer (8x16 text cells).
  Kernel      : physical 0x000000000ff03000, virtual 0xffffffff80000000

Input and display
------------------------------------------------------------
  Keyboard    : controller ready (PS/2, IRQ1, set-2 keyboard, controller translates to set 1)
  Input       : 0 bytes received, 0 characters queued, 0 dropped
  Routing     : PS/2 IRQ1 -> vector 0x21 via IOAPIC
  Display     : framebuffer 0xffff8000fd000000, 1280x800 @ 32 bpp, 160x50 cells
  Console     : cursor 23,48  scrolls 50  font 8x16

Kernel tasks
------------------------------------------------------------
  Scheduler   : round-robin, quantum 1 tick (10 ms)
  Stacks      : 16 KiB per task (heap), 8 slots
  Blocking    : yield, sleep-until-tick, join, reap, idle task
```

### Legacy (i686, BIOS), new sections

```text
Input and display
------------------------------------------------------------
  Keyboard    : controller ready (PS/2, IRQ1, set-2 keyboard, controller translates to set 1)
  Input       : 0 bytes received, 0 characters queued, 0 dropped
  Routing     : PS/2 IRQ1 -> vector 0x21 via PIC
  Display     : VGA text 80x25, mirrored

Kernel tasks
------------------------------------------------------------
  Scheduler   : round-robin, quantum 1 tick (10 ms)
  Stacks      : 16 KiB per task (heap), 8 slots
  Blocking    : yield, sleep-until-tick, join, reap, idle task
```

### Modern (x86-64, UEFI x64)

Reports `Firmware: UEFI 64-bit`, `Display: linear framebuffer console`, 51,956
frames (202.9 MiB, lower than BIOS because OVMF keeps more memory), framebuffer
at `0xffff800080000000`, and the same ten passing checks.

### Task table with the idle task

```text
Kernel tasks
------------------------------------------------------------
  Idx  Name        State      Runs
    0  idle        ready        23
  * 1  shell       running      32
  Dispatch    : 96 timer entries, 67 context switches
```

## 5. Engineering notes: defects found and fixed

Every item below was observed on the running kernel, not inferred.

1. **`hlt` was declared `nomem`.** The idle and sleep loops use
   `hlt` + a volatile state read. With `nomem` on the `asm!` block, LLVM hoisted
   the state read out of the loop, so a woken task never re-checked its state
   and the CPU stayed halted. The block no longer claims `nomem`, and the state is
   read through a volatile pointer.
2. **`select_next` wrapped back to the caller.** The search range was
   `1..=MAX_TASKS`, which includes slot 0, so when only the caller was ready the
   scheduler selected itself and never ran the idle task. The range is now
   `1..MAX_TASKS`, and the idle slot is chosen explicitly when nothing else is
   runnable.
3. **Level-triggered IRQ1 wedged the guest.** The 8042 holds its output line
   asserted while its buffer is full, so a level-triggered IOAPIC entry re-fires
   forever unless the handler drains *and* the line drops before EOI. With
   QEMU's model the entry re-delivered before the handler returned and no prompt
   was ever printed. The keyboard entry is now edge-triggered, like the 8259
   wiring, and `poll()` covers a lost edge.
4. **IRQ1 never sent a LAPIC EOI.** `dispatch` only acknowledged vector 32, so
   the first keypress left `0x21` in service and blocked the timer and everything
   at equal or lower priority: the shell froze after one character. QEMU's `-d
   int` log made this obvious (one `INT=0x21`, then 36 `INT=0x20` and nothing
   else). Every delivered legacy vector is now EOId through the LAPIC when the
   APIC is active, and through the PIC otherwise.
5. **The polling fallback duplicated the first character.** `poll()` checked the
   status port, and the IRQ handler could fire between that check and the data
   read, so both consumers decoded the same byte. `poll()` now masks interrupts
   for the whole drain.
6. **Reprogramming the keyboard into native set 1 broke decoding.** Sending
   `0xF0 0x01`/`0xF4` to the keyboard left QEMU's controller in a state where
   subsequent keys were lost or misdecoded (`n2nd#A` for `nano help`). The driver
   no longer reprograms the scan-code set: it keeps the firmware's set-2 keyboard
   plus controller translation to set 1, and only re-enables the port and IRQ1.
7. **Harness key timing.** `sendkey` with a 30 ms hold and 45 ms gap dropped keys
   under TCG. The harness now sends a tap with a 60 ms inter-key delay and lets
   QEMU consume the last key before closing the monitor socket.

Other implementation points worth recording:

- **Console is a pure renderer.** `framebuffer::put_byte` handles `\n`, `\r`,
  tab, backspace, three foreground colours and scrolls a whole row at a time; it
  draws a filled block cursor cell after each write and never allocates. Serial
  output is still authoritative, so every test reads COM1 and the screen is a
  mirror.
- **Font generation is host-side.** `scripts/generate-font.ps1` rasterises
  Consolas 12 px into 8x16 cells and emits 95 `[u8; 16]` rows; the kernel only
  ships the array.
- **Keyboard ring is lock-free.** A 64-entry ring with atomic head/tail indices
  and three 32-bit counters (received, pushed, dropped) lets the IRQ push and the
  shell pop without disabling interrupts, except in the deliberate `poll()`
  critical section.
- **Sleep is a scheduler state, not a spin.** `sleep_ticks` records
  `wake_tick = ticks + n`, marks the task `Sleeping` and yields. The timer handler
  calls `wake_sleepers` before selecting the next task, so the sleeping task is
  not runnable until then.
- **`join`/`reap` release stacks.** `join` spins (yielding) until a task is
  `Finished`; `reap` frees the stack and clears the slot, which is what the
  self-test uses to prove reclamation.
- **IRQ1 is routed after the drivers are up.** `route_keyboard()` runs once the
  8042 is initialised, so no interrupt arrives before the ring exists. On Modern
  it programs IOAPIC pin 1 to vector `0x21` and leaves the 8259 masked; on Legacy
  it unmasks the PIC line.

## 6. Limitations

- **Keyboard input has two paths.** IRQ1 is the primary path and `poll()` from
  `read_line` is the fallback. The fallback is what makes input reliable under
  QEMU's edge semantics, but it means a character can be decoded from task
  context rather than interrupt context.
- **The shell input loop busy-polls.** `read_line` polls COM1 and the PS/2 ring
  with `spin_loop` so no UART byte is lost, and relies on the timer to preempt
  the task. There is no UART receive interrupt and no wait queue.
- **Output waits on polling, not interrupts.** Serial TX is still
  polled-transmit; there is no TX-empty interrupt.
- **Console capabilities are fixed.** 8x16 cells, one font size, three
  foreground colours, no background colours, no bold/underline, no unicode. The
  Legacy path writes VGA text memory directly and cannot scroll outside the
  hardware's 80x25.
- **Framebuffer support assumes the generic case.** The renderer requires
  32 bpp with the RGB masks reported by Limine; 16/24 bpp modes, palette modes
  and pitch smaller than width are not handled.
- **Tasks are still kernel threads.** Ring 0, one address space, no isolation,
  no per-task page table.
- **Eight task slots**, 16 KiB heap stack each. `join` spins with `yield`
  instead of blocking on a wait queue, so a joined task is re-scheduled while
  its parent waits.
- **Scheduling is strict round-robin** with a 10 ms quantum. There are no
  priorities, no fairness accounting, and the idle task is a `hlt` loop.
- **One global heap**, no per-CPU caches, no allocation from interrupt context,
  no guard pages, 4 MiB ceiling, growth needs physically contiguous frames.
- **APIC scope.** Single CPU, LAPIC timer, one routed IOAPIC line (IRQ1). No ACPI
  MADT parsing, so ISA IRQ numbers are used directly as GSIs and
  `0xFEE00000`/`0xFEC00000` are assumed.
- **No user mode, no GUI widgets.** The "GUI foundation" is a text console that
  owns the framebuffer; there is no compositor, window manager or event loop.
- **Legacy paging is an identity map only**, and Modern still reuses Limine's
  page tables without splitting huge pages.
- The frame allocator manages only the first 4 GiB of physical address space.
- Single CPU. No SMP, per-CPU data or CPU hotplug.
- Legacy `#DF` recovery is limited because the 32-bit TSS has no IST.
- The shell supports backspace and a 127-character line; no history, cursor
  movement or tab completion.
- The ISO writer supports one flat directory with short uppercase names.
- Tested only under QEMU TCG. Real hardware, KVM/Hyper-V and Secure Boot are
  untested; Secure Boot is unsupported. The QEMU PS/2 controller is not a
  physical i8042, so the polling fallback in particular deserves a real-hardware
  retest.
- Legacy still boots through Limine/Multiboot2 rather than GRUB; GRUB is not part
  of the build and was not tested.

## 7. Recommended next task: Phase 5

Phase 4 made the kernel interactive. The next milestone should make it
structured:

1. **Event-driven input:** add a UART receive interrupt and a wait queue so
   `read_line` blocks instead of polling, and route keyboard events to a small
   input subsystem with modifiers and key repeat.
2. **Real GUI foundation:** a compositor with rectangular damage tracking, a
   text widget separate from the framebuffer driver, and multiple windows.
3. **Wait queues and synchronisation:** mutex/spinlock, condition-style waits,
   and `join` that blocks on a wait queue instead of spinning.
4. **Per-process address spaces and user mode:** ring-3 entry, syscalls, and a
   separate page table per process, which is also the prerequisite for real
   isolation.
5. **Timer and clock services:** monotonic uptime, a settable tick divisor and
   RTC wall-clock reads.

See [docs/phase3-report.md](phase3-report.md) and
[docs/phase2-report.md](phase2-report.md) for earlier phases.
