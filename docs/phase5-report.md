# Nano OS - Phase 5 report

**Milestone:** interrupt-driven input, wait queues with real blocking,
interrupt-safe spinlock, join via wait queue, and a window-manager compositor
with row-level damage tracking
**Date:** 2026-12-16
**Status:** complete and tested on QEMU 11.1.0 (TCG)

This report records what Phase 5 added, how each part was tested, the measured
artifacts and boot times, the defects found during bring-up, and what remains
before Phase 6.

## 1. Deliverables

| Artifact | Description | Size |
| --- | --- | --- |
| `dist/NanoOS-Legacy.iso` | i686 BIOS ISO (El Torito, Limine + Multiboot2) | 792,576 bytes |
| `dist/NanoOS-Modern.iso` | x86-64 BIOS + UEFI x64 ISO (El Torito hybrid) | 9,193,472 bytes |
| `nano-kernel-legacy` | Legacy kernel ELF (i686) | 49,748 bytes |
| `nano-kernel-modern` | Modern kernel ELF (x86-64) | 63,096 bytes |
| `dist/serial-legacy-bios.txt` | Legacy boot log with the full command sequence | 5,379 bytes |
| `dist/serial-modern-bios.txt` | Modern BIOS boot log, same sequence | 7,880 bytes |
| `dist/serial-modern-uefi.txt` | Modern UEFI boot log, same sequence | 10,005 bytes |

Kernel sizes are stripped release builds. Legacy is unchanged in size; Modern
grew by 8,536 bytes, which is the serial receive ring, the wait-queue and
spinlock code, the three-window layout, the status-window caches and the
GUI task.

New or substantially extended code in this phase:

- `kernel/core/src/sync.rs` (new) - `SpinLock<T>` (interrupt-disabling RAII
  guard, `lock`/`try_lock`), `WaitQueue` (one waiter bit per task slot,
  `wait`, `wait_timeout`, `wait_until`, `wake_one`, `wake_all`, counters).
- `kernel/core/src/input.rs` (new) - merged input stream (`COM1` first, then
  PS/2), one global `WaitQueue`, `notify()` from device interrupts,
  `poll_devices()` once per timer tick as a missed-edge fallback with its own
  counter, and per-source byte counters.
- `kernel/core/src/console.rs` - COM1 receive ring fed by the IRQ4 handler,
  `enable_rx_interrupt()`, `has_byte()`, `try_read_byte()` (ring first, then
  the UART FIFO), and `read_line` now calling `input::read()` so the shell task
  blocks instead of spinning.
- `kernel/core/src/keyboard.rs` - `has_byte()` for the wait-queue condition.
- `kernel/core/src/task/mod.rs` - `State::Blocked`, `wait_on` (registers with
  interrupts disabled, re-checks the condition, parks, unregisters on resume),
  `wake`, `join` sleeping on `EXIT_QUEUE`, `finish_current` waking joiners,
  deadline wake-ups for blocked tasks, `count`/`max_tasks`/`info` accessors.
- `kernel/core/src/interrupts/mod.rs` - `route_serial()` (IRQ4 -> vector
  `0x24` through the IOAPIC on Modern or the PIC on Legacy), dispatch of vector
  `0x24` to `console::on_irq` + `input::notify`, vector `0x21` now also notifies
  the wait queue, and the timer's `input::poll_devices` call.
- `kernel/core/src/framebuffer.rs` - rewritten as a text window manager: a
  desktop with a header and footer, three framed windows (Console, System,
  Tasks), per-row caches for the status windows so only changed rows are
  repainted, tail erasure when a status window shrinks, a 200-character line
  buffer and a window self-test.
- `kernel/core/src/shell.rs` - `input`, `uptime` and `gui` commands; help and
  info text updated; `PHASE5 SELFTEST PASS/FAIL` banner.
- `kernel/core/src/selftest.rs` - eleven-check driver (adds the wait-queue
  check).
- `kernel/modern/src/main.rs` - routes IRQ4, enables the UART receive
  interrupt and spawns the background `gui` task (refresh every 10 ticks).
- `kernel/legacy/src/main.rs` - routes IRQ4 and enables the UART receive
  interrupt; no GUI task on Legacy.
- `kernel/core/src/lib.rs`, `Cargo.toml` - version `0.5.0`.
- `scripts/test.ps1` - Phase 5 assertions (11 checks, new commands, serial IRQ
  route and window-manager checks).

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
build is warning-free for the Nano OS crates; the only Cargo notice is the
upstream `core` future-incompatibility report.

## 3. Test matrix and results

Command:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/test.ps1
```

For every case the harness opens QEMU's COM1 on a loopback TCP socket, waits for
`nano> `, sends `selftest`, `display`, `keyboard`, `input`, `uptime`, `tasks`,
`yield`, `sleep` and `exit`, types on the emulated keyboard where asked,
captures the full serial log, and checks the QEMU exit code and required
strings.

| # | Edition | Firmware | Architecture | Input exercised | Result |
| --- | --- | --- | --- | --- | --- |
| 1 | Legacy | SeaBIOS | i686 (32-bit) | serial | **PASS** |
| 2 | Modern | SeaBIOS | x86-64 | serial | **PASS** |
| 3 | Modern | UEFI x64 (OVMF) | x86-64 | serial | **PASS** |
| 4 | Legacy | SeaBIOS | i686 | PS/2 via IRQ1/PIC | **PASS** |
| 5 | Modern | SeaBIOS | x86-64 | PS/2 via IRQ1/IOAPIC | **PASS** |

Each case returned QEMU exit code **33** and all eleven self-test checks passed.
The run ended with `=== All Phase 5 tests passed ===`.

Legacy reports the PIC/PIT timer and VGA display:

```text
Nano OS self-test
------------------------------------------------------------
  [1/11] PIC/PIT timer       : PASS (5 ticks observed)
  [2/11] IDT breakpoint      : PASS (int3 returned)
  [3/11] frame allocator     : PASS (8 frames, pattern verified, freed, reused)
  [4/11] paging              : PASS (PAE, 4 GiB identity, 2 MiB pages)
  [5/11] heap allocator      : PASS (32 + 1024 + 4096 + 16384 B, alignment verified, balanced)
  [6/11] context switch      : PASS (A: 5 runs/4 loops, B: 5 runs/4 loops, reclaimed)
  [7/11] sleep/wakeup        : PASS (slept 6 ticks, 2 schedules, reclaimed)
  [8/11] wait queue          : PASS (blocked 2 ticks, 1 wakeup, reclaimed)
  [9/11] keyboard input      : PASS (scancode decode, shift, caps, ring ok)
  [10/11] display console     : PASS (VGA text 80x25, cell ok)
  [11/11] serial console     : PASS (command received)
PHASE5 SELFTEST PASS
```

Modern differs in five lines:

```text
  [1/11] APIC timer          : PASS (5 ticks observed)
  [4/11] paging              : PASS (4-level, kernel mapped, scratch page mapped/unmapped)
  [8/11] wait queue          : PASS (blocked 3 ticks, 1 wakeup, reclaimed)
  [10/11] display windows    : PASS (1280x800 @ 32 bpp, 3 windows, 116x45 console, 7 then 0 redraws, pixel ok)
  [11/11] serial console     : PASS (command received)
```

The wait-queue check is real blocking: a task is spawned that calls
`WAIT_TEST.wait()`, the harness sleeps two ticks, confirms the waiter bit is
registered, wakes exactly one task, joins the waiter and verifies that it blocked
for at least two ticks, ran exactly twice (once to enter the wait, once to
resume) and that `reap` released its stack.

The image-builder unit suite is unchanged and still passes (`9 passed; 0
failed`).

### Measured boot wall time

Single samples on one host, headless, including QEMU startup and shutdown:

| Configuration | Boot + `exit` | Boot + `selftest` + `exit` |
| --- | --- | --- |
| Legacy / BIOS | 2.31 s | 2.71 s |
| Modern / BIOS | 2.83 s | 3.28 s |
| Modern / UEFI | 6.08 s | 6.67 s |

### Measured input behaviour

Every command in the Phase 5 matrix arrived over COM1 and was consumed through
the receive ring, not by polling the UART FIFO:

```text
nano> input
  Input       : 29 serial bytes, 0 keyboard bytes
  Wait queue  : 0 waiters (mask 0b00000000), 4 blocks, 4 wakeups (0 from timer polls)
  COM1 ring   : 29 bytes received by IRQ4, 0 dropped
```

`0 from timer polls` on both editions proves that IRQ4 (PIC on Legacy, IOAPIC
pin 4 on Modern) and the wait-queue wake-up path delivered every byte; the
timer's fallback never had to fire. The PS/2 harness cases type `help<CR>` and
`sleep 3<CR>` through QEMU's monitor; the serial log shows the echoed command and
its output, so IRQ1, the decoder, the line editor and the blocking input read
all work together.

### Measured GUI behaviour

On Modern the `gui` task refreshes the two status windows every 10 ticks. After
a one-second sleep:

```text
nano> sleep 100
  Slept: 100 ticks requested, 100 observed, awake
nano> display
  Display     : framebuffer 0xffff8000fd000000, 1280x800 @ 32 bpp
  Windows     : 3 (console with title bars, borders and row damage)
    [0] Console - Nano Core 0.5.0    at 8,24  116x45 cells
    [1] System                       at 952,24  39x22 cells
    [2] Tasks                        at 952,404  39x22 cells
  Refresh     : 11 frames, 36 row redraws, 195 rows skipped
  Console     : cursor ... scrolls ... font 8x16
```

The `display windows` self-test refreshes twice in a row and requires the
second pass to repaint at most three changed rows while reporting zero or one
changed row in the observed runs (`7 then 0 redraws`). The framebuffer is also
read back: a pixel is written, read and restored, and every window has a
non-empty laid-out cell grid. The full text-mode layout was additionally
inspected visually through a QEMU screendump.

## 4. Observed diagnostics

### Modern (x86-64, BIOS), new sections

```text
Input and display
------------------------------------------------------------
  Keyboard    : controller ready (PS/2, IRQ1, set-2 keyboard, controller translates to set 1)
  Input       : 0 bytes received, 0 characters queued, 0 dropped
  Routing     : PS/2 IRQ1 -> vector 0x21 via IOAPIC
  Serial      : COM1 IRQ4 -> vector 0x24 via IOAPIC, receive interrupt on
  Display     : framebuffer 0xffff8000fd000000, 1280x800 @ 32 bpp
  Windows     : 3 (console with title bars, borders and row damage)
    [0] Console - Nano Core 0.5.0    at 8,24  116x45 cells
    [1] System                       at 952,24  39x22 cells
    [2] Tasks                        at 952,404  39x22 cells
  Refresh     : 0 frames, 0 row redraws, 0 rows skipped
  Console     : cursor 0,0  scrolls 0  font 8x16
  Console area: 116 columns, 45 rows (928x720)

Kernel tasks
------------------------------------------------------------
  Scheduler   : round-robin, quantum 1 tick (10 ms)
  Stacks      : 16 KiB per task (heap), 8 slots
  Blocking    : yield, sleep-until-tick, wait queues, join, reap, idle task
```

### Legacy (i686, BIOS), new sections

```text
Input and display
------------------------------------------------------------
  Keyboard    : controller ready (PS/2, IRQ1, set-2 keyboard, controller translates to set 1)
  Input       : 0 bytes received, 0 characters queued, 0 dropped
  Routing     : PS/2 IRQ1 -> vector 0x21 via PIC
  Serial      : COM1 IRQ4 -> vector 0x24 via PIC, receive interrupt on
  Display     : VGA text 80x25, mirrored

Kernel tasks
------------------------------------------------------------
  Scheduler   : round-robin, quantum 1 tick (10 ms)
  Stacks      : 16 KiB per task (heap), 8 slots
  Blocking    : yield, sleep-until-tick, wait queues, join, reap, idle task
```

### Task table with the shell blocked at the prompt

```text
  Idx  Name        State      Runs
    0  idle        ready        14
  * 1  shell       running      26
    2  gui         ready         6
```

When the shell is waiting for the next serial line its state is `blocked`
and the input wait queue shows `Mask : 00000010` (bit 1, the shell slot), which
is exactly what the System window displays. The console window owns no extra
task: its bytes are painted synchronously from `println!`, so the framebuffer
mirror never lags the serial stream.

## 5. Engineering notes: defects found and fixed

Every item below was observed on the running kernel, not inferred.

1. **Status-window rows were left behind when the window shrank.** The Tasks
   window lists every occupied task slot, so during the self-test it briefly
   held five rows and afterwards three. Row-level damage tracking only repainted
   rows inside the new count, leaving the old separator and two old `Context
   switches:` lines visible. `StatusWindow` now records how many rows were
   painted and clears any tail rows that the new composition no longer covers
   (verified by QEMU screendump after the fix).
2. **Scrolling used `copy_nonoverlapping` on overlapping rows.** The console
   scroll copies each row one cell height upward; source and destination
   regions overlap, which is undefined behaviour. Replaced with `ptr::copy`.
   The scroll also left `console.row` past the last row so the block cursor was
   drawn outside the content area; `scroll_console` now pins the row to the
   last line.
3. **The status line builder truncated long lines at 56 characters.** The
   footer ends in `... 1280x800x32 bpp | row-damage refresh`, and the first
   visual check showed it cut off after `1280`. `LINE_CAPACITY` is now 200
   (96 lines of 201 bytes of static state in total).
4. **The uptime line wrapped onto two rows.** `Uptime : 0` and `seconds` were
   built by two separate `add` calls, so `seconds` appeared on its own line.
   The uptime row is now composed as one `Line`.
5. **`Waiters` displayed the wait-queue bitmask instead of the waiter count.**
   When one task (slot 1) was blocked the status showed `Waiters : 2`, which
   was the mask `0b10` treated as a count. `input::stats` now stores the
   popcount in `waiters` and keeps the raw `mask` as a separate diagnostic
   field, which is what the window prints below `Waiters`.
6. **Test expectation for the display check was edition-specific.** The common
   Phase 5 expectation list required `display console : PASS`, which only
   Legacy prints now that Modern reports `display windows : PASS`. The matrix
   failed on both Modern cases until the assertion was split per edition.
7. **Compiler warnings from the rewrite.** Six items left over from the old
   console (`DIM_TEXT`, `write_decimal`, `Line::clear`, `Console::enabled`,
   `window()` and `console_newline`) were unused after the window manager
   rewrite and were removed. The build is warning-free again.

Design notes:

- **Lost-wakeup window is closed by construction.** `wait_on` disables
  interrupts, registers the task's bit in the queue, evaluates the condition
  with interrupts still disabled, and only then marks the task `Blocked` and
  re-enables interrupts. A producer (device IRQ) that stores data and calls
  `notify()` (which runs `wake_all`) can therefore not slip between the
  emptiness check and the park. The task re-checks its state with volatile
  reads after each `hlt`, and unregisters when it resumes.
- **Wake-up never switches directly.** `wake` only changes `Blocked` to `Ready`
  and clears the deadline; the scheduler picks the task at the next timer tick
  or forced switch, which keeps interrupt handlers short and re-entrancy safe.
- **The spinlock is an interrupt-disable lock.** With a single CPU and
  preemptive timer IRQs, holding a plain spinlock without masking interrupts
  could deadlock if the timer interrupted the holder and another task spun.
  `SpinLock` saves `IF`, disables interrupts for the guard's lifetime and
  restores it on drop, so it is safe from task context and nested use; it is
  not a sleeping mutex and must not be taken in an IRQ handler for a lock a
  task can hold.
- **`join` now parks on `EXIT_QUEUE`.** `finish_current` calls
  `EXIT_QUEUE.wake_all()`, so a joining task consumes no CPU and is woken when
  any task exits; the loop re-checks the target slot because this is a shared
  exit queue and a wake-up may be for a different task. Timeouts still work
  through the task's per-slot `wake_tick`.
- **Input waits on the wait queue.** `input::read` tries both devices, drains
  the keyboard controller once as a fallback, and then sleeps with
  `WAIT.wait_until(has_input)`. `has_input` does not consume bytes, so the
  condition can never disagree with the subsequent `try_read`. The timer's
  `poll_devices` covers a missed IOAPIC edge (the same reason the keyboard
  keeps a `poll()` fallback) and counts any wake-up it caused; the test logs
  show zero timer-driven wakes.
- **The GUI task is a normal scheduled task.** It sleeps 10 ticks and calls
  `framebuffer::refresh()`; it never draws the console (the shell's `println!`
  does that synchronously), so a slow or blocked shell cannot stall status
  refreshing and the idle task still halts the CPU between refreshes.
- **Damage tracking is per row.** Each status window caches the full text of
  every row it painted. `flush_status` compares the new line with the cache,
  redraws only changed rows (background fill + glyphs), skips unchanged rows
  and erases tail rows when the row count shrinks.

## 6. Limitations

- **Input is still byte-oriented.** The input subsystem merges COM1 and PS/2
  into a byte stream; it does not yet produce typed key events with modifiers
  or key-repeat for the window manager. COM1 is served first, so a serial
  flood could starve keyboard bytes; in practice the shell reads both.
- **Keyboard polling fallback remains.** The timer drains the 8042 once per
  tick so a missed IOAPIC edge cannot freeze input. On the tested serial paths
  it never fired, but it exists in the tick handler and costs a port read per
  tick on both editions.
- **Serial transmit is still polled.** Only the UART receive path is
  interrupt-driven; TX-empty interrupts are not used.
- **Wait queues are a bitmask, not FIFO.** `wake_one` always wakes the lowest
  task slot; there are no priorities, no per-waiter timeout objects and no
  fairness guarantee. `wake_all` wakes every registered task.
- **SpinLock is not a sleeping mutex.** It disables interrupts while held, so
  it must only protect short critical sections and must not be acquired in an
  interrupt handler if a task can hold the same lock. There is no separate
  sleeping mutex/condition variable pair.
- **`join` shares one exit queue.** Every task exit wakes every joiner, causing
  spurious wake-ups that are filtered by re-checking the target slot. Only eight
  slots exist, so the cost is bounded.
- **GUI is a static text-window compositor.** Three windows with fixed layout;
  no mouse driver, no focus switching, no window dragging or resizing, no
  widgets and no event routing to windows. The console window is the only
  input target. Windows do not overlap, so there is no z-order compositing or
  clipping; the console repaints per glyph while only the status windows use
  row-level damage tracking.
- **Font and layout are fixed:** one 8x16 font, ASCII only, a console window of
  116x45 cells at 1280x800, status windows of 39x22 cells with 24 text rows.
  Screens below 60x20 cells are rejected by `framebuffer::init`.
- **Framebuffer support assumes Limine's RGB masks.** 32 bpp and 24 bpp are
  accepted by the renderer, but only 32 bpp was exercised by the test matrix;
  16 bpp and palette modes are not supported.
- **No RTC wall clock.** `uptime` and the System window are derived from the
  tick counter (100 Hz) and restart at boot; there is no RTC read or settable
  time.
- **Tasks are still ring-0 kernel threads** sharing one address space; no user
  mode, no syscalls, no per-process page tables, no ELF loader.
- **Eight task slots** (one is the idle task, one is the GUI task, one is the
  shell), fixed 16 KiB heap stacks.
- **Scheduling is strict round-robin** with a 10 ms quantum; no priorities or
  fairness accounting.
- **Legacy paging is an identity map only** (PAE, 2 MiB pages, 4 GiB);
  Modern's mapper reuses Limine's tables and never splits huge pages.
- **One global heap** with no per-CPU caches, no IRQ-context allocation, no
  guard pages and a 4 MiB ceiling.
- **APIC scope unchanged:** single CPU, LAPIC timer, three routed IOAPIC lines
  (IRQ1 keyboard, IRQ4 serial in addition to the LAPIC timer), no ACPI MADT
  parsing, fixed `0xFEE00000`/`0xFEC00000` addresses.
- **ISO writer** supports one flat directory with short uppercase names;
  Legacy still boots through Limine/Multiboot2 rather than GRUB.
- **Tested only under QEMU TCG** (Legacy BIOS, Modern BIOS, Modern UEFI x64);
  real hardware, KVM/Hyper-V and Secure Boot are untested. The QEMU PS/2 and
  16550 models are not physical chips.
- **Memory totals** include firmware-reserved holes, so "Total" is the sum of
  reported regions.

## 7. Recommended next task: Phase 6

Phase 5 made the kernel event-driven and windowed. The next milestone should
cross the privilege boundary and make the GUI interactive:

1. **User mode and system calls (primary goal):** ring-3 code and data
   segments, a per-process page table built on the existing Modern mapper,
   `RSP0` in the TSS for privilege transitions, and a syscall entry path
   (`syscall`/`sysret` on Modern, `int 0x80` on Legacy) with a small table for
   `write`, `exit`, `yield`, `getpid` and `wait`. Load a minimal statically
   linked ELF program from an in-memory initrd so the shell can launch a user
   task as a scheduled task.
2. **Interactive GUI:** PS/2 mouse on IRQ12 (IOAPIC pin 12 / PIC cascade),
   a typed key-event queue with modifiers and key repeat, focus switching
   between windows, and an event queue per window so typed input and clicks
   drive a focused window instead of only the serial shell.
3. **Clock services:** read the CMOS/RTC once at boot to seed wall time, and
   expose monotonic uptime separately.
4. **Synchronisation refinement:** a sleeping mutex built on the existing
   wait-queue bitmask, and per-target join queues to avoid shared exit-queue
   wake-ups.
5. **Back buffer / dirty rectangles:** extend the row-level damage tracking to
   arbitrary overlapping windows and rectangular damage regions.

See [docs/phase4-report.md](phase4-report.md) for Phase 4 details and
[docs/phase3-report.md](phase3-report.md), [docs/phase2-report.md](phase2-report.md)
for earlier phases.
