# Nano OS - Phase 21 report

## 1. Objective

Phase 21 adds descriptor readiness multiplexing (`SYS_POLL`, syscall 46) to
the ring-3 runtime over files and the Phase 20 anonymous pipes, while keeping
both Nano OS editions (Legacy i686/BIOS Multiboot2 and Modern x86-64/BIOS+UEFI
Limine revision 6) building and booting from their ISO images.

The concrete scope delivered was:

- Syscall 46 `SYS_POLL(PollFd *fds, count, timeout_ms)` accepting up to
  `MAX_POLL_FDS = 16` 8-byte records (`fd: i32` @0, `events: i16` @4,
  `revents: i16` @6), flags `POLLIN = 0x0001`, `POLLOUT = 0x0004`,
  `POLLERR = 0x0008`, `POLLHUP = 0x0010` and `POLLNVAL = 0x0020`, and a signed
  32-bit millisecond timeout (`0` probe, positive bounded wait, negative
  indefinite wait). It returns the number of entries with nonzero `revents`,
  `0` on timeout or `-1` for invalid pointer/count arguments.
- Readiness rules for initrd/tmpfs files, pipe read/write ends, console
  write descriptors 1/2, negative fds (ignored with zero revents), fd 0 and
  invalid/stale descriptors (`POLLNVAL`), with always-reported `POLLERR`,
  `POLLHUP` and `POLLNVAL`.
- Blocking poll waits on a global timed `POLL_WAIT` FIFO queue with a
  readiness-predicate recheck; pipe data writes, reads freeing space and pipe
  end releases wake pollers so a blocked call returns early when ready or `0`
  on timeout. Positive timeouts round up to 10 ms scheduler ticks (capped at
  1,000,000 ticks) and the timeout value is normalized as signed 32-bit on both
  architectures.
- Ring-3 runtime wrapper `poll(&mut [PollFd], i32)` and `PollFd`, a
  `/bin/nano-cat poll` probe (exit status 12) covering argument rejection, pipe
  read/write readiness, full-ring transitions, blocking wakeups by forked
  writers and readers, finite and indefinite timeouts, EOF/HUP, broken-pipe
  ERR, mixed pipe/tmpfs/initrd/console/negative/invalid fds and cleanup, plus
  self-test check 24 with poll statistics and the `User poll` diagnostic line.
- Version `0.21.0`, updated boot banner, `PHASE21 SELFTEST PASS/FAIL` markers,
  24-check numbering, updated README, this report and fresh `dist/phase21-*`
  build/unit/acceptance/serial evidence, preserving all Phase 19/20 files and
  `dist/phase19-*`/`dist/phase20-*` artifacts untouched.

Everything remains `no_std`/`no_main` Rust; assembly is limited to entry,
context, interrupt, CPU and low-level I/O stubs. There are no new external
dependencies. The embedded initrd remains immutable and read-only, tmpfs files
remain data-only, and the work does not add `select`/`epoll`, asynchronous I/O,
signals, sockets, named FIFOs or threads.

Status: **complete and verified**. The release build succeeded; image-builder
unit tests passed 9/9; `scripts/test.ps1 -SkipBuild` passed 12/12 QEMU cases
(exit code 33); Legacy BIOS, Modern BIOS and Modern UEFI each reported 24/24
checks `PASS` and `PHASE21 SELFTEST PASS` with a 2 MiB ATA disk, and the
no-disk acceptance run also reported `PHASE21 SELFTEST PASS`.

## 2. What was implemented

### 2.1 `SYS_POLL` validation and readiness evaluation

- **Syscall entry.** `kernel/core/src/user.rs` defines `SYS_POLL = 46`,
  `MAX_POLL_FDS = 16`, `POLLIN = 0x0001`, `POLLOUT = 0x0004`, `POLLERR = 0x0008`,
  `POLLHUP = 0x0010`, `POLLNVAL = 0x0020` and a static
  `POLL_WAIT: WaitQueue`. Dispatch increments `POLL_CALLS`, rejects
  `count > MAX_POLL_FDS` or a nonzero count whose `count * 8` byte array is not
  user-writable (`INVALID_CALLS` incremented, returns `-1`), normalizes the
  timeout from register `c` with `c as u32 as i32` and delegates to
  `poll_wait_impl(a, count, timeout_ms as i64)`.
- **Per-entry revents.** `poll_entry_revents(fd, events)` returns `0` for
  negative fds; for console fds 1 and 2 returns `POLLOUT` only when requested;
  for any other fd resolves the caller's live descriptor through `current_fd`
  and otherwise returns `POLLNVAL`. `KIND_INITRD`/`KIND_TMPFS` descriptions
  report `POLLIN` when readable and requested and `POLLOUT` when writable and
  requested. `KIND_PIPE` descriptions report `POLLNVAL` if the slot index is
  out of range or unowned; read ends report `POLLIN` when data is buffered or
  writers are zero (if requested) and always report `POLLHUP` once writers are
  zero; write ends report `POLLOUT` when requested, readers remain and the ring
  is not full, and always report `POLLERR` once readers are zero. Unknown kinds
  return `POLLNVAL`.
- **Array scan.** `poll_evaluate(pointer, count, commit)` walks each record
  with unaligned reads of `i32 fd` at `+0` and `u16 events` at `+4`, computes
  `revents` and (when `commit` is true) writes `u16 revents` at `+6`. It counts
  entries with nonzero revents and how many of those contain `POLLNVAL`.
  Callers validate writability before invoking it and hold interrupts disabled
  while scanning/committing.

### 2.2 Blocking waits, timeouts and wakeups

- **Timeout conversion.** `poll_timeout_ticks(timeout_ms)` returns `None` for
  negative values (deadline `u32::MAX`) and
  `min((timeout_ms as u64 + 9) / 10, 1_000_000)` ticks for nonnegative values,
  rounding up to the 10 ms timer tick and capping at 1,000,000 ticks.
- **Wait loop.** `poll_wait_impl()` probes immediately with interrupts disabled
  and commits every `revents` field. If any entry is ready it adds the ready
  count and `NVAL` count to `POLL_READY_FDS`/`POLL_NVAL`, counts a blocked call
  in `POLL_BLOCKED` if it had slept and returns the ready count. A zero timeout
  or elapsed deadline returns `0` (a positive timeout that actually expired
  increments `POLL_TIMEOUTS`; `NVAL` entries still contribute to `POLL_NVAL`).
  Otherwise it sleeps on `POLL_WAIT` through `task::wait_on(&POLL_WAIT,
  deadline, || poll_evaluate(..., false).ready > 0)` so a wakeup rechecks
  readiness before sleeping again; any sleep marks the call as blocked.
- **Wake sources.** Pipe reads that free ring space, pipe writes that add data
  and pipe end releases in `pipe_end_release()` call `POLL_WAIT.wake_all()`.
  A single shared wait queue avoids per-fd registration but wakes all pollers on
  any pipe state change.
- **Statistics.** `Stats` and the `user` command add `poll_calls`,
  `poll_blocked`, `poll_timeouts`, `poll_ready_fds` and `poll_nval` and print
  the `User poll` line.

### 2.3 Ring-3 runtime and self-test check 24

- **Runtime.** `kernel/user/src/runtime.rs` adds `SYS_POLL = 46`, `POLLIN`,
  `POLLOUT`, `POLLERR`, `POLLHUP`, `POLLNVAL`, `POLL_MAX_FDS = 16`,
  `#[repr(C)] PollFd { fd: i32, events: i16, revents: i16 }` with
  `PollFd::new` and `poll(&mut [PollFd], i32) -> i64` wrapping `SYS_POLL`
  with the array pointer, count and timeout.
- **Probe.** `kernel/user/src/cat.rs` adds `check_poll()`, selected by
  `/bin/nano-cat poll` and exiting with status 12, printing:

  ```text
  [cat] startup: argc=2 argv=[/bin/nano-cat, poll]
  [cat] poll: pipes/files readiness, blocking fork wakeups, timeout, EOF/HUP, ERR and NVAL ok
  ```

  The probe verifies:
  1. Argument validation: null array with count 1 returns `-1`; count 17
     returns `-1`; null array with count 0 returns `0`.
  2. Pipe readiness transitions: fresh empty read end has zero revents; writing
     `abc` makes both the read (`POLLIN`) and write (`POLLOUT`) ends ready
     (return 2); draining and filling all 1,024 bytes leaves only `POLLIN` on
     the read end (return 1); reading one byte makes the write end `POLLOUT`;
     mismatched event masks report zero revents; both ends close.
  3. Blocking wait woken by a forked writer: the child closes its read end,
     sleeps 6 ticks, writes `wake`, closes the writer and exits 36; the parent
     closes its writer and `poll(read, 1000)` returns 1 with `POLLIN`, reads
     `wake`, reaps status 36; with writers gone the read end reports
     `POLLIN | POLLHUP`, reports `POLLHUP` alone for `events = 0` and reads `0`.
  4. Timeout: with an empty ring and open writer, `poll(read, 30)` returns `0`
     and sets `revents = 0`.
  5. Broken pipe: after the last read end closes, `poll(write, POLLOUT)`
     returns 1 with `POLLERR`.
  6. Mixed array: one 7-entry poll over empty pipe reader, pipe writer,
     `fd = -1`, invalid fd 99, tmpfs `/poll-file` opened `O_RDWR`, initrd
     `/etc/motd` opened `O_RDONLY` and fd 0 returns 5 ready entries with
     `0`, `POLLOUT`, `0`, `POLLNVAL`, `POLLIN | POLLOUT`, `POLLIN` and
     `POLLNVAL`; descriptors close and `/poll-file` is unlinked.
  7. Child blocked in indefinite poll: a forked child closes its writer and
     calls `poll(read, -1)`; the parent closes its reader, sleeps 5 ticks,
     writes `go`, closes the writer and reaps the child's status 37 after the
     child observes `POLLIN`, reads `go`, closes and exits 37.
- **Self-test 24.** `kernel/core/src/user.rs` adds `run_poll_selftest()`,
  invoked by `kernel/core/src/selftest.rs` after check 23. It snapshots `Stats`
  and descriptor state, spawns `/bin/nano-cat poll`, joins with a 3000-tick
  bound, checks the child finished with status 12 and was reaped, requires
  exact deltas `poll_calls == 15`, `poll_blocked >= 3`, `poll_timeouts == 1`,
  `poll_ready_fds == 14`, `poll_nval == 2`, zero active pipes, zero active
  fds/descriptions, peak descriptions at least 8 and an empty valid tmpfs, and
  prints `[24/24] poll readiness`. Check labels across the kernel use `/24`
  and `shell.rs` prints `PHASE21 SELFTEST PASS/FAIL` with the updated
  `selftest` help text mentioning poll readiness.

### 2.4 Version, diagnostics, acceptance harness and documentation

- **Version and strings.** Version `0.21.0` in `Cargo.toml`, `Cargo.lock`,
  `kernel/core/src/lib.rs`, `ramfs.rs` (`/etc/version` and `/etc/motd`),
  `user.rs` (`VERSION=0.21.0`), `framebuffer.rs`, `boot.rs`, both kernel entry
  points and the three user programs' version checks. The boot banner prints
  `Phase 21 - poll readiness multiplexing for files and pipes with blocking
  wakeups, timeouts, EOF/HUP and broken-pipe errors`. All source self-test
  labels were renumbered from `/23` to `/24`.
- **Diagnostics.** `Stats` and `user` add:

  ```text
  User poll   : 15 poll, 3 blocked, 1 timed out, 14 ready fds, 2 nval; POLLIN/POLLOUT on files and pipes
  ```

  The cumulative `User tmpfs`, `User fork` and `User pipes` counters changed as
  a result of the additional poll probe operations (shown in section 3).
- **Acceptance harness.** `scripts/test.ps1` is updated to Phase 21: payload
  names `phase21`, version `0.21.0`, the Phase 21 banner, `PHASE21 SELFTEST
  PASS`, `/24` check numbering, the exact check 24 line and probe output, the
  `User poll` line, updated cumulative `User tmpfs`/`User fork`/`User pipes`
  and `wait_status (last 37)` expectations, and the updated `help` text. It
  still runs the same 12 QEMU cases (three main disk configurations, no-disk
  selftest, Legacy keyboard help, Modern keyboard, Modern mouse, Legacy reboot
  persistence boots 1-2 and Modern UEFI corruption/recovery boots 1-3).
- **Documentation.** `README.md` and this report document the poll ABI,
  readiness rules, timeout/wakeup behavior, probe/check 24, measured
  sizes/hashes/logs and limitations. Source doc comments in `user.rs`,
  `selftest.rs`, `runtime.rs`, `cat.rs` and `shell.rs` describe the new paths.
- **Preservation.** Phase 19/20 reports, files and `dist/phase19-*`/
  `dist/phase20-*` evidence were left untouched.

## 3. Measured results

Artifacts from the verified Phase 21 release build (`scripts/build.ps1`):

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 1,015,808 bytes (496 image sectors) |
| `dist/NanoOS-Modern.iso` | 9,435,136 bytes (4,607 image sectors) |
| `nano-kernel-legacy` (i686 ELF) | 274,048 bytes |
| `nano-kernel-modern` (x86-64 ELF) | 303,856 bytes |
| `nano-user` (i686 ELF) | 19,168 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 65,772 bytes |
| `nano-user` (x86-64 ELF) | 15,264 bytes |
| `nano-helper` (x86-64 ELF) | 16,824 bytes |
| `nano-cat` (x86-64 ELF) | 65,992 bytes |
| `dist/phase21-build.log` | 6,626 bytes |
| `dist/phase21-unit.log` | 2,482 bytes |
| `dist/phase21-acceptance.log` | 17,128 bytes |
| `dist/phase21-serial-legacy-bios.txt` | 19,761 bytes |
| `dist/phase21-serial-modern-bios.txt` | 23,229 bytes |
| `dist/phase21-serial-modern-uefi.txt` | 25,274 bytes |

Image hashes:

```text
NanoOS-Legacy.iso  SHA-256 FDF2858BF0DD858E92E4EC75F5CD7AD7D420486C5E5BAB30B3F4EF251EAC4201
NanoOS-Modern.iso  SHA-256 233F9BF0498C5FAA9C57C8D78948BE6580D63807CBB744DC1F199690879B6CDD
```

The embedded initrd totals **97,521 bytes on Legacy** (19,168 + 12,520 +
65,772 + 54 + 7) and **98,141 bytes on Modern** (15,264 + 16,824 + 65,992 +
54 + 7).

Comparison with Phase 20:

| Metric | Phase 20 | Phase 21 | Difference |
| --- | --- | --- | --- |
| Legacy ISO | 1,007,616 B | 1,015,808 B | +8,192 B |
| Modern ISO | 9,422,848 B | 9,435,136 B | +12,288 B |
| Legacy kernel | 265,856 B | 274,048 B | +8,192 B |
| Modern kernel | 291,568 B | 303,856 B | +12,288 B |
| i686 `nano-user` | 19,168 B | 19,168 B | 0 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 61,676 B | 65,772 B | +4,096 B |
| x86-64 `nano-user` | 15,264 B | 15,264 B | 0 B |
| x86-64 `nano-helper` | 16,824 B | 16,824 B | 0 B |
| x86-64 `nano-cat` | 57,800 B | 65,992 B | +8,192 B |
| Embedded initrd (Legacy) | 93,425 B | 97,521 B | +4,096 B |
| Embedded initrd (Modern) | 89,949 B | 98,141 B | +8,192 B |
| Legacy BIOS serial log | 19,286 B | 19,761 B | +475 B |
| Modern BIOS serial log | 22,752 B | 23,229 B | +477 B |
| Modern UEFI serial log | 24,799 B | 25,274 B | +475 B |

The kernel growth carries the global `POLL_WAIT` queue, `SYS_POLL`
validation/dispatch, readiness evaluation for regular files/pipes/console,
timeout conversion and wait loop, `POLL_WAIT` wake calls in pipe paths, poll
counters/diagnostics and check 24; `nano-cat` grew for `check_poll()` and its
wrapper usage, while `nano-user` and `nano-helper` ELF sizes did not change.

Additional measured results from the fresh Phase 21 logs:

- **Build and unit tests:** release build succeeded with no warnings from Nano
  OS sources (only the known `core` future-incompatibility notice);
  `cargo test -p nano-image-builder --release` passed **9/9**, `0 failed`.
- **Acceptance:** `scripts/test.ps1 -SkipBuild` passed **12/12** QEMU cases
  with exit code 33, ending with `=== All Phase 21 tests passed ===`, and
  reported `PASS: primary superblock at LBA 0 was repaired to match backup LBA
  1.`
- **All three main disk configurations** (Legacy BIOS, Modern BIOS, Modern
  UEFI) reported **24/24** checks `PASS` and `PHASE21 SELFTEST PASS`, with the
  identical new check line:

  ```text
  [24/24] poll readiness      : PASS (ring-3 probe exit 12, 15 poll, 3 blocked, 1 timeout, 14 ready fds, 2 nval, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  ```

  The probe printed:

  ```text
  [cat] startup: argc=2 argv=[/bin/nano-cat, poll]
  [cat] poll: pipes/files readiness, blocking fork wakeups, timeout, EOF/HUP, ERR and NVAL ok
  ```

  Checks 20-23 retained their results under `/24` numbering:

  ```text
  [20/24] persistent store     : PASS (CRC32 0xcbf43926, ATA 4096 sectors, slots 8, snapshots 63/106 B, verify ok, restore a/b ok, corrupt payload rejected, backup recovered, ring-3 probe exit 7, save 6 load 4 verify 5 delete 4 status 2, format denied, store 4 save/4 load, tmpfs empty)
  [21/24] shared descriptors  : PASS (ring-3 probe exit 9, fds 3..10, 5 dup, 2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  [22/24] fork and exec        : PASS (ring-3 probe exit 10, 3 fork, 1 exec, 2 failed exec rolled back, 3 fds inherited by fork, 1 cloexec closed on exec, descriptors 0/0 active, tmpfs empty, reaped)
  [23/24] anonymous pipes    : PASS (ring-3 probe exit 11, 11 pipe, 16 read/17 write calls, 3775 B read/5823 B written, 2 blocked reads, 2 blocked writes, 3 EOF reads, 2 broken writes, 2 would-block, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  ```

- **No-disk acceptance case:** the dedicated Legacy BIOS run passed with
  `Disk        : none detected on the primary IDE channel`,
  `Store       : unavailable; tmpfs snapshots remain in-memory only`,
  `[cat] store: no ATA disk, save/load/verify/delete rejected, format denied`,
  `[20/24] persistent store     : PASS (CRC32 0xcbf43926, no ATA disk: kernel
  ops skipped, ring-3 probe exit 7, save 2 load 1 verify 1 delete 1 status 1,
  format denied, tmpfs empty)`, PASS results for checks 21-24 (including
  `[24/24] poll readiness      : PASS`), `PHASE21 SELFTEST PASS`,
  `Snapshot    : none (0 bytes), 3 saved, 6 restored, 3 discarded` and
  `User store  : no ATA disk (0), 0/8 slots, 2 save, 1 load, 1 verify, 1
  delete, 1 status, 1 format denied (syscalls 34-39)`.
- **Persistence across reboot (Legacy BIOS, same 2 MiB image):** the harness
  verified the Phase 21 banner and store messages: boot 1 wrote `/persist`
  (`phase21`, 7 bytes), saved `keep1` (62 bytes, slot 0) and ended at
  `Total: 1 of 8 slots used, 62 B; generation 2, primary+backup superblocks
  valid`; boot 2 verified and loaded `keep1`, reported `tmpfs /persist (7
  bytes): phase21`, `Total: 1 entries (0 dirs, 1 files, 0 unlinked-open), 7
  bytes; heap 1 nodes, 7 B capacity`, `Snapshot    : none (0 bytes), 0 saved, 1
  restored, 0 discarded`, deleted `keep1` and ended at `Total: 0 of 8 slots
  used, 0 B; generation 3, primary+backup superblocks valid`.
- **Corruption and recovery across boots (Modern UEFI, same 2 MiB image):**
  boot 1 saved `keep1` (62 B, slot 0) and `keep2` (57 B, slot 1), ending at
  `Total: 2 of 8 slots used, 119 B; generation 3, primary+backup superblocks
  valid`. After flipping payload byte 20 of slot 0, boot 2 rejected `keep1`
  on verify and load with `integrity check failed (CRC32 or snapshot
  structure)`, verified `keep2` (`slot 1, 57 bytes`), left tmpfs at
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity`, deleted `keep1` and ended at `Total: 1 of 8 slots used, 57 B;
  generation 4, primary+backup superblocks valid`. After zeroing LBA 0, boot 3
  printed `Store       : formatted, generation 4, 1/8 named snapshots, 57 B
  stored; recovered from backup superblock` and `Counters    : 0 format, 0
  save, 0 load, 0 verify, 0 delete, 0 corrupt, 0 I/O errors, 1 backup
  recoveries`, verified and deleted `keep2` (ending at `Total: 0 of 8 slots
  used, 0 B; generation 5, primary+backup superblocks valid`), and the harness
  confirmed LBA 0 matched LBA 1 byte-for-byte with magic `N17STORE`.
- **`ramfs` catalog:** 5 files, 3 executables with totals `97521 bytes`
  (Legacy) and `98141 bytes` (Modern); the file sizes matched the ELF sizes in
  the table above.
- **`tmpfs` summary after the disk self-test (all three main configurations):**
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity`, `Limits      : path <= 256 B, component <= 64 B, file <= 65536
  B, mode mask 0777, ids <= 65534`, `Mounts      : 3 active policy entries,
  longest-prefix matching (run 'mounts')`, `Peaks       : 13 nodes, 65600 B
  capacity; 60 data growths` and `Snapshot    : none (0 bytes), 3 saved, 10
  restored, 3 discarded`. `mounts` reported 3 entries and `Total: 3 mount(s), 8
  slot(s)`; `store` reported `Store       : formatted, generation 9, 0/8 named
  snapshots, 0 B stored; recovered from backup superblock` and `Counters    :
  1 format, 4 save, 4 load, 6 verify, 4 delete, 2 corrupt, 0 I/O errors, 1
  backup recoveries`.
- **`user` counters on all three main disk configurations:** identical
  deterministic `User tmpfs  : 0 live nodes (0 dirs, 0 files, 0 unlinked-open,
  0 B stored, 0 B capacity, 64 KiB cap), 50 create, 26 mkdir, 26 rmdir, 8
  rename, 3 truncate, 69 file writes (258 bytes), 70 seek, 47 unlink`;
  `User meta   : 42 stat, 22 chmod, 0 chown, 6 utimens`;
  `User mounts : 3 active policy entries, 0 mount changes, 10 mount_get`;
  `User snap   : none (0 B), 2 save, 4 restore, 2 discard`;
  `User store  : formatted (9), 0/8 slots, 6 save, 4 load, 5 verify, 4 delete,
  2 status, 1 format denied (syscalls 34-39)`;
  `User fds    : 0 open fds, 0 active shared descriptions (peak 8 of 64), 5
  dup, 2 dup2, 46 fcntl, 5 inherited, 3 close-on-spawn skipped; fds 3..10`;
  `User fork   : 8 fork, 1 exec, 2 failed exec, 13 descriptors inherited by
  fork, 1 close-on-exec closed; deep-copied address spaces keep PIDs across
  exec`;
  `User pipes  : 0 active of 8 (1024 B ring each), 17 pipe, 21 read (3785 B),
  21 write (6856 B), 2 blocked reads, 2 blocked writes, 4 EOF reads, 2 broken
  writes, 2 would-block`;
  `User poll   : 15 poll, 3 blocked, 1 timed out, 14 ready fds, 2 nval;
  POLLIN/POLLOUT on files and pipes`; and `User initrd : 5 files (3
  executables), 97 open, 72 read (536 bytes), 144 close, 71 brk (last
  0x20100000, 28 heap pages mapped, 28 released)`. `User ELF` reported `19168 +
  12520 + 65772` bytes on Legacy and `15264 + 16824 + 65992` bytes on Modern.
  `User ABI`/`User launch` values vary slightly between boots and editions (the
  fresh Legacy log shows 134 writes / 14 yield / 31 wait_status; the Modern
  BIOS and UEFI logs show 135 writes / 8 sleep with 34 or 30 wait_status,
  respectively, and differing PIDs and clock values).
- **Earlier checks remain passing:** checks 1-23 were retained or renumbered to
  `/24`; all 24 checks report `PASS` on the three main disk configurations.
- RTC timestamps, COM1 IRQ counts and boot addresses vary between boots, as
  expected; the deterministic assertions are those in `scripts/test.ps1` and
  the canonical serial logs saved under `dist/phase21-serial-*.txt`.

## 4. Known limitations

- **Poll scope:** `SYS_POLL` accepts at most 16 `PollFd` entries and reports
  readiness only (`POLLIN`/`POLLOUT`/`POLLERR`/`POLLHUP`/`POLLNVAL`). It is not
  a `select`/`pselect`/`ppoll`/`epoll` replacement, has no edge-triggered mode,
  signal mask integration or per-descriptor readiness callbacks. All pollers
  sleep on one global `POLL_WAIT` FIFO queue that is woken by any pipe state
  change, causing thundering-herd wakeups and no fairness per fd. Positive
  timeouts round up to the 10 ms scheduler tick and are capped at 1,000,000
  ticks; negative timeouts wait indefinitely with deadline `u32::MAX`.
  Readiness is advisory current state: it does not consume data or reserve
  space, so another task can change readiness before the caller acts. Console
  fd 0, directory kinds, execute-only/unusual access modes and future file
  kinds report `POLLNVAL`; only console write fds 1 and 2 are recognized.
  Regular-file readiness is reported whenever readable/writable rather than
  EOF-aware beyond descriptor access mode.
- **Pipe, descriptor and process model scope:** only anonymous in-kernel ring
  pipes exist (at most eight, fixed 1,024-byte rings, no runtime resize);
  writes larger than free space return an immediate partial count and block
  only when the ring is completely full. `fcntl` supports only `F_GETFD`,
  `F_SETFD` (`FD_CLOEXEC`), `F_GETFL` and `F_SETFL` (`O_NONBLOCK` on pipe
  descriptions). There are no signals, job control, sockets, `socketpair`,
  named FIFOs, `pipe2`, descriptor passing, `dup3`, `close_range`, open-time
  `O_NONBLOCK`, `F_DUPFD`, locking, mutable environments, `setuid`/`setgid`,
  threads or shared memory. `fork` still deep-copies the complete 2 MiB user
  window eagerly with no copy-on-write, demand paging or ASLR; `exec` loads
  only immutable initrd ELFs (`nano-user`, `nano-helper`, `nano-cat`) and tmpfs
  files remain data-only. Each task has fixed fds 3..10, the system a fixed
  64-description table and eight task slots; offsets remain 32-bit. Startup
  vectors keep the fixed environment and limits; scheduling, wait queues,
  heaps, stack pages, guard page and W^X/NX scope remain as in Phase 19/20.
- **Inherited storage/tmpfs limits:** the persistent store, tmpfs, mount
  policy, metadata and memory bounds remain as in Phases 16/17: polled
  primary-master LBA28 ATA PIO only, eight fixed 320-sector snapshot slots with
  a 160 KiB payload cap, no journaling/authenticated checksums or automatic
  save/load; volatile heap-backed tmpfs with path <= 256 B, component <= 64 B,
  file <= 64 KiB and eight mount entries; immutable read-only initrd as the
  lower layer; 16-bit uid/gid and RTC-second timestamps.
- **Platform verification:** verified only under QEMU TCG 11.1.0 on Legacy
  BIOS, Modern BIOS and Modern UEFI x64 (with and without a raw 2 MiB IDE
  disk); no real hardware, KVM, real ATA/SATA/AHCI, Secure Boot or USB testing.
  Legacy QEMU does not expose NX or an auxiliary mouse, so its NX probe is
  skipped and `Mouse : not detected` while synthetic decoder tests run. See
  `docs/phase16-report.md`, `docs/phase17-report.md`, `docs/phase18-report.md`,
  `docs/phase19-report.md`, `docs/phase20-report.md` and earlier reports for
  additional retained limitations.

## 5. Verification summary

| Check | Command | Result |
| --- | --- | --- |
| Build | `powershell -ExecutionPolicy Bypass -File scripts/build.ps1` | PASS, both ISOs produced; `dist/phase21-build.log` |
| Unit tests | `cargo test -p nano-image-builder --release` | PASS 9/9; `dist/phase21-unit.log` |
| Acceptance | `powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` | PASS 12/12 cases; `dist/phase21-acceptance.log` |
| Canonical serials | QEMU with 2 MiB `-DiskPath` on Legacy BIOS, Modern BIOS, Modern UEFI | `PHASE21 SELFTEST PASS` with 24/24 checks; `dist/phase21-serial-*.txt` |

Phase 21 is closed with both independent editions and ISO images verified,
documentation updated and fresh Phase 21 evidence captured under `dist/`.
