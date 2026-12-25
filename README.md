# Nano OS

Nano OS is a bare-metal operating system written in Rust. It does not use
Linux, libc, an interpreter, or a hosted runtime: each kernel is a `no_std`
ELF image booted directly by firmware through a small bootloader.

**Current milestone: Phase 27 - the desktop is a loadable module
(`DESKTOP.NKO`) behind a versioned ABI, read from the boot medium or the
installed disk; x86-64 only, checksummed but not yet signed.** See
[docs/phase27-report.md](docs/phase27-report.md).

**Phase 26 - disk installer (`NanoOS-Installer.iso`,
`install disk erase`), UEFI boot from the installed disk and a persisted module
selection, tested in QEMU.** See [docs/phase26-report.md](docs/phase26-report.md).

**Phase 25 - PCI hardware detection, versioned module
manifests (`nmod 1`), dependency resolution and the first macromodule,
`desktop`, tested in QEMU.** The kernel selects modules from the detected
hardware; `hw`, `modules` and `module info|install|remove|start|stop` manage
them. Without an installed disk the selection lives in memory only; all module code is still linked
into the kernel image. See [docs/phase25-report.md](docs/phase25-report.md)
and [docs/architecture.md](docs/architecture.md).

The sections below describe Phase 24, which Phase 25 keeps unchanged.

Phase 24 keeps the two independently built kernels and two bootable ISO images:

| Image | Architecture | Firmware | Boot protocol |
| --- | --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 / x86 (32-bit) | BIOS | Multiboot2 (Limine) |
| `NanoOS-Modern.iso` | x86-64 (64-bit) | BIOS **and** UEFI x64 | Limine protocol (base revision 6) |

Both kernels are monolithic and share the `nano-core` support crate. Nano OS
0.24.0 keeps everything from Phase 23 (`SYS_SELECT` fd-set bitmaps, epoll
edge-triggered/one-shot modes, epoll objects, poll readiness, pipes, shared
descriptors, `fork`/`exec`, persistent snapshots, tmpfs, the process runtime
and the 26 earlier checks) and adds:

- **Blocking full-buffer pipe writes.** `pipe_write` now uses each pipe's
  configured capacity and loops until the entire validated user buffer is
  transferred. A blocking write sleeps on the pipe's write queue whenever the
  ring is full and resumes across ring wraps as readers free space; a
  nonblocking write transfers the bytes that currently fit (possibly a partial
  count) and returns `-1` when the ring is full with no bytes transferred.
  A broken pipe returns any partial count already moved, otherwise `-1`.
- **`SYS_PIPE2` and open-time `O_NONBLOCK`.** Syscall 51 accepts Linux numeric
  flags `PIPE2_CLOEXEC = 0x80000` and `PIPE2_NONBLOCK = 0x800`, shares
  `pipe_create_impl` with `SYS_PIPE`, rejects unknown flags, a null output
  buffer or resource exhaustion without side effects and writes two `u32` fds.
  `SYS_PIPE` retains its original flags. `open` now accepts `O_NONBLOCK = 32`
  in its flags and `F_GETFL` reports it; `F_SETFL` accepts `O_NONBLOCK` on
  non-epoll descriptions.
- **Resizable pipe rings (`F_GETPIPE_SZ`/`F_SETPIPE_SZ`).** `fcntl` commands
  `F_GETPIPE_SZ = 1032` and `F_SETPIPE_SZ = 1031` give each pipe a per-pipe
  ring capacity of 1024..4096 bytes (default 1024). `F_SETPIPE_SZ` rounds the
  request up to a 1024-byte multiple, rejects non-pipes, out-of-range values
  and shrinking below the buffered byte count, preserves wrapped buffered
  content in order via static scratch storage, resets the ring to head 0 with
  the new capacity, wakes waiters and returns the resulting size.
  `F_GETPIPE_SZ` reports the shared end's current capacity or `-1` for
  non-pipes. Each of the eight pipes reserves a 4096-byte backing array.
- **Pooled epoll interests and `EPOLLRDHUP`.** `POLLRDHUP = 0x2000` and
  `EPOLLRDHUP = 0x2000` are accepted; an EOF read end reports `POLLRDHUP`/
  `EPOLLRDHUP` when requested while `POLLHUP`/`EPOLLHUP` remains unconditional.
  Epoll interest storage is a shared 128-node pool (`MAX_EPOLL_INTERESTS =
  128`) linked per instance in registration order; each of the eight epoll
  instances holds up to 32 interests (`MAX_EPOLL_ENTRIES = 32`). `ADD` rejects
  duplicate targets, a full instance and pool exhaustion, `DEL` unlinks and
  frees the node, `MOD` updates in place and final epoll release drops every
  node and retained description reference.
- **Distinct `pselect`/`ppoll`/`epoll_pwait`.** Syscalls 52/53/54 share the
  existing select, poll and epoll readiness engines; signals are not
  implemented, so their implicit signal mask is always empty. Separate call
  counters (`pselect_calls`, `ppoll_calls`, `epoll_pwait_calls`) are reported
  alongside the shared readiness/blocked/timeout totals, while
  `epoll_wait_calls` counts only `SYS_EPOLL_WAIT`.
- **Check 27, ring-3 probe and diagnostics.** `/bin/nano-cat io` (exit 15) runs
  `check_io()`, `check_io_blocking()` and `check_io_pool()`: `pipe2` flags and
  validation, nonblocking partial writes, open-time `O_NONBLOCK`, default and
  resized rings preserving wrapped data and rejecting invalid shrinks, a
  blocking 2048-byte write across ring wraps with a forked reader,
  `POLLRDHUP`/`EPOLLRDHUP` EOF transitions, `ppoll`/`pselect`/`epoll_pwait`
  aliases and the 32-per-instance/128-shared epoll pool with deletion reuse.
  `run_io_selftest()` is check 27; `Stats` and the `user` command add
  `pipe2`, `resize`, `ppoll`, `pselect` and `epoll_pwait` counters and keep
  cumulative pipe/readiness totals. `shell.rs` prints
  `PHASE24 SELFTEST PASS/FAIL`, with checks numbered `/27`.
- **Version and strings.** Version `0.24.0`; `/etc/version` contains `0.24.0`;
  `/etc/motd` reports `Nano OS 0.24.0 initrd (ramfs): 5 files, 3 executables`;
  the fixed environment includes `VERSION=0.24.0`; the boot banner reports
  `Phase 24 - pipe2, resizable pipe rings, pooled epoll interests and pselect/ppoll/epoll_pwait`.

The Phase 19 foundation remains in place: `fork`/`exec` with deep-copied
address spaces, preserved PID/parent across `exec`, `FD_CLOEXEC` cleanup and
close-on-exec inheritance; the Phase 18 shared `FileDescription { refs, kind,
index, handle, flags, offset }` and per-task `OpenFd { pid, desc, cloexec }`
over a global 64-description table and eight task slots, each owning fds
3..10. `dup`, `dup2` and `fcntl` (`F_GETFD`/`F_SETFD`/`F_GETFL`/`F_SETFL`) work
as before or extended above; `spawn` inherits every live non-close-on-spawn
descriptor with the flag cleared and shares descriptions/offsets; tmpfs inodes
stay retained once per description until the final reference closes.

The embedded initrd ramfs remains an immutable read-only lower layer. Tmpfs
entries cannot hide, replace or modify initrd entries, and executable loading
still resolves only initrd ELF files (`nano-user`, `nano-helper`, `nano-cat`);
tmpfs files are data-only. The live tmpfs overlay itself remains volatile in
RAM between boots unless explicitly saved to the persistent store and loaded
again.

## What Phase 24 demonstrates

On both editions the kernel reports OS name/version (`Nano OS 0.24.0`),
architecture, boot protocol, firmware type, CPUID details, memory map,
GDT/TSS, IDT, PIC/PIT or APIC/IOAPIC timer, paging details, frame and heap
allocators, scheduler/task diagnostics, keyboard/serial/mouse/display/GUI state,
RTC/clock diagnostics, the persistent snapshot store summary, the shared
descriptor/fork-exec counters, the pipe counters and the
poll/epoll/select/pselect/ppoll/epoll_pwait counters. The fresh `selftest`
command runs **27 checks**; check 24 covers `SYS_POLL` readiness multiplexing
over pipes, initrd/tmpfs files, console and invalid descriptors, check 25
covers `SYS_EPOLL_*` readiness objects with create1 flags/CLOEXEC, ADD/MOD/DEL
validation, opaque cookies, registration order, retained target descriptions,
blocking fork wakeups, EOF/HUP, broken-pipe ERR, timeouts, mixed files and
cleanup, check 26 covers `SYS_SELECT` three-bitmap fd sets plus `EPOLLET`
edge-triggered transitions and `EPOLLONESHOT` one-shot delivery/re-arm through
`EPOLL_CTL_MOD`, and check 27 covers `SYS_PIPE2`, nonblocking partial writes,
open-time `O_NONBLOCK`, resizable pipe rings with wrapped-content preservation,
blocking full-buffer writes, `POLLRDHUP`/`EPOLLRDHUP`, the shared 128-node
epoll pool (32 interests per instance) and the distinct
`pselect`/`ppoll`/`epoll_pwait` entry points. Selected fresh output lines from
the verified build with a 2 MiB ATA disk (identical on Legacy BIOS, Modern BIOS
and Modern UEFI):

```text
[cat] /etc/motd: Nano OS 0.24.0 initrd (ramfs): 5 files, 3 executables
[17/27] initrd ramfs        : PASS (5 files, 3 executables, lookup ok, named spawn exit 5, file open/read/close 33/24/33, heap 9 pages, reaped)
[18/27] writable tmpfs     : PASS (create 18, mkdir 12, rmdir 12, rename 4, truncate 1, writes 26/90 B, seek 27, unlink 17, stat 19, chmod 11, chown 0, utimens 3, mount 0, mount_get 5, snapshot 1/2/1, heap released 9 pages, overlay empty, exit cleanup freed, reaped)
[19/27] process runtime    : PASS (argv/env stack, spawnv 1, last argc 4, allocator brk 15, 5 pages mapped/5 released, 6 rejected, reaped)
[20/27] persistent store     : PASS (CRC32 0xcbf43926, ATA 4096 sectors, slots 8, snapshots 63/106 B, verify ok, restore a/b ok, corrupt payload rejected, backup recovered, ring-3 probe exit 7, save 6 load 4 verify 5 delete 4 status 2, format denied, store 4 save/4 load, tmpfs empty)
[cat] fds: shared descriptions, dup/dup2/fcntl, spawn inheritance, cloexec, 8-fd limit ok
[21/27] shared descriptors  : PASS (ring-3 probe exit 9, fds 3..10, 5 dup, 2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
[cat] startup: argc=2 argv=[/bin/nano-cat, forkexec]
[helper] exec probe: pid, arg, startup vectors, cloexec close and shared kept offset ok
[cat] forkexec: deep-copied address spaces, shared descriptors, failed-exec rollback, exec replacement and cloexec ok
[22/27] fork and exec        : PASS (ring-3 probe exit 10, 3 fork, 1 exec, 2 failed exec rolled back, 3 fds inherited by fork, 1 cloexec closed on exec, descriptors 0/0 active, tmpfs empty, reaped)
[cat] startup: argc=2 argv=[/bin/nano-cat, pipes]
[cat] pipes: blocking/nonblocking ring, fork/spawn transfers, EOF/broken wakeups, cloexec and fcntl ok
[23/27] anonymous pipes    : PASS (ring-3 probe exit 11, 11 pipe, 16 read/17 write calls, 3775 B read/5823 B written, 2 blocked reads, 2 blocked writes, 3 EOF reads, 2 broken writes, 2 would-block, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
[cat] startup: argc=2 argv=[/bin/nano-cat, poll]
[cat] poll: pipes/files readiness, blocking fork wakeups, timeout, EOF/HUP, ERR and NVAL ok
[24/27] poll readiness      : PASS (ring-3 probe exit 12, 15 poll, 3 blocked, 1 timeout, 14 ready fds, 2 nval, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
[cat] startup: argc=2 argv=[/bin/nano-cat, epoll]
[cat] epoll: create/ctl/wait, cookies and order, blocking fork wakeups, HUP/ERR, timeout and cleanup ok
[25/27] epoll readiness     : PASS (ring-3 probe exit 13, 2 create1, 19 ctl, 19 events, 2 blocked, 1 timeout, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
[cat] startup: argc=2 argv=[/bin/nano-cat, select]
[cat] select: bitmaps, masking, timeouts, blocking fork wakeups, EOF/ERR and epoll ET/ONESHOT modes ok
[26/27] select & epoll modes : PASS (ring-3 probe exit 14, 19 select, 2 blocked, 1 timeout, 17 ready bits, 1 create1, 4 ctl, 6 epoll events, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
[cat] startup: argc=2 argv=[/bin/nano-cat, io]
[cat] io: pipe2, nonblock partial writes, 1..4 KiB ring resizes, full blocking wrap write, shared epoll pool and pselect/ppoll/epoll_pwait aliases ok
[27/27] pipes, pselect aliases: PASS (ring-3 probe exit 15, 3 pipe, 2 pipe2, 3 resize, 10 read (7354 B)/11 write (7354 B), 2 blocked writes, 1 would-block, 5 ppoll, 1 poll timeout, 3 pselect, 1 select timeout, 6 create1, 132 ctl, 19 epoll events, 2 wait/4 pwait, 1 epoll timeout, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 38 of 64, tmpfs empty, reaped)
PHASE24 SELFTEST PASS
```

Check 27 details (`run_io_selftest()` spawns `/bin/nano-cat io`, which exits
with status 15):

- **`pipe2`, validation and nonblocking partial writes.** `pipe2` rejects the
  legacy low flag `1`, unknown flag `0x10` and a null output buffer with `-1`
  without writing fds. A plain `pipe2(0)` creates fds whose `F_GETFD` is 0 and
  `F_GETFL` lacks `O_NONBLOCK`; `pipe2(PIPE2_CLOEXEC | PIPE2_NONBLOCK)` marks
  both descriptors `FD_CLOEXEC` and gives both descriptions `O_NONBLOCK`. On a
  1024-byte ring, writes of 700 bytes, then 700 bytes, then 700 bytes return
  `700`, `324` (partial) and `-1` (full with no progress); reading 1024 bytes
  verifies the 700 `0x11` bytes followed by 324 `0x22` bytes.
- **Open-time `O_NONBLOCK` and `F_GETFL`.** A tmpfs file opened
  `O_RDWR|O_CREAT|O_TRUNC|O_NONBLOCK` reports `O_NONBLOCK` with access `O_RDWR`
  from `F_GETFL`, accepts writes and reopens `O_RDONLY|O_NONBLOCK` to read
  them. Read-only initrd `/etc/motd` opened `O_RDONLY|O_NONBLOCK` also reports
  `O_NONBLOCK` and reads `Nano OS `.
- **Resizable rings and wrapped-content preservation.** A fresh pipe reports
  `F_GETPIPE_SZ == 1024` on both ends; `F_SETPIPE_SZ` rejects 0, 1023, 4097 and
  non-pipe descriptors, and `F_GETPIPE_SZ` rejects non-pipes. Writing 800 bytes,
  reading 600 and writing 700 leaves 900 bytes wrapped across the default ring.
  `F_SETPIPE_SZ(1500)` returns rounded `2048`, visible through both ends; the
  900 buffered bytes read back in their original two-segment order. After
  filling 1500 bytes, shrinking to 1024 is rejected and leaves capacity 2048;
  draining allows shrinking to 1024, growing to 4096 is visible on both ends,
  and the pipe closes.
- **Blocking full-buffer write across ring wraps.** A forked child sleeps 6
  ticks, drains the initially full 1024-byte ring (256 `0xA5` bytes then 768
  `0x3C` bytes), sleeps 6 more ticks and drains the next 1024 bytes (`0x5A`),
  then exits 42. The parent's 2048-byte blocking write (`0x5A` then `0xC3`)
  returns the full `2048` only after sleeping on full-ring wakeups; after the
  child is reaped, the remaining 1024 `0xC3` bytes read back intact.
- **`ppoll`, `pselect`, `epoll_pwait` and `EPOLLRDHUP`.** On a fresh pipe,
  `ppoll` reports only the write end ready; after writing `io`, `ppoll` reports
  read and write ready and `pselect` returns 2 with the read/write bits set,
  then drains. `pselect(..., 30)` and `ppoll(..., 30)` time out with zero and
  clear the returned set; null request pointers for `pselect`, `ppoll` and
  `epoll_pwait` are rejected with `-1`. An epoll interest on the read end with
  `EPOLLIN | EPOLLRDHUP` times out via `epoll_pwait(..., 30)` while the writer
  is open; closing the writer makes `epoll_pwait` report `EPOLLIN | EPOLLRDHUP
  | EPOLLHUP` with the cookie. `EPOLL_CTL_MOD` to `EPOLLIN` alone reports
  `EPOLLIN | EPOLLHUP` without `EPOLLRDHUP`, and `ppoll` with `POLLIN |
  POLLRDHUP` reports `POLLIN | POLLRDHUP | POLLHUP`.
- **Shared epoll interest pool.** Four epoll instances cover 31 shared file
  descriptions plus one kept description: each of the four registers all 32
  targets (128 total nodes), a 33rd `ADD` on the first instance fails (32-entry
  per-instance cap), and its `epoll_wait` fills all 16 output records in
  registration order with cookies `0x1000..0x100F`. A fifth epoll rejects an
  `ADD` because the shared 128-node pool is full; deleting one kept interest
  frees a node so the fifth instance's `ADD` succeeds and reports cookie
  `0x5002`. Descriptors, epoll instances and `/io-pool-file` close/unlink.
- **Exact counters and cleanup.** The probe checks `pipe_calls == 3`,
  `pipe2_calls == 2`, `pipe_resize_calls == 3`, `pipe_read_calls == 10`,
  `pipe_write_calls == 11`, `pipe_read_bytes == 7354`,
  `pipe_write_bytes == 7354`, `pipe_blocked_writes == 2`,
  `pipe_would_block == 1`, no `SYS_POLL` calls, `ppoll_calls == 5`,
  `poll_blocked == 1`, `poll_timeouts == 1`, `poll_ready_fds == 4`,
  `pselect_calls == 3`, `select_blocked == 1`, `select_timeouts == 1`,
  `select_ready_fds == 2`, `epoll_create_calls == 6`,
  `epoll_ctl_successes == 132`, `epoll_ready_events == 19`,
  `epoll_wait_calls == 2`, `epoll_pwait_calls == 4`, `epoll_blocked == 1`,
  `epoll_timeouts == 1`, zero active epolls/interests/pipes/fds/descriptions,
  peak descriptions at least 38 of 64, an empty valid tmpfs and the child
  reaped.

Check 26 details (`run_select_selftest()` spawns `/bin/nano-cat select`, which
exits with status 14):

- **Select argument validation, `nfds` masking and console.** A null block
  pointer and `nfds = 65` (`> 64`) return `-1`; `nfds = 0` with all bits set
  returns `0` and clears all three bitmaps; requesting invalid descriptor 0 or
  unopened descriptor 9 returns `-1` without modifying the block; bits at or
  above `nfds` are ignored (bit 9 ignored with `nfds = 3`); requesting console
  fd 1 in `writefds` returns `1` with only bit 1 set in `writefds`.
- **Pipe readiness and timeout.** A fresh pipe reports only write-end
  `POLLOUT` readiness; after writing `abc`, both read and write ends are ready;
  the read end is not writable; after draining, an empty read end and writable
  write end report no read/write readiness in the tested masks; filling all
  1,024 bytes leaves only read readiness; reading one byte restores write
  readiness; draining and `select(..., 30)` times out with `0`, all bitmaps
  cleared and the timeout counter incremented.
- **Blocking wait, EOF/HUP and broken-pipe ERR.** A forked child sleeps 6 ticks,
  writes `sel` (3 bytes) to the inherited writer, closes it and exits 42; the
  parent closes its writer and blocks in `select(..., 1000)` until the child
  writes, returns `1` with the read bit set, reaps status 42 and drains `sel`.
  With writers gone, EOF readiness appears in both `readfds` and `exceptfds`
  (`2` ready bits). After closing the last reader on another pipe, a requested
  write-end bit reports readiness in both `writefds` and `exceptfds` (`2` ready
  bits), then closes.
- **Mixed tmpfs/initrd and access modes.** A writable tmpfs `/select-file`
  (`O_RDWR|O_CREAT|O_TRUNC`, containing `data`) and read-only initrd
  `/etc/motd` requested for read (both) and write (tmpfs only) return 3 ready
  bits: both read bits and the tmpfs write bit. A write-only tmpfs `/select-wo`
  is writable but not readable; descriptors close and both files unlink.
- **Epoll `EPOLLET` transitions.** A new epoll and pipe register the write end
  with `EPOLLOUT | EPOLLET` (cookie `0xE1`); the first `epoll_wait(..., 0)`
  returns `EPOLLOUT`, the next returns `0` while readiness is unchanged.
  Filling the pipe makes it not ready; reading one byte produces another
  `EPOLLOUT` edge with the same cookie, and the rest of the ring drains.
- **Epoll `EPOLLONESHOT` delivery and re-arm.** `EPOLL_CTL_MOD` changes the
  write interest to `EPOLLOUT | EPOLLONESHOT` (cookie `0xE2`); one wait returns
  it and the next returns `0` (disarmed). A second `MOD` (cookie `0xE3`)
  re-arms and delivers once more, after which a wait returns `0` again. The
  read end is then added with `EPOLLIN | EPOLLET` (cookie `0xE4`): it is idle
  until the writer writes `edge`, delivers `EPOLLIN` once, stays quiet while
  data remains (including after reading one byte), remains quiet after fully
  draining, then reports a fresh edge when `xy` is written before closing.
- **Exact counters and cleanup.** The probe checks `select_calls == 19`,
  `select_blocked == 2`, `select_timeouts == 1`, `select_ready_fds == 17`,
  `epoll_create_calls == 1`, `epoll_ctl_successes == 4`,
  `epoll_ready_events == 6`, zero epoll-blocked waits/timeouts, zero active
  epolls, interests, pipes, fds and descriptions, peak descriptions at least 8
  of 64, empty valid tmpfs and the child reaped.

Check 25 details (`run_epoll_selftest()` spawns `/bin/nano-cat epoll`, which
exits with status 13):

- **Create, descriptor flags and validation.** `epoll_create1(2)` rejects
  unsupported flags with `-1`; `epoll_ctl` on an unopened epoll fd is rejected;
  `epoll_create1(EPOLL_CLOEXEC)` returns fd 3 and `fcntl(F_GETFD)` reports
  `FD_CLOEXEC`; an empty epoll returns `0` from `epoll_wait(..., 0)` and invalid
  epoll fd 9 is rejected. Non-file target fd 2, unopened target fd 9, adding the
  epoll fd to itself, an invalid event mask `0x0002_0000`, a null event pointer
  for ADD, zero/17 `maxevents`, a null wait request pointer and a null event
  output buffer are all rejected with `-1`.
- **Registration, cookies, order and `maxevents`.** Adding the pipe read end
  (`EPOLLIN`, cookie `0x1111_2222_3333_4444`) and write end (`EPOLLOUT`, cookie
  `0x5555_6666_7777_8888`) succeeds; duplicate ADD fails. An immediate wait
  reports the write end ready with its cookie; after writing `abc`, both ends
  report `EPOLLIN` then `EPOLLOUT` in registration order; a 1-record wait
  returns only the first ready record. Draining and filling all 1,024 bytes
  leaves only `EPOLLIN` ready; reading one byte makes `EPOLLOUT` ready again.
- **MOD, DEL and close.** `MOD` updates the read interest with cookie
  `0x9999_aaaa_bbbb_cccc` and `epoll_wait` returns the new cookie in place;
  `MOD` of unopened fd 9 fails; `DEL` removes both interests; duplicate `DEL`
  and `MOD` after `DEL` fail; both pipe ends close.
- **Retained interest, blocking fork wake-up and EOF/HUP.** An interest is added
  on a new pipe read end; the original read fd is closed while the interest
  remains registered. A forked child closes the inherited epoll fd, sleeps 6
  ticks, writes `wake` (4 bytes) to the writer and exits 40. The parent closes
  its writer and `epoll_wait(epfd, 1000)` blocks until the child writes, then
  returns 1 with `EPOLLIN` and the registered cookie; the child is reaped with
  status 40. With writers gone, the retained interest reports
  `EPOLLIN | EPOLLHUP`, and closing epfd releases the retained target.
- **Timeout, broken pipe ERR and mixed files.** A second epoll (created without
  flags) with only an `EPOLLIN` read interest returns `0` from
  `epoll_wait(epfd, 30)` after the timeout and removes the interest. A write-end
  interest registered with requested mask `EPOLLIN` (cookie `0x202`) reports
  `EPOLLERR` once the last reader closes. A 4-interest epoll over a pipe reader,
  pipe writer, writable tmpfs `/epoll-file` (`O_RDWR|O_CREAT|O_TRUNC`) and
  read-only initrd `/etc/motd` returns 3 ready entries in registration order:
  `EPOLLOUT` (writer), `EPOLLIN | EPOLLOUT` (tmpfs), `EPOLLIN` (initrd); a
  2-record wait truncates in order. `MOD` on the initrd interest to `EPOLLOUT`
  with cookie `0x305` hides the read-only interest; deleting all four interests
  makes `epoll_wait` return `0`; descriptors close and `/epoll-file` unlinks.
- **Exact counters and cleanup.** The probe checks `epoll_create_calls == 2`,
  `epoll_ctl_successes == 19`, `epoll_ready_events == 19`, `epoll_blocked == 2`,
  `epoll_timeouts == 1`, zero active epolls, interests, pipes, fds and
  descriptions, peak descriptions at least 8 of 64, empty valid tmpfs and the
  child reaped.

Check 24 details (retained; `run_poll_selftest()` spawns `/bin/nano-cat poll`, which
exits with status 12):

- **Argument validation and empty poll.** `SYS_POLL` rejects a null array with
  a nonzero count and an oversized count of 17 (`MAX_POLL_FDS = 16`) with `-1`;
  a zero count with a null array returns `0` immediately.
- **Pipe readiness transitions.** A fresh empty pipe read end reports no
  `POLLIN`; writing `abc` makes the read end report `POLLIN` and the write end
  report `POLLOUT` (2 ready entries); after draining, filling all 1,024 bytes
  makes only the read end ready (`POLLIN`, write not `POLLOUT`); reading one
  byte makes the write end `POLLOUT`; mismatched event masks (read end asking
  `POLLOUT`, write end asking `POLLIN`) report zero revents; both ends close.
- **Blocking wait, fork wake-up and EOF/HUP.** A forked child closes its read
  end, sleeps 6 ticks, writes `wake` to the inherited writer, closes it and
  exits 36. The parent closes its own writer and calls `poll(read, 1000)`,
  which blocks until the child writes and returns 1 with `POLLIN`; the parent
  reads `wake` and reaps status 36. With all writers closed, the read end
  reports `POLLIN | POLLHUP`, reports `POLLHUP` alone when `events = 0`, and a
  following read returns `0`.
- **Timeout.** With the read end empty and the writer still open, `poll(read,
  30)` blocks and returns `0` with `revents = 0` after the deadline.
- **Broken pipe.** After the last read end closes, the write end asks
  `POLLOUT` and reports `POLLERR` (1 ready entry).
- **Mixed array.** A single 7-entry poll over an empty pipe reader, a pipe
  writer, `fd = -1`, invalid fd 99, writable tmpfs `/poll-file` opened `O_RDWR`,
  read-only initrd `/etc/motd`, and fd 0 returns 5 ready entries: the writer
  gets `POLLOUT`, fd 99 and fd 0 get `POLLNVAL`, `-1` is ignored with zero
  revents, tmpfs gets `POLLIN | POLLOUT` and initrd gets `POLLIN`; descriptors
  close and `/poll-file` is unlinked.
- **Child blocked in indefinite poll.** A forked child closes its writer and
  calls `poll(read, -1)`; the parent closes its own reader, sleeps 5 ticks,
  writes `go` and closes its writer. The child wakes with `POLLIN`, reads `go`,
  closes and exits 37; the parent reaps it.
- **Exact counters and cleanup.** The probe records 15 poll calls, at least 3
  blocked calls, 1 timeout, 14 ready descriptors and 2 `NVAL` results, leaves
  0 of 8 pipes active, 0 active fds and 0 active descriptions, reaches a peak
  of at least 8 of 64 descriptions, keeps tmpfs empty and valid and is reaped.

Check 23 details (retained; `run_pipe_selftest()` spawns
`/bin/nano-cat pipes`, which exits with status 11):

- **Invalid creation and access modes.** `SYS_PIPE` rejects invalid flag bits
  (`8`) and a null output pointer; a valid `PIPE_CLOEXEC`/`PIPE_NONBLOCK`-free
  creation returns fds 3 and 4 with `F_GETFL` `O_RDONLY`/`O_WRONLY` and default
  `F_GETFD` 0; reading the write end and writing the read end fail.
- **Blocking read across `fork` and EOF.** A forked child closes its read end,
  sleeps 8 ticks, writes `pipe!` to the inherited write end and exits 30. The
  parent closes its own writer, blocks in `read` until the data arrives, reads
  `pipe!`, then receives `0` EOF after the child's write end closes (child
  reaped status 30).
- **Blocking full-ring write and wrap.** The parent fills all 1,024 bytes with
  `0xA5`; a forked child sleeps 8 ticks, reads 512 bytes and exits 32 while the
  parent blocks in a second 512-byte write of `0x5A`. Once space frees, the
  write completes and the parent reads the 1,024-byte wrapped ring verifying
  `0xA5` then `0x5A`, closes the writer and sees EOF.
- **`O_NONBLOCK`, `F_GETFL`/`F_SETFL` and broken pipe.** `PIPE_NONBLOCK`
  reports `O_RDONLY|O_NONBLOCK` and `O_WRONLY|O_NONBLOCK`; empty nonblocking read
  and full nonblocking write return `-1`; one-byte nonblocking write/read
  succeeds; `F_SETFL(0)` clears `O_NONBLOCK`; `F_SETFL` with `O_APPEND` or
  `0x100` bits is rejected and preserves flags; closing the last reader makes a
  write fail as a broken pipe.
- **Bounded partial write, wrap order and four-pipe isolation.** A 1,025-byte
  nonblocking write returns a partial 1,024; 600 bytes written, 200 read, 600
  more wrapped in, then 1,000 read back with `0x22` then `0x33` ordering.
  Four simultaneous nonblocking pipes occupy fds 3..10, a fifth `SYS_PIPE`
  fails, and each pipe reads its own marker byte.
- **`PIPE_CLOEXEC` spawn exclusion.** Both ends report `FD_CLOEXEC`; a spawned
  `/bin/nano-helper pipeclosed` verifies fds 3/4 are skipped by `spawn`
  (`fcntl`/`read`/`write` fail) and exits 3.
- **Spawn inheritance and writer close.** A helper inherits a pipe writer via
  `spawn_inherited`; the parent closes its writer and blocks in read; the
  helper sleeps 5 ticks, writes `spawn` and exits 3, and the parent then sees
  EOF from task-exit descriptor cleanup.
- **Broken-pipe wake-up for a blocked writer.** The parent fills the ring and
  forks a child that sleeps 8 ticks then closes the last read end and exits 34;
  the parent closes its own reader and blocks in write, which wakes and returns
  `-1` after the child closes the reader, then reaps the child.
- **Exact counters and cleanup.** The probe checks `pipe_calls == 11`,
  `pipe_read_calls == 16`, `pipe_write_calls == 17`, `pipe_read_bytes == 3775`,
  `pipe_write_bytes == 5823`, EOF reads 3, broken writes 2, would-block 2, at
  least one blocked read and one blocked write, `active_pipe_count() == 0`,
  zero active fds/descriptions, peak descriptions at least 8 and an empty valid
  tmpfs.

Check 22 details (retained; `run_fork_exec_selftest()` spawns
`/bin/nano-cat forkexec`, which exits with status 10):

- **Private address space across `fork`.** A writable static marker starts at
  `0x1357_9BDF`; the child verifies the inherited copy, changes it to
  `0x2468_ACE0`, while the parent changes its own copy to `0x0BAD_F00D` after
  `fork` and verifies its static value and the child's exit status (12). The
  deep copy of the whole user window (stack, data, heap, guard page excluded)
  is proven private in both directions.
- **Shared descriptor offset and `FD_CLOEXEC` inheritance.** Before fork 1 the
  parent writes `abcdef` to `/tmp/fork-a`, marks the fd `FD_CLOEXEC` and seeks
  to 2. The child reads `cd` (moving the shared description offset to 4), sees
  `FD_CLOEXEC` still set, then exits 12; the parent reads `ef` at offset 4 and
  verifies the offset is at end-of-file (6).
- **Failed `exec` rollback.** Fork 2 calls `execv` on a missing path
  (`/bin/missing`, invalid/absent block arguments counted in `exec_failures`)
  and on non-executable `/etc/motd` (`execv(..., 0) == -1` both times). After
  both failures the child's static marker, fd access mode (`O_RDWR`),
  `FD_CLOEXEC`, offset (still 6) and open descriptor are unchanged; the parent
  also verifies its descriptor flag/offset and static data remain intact.
- **Successful `exec` replacement and descriptor rules.** Fork 3's child opens
  `/tmp/fork-close` (fd C), marks it `FD_CLOEXEC`, and `execv`s
  `/bin/nano-helper execprobe <pid> <C> <B> 4242` where B is the inherited
  `/tmp/fork-keep` fd (opened by the parent at offset 2, no close-on-exec).
  The helper verifies `getpid() == <pid>`, `SYS_ARG == 4242`, five startup
  args for the new ELF, C rejected by `fcntl`/`read`/`write`, and B still
  `O_RDWR` at offset 2 where it reads `cd` (offset becomes 4); it exits 10.
  The parent reaps status 10, reads `ef` from B at offset 4 proving the shared
  description and offset survived exec, and reopens C to read `closed` (the
  close-on-exec file content remains in tmpfs after its descriptor was closed).
- **Cleanup and exact counters.** The probe checks `fork_calls == 3`,
  `exec_calls == 1`, `exec_failures == 2`, `forked_fds == 3`,
  `cloexec_closed == 1`, `active_fds == 0`, `active_descriptions == 0`, tmpfs
  empty/valid and the child reaped; the parent unlinks its files and removes
  `/tmp` if it created it.

Check 21 details (retained; `run_descriptor_selftest()` spawns
`/bin/nano-cat fds`, which exits with status 9):

- **Shared descriptions and offsets.** `/tmp/fd-a` is opened and written
  (`abcdef`); `dup` returns a new descriptor and `stat` shows one tmpfs retain
  for both descriptors. Seeking through one descriptor moves the shared offset
  and the other reads/writes at that same position (`abcdeXY` verified).
- **Flags per descriptor.** `fcntl(F_GETFL)` reports `O_RDWR`; setting
  `FD_CLOEXEC` on the original does not affect the duplicate; a fresh `dup`
  starts with close-on-spawn clear.
- **`dup2` replacement and errors.** `dup2` replaces `/tmp/fd-b`'s descriptor,
  closing its old description (retain drops to zero) and adopting the source
  description shared with `/tmp/fd-a`; `dup2(fd, fd)` preserves the flag;
  invalid source, fd 2 and fd 11 targets are rejected without changing the
  target descriptor.
- **Limits and lifecycle.** Opening eight files yields fds 3..10; a ninth
  open and a `dup` fail; closing fd 10 allows `dup` to reuse fd 10. Closing all
  references drops every tmpfs retain to zero. An initrd descriptor (`/etc/motd`)
  is duplicated, the original is closed, and the duplicate continues reading
  at the shared offset.
- **Inheritance and close-on-spawn.** A parent opens `/tmp/fd-shared`, writes
  `abcdef` and spawns `/bin/nano-helper inherit shared FD`; the child moves the
  shared offset to 6 and writes `XY`, which the parent observes. In
  `inherit unlinked` the parent unlinks `/tmp/fd-unlinked` and closes its own
  descriptor after spawning the child, yet the child still reads `ghost` and
  writes `alive` through the inherited descriptor before exit. In
  `inherit cloexec` one descriptor is marked close-on-spawn and the sibling is
  inherited; the child reads the inherited `open` data and gets `-1` from
  `fcntl`/`read` on the skipped descriptor. All children exit with status 3 and
  are reaped through `wait`/`wait_status`.
- **Measured counters.** The probe records 5 `dup`, 2 `dup2`, 16 `fcntl`,
  3 inherited descriptors and 1 close-on-spawn skipped entry, with a peak of
  8 active shared descriptions out of 64 and 0 open fds / 0 active
  descriptions after task exit; the overlay is empty and valid.

The `user` command prints the cumulative Phase 24 counters. Fresh Legacy output
(Modern BIOS and Modern UEFI match on the deterministic `User tmpfs`/`User
meta`/`User mounts`/`User snap`/`User store`/`User fds`/`User fork`/`User pipes`/
`User poll`/`User epoll`/`User select` lines and differ only in PID, clock
values and ABI/yield totals as noted below):

```text
User ABI    : int 0x80, 140 write calls (4014 bytes), 35 exit calls, 6 getpid, 14 yield, 12 sleep, 4 uptime
User launch : 3 spawn, 1 named spawn, 6 spawnv (last argc 4), 21 wait (last child pid 6404, status 42), 34 wait_status (last 42), 12 arg, 1 clock (last 851541381 s), 1 clock_ms (last 851541381250 ms)
User tmpfs  : 0 live nodes (0 dirs, 0 files, 0 unlinked-open, 0 B stored, 0 B capacity, 64 KiB cap), 55 create, 26 mkdir, 26 rmdir, 8 rename, 3 truncate, 72 file writes (268 bytes), 70 seek, 52 unlink
User meta   : 42 stat, 22 chmod, 0 chown, 6 utimens; paths <= 256 B, components <= 64 B, owner/mode from mount policy
User mounts : 3 active policy entries, 0 mount changes, 10 mount_get; longest-prefix match, ro/noexec enforced
User snap   : none (0 B), 2 save, 4 restore, 2 discard; in-memory only
User store  : formatted (9), 0/8 slots, 6 save, 4 load, 5 verify, 4 delete, 2 status, 1 format denied (syscalls 34-39)
User fds    : 0 open fds, 0 active shared descriptions (peak 38 of 64), 5 dup, 2 dup2, 67 fcntl, 5 inherited, 3 close-on-spawn skipped; fds 3..10
User fork   : 11 fork, 1 exec, 2 failed exec, 19 descriptors inherited by fork, 1 close-on-exec closed; deep-copied address spaces keep PIDs across exec
User pipes  : 0 active of 8 (rings 1024..4096 B), 28 pipe, 2 pipe2, 41 read (13201 B), 41 write (17301 B), 3 resizes, 2 blocked reads, 4 blocked writes, 4 EOF reads, 2 broken writes, 3 would-block
User poll   : 15 poll, 5 ppoll, 4 blocked, 2 timed out, 18 ready fds, 2 nval; POLLIN/POLLOUT on files and pipes
User epoll  : 9 create1, 155 ctl successes, 44 ready events, 37 epoll_wait, 4 epoll_pwait, 3 blocked, 2 timed out; 0 epolls and 0 interests active of 8/128
User select : 19 select, 3 pselect, 3 blocked, 2 timed out, 19 ready fds; three 64-bit fd-set bitmaps (nfds 0..64)
```

(Modern BIOS and UEFI report the same deterministic `User tmpfs`, `User meta`,
`User mounts`, `User snap`, `User store`, `User fds`, `User fork`, `User pipes`,
`User poll`, `User epoll` and `User select` lines; PID, RTC-derived clock
values, ABI write/yield counts and launch/wait/arg totals vary slightly between
boots and editions: the fresh Modern logs show 141 writes (4060 bytes), 12
sleeps, 16/18 yield on BIOS/UEFI, 13 arg and 36/38 wait_status. The deterministic
assertions are in `scripts/test.ps1`.)

The `ramfs` command prints the immutable catalog (5 files, 3 executables) with
Phase 24 totals:

```text
Initrd ramfs (read-only embedded files)
------------------------------------------------------------
  Path                Kind      Bytes
  /bin/nano-user      exec      19168
  /bin/nano-helper    exec      12520
  /bin/nano-cat       exec      86252
  /etc/motd           file         54
  /etc/version        file         7
  Total: 5 files, 3 executables, 118001 bytes; immutable, no directories or allocation
```

Modern prints the same catalog with `/bin/nano-user` 15264, `/bin/nano-helper`
16824, `/bin/nano-cat` 86472 and `Total: 5 files, 3 executables, 118621 bytes`.

The `tmpfs` command after the disk self-test reports an empty overlay with
limits, mounts, peaks and snapshot counters:

```text
Writable tmpfs (heap-backed overlay; read-only initrd stays immutable)
------------------------------------------------------------
  Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes, 0 B capacity
  Limits      : path <= 256 B, component <= 64 B, file <= 65536 B, mode mask 0777, ids <= 65534
  Mounts      : 3 active policy entries, longest-prefix matching (run 'mounts')
  Peaks       : 13 nodes, 65600 B capacity; 63 data growths
  Snapshot    : none (0 bytes), 3 saved, 10 restored, 3 discarded
```

The `store` command after the self-test reports the same Phase 17 store state
on all three configurations:

```text
Persistent snapshot store (ATA PIO primary master, CRC32)
------------------------------------------------------------
  Disk        : ATA primary master, 4096 sectors (2048 KiB), LBA28 PIO
  Store       : formatted, generation 9, 0/8 named snapshots, 0 B stored; recovered from backup superblock
  Limits      : 8 slots x 320 sectors, payload <= 163840 B, name <= 32 chars
  Integrity   : CRC32 superblocks (LBA 0 primary + LBA 1 backup), CRC32 payload, full structure check on verify/load
  Counters    : 1 format, 4 save, 4 load, 6 verify, 4 delete, 2 corrupt, 0 I/O errors, 1 backup recoveries
```

With no ATA disk, check 20 skips the kernel store operations and still verifies
the ring-3 no-disk rejection path (`[cat] store: no ATA disk,
save/load/verify/delete rejected, format denied`), and the `User store` line
reports `no ATA disk (0), 0/8 slots, 2 save, 1 load, 1 verify, 1 delete, 1
status, 1 format denied (syscalls 34-39)`. Checks 21-27 run
identically with or without a disk, and the no-disk run still ends with
`PHASE24 SELFTEST PASS`.

Diagnostics are written to **COM1 at 115200 8N1** and remain the authoritative
test channel. Legacy mirrors output to VGA text; Modern draws the console in
its text-mode desktop window.

## Requirements

- Windows 10/11 with PowerShell 5.1 or newer (the primary, tested host).
- Rustup. The pinned toolchain in `rust-toolchain.toml` is installed
  automatically on first use:
  - `nightly-2026-12-01`
  - `rust-src` component (needed by `-Z build-std`)
- QEMU 9 or newer (tested with **QEMU 11.1.0**). No separate cross-compiler,
  linker, GRUB/xorriso or ISO tool is required: Rust ships `rust-lld`, and Nano
  OS builds its own ISO 9660 and FAT16 images in Rust.
- Network access on the first build so Cargo can fetch the
  `compiler_builtins` source used by `build-std`.

QEMU is looked up in this order: `-QemuDir`, `$env:QEMU_DIR`,
`%USERPROFILE%\scoop\apps\qemu\current`, `C:\Program Files\qemu`, then `PATH`.

## Quick start

From the repository root:

```powershell
# Build both kernels, all ring-3 ELFs, both ISOs and the image builder.
powershell -ExecutionPolicy Bypass -File scripts/build.ps1

# Boot Legacy interactively.  COM1 is attached to this terminal.
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition legacy

# Boot Modern (BIOS firmware by default).
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern

# Boot Modern through UEFI x64 (OVMF/edk2).
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern -Firmware uefi

# Create a raw 2 MiB disk and boot Legacy with it attached as IDE primary master.
$disk = Join-Path $env:TEMP "nano-os-disk.img"
$fs = [System.IO.File]::Create($disk); $fs.SetLength(2MB); $fs.Close()
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition legacy -DiskPath $disk
```

In interactive mode QEMU keeps its display window (Legacy shows the VGA mirror,
Modern shows the framebuffer console) and attaches serial input/output to the
launching terminal. Type shell commands there, or type into the QEMU window to
use the emulated PS/2 keyboard. Useful shell commands include `help`,
`selftest`, `ramfs`, `tmpfs [status|write PATH TEXT|read PATH|rm PATH]`,
`mounts`, `snapshot`, `store [status|list|format|save NAME|load NAME|verify
NAME|delete NAME]`, `display`, `keyboard`, `input`, `mouse`, `clock`, `user`,
`uptime`, `tasks`, `yield`, `sleep` and `exit`.

Typical manual persistence session with a disk attached:

```text
nano> store format
nano> tmpfs write /persist phase24
nano> store save keep1
nano> store list
nano> store verify keep1
nano> store delete keep1
```

Boot again with the same `-DiskPath` image to inspect it with `store list` and
restore it with `store load keep1` after deleting or changing live tmpfs files.

### Automated Phase 24 acceptance test

```powershell
powershell -ExecutionPolicy Bypass -File scripts/test.ps1
```

`scripts/test.ps1` builds the ring-3 programs, both kernels, the image builder
and both ISOs, then boots **twelve** headless QEMU cases and validates COM1
output plus QEMU's `isa-debug-exit` code (33):

1. Legacy / BIOS + 2 MiB ATA disk: main command set including `selftest`,
   `store`, `store list`, `user`, keyboard/mouse/display diagnostics.
2. Modern / BIOS + 2 MiB ATA disk: same main command set.
3. Modern / UEFI x64 + 2 MiB ATA disk: same main command set.
4. Legacy / BIOS selftest with **no** ATA disk: verifies the safe no-disk
   `[20/27]`, `[21/27]`, `[22/27]`, `[23/27]`, `[24/27]`, `[25/27]`, `[26/27]`
   and `[27/27]` lines, the no-disk ring-3 probes, `PHASE24 SELFTEST PASS` and
   the no-disk `User store`/`User fds`/`User pipes`/`User poll`/`User epoll`/
   `User select` lines.
5. Legacy / BIOS + PS/2 keyboard typed through QEMU's monitor (IRQ1 via PIC):
   `help` output including `store`, the `tmpfs` helpers and the updated
   `selftest` description (mentioning shared descriptor, fork/exec, pipe/pipe2/
   resizable rings, poll/select and pooled epoll/pselect/ppoll/epoll_pwait
   checks).
6. Modern / BIOS + PS/2 keyboard (IRQ1 via IOAPIC): `help` then `mouse` to
   inspect routed GUI key events and the editor.
7. Modern / BIOS + PS/2 mouse (IRQ12 via IOAPIC): pointer moves and left click
   through QEMU's monitor, then `mouse`.
8. Legacy / BIOS persistent store, boot 1 on a fresh disk: `store format`,
   `tmpfs write /persist phase24`, `store save keep1`, `store verify keep1`,
   `store list`.
9. Legacy / BIOS persistent store, boot 2 on the **same** disk image:
   `store list`, `tmpfs`, `store verify keep1`, `store load keep1`, `tmpfs`,
   `tmpfs read /persist`, `store delete keep1`, `store list`; proves the
   snapshot and its 7-byte file survived reboot, then restores and deletes it.
10. Modern / UEFI corruption test, boot 1: formats and saves `keep1` (62 B)
    and `keep2` (57 B) with different file trees.
11. Modern / UEFI corruption test, boot 2 after the harness flips one payload
    byte at offset `32*512 + 20` (slot 0): `store verify keep1` and `store load
    keep1` must fail with the integrity error, `keep2` must verify, and the
    live tmpfs must stay empty.
12. Modern / UEFI corruption test, boot 3 after the harness zeroes LBA 0:
    the store must report `recovered from backup superblock`, `keep2` must
    verify and delete, and the harness reads LBA 0 and LBA 1 afterwards to
    require the primary superblock to be repaired byte-for-byte to match the
    backup with magic `N17STORE`.

For the three main disk configurations the harness checks QEMU exit code 33,
the Phase 24 banner (`Nano OS 0.24.0`, `Phase 24 - pipe2, resizable pipe rings,
pooled epoll interests and pselect/ppoll/epoll_pwait`), the self-test
`PHASE24 SELFTEST PASS` banner, the checked `/27` result lines including checks
17-27 and the exact check 20, check 21, check 22, check 23, check 24, check 25,
check 26 and check 27 lines, the disk boot report and formatted store output,
the `store list` footer, the ramfs/tmpfs/mounts/snapshot outputs, `User tmpfs`,
`User meta`, `User mounts`, `User snap`, `User store : formatted (9), 0/8
slots, 6 save, 4 load, 5 verify, 4 delete, 2 status, 1 format denied (syscalls
34-39)`, `User fds : 0 open fds, 0 active shared descriptions (peak 38 of 64),
5 dup, 2 dup2, 67 fcntl, 5 inherited, 3 close-on-spawn skipped; fds 3..10`,
`User fork : 11 fork, 1 exec, 2 failed exec, 19 descriptors inherited by fork,
1 close-on-exec closed; deep-copied address spaces keep PIDs across exec`,
`User pipes : 0 active of 8 (rings 1024..4096 B), 28 pipe, 2 pipe2, 41 read
(13201 B), 41 write (17301 B), 3 resizes, 2 blocked reads, 4 blocked writes, 4
EOF reads, 2 broken writes, 3 would-block`, `User poll : 15 poll, 5 ppoll, 4
blocked, 2 timed out, 18 ready fds, 2 nval; POLLIN/POLLOUT on files and pipes`,
`User epoll : 9 create1, 155 ctl successes, 44 ready events, 37 epoll_wait, 4
epoll_pwait, 3 blocked, 2 timed out; 0 epolls and 0 interests active of 8/128`,
`User select : 19 select, 3 pselect, 3 blocked, 2 timed out, 19 ready fds;
three 64-bit fd-set bitmaps (nfds 0..64)`, the expected architecture/firmware
and display/timer/IRQ route lines, user-protection results and no `SELFTEST
FAIL`. A passing run ends with:

```text
=== All Phase 24 tests passed ===
```

Use `-SkipBuild` to test the ISOs already present in `dist/`. The runner also
supports direct automation with disk images:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition legacy -Firmware bios -Headless -DiskPath $disk -Commands "store format,store list,exit"
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern -Firmware uefi -Headless -DiskPath $disk -Commands "selftest,exit"
```

The runner validates `-DiskPath` (existing file, at least 512 bytes), attaches
it as an IDE primary master (for UEFI: `-machine q35` with `piix3-ide` and
`ide-hd`), adds `-boot order=d` so the ISO remains the boot medium, and prints
the disk path.

### Manual build commands

`scripts/build.ps1` wraps the working Cargo invocations. It builds the three
ring-3 programs with the right linker script first so the kernel build script
can copy their ELFs into `OUT_DIR` and embed them with `include_bytes!`:

```powershell
$env:RUSTFLAGS = "-C linker=rust-lld -C link-arg=-nostdlib -C link-arg=-Tkernel/user/linker-x86.ld -C link-arg=-zmax-page-size=0x1000 -C relocation-model=static -C code-model=small -C target-cpu=i686"
cargo +nightly-2026-12-01 build -p nano-user --target i686-unknown-none `
    -Z build-std=core,compiler_builtins -Z build-std-features=compiler-builtins-mem --release
$env:RUSTFLAGS = "-C linker=rust-lld -C link-arg=-nostdlib -C link-arg=-Tkernel/user/linker-x86_64.ld -C link-arg=-zmax-page-size=0x1000 -C relocation-model=static -C code-model=small -C target-cpu=x86-64"
cargo +nightly-2026-12-01 build -p nano-user --target x86_64-unknown-none `
    -Z build-std=core,compiler_builtins -Z build-std-features=compiler-builtins-mem --release
Remove-Item Env:RUSTFLAGS

cargo +nightly-2026-12-01 build -p nano-kernel-legacy --target i686-unknown-none `
    -Z build-std=core,compiler_builtins -Z build-std-features=compiler-builtins-mem --release
cargo +nightly-2026-12-01 build -p nano-kernel-modern --target x86_64-unknown-none `
    -Z build-std=core,compiler_builtins -Z build-std-features=compiler-builtins-mem --release
cargo +nightly-2026-12-01 build -p nano-image-builder --release
```

Image-builder unit tests:

```powershell
cargo test -p nano-image-builder --release
```

## Repository layout

```text
Cargo.toml                  Workspace (host image builder is the default member)
rust-toolchain.toml         Pinned nightly + rust-src
.cargo/config.toml          Per-target linker flags, linker scripts, code models

kernel/module/              nano-module: portable manifests, PCI scan and module registry (host tested)
modules/                    Module manifests (.nmod) embedded in the kernel image
kernel/core/                nano-core
  src/modules.rs            Kernel side of the module registry and hw/module commands
  src/pci.rs                PCI configuration access through ports 0xCF8/0xCFC
  build.rs                  Copies nano-user, nano-helper and nano-cat ELFs into OUT_DIR
  src/ata.rs                Polled ATA PIO primary-master driver (IDENTIFY/read/write/flush, bounded waits)
  src/crc32.rs              IEEE 802.3 CRC-32 (reflected 0xEDB88320)
  src/store.rs              Persistent store: superblocks, 8 named slots, save/load/verify/delete/format, recovery, status/list
  src/console.rs            COM1 RX/TX rings, IRQ4 console and shell line editor
  src/input.rs              Merged serial/keyboard input stream and wait queue
  src/sync.rs               Interrupt-safe SpinLock, FIFO WaitQueue with timeouts and SleepMutex with lock_timeout
  src/framebuffer.rs        Drawing primitives and text console
  src/desktop.rs            Loader and host of the desktop module
kernel/desktop/             nano-desktop: window manager, pointer and key editor, built as a loadable module
  src/font8x16.rs           Generated 8x16 bitmap font (ASCII 32-126)
  src/keyboard.rs           PS/2 8042 driver, scancode/typed-event decoder and queues
  src/mouse.rs              PS/2 auxiliary mouse driver, packet decoder and queue
  src/rtc.rs                CMOS RTC reader, boot latch, periodic resync, 64-bit/subsecond clock and self-test
  src/ramfs.rs              Read-only embedded initrd catalog, validation and status output
  src/tmpfs.rs              Heap-backed writable tmpfs tree, mount policy table, node metadata/permissions, timestamps, snapshots, validation and status output
  src/user.rs               Initrd ELF loader, startup argv/envp stack, int 0x80 ABI (syscalls 1-54), shared file descriptions and descriptor table, resizable anonymous pipe rings and full-buffer writes, poll/epoll/select readiness with pooled epoll interests, epoll ET/ONESHOT modes, POLLRDHUP/EPOLLRDHUP, pselect/ppoll/epoll_pwait aliases and POLL_WAIT wakeups, fork/exec, spawn inheritance and task cleanup, spawnv, brk grow/shrink, fault/protection/initrd/tmpfs/process-runtime/store/shared-descriptor/fork-exec/pipe/poll/epoll/select/pipe2-and-alias tests
  src/port.rs               x86 port I/O (byte and word)
  src/cpu.rs                CPUID decoding
  src/memory.rs             Memory-map formatting and totals
  src/interrupts/           GDT, TSS, IDT, PIC, PIT, local APIC and IOAPIC
  src/paging/               PAE identity paging and 4-level page-table mapper with per-page user W^X/NX flags and address-space deep copy
  src/heap.rs               First-fit free-list kernel heap and its self-test
  src/task/                 Task table, scheduler, tagged PIDs, FIFO wait/exit queues, zombies, orphan reaper, idle task, task-finish descriptor cleanup hook, fork/exec task frames
  src/frames.rs             4 KiB frame allocator and its self-test
  src/selftest.rs           Twenty-seven-check self-test driver
  src/shell.rs              Serial command loop and store/tmpfs shell commands
kernel/user/                nano-user (main), nano-helper and nano-cat ring-3 ELF programs and linker scripts
  src/runtime.rs            Shared ring-3 syscall wrappers (syscalls 1-54, including dup/dup2/fcntl/fork/exec/pipe/pipe2/poll/ppoll/epoll/epoll_pwait/select/pselect and PollFd/EpollEvent/SelectSet), startup argv/env accessors, formatting helpers and general free-list brk Heap allocator
  src/cat.rs                Ring-3 tmpfs, metadata/permissions/mount policy, limit, snapshot, persistent-store, shared-descriptor (fds), fork/exec, anonymous-pipe (pipes), poll-readiness (poll), epoll-readiness (epoll), select/epoll-modes (select) and pipe2/ring-resize/blocking-write/pooled-epoll/alias (io) probes
  src/helper.rs             Ring-3 helper program, open-unlinked task-exit probe, inherited-descriptor (shared/unlinked/cloexec), pipe (pipeclosed/pipewrite) and execprobe modes
kernel/legacy/              Nano OS Legacy: i686 kernel + Multiboot2 entry
kernel/modern/              Nano OS Modern: x86-64 kernel + Limine requests
tools/image-builder/        Pure-Rust ISO 9660 + El Torito + FAT16 writer

boot/legacy/limine.conf     Legacy Limine configuration (Multiboot2)
boot/modern/limine.conf     Modern Limine configuration (native protocol)
boot/limine/                Vendored Limine 12.11.3 binaries (BSD-2-Clause)

scripts/build.ps1           Build kernels + ISOs
scripts/run-qemu.ps1        Boot one ISO interactively or headless, optionally with -DiskPath
scripts/test.ps1            Phase 24 acceptance test (12 cases including disk/reboot/corruption, anonymous pipes, pipe2/resizable rings, poll/select, epoll ET/ONESHOT/pooling and pselect/ppoll/epoll_pwait)
scripts/generate-font.ps1   Host-side 8x16 font generator (development only)

docs/phase1-report.md       Phase 1 results and bring-up notes
docs/phase2-report.md       Phase 2 results, measurements and limitations
docs/phase3-report.md       Phase 3 paging, heap, scheduler and APIC report
docs/phase4-report.md       Phase 4 console, keyboard and blocking report
docs/phase5-report.md       Phase 5 input, wait queues and window manager report
docs/phase6-report.md       Phase 6 user mode, mouse and RTC report
docs/phase7-report.md       Phase 7 typed input, GUI pointer/focus and fault report
docs/phase8-report.md       Phase 8 spawn/wait, CR2, clock syscall and key-route report
docs/phase9-report.md       Phase 9 per-task joins, sleeping mutex, clock resync, key editing and IRQ TX report
docs/phase10-report.md      Phase 10 FIFO timed waits, lock timeouts, tagged PIDs, zombie wait_status and orphan reaping report
docs/phase11-report.md      Phase 11 multiple embedded ring-3 programs, per-segment W^X, NX stack/data and guard page report
docs/phase12-report.md      Phase 12 read-only initrd/ramfs, named ELF spawning, file syscalls and growable user heap report
docs/phase13-report.md      Phase 13 writable tmpfs overlay, extended file syscalls, shrinkable heap and shared user runtime report
docs/phase14-report.md      Phase 14 startup argv/env stack, spawnv, general free-list heap allocator and stress tests report
docs/phase15-report.md      Phase 15 heap-backed tmpfs, directories, rename/atomic replacement and open-unlinked files report
docs/phase16-report.md      Phase 16 mounts, policy, metadata, permissions, wider limits and snapshots report
docs/phase17-report.md      Phase 17 persistent ATA snapshots, CRC32 integrity, multi-slot store and reboot/corruption recovery report
docs/phase18-report.md      Phase 18 shared open-file descriptions, dup/dup2/fcntl, close-on-spawn, descriptor inheritance and 21-check self-test report
docs/phase19-report.md      Phase 19 fork/exec, deep-copied address spaces, shared descriptors, close-on-exec and 22-check self-test report
docs/phase20-report.md      Phase 20 anonymous pipes, bounded rings, blocking/nonblocking semantics, EOF/broken-pipe wakeups, fcntl F_SETFL and 24-check self-test report
docs/phase21-report.md      Phase 21 poll readiness multiplexing, blocking wakeups, timeouts, EOF/HUP and broken-pipe errors with 24-check self-test report
docs/phase22-report.md      Phase 22 epoll readiness objects, retained interests, cookies, blocking wakeups, timeouts, HUP/ERR and cleanup with 25-check self-test report
docs/phase23-report.md      Phase 23 select fd-set bitmaps and epoll edge-triggered/one-shot modes with 26-check self-test report
docs/phase24-report.md      Phase 24 pipe2, resizable rings, blocking full-buffer writes, pooled epoll interests, POLLRDHUP/EPOLLRDHUP and pselect/ppoll/epoll_pwait aliases with 27-check self-test report
```

## How the images boot

### Legacy (i686)

`NanoOS-Legacy.iso` is a BIOS El Torito CD image built in Rust. Limine
12.11.3's BIOS CD stage loads the Multiboot2 kernel. The 32-bit kernel runs
with PAE paging, a 4 GiB supervisor identity map for the kernel and per-task
user page tables over the fixed 2 MiB user window. With `-DiskPath`, QEMU
attaches the raw image with `-drive file=<img>,format=raw,if=ide,index=0,media=disk`
and `-boot order=d`.

### Modern (x86-64)

`NanoOS-Modern.iso` is a BIOS/UEFI hybrid built in Rust. The same kernel image
boots through Limine 12.11.3 either from the BIOS CD path or from the FAT16
EFI System Partition image (`EFI/BOOT/BOOTX64.EFI`) loaded by UEFI x64. The
kernel uses 4-level paging with an HHDM and per-task user page tables. With
`-DiskPath`, BIOS uses the same IDE primary-master attachment as Legacy; UEFI
uses `-machine q35` plus `-device piix3-ide,id=ide`, `-drive
file=<img>,format=raw,if=none,id=d0` and `-device ide-hd,drive=d0,bus=ide.0`,
still booting the ISO first (`-boot order=d`).

Both kernels share the same kernel-side subsystems and shell diagnostics.
Boot reports are written to COM1; Legacy also mirrors output to VGA text and
Modern draws to the Linear Framebuffer console.

## Implementation notes

- **ATA PIO driver.** `ata.rs` uses legacy primary-master ports, a 512-byte
  sector size, LBA28 single-sector I/O and bounded polling (`WAIT_LIMIT =
  2_000_000`). `IDENTIFY` reads words 60/61 and 100..103 for geometry; the
  device is rejected if status is `0`/`0xFF` or the LBA mid/high signature
  indicates ATAPI/SATA. `read_sector`/`write_sector` transfer 256 words
  through `inw`/`outw`; `flush` issues `FLUSH CACHE EXT` when LBA48 geometry is
  reported (falling back to `FLUSH CACHE`). All accesses hold a spin lock and
  leave interrupts enabled; no IDE IRQ is used. The last error register value
  and a bus delay hook are available for diagnostics. `store::usable_disk_sectors`
  caps geometry to LBA28 and requires at least 2,592 sectors.
- **Persistent store format.** `store.rs` uses sector 0 primary superblock,
  sector 1 backup superblock (CRC32 over bytes 0..507 stored LE at 508, magic
  `N17STORE`), reserved sectors 2..31 and eight 320-sector slots starting at
  LBA 32. The superblock records version 1, sector size 512, total sectors,
  slot count 8, slot sectors 320, data start 32, generation, format time and
  eight 56-byte entries (state, name length, 32-byte name, data sectors,
  payload length, payload CRC32, saved time). Superblock parsing checks magic,
  CRC32, constants, geometry bounds and every active entry (valid name, no
  duplicates, length <= 160 KiB, sector count == ceil(length/512) <= 320).
  Invalid primary/backup combinations drive recovery as described above; a
  valid primary with a corrupt backup rewrites the backup, an invalid primary
  with a valid backup recovers and rewrites LBA 0.
- **Store operations.** `save` serializes with `tmpfs::snapshot_serialize`
  (replacing an existing name's slot or taking the first free slot), writes
  payload sectors in 512-byte chunks, flushes, updates the entry with CRC32 and
  saved RTC seconds, increments generation and persists the superblock.
  `verify`/`load` allocate a temporary payload buffer on the kernel heap, read
  the slot sectors, compare the CRC32 and run `tmpfs::snapshot_validate`;
  `load` additionally calls `tmpfs::snapshot_restore_data`. Corrupt payloads
  increment the corrupt counter and leave the live tree untouched; restore
  refuses open tmpfs descriptors. `delete` clears the entry and rewrites the
  superblock. `store status` counts and reports formats, saves, loads,
  verifies, deletes, corrupt detections, I/O errors and backup recoveries.
  `store list` prints slot, name, bytes, CRC32 and saved time without reading
  payload data. Shell commands refuse malformed names/usage with a message.
- **tmpfs data model and metadata (Phase 15/16, retained).** `tmpfs.rs` keeps
  an implicit static `ROOT` node plus a singly linked global live-node list
  (`ALL_HEAD`) used for validation, statistics and teardown. Every non-root
  node is a heap-allocated `Node` with tree links (`all_next`, `sibling`,
  `child`, `parent`), data pointer/capacity/length, `open_refs`, `kind`,
  `linked`, `lower`, name length, a 64-byte inline name, and metadata (`mode`
  masked to `0777`, `uid`, `gid`, `created`, `modified`, `accessed`, origin
  source). Root is owned by `1000:1000` with mode `0755`; new nodes inherit
  owner and default file/directory modes from the matching mount policy.
  Initrd entries report fixed `SOURCE_INITRD`, owner `0:0`, mode `0444` for
  `/etc/motd`, `0555` for executable initrd files and directories, and zero
  timestamps.
- **Mount policy, permissions and identity (Phase 16, retained).**
  `MountEntry` tables hold up to `MOUNT_MAX = 8` entries matched by longest
  component-boundary prefix. Defaults are `/` (overlay, rw, exec, 1000:1000,
  0644/0755), `/tmp` (tmpfs, rw, noexec, 1000:1000, 0666/0777) and `/bin`
  (initrd, ro, exec, 0:0, 0555/0755). `mount_apply` validates the packed
  272-byte policy block (operation 0 unmount, 1..3 initrd/overlay/tmpfs, flags,
  ids <= 65534, modes masked to `0777`, canonical path); ring-3 tasks run as
  uid/gid 1000 and kernel context as root 0:0. Root bypasses permission
  checks; `chown` and mount changes are root-only; `chmod`/`utimens` work for
  root or the node owner on tmpfs nodes and are rejected on initrd nodes.
  Owner/group/other bits and parent `write|exec` gate open/truncate/traversal/
  create/mkdir/unlink/rmdir/rename; `MNT_RDONLY` rejects mutations, and
  `MNT_NOEXEC` blocks `spawn`/`spawn_path`/`spawnv` for paths under that mount.
  Limits are path <= 256 B, component <= 64 B, file <= 65,536 B, mode mask
  `0777`, id <= 65,534. Paths are canonical absolute, case-sensitive, with no
  NUL, empty components, `.`/`..` or trailing slash; `ensure_dir` materializes
  `lower` directories for initrd parents; tmpfs entries can never shadow
  initrd entries.
- **Buffers, snapshots and restore.** `snapshot_save` serializes the live tree
  into a kernel-heap buffer of at most `SNAPSHOT_MAX_BYTES = 160 * 1024` with
  header `N16SNAP1`, node count, total length and per-node metadata/name/data;
  snapshots that fail to serialize or exceed the cap are rejected.
  `snapshot_validate(buffer)` checks the serialized structure without touching
  the live tree. In-memory restore
  saves the current tree for rollback, refuses while open tmpfs references
  exist, replaces the tree and keeps the snapshot buffer reusable until
  `snapshot_discard`. Disk load uses `snapshot_restore_data(buffer)` with the
  same validation and open-descriptor rule. Snapshot restore counters include
  both in-memory and disk restores.
- **Task-exit cleanup, directories and rename (Phase 13/15, retained).**
  `task::finish_slot` calls `user::release_task_open_files(index)` to release
  leaked descriptors and open-unlinked tmpfs inodes. `mkdir`, `rename`,
  `rmdir`, `unlink`, `open`/`read`/`write`/`seek`/`close` keep their earlier
  semantics: rename parses packed `old\0new\0` up to 514 bytes, rejects moves
  into a node's own subtree and replacing directories, and atomically replaces
  files while preserving descriptors; open-unlinked inodes remain readable
  until the last close.
- **Shared open-file descriptions (Phase 18).** `user.rs` defines
  `FileDescription { refs, kind, index, handle, flags, offset }` and per-task
  `OpenFd { pid, desc, cloexec }` over `DESCRIPTIONS[64]` and
  `OPEN_FILES[8][8]`; `MAX_OPEN_FILES = 8`, `FIRST_FILE_FD = 3`,
  `MAX_DESCRIPTIONS = MAX_TASKS * MAX_OPEN_FILES = 64`. `current_fd` resolves
  only live descriptors 3..10 owned by the current tagged PID, so stale
  entries from a recycled slot are ignored. `alloc_description`,
  `retain_description`, `release_description` and `close_fd_at` maintain the
  reference counts; tmpfs is retained once per description on `open` and
  released when the last description reference disappears, so an unlinked
  inode survives any number of shared descriptors. `SYS_OPEN` still performs
  permission checks and creates a fresh description with `refs = 1`;
  `SYS_READ`/`SYS_WRITE`/`SYS_SEEK` read and update the shared offset (with
  `O_APPEND` writing at the current file length) and reject access modes the
  description does not permit. `SYS_DUP` picks the lowest free descriptor and
  shares the description with `cloexec = false`; `SYS_DUP2` validates source
  and target 3..10, atomically closes any previous target descriptor,
  retains the source and installs it with `cloexec = false` (`dup2(fd, fd)`
  preserves the flag; invalid source leaves the target intact). `SYS_FCNTL`
  implements `F_GETFD`/`F_SETFD` for the per-descriptor `FD_CLOEXEC` bit
  (other bits rejected), `F_GETFL` for the shared access mode plus
  `O_APPEND`/`O_NONBLOCK`, and (Phase 20) `F_SETFL` for `O_NONBLOCK` on pipe
  descriptions only. `inherit_open_files` runs inside `task::spawn_user` with
  interrupts disabled before the child is published: it copies every live
  parent descriptor at the same fd number (sharing the description/offset,
  `cloexec = false`) except entries marked close-on-spawn, which are counted
  and skipped; kernel-context spawns pass `parent_pid = 0` and inherit
  nothing. `release_task_open_files` from `finish_slot` drops all entries of
  an exiting task and releases each description exactly once. Counters
  `DUP_CALLS`, `DUP2_CALLS`, `FCNTL_CALLS`, `INHERITED_FDS`,
  `CLOEXEC_SKIPPED`, `ACTIVE_DESCRIPTIONS` and `PEAK_DESCRIPTIONS` feed the
  `User fds` diagnostics.
- **`fork` and `exec` (Phase 19).** `paging::clone_address_space(source_root)`
  walks the 2 MiB user window excluding `USER_GUARD_PAGE`; for each mapped page
  it allocates a fresh frame, copies `PAGE_SIZE` bytes, and maps it in a new
  address space with the same writable/executable permissions. Any allocation
  or mapping failure destroys the partial copy and returns `None`. `SYS_FORK`
  calls it on `task::current_cr3()` and passes ownership to
  `task::fork_current(new_cr3, frame_address)`, which finds an empty/finished
  slot, allocates a 16 KiB kernel stack, clones the ring-3 interrupt frame via
  `arch::clone_user_frame` with return value 0, allocates a tagged PID, copies
  every live descriptor with `user::fork_open_files` (same fd number, same
  shared description, `cloexec` preserved, `FORKED_FDS` incremented) and
  publishes a `Ready` child named `user-fork` with the same `arg`, `brk` and
  `fault_test`; the parent gets the child's tagged PID. On failure the caller
  destroys the unused address space and `fork_current` releases its resources.
  `SYS_EXEC` parses the same packed `spawnv` block as `spawnv`, rejects
  `noexec` paths, creates a fresh address space, loads the replacement initrd
  ELF with its startup vectors, and only then calls
  `task::exec_current(new_cr3, entry, startup, frame_address, name, c)`.
  `exec_current` switches to the new CR3, keeps the task slot/PID/parent PID,
  replaces the task name, sets `arg` to the legacy `c` word,
  `fault_test = false` and `brk = USER_HEAP_BASE`, calls
  `user::close_exec_open_files(slot)` (closing every `FD_CLOEXEC` entry and
  releasing its description, counted in `CLOEXEC_CLOSED`), resets the ring-3
  frame with `arch::reset_user_frame` to the new entry and user stack top, and
  destroys the old address space. Any failure returns `-1`, increments
  `EXEC_FAILURES`, and destroys only the new address space while the caller,
  its memory and its descriptors remain untouched. Counters `FORK_CALLS`,
  `EXEC_CALLS`, `EXEC_FAILURES`, `FORKED_FDS` and `CLOEXEC_CLOSED` feed the
  `User fork` diagnostics.
- **Anonymous pipes (Phase 20).** `user.rs` adds `SYS_PIPE = 45`,
  `KIND_PIPE = 3`, `MAX_PIPES = 8`, `PIPE_BUFFER_SIZE = 1024`,
  `PIPE_CLOEXEC = 1`, `PIPE_NONBLOCK = 2`, `F_SETFL = 4` and
  `O_NONBLOCK = 32`. `Pipe { used, readers, writers, head, tail, len, data }`
  holds a 1,024-byte byte ring per slot in static `PIPES[8]`, with
  `PIPE_READ_WAIT[8]` and `PIPE_WRITE_WAIT[8]` wait queues. `SYS_PIPE`
  validates flags and the 8-byte writable output buffer, reserves two free
  descriptor slots for the caller, an unused pipe slot and two fresh
  `FileDescription` entries (`KIND_PIPE`, `O_RDONLY`/`O_WRONLY`, optional
  `O_NONBLOCK`, zero offset), rolls back the read description if the write
  description allocation fails, initializes `readers = 1`/`writers = 1`, writes
  the two `u32` fds and counts `PIPE_CALLS`. `pipe_read` drains buffered bytes
  in ring order, returns `0` (EOF) when empty with `writers == 0`, returns `-1`
  on nonblocking empty reads, and otherwise sleeps on the read queue; it wakes
  writers when space appears. `pipe_write` fails with `-1` when
  `readers == 0`, transfers `min(length, free)` bytes (partial writes possible)
  and wakes readers, returns `-1` on a nonblocking full ring, and otherwise
  sleeps on the write queue until space or broken pipe. Readiness predicates
  also treat a reset/unowned slot as ready. `release_description` calls
  `pipe_end_release` when the last description reference drops, decrementing
  the reader or writer count, waking the opposite queue when an end reaches
  zero and resetting the slot when both reaches zero. Duplicated, `fork`ed,
  `spawn`ed and `exec`-surviving descriptors share descriptions naturally;
  `PIPE_CLOEXEC` sets both descriptors' `close-on-exec` bits. Counters
  `PIPE_CALLS`, `PIPE_READ_CALLS`, `PIPE_WRITE_CALLS`, `PIPE_READ_BYTES`,
  `PIPE_WRITE_BYTES`, `PIPE_BLOCKED_READS`, `PIPE_BLOCKED_WRITES`,
  `PIPE_EOF_READS`, `PIPE_BROKEN_WRITES` and `PIPE_WOULD_BLOCK` feed the
  `User pipes` diagnostics and `Stats`.
- **Poll readiness (Phase 21).** `user.rs` adds `SYS_POLL = 46`, flags
  `POLLIN = 0x0001`, `POLLOUT = 0x0004`, `POLLERR = 0x0008`, `POLLHUP = 0x0010`,
  `POLLNVAL = 0x0020`, `MAX_POLL_FDS = 16` and a global `POLL_WAIT: WaitQueue`.
  `SYS_POLL(a, b, c)` increments `POLL_CALLS`, rejects `count > 16` or a nonzero
  count whose `count * 8` byte array is not user-writable (`-1` and
  `INVALID_CALLS`), normalizes the signed 32-bit timeout via `c as u32 as i32`
  and calls `poll_wait_impl()`. `poll_entry_revents(fd, events)` returns 0 for
  negative fds; for console fds 1 and 2 it returns `POLLOUT` when requested;
  for any other descriptor it resolves the caller's live fd (else `POLLNVAL`).
  Initrd/tmpfs descriptions report `POLLIN` when readable and requested and
  `POLLOUT` when writable and requested; pipe read descriptions report
  `POLLIN` when data is buffered or writers reach zero (if requested) and
  always report `POLLHUP` once writers reach zero; pipe write descriptions
  report `POLLOUT` when requested, readers remain and ring space exists, and
  always report `POLLERR` once readers reach zero; missing pipe slots or other
  kinds report `POLLNVAL`. `poll_evaluate()` scans the 8-byte records with
  unaligned `i32 fd` @0, `u16 events` @4 and `u16 revents` @6 and returns
  `(ready_entries, nval_entries)`. `poll_timeout_ticks()` maps negative
  milliseconds to `None` (deadline `u32::MAX`), and nonnegative values to
  `(ms + 9) / 10` rounded up to 10 ms ticks capped at 1,000,000. The wait loop
  commits `revents` and returns the ready count immediately when nonzero; a
  zero timeout returns 0 immediately; otherwise it checks the tick deadline
  (counting `POLL_TIMEOUTS` when a positive timeout actually expired) and sleeps
  on `POLL_WAIT` via `task::wait_on` with a readiness-predicate recheck. Pipe
  reads freeing space, pipe writes adding data and pipe end releases in
  `pipe_end_release` wake `POLL_WAIT` when state changes. Successful returns
  accumulate `POLL_READY_FDS`/`POLL_NVAL`, and blocking waits increment
  `POLL_BLOCKED` once per call; these counters feed `Stats` and `User poll`.
- **Epoll readiness (Phase 22/24).** `user.rs` adds `SYS_EPOLL_CREATE1 = 47`,
  `SYS_EPOLL_CTL = 48`, `SYS_EPOLL_WAIT = 49`, `KIND_EPOLL = 4`,
  `MAX_EPOLLS = 8`, `MAX_EPOLL_ENTRIES = 32`, `MAX_EPOLL_INTERESTS = 128`,
  `MAX_EPOLL_EVENTS = 16`, `EPOLL_CLOEXEC = 1`, `EPOLL_CTL_ADD = 1`,
  `EPOLL_CTL_DEL = 2`, `EPOLL_CTL_MOD = 3`, `EPOLLIN = 0x001`,
  `EPOLLOUT = 0x004`, `EPOLLERR = 0x008`, `EPOLLHUP = 0x010`,
  `EPOLLRDHUP = 0x2000` and the event mask
  `EPOLLIN|EPOLLOUT|EPOLLERR|EPOLLHUP|EPOLLRDHUP` (extended by Phase 23
  control flags). Static `EPOLLS: [EpollInstance; 8]` holds per-instance
  `head`/`tail`/`count` links into the shared 128-node `EPOLL_POOL`
  (`EpollEntry { used, desc, events, data, armed, last_revents, next }`,
  Phase 24 pooling); each interest retains a shared description reference.
  `SYS_POLL` and epoll share `description_revents(desc_index, events)` (files
  report `POLLIN`/`POLLOUT` by access mode; pipe read ends report `POLLIN` when
  data or writers are gone and always `POLLHUP` at writers zero, plus
  `POLLRDHUP` at writers zero when requested; pipe write ends report `POLLOUT`
  when space exists and always `POLLERR` at readers zero; console fds 1/2 are
  handled only by `poll_entry_revents`). `epoll_create_impl`
  validates flags (`EPOLL_CLOEXEC` only), allocates the lowest free per-task
  fd 3..10, an epoll slot and a `KIND_EPOLL` description (recording `CLOEXEC`
  per descriptor) and counts `EPOLL_CREATE_CALLS`. `epoll_ctl_impl` validates
  `packed` (op in bits 8..15, target fd in bits 0..7, upper bits zero), the
  epoll fd, a live non-epoll target description, the 12-byte packed event
  record for ADD/MOD and the mask, rejects duplicate ADD, epoll nesting and a
  full entry table, retains or releases the target description, updates masks
  and cookies for MOD, removes entries for DEL and wakes `POLL_WAIT` on
  success. `epoll_wait_impl` validates a 16-byte request block (event output
  pointer, `maxevents` 1..16 and writable `maxevents * 12` output buffer),
  probes ready interests in registration order and writes packed 12-byte
  records (`u32 events` @0, `u64 data` @4), or sleeps on the shared timed
  `POLL_WAIT` with `epoll_any_ready()` rechecks using `poll_timeout_ticks()`
  (negative indefinite, zero immediate, positive rounded up to 10 ms ticks
  capped at 1,000,000). `release_description` dispatches `KIND_EPOLL` to
  `epoll_release`, which drops every retained interest when the last epoll
  descriptor reference closes. Counters `EPOLL_CREATE_CALLS`,
  `EPOLL_CTL_SUCCESSES`, `EPOLL_READY_EVENTS`, `EPOLL_BLOCKED` and
  `EPOLL_TIMEOUTS` feed `Stats` and the `User epoll` line; `active_epoll_count`
  and `active_epoll_entries` expose live object/interest counts.
- **Select bitmaps and epoll ET/ONESHOT modes (Phase 23).** `user.rs` adds
  `SYS_SELECT = 50`, `SELECT_BLOCK_SIZE = 24`, `MAX_SELECT_FDS = 64`,
  `EPOLLONESHOT = 1 << 30`, `EPOLLET = 1 << 31` and
  `EPOLL_CTL_MASK = EPOLL_EVENT_MASK | EPOLLONESHOT | EPOLLET`.
  `select_impl` rejects a null/not-writable 24-byte block, `nfds > 64` and any
  requested bit whose descriptor is invalid via `poll_entry_revents(fd,
  POLLIN | POLLOUT)` returning `POLLNVAL` or other invalid state (`-1` without
  writing the block); bits at or above `nfds` are masked off and ignored.
  Requested read bits report ready when `POLLIN | POLLHUP` is present, write
  bits on `POLLOUT | POLLERR`, and except bits on `POLLERR | POLLHUP`; ready
  bits replace the caller's three `u64` bitmaps and the return value is the
  total number of ready bits (readiness per set is counted separately). The
  timeout is a signed 32-bit millisecond value in `c` converted by
  `poll_timeout_ticks()` (negative indefinite deadline `u32::MAX`, zero
  immediate, positive rounded up to 10 ms ticks capped at 1,000,000); blocking
  waits sleep on the shared `POLL_WAIT` FIFO with a `select_masks()` recheck in
  `task::wait_on`. Counters `SELECT_CALLS` (incremented at dispatch),
  `SELECT_BLOCKED`, `SELECT_TIMEOUTS` and `SELECT_READY_FDS` feed `Stats` and
  the `User select` line. `epoll_collect`/`epoll_any_ready` now evaluate
  `current = epoll_entry_revents(...)` per entry: an `EPOLLET` interest reports
  only when `current & !last_revents != 0`, records delivered bits in
  `last_revents`, and clears `last_revents = 0` when `current == 0`;
  `EPOLLONESHOT` interests deliver only while `armed` and are disarmed after
  delivery, and `EPOLL_CTL_MOD` re-arms (`armed = true`) and resets
  `last_revents = 0`; `ADD` initializes `armed = true, last_revents = 0`.
  `epoll_ctl_impl` validates ADD/MOD masks against `EPOLL_CTL_MASK`.
- **Pipe2, ring resizing and full-buffer writes (Phase 24).** `user.rs` adds
  `SYS_PIPE2 = 51`, `SYS_PSELECT = 52`, `SYS_PPOLL = 53`,
  `SYS_EPOLL_PWAIT = 54`, `F_SETPIPE_SZ = 1031`, `F_GETPIPE_SZ = 1032`,
  `MAX_PIPE_BUFFER_SIZE = 4096`, `PIPE2_CLOEXEC = 0x8_0000`,
  `PIPE2_NONBLOCK = 0x800`, `POLLRDHUP = 0x2000` and `EPOLLRDHUP = 0x2000`.
  `open` accepts `O_NONBLOCK = 32` via `O_VALID`; `F_GETFL` reports it and
  `F_SETFL` toggles `O_NONBLOCK` on any non-epoll description. `Pipe` gains
  `capacity: u16` and a 4,096-byte backing array, defaulting to 1,024 bytes.
  `pipe_read` bounds its ring arithmetic by `capacity`; `pipe_write` loops
  until the whole validated user buffer is transferred, sleeping on
  `PIPE_WRITE_WAIT` whenever the ring is full and continuing across ring
  wraps as readers free space. A nonblocking write transfers the bytes that
  currently fit (possibly a partial count), returns `-1` when the ring is full
  with no progress and counts `PIPE_WOULD_BLOCK` when no bytes moved. A pipe
  with no remaining readers returns `-1` on no progress or the partial count
  already moved. Both `SYS_PIPE` and `SYS_PIPE2` call `pipe_create_impl`,
  which validates the writable 8-byte output buffer, reserves two free
  descriptors, allocates the read/write descriptions and an unused pipe slot
  (rolling back on exhaustion) and writes two `u32` fds; `SYS_PIPE2` accepts
  only Linux numeric `PIPE2_CLOEXEC | PIPE2_NONBLOCK`. `fcntl` `F_GETPIPE_SZ`
  returns the shared description's current pipe capacity or `-1` for
  non-pipes. `F_SETPIPE_SZ` accepts 1,024..4,096 and rounds up to a 1,024-byte
  multiple, rejects non-pipes, out-of-range requests and shrinking below the
  buffered byte count, preserves wrapped buffered content in order through
  static `PIPE_RESIZE_SCRATCH`, resets the ring to head 0 with the new
  capacity, wakes pipe and `POLL_WAIT` queues and counts `PIPE_RESIZE_CALLS`.
- **Pooled epoll interests, RDHUP and alias entry points (Phase 24).**
  `EpollEntry` gains a `next` link and lives in a shared 128-node
  `EPOLL_POOL` (`MAX_EPOLL_INTERESTS = 128`); each `EpollInstance` holds
  `head`, `tail` and `count` links in registration order and accepts at most
  32 interests (`MAX_EPOLL_ENTRIES = 32`). `epoll_alloc_entry` allocates a
  free pool node, append sets the tail link, unlink removes a node and frees
  it for reuse, and `epoll_release` frees every node of a released instance
  while dropping retained description references. `description_revents` and
  `epoll_entry_revents` accept `POLLRDHUP`/`EPOLLRDHUP` and report it on a
  pipe read end at EOF (`writers == 0`) when requested; `POLLHUP`/`EPOLLHUP`
  remains unconditional at EOF. `SYS_PSELECT`, `SYS_PPOLL` and
  `SYS_EPOLL_PWAIT` share `select_impl`, poll validation/`poll_wait_impl` and
  `epoll_wait_impl` respectively; signals are not implemented, so their
  implicit signal mask is always empty. Separate call counters
  `PSELECT_CALLS`, `PPOLL_CALLS` and `EPOLL_PWAIT_CALLS` join the shared
  readiness/blocked/timeout totals, and `EPOLL_WAIT_CALLS` counts only
  `SYS_EPOLL_WAIT`.
- **Syscall ABI additions.** Syscalls 1-33 are unchanged in argument/result
  shape. Phase 17 adds syscalls 34-39, Phase 18 adds syscalls 40-42, Phase 19
  adds syscalls 43-44, Phase 20 adds syscall 45, Phase 21 adds syscall 46,
  Phase 22 adds syscalls 47-49, Phase 23 adds syscall 50 and Phase 24 adds
  syscalls 51-54:

  | # | Name | Arguments | Result |
  | --- | --- | --- | --- |
  | 34 | `store_format` | - | always `-1` from ring 3 (kernel/shell only) |
  | 35 | `store_save` | name pointer, length | serialized bytes saved or `-1` |
  | 36 | `store_load` | name pointer, length | `0` or `-1` |
  | 37 | `store_verify` | name pointer, length, 8-byte output | `0` or `-1` |
  | 38 | `store_delete` | name pointer, length | `0` or `-1` |
  | 39 | `store_status` | 64-byte output | `0` or `-1` |
  | 40 | `dup` | fd | lowest free fd sharing the description or `-1` |
  | 41 | `dup2` | old fd, new fd | new fd sharing the description or `-1` |
  | 42 | `fcntl` | fd, command (1 getfd/2 setfd/3 getfl/4 setfl), argument | value or `-1` |
  | 43 | `fork` | - | child tagged PID or `-1` |
  | 44 | `exec` | packed `spawnv` block pointer, optional arg word in `c` | does not return on success; `-1` on failure |
  | 45 | `pipe` | flags (`PIPE_CLOEXEC` 1, `PIPE_NONBLOCK` 2), 8-byte output pointer | `0` with two `u32` fds (read, write) written, or `-1` |
  | 46 | `poll` | `PollFd` array pointer, count (0..16), timeout in ms (signed 32-bit in `c`) | ready entry count, `0` on timeout, or `-1` |
  | 47 | `epoll_create1` | flags (`EPOLL_CLOEXEC` 1) | epoll fd or `-1` |
  | 48 | `epoll_ctl` | epoll fd, packed op (bits 8..15)/target fd (bits 0..7), event pointer | `0` or `-1` |
  | 49 | `epoll_wait` | epoll fd, 16-byte request pointer | ready event count, `0` on timeout, or `-1` |
  | 50 | `select` | 24-byte fd-set bitmap block pointer, `nfds` (0..64), timeout in ms (signed 32-bit in `c`) | ready-bit total, `0` on timeout, or `-1` |
  | 51 | `pipe2` | Linux numeric flags (`O_CLOEXEC` 0x80000, `O_NONBLOCK` 0x800), 8-byte output pointer | `0` with two `u32` fds (read, write) written, or `-1` |
  | 52 | `pselect` | 24-byte fd-set bitmap block pointer, `nfds` (0..64), timeout in ms (signed 32-bit in `c`) | ready-bit total, `0` on timeout, or `-1` |
  | 53 | `ppoll` | `PollFd` array pointer, count (0..16), timeout in ms (signed 32-bit in `c`) | ready entry count, `0` on timeout, or `-1` |
  | 54 | `epoll_pwait` | epoll fd, 16-byte request pointer | ready event count, `0` on timeout, or `-1` |

  `store_verify` writes CRC32 u32 LE @0 and length u32 LE @4. `store_status`
  writes present/formatted/recovered bytes @0/@1/@2, reserved byte @3, then 11
  u32 LE fields from offset 4: generation, disk sectors, slot count, used
  slots, stored bytes, formats, saves, loads, verifies, deletes and corrupt
  detections (rest of the record zero). Name pointers require 1..32 bytes and
  a valid name; output pointers are checked writable. `dup`/`dup2` accept only
  live fds 3..10 owned by the caller and `dup2` rejects targets outside 3..10;
  `fcntl` commands are `F_GETFD = 1`, `F_SETFD = 2`, `F_GETFL = 3`,
  `F_SETFL = 4`, `F_SETPIPE_SZ = 1031` and `F_GETPIPE_SZ = 1032`; the only
  accepted `F_SETFD` bit is `FD_CLOEXEC = 1`, `F_GETFL` reports access mode
  plus `O_APPEND`/`O_NONBLOCK`, and `F_SETFL` accepts only `O_NONBLOCK = 32`
  on non-epoll descriptions (invalid fds, commands, kinds or bits increment
  the rejected counter and return `-1`).
  `poll` takes a writable array of `count` 8-byte records (`fd: i32` @0,
  `events: i16` @4, `revents: i16` @6) with `count <= 16` and writes every
  entry's `revents`; the timeout is a signed 32-bit millisecond value placed in
  `c` (negative waits indefinitely, `0` probes, positive rounds up to 10 ms
  ticks capped at 1,000,000 ticks) and the result is the number of entries with
  nonzero `revents`, `0` on timeout or `-1` for invalid pointer/count (invalid
  individual fds instead yield `POLLNVAL` and count as ready). `epoll_create1`
  accepts only flags `0` or `EPOLL_CLOEXEC`; `epoll_ctl` packs op (`1` ADD, `2`
  DEL, `3` MOD) in bits 8..15 and target fd in bits 0..7, rejects bits above 16,
  reads a packed 12-byte `EpollEvent { events: u32 @0, data: u64 @4 }` for
  ADD/MOD (DEL ignores the pointer), requires a live non-epoll target fd 3..10
  and rejects duplicate ADD, missing MOD/DEL entries, epoll nesting, invalid
  event masks and a full 32-entry instance or 128-node shared interest pool;
  `EPOLL_CTL_ADD`/`MOD` accept `EPOLLIN`/`EPOLLOUT`/`EPOLLERR`/`EPOLLHUP`/
  `EPOLLRDHUP = 0x2000` plus `EPOLLONESHOT = 0x4000_0000` and
  `EPOLLET = 0x8000_0000`; `epoll_wait` and `epoll_pwait` read a 16-byte
  request block `{ events_ptr: u64 @0, maxevents: u32 @8, timeout_ms: i32 @12 }`,
  accepts `1..16` events and writes packed 12-byte `EpollEvent` records in
  registration order up to `maxevents`, returning the ready count, `0` on
  timeout or `-1` on invalid pointers/fds/counts. `select` reads a writable
  24-byte block `{ readfds: u64 @0, writefds: u64 @8, exceptfds: u64 @16 }`
  and `nfds` (0..=64, bits at or above `nfds` ignored), rejects invalid
  requested fds without modifying the block, writes ready bits back into the
  three bitmaps and returns the total ready-bit count (`0` on timeout, `-1` on
  invalid arguments or fds); `readfds` reports `POLLIN | POLLHUP`, `writefds`
  reports `POLLOUT | POLLERR` and `exceptfds` reports `POLLERR | POLLHUP`, and
  its timeout follows the same signed 32-bit millisecond rules as `poll`.
  `pselect`, `ppoll` and `epoll_pwait` have the same argument shapes and
  semantics as `select`, `poll` and `epoll_wait` with an implicit empty signal
  mask (signals are not implemented). `fork` takes no
  arguments and returns the child's tagged PID in the parent or
  0 in the child frame; `exec` uses the existing 512-byte packed `spawnv` block
  (canonical NUL-terminated path plus up to seven extra argument strings
  terminated by an empty string) and receives its legacy argument word in the
  `c` register slot, placing it in the new task's startup `SYS_ARG`. `pipe`
  validates `flags` against `PIPE_CLOEXEC | PIPE_NONBLOCK` and the 8-byte
  writable user output buffer, reserves two free task descriptors, allocates
  the read/write descriptions and an unused `Pipe` slot (rolling back on
  allocation failure), writes read then write `u32` fd values and returns `0`.
  Ring-3 names/wrappers live in `kernel/user/src/runtime.rs` (including
  `dup`, `dup2`, `fcntl`, `set_cloexec`, `fork`, `getpid`, `execv`,
  `execv_args`, `pipe_flags`/`pipe2`, `poll`/`ppoll`/`PollFd`,
  `epoll_create1`/`epoll_ctl`/`epoll_wait`/`epoll_pwait`/`EpollEvent`,
  `select`/`pselect`/`SelectSet`, `F_GETPIPE_SZ`/`F_SETPIPE_SZ`,
  `PIPE2_CLOEXEC`/`PIPE2_NONBLOCK`, `POLLRDHUP`/`EPOLLRDHUP` and epoll
  `EPOLLET`/`EPOLLONESHOT` constants).
- **Unchanged ABI pieces.** The 32-byte `stat` record (`kind` u8 @0, `source`
  u8 @1, `mode` u16 @2, `uid` u16 @4, `gid` u16 @6, `size` u64 @8..16,
  `created`/`modified`/`accessed` u32 @16/@20/@24, `open_refs` u32 @28) and
  the 272-byte mount block/record (operation/type @0, flags @1, uid/gid u16
  @2/@4, file/dir mode u16 @6/@8, path length u16 @10, path bytes @16..271)
  keep their Phase 16 layout. `open` flags are `O_RDONLY=0`, `O_WRONLY=1`,
  `O_RDWR=2`, `O_CREAT=4`, `O_TRUNC=8`, `O_APPEND=16` and `O_NONBLOCK=32`;
  `O_NONBLOCK` is accepted on read-only initrd and tmpfs opens and reported by
  `F_GETFL`/toggled by `F_SETFL` on non-epoll descriptions. Startup
  vectors keep at most seven extra args of 64 bytes, a 512-byte packed `spawnv`
  block and the fixed environment `OS=Nano OS`, `VERSION=0.24.0`, `PATH=/bin`,
  `ARCH=x86-64`/`i686`.
- **Diagnostics, checks 20-27 and ring-3 programs.** `tmpfs::validate` still
  reset/validate/reset cycles through defaults, policy matching, metadata,
  permissions, limits, snapshots and cleanup. `selftest.rs` invokes check 20
  `user::run_store_selftest()` after check 19, check 21
  `user::run_descriptor_selftest()` after check 20, check 22
  `user::run_fork_exec_selftest()` after check 21, check 23
  `user::run_pipe_selftest()` after check 22, check 24
  `user::run_poll_selftest()` after check 23, check 25
  `user::run_epoll_selftest()` after check 24, check 26
  `user::run_select_selftest()` after check 25 and check 27
  `user::run_io_selftest()` after check 26; `shell.rs` prints
  `PHASE24 SELFTEST PASS/FAIL`. `cat.rs` retains `check_store()` (invoked by
  `/bin/nano-cat store`, exits 7), `check_descriptors()` (invoked by
  `/bin/nano-cat fds`, exits 9), `check_fork_exec()` (invoked by
  `/bin/nano-cat forkexec`, exits 10), `check_pipes()` (invoked by
  `/bin/nano-cat pipes`, exits 11), `check_poll()` (invoked by
  `/bin/nano-cat poll`, exits 12) and `check_epoll()` (invoked by
  `/bin/nano-cat epoll`, exits 13) covering epoll create/ctl/wait validation,
  cookies and registration order, retained interests, blocking fork wakeups,
  HUP/ERR, timeouts, mixed files and cleanup; `check_select()` (invoked by
  `/bin/nano-cat select`, exits 14) covers select bitmaps, masking, timeouts,
  blocking fork wakeups, EOF/ERR across sets and epoll `EPOLLET`/`EPOLLONESHOT`
  modes; and `check_io_blocking()`/`check_io_pool()`/`check_io()` (invoked by
  `/bin/nano-cat io`, exits 15) cover `pipe2`, nonblocking partial writes,
  open-time `O_NONBLOCK`, ring resizing with wrapped content, a blocking
  full-buffer write across ring wraps, `POLLRDHUP`/`EPOLLRDHUP`,
  `pselect`/`ppoll`/`epoll_pwait` aliases and the shared epoll interest pool.
  `helper.rs` retains the `unlinked` task-exit probe, `inherit
  shared|unlinked|cloexec` modes, `execprobe` (exits 10), `pipeclosed` (exits
  3, or 4 on mismatch) and `inherit pipewrite` (writes `spawn` then exits 3).
  The boot report and `user` output include the store section, `User store`,
  `User fds`, `User fork`, `User pipes`, `User poll`, `User epoll` and
  `User select` counters.

## Measured results

Artifacts from the verified Phase 24 release build (release, via
`scripts/build.ps1`):

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 1,093,632 bytes (534 image sectors) |
| `dist/NanoOS-Modern.iso` | 9,506,816 bytes (4,642 image sectors) |
| `nano-kernel-legacy` (i686 ELF) | 350,480 bytes |
| `nano-kernel-modern` (x86-64 ELF) | 376,704 bytes |
| `nano-user` (i686 ELF) | 19,168 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 86,252 bytes |
| `nano-user` (x86-64 ELF) | 15,264 bytes |
| `nano-helper` (x86-64 ELF) | 16,824 bytes |
| `nano-cat` (x86-64 ELF) | 86,472 bytes |
| `dist/phase24-build.log` | 7,326 bytes |
| `dist/phase24-unit.log` | 801 bytes |
| `dist/phase24-acceptance.log` | 17,128 bytes |
| `dist/phase24-serial-legacy-bios.txt` | 21,470 bytes |
| `dist/phase24-serial-modern-bios.txt` | 24,938 bytes |
| `dist/phase24-serial-modern-uefi.txt` | 26,826 bytes |

Image hashes recorded from the built ISOs:

```text
NanoOS-Legacy.iso  SHA-256 56D3A0E70F2E79706F2689C30B8A416B954A93ED6C37BAB0C51583B34C7FAA5E
NanoOS-Modern.iso  SHA-256 03346209996B3BDF86D1EB0F878FDC56093477EE4CA660BEDFED1C4B6BFF3906
```

The embedded initrd totals **118,001 bytes on Legacy** (19,168 + 12,520 +
86,252 + 54 + 7) and **118,621 bytes on Modern** (15,264 + 16,824 + 86,472 +
54 + 7).

Comparison with Phase 23:

| Metric | Phase 23 | Phase 24 | Difference |
| --- | --- | --- | --- |
| Legacy ISO | 1,044,480 B | 1,093,632 B | +49,152 B |
| Modern ISO | 9,455,616 B | 9,506,816 B | +51,200 B |
| Legacy kernel | 302,720 B | 350,480 B | +47,760 B |
| Modern kernel | 324,336 B | 376,704 B | +52,368 B |
| i686 `nano-user` | 19,168 B | 19,168 B | 0 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 82,156 B | 86,252 B | +4,096 B |
| x86-64 `nano-user` | 15,264 B | 15,264 B | 0 B |
| x86-64 `nano-helper` | 16,824 B | 16,824 B | 0 B |
| x86-64 `nano-cat` | 78,280 B | 86,472 B | +8,192 B |
| Embedded initrd (Legacy) | 113,905 B | 118,001 B | +4,096 B |
| Embedded initrd (Modern) | 110,429 B | 118,621 B | +8,192 B |
| Legacy BIOS serial log | 20,767 B | 21,470 B | +703 B |
| Modern BIOS serial log | 24,235 B | 24,938 B | +703 B |
| Modern UEFI serial log | 26,280 B | 26,826 B | +546 B |

The kernel growth carries `SYS_PIPE2`, resizable pipe rings, blocking
full-buffer pipe writes, the shared 128-node epoll interest pool, `POLLRDHUP`/
`EPOLLRDHUP`, the `pselect`/`ppoll`/`epoll_pwait` dispatchers, their counters
and check 27; `nano-cat` grew on both targets for `check_io()` and its helpers,
while `nano-user` and `nano-helper` ELF sizes did not change.

Additional measured results from the fresh Phase 24 logs:

- **Build and unit tests:** release build succeeded with no warnings from Nano
  OS sources (only the known `core` future-incompatibility notices);
  `cargo test -p nano-image-builder --release` passed **9/9**, `0 failed`.
- **Acceptance:** `scripts/test.ps1 -SkipBuild` passed **12/12** QEMU cases
  with exit code 33, ending with `=== All Phase 24 tests passed ===`, and
  reported `PASS: primary superblock at LBA 0 was repaired to match backup LBA
  1.`
- **All three main disk configurations** (Legacy BIOS, Modern BIOS, Modern
  UEFI) reported **27/27** checks `PASS` and `PHASE24 SELFTEST PASS`, with the
  identical new check line:

  ```text
  [27/27] pipes, pselect aliases: PASS (ring-3 probe exit 15, 3 pipe, 2 pipe2, 3 resize, 10 read (7354 B)/11 write (7354 B), 2 blocked writes, 1 would-block, 5 ppoll, 1 poll timeout, 3 pselect, 1 select timeout, 6 create1, 132 ctl, 19 epoll events, 2 wait/4 pwait, 1 epoll timeout, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 38 of 64, tmpfs empty, reaped)
  ```

  The probe printed:

  ```text
  [cat] startup: argc=2 argv=[/bin/nano-cat, io]
  [cat] io: pipe2, nonblock partial writes, 1..4 KiB ring resizes, full blocking wrap write, shared epoll pool and pselect/ppoll/epoll_pwait aliases ok
  ```

  Checks 20-26 retained their Phase 23 results under `/27` numbering:

  ```text
  [20/27] persistent store     : PASS (CRC32 0xcbf43926, ATA 4096 sectors, slots 8, snapshots 63/106 B, verify ok, restore a/b ok, corrupt payload rejected, backup recovered, ring-3 probe exit 7, save 6 load 4 verify 5 delete 4 status 2, format denied, store 4 save/4 load, tmpfs empty)
  [21/27] shared descriptors  : PASS (ring-3 probe exit 9, fds 3..10, 5 dup, 2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  [22/27] fork and exec        : PASS (ring-3 probe exit 10, 3 fork, 1 exec, 2 failed exec rolled back, 3 fds inherited by fork, 1 cloexec closed on exec, descriptors 0/0 active, tmpfs empty, reaped)
  [23/27] anonymous pipes      : PASS (ring-3 probe exit 11, 11 pipe, 16 read/17 write calls, 3775 B read/5823 B written, 2 blocked reads, 2 blocked writes, 3 EOF reads, 2 broken writes, 2 would-block, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  [24/27] poll readiness       : PASS (ring-3 probe exit 12, 15 poll, 3 blocked, 1 timeout, 14 ready fds, 2 nval, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  [25/27] epoll readiness      : PASS (ring-3 probe exit 13, 2 create1, 19 ctl, 19 events, 2 blocked, 1 timeout, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  [26/27] select & epoll modes : PASS (ring-3 probe exit 14, 19 select, 2 blocked, 1 timeout, 17 ready bits, 1 create1, 4 ctl, 6 epoll events, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  ```

- **No-disk acceptance case:** the dedicated Legacy BIOS run passed; a fresh
  no-disk capture reported `Disk        : none detected on the primary IDE
  channel`, `Store       : unavailable; tmpfs snapshots remain in-memory
  only`, `[cat] store: no ATA disk, save/load/verify/delete rejected, format
  denied`, `[20/27] persistent store     : PASS (CRC32 0xcbf43926, no ATA
  disk: kernel ops skipped, ring-3 probe exit 7, save 2 load 1 verify 1 delete
  1 status 1, format denied, tmpfs empty)`, PASS results for checks 21-27
  (including `[27/27] pipes, pselect aliases: PASS`), `PHASE24 SELFTEST PASS`,
  `Peaks       : 13 nodes, 65600 B capacity; 59 data growths`,
  `Snapshot    : none (0 bytes), 3 saved, 6 restored, 3 discarded` and
  `User store  : no ATA disk (0), 0/8 slots, 2 save, 1 load, 1 verify, 1
  delete, 1 status, 1 format denied (syscalls 34-39)`. The no-disk ring-3
  probe counters retained the same pipes/poll/epoll/select results
  (`28 pipe, 2 pipe2, 41 read (13201 B), 41 write (17301 B), 3 resizes, ... 5
  ppoll, ... 3 pselect, ... 155 ctl ...`).
- **Persistence and corruption cases:** `scripts/test.ps1` verified the Phase
  24 banner and store messages for the Legacy BIOS same-disk reboot pair (boot
  1 saves `phase24` content as `keep1`, boot 2 verifies/loads then deletes it)
  and the Modern UEFI corruption pair/trio (payload corruption rejected,
  `keep2` preserved, primary superblock recovered from backup with `LBA 0`
  repaired to match `LBA 1`); each boot exited with code 33 and passed
  expected-output checks.
- **`ramfs` catalog:** 5 files, 3 executables with totals `118001 bytes`
  (Legacy) and `118621 bytes` (Modern); the file sizes matched the ELF sizes
  in the table above.
- **`tmpfs` summary after the disk self-test (all three main configurations):**
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity`, `Limits      : path <= 256 B, component <= 64 B, file <= 65536
  B, mode mask 0777, ids <= 65534`, `Mounts      : 3 active policy entries,
  longest-prefix matching (run 'mounts')`, `Peaks       : 13 nodes, 65600 B
  capacity; 63 data growths` and `Snapshot    : none (0 bytes), 3 saved, 10
  restored, 3 discarded`. `store` reported `Store       : formatted, generation
  9, 0/8 named snapshots, 0 B stored; recovered from backup superblock` and
  `Counters    : 1 format, 4 save, 4 load, 6 verify, 4 delete, 2 corrupt, 0
  I/O errors, 1 backup recoveries`.
- **`user` counters on all three main disk configurations:** identical
  deterministic `User tmpfs  : 0 live nodes (0 dirs, 0 files, 0 unlinked-open,
  0 B stored, 0 B capacity, 64 KiB cap), 55 create, 26 mkdir, 26 rmdir, 8
  rename, 3 truncate, 72 file writes (268 bytes), 70 seek, 52 unlink`;
  `User meta   : 42 stat, 22 chmod, 0 chown, 6 utimens`;
  `User mounts : 3 active policy entries, 0 mount changes, 10 mount_get`;
  `User snap   : none (0 B), 2 save, 4 restore, 2 discard`;
  `User store  : formatted (9), 0/8 slots, 6 save, 4 load, 5 verify, 4 delete,
  2 status, 1 format denied (syscalls 34-39)`;
  `User fds    : 0 open fds, 0 active shared descriptions (peak 38 of 64), 5
  dup, 2 dup2, 67 fcntl, 5 inherited, 3 close-on-spawn skipped; fds 3..10`;
  `User fork   : 11 fork, 1 exec, 2 failed exec, 19 descriptors inherited by
  fork, 1 close-on-exec closed; deep-copied address spaces keep PIDs across
  exec`;
  `User pipes  : 0 active of 8 (rings 1024..4096 B), 28 pipe, 2 pipe2, 41 read
  (13201 B), 41 write (17301 B), 3 resizes, 2 blocked reads, 4 blocked writes,
  4 EOF reads, 2 broken writes, 3 would-block`;
  `User poll   : 15 poll, 5 ppoll, 4 blocked, 2 timed out, 18 ready fds, 2
  nval; POLLIN/POLLOUT on files and pipes`;
  `User epoll  : 9 create1, 155 ctl successes, 44 ready events, 37 epoll_wait,
  4 epoll_pwait, 3 blocked, 2 timed out; 0 epolls and 0 interests active of
  8/128`;
  `User select : 19 select, 3 pselect, 3 blocked, 2 timed out, 19 ready fds;
  three 64-bit fd-set bitmaps (nfds 0..64)`; and `User initrd : 5 files (3
  executables), 141 open, 74 read (546 bytes), 226 close, 71 brk (last
  0x20100000, 28 heap pages mapped, 28 released)`. `User ELF` reported `19168
  + 12520 + 86252` bytes on Legacy and `15264 + 16824 + 86472` bytes on
  Modern. The fresh Legacy log showed `User ABI : int 0x80, 140 write calls
  (4014 bytes), 35 exit calls, 6 getpid, 14 yield, 12 sleep, 4 uptime` and
  `User launch : 3 spawn, 1 named spawn, 6 spawnv (last argc 4), 21 wait (last
  child pid 6404, status 42), 34 wait_status (last 42), 12 arg, ...`; both
  fresh Modern logs showed `141 write calls (4060 bytes)`, 35 exits, 6 getpid,
  12 sleeps, 4 uptime, 16/18 yield on BIOS/UEFI, 13 arg and 36/38 wait_status,
  with differing PID and clock values.
- **Earlier checks remain passing:** checks 1-27 report `PASS` on the three
  main disk configurations.
- RTC timestamps, COM1 IRQ counts and boot addresses vary between boots, as
  expected; the deterministic assertions are those in `scripts/test.ps1` and
  the canonical serial logs saved under `dist/phase24-serial-*.txt`.

## Known limitations

- **Persistent store scope:** only the primary ATA master on the legacy IDE
  channel is used, with polled PIO single-sector LBA28 I/O (no secondary
  channel, slave, ATAPI/SATA/AHCI, DMA, interrupts, partitions, MBR/GPT or
  filesystem). The disk must be at least 2,592 sectors; only the first 28 bits
  of LBA are addressable. The layout has eight fixed 320-sector slots and a
  160 KiB payload cap per slot; there is no dynamic slot allocation, snapshot
  larger than 160 KiB, compaction, journaling, copy-on-write, wear levelling,
  bad-sector remapping or offline repair tool. Replacing a slot rewrites
  payload sectors before the superblock (a power loss mid-save can leave the
  slot failing its CRC); superblock updates write
  backup first and primary last, and on next boot a valid primary is preferred
  over a valid backup without comparing generations (an interrupted update may
  therefore keep the previous state until the next mutation rewrites both).
  Formatting only resets slot states in the superblock; old payload sectors are
  not erased. `store list` reads only the superblock and does not verify payload
  CRCs.
- **Integrity scope:** CRC32 detects accidental corruption and malformed
  `N16SNAP1` structures are rejected, but there is no cryptographic
  authentication or version history. `store format` is kernel/shell-only; there
  is no ring-3 `store list`, snapshot content streaming/fd interface, or
  automatic save/load at boot or shutdown. Loading replaces the whole live
  tmpfs tree and is refused while any tmpfs descriptor is open.
- **Volatile tmpfs and memory bounds:** the live overlay remains heap-backed
  RAM and is lost on reset unless explicitly saved and later loaded; the only
  persistence is explicit named snapshots in the store. Snapshot verify/load
  allocate temporary payload buffers from the kernel heap (256 KiB initial
  heap in tested boots), so a payload plus existing heap usage must fit. Limits
  remain path <= 256 bytes, component <= 64 bytes, file <= 64 KiB, eight mount
  policy entries and eight task slots. The embedded initrd remains immutable
  and data-only tmpfs files can never be executed.
- **Mount policy, metadata and permissions carry Phase 16 scope:** 16-bit
  uid/gid capped at 65,534, no supplementary groups, setuid/setgid/sticky bits,
  ACLs or capabilities; ring-3 always runs as 1000:1000 and kernel context as
  root 0:0 (no `setuid`/`setgid` syscall); timestamps use RTC seconds or 0 and
  initrd timestamps are fixed at 0; `utimens` sets atime and mtime to one
  non-zero value; only the three built-in filesystem types exist and the mount
  table has no quota, per-mount namespace or persistent changes.
- **Pipe scope (Phase 20/24):** only anonymous, in-kernel byte-ring pipes exist.
  There are at most eight live pipes (`MAX_PIPES = 8`); each pipe has a
  per-pipe ring capacity of 1,024..4,096 bytes (default 1,024) that
  `F_GETPIPE_SZ` reports and `F_SETPIPE_SZ` can change by rounding requests in
  that range up to a 1,024-byte multiple, rejecting non-pipes, out-of-range
  requests and shrinking below buffered bytes. There are no named FIFOs,
  sockets, `socketpair`, asynchronous or signal-driven I/O,
  `splice`/`tee`/`vmsplice` or descriptor passing. Blocking writes retry across
  ring wraps until the entire user buffer is transferred; nonblocking writes
  transfer only what currently fits (possibly a partial count) and return `-1`
  only when the ring is full with no progress; a broken pipe returns any
  partial count already moved or `-1`. Pipes reset once both end-description
  counts reach zero; there is no filesystem entry, permission/owner metadata or
  priority control.
- **Poll scope (Phase 21/24):** `SYS_POLL` and its `SYS_PPOLL` alias accept at
  most 16 `PollFd` entries and report readiness only
  (`POLLIN`/`POLLOUT`/`POLLERR`/`POLLHUP`/`POLLRDHUP`/`POLLNVAL`); the
  separate `SYS_SELECT`/`SYS_PSELECT` pair handles up to 64 fd bits in three
  bitmaps. Signals are not implemented, so `ppoll`'s implicit signal mask is
  always empty and there is no signal-mask integration. There are no per-fd
  wait registrations (all pollers sleep on one global `POLL_WAIT` FIFO woken by
  any pipe state change), no edge-triggered poll mode and no support for
  timeout precision finer than the 10 ms scheduler tick (positive timeouts
  round up). Poll readiness reflects current descriptor/pipe state rather than
  consuming data or reserving space, so another task can change readiness
  before the caller acts. Console fd 0, read-only/execute-only open modes,
  directory kinds and any future file kinds other than initrd/tmpfs/pipe report
  `POLLNVAL`; only console write descriptors 1 and 2 are recognized. Negative
  timeouts wait indefinitely with deadline `u32::MAX`.
- **Epoll and select scope (Phase 22/23/24):** epoll objects are fixed-capacity
  (`MAX_EPOLLS = 8`, `MAX_EPOLL_ENTRIES = 32` per instance over a shared
  `MAX_EPOLL_INTERESTS = 128`-node pool, `MAX_EPOLL_EVENTS = 16` per wait) and
  support level-triggered, `EPOLLET` virtual edge-triggered and `EPOLLONESHOT`
  one-shot interests. `EPOLLET` is modeled by storing the last delivered
  readiness bits per interest (clear when current readiness returns to zero, so
  unobserved intermediate edges may coalesce); `EPOLLONESHOT` can be re-armed
  only through `EPOLL_CTL_MOD` (which also resets edge state). `EPOLLRDHUP` is
  accepted and reported on a pipe read end at EOF when requested; there are no
  `EPOLLEXCLUSIVE`, wakeup/priority flags, private per-interest wait queues or
  signal masks, and `epoll_pwait` is an alias for `epoll_wait` with an implicit
  empty signal mask. Event bits are limited to `EPOLLIN`/`EPOLLOUT`/`EPOLLERR`/
  `EPOLLHUP`/`EPOLLRDHUP` at poll bit positions plus the
  `EPOLLET`/`EPOLLONESHOT` control flags, readiness is advisory current state,
  and the wire record is the packed 12-byte `EpollEvent` (`u32 events`, `u64
  data`) rather than a host-layout `struct epoll_event`. Only live per-task
  target fds 3..10 are accepted (console fds 1/2 and fd 0 are rejected as
  non-file targets), interests are keyed by the shared description rather than
  path so duplicating a descriptor shares the same interest key, epoll nesting
  is rejected, and epoll descriptors themselves report no poll readiness other
  than `POLLNVAL`. `SYS_SELECT`/`SYS_PSELECT` accept only a fixed 24-byte block
  of three 64-bit bitmaps (`nfds` 0..=64; bits at or above `nfds` ignored),
  reject any requested fd that is not valid/callable with `-1` without writing
  the block, return the sum of ready bits across sets, have no `fd_setsize >
  64` or signal-mask support, and can report `exceptfds` only from
  `POLLERR`/`POLLHUP` (no urgent data). Blocking waits for poll, epoll and
  select share the global `POLL_WAIT` FIFO and timeouts round up to the 10 ms
  scheduler tick; `epoll_ctl`/`wait` and select do not support file descriptors
  created after the initial eight-fd task table fills.
- **Process, descriptor, allocator, scheduling and user-mode scope:** Phase 24
  adds syscalls 51-54 (`SYS_PIPE2`, `SYS_PSELECT`, `SYS_PPOLL`,
  `SYS_EPOLL_PWAIT`), open-time `O_NONBLOCK`, `F_GETPIPE_SZ`/`F_SETPIPE_SZ`
  and `F_SETFL` `O_NONBLOCK` on non-epoll descriptions over the shared
  descriptor model, which includes the Phase 23 select/epoll-mode syscall 50,
  Phase 22 epoll syscalls 47-49, Phase 21 `SYS_POLL` (46) and Phase 20
  anonymous pipes (`SYS_PIPE` 45, `PIPE_CLOEXEC`/`PIPE_NONBLOCK`). `poll`/
  `ppoll` return entries count/0/-1 with 8-byte `PollFd` records;
  `epoll_create1`/`epoll_ctl`/`epoll_wait`/`epoll_pwait` return fd/0/-1 with
  packed `EpollEvent` records; `select`/`pselect` return ready-bit count/0/-1
  over 24-byte `SelectSet` blocks. Signals are not implemented, so the
  `pselect`/`ppoll`/`epoll_pwait` implicit masks are always empty; there is no
  per-descriptor callback. `fork`/`exec` keep deep-copied whole-window address
  spaces, preserved PID/parent across `exec`, close-on-exec cleanup and
  close-on-exec flags preserved by `fork`. There are still no signals, job
  control, shared memory, threads, sockets, fd passing, `dup3`, `close_range`,
  `F_DUPFD`, file locking or other `F_SETFL` flags, mutable environments or
  `setuid`/`setgid`. A `fork` copies the complete 2 MiB user
  window eagerly (no copy-on-write, demand paging or ASLR) and fails if frames,
  a task slot or memory are unavailable. `exec` replaces the image only from
  the immutable initrd (`nano-user`, `nano-helper`, `nano-cat`); tmpfs files
  remain data-only. Each task has a fixed eight descriptors (fds 3..10) and the
  system a fixed 64-description table and eight task slots; `fcntl` implements
  `F_GETFD`, `F_SETFD` (`FD_CLOEXEC`), `F_GETFL` (access mode plus
  `O_APPEND`/`O_NONBLOCK`), `F_SETFL` (`O_NONBLOCK` on non-epoll
  descriptions), `F_GETPIPE_SZ` and `F_SETPIPE_SZ`, close-on-spawn is a single
  per-descriptor bit cleared on `spawn` inheritance, and offsets are 32-bit.
  Startup vectors are fixed with at most seven extra arguments (64 bytes each)
  and four fixed environment entries; kernel first-fit heap and single-threaded
  ring-3 free-list heap have fixed initial capacity; the strict round-robin
  scheduler, 10 ms tick, 16 KiB kernel stacks, FIFO/timed wait queues,
  sleeping/timed-lock mutex, orphan reaper and tagged PIDs remain; the user
  window is still 2 MiB with four stack pages, an explicit guard page and
  per-segment W^X/NX.
- **Platform verification scope:** tested only under QEMU TCG 11.1.0 on Legacy
  BIOS, Modern BIOS and Modern UEFI x64 with raw 2 MiB IDE disk images (4,096
  sectors) and without disks; no real hardware, KVM, real ATA/SATA/AHCI
  devices, IDE IRQ path, Secure Boot or USB testing. Legacy QEMU does not
  expose an NX-capable CPU or a PS/2 auxiliary mouse, so its NX probe is
  skipped and `Mouse : not detected` while its decoder is tested synthetically.
  QEMU's `isa-debug-exit` device is the shutdown mechanism (exit code 33).
  This Phase 24 work does not validate real hardware or alter the earlier
  reports. See `docs/phase16-report.md`, `docs/phase17-report.md`,
  `docs/phase18-report.md`, `docs/phase19-report.md`, `docs/phase20-report.md`,
  `docs/phase21-report.md`, `docs/phase22-report.md`,
  `docs/phase23-report.md`, `docs/phase24-report.md` and earlier reports for
  consolidated limitation lists.

## Recommended next task: Phase 27

The module roadmap (installer, signed packages, updates) is in
[docs/architecture.md](docs/architecture.md). Kernel work that is also open:

1. **Storage hardening:** support secondary ATA channel/LBA48 geometry or
   AHCI, multiple disks and partitions, a small persistent filesystem or
   namespace with directory entries beyond eight fixed slots, journaling or
   copy-on-write superblock updates for clean crash replay, authenticated
   checksums, payload erase/trim on delete, a ring-3 read-only listing/import
   syscall, and automatic snapshot persistence options.
2. **Process model completion:** signals and job control, `setuid`/`setgid`,
   mutable environments, sockets and descriptor passing, a larger dynamic task
   table, copy-on-write `fork` and stress tests for many children, orphan
   reaping and descriptor reuse (including `dup2`/`fcntl` inheritance races).
3. **Readiness and I/O completion:** dynamic epoll tables with
   `EPOLLEXCLUSIVE`, per-interest wait queues with many waiters and timeout
   stress, named FIFOs, sockets/`socketpair`, and `splice`/`tee`/`vmsplice`
   with end-to-end data-transfer tests.
4. **Synchronization and GUI:** condition variables/semaphores, sorted wait
   deadlines and multi-task contention stress, plus overlapping/draggable
   windows with back buffers, damage rectangles, widgets and a terminal surface
   consumer.
5. **Platform verification:** real-hardware trial (including a NX-capable
   Legacy CPU and real ATA/PATA or SATA storage), ACPI MADT parsing, KVM and
   Secure Boot evaluation, and broader serial/storage stress.
