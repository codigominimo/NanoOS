# Nano OS - Phase 9 report

## 1. Objective

Phase 9 implemented a bounded, testable subset of the Phase 8
recommendations: it replaced the shared exit queue with per-task join queues,
added a sleeping mutex, made the wall clock resynchronise with 64-bit and
sub-second services, turned the GUI key buffers into per-window line editors
and moved serial transmit onto the IRQ4 THRE path:

- Give every task slot its own exit wait queue so `join`/`wait_child` sleep
  only on the target and completion wakes only that queue.
- Add `SleepMutex<T>` built on the wait-queue bitmask, with interrupt-safe
  unlock/wakeup, no-timeout sleeping wait and lock/block/wakeup counters,
  verified by a contended two-worker self-test.
- Re-read the CMOS RTC at elapsed-second boundaries from the timer tick,
  maintain a monotonic non-decreasing offset, add a 64-bit tick counter and
  sub-second 64-bit millisecond wall time, and expose system call 12
  `clock_ms` (with a real 64-bit return on i686 via `edx:eax`).
- Consume focused-window keys with a 32-byte per-window line editor
  (insert, Backspace, Delete, Left/Right/Home/End, Tab, Escape, Enter commit)
  and expose one committed line through `framebuffer::take_line`.
- Transmit serial output through a 4096-byte ring and the 16550 THRE
  interrupt, with bounded polled fallbacks for early/masked contexts and
  `flush_tx()` before halt/exit.
- Complete multi-key held-repeat tracking with separate normal and extended
  held-key bitmaps.
- Bump the system to 0.9.0, keep the 15-check self-test (extending checks 8,
  9, 10, 11, 12 and 14), update the shell diagnostics, the acceptance script
  and the documentation.

The two targets and boot paths remain independent:

| Image | Architecture | Firmware / boot protocol |
| --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 | BIOS / Multiboot2 (Limine 12.11.3) |
| `NanoOS-Modern.iso` | x86-64 | BIOS and UEFI x64 / Limine protocol (revision 6) |

## 2. What was implemented

### 2.1 Per-task joins and exit queues

- `kernel/core/src/task/mod.rs` replaced the single `EXIT_QUEUE` with
  `EXIT_QUEUES: [WaitQueue; MAX_TASKS]`, one per slot, and added per-slot
  `exit_queue_stats(index) -> Option<(u32, u32)>` returning block and wakeup
  counts for the wait-queue self-test.
- `join(index, timeout)` validates the slot, sleeps on the target slot's own
  queue with a deadline, re-checks the finished state and returns whether the
  task finished; `wait_child(pid, timeout)` checks the parent relationship,
  calls `join`, collects the status and reaps.
- `finish_slot`, `finish_current`, `finish_user` and
  `terminate_user_fault` store the exit status in the target slot and wake
  only that slot's exit queue; other tasks' joiners are no longer woken
  spuriously.
- The wait-queue self-test (check 8) now exercises per-task join counters and
  a contended `SleepMutex` in two spawned worker tasks; the check prints
  `per-task join, sleeping mutex ok`.

### 2.2 Sleeping mutex

- `kernel/core/src/sync.rs` added `SleepMutex<T: Send>` with:
  - an `AtomicBool` lock flag, an internal `WaitQueue` and three atomic
    counters (`locks`, `blocks`, `wakeups`);
  - `lock()` tries the flag first and, on contention with interrupts already
    enabled, registers on the wait queue with interrupts disabled, re-checks
    the condition, and calls `wait_until(|| !locked)` (no timeout) so the CPU
    sleeps rather than spinning;
  - `SleepMutexGuard` whose `Drop` stores `locked = false` and calls
    `wake_one()` as one interrupt-safe step before restoring the previous
    interrupt state;
  - `stats() -> (u32, u32, u32)` for tests and diagnostics.
- The holder keeps interrupts enabled while holding the mutex. Calling `lock`
  with interrupts disabled cannot sleep, so that path spins by design; the
  intended context is a task with interrupts enabled.
- The wait-queue self-test spawns two workers that lock the mutex, sleep
  inside the critical section and unlock; the check requires two lock
  acquisitions, at least one blocked wait and at least one wakeup, with both
  worker stacks reclaimed.

### 2.3 Clock resync, 64-bit ticks and millisecond time

- `kernel/core/src/rtc.rs` was rewritten around bounded/blocking-free reads:
  - `now()` retries up to four passes, polling status-A UIP up to 1,000,000
    times before each read and requiring two matching, valid double-reads.
  - `try_now()` is non-blocking: it takes the CMOS lock and returns `None`
    immediately if UIP is set before or between the two reads or the reads
    disagree, without spinning; selecting a register masks NMI via index bit
    7. Busy or unstable reads in the timer path are counted as busy skips.
  - `init()` latches the boot reading at tick 0 and marks the RTC present.
  - `on_tick()` is called from the timer tick; once per elapsed second it
    calls `try_now()` and adjusts a monotonic non-decreasing offset (in
    seconds) so correlated wall time tracks the CMOS clock without moving
    backwards. `resync_now()` forces a blocking read and records a resync.
  - Wall time is computed as a 64-bit millisecond epoch (split `AtomicU32`
    low/high storage, because i686 has no `AtomicU64`), with
    `correlated_seconds()`, `correlated_millis()`, `wall_parts()` and
    `correlated_now()` services; `wall_stats()` exposes reads, offset
    increases, lagging reads and busy skips.
- `kernel/core/src/interrupts/mod.rs` added a 64-bit tick counter
  (`TICKS_HIGH`/`ticks64()`), an overflow-aware `on_timer_tick()` and calls
  `rtc::on_tick()` on every timer interrupt before input device polling and
  task scheduling.
- `clock` now prints `Boot wall`, `Correlated` (including the monotonic
  offset), `Wall clock`, `Epoch` (syscall 11), `Wall time` with milliseconds
  and the 64-bit tick count, `Subsecond` epoch milliseconds (syscall 12),
  `Resync` counters and `Monotonic`.
- Self-test check 14 requires a valid CMOS RTC date/time, the boot latch, the
  correlated time not earlier than the latch, a successful synchronous
  `resync_now()` recorded in the resync counter, a millisecond value in
  `0..1000` with `correlated_millis()` available, and a positive 64-bit tick
  count. Zero lagging reads and zero busy skips are observed in the test logs,
  not hard self-test requirements.

### 2.4 System call 12 (`clock_ms`) and 64-bit return on i686

- `kernel/core/src/user.rs` added `SYS_CLOCK_MS = 12`, the clock_ms call
  counter and last-value split 64-bit storage; `user::print_status` prints the
  `clock_ms` count and last value in `User launch :` and adds it to the total
  syscall count on check 12.
- `kernel/core/src/interrupts/x86.rs` now writes the high 32 bits of a
  syscall result to the saved `edx` (`eax` keeps the low half).
  `kernel/user/src/main.rs`'s i686 `syscall3` wrapper was changed to an
  `inlateout("edx")` pair and reassembles `edx:eax` into `i64`; x86-64 already
  returns the full 64-bit `rax`.
- The embedded ring-3 program prints `clock_ms service: milliseconds since
  2000 = ...` and exits 1 if either clock service is negative. Its integer
  formatter was changed to a true `u64` writer (`write_u64`) so the 32-bit
  build no longer truncates values through `usize`.
- Self-test check 12 now also requires at least one `clock_ms` call and a
  positive 64-bit result.

### 2.5 GUI key line editing

- `kernel/core/src/framebuffer.rs` replaced the flat 16-byte key buffers with
  a per-window `WindowKeys` line editor (`ROUTED_KEY_CAPACITY = 32`):
  - printable keys insert at the cursor; Backspace and Delete remove
    characters; extended Left/Right/Home/End move the cursor; Tab inserts
    spaces to the next four-column stop; Escape clears the line; Enter
    commits the line into a single per-window committed slot and resets the
    editor;
  - per-window counters track routed keys, editing actions, committed lines
    and consumed lines plus the last key and last submitted length;
  - `framebuffer::take_line(window) -> Option<EditedLine>` collects the
    committed line once (marks it consumed) and returns `None` when there is
    no uncollected line.
- `apply_key_event` keeps `Alt+Left`/`Alt+Right` focus cycling and excludes
  Ctrl/Alt chords from text routing. `mouse` and `display` print a
  `GUI edit    :` line with the focused window's line length/capacity, cursor,
  edits, committed/consumed counts and last submit length.
- The Modern `display windows` self-test now performs a synthetic click in
  another window and feeds an 8-event editing sequence (`h`, `i`, Backspace,
  `!`, Left, `e`, Delete, Enter), requiring the committed line to be exactly
  `he`, collected once and then absent, with routed/edits/committed/consumed
  counters and an empty editor afterwards. The check prints `key edit ok`.
- With real PS/2 input (`help<CR>`), the console line editor commits the
  4-byte line `help`; `mouse` reports `GUI edit : focus 0 line 0/32 cursor 0,
  0 edits, 1 committed, 0 consumed, last submit 4 bytes`.

### 2.6 Interrupt-driven serial transmit

- `kernel/core/src/console.rs` added a 4096-byte TX ring with `TxStats`
  counters (`queued`, `sent_irq`, `sent_polled`, `irqs`, `pending`,
  `high_water`) and `tx_stats()`.
- `enable_rx_interrupt()` now enables IER `0x01` and sets `TX_ENABLED`; after
  that point bytes are queued into the TX ring. Pushing into an empty ring
  enables the THRE interrupt (IER bit 1 = `0x02`, giving IER `0x03` with RX).
- The IRQ4 handler (`on_irq`) loops on IIR, dispatches by interrupt ID and
  splits `tx_irq()` from `rx_irq()`. `tx_irq()` sends queued bytes while THRE
  is set and, when the ring becomes empty, writes IER back to RX-only;
  `rx_irq()` drains the FIFO into the existing RX ring and notifies input.
- Early output (before interrupts are enabled), output with interrupts masked
  (fault shutdown, early panic) and ring-full waits use a bounded polled
  fallback (`poll_tx_drain`) so a missing UART or misrouted IRQ cannot hang
  the kernel.
- `console::flush_tx()` drains the ring (polling if needed) and waits a
  bounded time for THRE; `nano_core::halt()` and `test_exit()` call it before
  halting/exiting.
- `input` prints `COM1 TX : ... queued, ... sent by THRE IRQ, ... polled, ...
  THRE interrupts, ... pending, high water ...`.
- Self-test check 11 (`console::run_serial_selftest`) requires at least one
  received byte, zero dropped RX bytes, IRQ TX enabled, at least one TX byte
  sent through the IRQ path and at least one THRE interrupt; it prints the
  pending count (observed `0 pending`) as a diagnostic.

### 2.7 Multi-key held-repeat tracking

- `kernel/core/src/keyboard.rs`'s `Decoder` now keeps 128-bit held-key
  bitmaps for normal and `0xE0` extended codes (as two `u64` halves each, to
  stay simple on i686). A make event for a key already marked held is flagged
  `repeat`; releases clear the bit. The self-test feeds overlapping held keys
  and exercises auto-repeat on a second key while another key is still down;
  check 9 prints `multi-key repeat`.

### 2.8 Version, shell, self-test and acceptance script

- Version 0.9.0 in `Cargo.toml`, `nano-core::VERSION`, both kernel banners,
  `Nano Core 0.9.0` boot key/value, framebuffer header and Console window
  title.
- Boot phase line: `Phase 9 - per-task joins, sleeping mutex, clock resync,
  GUI key editing and IRQ serial TX`; both kernels print
  `Nano OS Phase 9 ready`.
- Shell success/failure strings are `PHASE9 SELFTEST PASS/FAIL`; help and
  command descriptions mention per-task exit queues, the sleeping mutex,
  COM1 RX/TX rings, line-editor state and the resynced 64-bit clock.
- Self-test count remains 15; checks 8, 9, 10, 11, 12 and 14 were extended
  inside the existing numbering.
- `scripts/test.ps1` now expects the Phase 9 banner/version, `PHASE9 SELFTEST
  PASS`, `per-task join, sleeping mutex ok`, `multi-key repeat`, `key edit
  ok`, `COM1 TX`, the new clock fields (`Wall time`, `Subsecond`, `Resync`,
  `clock_ms syscall 12`, `resync ok`), the updated help lines, the serial TX
  boot line, and the Modern keyboard case's committed-line proof
  (`1 committed, ... last submit 4 bytes`).

## 3. Files touched

- Modified: `Cargo.toml`, `Cargo.lock`, `kernel/core/src/lib.rs`,
  `kernel/core/src/boot.rs`, `kernel/core/src/sync.rs`,
  `kernel/core/src/console.rs`, `kernel/core/src/interrupts/mod.rs`,
  `kernel/core/src/interrupts/x86.rs`, `kernel/core/src/rtc.rs`,
  `kernel/core/src/task/mod.rs`, `kernel/core/src/keyboard.rs`,
  `kernel/core/src/framebuffer.rs`, `kernel/core/src/user.rs`,
  `kernel/user/src/main.rs`, `kernel/core/src/shell.rs`,
  `kernel/core/src/selftest.rs`, `kernel/legacy/src/main.rs`,
  `kernel/modern/src/main.rs`, `scripts/test.ps1`, `README.md`.
- New: `docs/phase9-report.md`.
- Regenerated: `dist/NanoOS-Legacy.iso`, `dist/NanoOS-Modern.iso` and the
  three `dist/serial-*.txt` logs (fresh Phase 9 full-command runs).
- No changes were needed in `scripts/build.ps1`, `scripts/run-qemu.ps1` or the
  image builder sources beyond the workspace version.

## 4. Verification

### 4.1 Build and unit tests

`powershell -ExecutionPolicy Bypass -File scripts/build.ps1` completed with
exit code 0 and produced both ISOs. The only Cargo warning is the usual
future-incompatibility note for `core` built through `-Z build-std`.

`cargo test -p nano-image-builder --release` passed all 9 unit tests
(exit code 0).

### 4.2 Acceptance matrix

`powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` ran the
six QEMU cases after the final `scripts/test.ps1` update and reported
`=== All Phase 9 tests passed ===` (6/6, exit code 0):

| Case | Edition / firmware | Input under test | Result |
| --- | --- | --- | --- |
| 1 | Legacy / BIOS | COM1 command sequence | PASS, exit 33 |
| 2 | Modern / BIOS | COM1 command sequence | PASS, exit 33 |
| 3 | Modern / UEFI x64 | COM1 command sequence | PASS, exit 33 |
| 4 | Legacy / BIOS | PS/2 keyboard via monitor `sendkey` | PASS, exit 33 |
| 5 | Modern / BIOS | PS/2 keyboard via monitor `sendkey`, then `mouse` | PASS, exit 33 |
| 6 | Modern / BIOS | PS/2 mouse moves/click via monitor, then `mouse` | PASS, exit 33 |

The first three cases sent `selftest`, `display`, `keyboard`, `input`, `mouse`,
`clock`, `user`, `uptime`, `tasks`, `yield`, `sleep` and `exit`, and verified
all fifteen self-test lines, `PHASE9 SELFTEST PASS`, the per-task join/sleeping
mutex and multi-key repeat messages, the GUI editor result `key edit ok`,
`COM1 TX`, `Wall time`/`Subsecond`/`Resync`, the clock_ms user output, CR2
`0x20200000` in both `[FAULT]` and `User faults`, `User launch`, `Epoch`, the
task table and no `SELFTEST FAIL`.

### 4.3 Self-test results

All fifteen checks passed on Legacy/BIOS, Modern/BIOS and Modern/UEFI. Key
Phase 9 check lines from the fresh Modern/BIOS serial log:

```text
  [8/15] wait queue          : PASS (blocked 3 ticks, 1 wakeup, per-task join, sleeping mutex ok, reclaimed)
  [9/15] keyboard input      : PASS (scancode decode, modifiers, multi-key repeat, 1 make/release events, ring ok)
  [10/15] display windows    : PASS (1280x800 @ 32 bpp, 3 windows, 116x45 console, 7 then 0 redraws, pixel ok, pointer/focus ok, key edit ok)
  [11/15] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 2286 TX by IRQ4, 2286 THRE interrupts, 0 pending)
  [12/15] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 24 writes, 13 syscalls, 3 rejected, child wait 7, clock ok, slept 20 ticks, reaped)
  [14/15] wall clock          : PASS (2026-12-17 14:33:20 CMOS RTC, boot latch correlated, resync ok, subsecond 840 ms, 64-bit tick 184)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x4 ip 0x200004db addr 0x20200000, exit status -15
  [15/15] user fault handling  : PASS (ring-3 #PF vector 14, error 0x4, ip 0x200004db, addr 0x20200000, status -15, user access, address ok, reaped)
PHASE9 SELFTEST PASS
```

Legacy/BIOS reported the expected platform differences (the serial check
numbers differ too: `1402 TX by IRQ4, 1402 THRE interrupts, 0 pending`):

```text
  [10/15] display console     : PASS (VGA text 80x25, cell ok)
  [11/15] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 1402 TX by IRQ4, 1402 THRE interrupts, 0 pending)
  [12/15] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 24 writes, 13 syscalls, 3 rejected, child wait 7, clock ok, slept 20 ticks, reaped)
  [14/15] wall clock          : PASS (2026-12-17 14:33:19 CMOS RTC, boot latch correlated, resync ok, subsecond 140 ms, 64-bit tick 114)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x5 ip 0x2000042b addr 0x20200000, exit status -15
  [15/15] user fault handling  : PASS (ring-3 #PF vector 14, error 0x5, ip 0x2000042b, addr 0x20200000, status -15, user access, address ok, reaped)
```

Modern/UEFI matched Modern/BIOS on the fault path (`error 0x4`,
`ip 0x200004db`, `addr 0x20200000`, `PHASE9 SELFTEST PASS`) and reported
`9 then 0 redraws ... key edit ok`, `2286 TX by IRQ4`, and check 14
`subsecond 490 ms, 64-bit tick 149`. Legacy user-mode PIDs were 3 (parent,
slot 2) and 4 (child, slot 3); Modern PIDs were 4 and 5 because the GUI task
occupies slot 2.

### 4.4 Feature evidence

- **Per-task joins and sleeping mutex:** check 8 passed on all three
  configurations with `per-task join, sleeping mutex ok`, proving the two
  workers contended, blocked and woke through `SleepMutex`. The check also
  verified that `join` parked on and was woken from the target slot's own exit
  queue.
- **Clock resync and 64-bit time:** Modern/BIOS `clock` printed
  `Boot wall 2026-12-17 14:33:18`, `Correlated 2026-12-17 14:33:21`,
  `Wall clock 2026-12-17 14:33:21`, `Epoch 850833201 s since 2000-01-01`,
  `Wall time 2026-12-17 14:33:21.840 (monotonic offset +1 s, 64-bit ticks
  284)`, `Subsecond 850833201860 ms since 2000-01-01 (clock_ms syscall 12)`,
  `Resync 3 RTC reads, 1 offset increases, 0 lagging reads, 0 busy skips`.
  Modern/UEFI reported `2 RTC reads, 1 offset increases` and offset `+1 s`;
  Legacy reported `2 RTC reads, 0 offset increases, 0 lagging reads, 0 busy
  skips` with offset `+0 s`. The user program printed
  `clock_ms service: milliseconds since 2000 = 850833199700` (Legacy
  `850833199070`), matching the kernel's `User launch` last value; the
  64-bit `edx:eax` return fixed 32-bit truncation.
- **GUI key editing:** the real PS/2 keyboard case produced 10 key events,
  last key `0x1c release`, `GUI routes : console 5, system 0, tasks 0 keys;
  last 0x0d` and `GUI edit : focus 0 line 0/32 cursor 0, 0 edits, 1 committed,
  0 consumed, last submit 4 bytes`. The Modern `display windows` self-test
  verified the synthetic insert/Backspace/cursor/Delete/Enter editing sequence,
  exact committed line `he`, single consumption and reset, printing
  `key edit ok`.
- **IRQ serial transmit:** Modern BIOS/UEFI `input` reported
  `COM1 TX : 5004 queued, 5004 sent by THRE IRQ, 0 polled, 4264 THRE
  interrupts, 0 pending, high water 117`; Legacy reported `3448 queued, 3448
  sent by THRE IRQ, 0 polled, 2708 THRE interrupts, 0 pending, high water
  117`. No transmit byte used the polled fallback in the acceptance runs, and
  the TX ring drained to zero.
- **Multi-key repeat:** check 9 passed with `multi-key repeat`; the decoder
  self-test held two keys concurrently and observed repeat on the second held
  key.
- **Regression checks:** mouse input still worked on Modern/BIOS (`690,420`,
  4 packets from 12 bytes, 0 drops, 2 button changes, 1 console click);
  keyboard typing still reached the serial shell and printed `Commands:`;
  COM1 input (`32 serial bytes, 0 keyboard bytes`, `4 blocks, 4 wakeups (0
  from timer polls)`, RX ring 0 dropped), the task table, RTC latch, wait
  queues and all Legacy checks remained PASS.

### 4.5 Measured consumption and timing

Artifacts from the verified build:

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 833,536 bytes |
| `dist/NanoOS-Modern.iso` | 9,238,528 bytes |
| `nano-kernel-legacy` (ELF) | 90,900 bytes |
| `nano-kernel-modern` (ELF) | 108,344 bytes |
| `nano-user` (i686 ELF) | 9,204 bytes |
| `nano-user` (x86-64 ELF) | 9,304 bytes |
| `dist/serial-legacy-bios.txt` | 9,451 bytes |
| `dist/serial-modern-bios.txt` | 12,747 bytes |
| `dist/serial-modern-uefi.txt` | 14,715 bytes |

Headless wall time measured with PowerShell `Measure-Command` (single sample
on this host, not a benchmark; includes QEMU startup/shutdown and OVMF for
UEFI):

| Configuration | Boot + `exit` | Boot + full command sequence |
| --- | --- | --- |
| Legacy / BIOS | 2.31 s | 4.44 s |
| Modern / BIOS | 3.03 s | 5.89 s |
| Modern / UEFI | 6.27 s | 9.21 s |

The full sequence runs `selftest`, `display`, `keyboard`, `input`, `mouse`,
`clock`, `user`, `uptime`, `tasks`, `yield`, `sleep`, `exit`; it executes five
ring-3 tasks in total (parent + child in the user-mode self-test, the
fault-test task, and parent + child for the `user` command), so Phase 9's
full-sequence times are not a direct kernel performance comparison with
earlier phases.

Additional measured counters from the fresh serial logs:

- Display refresh at `display`: Modern BIOS `9 frames, 58 row redraws, 139
  rows skipped`; Modern UEFI `8 frames, 52 row redraws, 126 rows skipped`.
  The display self-test measured `7 then 0` redraws on Modern BIOS and
  `9 then 0` on Modern UEFI.
- `user` cumulative counters: 34 writes (658 bytes on all three
  configurations), 2
  exits, 3 getpid, 2 yield, 2 sleep, 4 uptime, 3 arg, 1 spawn, 1 wait, 1
  clock, 1 clock_ms, 6 invalid calls.
- RTC: latch at tick 0; 3/2/2 RTC reads and 1/1/0 offset increases on
  Modern BIOS / Modern UEFI / Legacy; wall milliseconds `840`/`450`/`940`;
  64-bit ticks `284`/`245`/`194`; host date 2026-12-17 gave epoch values
  around `850,833,200` seconds since 2000-01-01.
- Serial self-test: `2286` TX bytes and THRE interrupts on Modern,
  `1402` on Legacy, with `0 pending` on all three.

## 5. Defects found during bring-up

- **32-bit truncation of `clock_ms` in the user program:** the kernel
  recorded the full 64-bit millisecond value, but the i686 user program
  printed `429531472` because `write_i64` cast positive values through
  `usize` (32 bits) and the i686 syscall return convention only carried
  `eax`. Fixed by making the user formatter `write_u64` and extending the
  i686 syscall return to `edx:eax`; the program now prints the full
  `850833199070`-style value.
- **Stale fault-test IP after adding the clock_ms output:** the user ELF grew,
  moving the Legacy faulting instruction from `0x200003e3` to `0x2000042b`
  (Modern stayed at `0x200004db`). The acceptance expectations and reports
  were updated to the real observed values.
- **Self-test wiring and format placeholders:** the Phase 8 static
  `[11/15] serial console : PASS (command received)` line was replaced by the
  live `console::run_serial_selftest()` result, an `rtc::print_status` format
  string had one placeholder fewer than its arguments, and a borrow in
  `framebuffer::apply_key_event` (returning the last routed key while holding
  a mutable editor borrow) was rewritten to return a tuple. All were fixed
  before the final build.
- **Acceptance expectations lagged the new outputs:** `scripts/test.ps1` was
  updated for the Phase 9 version/phase strings, new self-test wording,
  `COM1 TX`, clock fields, help lines and the committed GUI line; the final
  six-case run passed with these checks.

No other build or runtime failures occurred during final verification. The
Legacy/BIOS `Mouse : not detected` condition is the same QEMU headless
limitation documented in earlier phases, not a Phase 9 regression.

## 6. Known limitations

- **Process model:** still one fixed user window, one embedded ELF linked at
  `0x2000_0000`, four-page zeroed stack, no `fork`/`exec`, no filesystem and
  no dynamic linker. `spawn` always loads the same ELF with `arg = 1`; there
  is no program selection. `wait` is parent-only, has a fixed 500-tick timeout,
  reaps on success and has no non-reaping status query. PIDs remain
  `slot + 1`; finished slots are reused, so an un-waited finished child can
  still be lost if its slot is recycled before the parent waits. There is no
  reparenting or zombie list. System calls 1-12 exist; the i686 64-bit return
  uses `edx:eax`, while `Stats::last_clock` remains 32-bit seconds.
- **Fault diagnostics:** CR2 is recorded only for `#PF` (other vectors store
  0); kernel-mode faults still halt; only the embedded fault test exercises a
  ring-3 exception. User pointers are validated for mapping/range, not
  per-segment read/write permissions; there is no NX or guard page.
- **Synchronisation:** per-task exit queues exist and `SleepMutex<T>` sleeps
  only in task context with interrupts enabled (contending with interrupts
  disabled spins). `WaitQueue` wakes by lowest task slot, not FIFO; there is
  no condition variable, semaphore or priority inheritance. `SleepMutex::lock`
  waits without a timeout (`wait_until`), so it has no timeout API and a lost
  wakeup would hang the waiter. Its self-test exercises two workers on one
  static mutex; stress and interrupt-context lock users are not covered.
- **Clock:** resync is coarse (one non-blocking RTC read per elapsed second),
  the monotonic offset only increases so a forward CMOS correction may lag, and
  there is no timezone/DST handling, NTP or deadline conversion. `uptime`
  remains tick-based and resets at boot. The century register is assumed to
  exist or falls back to 20xx. `Stats::last_clock` is 32-bit whole seconds
  while `clock_ms`/wall epochs are 64-bit.
- **GUI key editing:** each window has a 32-byte line and a single committed
  line slot; no in-OS application consumes committed lines yet (`take_line`
  exists but the shell and status windows do not call it), Ctrl/Alt chords
  are not routed into editing, and the line editor is single-line without
  history. The display self-test verifies the editor with synthetic events and
  real PS/2 `help<CR>` verifies a committed line, but only the console window
  receives real focus routing in the test matrix.
- **GUI and input architecture:** three fixed-layout non-overlapping windows
  (Console, System, Tasks), no dragging/overlapping windows, back buffer,
  widgets or per-window event queues; only status windows track row damage;
  the pointer is a save-under bitmap; serial transmit now uses the IRQ4 THRE
  path with a bounded polled fallback for masked contexts; the PS/2 keyboard
  timer poll remains as a counted missed-edge fallback. PS/2 mouse is verified
  on Modern only (Legacy headless QEMU reports no auxiliary device).
- **Platform:** single CPU, eight task slots with 16 KiB stacks, 4 GiB frame
  allocator, no SMP/USB/PCI/Secure Boot, no ACPI MADT parsing (ISA IRQs used
  as GSIs), and QEMU TCG-only testing (Legacy BIOS, Modern BIOS, Modern UEFI
  x64). Real hardware, KVM/Hyper-V and Secure Boot are untested.

## 7. Recommended next task: Phase 10

1. **Process semantics and programs:** generation-tagged PIDs, a
   zombie/reparenting policy with a non-reaping status query, multiple
   embedded programs or a small ramfs/initrd with program names passed to
   `spawn`, and per-segment user permissions with a guard page.
2. **Synchronisation:** FIFO wait queues, condition variables/semaphores, a
   timeout/deadline API for sleeping mutexes, and interrupt-safe lock/observer
   patterns under stress.
3. **GUI framework:** overlap/drag support with a back buffer and rectangular
   damage regions, per-window event queues/widgets, committed-line consumers
   or a terminal surface fed by the focused editor, and a Ctrl/Alt chord
   policy.
4. **Platform and verification:** real-hardware input retest (PS/2 mouse on
   Legacy, UART at physical speeds), ACPI MADT parsing, KVM and Secure Boot
   evaluation, and serial TX/RX stress.

See [README.md](../README.md) for the full build/test instructions, measured
results and consolidated limitations, and
[phase8-report.md](phase8-report.md) for the Phase 8 baseline.
