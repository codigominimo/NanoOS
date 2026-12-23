# Nano OS - Phase 8 report

## 1. Objective

Phase 8 implemented a bounded, testable subset of the Phase 7 recommendations:
it extended the ring-3 process ABI with spawn/wait/argument services, added a
wall-clock system call, completed ring-3 page-fault diagnostics with CR2, and
routed typed keyboard characters to the focused GUI window:

- Read CR2 on a ring-3 `#PF` and expose the faulting linear address in the
  `[FAULT]` line, `user` diagnostics and the self-test.
- Add system calls 8 `spawn`, 9 `wait` and 10 `arg` so a ring-3 program can
  start a child instance, wait for it, reap it and collect its exit status.
- Add system call 11 `clock` returning correlated RTC seconds since
  `2000-01-01 00:00:00`, and print the epoch value in `clock`/`user`.
- Append printable PS/2 key make events to the focused window's input buffer,
  expose per-window routed counters in `mouse`/`display`, and verify both the
  buffer contents and real routed input.
- Bump the system to 0.8.0, keep the 15-check self-test (extending checks 10,
  12 and 15), update the shell diagnostics, the acceptance script and the
  documentation.

The two targets and boot paths remain independent:

| Image | Architecture | Firmware / boot protocol |
| --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 | BIOS / Multiboot2 (Limine 12.11.3) |
| `NanoOS-Modern.iso` | x86-64 | BIOS and UEFI x64 / Limine protocol (revision 6) |

## 2. What was implemented

### 2.1 CR2 page-fault diagnostics

- `kernel/core/src/interrupts/x86.rs` and
  `kernel/core/src/interrupts/x86_64.rs` add `arch::fault_address()`, reading
  CR2 with `mov {}, cr2` under `options(nomem, nostack, preserves_flags)`.
  The 32-bit version reads a `u32` and widens it to `u64`.
- `interrupts::dispatch` calls `arch::fault_address()` only when vector 14
  (`#PF`) is taken from ring 3 and passes it to
  `task::terminate_user_fault(vector, error, instruction_pointer, fault_address)`.
  Other vectors pass 0.
- `task::FaultStats` gained `address: u64`. `terminate_user_fault` stores the
  low and high 32 bits in `LAST_FAULT_ADDRESS` / `LAST_FAULT_ADDRESS_HIGH`
  (`AtomicU32`, because the i686 target does not provide `AtomicU64`), prints
  `addr {:#x}` in the `[FAULT]` line and wakes the exit queue as before.
- `user::print_status` prints `addr {:#018x}` in `User faults :`.
- The embedded user program's fault test now reads `0x2020_0000` (the first
  byte past the 2 MiB user window) instead of address 0. Modern reports a
  non-present fault (`error 0x4`), Legacy a present-supervisor protection fault
  (`error 0x5`); both record `CR2 = 0x20200000`.
- Self-test check 15 now also requires `faults.address == 0x2020_0000` and
  prints `addr` plus `address ok`.

### 2.2 Process spawn, wait and startup arguments

- `task::Task` gained `arg: u64` and `parent_pid: u32`; both are zero-initialised
  for kernel tasks. `task::spawn_user` takes the new fields explicitly and
  stores them. `task::current_arg()` returns the running task's argument (0 for
  kernel tasks).
- `task::wait_child(pid, timeout)` validates `pid` (`1..=MAX_TASKS`), rejects
  self/wait from no task, checks that the target slot holds a user task
  (`cr3 != 0`) whose recorded `parent_pid` equals the caller's PID, joins it on
  the shared exit queue, then with interrupts disabled verifies it is
  `Finished`, reads `exit_code` and calls `release_slot` to destroy its address
  space, stack and slot. It returns `Some(status)` on success or `None` on
  timeout/invalid target.
- `user::spawn_program_mode(name, arg, fault_test, parent_pid)` underpins a
  plain `spawn_program(name)` (arg 0, no parent) and the `spawn` syscall.
- Syscall table additions in `kernel/core/src/user.rs`:

  | # | Name | Arguments | Behaviour |
  | --- | --- | --- | --- |
  | 8 | `spawn` | - | Loads a fresh `user-child` address space from the embedded ELF with `arg = 1` and caller as parent; returns `slot + 1` or `-1` |
  | 9 | `wait` | pid | Rejects pid 0 or > `max_tasks` as invalid; calls `wait_child(pid, 500)`; returns status or `-1` |
  | 10 | `arg` | - | Returns the startup argument |
  | 11 | `clock` | - | Returns correlated RTC seconds since 2000-01-01 or `-1` |

  New `Stats` counters track spawn/wait/arg/clock calls, last child PID, last
  child status and last clock value; `user::print_status` prints them in
  `User launch :`.
- `kernel/user/src/main.rs` now branches at entry on `arg == 1`: the child
  prints `child entered: arg=1`, its PID and `exiting with code 7`, then calls
  `exit(7)`. The parent runs the normal checks, prints the clock result, calls
  `spawn`, calls `wait(child)`, prints the child PID and wait status and
  requires status 7 before exiting 0.
- Self-test check 12 now requires at least 3 writes, 2 exits, 2 getpids,
  1 yield/sleep, 2 uptimes, 1 probe, 1 spawn, 1 wait, 2 args, 1 clock, positive
  clock value, child status 7, 20+ slept ticks, 3 rejected invalid calls and a
  reaped parent slot.

### 2.3 Wall-clock system call

- `rtc::correlated_seconds()` converts the `correlated_now()` time to whole
  seconds relative to `2000-01-01 00:00:00` using the existing civil-date
  conversion, returning `Option<i64>`.
- Syscall 11 (`SYS_CLOCK`) returns that value; `user.rs` records the last value
  in `LAST_CLOCK` (`AtomicU32` for the current positive epoch range).
- `rtc::print_status` (used by `clock`) now prints
  `Epoch       : <seconds> s since 2000-01-01 (clock syscall 11)`.
- The user program prints `clock service: seconds since 2000 = <value>` and
  exits 1 if the value is negative; the self-test requires the clock call to
  succeed and the result to be positive.

### 2.4 Routed GUI keys

- `Pointer` in `kernel/core/src/framebuffer.rs` gained
  `delivered: [u32; 3]`, `key_lengths: [usize; 3]`,
  `key_buffers: [[u8; 16]; 3]` and `last_routed: u8`.
- `apply_key_event` keeps the existing `Alt+Left`/`Alt+Right` focus cycling.
  For printable make events (including repeat) without Ctrl or Alt held, it
  appends the character to the focused window's 16-byte buffer (incrementing
  the stored length while there is room), increments that window's `delivered`
  counter and sets `last_routed`.
- `print_pointer_status` (called by `display`, `gui` and Modern's `mouse`)
  prints `GUI routes  : console N, system N, tasks N keys; last 0xNN`.
- The Modern `display windows` self-test now clicks another window, sends a
  synthetic `h` key event to the newly focused window, and requires the routed
  counter to advance, `last_routed == b'h'`, the buffer length to grow and the
  newly written byte to be `b'h'`; `key route ok` is printed in check 10.
- With real PS/2 input (`sendkey help\r`), the test requires 10 key events,
  the last key release and `GUI routes : console 5, system 0, tasks 0 keys;
  last 0x0d`, proving the five printable make events (`h`, `e`, `l`, `p`,
  Enter) reached the focused console window.

### 2.5 Version, shell, self-test and acceptance script

- Version 0.8.0 in `Cargo.toml`, `nano-core::VERSION`, both kernel banners,
  `Nano Core 0.8.0` boot key/value, framebuffer header and Console window title.
- Boot phase line: `Phase 8 - process spawn/wait, wall-clock syscall and routed
  GUI keys`; both kernels print `Nano OS Phase 8 ready`.
- Shell success/failure strings are `PHASE8 SELFTEST PASS/FAIL`; help and
  command descriptions mention spawn/wait/clock, epoch and GUI key routes.
- Self-test count remains 15; checks 10 (key routing), 12 (spawn/wait/arg/clock)
  and 15 (CR2) were extended inside the existing numbering.
- `scripts/test.ps1` now expects the Phase 8 banner/version, `PHASE8 SELFTEST
  PASS`, the new user output (`clock service`, child PID, `wait status=7`,
  `child wait 7`, `clock ok`), CR2 (`addr 0x20200000`, `user access, address
  ok`, `User faults` with `addr 0x0000000020200000`), `User launch :`, and the
  Modern keyboard case's exact GUI route line `console 5, system 0, tasks 0
  keys; last 0x0d`.

## 3. Files touched

- Modified: `Cargo.toml`, `kernel/core/src/lib.rs`, `kernel/core/src/boot.rs`,
  `kernel/core/src/task/mod.rs`, `kernel/core/src/user.rs`,
  `kernel/core/src/rtc.rs`, `kernel/core/src/interrupts/mod.rs`,
  `kernel/core/src/interrupts/x86.rs`,
  `kernel/core/src/interrupts/x86_64.rs`, `kernel/core/src/framebuffer.rs`,
  `kernel/core/src/shell.rs`, `kernel/core/src/selftest.rs`,
  `kernel/user/src/main.rs`, `kernel/legacy/src/main.rs`,
  `kernel/modern/src/main.rs`, `scripts/test.ps1`, `README.md`.
- New: `docs/phase8-report.md`.
- Regenerated: `dist/NanoOS-Legacy.iso`, `dist/NanoOS-Modern.iso` and the
  three `dist/serial-*.txt` logs (fresh Phase 8 full-command runs).
- No changes were needed in `scripts/build.ps1`, `scripts/run-qemu.ps1`, the
  image builder or the package manifests beyond the workspace version.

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
`=== All Phase 8 tests passed ===` (6/6, exit code 0):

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
all fifteen self-test lines, `PHASE8 SELFTEST PASS`, the new user/child/clock
output, CR2 `0x20200000` in both `[FAULT]` and `User faults`, `User launch`,
`Epoch`, `GUI routes`, the task table and no `SELFTEST FAIL`.

### 4.3 Self-test results

All fifteen checks passed on Legacy/BIOS, Modern/BIOS and Modern/UEFI. Key
Phase 8 check lines from the fresh Modern/BIOS serial log:

```text
  [10/15] display windows    : PASS (1280x800 @ 32 bpp, 3 windows, 116x45 console, 8 then 0 redraws, pixel ok, pointer/focus ok, key route ok)
  [12/15] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 21 writes, 12 syscalls, 3 rejected, child wait 7, clock ok, slept 20 ticks, reaped)
  [14/15] wall clock          : PASS (2026-12-17 13:49:10 CMOS RTC, boot latch correlated)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x4 ip 0x200004db addr 0x20200000, exit status -15
  [15/15] user fault handling  : PASS (ring-3 #PF vector 14, error 0x4, ip 0x200004db, addr 0x20200000, status -15, user access, address ok, reaped)
PHASE8 SELFTEST PASS
```

Legacy/BIOS reported the expected platform differences:

```text
  [10/15] display console     : PASS (VGA text 80x25, cell ok)
  [12/15] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 21 writes, 12 syscalls, 3 rejected, child wait 7, clock ok, slept 20 ticks, reaped)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x5 ip 0x200003e3 addr 0x20200000, exit status -15
  [15/15] user fault handling  : PASS (ring-3 #PF vector 14, error 0x5, ip 0x200003e3, addr 0x20200000, status -15, user access, address ok, reaped)
```

Modern/UEFI matched Modern/BIOS (`error 0x4`, `ip 0x200004db`,
`addr 0x20200000`, `PHASE8 SELFTEST PASS`). Legacy user-mode PIDs were 3
(parent, slot 2) and 4 (child, slot 3); Modern PIDs were 4 and 5 because the
GUI task occupies slot 2.

### 4.4 Feature evidence

- **Spawn/wait/arg:** both editions printed
  `[user] child entered: arg=1`,
  `[user] child pid=5, exiting with code 7`,
  `[user] child pid=5 wait status=7` (Legacy PID 4), and the parent exited 0
  with the slot reaped. Cumulative `user` statistics after the two self-test
  runs showed `1 spawn, 1 wait (last child pid 5, status 7), 3 arg, 1 clock
  (last 850830550 s)` and `31 write calls (591 bytes), 2 exit calls, ...`.
- **Clock:** `clock` printed `Boot wall 2026-12-17 13:49:09`,
  `Correlated 2026-12-17 13:49:11`, `Wall clock 2026-12-17 13:49:11`,
  `Epoch 850830551 s since 2000-01-01 (clock syscall 11)`. The user program
  printed `clock service: seconds since 2000 = 850830551` during `user`.
- **CR2:** Modern and UEFI recorded `addr 0x20200000` with error `0x4`; Legacy
  recorded `addr 0x20200000` with error `0x5`. `User faults` printed
  `addr 0x0000000020200000` and the self-test check 15 printed `address ok`.
- **GUI key routing:** the real PS/2 keyboard case produced 10 key events and
  `GUI routes : console 5, system 0, tasks 0 keys; last 0x0d`; Modern/BIOS and
  Modern/UEFI `display` self-test both reported `8 then 0 redraws ... key route
  ok`. The synthetic route check also verified the buffer length and byte.
- **Regression checks:** mouse input still worked on Modern/BIOS (`690,420`,
  4 packets from 12 bytes, 0 drops, 2 button changes, 1 console click);
  keyboard typing still reached the serial shell and printed `Commands:`;
  COM1 input, wait queues, task table, RTC self-test and all legacy checks
  remained PASS.

### 4.5 Measured consumption and timing

Artifacts from the verified build:

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 829,440 bytes |
| `dist/NanoOS-Modern.iso` | 9,234,432 bytes |
| `nano-kernel-legacy` (ELF) | 86,812 bytes |
| `nano-kernel-modern` (ELF) | 104,256 bytes |
| `nano-user` (i686 ELF) | 9,152 bytes |
| `nano-user` (x86-64 ELF) | 9,248 bytes |

Headless wall time measured with PowerShell `Stopwatch` (single sample on this
host, not a benchmark; includes QEMU startup/shutdown and OVMF for UEFI):

| Configuration | Boot + `exit` | Boot + full command sequence |
| --- | --- | --- |
| Legacy / BIOS | 2.84 s | 4.50 s |
| Modern / BIOS | 3.43 s | 5.77 s |
| Modern / UEFI | 7.14 s | 8.99 s |

The full sequence runs `selftest`, `display`, `keyboard`, `input`, `mouse`,
`clock`, `user`, `uptime`, `tasks`, `yield`, `sleep`, `exit`; it executes five
ring-3 tasks in total (parent + child in the user-mode self-test, the
fault-test task, and parent + child for the `user` command), so Phase 8's
full-sequence times are higher than Phase 7's and are not a direct kernel
performance comparison.

Additional measured counters from the fresh serial logs:

- Modern BIOS and UEFI `display`: `7 frames, 45 row redraws, 109 rows skipped`;
  display self-test `8 then 0` redraws.
- Input on Modern BIOS/UEFI: `32 serial bytes, 0 keyboard bytes`, wait queue
  `4 blocks, 4 wakeups (0 from timer polls)`, COM1 ring `32 bytes received by
  IRQ4, 0 dropped`.
- `user` cumulative counters: 31 writes (591 bytes), 2 exits, 3 getpid,
  2 yield, 2 sleep, 4 uptime, 3 arg, 1 spawn, 1 wait, 1 clock, 6 invalid calls.
- RTC: latch at tick 0; correlated clock 1-2 s ahead of latch and within about
  one second of the direct RTC read; host date 2026-12-17 gave epoch values
  around 850,830,483-850,830,559 s.

## 5. Defects found during bring-up

- **64-bit atomics on i686:** the CR2 value was initially stored in
  `AtomicU64`, which is unavailable on the 32-bit target. It was replaced with
  a low/high pair of `AtomicU32` values assembled into `FaultStats::address`.
- **Acceptance expectations lagged the new ABI:** `scripts/test.ps1` still
  expected the Phase 7 fault-test line (`dereferencing address 0 in ring 3`)
  and did not originally require the new clock/child/wait/CR2/routed-key
  evidence. It was updated to the Phase 8 target (`0x20200000`), added
  `child wait 7`, `clock ok`, `addr 0x20200000`, `user access, address ok`,
  `addr 0x0000000020200000`, `User launch :` and the exact real-keyboard
  `GUI routes` line. The final six-case run passed with these checks.
- **Self-test key-route check strengthened:** the display check initially only
  compared counters; it now also validates the per-window buffer length and
  stored byte for the synthetic `h` event.

No other build or runtime failures occurred during final verification. The
Legacy/BIOS `Mouse : not detected` condition is the same QEMU headless
limitation documented in Phase 7, not a Phase 8 regression.

## 6. Known limitations

- **Process model:** still one fixed user window, one embedded ELF linked at
  `0x2000_0000`, four-page zeroed stack, no `fork`/`exec`, no filesystem and no
  dynamic linker. `spawn` always loads the same ELF with `arg = 1`; there is no
  program selection. `wait` is parent-only, has a fixed 500-tick timeout, reaps
  on success and has no non-reaping status query. PIDs are `slot + 1`; finished
  slots are reused, so an un-waited finished child can be lost if its slot is
  recycled before the parent waits. There is no reparenting or zombie list.
- **Fault diagnostics:** CR2 is recorded only for `#PF` (other vectors store
  0); kernel-mode faults still halt; only the embedded fault test exercises a
  ring-3 exception. User pointers are validated for mapping/range, not
  per-segment read/write permissions; there is no NX or guard page.
- **Clock:** the wall clock is latched once at boot and advanced by timer
  ticks; there is no periodic RTC resynchronisation, timezone/DST handling,
  NTP, sub-second wall time or deadline conversion. Syscall 11/`clock` is
  whole seconds since 2000; `Stats::last_clock` is 32-bit (safe until roughly
  2136). `uptime` remains tick-based and resets at boot.
- **GUI key routing:** each window has only a 16-byte character buffer with no
  reader API or consumer yet; the shell and status windows do not read it,
  special keys/backspace/arrows are not routed as editing actions, and input
  beyond 16 characters is dropped while the routed counter still increments.
  Ctrl/Alt combinations stay with the window manager. Repeat detection still
  tracks only the most recently held key.
- **GUI and input architecture:** three fixed-layout non-overlapping windows,
  no dragging/overlapping windows, back buffer, widgets or per-window event
  consumers; only status windows track row damage; pointer is a save-under
  bitmap; serial transmit remains polled; PS/2 mouse is verified on Modern
  only (Legacy headless QEMU reports no auxiliary device); all prior Phase 7
  limitations (single CPU, 8 task slots with 16 KiB stacks, spin-only
  `SpinLock`, shared exit queue with spurious wakeups, 4 GiB frame allocator,
  no SMP/USB/PCI, QEMU-only testing) remain.
- **Documentation-specific test scope:** tests ran under QEMU TCG only (Legacy
  BIOS, Modern BIOS, Modern UEFI x64). Real hardware, KVM/Hyper-V and Secure
  Boot are untested.

## 7. Recommended next task: Phase 9

1. **Synchronisation and process semantics:** replace the shared exit queue
   with per-task join/wait queues, add a sleeping mutex on the wait-queue
   bitmask, introduce generation-tagged PIDs and an explicit zombie/reparenting
   policy, and support multiple embedded programs or a small ramfs.
2. **Timekeeping:** add periodic RTC resynchronisation with a monotonic offset,
   64-bit wall-clock counters and sub-second time services.
3. **GUI:** consume focused-window key buffers with line editing and special
   keys, then add draggable/overlapping windows with a back buffer and
   rectangular damage regions plus per-window widgets/event queues.
4. **Input and serial:** complete multi-key held-repeat tracking, implement
   interrupt-driven serial transmit and retest on real hardware.

See [README.md](../README.md) for the full build/test instructions, measured
results and consolidated limitations, and
[phase7-report.md](phase7-report.md) for the Phase 7 baseline.
