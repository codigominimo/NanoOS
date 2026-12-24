# Nano OS - Phase 22 report

## 1. Objective

Phase 22 adds Linux-style `epoll` readiness objects (`SYS_EPOLL_CREATE1`,
`SYS_EPOLL_CTL`, `SYS_EPOLL_WAIT`) over the Phase 21 poll readiness model
for initrd/tmpfs files and the Phase 20 anonymous pipes, while keeping both
Nano OS editions (Legacy i686/BIOS Multiboot2 and Modern x86-64/BIOS+UEFI
Limine revision 6) building and booting from their ISO images.

The concrete scope delivered was:

- Syscalls 47-49: `SYS_EPOLL_CREATE1(flags)` with `EPOLL_CLOEXEC = 1`,
  `SYS_EPOLL_CTL(epfd, packed, event_ptr)` with the operation (`ADD = 1`,
  `DEL = 2`, `MOD = 3`) in bits 8..15 and the target fd in bits 0..7, and
  `SYS_EPOLL_WAIT(epfd, wait_ptr)` reading a 16-byte request block
  `{ events_ptr: u64 @0, maxevents: u32 @8, timeout_ms: i32 @12 }`.
- Packed 12-byte `EpollEvent { events: u32 @0, data: u64 @4 }` records with
  event bits `EPOLLIN = 0x001`, `EPOLLOUT = 0x004`, `EPOLLERR = 0x008`,
  `EPOLLHUP = 0x010` and an opaque 64-bit `data` cookie.
- Fixed limits `MAX_EPOLLS = 8`, `MAX_EPOLL_ENTRIES = 16` per instance
  (128 interest slots total), `MAX_EPOLL_EVENTS = 16` per wait, and
  `KIND_EPOLL = 4` description kind. Registered interests retain their target
  shared descriptions until `DEL` or the last epoll descriptor closes; epoll
  nesting is rejected and interests survive closing the original target fd.
- Readiness reuses the shared `description_revents()` evaluation: initrd/tmpfs
  files report `EPOLLIN`/`EPOLLOUT` by access mode, pipe read ends report
  `EPOLLIN` when data is buffered or writers are gone and always `EPOLLHUP`
  once writers reach zero, pipe write ends report `EPOLLOUT` while readers
  remain and space exists and always `EPOLLERR` once readers reach zero.
- Blocking waits sleep on the shared timed `POLL_WAIT` FIFO with an
  `epoll_any_ready()` recheck; timeouts follow `poll_timeout_ticks()` (negative
  indefinite, zero immediate, positive rounded up to 10 ms ticks capped at
  1,000,000).
- Ring-3 runtime wrappers `epoll_create1`, `epoll_ctl`, `epoll_wait`,
  `EpollEvent` and constants, a `/bin/nano-cat epoll` probe (exit status 13)
  covering validation, cookies and order, retained interests, blocking fork
  wakeups, HUP/ERR, timeouts, mixed files and cleanup, self-test check 25 with
  epoll statistics and the `User epoll` diagnostic line.
- Version `0.22.0`, updated boot banner, `PHASE22 SELFTEST PASS/FAIL` markers,
  25-check numbering, updated README, this report and fresh
  `dist/phase22-*` build/unit/acceptance/serial evidence, preserving all
  Phase 19/20/21 files, reports and `dist/phase19-*`/`dist/phase20-*`/
  `dist/phase21-*` artifacts untouched.

Everything remains `no_std`/`no_main` Rust; assembly is limited to entry,
context, interrupt, CPU and low-level I/O stubs. There are no new external
dependencies. The embedded initrd remains immutable and read-only, tmpfs files
remain data-only, and the work does not add edge-triggered or one-shot modes,
signals, sockets, named FIFOs or threads.

Status: **complete and verified**. The release build succeeded; image-builder
unit tests passed 9/9; `scripts/test.ps1 -SkipBuild` passed 12/12 QEMU cases
(exit code 33); Legacy BIOS, Modern BIOS and Modern UEFI each reported 25/25
checks `PASS` and `PHASE22 SELFTEST PASS` with a 2 MiB ATA disk, and the
no-disk acceptance run also reported `PHASE22 SELFTEST PASS`.

## 2. What was implemented

### 2.1 Epoll objects, syscalls 47-49 and validation

- **Constants and tables.** `kernel/core/src/user.rs` defines
  `SYS_EPOLL_CREATE1 = 47`, `SYS_EPOLL_CTL = 48`, `SYS_EPOLL_WAIT = 49`,
  `KIND_EPOLL = 4`, `MAX_EPOLLS = 8`, `MAX_EPOLL_ENTRIES = 16`,
  `MAX_EPOLL_EVENTS = 16`, `EPOLL_CLOEXEC = 1`, `EPOLL_CTL_ADD = 1`,
  `EPOLL_CTL_DEL = 2`, `EPOLL_CTL_MOD = 3`, `EPOLLIN = 0x001`,
  `EPOLLOUT = 0x004`, `EPOLLERR = 0x008`, `EPOLLHUP = 0x010` and
  `EPOLL_EVENT_MASK = EPOLLIN | EPOLLOUT | EPOLLERR | EPOLLHUP`. Static
  `EPOLLS: [EpollInstance; 8]` holds a `used` flag and a fixed 16-entry
  `EpollEntry { used, desc, events, data }` interest array per instance.
- **`epoll_create_impl`.** Rejects any flag bit outside `EPOLL_CLOEXEC`,
  resolves the caller slot/PID, and with interrupts disabled finds the lowest
  free per-task fd 3..10, an unused epoll slot and a free shared description,
  installs a `KIND_EPOLL` description referring to that slot with the
  descriptor's `cloexec` flag set from `EPOLL_CLOEXEC`, increments
  `EPOLL_CREATE_CALLS` and returns the fd. Allocation failures roll back the
  epoll slot, increment `INVALID_CALLS` and return `-1`.
- **`epoll_ctl_impl`.** Rejects bits above bit 15 in `packed`; decodes the op
  from bits 8..15 and target fd from bits 0..7; requires the op to be ADD, DEL
  or MOD and the target fd to be in 3..10. For ADD/MOD it rejects a null or
  non-user-writable 12-byte event record and any mask bit outside
  `EPOLL_EVENT_MASK`, reading `events: u32` at offset 0 and `data: u64` at
  offset 4 with unaligned reads. Under disabled interrupts it validates the
  caller's epoll fd and `KIND_EPOLL`/live slot, validates the target fd through
  `current_fd` and rejects a `KIND_EPOLL` target (nesting). It searches the
  instance's 16 entries for the target description and a free slot:
  - ADD rejects a duplicate description or a full table, calls
    `retain_description(target_desc)`, and stores the interest.
  - MOD requires an existing entry and updates its `events` mask and `data`
    cookie in place.
  - DEL requires an existing entry, clears it and calls
    `release_description(target_desc)`.
  On success it calls `POLL_WAIT.wake_all()`, increments
  `EPOLL_CTL_SUCCESSES` and returns `0`; every validation failure increments
  `INVALID_CALLS` and returns `-1`.
- **`epoll_wait_impl`.** Requires a non-null user-writable 16-byte request
  block and reads `events_ptr: u64` @0, `maxevents: u32` @8 and
  `timeout_ms: i32` @12. It rejects `maxevents == 0`, `maxevents > 16`, a null
  event buffer or a non-writable `maxevents * 12` byte output area. Under
  disabled interrupts it validates the epoll fd/slot, converts the timeout
  with `poll_timeout_ticks(timeout_ms as i64)`, computes the deadline
  (`u32::MAX` for indefinite or `start + ticks`) and loops:
  `epoll_collect()` walks entries in registration order up to `maxevents`,
  evaluates each used interest with `epoll_entry_revents()`, and if ready
  writes packed 12-byte records (`u32 events` @0, `u64 data` @4) with
  unaligned writes, adds the count to `EPOLL_READY_EVENTS`, counts a blocked
  wait in `EPOLL_BLOCKED` if it slept, and returns the count. A zero timeout
  or expired deadline returns `0` (counting `EPOLL_TIMEOUTS` only when a
  positive timeout actually expired; any elapsed wait that slept counts
  `EPOLL_BLOCKED`). Otherwise the task sleeps on `POLL_WAIT` through
  `task::wait_on(&POLL_WAIT, deadline, || epoll_any_ready(ep_index))`, so a
  wakeup rechecks readiness before sleeping again. Invalid arguments increment
  `INVALID_CALLS` and return `-1`.

### 2.2 Retained interests, readiness, blocking waits and timeouts

- **Description lifecycle.** An epoll interest holds one reference on the
  target shared description via `retain_description()`, independent of the
  target fd table entry; closing the original target fd therefore leaves the
  interest ready until `DEL` or the epoll is destroyed. `release_description()`
  dispatches `KIND_EPOLL` to `epoll_release()`, which clears every used entry,
  drops each retained description reference and resets the instance when the
  last descriptor referring to the epoll description closes. Since epoll
  targets are never epoll descriptions, release recursion stops at files or
  pipes.
- **Readiness mapping.** `epoll_entry_revents(desc_index, requested)` calls the
  shared `description_revents(desc_index, (requested & 0xffff) as u16)` and
  masks the result to `EPOLL_EVENT_MASK`; a `POLLNVAL` result is reported as
  zero. Epoll event bits occupy the low poll bit positions (`EPOLLIN`/`EPOLLOUT`
  requested; `EPOLLHUP` on last writer close and `EPOLLERR` on last reader close
  reported regardless of the requested mask). Files follow readable/writable
  access mode; pipes use the existing ring data/space and reader/writer counts.
  Epoll objects themselves are not pollable as targets and are rejected by
  `epoll_ctl`.
- **Wakeups and timeouts.** Data arrival, space freeing and pipe end releases
  already call `POLL_WAIT.wake_all()`, and successful `epoll_ctl` calls also
  wake `POLL_WAIT`. All pollers and epoll waiters share the single global FIFO
  queue, avoiding per-interest queues at the cost of wake-all broadcast.
  Positive timeouts round up to 10 ms timer ticks and are capped at 1,000,000
  ticks; negative waits use deadline `u32::MAX`.
- **Statistics.** `Stats` and the `user` command add `epoll_create_calls`,
  `epoll_ctl_successes`, `epoll_ready_events`, `epoll_blocked` and
  `epoll_timeouts`; `active_epoll_count()` and `active_epoll_entries()` expose
  live instances and registered interests for check 25.

### 2.3 Ring-3 runtime and self-test check 25

- **Runtime.** `kernel/user/src/runtime.rs` adds `SYS_EPOLL_CREATE1 = 47`,
  `SYS_EPOLL_CTL = 48`, `SYS_EPOLL_WAIT = 49`, `EPOLL_CLOEXEC`,
  `EPOLL_CTL_ADD`/`DEL`/`MOD`, `EPOLLIN`/`EPOLLOUT`/`EPOLLERR`/`EPOLLHUP`,
  `EPOLL_MAX_EVENTS = 16`, `#[repr(C, packed)] EpollEvent { events: u32,
  data: u64 }` with `EpollEvent::new`, `events()` and `data()` accessors, a
  private 16-byte `EpollWaitBlock`, `epoll_create1(flags)`,
  `epoll_ctl(epfd, op, fd, Option<&EpollEvent>)` (packing `(op << 8) | fd` and
  rejecting op/fd above `0xff`) and
  `epoll_wait(epfd, &mut [EpollEvent], timeout_ms)`.
- **Probe.** `kernel/user/src/cat.rs` adds `check_epoll()`, selected by
  `/bin/nano-cat epoll` and exiting with status 13, printing:

  ```text
  [cat] startup: argc=2 argv=[/bin/nano-cat, epoll]
  [cat] epoll: create/ctl/wait, cookies and order, blocking fork wakeups, HUP/ERR, timeout and cleanup ok
  ```

  The probe verifies:
  1. Argument validation and first epoll: `epoll_create1(2)` fails;
     `epoll_ctl` with unopened epoll fd 3 fails; `epoll_create1(EPOLL_CLOEXEC)`
     returns fd 3 and `fcntl(F_GETFD)` reports `FD_CLOEXEC`; an empty epoll
     returns `0` from `epoll_wait(..., 0)`; `epoll_wait(9, ...)` fails;
     non-file target fd 2, unopened target fd 9, adding the epoll to itself,
     event mask `0x8000_0000`, a null ADD event pointer, zero `maxevents`,
     17 `maxevents`, a null wait request and a null event output buffer are all
     rejected with `-1`.
  2. Registration, cookies, order and `maxevents`: adding the pipe read end
     (`EPOLLIN`, cookie `0x1111_2222_3333_4444`) and write end (`EPOLLOUT`,
     cookie `0x5555_6666_7777_8888`) succeeds; duplicate ADD fails. An
     immediate wait returns only the write end with its cookie; after writing
     `abc`, a wait returns two records in registration order (`EPOLLIN` then
     `EPOLLOUT`); a 1-record wait returns only the first. Draining and filling
     all 1,024 bytes leaves only `EPOLLIN` ready; reading one byte makes
     `EPOLLOUT` ready again.
  3. MOD, DEL and close: MOD updates the read interest to cookie
     `0x9999_aaaa_bbbb_cccc` and wait returns the new cookie in place; MOD of
     unopened fd 9 fails; DEL removes both interests; duplicate DEL and MOD
     after DEL fail; both pipe ends close.
  4. Retained interest, blocking fork wakeup and EOF/HUP: an interest is added
     on a new pipe read end and the original read fd is closed. A forked child
     closes its inherited epoll fd, sleeps 6 ticks, writes `wake` (4 bytes) and
     exits 40; the parent closes its writer and `epoll_wait(epfd, 1000)` blocks
     until the child writes, returns 1 with `EPOLLIN` and the registered
     cookie, and reaps status 40. With writers gone, the retained interest
     reports `EPOLLIN | EPOLLHUP`; closing epfd releases the retained target.
  5. Timeout and broken pipe: a second epoll created with flags 0 and only an
     `EPOLLIN` read interest returns `0` from `epoll_wait(epfd, 30)` and
     removes the interest. A write-end interest registered with requested mask
     `EPOLLIN` (cookie `0x202`) reports `EPOLLERR` once the last reader closes;
     DEL succeeds and the writer closes.
  6. Mixed files: a 4-interest epoll over a pipe reader, pipe writer, writable
     tmpfs `/epoll-file` (`O_RDWR|O_CREAT|O_TRUNC`) and read-only initrd
     `/etc/motd` returns 3 ready entries in registration order: `EPOLLOUT`
     (writer, cookie `0x302`), `EPOLLIN | EPOLLOUT` (tmpfs, `0x303`) and
     `EPOLLIN` (initrd, `0x304`); a 2-record wait truncates in order. MOD on
     the initrd interest to `EPOLLOUT` with cookie `0x305` hides it, leaving
     two ready entries; deleting all four interests makes wait return `0`;
     descriptors close and `/epoll-file` is unlinked, and the second epoll
     closes.
- **Self-test 25.** `kernel/core/src/user.rs` adds `run_epoll_selftest()`,
  invoked by `kernel/core/src/selftest.rs` after check 24. It snapshots
  `Stats` and descriptor state, spawns `/bin/nano-cat epoll`, joins with a
  3000-tick bound, checks the child finished with status 13 and was reaped,
  requires exact deltas `epoll_create_calls == 2`,
  `epoll_ctl_successes == 19`, `epoll_ready_events == 19`,
  `epoll_blocked == 2`, `epoll_timeouts == 1`, zero active epolls, interests,
  pipes, fds and descriptions, peak descriptions at least 8 and an empty valid
  tmpfs, and prints `[25/25] epoll readiness`. Check labels across the kernel
  use `/25` and `shell.rs` prints `PHASE22 SELFTEST PASS/FAIL` with the
  updated `selftest` help text mentioning epoll readiness.

### 2.4 Version, diagnostics, acceptance harness and documentation

- **Version and strings.** Version `0.22.0` in `Cargo.toml`, `Cargo.lock`,
  `kernel/core/src/lib.rs`, `ramfs.rs` (`/etc/version` and `/etc/motd`),
  `user.rs` (`VERSION=0.22.0`), `framebuffer.rs`, `boot.rs`, both kernel entry
  points and the three user programs' version checks. The boot banner prints
  `Phase 22 - epoll readiness objects (epoll_create1/ctl/wait) over files and
  pipes with cookies and blocking wakeups`. All source self-test labels were
  renumbered from `/24` to `/25`.
- **Diagnostics.** `Stats` and `user` add:

  ```text
  User epoll  : 2 create1, 19 ctl successes, 19 ready events, 2 blocked, 1 timed out; 0 epolls and 0 interests active of 8/128
  ```

  The cumulative `User tmpfs`, `User fds`, `User fork` and `User pipes`
  counters changed as a result of the additional epoll probe operations (shown
  in section 3); `User poll` and `wait_status (last 40)` reflect the new probe
  child.
- **Acceptance harness.** `scripts/test.ps1` is updated to Phase 22: payload
  names `phase22`, version `0.22.0`, the Phase 22 banner, `PHASE22 SELFTEST
  PASS`, `/25` check numbering, the exact check 25 line and probe output, the
  `User epoll` line, updated cumulative `User tmpfs`/`fds`/`fork`/`pipes`
  expectations, `wait_status (last 40)`, and the updated `help` text. It still
  runs the same 12 QEMU cases (three main disk configurations, no-disk
  selftest, Legacy keyboard help, Modern keyboard, Modern mouse, Legacy reboot
  persistence boots 1-2 and Modern UEFI corruption/recovery boots 1-3).
- **Documentation.** `README.md` and this report document the epoll ABI,
  interest/readiness rules, timeout/wakeup behavior, probe/check 25, measured
  sizes/hashes/logs and limitations. Source doc comments in `user.rs`,
  `selftest.rs`, `runtime.rs`, `cat.rs` and `shell.rs` describe the new paths.
- **Preservation.** Phase 19/20/21 reports, files and `dist/phase19-*`/
  `dist/phase20-*`/`dist/phase21-*` evidence were left untouched.

## 3. Measured results

Artifacts from the verified Phase 22 release build (`scripts/build.ps1`):

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 1,028,096 bytes (502 image sectors) |
| `dist/NanoOS-Modern.iso` | 9,443,328 bytes (4,611 image sectors) |
| `nano-kernel-legacy` (i686 ELF) | 286,336 bytes |
| `nano-kernel-modern` (x86-64 ELF) | 312,048 bytes |
| `nano-user` (i686 ELF) | 19,168 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 73,964 bytes |
| `nano-user` (x86-64 ELF) | 15,264 bytes |
| `nano-helper` (x86-64 ELF) | 16,824 bytes |
| `nano-cat` (x86-64 ELF) | 70,088 bytes |
| `dist/phase22-build.log` | 6,998 bytes |
| `dist/phase22-unit.log` | 1,834 bytes |
| `dist/phase22-acceptance.log` | 17,128 bytes |
| `dist/phase22-serial-legacy-bios.txt` | 20,275 bytes |
| `dist/phase22-serial-modern-bios.txt` | 23,743 bytes |
| `dist/phase22-serial-modern-uefi.txt` | 25,787 bytes |

Image hashes:

```text
NanoOS-Legacy.iso  SHA-256 3D2B0262B2390209DEB79A2DB04795FFAEFFA8F53D23D149F3DD5D23C22F04F9
NanoOS-Modern.iso  SHA-256 DB7BEEC54BEADA3EC3DBD11D47170CC2E63A532C7CF2FA0895B03A941DD5F42A
```

The embedded initrd totals **105,713 bytes on Legacy** (19,168 + 12,520 +
73,964 + 54 + 7) and **102,237 bytes on Modern** (15,264 + 16,824 + 70,088 +
54 + 7).

Comparison with Phase 21:

| Metric | Phase 21 | Phase 22 | Difference |
| --- | --- | --- | --- |
| Legacy ISO | 1,015,808 B | 1,028,096 B | +12,288 B |
| Modern ISO | 9,435,136 B | 9,443,328 B | +8,192 B |
| Legacy kernel | 274,048 B | 286,336 B | +12,288 B |
| Modern kernel | 303,856 B | 312,048 B | +8,192 B |
| i686 `nano-user` | 19,168 B | 19,168 B | 0 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 65,772 B | 73,964 B | +8,192 B |
| x86-64 `nano-user` | 15,264 B | 15,264 B | 0 B |
| x86-64 `nano-helper` | 16,824 B | 16,824 B | 0 B |
| x86-64 `nano-cat` | 65,992 B | 70,088 B | +4,096 B |
| Embedded initrd (Legacy) | 97,521 B | 105,713 B | +8,192 B |
| Embedded initrd (Modern) | 98,141 B | 102,237 B | +4,096 B |
| Legacy BIOS serial log | 19,761 B | 20,275 B | +514 B |
| Modern BIOS serial log | 23,229 B | 23,743 B | +514 B |
| Modern UEFI serial log | 25,274 B | 25,787 B | +513 B |

The kernel growth carries the epoll instance/interest tables, syscalls 47-49
validation/dispatch, shared readiness evaluation, retained-description
lifecycle, shared wait-queue integration, epoll counters/diagnostics and check
25; `nano-cat` grew for `check_epoll()` and its wrapper usage, while
`nano-user` and `nano-helper` ELF sizes did not change.

Additional measured results from the fresh Phase 22 logs:

- **Build and unit tests:** release build succeeded with no warnings from Nano
  OS sources (only the known `core` future-incompatibility notices);
  `cargo test -p nano-image-builder --release` passed **9/9**, `0 failed`.
- **Acceptance:** `scripts/test.ps1 -SkipBuild` passed **12/12** QEMU cases
  with exit code 33, ending with `=== All Phase 22 tests passed ===`, and
  reported `PASS: primary superblock at LBA 0 was repaired to match backup LBA
  1.`
- **All three main disk configurations** (Legacy BIOS, Modern BIOS, Modern
  UEFI) reported **25/25** checks `PASS` and `PHASE22 SELFTEST PASS`, with the
  identical new check line:

  ```text
  [25/25] epoll readiness     : PASS (ring-3 probe exit 13, 2 create1, 19 ctl, 19 events, 2 blocked, 1 timeout, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  ```

  The probe printed:

  ```text
  [cat] startup: argc=2 argv=[/bin/nano-cat, epoll]
  [cat] epoll: create/ctl/wait, cookies and order, blocking fork wakeups, HUP/ERR, timeout and cleanup ok
  ```

  Checks 20-24 retained their results under `/25` numbering:

  ```text
  [20/25] persistent store     : PASS (CRC32 0xcbf43926, ATA 4096 sectors, slots 8, snapshots 63/106 B, verify ok, restore a/b ok, corrupt payload rejected, backup recovered, ring-3 probe exit 7, save 6 load 4 verify 5 delete 4 status 2, format denied, store 4 save/4 load, tmpfs empty)
  [21/25] shared descriptors  : PASS (ring-3 probe exit 9, fds 3..10, 5 dup, 2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  [22/25] fork and exec        : PASS (ring-3 probe exit 10, 3 fork, 1 exec, 2 failed exec rolled back, 3 fds inherited by fork, 1 cloexec closed on exec, descriptors 0/0 active, tmpfs empty, reaped)
  [23/25] anonymous pipes    : PASS (ring-3 probe exit 11, 11 pipe, 16 read/17 write calls, 3775 B read/5823 B written, 2 blocked reads, 2 blocked writes, 3 EOF reads, 2 broken writes, 2 would-block, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  [24/25] poll readiness      : PASS (ring-3 probe exit 12, 15 poll, 3 blocked, 1 timeout, 14 ready fds, 2 nval, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  ```

- **No-disk acceptance case:** the dedicated Legacy BIOS run passed with
  `Disk        : none detected on the primary IDE channel`,
  `Store       : unavailable; tmpfs snapshots remain in-memory only`,
  `[cat] store: no ATA disk, save/load/verify/delete rejected, format denied`,
  `[20/25] persistent store     : PASS (CRC32 0xcbf43926, no ATA disk: kernel
  ops skipped, ring-3 probe exit 7, save 2 load 1 verify 1 delete 1 status 1,
  format denied, tmpfs empty)`, PASS results for checks 21-25 (including
  `[25/25] epoll readiness     : PASS`), `PHASE22 SELFTEST PASS`,
  `Snapshot    : none (0 bytes), 3 saved, 6 restored, 3 discarded` and
  `User store  : no ATA disk (0), 0/8 slots, 2 save, 1 load, 1 verify, 1
  delete, 1 status, 1 format denied (syscalls 34-39)`.
- **Persistence across reboot (Legacy BIOS, same 2 MiB image):** the harness
  verified the Phase 22 banner and store messages: boot 1 saved `keep1` (62
  bytes, slot 0) with `tmpfs write /persist phase22` and ended at
  `Total: 1 of 8 slots used, 62 B; generation 2, primary+backup superblocks
  valid`; boot 2 verified and loaded `keep1`, reported
  `tmpfs /persist (7 bytes): phase22`, `Total: 1 entries (0 dirs, 1 files, 0
  unlinked-open), 7 bytes; heap 1 nodes, 7 B capacity`, `Snapshot    : none
  (0 bytes), 0 saved, 1 restored, 0 discarded`, deleted `keep1` and ended at
  `Total: 0 of 8 slots used, 0 B; generation 3, primary+backup superblocks
  valid`.
- **Corruption and recovery across boots (Modern UEFI, same 2 MiB image):**
  boot 1 saved `keep1` (62 B, slot 0) and `keep2` (57 B, slot 1), ending at
  `Total: 2 of 8 slots used, 119 B; generation 3, primary+backup superblocks
  valid`. After flipping payload byte 20 of slot 0, boot 2 rejected `keep1`
  with `integrity check failed (CRC32 or snapshot structure)` on verify and
  load, verified `keep2` (`slot 1, 57 bytes, CRC32 0x...`), left tmpfs at
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity`, deleted `keep1` and ended at `Total: 1 of 8 slots used, 57 B;
  generation 4, primary+backup superblocks valid`. After zeroing LBA 0, boot 3
  printed `Store       : formatted, generation 4, 1/8 named snapshots, 57 B
  stored; recovered from backup superblock` and `Counters    : 0 format, 0
  save, 0 load, 0 verify, 0 delete, 0 corrupt, 0 I/O errors, 1 backup
  recoveries`, verified and deleted `keep2` (ending at `Total: 0 of 8 slots
  used, 0 B; generation 5, primary+backup superblocks valid`), and the harness
  confirmed LBA 0 matched LBA 1 byte-for-byte with magic `N17STORE`.
- **`ramfs` catalog:** 5 files, 3 executables with totals `105713 bytes`
  (Legacy) and `102237 bytes` (Modern); the file sizes matched the ELF sizes in
  the table above.
- **`tmpfs` summary after the disk self-test (all three main configurations):**
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity`, `Limits      : path <= 256 B, component <= 64 B, file <= 65536
  B, mode mask 0777, ids <= 65534`, `Mounts      : 3 active policy entries,
  longest-prefix matching (run 'mounts')`, `Peaks       : 13 nodes, 65600 B
  capacity; 61 data growths` and `Snapshot    : none (0 bytes), 3 saved, 10
  restored, 3 discarded`. `mounts` reported 3 entries and `Total: 3 mount(s), 8
  slot(s)`; `store` reported `Store       : formatted, generation 9, 0/8 named
  snapshots, 0 B stored; recovered from backup superblock` and `Counters    :
  1 format, 4 save, 4 load, 6 verify, 4 delete, 2 corrupt, 0 I/O errors, 1
  backup recoveries`.
- **`user` counters on all three main disk configurations:** identical
  deterministic `User tmpfs  : 0 live nodes (0 dirs, 0 files, 0 unlinked-open,
  0 B stored, 0 B capacity, 64 KiB cap), 51 create, 26 mkdir, 26 rmdir, 8
  rename, 3 truncate, 70 file writes (262 bytes), 70 seek, 48 unlink`;
  `User meta   : 42 stat, 22 chmod, 0 chown, 6 utimens`;
  `User mounts : 3 active policy entries, 0 mount changes, 10 mount_get`;
  `User snap   : none (0 B), 2 save, 4 restore, 2 discard`;
  `User store  : formatted (9), 0/8 slots, 6 save, 4 load, 5 verify, 4 delete,
  2 status, 1 format denied (syscalls 34-39)`;
  `User fds    : 0 open fds, 0 active shared descriptions (peak 8 of 64), 5
  dup, 2 dup2, 47 fcntl, 5 inherited, 3 close-on-spawn skipped; fds 3..10`;
  `User fork   : 9 fork, 1 exec, 2 failed exec, 15 descriptors inherited by
  fork, 1 close-on-exec closed; deep-copied address spaces keep PIDs across
  exec`;
  `User pipes  : 0 active of 8 (1024 B ring each), 22 pipe, 23 read (3789 B),
  24 write (7887 B), 2 blocked reads, 2 blocked writes, 4 EOF reads, 2 broken
  writes, 2 would-block`;
  `User poll   : 15 poll, 3 blocked, 1 timed out, 14 ready fds, 2 nval;
  POLLIN/POLLOUT on files and pipes`;
  `User epoll  : 2 create1, 19 ctl successes, 19 ready events, 2 blocked, 1
  timed out; 0 epolls and 0 interests active of 8/128`; and `User initrd : 5
  files (3 executables), 99 open, 72 read (536 bytes), 160 close, 71 brk (last
  0x20100000, 28 heap pages mapped, 28 released)`. `User ELF` reported `19168 +
  12520 + 73964` bytes on Legacy and `15264 + 16824 + 70088` bytes on Modern.
  `User ABI`/`User launch` values vary slightly between boots and editions (the
  fresh Legacy log shows 136 writes / 14 yield / 32 wait_status; the Modern
  logs show 137 writes / 9 sleep / 13 arg with 33 wait_status on BIOS or 32 on
  UEFI, with differing PIDs and clock values).
- **Earlier checks remain passing:** checks 1-24 were retained or renumbered to
  `/25`; all 25 checks report `PASS` on the three main disk configurations.
- RTC timestamps, COM1 IRQ counts and boot addresses vary between boots, as
  expected; the deterministic assertions are those in `scripts/test.ps1` and
  the canonical serial logs saved under `dist/phase22-serial-*.txt`.

## 4. Known limitations

- **Epoll scope:** epoll objects are fixed-capacity (`MAX_EPOLLS = 8`,
  `MAX_EPOLL_ENTRIES = 16` per instance, 128 interests total,
  `MAX_EPOLL_EVENTS = 16` per wait) and level-triggered only. There are no
  edge-triggered/one-shot flags (`EPOLLET`/`EPOLLONESHOT`), wakeup/priority
  flags, private per-interest wait queues (`EPOLLEXCLUSIVE`), signal masks or
  `epoll_pwait`. Event bits are limited to `EPOLLIN`/`EPOLLOUT`/`EPOLLERR`/
  `EPOLLHUP` at poll bit positions; readiness is advisory current state and
  does not consume data or reserve space. The ABI record is the packed 12-byte
  `EpollEvent` (`u32 events`, `u64 data`) rather than a host-layout
  `struct epoll_event`. Only live per-task target fds 3..10 are accepted
  (console fds 1/2 and fd 0 are rejected as non-file targets); interests are
  keyed by shared description so duplicating a descriptor shares the same
  interest key; epoll nesting is rejected; epoll descriptors themselves are
  not pollable targets. Blocking waits share the global `POLL_WAIT` FIFO with
  pollers, so any pipe state change wakes all waiters; timeouts round up to
  the 10 ms scheduler tick; there are no stat/status syscalls exposing the
  fixed 8/128 capacity limits to ring 3.
- **Poll and pipe scope:** `SYS_POLL` accepts at most 16 `PollFd` entries and
  reports readiness only; there is no `select`/`pselect`/`ppoll`, signal
  integration or per-descriptor callbacks. Only anonymous in-kernel ring pipes
  exist (at most eight, fixed 1,024-byte rings, no runtime resize); writes
  larger than free space return an immediate partial count and block only when
  the ring is completely full. `fcntl` supports only `F_GETFD`, `F_SETFD`
  (`FD_CLOEXEC`), `F_GETFL` and `F_SETFL` (`O_NONBLOCK` on pipe descriptions).
- **Process, descriptor and sync scope:** there are no signals, job control,
  sockets, `socketpair`, named FIFOs, `pipe2`, descriptor passing, `dup3`,
  `close_range`, open-time `O_NONBLOCK`, `F_DUPFD`, locking, threads, shared
  memory, mutable environments or `setuid`/`setgid`. `fork` deep-copies the
  complete 2 MiB user window eagerly with no copy-on-write, demand paging or
  ASLR; `exec` loads only immutable initrd ELFs (`nano-user`, `nano-helper`,
  `nano-cat`) and tmpfs files remain data-only. Each task has fixed fds
  3..10, the system a fixed 64-description table and eight task slots; offsets
  remain 32-bit. Kernel first-fit heap and single-threaded ring-3 free-list
  heap have fixed initial capacity; scheduling remains strict round-robin with
  a 10 ms tick, 16 KiB kernel stacks, FIFO/timed wait queues, sleeping/timed
  lock mutex, orphan reaper and tagged PIDs; the user window is 2 MiB with four
  stack pages, an explicit guard page and per-segment W^X/NX.
- **Inherited storage/tmpfs limits:** persistent snapshots use only the
  primary-master LBA28 ATA PIO path, eight fixed 320-sector snapshot slots
  with a 160 KiB payload cap, CRC32 integrity, superblock backup recovery and
  no journaling or authenticated checksums; `store format` is kernel/shell-only
  and there is no ring-3 `store list`. tmpfs remains volatile heap-backed RAM
  with path <= 256 B, component <= 64 B, file <= 64 KiB, eight mount entries,
  16-bit uid/gid capped at 65,534 and RTC-second timestamps; the embedded
  initrd remains immutable.
- **Platform verification:** verified only under QEMU TCG 11.1.0 on Legacy
  BIOS, Modern BIOS and Modern UEFI x64 (with a raw 2 MiB IDE disk and without
  a disk); no real hardware, KVM, real ATA/SATA/AHCI, Secure Boot or USB
  testing. Legacy QEMU does not expose NX or an auxiliary mouse, so its NX
  probe is skipped and `Mouse : not detected` while synthetic decoder tests
  run. QEMU's `isa-debug-exit` device is the shutdown mechanism (exit code
  33). See `docs/phase16-report.md`, `docs/phase17-report.md`,
  `docs/phase18-report.md`, `docs/phase19-report.md`, `docs/phase20-report.md`,
  `docs/phase21-report.md` and earlier reports for additional retained
  limitations.

## 5. Verification summary

| Check | Command | Result |
| --- | --- | --- |
| Build | `powershell -ExecutionPolicy Bypass -File scripts/build.ps1` | PASS, both ISOs produced; `dist/phase22-build.log` |
| Unit tests | `cargo test -p nano-image-builder --release` | PASS 9/9; `dist/phase22-unit.log` |
| Acceptance | `powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` | PASS 12/12 cases; `dist/phase22-acceptance.log` |
| Canonical serials | QEMU with 2 MiB `-DiskPath` on Legacy BIOS, Modern BIOS, Modern UEFI | `PHASE22 SELFTEST PASS` with 25/25 checks; `dist/phase22-serial-*.txt` |

Phase 22 is closed with both independent editions and ISO images verified,
documentation updated and fresh Phase 22 evidence captured under `dist/`.
