# Nano OS - Phase 24 report

## 1. Objective

Phase 24 expands the readiness and I/O layer with Linux numeric `pipe2`
flags, blocking full-buffer pipe writes across ring wraps, per-pipe resizable
1..4 KiB rings, a shared 128-node epoll interest pool (32 interests per
instance), `POLLRDHUP`/`EPOLLRDHUP` EOF readiness, open-time `O_NONBLOCK` and
distinct `SYS_PSELECT`/`SYS_PPOLL`/`SYS_EPOLL_PWAIT` entry points, while
keeping both Nano OS editions (Legacy i686/BIOS Multiboot2 and Modern
x86-64/BIOS+UEFI Limine revision 6) building and booting from their ISO
images.

The concrete scope delivered was:

- Syscall 51: `SYS_PIPE2(flags, out_ptr, 0)` accepting Linux numeric flags
  `PIPE2_CLOEXEC = 0x80000` (`O_CLOEXEC`) and `PIPE2_NONBLOCK = 0x800`
  (`O_NONBLOCK`) and sharing `pipe_create_impl` with `SYS_PIPE` (which keeps
  its original `PIPE_CLOEXEC = 1` and `PIPE_NONBLOCK = 2` flags). Unknown flag
  bits, a null/unwritable output buffer or resource exhaustion return `-1`
  without side effects; success writes two `u32` fds (read then write).
- Blocking full-buffer pipe writes: `pipe_write` loops until the complete
  validated user buffer is transferred, sleeping on `PIPE_WRITE_WAIT` when the
  ring is full and resuming across ring wraps as readers free space. A
  nonblocking write transfers the bytes that currently fit (possibly a partial
  count) and returns `-1` only when the ring is full with no progress; a pipe
  with no remaining readers returns any partial count already moved or `-1`.
- Per-pipe resizable rings: `F_SETPIPE_SZ = 1031` and `F_GETPIPE_SZ = 1032`
  expose a per-pipe ring capacity of 1,024..4,096 bytes (default 1,024;
  1,024-byte multiples). Resizing rounds up, rejects non-pipes, out-of-range
  requests and shrinks below buffered bytes, preserves wrapped buffered
  content in order via static scratch storage, resets head to 0, wakes pipe
  and `POLL_WAIT` queues and returns the resulting size.
- Open-time `O_NONBLOCK`: `open` now accepts `O_NONBLOCK = 32` via `O_VALID`
  (read-only initrd and tmpfs opens), `F_GETFL` reports it and `F_SETFL`
  toggles `O_NONBLOCK` on any non-epoll description.
- Pooled epoll interests: a shared 128-node `EPOLL_POOL` linked in
  registration order per instance lets each of the eight epoll instances hold
  up to 32 interests. `ADD` rejects duplicate targets, a full instance and
  pool exhaustion; `DEL` unlinks and frees a node for reuse; `MOD` updates in
  place; final epoll release drops every node and retained description
  reference.
- `POLLRDHUP = 0x2000` and `EPOLLRDHUP = 0x2000` are accepted; a pipe read end
  at EOF (`writers == 0`) reports `POLLRDHUP`/`EPOLLRDHUP` when requested while
  `POLLHUP`/`EPOLLHUP` remains unconditional.
- Distinct `SYS_PSELECT = 52`, `SYS_PPOLL = 53` and `SYS_EPOLL_PWAIT = 54`
  share the existing select, poll and epoll readiness/wait engines. Signals
  are not implemented, so their implicit signal mask is always empty; separate
  call counters are reported alongside the shared readiness/blocked/timeout
  totals.
- Ring-3 wrappers, a `/bin/nano-cat io` probe (exit status 15) and self-test
  check 27 with updated counters, help text, version `0.24.0`, `/27`
  numbering and `PHASE24 SELFTEST PASS/FAIL` markers; fresh Phase 24 evidence
  under `dist/`, updated `README.md` and this report, preserving all earlier
  reports, files and `dist/phase19-*` through `dist/phase23-*` evidence.

Everything remains `no_std`/`no_main` Rust; assembly is limited to entry,
context, interrupt, CPU and low-level I/O stubs. There are no new external
dependencies. The embedded initrd remains immutable and read-only, tmpfs files
remain data-only, and the work does not add signals, signal masks, named
FIFOs, sockets, `splice`/`tee`/`vmsplice`, private per-interest wait queues,
`EPOLLEXCLUSIVE` or dynamic epoll tables.

Status: **complete and verified**. The release build succeeded; image-builder
unit tests passed 9/9; `scripts/test.ps1 -SkipBuild` passed 12/12 QEMU cases
(exit code 33); Legacy BIOS, Modern BIOS and Modern UEFI each reported 27/27
checks `PASS` and `PHASE24 SELFTEST PASS` with a 2 MiB ATA disk, and the
no-disk acceptance case also reported `PHASE24 SELFTEST PASS`.

## 2. What was implemented

### 2.1 Pipe2, full-buffer writes and resizable rings

- **Constants and pipe storage.** `kernel/core/src/user.rs` defines
  `SYS_PIPE2 = 51`, `SYS_PSELECT = 52`, `SYS_PPOLL = 53`,
  `SYS_EPOLL_PWAIT = 54`, `F_SETPIPE_SZ = 1031`, `F_GETPIPE_SZ = 1032`,
  `MAX_PIPE_BUFFER_SIZE = 4096`, `PIPE2_CLOEXEC = 0x8_0000`,
  `PIPE2_NONBLOCK = 0x800`, `POLLRDHUP = 0x2000` and `EPOLLRDHUP = 0x2000`.
  `O_VALID` includes `O_NONBLOCK = 32`. `Pipe` gains `capacity: u16` and a
  4,096-byte backing array; `pipe_create_impl` initializes `capacity` to
  `PIPE_BUFFER_SIZE = 1024`.
- **Open and fcntl flags.** Read-only initrd opens accept only `O_RDONLY`
  plus optional `O_NONBLOCK`; tmpfs opens accept `O_NONBLOCK` alongside the
  existing flags. `F_GETFL` returns access mode plus `O_APPEND`/`O_NONBLOCK`,
  and `F_SETFL` accepts only `O_NONBLOCK` and rejects `KIND_EPOLL`
  descriptions. `F_GETPIPE_SZ` returns the shared pipe capacity or `-1` for
  non-pipes. `F_SETPIPE_SZ` accepts requests from 1,024 through 4,096,
  rounds up to a 1,024-byte multiple, rejects non-pipes, out-of-range values
  and shrinking below `pipe.len`, copies the wrapped buffered bytes in order
  through static `PIPE_RESIZE_SCRATCH`, resets `head = 0`, `tail = len %
  requested`, updates `capacity`, wakes `PIPE_WRITE_WAIT`, `PIPE_READ_WAIT`
  and `POLL_WAIT`, increments `PIPE_RESIZE_CALLS` and returns the capacity.
- **Read and write behavior.** `pipe_read` bounds ring arithmetic by the
  current `capacity`; an empty nonblocking read returns `-1` and counts
  `PIPE_WOULD_BLOCK`, EOF returns `0` with `writers == 0`, and a blocking read
  sleeps on `PIPE_READ_WAIT`. `pipe_write` loops until `total == bytes.len()`;
  it copies `min(remaining, free)` bytes around ring wraps, wakes
  `PIPE_READ_WAIT`/`POLL_WAIT`, accumulates `PIPE_WRITE_BYTES`, and sleeps on
  `PIPE_WRITE_WAIT` when full. On a nonblocking full ring with no progress it
  counts `PIPE_WOULD_BLOCK` and returns `-1`; with partial progress it returns
  that count. A broken pipe counts `PIPE_BROKEN_WRITES` and returns the
  partial count if nonzero, else `-1`. Blocking sleeps increment
  `PIPE_BLOCKED_WRITES`.
- **Shared creation path and validation.** `SYS_PIPE` and `SYS_PIPE2`
  validate their distinct flag sets at dispatch, then call
  `pipe_create_impl(cloexec, nonblock, out_ptr)`, which validates the 8-byte
  writable output pointer, reserves two free per-task descriptors, finds an
  unused pipe slot, allocates read then write `FileDescription` entries with
  optional `O_NONBLOCK`, rolls back on allocation failure, initializes the
  default-capacity ring and writes the two `u32` fds. Successful calls count
  `PIPE_CALLS` or `PIPE2_CALLS`.
- **Counters and diagnostics.** `Stats` and `User pipes` add `pipe2_calls`
  and `pipe_resize_calls`; `User pipes` reports active pipes out of 8, the
  `rings 1024..4096 B` range, pipe/pipe2 counts, read/write calls and bytes,
  resizes, blocked reads/writes, EOF reads, broken writes and would-block
  events.

### 2.2 Shared epoll pool, RDHUP and alias entry points

- **Pooled storage.** `EpollEntry` gains `next: u8` and `EPOLL_NONE = 0xFF`;
  static `EPOLL_POOL: [EpollEntry; MAX_EPOLL_INTERESTS]` holds
  `MAX_EPOLL_INTERESTS = 128` nodes. `EpollInstance` holds `head`, `tail` and
  `count`, with `MAX_EPOLL_ENTRIES = 32` per instance. `epoll_alloc_entry`
  finds a free node, `epoll_append` links it at the tail, `epoll_unlink`
  removes an arbitrary node and frees it, and `epoll_release` frees all nodes
  owned by a released epoll and drops each retained description reference.
  `active_epoll_entries()` counts used pool nodes.
- **Interest operations.** `epoll_ctl_impl` continues to reject duplicate
  `ADD`, missing `MOD`/`DEL`, epoll nesting, invalid masks and a full
  32-interest instance; it now also rejects `ADD` when the 128-node pool has
  no free node. `DEL` unlinks and frees one node; `MOD` updates the existing
  node in place (including re-arming and resetting edge state); `ADD`
  initializes `armed = true, last_revents = 0` and appends in registration
  order. Pooled nodes remain reachable across instance release only through
  their owning instance lists and are freed on release.
- **RDHUP readiness.** `description_revents` accepts `POLLRDHUP` and adds it
  on a `KIND_PIPE` read description when `pipe.writers == 0` and requested;
  `POLLHUP` is still added unconditionally at EOF. `epoll_entry_revents`
  maps the same bit to `EPOLLRDHUP`; `EPOLL_EVENT_MASK` and
  `EPOLL_CTL_MASK` include `EPOLLRDHUP = 0x2000` alongside the existing event
  and `EPOLLET`/`EPOLLONESHOT` control bits.
- **Alias syscalls and counters.** `SYS_PSELECT` dispatches to
  `select_impl`, `SYS_PPOLL` validates/calls the same poll path as
  `SYS_POLL`, and `SYS_EPOLL_PWAIT` dispatches to `epoll_wait_impl` with the
  same 16-byte request block. Their call counters `PSELECT_CALLS`,
  `PPOLL_CALLS` and `EPOLL_PWAIT_CALLS` are separate from `SELECT_CALLS`,
  `POLL_CALLS` and `EPOLL_WAIT_CALLS`, while blocked/timeout/ready totals are
  shared. No signals exist, so no signal-mask argument is implemented or
  waited on.
- **Stats and diagnostics.** `Stats` and `User poll` add `ppoll_calls`;
  `User epoll` adds `epoll_pwait_calls` and now reports up to 32-entry
  instances over the 128-node pool (`0/8` and `0/128` after cleanup);
  `User select` adds `pselect_calls`. The global `POLL_WAIT` FIFO continues
  to wake blocking poll/epoll/select waiters.

### 2.3 Ring-3 runtime and self-test check 27

- **Runtime.** `kernel/user/src/runtime.rs` adds `SYS_PIPE2 = 51`,
  `SYS_PSELECT = 52`, `SYS_PPOLL = 53`, `SYS_EPOLL_PWAIT = 54`,
  `PIPE2_CLOEXEC = 0x8_0000`, `PIPE2_NONBLOCK = 0x800`,
  `F_SETPIPE_SZ = 1031`, `F_GETPIPE_SZ = 1032`, `POLLRDHUP`/`EPOLLRDHUP`,
  `pipe2`, `ppoll`, `pselect` and `epoll_pwait` wrappers alongside the
  existing `pipe_flags`, `poll`, `select`, epoll and fcntl wrappers.
- **Probe.** `kernel/user/src/cat.rs` adds `check_io_blocking()`,
  `check_io_pool()` and `check_io()`, selected by `/bin/nano-cat io` and
  exiting with status 15, printing:

  ```text
  [cat] startup: argc=2 argv=[/bin/nano-cat, io]
  [cat] io: pipe2, nonblock partial writes, 1..4 KiB ring resizes, full blocking wrap write, shared epoll pool and pselect/ppoll/epoll_pwait aliases ok
  ```

  The probe verifies:
  1. `pipe2` rejects legacy low flag `1`, unknown flag `0x10` and a null
     output pointer; `pipe2(0)` returns fds with `F_GETFD` 0 and no
     `O_NONBLOCK`; `pipe2(PIPE2_CLOEXEC | PIPE2_NONBLOCK)` sets `FD_CLOEXEC`
     and `O_NONBLOCK` on both ends. On a default 1,024-byte ring, writes of
     700, 700 and 700 bytes return `700`, partial `324` and `-1`, and reading
     1,024 bytes verifies 700 `0x11` bytes followed by 324 `0x22` bytes.
  2. A tmpfs file opened `O_RDWR|O_CREAT|O_TRUNC|O_NONBLOCK` reports
     `O_NONBLOCK` with `O_RDWR` access and accepts writes; reopening
     `O_RDONLY|O_NONBLOCK` reads them. Read-only initrd `/etc/motd` opened
     `O_RDONLY|O_NONBLOCK` reports `O_NONBLOCK` and reads `Nano OS `.
  3. `F_GETPIPE_SZ` reports 1,024 on both ends; `F_SETPIPE_SZ` rejects 0,
     1,023, 4,097 and non-pipes and `F_GETPIPE_SZ` rejects non-pipes.
     Writing 800, reading 600 and writing 700 leaves 900 wrapped bytes;
     `F_SETPIPE_SZ(1500)` returns 2,048 visible on both ends and the 900 bytes
     read back in order. Shrinking to 1,024 while 1,500 bytes are buffered is
     rejected and leaves 2,048; after draining, shrinking to 1,024 works and
     growing to 4,096 is visible on both ends before close.
  4. A forked child sleeps 6 ticks, drains an initially full 1,024-byte ring
     (256 `0xA5` then 768 `0x3C` bytes), sleeps 6 more ticks, drains the next
     1,024 bytes (`0x5A`) and exits 42. The parent's 2,048-byte blocking write
     (`0x5A` then `0xC3`) returns the full 2,048 after sleeping on full-ring
     wakeups; after reaping, the remaining 1,024 `0xC3` bytes read intact.
  5. `ppoll` on a fresh pipe reports only write readiness; after writing `io`,
     both read and write are ready and `pselect` returns 2 with the read/write
     bits set. `pselect(..., 30)` and `ppoll(..., 30)` time out with zero and
     clear the returned set; null request pointers for `pselect`, `ppoll` and
     `epoll_pwait` return `-1`. An epoll interest on the read end with
     `EPOLLIN | EPOLLRDHUP` times out via `epoll_pwait(..., 30)` while the
     writer is open; closing the writer makes `epoll_pwait` report `EPOLLIN |
     EPOLLRDHUP | EPOLLHUP` with the cookie. `EPOLL_CTL_MOD` to `EPOLLIN`
     alone reports `EPOLLIN | EPOLLHUP` without `EPOLLRDHUP`, and `ppoll` with
     `POLLIN | POLLRDHUP` reports `POLLIN | POLLRDHUP | POLLHUP`.
  6. Four epoll instances each register 32 targets over 31 shared file
     descriptions plus one kept description (128 pool nodes total). A 33rd
     `ADD` on the first instance fails (instance cap); its `epoll_wait` fills
     all 16 records in registration order with cookies `0x1000..0x100F`. A
     fifth epoll rejects `ADD` because the shared pool is full; deleting one
     kept interest frees a node so its `ADD` succeeds and reports cookie
     `0x5002`. Descriptors, epoll instances and `/io-pool-file` are cleaned up.
  7. Exact counters: `pipe_calls == 3`, `pipe2_calls == 2`,
     `pipe_resize_calls == 3`, `pipe_read_calls == 10`, `pipe_write_calls ==
     11`, `pipe_read_bytes == 7354`, `pipe_write_bytes == 7354`,
     `pipe_blocked_writes == 2`, `pipe_would_block == 1`, zero `SYS_POLL`
     calls, `ppoll_calls == 5`, `poll_blocked == 1`, `poll_timeouts == 1`,
     `poll_ready_fds == 4`, `pselect_calls == 3`, `select_blocked == 1`,
     `select_timeouts == 1`, `select_ready_fds == 2`,
     `epoll_create_calls == 6`, `epoll_ctl_successes == 132`,
     `epoll_ready_events == 19`, `epoll_wait_calls == 2`,
     `epoll_pwait_calls == 4`, `epoll_blocked == 1`, `epoll_timeouts == 1`,
     zero active epolls/interests/pipes/fds/descriptions, peak descriptions at
     least 38 of 64, an empty valid tmpfs and the child reaped.
- **Self-test 27.** `kernel/core/src/user.rs` adds `run_io_selftest()`,
  invoked by `kernel/core/src/selftest.rs` after check 26. It snapshots
  `Stats` and descriptor state, spawns `/bin/nano-cat io`, joins with a
  3000-tick bound, checks exit status 15/reaping and all exact deltas/cleanup
  above, and prints `[27/27] pipes, pselect aliases`. Check labels across the
  kernel use `/27`; `shell.rs` prints `PHASE24 SELFTEST PASS/FAIL` and updated
  `selftest` help text mentioning pipe2/resizable rings and pooled
  epoll/pselect/ppoll/epoll_pwait readiness checks.

### 2.4 Version, diagnostics, acceptance harness and documentation

- **Version and strings.** Version `0.24.0` in `Cargo.toml`, `Cargo.lock`,
  `kernel/core/src/lib.rs`, `ramfs.rs` (`/etc/version` and `/etc/motd`),
  `user.rs` (`VERSION=0.24.0`), `framebuffer.rs`, `boot.rs`, both kernel entry
  points and the user programs' version checks. The boot banner prints
  `Phase 24 - pipe2, resizable pipe rings, pooled epoll interests and
  pselect/ppoll/epoll_pwait`.
- **Diagnostics.** `Stats` and `user` add `pipe2`, `resize`, `ppoll`,
  `pselect` and `epoll_pwait` counters and update the cumulative pipe/readiness
  totals:

  ```text
  User pipes  : 0 active of 8 (rings 1024..4096 B), 28 pipe, 2 pipe2, 41 read (13201 B), 41 write (17301 B), 3 resizes, 2 blocked reads, 4 blocked writes, 4 EOF reads, 2 broken writes, 3 would-block
  User poll   : 15 poll, 5 ppoll, 4 blocked, 2 timed out, 18 ready fds, 2 nval; POLLIN/POLLOUT on files and pipes
  User epoll  : 9 create1, 155 ctl successes, 44 ready events, 37 epoll_wait, 4 epoll_pwait, 3 blocked, 2 timed out; 0 epolls and 0 interests active of 8/128
  User select : 19 select, 3 pselect, 3 blocked, 2 timed out, 19 ready fds; three 64-bit fd-set bitmaps (nfds 0..64)
  ```

- **Acceptance harness.** `scripts/test.ps1` is updated to Phase 24:
  payload/file text `phase24`, version `0.24.0`, the Phase 24 banner,
  `PHASE24 SELFTEST PASS`, `/27` check numbering, the exact check 20-27 lines
  (including `/bin/nano-cat io` output), updated cumulative `User` lines and
  updated `help` text. It still runs the same 12 QEMU cases (three main disk
  configurations, no-disk selftest, Legacy keyboard help, Modern keyboard,
  Modern mouse, Legacy reboot persistence boots 1-2 and Modern UEFI
  corruption/recovery boots 1-3).
- **Documentation and preservation.** `README.md` and this report document the
  extended ABI, resize/write semantics, pooled epoll rules, RDHUP, alias
  syscalls, probe/check 27, measured sizes/hashes/logs and limitations. Phase
  19-23 reports, files and `dist/phase19-*` through `dist/phase23-*` evidence
  were left untouched.

## 3. Measured results

Artifacts from the verified Phase 24 release build (`scripts/build.ps1`):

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

Image hashes:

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
  delete, 1 status, 1 format denied (syscalls 34-39)`. No-disk ring-3 probe
  counters retained the same pipes/poll/epoll/select results (`28 pipe, 2
  pipe2, 41 read (13201 B), 41 write (17301 B), 3 resizes, ... 5 ppoll, ... 3
  pselect, ... 155 ctl ...`).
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
  Modern. The fresh Legacy log showed `140 write calls (4014 bytes), 35 exit
  calls, 6 getpid, 14 yield, 12 sleep, 4 uptime` and `34 wait_status`, `12
  arg`; both Modern logs showed `141 write calls (4060 bytes)`, 35 exits, 6
  getpid, 12 sleeps, 4 uptime, 16/18 yield on BIOS/UEFI, 13 arg and 36/38
  wait_status, with differing PID and clock values.
- **Earlier checks remain passing:** checks 1-27 report `PASS` on the three
  main disk configurations.
- RTC timestamps, COM1 IRQ counts and boot addresses vary between boots, as
  expected; the deterministic assertions are those in `scripts/test.ps1` and
  the canonical serial logs saved under `dist/phase24-serial-*.txt`.

## 4. Known limitations

- **Pipe scope:** only anonymous, in-kernel byte-ring pipes exist, at most
  eight live. Each pipe has a per-pipe capacity of 1,024..4,096 bytes
  (default 1,024) and `F_SETPIPE_SZ` rounds requests up to 1,024-byte
  multiples; there are no named FIFOs, sockets, `socketpair`, asynchronous or
  signal-driven I/O, `splice`/`tee`/`vmsplice` or descriptor passing.
  Blocking writes retry across ring wraps until the whole buffer is
  transferred; nonblocking writes transfer only what fits (possibly partial)
  and return `-1` only when full with no progress; broken pipes return any
  partial count or `-1`. Pipes reset when both end-description counts reach
  zero and have no filesystem entry, metadata or priority control.
- **Poll and alias scope:** `SYS_POLL`/`SYS_PPOLL` accept at most 16 `PollFd`
  entries and report readiness only (`POLLIN`/`POLLOUT`/`POLLERR`/`POLLHUP`/
  `POLLRDHUP`/`POLLNVAL`); `SYS_SELECT`/`SYS_PSELECT` handle up to 64 fd bits
  in three bitmaps. Signals are not implemented, so the `pselect`/`ppoll`/
  `epoll_pwait` implicit signal mask is always empty and no signal-mask
  integration exists. There are no per-fd wait registrations (all waiters
  sleep on the global `POLL_WAIT` FIFO), no edge-triggered poll mode and no
  timeout precision finer than the 10 ms scheduler tick (positive timeouts
  round up). Readiness is advisory current state, not consumed data/reserved
  space. Console fd 0, read-only/execute-only opens, directory kinds and other
  future kinds report `POLLNVAL`; only console write descriptors 1 and 2 are
  recognized.
- **Epoll and select scope:** epoll objects remain fixed-capacity
  (`MAX_EPOLLS = 8`, `MAX_EPOLL_ENTRIES = 32` per instance over the shared
  `MAX_EPOLL_INTERESTS = 128` node pool, `MAX_EPOLL_EVENTS = 16` per wait).
  `EPOLLET` stores the last delivered readiness bits per interest (cleared
  when current readiness returns to zero, so unobserved intermediate edges
  may coalesce); `EPOLLONESHOT` re-arms only through `EPOLL_CTL_MOD` (which
  resets edge state). `EPOLLRDHUP` reports pipe read EOF when requested; there
  are no `EPOLLEXCLUSIVE`, wakeup/priority flags, private per-interest wait
  queues or signal masks, and `epoll_pwait` is an alias with an implicit empty
  signal mask. Event bits are limited to `EPOLLIN`/`EPOLLOUT`/`EPOLLERR`/
  `EPOLLHUP`/`EPOLLRDHUP` plus `EPOLLET`/`EPOLLONESHOT`; the wire record is
  the packed 12-byte `EpollEvent` (`u32 events`, `u64 data`). Only live
  per-task target fds 3..10 are accepted (console fds 1/2 and fd 0 rejected),
  interests are keyed by shared description rather than path, epoll nesting is
  rejected and epoll descriptors report no readiness other than `POLLNVAL`.
  Select accepts only the 24-byte three-bitmap block (`nfds` 0..=64, bits at
  or above `nfds` ignored), rejects any invalid requested fd with `-1` without
  writing the block, returns the sum of ready bits across sets, lacks
  `fd_setsize > 64`/signal masks, and reports `exceptfds` only from
  `POLLERR`/`POLLHUP`. Blocking waits share the global `POLL_WAIT` FIFO and
  `epoll_ctl`/`wait` and select do not support descriptors beyond the initial
  eight-fd task table.
- **Process, descriptor and user-mode scope:** syscalls 51-54
  (`SYS_PIPE2`/`SYS_PSELECT`/`SYS_PPOLL`/`SYS_EPOLL_PWAIT`), open-time
  `O_NONBLOCK`, `F_GETPIPE_SZ`/`F_SETPIPE_SZ` and `F_SETFL` `O_NONBLOCK` on
  non-epoll descriptions are supported over the existing Phase 18-23
  descriptor/readiness model. There are still no signals, job control, shared
  memory, threads, sockets, fd passing, `dup3`, `close_range`, `F_DUPFD`, file
  locking or other `F_SETFL` flags, mutable environments or
  `setuid`/`setgid`. `fork` deep-copies the whole 2 MiB user window eagerly
  (no copy-on-write, demand paging or ASLR); `exec` loads only immutable initrd
  ELFs (`nano-user`, `nano-helper`, `nano-cat`) and tmpfs files remain
  data-only. Each task has fixed fds 3..10, the system a fixed 64-description
  table and eight task slots; offsets are 32-bit. Kernel first-fit heap and
  single-threaded ring-3 free-list heap have fixed initial capacity; strict
  round-robin scheduling, 10 ms tick, 16 KiB kernel stacks, FIFO/timed wait
  queues, sleeping/timed-lock mutex, orphan reaper and tagged PIDs remain; the
  user window is 2 MiB with four stack pages, a guard page and per-segment
  W^X/NX.
- **Inherited storage/tmpfs limits:** persistent snapshots use only the
  primary-master LBA28 ATA PIO path, eight fixed 320-sector slots with a
  160 KiB payload cap, CRC32 integrity, superblock backup recovery and no
  journaling or authenticated checksums; `store format` is kernel/shell-only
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
  33). See `docs/phase16-report.md` through `docs/phase23-report.md` for
  additional retained limitations.

## 5. Verification summary

| Check | Command | Result |
| --- | --- | --- |
| Build | `powershell -ExecutionPolicy Bypass -File scripts/build.ps1` | PASS, both ISOs produced; `dist/phase24-build.log` |
| Unit tests | `cargo test -p nano-image-builder --release` | PASS 9/9; `dist/phase24-unit.log` |
| Acceptance | `powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` | PASS 12/12 cases; `dist/phase24-acceptance.log` |
| Canonical serials | QEMU with 2 MiB `-DiskPath` on Legacy BIOS, Modern BIOS, Modern UEFI | `PHASE24 SELFTEST PASS` with 27/27 checks; `dist/phase24-serial-*.txt` |

Phase 24 is closed with both independent editions and ISO images verified,
documentation updated and fresh Phase 24 evidence captured under `dist/`.
