# Nano OS - Phase 23 report

## 1. Objective

Phase 23 adds Linux-style `select` fd-set bitmap multiplexing (`SYS_SELECT`)
over the shared file/pipe readiness model and extends the Phase 22 epoll
readiness objects with edge-triggered (`EPOLLET`) and one-shot
(`EPOLLONESHOT`) interest modes, while keeping both Nano OS editions (Legacy
i686/BIOS Multiboot2 and Modern x86-64/BIOS+UEFI Limine revision 6) building
and booting from their ISO images.

The concrete scope delivered was:

- Syscall 50: `SYS_SELECT(block_ptr, nfds, timeout_ms)` operating on a
  writable 24-byte block `SelectSet { readfds: u64 @0, writefds: u64 @8,
  exceptfds: u64 @16 }` where bit `fd` (0..63) corresponds to descriptor
  `fd`. `nfds` accepts `0..=64`; bits at or above `nfds` are masked off and
  ignored. Ready bits replace the caller's input bitmaps and the result is the
  total ready-bit count across the three output sets (`0` on timeout, `-1` on
  invalid arguments or any invalid requested fd without writing the block).
- Readiness mapping reuses `poll_entry_revents()`: `readfds` reports ready on
  `POLLIN | POLLHUP`, `writefds` on `POLLOUT | POLLERR`, and `exceptfds` on
  `POLLERR | POLLHUP`. The signed 32-bit millisecond timeout follows
  `poll_timeout_ticks()` (negative indefinite, zero immediate, positive
  rounded up to 10 ms scheduler ticks capped at 1,000,000) and blocking waits
  sleep on the shared `POLL_WAIT` FIFO with a readiness recheck.
- Epoll interest modes: `EPOLLET = 1 << 31` and `EPOLLONESHOT = 1 << 30` are
  accepted in `EPOLL_CTL_ADD`/`MOD` event masks
  (`EPOLL_CTL_MASK = EPOLL_EVENT_MASK | EPOLLONESHOT | EPOLLET`). Each
  `EpollEntry` adds `armed` and `last_revents`: edge-triggered interests
  report only when `current & !last_revents != 0`, record delivered bits in
  `last_revents`, and clear `last_revents = 0` when current readiness returns
  to zero; one-shot interests deliver only while `armed` and are disarmed
  after delivery. `ADD` initializes `armed = true, last_revents = 0`; `MOD`
  re-arms (`armed = true`) and resets `last_revents = 0`. Level-triggered
  behavior is unchanged.
- Ring-3 runtime wrappers `SYS_SELECT`, `SELECT_MAX_FDS`, `SelectSet::new`/
  `clear`/`select()`, `EPOLLET`/`EPOLLONESHOT`, a `/bin/nano-cat select` probe
  (exit status 14) and self-test check 26 with select statistics and the
  `User select` diagnostic line. The `/bin/nano-cat epoll` probe's invalid
  mask check now uses `0x0002_0000` because bit 31 is valid `EPOLLET`; its
  counters are unchanged.
- Version `0.23.0`, updated boot banner, `PHASE23 SELFTEST PASS/FAIL` markers,
  26-check numbering, updated README, this report and fresh
  `dist/phase23-*` build/unit/acceptance/serial evidence, preserving all
  Phase 19/20/21/22 files, reports and `dist/phase19-*` through
  `dist/phase22-*` artifacts untouched.

Everything remains `no_std`/`no_main` Rust; assembly is limited to entry,
context, interrupt, CPU and low-level I/O stubs. There are no new external
dependencies. The embedded initrd remains immutable and read-only, tmpfs files
remain data-only, and the work does not add `pselect`/`fd_setsize > 64`/
signal masks, per-interest wait queues, `EPOLLEXCLUSIVE`/`EPOLLRDHUP`/
`EPOLLPRI` flags, sockets, named FIFOs or threads.

Status: **complete and verified**. The release build succeeded; image-builder
unit tests passed 9/9; `scripts/test.ps1 -SkipBuild` passed 12/12 QEMU cases
(exit code 33); Legacy BIOS, Modern BIOS and Modern UEFI each reported 26/26
checks `PASS` and `PHASE23 SELFTEST PASS` with a 2 MiB ATA disk, and the
no-disk acceptance case also reported `PHASE23 SELFTEST PASS`.

## 2. What was implemented

### 2.1 Select fd-set syscall, validation and timeouts

- **Constants and ABI.** `kernel/core/src/user.rs` defines `SYS_SELECT = 50`,
  `SELECT_BLOCK_SIZE = 24` and `MAX_SELECT_FDS = 64`. The 24-byte block is
  read and written with unaligned accesses as three `u64` bitmaps at offsets
  0, 8 and 16; bit `fd` (0..63) selects descriptor `fd`.
- **`select_impl` validation.** It rejects a null `block_ptr` or
  `nfds > 64`, requires a mapped user-readable and user-writable 24-byte
  block, converts the low 32 bits of argument `c` to a signed `i32`
  millisecond timeout, and masks the input bitmaps to the low `nfds` bits
  (`nfds = 0` masks all bits, `nfds >= 64` keeps all 64). `select_masks()`
  evaluates only requested descriptors; any requested bit whose
  `poll_entry_revents(fd, POLLIN | POLLOUT)` result contains `POLLNVAL`
  returns `-1` without modifying the block. Ready bits are built separately
  per set and counted across sets, so one descriptor requested in two sets
  contributes two ready bits. On success the three ready bitmaps are written
  back and the total is returned.
- **Blocking waits and timeouts.** The timeout is converted with
  `poll_timeout_ticks()`; negative waits use deadline `u32::MAX`, zero polls
  once, and positive values round up to 10 ms ticks capped at 1,000,000
  ticks. If the first check finds no readiness, the task sleeps through
  `task::wait_on(&POLL_WAIT, deadline, || ... select_masks ...)` and rechecks
  readiness before sleeping again; timeout expiry writes three zero bitmaps
  and returns `0`. Timeouts increment `SELECT_TIMEOUTS` only when a positive
  timeout expires and `SELECT_BLOCKED` when the task actually slept (including
  a sleep that later became ready).
- **Statistics.** `Stats` and the `user` command add `select_calls`,
  `select_blocked`, `select_timeouts` and `select_ready_fds`;
  `User select` prints them with the three-bitmap `nfds 0..64` description.
  `SELECT_CALLS` increments at syscall dispatch.

### 2.2 Epoll edge-triggered and one-shot interest modes

- **Masks and entry state.** `epoll_ctl_impl` validates ADD/MOD event masks
  against `EPOLL_CTL_MASK`, which now accepts `EPOLLONESHOT` and `EPOLLET` in
  addition to `EPOLLIN`/`EPOLLOUT`/`EPOLLERR`/`EPOLLHUP`.
  `EpollEntry` adds `armed: bool` and `last_revents: u32`; `ADD` stores
  `armed = true, last_revents = 0`, while `MOD` updates events/data and resets
  `armed = true, last_revents = 0` in place, re-arming one-shot interests and
  clearing prior edge observation.
- **Collection (`epoll_collect`).** For each used interest it computes
  `current` with `epoll_entry_revents()`. If `current == 0`, an edge interest
  clears `last_revents = 0`. Otherwise the interest reports when it is not
  disarmed (`!oneshot || armed`) and, for edge interests, when
  `current & !last_revents != 0`; a delivered one-shot interest sets
  `armed = false`, and a delivered edge interest stores `last_revents =
  current`. Level-triggered interests keep reporting whenever ready.
- **Blocking wait predicate (`epoll_any_ready`).** The predicate passed to
  `task::wait_on(&POLL_WAIT, ...)` applies the same rules: clear
  `last_revents` when an edge interest's current readiness is zero, and return
  true for any armed non-edge/one-shot or newly ready edge interest. Wakes
  continue to come from the shared `POLL_WAIT` FIFO woken by pipe state
  changes and successful `epoll_ctl` calls.

### 2.3 Ring-3 runtime and self-test check 26

- **Runtime.** `kernel/user/src/runtime.rs` adds `SYS_SELECT = 50`,
  `EPOLLONESHOT`, `EPOLLET`, `SELECT_MAX_FDS = 64`, a `#[repr(C)] SelectSet
  { readfds: u64, writefds: u64, exceptfds: u64 }` with `new()`/`clear()`,
  and `select(set: &mut SelectSet, nfds: u32, timeout_ms: i32) -> i64` passing
  the block pointer, `nfds` and the signed timeout in argument `c`.
- **Probe.** `kernel/user/src/cat.rs` adds `check_select()`, selected by
  `/bin/nano-cat select` and exiting with status 14, printing:

  ```text
  [cat] startup: argc=2 argv=[/bin/nano-cat, select]
  [cat] select: bitmaps, masking, timeouts, blocking fork wakeups, EOF/ERR and epoll ET/ONESHOT modes ok
  ```

  The probe verifies:
  1. Argument validation and masking: null block and `nfds = 65` return `-1`;
     `nfds = 0` with all bits set returns `0` and clears the bitmaps;
     requesting invalid fd 0 and unopened fd 9 return `-1` without modifying
     the block; bits at or above `nfds` are ignored (`bit 9` with `nfds = 3`);
     console fd 1 requested in `writefds` returns `1` with only bit 1 set.
  2. Pipe readiness transitions and timeout: a new pipe reports only the
     write end ready; after writing `abc`, read and write bits are ready; the
     read end requested in `writefds` is not ready; after draining, an empty
     read end and open writer report no readiness in the tested sets; filling
     all 1,024 bytes leaves only the read bit ready; reading one byte restores
     the write bit; draining and `select(..., 64, 30)` returns `0` with all
     output bitmaps zero.
  3. Blocking wait and EOF: a forked child sleeps 6 ticks, writes `sel` to the
     inherited writer, closes it and exits 42; the parent closes its writer
     and blocks in `select(..., 64, 1000)` until the child writes, returns `1`
     with the read bit, reaps status 42 and drains `sel`. With writers gone,
     the read end requested in `readfds` and `exceptfds` returns `2` ready
     bits (both sets ready).
  4. Broken pipe ERR across sets: after closing the last reader on a second
     pipe, its write end requested in `writefds` and `exceptfds` returns `2`
     ready bits.
  5. Mixed files and access modes: writable tmpfs `/select-file`
     (`O_RDWR|O_CREAT|O_TRUNC`, containing `data`) and read-only initrd
     `/etc/motd` requested together in `readfds` with the tmpfs file also in
     `writefds` return `3` ready bits (both read bits and the tmpfs write
     bit); a write-only tmpfs `/select-wo` returns `1` ready bit only in
     `writefds` when requested in both sets; descriptors close and both files
     are unlinked.
  6. Epoll `EPOLLET` transitions: a new epoll adds a pipe write interest
     `EPOLLOUT | EPOLLET` (cookie `0xE1`); the first wait returns `EPOLLOUT`,
     the next returns `0` while readiness is unchanged. Filling all 1,024
     bytes makes it quiet; reading one byte reports a fresh `EPOLLOUT` edge;
     draining the rest leaves it quiet.
  7. Epoll `EPOLLONESHOT` delivery and re-arm: `MOD` changes the write
     interest to `EPOLLOUT | EPOLLONESHOT` (cookie `0xE2`); one wait returns
     it, the next returns `0` (disarmed). A second `MOD` (cookie `0xE3`)
     re-arms and delivers once more, after which wait returns `0`.
  8. Epoll read `EPOLLET`: adding the read end with `EPOLLIN | EPOLLET`
     (cookie `0xE4`) reports nothing until the writer writes `edge`, delivers
     `EPOLLIN` once, stays quiet while data remains and after a partial read,
     clears after fully draining, and reports a fresh `EPOLLIN` when `xy` is
     written again. Pipe ends and epoll close.
- **Self-test 26.** `kernel/core/src/user.rs` adds `run_select_selftest()`,
  invoked by `kernel/core/src/selftest.rs` after check 25. It snapshots
  `Stats` and descriptor state, spawns `/bin/nano-cat select`, joins with a
  3000-tick bound, checks exit status 14 and reaping, requires exact deltas
  `select_calls == 19`, `select_blocked == 2`, `select_timeouts == 1`,
  `select_ready_fds == 17`, `epoll_create_calls == 1`,
  `epoll_ctl_successes == 4`, `epoll_ready_events == 6`, zero epoll
  blocked/timeout events, zero active epolls, interests, pipes, fds and
  descriptions, peak descriptions at least 8 of 64, an empty valid tmpfs and
  prints `[26/26] select & epoll modes`. Check labels across the kernel use
  `/26` and `shell.rs` prints `PHASE23 SELFTEST PASS/FAIL` with updated
  `selftest` help text mentioning select/ET/ONESHOT.

### 2.4 Version, diagnostics, acceptance harness and documentation

- **Version and strings.** Version `0.23.0` in `Cargo.toml`, `Cargo.lock`,
  `kernel/core/src/lib.rs`, `ramfs.rs` (`/etc/version` and `/etc/motd`),
  `user.rs` (`VERSION=0.23.0`), `framebuffer.rs`, `boot.rs`, both kernel entry
  points and the three user programs' version checks. The boot banner prints
  `Phase 23 - select fd-set bitmaps and epoll edge-triggered/one-shot modes`.
  All source self-test labels were renumbered from `/25` to `/26`.
- **Diagnostics.** `Stats` and `user` add:

  ```text
  User select : 19 select, 2 blocked, 1 timed out, 17 ready fds; three 64-bit fd-set bitmaps (nfds 0..64)
  ```

  The cumulative `User epoll` line changed to `3 create1, 23 ctl successes,
  25 ready events, 2 blocked, 1 timed out; 0 epolls and 0 interests active of
  8/128`; cumulative `User tmpfs`, `User fork`, `User pipes`, `User initrd`
  and launch/wait counters changed slightly with the extra probe operations
  (shown in section 3).
- **Acceptance harness.** `scripts/test.ps1` is updated to Phase 23: payload
  names `phase23`, version `0.23.0`, the Phase 23 banner, `PHASE23 SELFTEST
  PASS`, `/26` check numbering, the exact check 20-26 lines (including the new
  check 26 line and `/bin/nano-cat select` probe output), the updated
  cumulative `User` lines and `help` text. It still runs the same 12 QEMU
  cases (three main disk configurations, no-disk selftest, Legacy keyboard
  help, Modern keyboard, Modern mouse, Legacy reboot persistence boots 1-2 and
  Modern UEFI corruption/recovery boots 1-3).
- **Documentation.** `README.md` and this report document the select ABI,
  bitmap/readiness mapping, timeout/wakeup behavior, epoll ET/ONESHOT state
  rules, probe/check 26, measured sizes/hashes/logs and limitations. Source doc
  comments in `user.rs`, `selftest.rs`, `runtime.rs`, `cat.rs` and `shell.rs`
  describe the new paths.
- **Preservation.** Phase 19/20/21/22 reports, files and `dist/phase19-*`
  through `dist/phase22-*` evidence were left untouched.

## 3. Measured results

Artifacts from the verified Phase 23 release build (`scripts/build.ps1`):

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 1,044,480 bytes (510 image sectors) |
| `dist/NanoOS-Modern.iso` | 9,455,616 bytes (4,617 image sectors) |
| `nano-kernel-legacy` (i686 ELF) | 302,720 bytes |
| `nano-kernel-modern` (x86-64 ELF) | 324,336 bytes |
| `nano-user` (i686 ELF) | 19,168 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 82,156 bytes |
| `nano-user` (x86-64 ELF) | 15,264 bytes |
| `nano-helper` (x86-64 ELF) | 16,824 bytes |
| `nano-cat` (x86-64 ELF) | 78,280 bytes |
| `dist/phase23-build.log` | 7,654 bytes |
| `dist/phase23-unit.log` | 1,636 bytes |
| `dist/phase23-acceptance.log` | 17,128 bytes |
| `dist/phase23-serial-legacy-bios.txt` | 20,767 bytes |
| `dist/phase23-serial-modern-bios.txt` | 24,235 bytes |
| `dist/phase23-serial-modern-uefi.txt` | 26,280 bytes |

Image hashes:

```text
NanoOS-Legacy.iso  SHA-256 3BCFDEDCEC5C971F7B9471EF8C6FF8B87DB562654A649BD2C0B4410C9CF0A827
NanoOS-Modern.iso  SHA-256 00362F793574D0D402419DCA2F6E60E9364C1E2FF1D6EF809F4588EA361E1CE5
```

The embedded initrd totals **113,905 bytes on Legacy** (19,168 + 12,520 +
82,156 + 54 + 7) and **110,429 bytes on Modern** (15,264 + 16,824 + 78,280 +
54 + 7).

Comparison with Phase 22:

| Metric | Phase 22 | Phase 23 | Difference |
| --- | --- | --- | --- |
| Legacy ISO | 1,028,096 B | 1,044,480 B | +16,384 B |
| Modern ISO | 9,443,328 B | 9,455,616 B | +12,288 B |
| Legacy kernel | 286,336 B | 302,720 B | +16,384 B |
| Modern kernel | 312,048 B | 324,336 B | +12,288 B |
| i686 `nano-user` | 19,168 B | 19,168 B | 0 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 73,964 B | 82,156 B | +8,192 B |
| x86-64 `nano-user` | 15,264 B | 15,264 B | 0 B |
| x86-64 `nano-helper` | 16,824 B | 16,824 B | 0 B |
| x86-64 `nano-cat` | 70,088 B | 78,280 B | +8,192 B |
| Embedded initrd (Legacy) | 105,713 B | 113,905 B | +8,192 B |
| Embedded initrd (Modern) | 102,237 B | 110,429 B | +8,192 B |
| Legacy BIOS serial log | 20,275 B | 20,767 B | +492 B |
| Modern BIOS serial log | 23,743 B | 24,235 B | +492 B |
| Modern UEFI serial log | 25,787 B | 26,280 B | +493 B |

The kernel growth carries the `SYS_SELECT` ABI, validation and shared wait
path, epoll `EPOLLET`/`EPOLLONESHOT` state and extended masks, select
counters/diagnostics and check 26; `nano-cat` grew for `check_select()` and
its wrapper usage, while `nano-user` and `nano-helper` ELF sizes did not
change.

Additional measured results from the fresh Phase 23 logs:

- **Build and unit tests:** release build succeeded with no warnings from Nano
  OS sources (only the known `core` future-incompatibility notices);
  `cargo test -p nano-image-builder --release` passed **9/9**, `0 failed`.
- **Acceptance:** `scripts/test.ps1 -SkipBuild` passed **12/12** QEMU cases
  with exit code 33, ending with `=== All Phase 23 tests passed ===`, and
  reported `PASS: primary superblock at LBA 0 was repaired to match backup LBA
  1.`
- **All three main disk configurations** (Legacy BIOS, Modern BIOS, Modern
  UEFI) reported **26/26** checks `PASS` and `PHASE23 SELFTEST PASS`, with the
  identical new check line:

  ```text
  [26/26] select & epoll modes : PASS (ring-3 probe exit 14, 19 select, 2 blocked, 1 timeout, 17 ready bits, 1 create1, 4 ctl, 6 epoll events, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  ```

  The probe printed:

  ```text
  [cat] startup: argc=2 argv=[/bin/nano-cat, select]
  [cat] select: bitmaps, masking, timeouts, blocking fork wakeups, EOF/ERR and epoll ET/ONESHOT modes ok
  ```

  Checks 20-25 retained their results under `/26` numbering (the epoll probe's
  invalid-mask case now probes `0x0002_0000`; its counters are unchanged):

  ```text
  [20/26] persistent store     : PASS (CRC32 0xcbf43926, ATA 4096 sectors, slots 8, snapshots 63/106 B, verify ok, restore a/b ok, corrupt payload rejected, backup recovered, ring-3 probe exit 7, save 6 load 4 verify 5 delete 4 status 2, format denied, store 4 save/4 load, tmpfs empty)
  [21/26] shared descriptors   : PASS (ring-3 probe exit 9, fds 3..10, 5 dup, 2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  [22/26] fork and exec        : PASS (ring-3 probe exit 10, 3 fork, 1 exec, 2 failed exec rolled back, 3 fds inherited by fork, 1 cloexec closed on exec, descriptors 0/0 active, tmpfs empty, reaped)
  [23/26] anonymous pipes      : PASS (ring-3 probe exit 11, 11 pipe, 16 read/17 write calls, 3775 B read/5823 B written, 2 blocked reads, 2 blocked writes, 3 EOF reads, 2 broken writes, 2 would-block, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  [24/26] poll readiness       : PASS (ring-3 probe exit 12, 15 poll, 3 blocked, 1 timeout, 14 ready fds, 2 nval, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  [25/26] epoll readiness      : PASS (ring-3 probe exit 13, 2 create1, 19 ctl, 19 events, 2 blocked, 1 timeout, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  ```

- **No-disk acceptance case:** the dedicated Legacy BIOS run passed; a fresh
  no-disk capture reported `Disk        : none detected on the primary IDE
  channel`, `Store       : unavailable; tmpfs snapshots remain in-memory
  only`, `[cat] store: no ATA disk, save/load/verify/delete rejected, format
  denied`, `[20/26] persistent store     : PASS (CRC32 0xcbf43926, no ATA
  disk: kernel ops skipped, ring-3 probe exit 7, save 2 load 1 verify 1 delete
  1 status 1, format denied, tmpfs empty)`, PASS results for checks 21-26
  (including `[26/26] select & epoll modes : PASS`), `PHASE23 SELFTEST PASS`,
  `Snapshot    : none (0 bytes), 3 saved, 6 restored, 3 discarded` and
  `User store  : no ATA disk (0), 0/8 slots, 2 save, 1 load, 1 verify, 1
  delete, 1 status, 1 format denied (syscalls 34-39)`.
- **Persistence and corruption cases:** `scripts/test.ps1` verified the
  Phase 23 banner and store messages for the Legacy BIOS same-disk reboot pair
  (boot 1 saves `keep1`, boot 2 verifies/loads then deletes it) and the Modern
  UEFI corruption pair/trio (payload corruption rejected, `keep2` preserved,
  primary superblock recovered from backup with `LBA 0` repaired to match
  `LBA 1`); each boot exited with code 33 and passed expected-output checks.
- **`ramfs` catalog:** 5 files, 3 executables with totals `113905 bytes`
  (Legacy) and `110429 bytes` (Modern); the file sizes matched the ELF sizes
  in the table above.
- **`tmpfs` summary after the disk self-test (all three main configurations):**
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity`, `Limits      : path <= 256 B, component <= 64 B, file <= 65536
  B, mode mask 0777, ids <= 65534`, `Mounts      : 3 active policy entries,
  longest-prefix matching (run 'mounts')`, `Peaks       : 13 nodes, 65600 B
  capacity; 62 data growths` and `Snapshot    : none (0 bytes), 3 saved, 10
  restored, 3 discarded`. `store` reported `Store       : formatted, generation
  9, 0/8 named snapshots, 0 B stored; recovered from backup superblock` and
  `Counters    : 1 format, 4 save, 4 load, 6 verify, 4 delete, 2 corrupt, 0
  I/O errors, 1 backup recoveries`.
- **`user` counters on all three main disk configurations:** identical
  deterministic `User tmpfs  : 0 live nodes (0 dirs, 0 files, 0 unlinked-open,
  0 B stored, 0 B capacity, 64 KiB cap), 53 create, 26 mkdir, 26 rmdir, 8
  rename, 3 truncate, 71 file writes (266 bytes), 70 seek, 50 unlink`;
  `User meta   : 42 stat, 22 chmod, 0 chown, 6 utimens`;
  `User mounts : 3 active policy entries, 0 mount changes, 10 mount_get`;
  `User snap   : none (0 B), 2 save, 4 restore, 2 discard`;
  `User store  : formatted (9), 0/8 slots, 6 save, 4 load, 5 verify, 4 delete,
  2 status, 1 format denied (syscalls 34-39)`;
  `User fds    : 0 open fds, 0 active shared descriptions (peak 8 of 64), 5
  dup, 2 dup2, 47 fcntl, 5 inherited, 3 close-on-spawn skipped; fds 3..10`;
  `User fork   : 10 fork, 1 exec, 2 failed exec, 17 descriptors inherited by
  fork, 1 close-on-exec closed; deep-copied address spaces keep PIDs across
  exec`;
  `User pipes  : 0 active of 8 (1024 B ring each), 25 pipe, 31 read (5847 B),
  30 write (9947 B), 2 blocked reads, 2 blocked writes, 4 EOF reads, 2 broken
  writes, 2 would-block`;
  `User poll   : 15 poll, 3 blocked, 1 timed out, 14 ready fds, 2 nval;
  POLLIN/POLLOUT on files and pipes`;
  `User epoll  : 3 create1, 23 ctl successes, 25 ready events, 2 blocked, 1
  timed out; 0 epolls and 0 interests active of 8/128`;
  `User select : 19 select, 2 blocked, 1 timed out, 17 ready fds; three 64-bit
  fd-set bitmaps (nfds 0..64)`; and `User initrd : 5 files (3 executables), 102
  open, 72 read (536 bytes), 171 close, 71 brk (last 0x20100000, 28 heap pages
  mapped, 28 released)`. `User ELF` reported `19168 + 12520 + 82156` bytes on
  Legacy and `15264 + 16824 + 78280` bytes on Modern. The fresh Legacy log
  showed `User ABI : int 0x80, 138 write calls (3811 bytes), 33 exit calls, 6
  getpid, 14 yield, 10 sleep, 4 uptime` and `User launch : 3 spawn, 1 named
  spawn, 6 spawnv (last argc 4), 20 wait (last child pid 6148, status 42), 33
  wait_status (last 42), 12 arg, ...`; both fresh Modern logs showed `139
  write calls (3857 bytes)`, the same 33 exits/6 getpid/14 yield/10 sleep/4
  uptime and `13 arg`, with differing PID and clock values.
- **Earlier checks remain passing:** checks 1-25 were retained or renumbered to
  `/26`; all 26 checks report `PASS` on the three main disk configurations.
- RTC timestamps, COM1 IRQ counts and boot addresses vary between boots, as
  expected; the deterministic assertions are those in `scripts/test.ps1` and
  the canonical serial logs saved under `dist/phase23-serial-*.txt`.

## 4. Known limitations

- **Select scope:** `SYS_SELECT` accepts only a fixed 24-byte block of three
  64-bit bitmaps (`nfds` 0..=64; bits at or above `nfds` are ignored). There
  is no `pselect`, no `fd_setsize` above 64, no signal-mask integration, no
  `exceptfds` urgent-data source beyond `POLLERR`/`POLLHUP`, and no
  per-descriptor callbacks; any requested invalid descriptor fails the whole
  call with `-1` without writing the block. Blocking waits share the global
  `POLL_WAIT` FIFO with poll/epoll waiters and timeouts round up to the 10 ms
  scheduler tick (capped at 1,000,000 ticks).
- **Epoll scope:** epoll objects remain fixed-capacity (`MAX_EPOLLS = 8`,
  `MAX_EPOLL_ENTRIES = 16` per instance, 128 interests total,
  `MAX_EPOLL_EVENTS = 16` per wait). Phase 23 adds `EPOLLET`/`EPOLLONESHOT`
  control flags, but `EPOLLET` is modeled by storing the last delivered
  readiness bits per interest (cleared when current readiness becomes zero, so
  unobserved intermediate edges may coalesce), and `EPOLLONESHOT` can be
  re-armed only through `EPOLL_CTL_MOD` (which also resets edge state). There
  are no `EPOLLEXCLUSIVE`, wakeup/priority flags, `EPOLLRDHUP`, private
  per-interest wait queues, signal masks or `epoll_pwait`. Event bits are
  limited to `EPOLLIN`/`EPOLLOUT`/`EPOLLERR`/`EPOLLHUP` at poll bit positions
  plus the `EPOLLET`/`EPOLLONESHOT` flags; readiness remains advisory current
  state, and the wire record is the packed 12-byte `EpollEvent` (`u32 events`,
  `u64 data`) rather than a host-layout `struct epoll_event`. Only live
  per-task target fds 3..10 are accepted (console fds 1/2 and fd 0 are
  rejected as non-file targets), interests are keyed by the shared description
  rather than path so duplicating a descriptor shares the same interest key,
  epoll nesting is rejected, and epoll descriptors themselves report no poll
  readiness other than `POLLNVAL`. `epoll_ctl`/`wait` and select do not
  support file descriptors created after the initial eight-fd task table
  fills.
- **Poll and pipe scope:** `SYS_POLL` accepts at most 16 `PollFd` entries and
  reports readiness only; only anonymous in-kernel ring pipes exist (at most
  eight, fixed 1,024-byte rings, no runtime resize), with partial writes when
  the ring lacks space and blocking only when completely full. `fcntl`
  supports only `F_GETFD`, `F_SETFD` (`FD_CLOEXEC`), `F_GETFL` and `F_SETFL`
  (`O_NONBLOCK` on pipe descriptions).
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
  `docs/phase21-report.md`, `docs/phase22-report.md` and earlier reports for
  additional retained limitations.

## 5. Verification summary

| Check | Command | Result |
| --- | --- | --- |
| Build | `powershell -ExecutionPolicy Bypass -File scripts/build.ps1` | PASS, both ISOs produced; `dist/phase23-build.log` |
| Unit tests | `cargo test -p nano-image-builder --release` | PASS 9/9; `dist/phase23-unit.log` |
| Acceptance | `powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` | PASS 12/12 cases; `dist/phase23-acceptance.log` |
| Canonical serials | QEMU with 2 MiB `-DiskPath` on Legacy BIOS, Modern BIOS, Modern UEFI | `PHASE23 SELFTEST PASS` with 26/26 checks; `dist/phase23-serial-*.txt` |

Phase 23 is closed with both independent editions and ISO images verified,
documentation updated and fresh Phase 23 evidence captured under `dist/`.
