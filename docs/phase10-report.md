# Nano OS - Phase 10 report

## 1. Objective

Phase 10 implemented a bounded, testable subset of the Phase 9
recommendations for the process model and synchronisation primitives: it
made wait queues FIFO with per-wait deadlines, added a timeout to the sleeping
mutex, introduced generation-tagged PIDs so stale identifiers are rejected
after slot reuse, added a non-reaping zombie status query and an explicit
orphan reparenting/auto-reaping policy, and updated the tests, version and
documentation:

- Turn `WaitQueue` into a FIFO wait queue with an ordered registration list,
  per-wait tick deadlines (`wait_timeout`/`wait_until_timeout`) and
  `SleepMutex::lock_timeout(ticks)`.
- Encode a per-slot generation into 64-bit PIDs so a PID from a freed slot no
  longer resolves after the slot is reused, and expose tagged identity
  helpers.
- Keep finished user tasks as zombies until collected, add system call 13
  `wait_status(pid)` that peeks a finished child's exit status without
  reaping, reparent a finishing task's children to kernel PID 0, mark them
  as orphans, and have the idle task reclaim finished orphan user tasks.
- Bump the system to 0.10.0, keep the 15-check self-test (extending checks 8
  and 12 and the tagged-PID fault checks), update the shell diagnostics, the
  acceptance script and the documentation.

The two targets and boot paths remain independent:

| Image | Architecture | Firmware / boot protocol |
| --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 | BIOS / Multiboot2 (Limine 12.11.3) |
| `NanoOS-Modern.iso` | x86-64 | BIOS and UEFI x64 / Limine protocol (revision 6) |

## 2. What was implemented

### 2.1 FIFO wait queues

- `kernel/core/src/sync.rs` keeps the existing blocked-task bitmask and adds
  a spin-locked `WaitOrder` holding the mask plus an eight-entry FIFO ring
  (`order`, `head`, `len`) matching the eight task slots.
- `wait_until`, `wait_timeout`, `wait_until_timeout` and the exit-queue joins
  register the caller in arrival order with interrupts disabled, re-check
  the condition and mark the task blocked. On resume `wait_on` unregisters
  the task from both the bitmask and the FIFO ring.
- `wake_one` pops the oldest registered entry and releases it only if
  `task::wake` reports a real `Blocked -> Ready` transition; an entry that
  already resumed through its own timeout is skipped without consuming a
  wakeup. `wake_all` drains the ring in FIFO order. `waiters()`, `blocks()`
  and `wakeups()` counters are exposed for diagnostics and tests.
- The wait-queue self-test (check 8) spawns `fifo-a` and `fifo-b` in order,
  waits until both are registered, wakes one and requires only `fifo-a`
  (first registered) to resume while one waiter remains, then wakes the
  second. The check reports `FIFO ok`.

### 2.2 Timed waits and sleeping-mutex lock timeout

- `WaitQueue::wait_timeout(ticks)` and
  `wait_until_timeout(ticks, condition)` return `false` immediately for zero
  ticks and otherwise store a deadline `ticks + n` on the blocked task; the
  timer tick promotes a sleeping or blocked task whose deadline has arrived.
  The untimed `wait`/`wait_until` use `u32::MAX` as "no deadline".
- `SleepMutex::lock()` remains the untimed path. The new
  `SleepMutex::lock_timeout(ticks) -> Option<SleepMutexGuard<'_, T>>`
  attempts the atomic flag, and on contention loops on
  `wait_until_timeout(remaining, || !locked)` using a tick deadline. It
  returns `None` when the deadline expires and removes its waiter on resume
  (so a later unlock does not wake an expired contender); on success the
  guard unlocks and wakes one waiter as one interrupt-safe step. Stats still
  return `(locks, blocks, wakeups)`.
- Check 8 now verifies that a worker calling `wait_timeout(3)` with no
  producer returns after at least three ticks with the queue empty, one
  block recorded and zero wakeups, and that `SleepMutex::lock_timeout(2)`
  times out on self-contention (returning `None`, waking nothing) and that a
  subsequent `lock_timeout(5)` succeeds after the guard is dropped. The
  check prints `timeout ok, lock timeout ok`.

### 2.3 Generation-tagged PIDs

- `kernel/core/src/task/mod.rs` adds `SLOT_GENERATIONS: [u32; 8]` and encodes
  PIDs as
  `((generation & 0x00FF_FFFF) << 8) | ((slot + 1) & 0xFF)`.
  Each slot's generation starts at 1 (0 is the reset value in the static
  array) and increments on every allocation, wrapping to 1 after the 24-bit
  range. PID 0 means the kernel, no parent or a free/orphan-adopted task.
- `Task` gains `pid: u64`, `parent_pid: u64` and `orphan: bool`.
  `spawn_with_parent` records the parent's tagged PID (0 for kernel-spawned
  tasks); `current_pid`, `pid_of`, `parent_pid_of`, `slot_for_pid`,
  `pid_valid` and `spawn_user` route tagged identity through the scheduler.
  Invalid or stale PIDs fail lookup because the slot's stored generation no
  longer matches the encoded one.
- `tasks` prints `Idx Name State Runs PID Parent`, so the boot/status rows
  show tagged PIDs such as 257/258/259 and parent 0.
- Check 8 reaps a spawned task, spawns a new task into the reused slot,
  verifies the new tagged PID differs and resolves, and rejects the old PID
  and its slot lookup (`generation ok`).

### 2.4 Zombies, `wait_status` and orphan reparenting/reaping

- A finished user task remains in its slot as a zombie with its exit status
  and address space until `wait`/`reap` collects it. When a task finishes,
  `finish_slot` reparents its children to `parent_pid = 0` and sets their
  `orphan` flag; `terminate_user_fault` takes the same path through
  `finish_slot`.
- `task::wait_child(pid, timeout)` still validates parentage, joins with a
  deadline, reaps on completion and returns the exit status.
  `task::peek_child_status(pid)` validates the tagged PID, requires a
  finished child whose `parent_pid` equals the caller and returns its exit
  status without reaping; still-running, already-reaped, stale or
  non-child PIDs return `None`.
- `kernel/core/src/user.rs` adds `SYS_WAIT_STATUS = 13` with
  `WAIT_STATUS_CALLS`/`LAST_WAIT_STATUS` counters, updates `SYS_SPAWN` to
  return the tagged child PID, and routes `SYS_WAIT` through the tagged
  validation. `print_status` prints `wait_status (last ...)` and check 12
  adds the `wait_status` calls to the syscall total and requires at least 3
  `wait_status` calls with a final value of `-1` after reaping
  (`wait_status non-reaping ok`).
- `task::reap_orphans()` is called from `idle_loop()` before each `hlt`. It
  releases tasks that are `Finished`, have `orphan = true`,
  `parent_pid == 0` and `cr3 != 0` (user tasks), freeing their address
  space, stack and slot. Kernel orphans are left for explicit `reap`.
- When a finished orphan user zombie exists, `select_next` prefers the idle
  task so the reaper runs promptly; the idle task also reaps before halting.
- The ring-3 user program (`kernel/user/src/main.rs`) gained an `arg = 2`
  orphan-parent mode: it prints the child's tagged PID, spawns a child and
  exits with status 9 without waiting. Check 12's `run_orphan_selftest()`
  spawns this parent, joins/reaps it, requires its exit status to be 9, the
  child to have been adopted, and the child's tagged PID to stop resolving
  within 300 ticks after the idle reaper releases it. It prints
  `orphan reaped`.
- In the normal mode the program polls `wait_status` until the child reaches
  exit status 7, confirms a second `wait_status` peek still returns 7,
  reaps with `wait` (expecting 7), confirms `wait_status` returns `-1` after
  reaping and that a second `wait` fails with `-1`, then exits 0. It prints
  `wait_status before reap=7`, `child pid=... wait status=7` and
  `wait_status after reap=-1`.

### 2.5 Version, shell, self-test and acceptance script

- Version 0.10.0 in `Cargo.toml`/`Cargo.lock`, `nano-core::VERSION`, both
  kernel banners, `Nano Core 0.10.0` boot key/value, framebuffer header and
  Console window title.
- Boot phase line: `Phase 10 - tagged PIDs, zombie status/reparenting, FIFO
  timed waits and lock timeouts`; both kernels print `Nano OS Phase 10
  ready`.
- Shell success/failure strings are `PHASE10 SELFTEST PASS/FAIL`; help and
  command descriptions mention tagged PIDs, zombie `wait_status`, FIFO/timed
  waits, the mutex lock timeout and the orphan reaper.
- Self-test count remains 15; check 8 and check 12 were extended and the
  fault path/status prints the tagged PID. `selftest.rs` header and comments
  were updated.
- `scripts/test.ps1` now expects the Phase 10 version/banner/phase line,
  `FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok`,
  `wait_status non-reaping ok`, `orphan reaped`, the three `wait_status`
  console lines, the updated `User launch` fields (`wait_status (last -1)`),
  the updated help/selftest text and `PHASE10 SELFTEST PASS`; the serial-log
  file prefix and scratch header were renamed for Phase 10.

## 3. Files touched

- Modified: `Cargo.toml`, `Cargo.lock`, `kernel/core/src/lib.rs`,
  `kernel/core/src/boot.rs`, `kernel/core/src/sync.rs`,
  `kernel/core/src/task/mod.rs`, `kernel/core/src/user.rs`,
  `kernel/core/src/shell.rs`, `kernel/core/src/selftest.rs`,
  `kernel/core/src/framebuffer.rs`, `kernel/user/src/main.rs`,
  `kernel/legacy/src/main.rs`, `kernel/modern/src/main.rs`,
  `scripts/test.ps1`, `README.md`.
- New: `docs/phase10-report.md`.
- Regenerated: `dist/NanoOS-Legacy.iso`, `dist/NanoOS-Modern.iso` and the
  three `dist/serial-*.txt` logs (fresh Phase 10 full-command runs).
- No changes were needed in `scripts/build.ps1`, `scripts/run-qemu.ps1` or
  the image builder sources.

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
`=== All Phase 10 tests passed ===` (6/6, exit code 0):

| Case | Edition / firmware | Input under test | Result |
| --- | --- | --- | --- |
| 1 | Legacy / BIOS | COM1 command sequence | PASS, exit 33 |
| 2 | Modern / BIOS | COM1 command sequence | PASS, exit 33 |
| 3 | Modern / UEFI x64 | COM1 command sequence | PASS, exit 33 |
| 4 | Legacy / BIOS | PS/2 keyboard via monitor `sendkey` | PASS, exit 33 |
| 5 | Modern / BIOS | PS/2 keyboard via monitor `sendkey`, then `mouse` | PASS, exit 33 |
| 6 | Modern / BIOS | PS/2 mouse moves/click via monitor, then `mouse` | PASS, exit 33 |

The first three cases sent `selftest`, `display`, `keyboard`, `input`,
`mouse`, `clock`, `user`, `uptime`, `tasks`, `yield`, `sleep` and `exit`, and
verified all fifteen self-test lines, `PHASE10 SELFTEST PASS`, the FIFO,
timeout, lock-timeout, generation and reparent results, the non-reaping
`wait_status` peeks and post-reap `-1`, the orphan auto-reap proof, the
updated task table (`PID`, `Parent`), the `wait_status` stats, `User faults`
with CR2 `0x20200000` and no `SELFTEST FAIL`.

### 4.3 Self-test results

All fifteen checks passed on Legacy/BIOS, Modern/BIOS and Modern/UEFI. Key
Phase 10 check lines from the fresh Modern/BIOS serial log:

```text
  [8/15] wait queue          : PASS (blocked 3 ticks, 1 wakeup, per-task join, sleeping mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed)
  [10/15] display windows    : PASS (1280x800 @ 32 bpp, 3 windows, 116x45 console, 8 then 0 redraws, pixel ok, pointer/focus ok, key edit ok)
  [11/15] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 2391 TX by IRQ4, 2391 THRE interrupts, 0 pending)
  [user] wait_status before reap=7
  [user] child pid=1285 wait status=7
  [user] wait_status after reap=-1
  [user] orphan parent: child pid=1541 exiting with code 9
  [user] child pid=1541, exiting with code 7
  [12/15] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 31 writes, 23 syscalls, 5 rejected, child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, orphan reaped)
  [14/15] wall clock          : PASS (2026-12-18 14:48:42 CMOS RTC, boot latch correlated, resync ok, subsecond 70 ms, 64-bit tick 207)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x4 ip 0x200005b3 addr 0x20200000, exit status -15
  [15/15] user fault handling  : PASS (ring-3 #PF vector 14, error 0x4, ip 0x200005b3, addr 0x20200000, status -15, user access, address ok, reaped)
PHASE10 SELFTEST PASS
```

Legacy/BIOS reported the expected platform differences:

```text
  [8/15] wait queue          : PASS (blocked 2 ticks, 1 wakeup, per-task join, sleeping mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed)
  [10/15] display console     : PASS (VGA text 80x25, cell ok)
  [11/15] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 1506 TX by IRQ4, 1506 THRE interrupts, 0 pending)
  [12/15] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 31 writes, 21 syscalls, 5 rejected, child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, orphan reaped)
  [14/15] wall clock          : PASS (2026-12-18 14:48:36 CMOS RTC, boot latch correlated, resync ok, subsecond 340 ms, 64-bit tick 134)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x5 ip 0x200004e4 addr 0x20200000, exit status -15
  [15/15] user fault handling  : PASS (ring-3 #PF vector 14, error 0x5, ip 0x200004e4, addr 0x20200000, status -15, user access, address ok, reaped)
```

Modern/UEFI matched Modern/BIOS on the fault path (`error 0x4`,
`ip 0x200005b3`, `addr 0x20200000`, `PHASE10 SELFTEST PASS`) and reported
`8 then 0 redraws ... key edit ok`, `9 RX bytes, 2391 TX by IRQ4, 2391 THRE
interrupts, 0 pending`, check 12 with 21 syscalls, and check 14
`subsecond 140 ms, 64-bit tick 214`. Ring-3 PIDs were 2307/1284 on Legacy,
2308/1285 on Modern BIOS/UEFI, and orphan children 1540 on Legacy, 1541 on
Modern.

### 4.4 Feature evidence

- **FIFO wait ordering and timed waits:** check 8 passed on all three
  configurations with `FIFO ok, timeout ok`; the two ordered workers woke in
  registration order and the producer-less timed waiter resumed at its
  deadline with no wakeup recorded.
- **Mutex lock timeout:** check 8 passed with `lock timeout ok`; the
  self-contended `lock_timeout(2)` returned `None`, unregistered its waiter
  and did not produce a stale wakeup, and a later `lock_timeout(5)`
  succeeded.
- **Generation-tagged PIDs:** check 8 passed with `generation ok`; reusing a
  reaped slot produced a distinct PID, resolved the new one and rejected
  the old PID/slot. The console task table showed generation-1 PIDs `idle`
  257, `shell` 258, `gui` 259 with parent 0; user tasks printed larger
  generation-tagged values (`2307`/`2308`, `2819`/`2820`, `3075`/`3076`).
- **Zombie `wait_status` and reaping:** the normal user run printed
  `wait_status before reap=7`, `child pid=1285 wait status=7` (Legacy
  `1284`), then `wait_status after reap=-1`; check 12 counted at least three
  `wait_status` calls and a final `-1`.
- **Orphan reparenting and reaping:** the `arg = 2` run spawned child 1541
  (Legacy 1540), exited with status 9 without waiting; the child printed
  `arg=1` and exit code 7 (reaped by the idle task), and check 12 verified
  the child's tagged PID stopped resolving and printed `orphan reaped`.
- **Cumulative `user` command counters:** `49 write calls (944 bytes), 4
  exit calls, 4 getpid, 4 yield` (3 yield on Legacy and UEFI), `2 sleep, 4
  uptime`; `User launch : 2 spawn, 2 wait (last child pid 1540/1541, status
  7), 4 wait_status (last -1)` on Legacy/UEFI or `5 wait_status (last -1)` on
  Modern BIOS, `9 arg, 1 clock, 1 clock_ms`, and 8 invalid calls. The live
  run reported `pid=3075`/child `1796` on Legacy and `pid=3076`/child `1797`
  on Modern, each printing the non-reaping status 7, the reaped status 7
  and the post-reap `-1`, with `User task : slot 2` (Legacy) or `slot 3`
  (Modern), exit status 0, reaped.
- **Regression checks:** PS/2 keyboard case reported `10 key events`, `GUI
  keys : last code 0x1c release`, `GUI routes : console 5, system 0, tasks 0
  keys; last 0x0d` and the committed 4-byte console line; the mouse case
  reported `4 mouse events (2 moves)`, pointer `690,420 visible`, one console
  click and 4 packets decoded from 12 bytes with zero drops. Display
  self-test, COM1 input/RX ring, `yield`, `sleep`, `tasks` and RTC resync all
  remained PASS.
- **Fault handling:** one ring-3 task terminated with vector 14 (`#PF`),
  CR2 `0x20200000`, status `-15`, slot reaped; error `0x4` on Modern and
  `0x5` on Legacy, IP `0x200005b3` Modern / `0x200004e4` Legacy.

### 4.5 Measured consumption and timing

Artifacts from the verified build:

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 837,632 bytes |
| `dist/NanoOS-Modern.iso` | 9,250,816 bytes |
| `nano-kernel-legacy` (ELF) | 95,096 bytes |
| `nano-kernel-modern` (ELF) | 120,704 bytes |
| `nano-user` (i686 ELF) | 9,620 bytes |
| `nano-user` (x86-64 ELF) | 9,720 bytes |
| `dist/serial-legacy-bios.txt` | 10,065 bytes |
| `dist/serial-modern-bios.txt` | 13,388 bytes |
| `dist/serial-modern-uefi.txt` | 15,358 bytes |

Headless wall time measured with a PowerShell stopwatch around
`scripts/run-qemu.ps1` (single sample on this host, not a benchmark; includes
QEMU startup/shutdown and OVMF firmware for UEFI):

| Configuration | Boot + `exit` | Boot + full command sequence |
| --- | --- | --- |
| Legacy / BIOS | 2.67 s | 5.24 s |
| Modern / BIOS | 3.53 s | 7.41 s |
| Modern / UEFI | 6.56 s | 11.00 s |

The full sequence runs `selftest`, `display`, `keyboard`, `input`, `mouse`,
`clock`, `user`, `uptime`, `tasks`, `yield`, `sleep`, `exit`; it executes
seven ring-3 tasks in total (user-mode self-test parent and child,
orphan-reaping self-test parent and child, the fault-test task, and the
`user` command's parent and child), each normal run including a 20-tick
sleep. Phase 10's images and logs are larger than Phase 9's because check 8
gained FIFO/timeout/lock-timeout/generation/reparent probes, check 12 added
`wait_status` peeks and the orphan-reaping run, and the task table now prints
tagged PID/parent columns; the timing sample is not a kernel performance
benchmark.

Additional measured counters from the fresh serial logs:

- Display refresh at `display`: Modern BIOS `10 frames, 67 row redraws, 153
  rows skipped`; Modern UEFI `10 frames, 69 row redraws, 150 rows skipped`.
  The `display windows` self-test measured `8 then 0` redraws on both Modern
  configurations with `pixel ok, pointer/focus ok, key edit ok`.
- Serial input at `input` on all three configurations: 35 serial bytes, 0
  keyboard bytes; wait queue `4 blocks, 4 wakeups (0 from timer polls)`; RX
  ring `35 bytes received by IRQ4, 0 dropped`. TX: Legacy `3877 queued, 3877
  sent by THRE IRQ, 0 polled, 2866 THRE interrupts, 0 pending, high water
  117`; Modern BIOS `5435 queued, 5435 sent, 0 polled, 4424 THRE interrupts,
  0 pending, high water 117`; Modern UEFI `5436 queued, 5436 sent, 0 polled,
  4425 THRE interrupts, 0 pending, high water 117`. Every transmit byte took
  the THRE IRQ path; no fallback polling occurred.
- Serial self-test check 11: `9 RX bytes, 2391 TX by IRQ4, 2391 THRE
  interrupts, 0 pending` on both Modern configurations, and `9 RX bytes,
  1506 TX by IRQ4, 1506 THRE interrupts, 0 pending` on Legacy.
- Wait-queue self-test check 8: blocked 3 ticks on Modern BIOS/UEFI and 2
  ticks on Legacy, 1 wakeup, with `per-task join, sleeping mutex ok, FIFO ok,
  timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed`.
- User-mode self-test check 12: 31 writes, 5 rejected invalid calls, child
  wait 7, `wait_status non-reaping ok`, slept 20 ticks, `clock ok`, `orphan
  reaped`; total syscalls 23 on Modern BIOS and 21 on Legacy and Modern UEFI
  (different `wait_status` polling yields).
- RTC: latch taken at tick 0. At `clock`, Modern BIOS reported 4 RTC reads, 0
  offset increases, wall time `.310` with offset `+0 s`, 64-bit ticks 331,
  epoch `850920523` and `850920523330 ms`; Modern UEFI reported 3 reads, 1
  offset increase, `.030`, offset `+1 s`, ticks 303, epoch `850920535` and
  `850920535050 ms`; Legacy reported 2 reads, 1 offset increase, `.950`,
  offset `+1 s`, ticks 195, epoch `850920516` and `850920516970 ms`. No
  lagging reads or busy skips were observed; host date was 2026-12-18.
- Final `tasks` dispatch counters: Legacy `254 timer entries, 168 context
  switches` (idle 53 runs, shell 65); Modern BIOS `434 timer entries, 386
  context switches` (idle 45, shell 105, gui 170); Modern UEFI `384 timer
  entries, 330 context switches` (idle 41, shell 90, gui 144).
- Acceptance matrix: all six QEMU cases passed (exit 33, expected output
  verified, ending `All Phase 10 tests passed`); `cargo test -p
  nano-image-builder --release` passed 9/9.

## 5. Defects found during bring-up

- **Orphan flag needed to distinguish adoption from kernel parentage:**
  reparenting to `parent_pid = 0` initially collided with tasks deliberately
  created with kernel parent 0, so the reaper could have collected
  non-orphans. An explicit `orphan: bool` was added, set only during
  reparenting, and both `reap_orphans` and the scheduler priority check now
  match `orphan && parent_pid == 0` and (for auto-reap) `cr3 != 0`.
- **Idle reaper needed scheduling priority:** with other ready tasks
  continuously present, the idle task might not run promptly to release an
  orphan zombie. `select_next` now prefers the idle task while a finished
  orphan user zombie exists, and the self-test waits up to 300 ticks for the
  child's tagged PID to become invalid.
- **Orphan self-test required a separate user-program mode:** the normal
  parent/child flow always reaps its child, so it could not exercise
  automatic orphan reaping. An `arg = 2` branch was added to the ring-3
  program (spawn a child, print its tagged PID, exit 9 without waiting) and
  `run_orphan_selftest()` was added to check 12.
- **Acceptance expectations lagged new output:** `scripts/test.ps1` was
  updated for the Phase 10 version/banner/phase strings, the extended check
  8 and 12 messages, the three `wait_status` lines, `wait_status` counters in
  `User launch`, the tagged PID/parent task table and help text; the final
  six-case run passed with these checks.
- **Integration/wiring fixes:** new statistics fields, self-test helper
  functions and the user-program formatted output required compile and
  format-string wiring fixes before the final build. The final build produced
  only the known `core` future-incompatibility warning.

No other build or runtime failures occurred during final verification. The
Legacy/BIOS `Mouse : not detected` condition is the same QEMU headless
limitation documented in earlier phases, not a Phase 10 regression.

## 6. Known limitations

- **Process model:** still one fixed user window (`0x2000_0000..0x2020_0000`),
  one embedded ELF linked at `0x2000_0000`, a four-page zeroed stack, no
  multiple programs/ramfs/initrd, no `fork`/`exec`, no filesystem and no
  dynamic linker. `spawn` always loads the same ELF with startup argument 1
  and returns a generation-tagged PID. `wait` remains parent-only with a
  fixed 500-tick timeout and reaps on success; `wait_status` only reports
  finished zombie children of the caller (no running/stopped states, no
  asynchronous signals) and returns `-1` after reaping, for stale/non-child
  PIDs, or while the child is still running.
- **PID generation:** PIDs encode the slot in the low byte and a 24-bit
  per-slot generation in the upper bits. The generation wraps after
  16,777,215 allocations of the same slot, at which point an ancient PID
  could alias a current one; PIDs fit in 32 bits and stats store the tagged
  value as `u32`, with `0` reserved for kernel/no parent/free.
- **Orphans:** only finished orphan **user** tasks (`cr3 != 0`,
  `parent_pid == 0`, `orphan`) are auto-reaped by the idle task; finished
  kernel orphans (`cr3 == 0`) remain until explicitly reaped or their slot is
  reused. Running orphans keep running until they exit. Preferring the idle
  task when an orphan zombie is pending can delay other ready work by one
  scheduling turn.
- **Synchronisation:** `WaitQueue` is FIFO but bounded to eight registered
  waiters (matching the eight task slots). Timed waits and `lock_timeout`
  rely on 10 ms timer ticks and wrapping 32-bit tick deadlines, so timeouts
  are tick-granular. `SleepMutex::lock` has no timeout by design and spins if
  contended with interrupts disabled; the timeout path is not intended for
  interrupt-disabled contexts. The lock-timeout probe is single-task
  self-contention plus the untimed two-worker lock test; there is no
  condition variable, semaphore, event or priority-inheritance API, and no
  stress coverage for many simultaneous waiters.
- **User-mode memory and faults:** no per-segment read/write/execute
  permissions, NX or guard page; pointer validation checks mapping/range in
  the fixed window only. System calls still use `int 0x80` on both editions
  (not x86-64 `syscall`/`sysret`). Ring-3 CPU faults terminate only the
  faulting task with status `-(vector + 1)`; CR2 is recorded only for `#PF`
  (other vectors store 0), kernel-mode faults still halt the machine, and
  only the embedded fault test exercises a ring-3 exception.
- **GUI and input:** three fixed non-overlapping windows (Console, System,
  Tasks), no dragging/overlapping windows, back buffer, widgets or per-window
  event queues; only status windows track row damage; the pointer is a
  save-under bitmap. Per-window line editors are single-line (32 bytes) with
  no history, and no in-OS consumer reads committed lines yet (`take_line`
  exists but neither shell nor status windows call it). Ctrl/Alt chords are
  not routed into editing. Serial transmit uses the IRQ4 THRE path with a
  bounded polled fallback for early/masked contexts; the PS/2 keyboard timer
  poll remains as a counted missed-edge fallback; PS/2 mouse is verified on
  Modern only (Legacy headless QEMU reports no auxiliary device).
- **Clock:** resync is coarse (one non-blocking RTC read per elapsed second),
  the monotonic offset only increases so a forward CMOS correction may lag,
  and there is no timezone/DST/NTP handling or deadline conversion. `uptime`
  remains tick-based and resets at boot. The century register is assumed to
  exist or falls back to 20xx; `Stats::last_clock` is 32-bit whole seconds
  while `clock_ms`/wall epochs are 64-bit. `wake_expired` scans all eight
  slots each timer tick.
- **Platform:** single CPU, eight task slots with fixed 16 KiB heap stacks,
  4 GiB frame allocator, no SMP/USB/PCI/Secure Boot, no ACPI MADT parsing
  (ISA IRQs used as GSIs), and QEMU TCG-only testing (Legacy BIOS, Modern
  BIOS, Modern UEFI x64). Real hardware, KVM/Hyper-V and Secure Boot are
  untested.

## 7. Recommended next task: Phase 11

1. **Programs and memory protection:** multiple embedded programs or a small
   ramfs/initrd with program names passed to `spawn` (replacing the single
   ELF / arg-1 convention), per-segment user permissions with NX and a guard
   page, and stress tests for many children/orphans across slot reuse.
2. **Synchronisation and scheduling:** condition variables/semaphores, sorted
   wait-queue deadlines, `lock_timeout` under real multi-task contention, and
   priority or fair-share scheduling if needed.
3. **GUI framework:** overlap/drag support with a back buffer and rectangular
   damage regions, per-window event queues/widgets, an in-OS consumer for
   committed editor lines or a terminal surface, and Ctrl/Alt chord delivery.
4. **Platform and verification:** real-hardware input retest (PS/2 mouse on
   Legacy, UART at physical speeds), ACPI MADT parsing, KVM and Secure Boot
   evaluation, and broader serial TX/RX stress.

See [README.md](../README.md) for the full build/test instructions, measured
results and consolidated limitations, and
[phase9-report.md](phase9-report.md) for the Phase 9 baseline.
