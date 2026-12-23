# Nano OS - Phase 20 report

## 1. Objective

Phase 20 adds anonymous pipes to the ring-3 process runtime on top of the
shared open-file-description model from Phases 18 and 19, while keeping both
Nano OS editions (Legacy i686/BIOS Multiboot2 and Modern x86-64/BIOS+UEFI
Limine revision 6) building and booting from their ISO images.

The concrete scope delivered was:

- Anonymous pipes with a bounded 1,024-byte ring: at most eight live pipes
  (`MAX_PIPES = 8`, `PIPE_BUFFER_SIZE = 1024`), each with separate read and
  write open-file descriptions sharing one `Pipe` slot and separate read/write
  wait queues.
- Syscall 45 `SYS_PIPE(flags, out_pointer)`: flags `PIPE_CLOEXEC = 1` and
  `PIPE_NONBLOCK = 2`; writes two `u32` descriptors (read, write) to an 8-byte
  writable user buffer; returns `0` or `-1`.
- Blocking and nonblocking semantics: blocking readers sleep while the ring is
  empty with writers; EOF (`0`) after the last writer closes once buffered
  bytes drain; nonblocking empty reads return `-1`; blocking writers sleep only
  when the ring is completely full; writes larger than the free ring space
  transfer a partial count immediately; nonblocking full writes return `-1`;
  writes with no readers fail as broken pipes (`-1`); state changes and final
  end releases wake the appropriate wait queue.
- `fcntl` extensions: `F_GETFL` reports `O_NONBLOCK = 32` along with the access
  mode and `O_APPEND`; `F_SETFL = 4` accepts only `O_NONBLOCK` on pipe
  descriptions and rejects other flags or non-pipe descriptions.
- Descriptor sharing and inheritance across `fork`, `spawn` and `exec` using the
  existing shared-description rules, `PIPE_CLOEXEC` marking both new ends
  close-on-spawn/exec, and task-exit descriptor cleanup releasing pipe ends.
- Ring-3 wrappers, a `/bin/nano-cat pipes` probe (exit status 11), helper
  `pipeclosed` and `inherit pipewrite` modes, self-test check 23, updated
  `PHASE20 SELFTEST PASS/FAIL` markers and 23-check numbering.
- Version `0.20.0`, updated README, this report and fresh
  `dist/phase20-*` build/unit/acceptance/serial evidence, preserving all Phase
  19 files and `dist/phase19-*` artifacts untouched.

Everything remains `no_std`/`no_main` Rust; assembly is limited to entry,
context, interrupt, CPU and low-level I/O stubs. There are no new external
dependencies. The work does not add signals, job control, sockets, named FIFOs,
`poll`/`select`, threads, `setuid`/`setgid`, mutable environments or
copy-on-write/demand paging.

Status: **complete and verified**. The release build succeeded; image-builder
unit tests passed 9/9; `scripts/test.ps1 -SkipBuild` passed 12/12 QEMU cases
(exit code 33); Legacy BIOS, Modern BIOS and Modern UEFI each reported
`23/23` checks `PASS` and `PHASE20 SELFTEST PASS` with a 2 MiB ATA disk, and
the no-disk acceptance run also reported `PHASE20 SELFTEST PASS`.

## 2. What was implemented

### 2.1 Pipe objects and bounded rings

- **`Pipe` structure.** `kernel/core/src/user.rs` defines
  `Pipe { used, readers, writers, head, tail, len, data: [u8; PIPE_BUFFER_SIZE] }`
  with `PIPE_BUFFER_SIZE = 1024` and a static `PIPES: [Pipe; MAX_PIPES]` table
  of eight slots (`MAX_PIPES = 8`). `head`/`tail`/`len` are 16-bit indices and
  byte counts; `readers`/`writers` count live shared descriptions, not
  descriptor slots, so duplicated or inherited descriptors keep their end
  alive until the last description reference is released.
- **Wait queues.** Static `PIPE_READ_WAIT: [WaitQueue; MAX_PIPES]` and
  `PIPE_WRITE_WAIT: [WaitQueue; MAX_PIPES]` queues are created with the
  existing FIFO timed wait-queue implementation. `active_pipe_count()` scans
  the table under disabled interrupts and reports used slots.
- **Ring helpers.** `pipe_read_ready(index)` reports an unowned slot, buffered
  data (`len != 0`) or no writers (EOF). `pipe_write_ready(index)` reports an
  unowned slot, no readers (broken pipe) or free space (`len < 1024`). The
  `pipes()` accessor returns the static table under the caller's
  interrupt-disabled region.

### 2.2 Pipe read/write and blocking semantics

- **Read path.** `pipe_read(desc_index, destination, length)` validates the
  description/pipe index, increments `PIPE_READ_CALLS`, then loops with
  interrupts disabled: it copies `min(length, len)` bytes from `head` with
  wrap-around, advances `head`/decrements `len`, wakes `PIPE_WRITE_WAIT` and
  increments `PIPE_READ_BYTES` before returning the count. If the ring is empty
  and `writers == 0`, it increments `PIPE_EOF_READS` and returns `0` (after
  draining any buffered bytes first). If empty with writers and the read
  description has `O_NONBLOCK`, it increments `PIPE_WOULD_BLOCK` and returns
  `-1`; otherwise it sleeps with `task::wait_on(&PIPE_READ_WAIT[index],
  u32::MAX, ...)` and increments `PIPE_BLOCKED_READS` when it actually blocked.
- **Write path.** `pipe_write(desc_index, bytes)` validates the
  description/pipe index, increments `PIPE_WRITE_CALLS`, then loops with
  interrupts disabled: with `readers == 0` it increments `PIPE_BROKEN_WRITES`
  and returns `-1` (broken pipe); an empty slice returns `0`; if free space
  exists it copies `min(bytes.len(), free)` bytes at `tail` with wrap-around,
  updates `tail`/`len`, wakes `PIPE_READ_WAIT`, increments `PIPE_WRITE_BYTES`
  and returns the partial count. If the ring is completely full and the write
  description has `O_NONBLOCK`, it increments `PIPE_WOULD_BLOCK` and returns
  `-1`; otherwise it sleeps on `PIPE_WRITE_WAIT[index]` and increments
  `PIPE_BLOCKED_WRITES` when blocked. The readiness predicate re-checks after
  wake-ups, so a writer waiting on a full ring returns `-1` if the last reader
  closes before space appears.
- **Wake-up behavior.** Ring data writes wake blocked readers; ring reads free
  space and wake blocked writers; releasing the last writer description wakes
  blocked readers for EOF; releasing the last reader wakes blocked writers so
  they observe the broken pipe. Counters are `PIPE_CALLS`,
  `PIPE_READ_CALLS`, `PIPE_WRITE_CALLS`, `PIPE_READ_BYTES`,
  `PIPE_WRITE_BYTES`, `PIPE_BLOCKED_READS`, `PIPE_BLOCKED_WRITES`,
  `PIPE_EOF_READS`, `PIPE_BROKEN_WRITES` and `PIPE_WOULD_BLOCK`, all exposed
  through `Stats` and the `User pipes` diagnostic line.

### 2.3 Descriptor integration and lifecycle

- **File description kind.** `FileDescription` gains `KIND_PIPE = 3` alongside
  `KIND_INITRD = 1` and `KIND_TMPFS = 2`. A pipe read description stores
  `flags = O_RDONLY | extra`, a write description stores
  `flags = O_WRONLY | extra` (where `extra` is `O_NONBLOCK` for
  `PIPE_NONBLOCK`), `index` is the pipe slot, `handle` is
  `tmpfs::Handle::NONE` and `offset` stays zero. `SYS_READ`/`SYS_WRITE` route
  `KIND_PIPE` descriptions to `pipe_read`/`pipe_write` after the existing
  descriptor and buffer validation; access modes are enforced by the existing
  `readable()`/`writable()` checks.
- **Release accounting.** `release_description(index)` calls
  `pipe_end_release(index, flags)` when the last descriptor reference drops.
  `pipe_end_release` decrements `readers` for an `O_RDONLY` end or `writers` for
  an `O_WRONLY` end, wakes `PIPE_WRITE_WAIT` when readers reach zero and wakes
  `PIPE_READ_WAIT` when writers reach zero, then resets the slot to
  `Pipe::EMPTY` once both counts are zero. Because counts are per shared
  description, `dup`, `dup2`, `fork` and `spawn`/`exec` inheritance keep the
  pipe end alive, and closing or task-exit releasing the last description for
  an end produces EOF or broken-pipe behavior.
- **Inheritance and close-on-exec.** `PIPE_CLOEXEC` sets the per-descriptor
  `cloexec` flag on both new descriptors, so `spawn` inheritance skips both and
  `exec` closes both. Otherwise pipe descriptors follow the existing shared
  description rules across `fork` (same fd numbers, `cloexec` preserved,
  descriptions shared), `spawn` (non-close-on-spawn descriptors inherited,
  flag cleared) and task exit (`release_task_open_files` releases every
  descriptor once).

### 2.4 `SYS_PIPE` and `fcntl` extensions

- **`SYS_PIPE` (syscall 45).** `SYS_PIPE` validates that `flags` contains only
  `PIPE_CLOEXEC = 1` and/or `PIPE_NONBLOCK = 2` and that the 8-byte output
  buffer is user-writable (`user_writable(b, 8)`); otherwise it increments
  `INVALID_CALLS` and returns `-1`. With interrupts disabled it locates two
  free descriptor slots owned by the current task, finds an unused pipe slot,
  allocates a read description and a write description with `refs = 1`. If the
  second allocation fails it releases the first description, restores
  interrupts in the caller's previous state, counts an invalid call and
  returns `-1` (the pipe slot is still unused because the `Pipe` is initialized
  only after both descriptions exist). On success it initializes
  `Pipe { used: true, readers: 1, writers: 1, head: 0, tail: 0, len: 0, data: [0; 1024] }`,
  installs both `OpenFd` entries with the `PIPE_CLOEXEC` flag, writes the two
  `u32` fd values (read then write) with unaligned stores to the output buffer,
  increments `PIPE_CALLS`, restores interrupt state and returns `0`. Any
  missing free fd pair, exhausted pipe table or description allocation failure
  returns `-1` with `INVALID_CALLS` incremented.
- **`fcntl` commands.** Existing `F_GETFD = 1`, `F_SETFD = 2` and `F_GETFL = 3`
  are retained. `F_SETFL = 4` is added: it rejects any bits other than
  `O_NONBLOCK = 32` and rejects descriptions whose kind is not `KIND_PIPE`
  (incrementing `INVALID_CALLS` and returning `-1`); on valid pipe
  descriptions it replaces only the `O_NONBLOCK` bit while preserving access
  mode and `O_APPEND`. `F_GETFL` returns
  `flags & (O_ACCMODE | O_APPEND | O_NONBLOCK)`. Successful `fcntl` calls
  increment `FCNTL_CALLS`. `O_NONBLOCK` is not accepted as an `SYS_OPEN` flag
  (the existing `O_VALID` mask is unchanged); it is set by `PIPE_NONBLOCK` at
  pipe creation or by `F_SETFL` on an existing pipe description.
- **Pipe descriptors and seek.** `SYS_SEEK` rejects pipe descriptions through
  its existing kind check, and `SYS_READ`/`SYS_WRITE` retain their existing
  validation order (`MAX_WRITE = 4096`, readable/writable user buffers) before
  routing to the pipe paths.

### 2.5 Ring-3 wrappers, probe and self-test check 23

- **`kernel/user/src/runtime.rs`** adds `SYS_PIPE = 45`, `F_SETFL = 4`,
  `O_NONBLOCK = 32`, `PIPE_CLOEXEC = 1`, `PIPE_NONBLOCK = 2` and
  `pipe_flags(flags, &mut [u32; 2]) -> i64` wrapping `SYS_PIPE`; `fcntl`
  documentation now covers `F_GETFL` (`O_APPEND`/`O_NONBLOCK`) and `F_SETFL`.
- **`kernel/user/src/cat.rs`** adds `check_pipes()`, selected by
  `/bin/nano-cat pipes` (exit status 11), printing
  `[cat] pipes: blocking/nonblocking ring, fork/spawn transfers, EOF/broken wakeups, cloexec and fcntl ok`.
  The probe verifies:
  1. Invalid `SYS_PIPE` flags and a null output buffer are rejected; creation
     returns fds 3 and 4; `F_GETFL` reports `O_RDONLY`/`O_WRONLY`; (matched
     default `F_GETFD` 0); reading the write end and writing the read end
     fail.
  2. Blocking read: a forked child closes its read end, sleeps 8 ticks, writes
     `pipe!` and exits 30; the parent closes its write end and blocks in
     `read`, receives the data, then observes `0` EOF after the child closes
     its write end and reaps status 30.
  3. Blocking write and ring wrap: the parent fills all 1,024 bytes, forks a
     child that sleeps 8 ticks then reads 512 bytes and exits 32; the parent's
     second 512-byte write blocks until space is freed, then the parent reads
     the wrapped 1,024 bytes and verifies `0xA5` then `0x5A` ordering before
     closing and observing EOF.
  4. Nonblocking and `fcntl`: `PIPE_NONBLOCK` reports `O_NONBLOCK` on both
     ends, empty nonblocking read fails, nonblocking write/read transfer one
     byte, `F_SETFL(0)` clears `O_NONBLOCK`, a full 1,024-byte ring causes a
     nonblocking write to fail, `F_SETFL(O_NONBLOCK | O_APPEND)` and
     `F_SETFL(0x100)` are rejected while flags stay unchanged; closing the last
     reader makes a write fail as broken pipe.
  5. Bounded partial write and wrap isolation: an oversized 1,025-byte
     nonblocking write returns 1,024; 600 bytes + 200-byte read + 600-byte
     wrapping write + 1,000-byte read verifies order; four simultaneous
     nonblocking pipes allocate fds 3..10, a fifth creation fails, and each
     pipe reads back its own pattern.
  6. `PIPE_CLOEXEC`: both new fds report `FD_CLOEXEC`; spawn of
     `/bin/nano-helper pipeclosed` verifies fds 3/4 are rejected by
     `fcntl`/`read`/`write` and exits 3.
  7. Spawn inheritance: a child inherits a pipe writer (closing its read end),
     the parent closes its own writer, blocks in read, receives `spawn` after
     the helper sleeps 5 ticks and exits 3, then sees EOF.
  8. Blocked writer broken-pipe wake-up: the parent fills the ring, forks a
     child that sleeps 8 ticks then closes the last read end and exits 34; the
     parent closes its read end and blocks in write, which wakes and returns
     `-1` when the child closes the reader, then closes and reaps status 34.
- **`kernel/user/src/helper.rs`** adds `pipeclosed` (checks both pipe ends at
  fds 3 and 4 were skipped by `spawn`, prints a failure line and exits 4 on
  mismatch, otherwise exits 3) and the `inherit pipewrite` mode (sleeps 5 ticks,
  writes `spawn` to the inherited write fd and exits 3 so task-exit cleanup
  produces EOF for the parent).
- **`kernel/core/src/user.rs`** adds `run_pipe_selftest()`: it snapshots
  `stats()` and descriptor state, spawns `/bin/nano-cat pipes` with
  `spawn_path_args`, joins with a 3000-tick bound, checks the child finished,
  was reaped and exited with status 11, requires exact deltas
  `pipe_calls == 11`, `pipe_read_calls == 16`, `pipe_write_calls == 17`,
  `pipe_read_bytes == 3775`, `pipe_write_bytes == 5823`, EOF reads 3, broken
  writes 2, would-block 2, at least one blocked read and one blocked write,
  `active_pipe_count() == 0`, zero active fds/descriptions, peak descriptions
  at least 8 and an empty valid tmpfs, then prints the `[23/23] anonymous pipes`
  line.
- **`kernel/core/src/selftest.rs`** invokes `run_pipe_selftest()` after check
  22 and includes it in the final result; all check labels use `/23`.
  `kernel/core/src/shell.rs` prints `PHASE20 SELFTEST PASS/FAIL` and the
  updated `selftest` help text mentioning anonymous pipe checks.

### 2.6 Version, acceptance harness and repository documentation

- **Version and banners.** Version `0.20.0` in `Cargo.toml`, `Cargo.lock`,
  `kernel/core/src/lib.rs`, `ramfs.rs` (`/etc/version` and `/etc/motd`),
  `user.rs` (`VERSION=0.20.0`), `framebuffer.rs`, `boot.rs`, both kernel
  entry points and the three user programs' version checks. The boot banner
  prints `Phase 20 - anonymous pipes with blocking/nonblocking byte rings, EOF
  and broken-pipe wakeups`.
- **Diagnostics.** `Stats` and the `user` command add the `User pipes` line
  reporting active pipes out of 8, 1,024-byte ring capacity, pipe/read/write
  calls, read/write bytes, blocked reads/writes, EOF reads, broken writes and
  would-block count. `User fds` now includes `O_NONBLOCK`-related `fcntl`
  counts in its cumulative totals.
- **Acceptance harness.** `scripts/test.ps1` is updated to Phase 20:
  version/banner strings `0.20.0` / Phase 20, `/23` check numbering,
  `PHASE20 SELFTEST PASS`, the exact check 23 line, and updated `User fds`,
  `User fork`, `User pipes` and check 20-22 expectations. It still runs the
  same 12 QEMU cases (three main disk configurations, the no-disk selftest,
  keyboard and mouse cases, Legacy reboot persistence and Modern UEFI
  corruption/recovery).
- **Documentation.** `README.md` and this report document the pipe model,
  syscall 45, `fcntl` extensions, probe/check 23, measured sizes/hashes/logs
  and limitations. Source doc comments in `user.rs`, `selftest.rs`,
  `runtime.rs`, `cat.rs` and `helper.rs` describe the new paths.
- **Preservation.** Phase 19 reports, files and `dist/phase19-*` evidence
  were left untouched.

## 3. Measured results

Artifacts from the verified Phase 20 release build (`scripts/build.ps1`):

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 1,007,616 bytes (492 image sectors) |
| `dist/NanoOS-Modern.iso` | 9,422,848 bytes (4,601 image sectors) |
| `nano-kernel-legacy` (i686 ELF) | 265,856 bytes |
| `nano-kernel-modern` (x86-64 ELF) | 291,568 bytes |
| `nano-user` (i686 ELF) | 19,168 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 61,676 bytes |
| `nano-user` (x86-64 ELF) | 15,264 bytes |
| `nano-helper` (x86-64 ELF) | 16,824 bytes |
| `nano-cat` (x86-64 ELF) | 57,800 bytes |
| `dist/phase20-build.log` | 6,626 bytes |
| `dist/phase20-unit.log` | 2,530 bytes |
| `dist/phase20-acceptance.log` | 17,128 bytes |
| `dist/phase20-serial-legacy-bios.txt` | 19,286 bytes |
| `dist/phase20-serial-modern-bios.txt` | 22,752 bytes |
| `dist/phase20-serial-modern-uefi.txt` | 24,799 bytes |

Image hashes:

```text
NanoOS-Legacy.iso  SHA-256 E74014B9ABD2E6D9E5BF3287832674FE44AE4735BC93882EEA63938BB9CBDA02
NanoOS-Modern.iso  SHA-256 B5B36A4DEFE37A8AAEF30769403D39E331EAA2DF8D904A3BD253EFC666C09D7C
```

The embedded initrd totals **93,425 bytes on Legacy** (19,168 + 12,520 +
61,676 + 54 + 7) and **89,949 bytes on Modern** (15,264 + 16,824 + 57,800 +
54 + 7).

Comparison with Phase 19:

| Metric | Phase 19 | Phase 20 | Difference |
| --- | --- | --- | --- |
| Legacy ISO | 999,424 B | 1,007,616 B | +8,192 B |
| Modern ISO | 9,414,656 B | 9,422,848 B | +8,192 B |
| Legacy kernel | 257,664 B | 265,856 B | +8,192 B |
| Modern kernel | 283,376 B | 291,568 B | +8,192 B |
| i686 `nano-user` | 19,168 B | 19,168 B | 0 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 57,580 B | 61,676 B | +4,096 B |
| x86-64 `nano-user` | 15,264 B | 15,264 B | 0 B |
| x86-64 `nano-helper` | 16,824 B | 16,824 B | 0 B |
| x86-64 `nano-cat` | 53,704 B | 57,800 B | +4,096 B |
| Embedded initrd (Legacy) | 89,329 B | 93,425 B | +4,096 B |
| Embedded initrd (Modern) | 85,853 B | 89,949 B | +4,096 B |
| Legacy BIOS serial log | 18,666 B | 19,286 B | +620 B |
| Modern BIOS serial log | 22,134 B | 22,752 B | +618 B |
| Modern UEFI serial log | 24,179 B | 24,799 B | +620 B |

The kernel growth carries the eight `Pipe` rings (8 x 1,024 bytes of data
plus bookkeeping), wait-queue arrays, `SYS_PIPE`/`F_SETFL` handling,
blocking/nonblocking ring logic, pipe counters/diagnostics and check 23;
`nano-cat` grew for `check_pipes()` and its ring-3 wrapper usage, while
`nano-user` and `nano-helper` ELF sizes did not change.

Additional measured results from the fresh Phase 20 logs:

- **Build and unit tests:** release build succeeded with no warnings from
  Nano OS sources (only the known `core` future-incompatibility notice);
  `cargo test -p nano-image-builder --release` passed **9/9**, `0 failed`.
- **Acceptance:** `scripts/test.ps1 -SkipBuild` passed **12/12** QEMU cases
  with exit code 33, ending with `=== All Phase 20 tests passed ===`, and
  reported `PASS: primary superblock at LBA 0 was repaired to match backup LBA
  1.`
- **All three main disk configurations** (Legacy BIOS, Modern BIOS, Modern
  UEFI) reported **23/23** checks `PASS` and `PHASE20 SELFTEST PASS`. The
  deterministic check 23 line on all three was:

  ```text
  [23/23] anonymous pipes    : PASS (ring-3 probe exit 11, 11 pipe, 16 read/17 write calls, 3775 B read/5823 B written, 2 blocked reads, 2 blocked writes, 3 EOF reads, 2 broken writes, 2 would-block, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  ```

  The probe printed:

  ```text
  [cat] startup: argc=2 argv=[/bin/nano-cat, pipes]
  [cat] pipes: blocking/nonblocking ring, fork/spawn transfers, EOF/broken wakeups, cloexec and fcntl ok
  ```

  Checks 20-22 retained their results under `/23` numbering:

  ```text
  [20/23] persistent store     : PASS (CRC32 0xcbf43926, ATA 4096 sectors, slots 8, snapshots 63/106 B, verify ok, restore a/b ok, corrupt payload rejected, backup recovered, ring-3 probe exit 7, save 6 load 4 verify 5 delete 4 status 2, format denied, store 4 save/4 load, tmpfs empty)
  [21/23] shared descriptors  : PASS (ring-3 probe exit 9, fds 3..10, 5 dup, 2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  [22/23] fork and exec        : PASS (ring-3 probe exit 10, 3 fork, 1 exec, 2 failed exec rolled back, 3 fds inherited by fork, 1 cloexec closed on exec, descriptors 0/0 active, tmpfs empty, reaped)
  ```

  The probes also printed the retained lines `[cat] fds: shared
  descriptions, dup/dup2/fcntl, spawn inheritance, cloexec, 8-fd limit ok`,
  `[helper] exec probe: pid, arg, startup vectors, cloexec close and shared
  kept offset ok` and `[cat] forkexec: deep-copied address spaces, shared
  descriptors, failed-exec rollback, exec replacement and cloexec ok`.
- **No-disk acceptance case:** the dedicated Legacy BIOS run printed
  `Disk        : none detected on the primary IDE channel`,
  `Store       : unavailable; tmpfs snapshots remain in-memory only`,
  `[cat] store: no ATA disk, save/load/verify/delete rejected, format denied`,
  `[20/23] persistent store     : PASS (CRC32 0xcbf43926, no ATA disk: kernel
  ops skipped, ring-3 probe exit 7, save 2 load 1 verify 1 delete 1 status 1,
  format denied, tmpfs empty)`, the same check 21-23 results,
  `PHASE20 SELFTEST PASS`, `Snapshot    : none (0 bytes), 3 saved, 6 restored,
  3 discarded`, `User store  : no ATA disk (0), 0/8 slots, 2 save, 1 load, 1
  verify, 1 delete, 1 status, 1 format denied (syscalls 34-39)`,
  `User fds    : 0 open fds, 0 active shared descriptions (peak 8 of 64), 5
  dup, 2 dup2, 46 fcntl, 5 inherited, 3 close-on-spawn skipped; fds 3..10`,
  `User fork   : 6 fork, 1 exec, 2 failed exec, 9 descriptors inherited by
  fork, 1 close-on-exec closed; deep-copied address spaces keep PIDs across
  exec` and `User pipes  : 0 active of 8 (1024 B ring each), 11 pipe, 16 read
  (3775 B), 17 write (5823 B), 2 blocked reads, 2 blocked writes, 3 EOF reads,
  2 broken writes, 2 would-block`.
- **Persistence across reboot (Legacy BIOS, same 2 MiB image):** boot 1
  printed `Store formatted: 8 slots x 320 sectors, primary and backup
  superblocks written`, `tmpfs file written: /persist (7 bytes)`, `Snapshot
  'keep1' saved: 62 bytes, CRC32 0xbd85187d, slot 0`, `Snapshot 'keep1'
  verified: slot 0, 62 bytes, CRC32 0xbd85187d, saved 851364996` and `Total: 1
  of 8 slots used, 62 B; generation 2, primary+backup superblocks valid`.
  Boot 2 printed `Store       : formatted, generation 2, 1/8 named snapshots,
  62 B stored`, verified and loaded `keep1` (`62 bytes, CRC32 0xbd85187d;
  live tmpfs replaced`), reported `tmpfs /persist (7 bytes): phase20`,
  `Total: 1 entries (0 dirs, 1 files, 0 unlinked-open), 7 bytes; heap 1 nodes,
  7 B capacity`, `Snapshot    : none (0 bytes), 0 saved, 1 restored, 0
  discarded`, deleted `keep1` to `(no snapshots)` and ended at `Total: 0 of 8
  slots used, 0 B; generation 3, primary+backup superblocks valid`.
- **Corruption and recovery across boots (Modern UEFI, same 2 MiB image):**
  boot 1 saved `keep1` (62 B, CRC32 `0xa93ea53e`, slot 0) and `keep2` (57 B,
  CRC32 `0xc067a302`, slot 1), ending at `Total: 2 of 8 slots used, 119 B;
  generation 3, primary+backup superblocks valid`. After flipping payload
  byte 20 of slot 0, boot 2 reported `Store       : formatted, generation 3,
  2/8 named snapshots, 119 B stored`, printed `Store verify 'keep1' failed:
  integrity check failed (CRC32 or snapshot structure)`, verified `keep2`
  (`slot 1, 57 bytes, CRC32 0xc067a302`), printed `Store load 'keep1' failed:
  integrity check failed (CRC32 or snapshot structure)`, left tmpfs at `Total:
  0 entries ...`, deleted `keep1` and ended at `Total: 1 of 8 slots used, 57 B;
  generation 4, primary+backup superblocks valid`. After zeroing LBA 0, boot
  3 printed `Store       : formatted, generation 4, 1/8 named snapshots, 57 B
  stored; recovered from backup superblock` and `Counters    : 0 format, 0
  save, 0 load, 0 verify, 0 delete, 0 corrupt, 0 I/O errors, 1 backup
  recoveries`, verified and deleted `keep2` (ending at `Total: 0 of 8 slots
  used, 0 B; generation 5, primary+backup superblocks valid`), and the harness
  confirmed LBA 0 matched LBA 1 byte-for-byte with magic `N17STORE`.
- **`ramfs` catalog:** 5 files, 3 executables with totals `93425 bytes`
  (Legacy) and `89949 bytes` (Modern); the file sizes matched the ELF sizes in
  the table above.
- **`tmpfs` summary after the disk self-test (all three main configurations):**
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity`, `Limits      : path <= 256 B, component <= 64 B, file <= 65536
  B, mode mask 0777, ids <= 65534`, `Mounts      : 3 active policy entries,
  longest-prefix matching (run 'mounts')`, `Peaks       : 13 nodes, 65600 B
  capacity; 59 data growths` and `Snapshot    : none (0 bytes), 3 saved, 10
  restored, 3 discarded`. `mounts` reported 3 entries and `Total: 3 mount(s),
  8 slot(s)`; `store` reported `Store       : formatted, generation 9, 0/8
  named snapshots, 0 B stored; recovered from backup superblock` and `Counters
  : 1 format, 4 save, 4 load, 6 verify, 4 delete, 2 corrupt, 0 I/O errors, 1
  backup recoveries`.
- **`user` counters on all three main disk configurations:** identical
  deterministic `User tmpfs  : 0 live nodes (0 dirs, 0 files, 0 unlinked-open,
  0 B stored, 0 B capacity, 64 KiB cap), 49 create, 26 mkdir, 26 rmdir, 8
  rename, 3 truncate, 68 file writes (254 bytes), 70 seek, 46 unlink`;
  `User meta   : 42 stat, 22 chmod, 0 chown, 6 utimens`;
  `User mounts : 3 active policy entries, 0 mount changes, 10 mount_get`;
  `User snap   : none (0 B), 2 save, 4 restore, 2 discard`;
  `User store  : formatted (9), 0/8 slots, 6 save, 4 load, 5 verify, 4 delete,
  2 status, 1 format denied (syscalls 34-39)`;
  `User fds    : 0 open fds, 0 active shared descriptions (peak 8 of 64), 5
  dup, 2 dup2, 46 fcntl, 5 inherited, 3 close-on-spawn skipped; fds 3..10`;
  `User fork   : 6 fork, 1 exec, 2 failed exec, 9 descriptors inherited by
  fork, 1 close-on-exec closed; deep-copied address spaces keep PIDs across
  exec`;
  `User pipes  : 0 active of 8 (1024 B ring each), 11 pipe, 16 read (3775 B),
  17 write (5823 B), 2 blocked reads, 2 blocked writes, 3 EOF reads, 2 broken
  writes, 2 would-block`; and `User initrd : 5 files (3 executables), 95 open,
  72 read (536 bytes), 126 close, 71 brk (last 0x20100000, 28 heap pages
  mapped, 28 released)`. `User ELF` reported `19168 + 12520 + 61676` bytes on
  Legacy and `15264 + 16824 + 57800` bytes on Modern. `User ABI`/`User launch`
  values vary slightly between boots and editions (for example observed Legacy
  132 writes / 14 yield / 29 wait_status versus Modern BIOS 133 writes / 10
  yield / 25 wait_status, and differing PIDs and clock values).
- **Earlier checks remain passing:** checks 1-22 were retained or renumbered
  to `/23`; all 23 checks report `PASS` on the three main disk configurations.
- RTC timestamps, COM1 IRQ counts and boot addresses vary between boots, as
  expected; the deterministic assertions are those in `scripts/test.ps1` and
  the canonical serial logs saved under `dist/phase20-serial-*.txt`.

## 4. Known limitations

- **Pipe scope:** only anonymous, in-kernel ring pipes exist. There are at most
  eight live pipes (`MAX_PIPES = 8`), each with a fixed 1,024-byte ring and no
  runtime resize (`F_GETPIPE_SZ`/`F_SETPIPE_SZ`), no named FIFOs, sockets,
  `socketpair`, `poll`/`select`/`epoll`, asynchronous/signal-driven I/O, `splice`,
  `tee`, `vmsplice`, `pipe2`, or descriptor passing. Writes larger than the
  free ring space return the immediate partial count instead of retrying until
  the whole buffer is written; a write blocks only when the ring is completely
  full and fails nonblocking on a full ring. Pipes hold at most 1,024 bytes
  each and are reset when both end-description counts reach zero; there is no
  `pipe` file-system entry, permission/owner metadata or priority/bandwidth
  control.
- **Descriptor and process model scope:** each task still has a fixed
  eight-descriptor table (fds 3..10) and the system a fixed 64-description
  table; `fcntl` supports only `F_GETFD`, `F_SETFD` (`FD_CLOEXEC`), `F_GETFL`
  (access mode plus `O_APPEND`/`O_NONBLOCK`) and `F_SETFL` (`O_NONBLOCK` on
  pipe descriptions only, with other flags or non-pipe descriptions rejected).
  There is no `F_DUPFD`, file locking, `F_SETFD` bits other than
  `FD_CLOEXEC`, open-time `O_NONBLOCK`, `dup3` or `close_range`. Offsets remain
  32-bit. `fork` still deep-copies the complete 2 MiB user window eagerly with
  no copy-on-write, demand paging or ASLR; `exec` loads only immutable initrd
  ELFs (`nano-user`, `nano-helper`, `nano-cat`); tmpfs files remain data-only.
  There are still no signals, job control, shared memory, threads, mutable
  environments, `setuid`/`setgid` or dynamic task tables beyond eight slots.
- **Inherited storage/tmpfs limits:** the persistent store, tmpfs, mount
  policy, metadata and platform scope remain as in Phases 16/17: polled
  primary-master LBA28 ATA PIO only, eight fixed 320-sector snapshot slots with
  160 KiB payload cap, no journaling/checksum authentication or automatic
  save/load; volatile heap-backed tmpfs with path <= 256 B, component <= 64 B,
  file <= 64 KiB, eight mount entries; immutable data-only initrd as the lower
  layer; 16-bit uid/gid and RTC-second timestamps.
- **Platform verification:** verified only under QEMU TCG 11.1.0 on Legacy
  BIOS, Modern BIOS and Modern UEFI x64 (with and without a raw 2 MiB IDE
  disk); no real hardware, KVM, real ATA/SATA/AHCI, Secure Boot or USB testing.
  Legacy QEMU does not expose NX or an auxiliary mouse, so its NX probe is
  skipped and `Mouse : not detected` while synthetic decoder tests run. See
  `docs/phase16-report.md`, `docs/phase17-report.md`, `docs/phase18-report.md`,
  `docs/phase19-report.md` and earlier reports for additional retained
  limitations.

## 5. Verification summary

| Check | Command | Result |
| --- | --- | --- |
| Build | `powershell -ExecutionPolicy Bypass -File scripts/build.ps1` | PASS, both ISOs produced; `dist/phase20-build.log` |
| Unit tests | `cargo test -p nano-image-builder --release` | PASS 9/9; `dist/phase20-unit.log` |
| Acceptance | `powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` | PASS 12/12 cases; `dist/phase20-acceptance.log` |
| Canonical serials | QEMU with 2 MiB `-DiskPath` on Legacy BIOS, Modern BIOS, Modern UEFI | `PHASE20 SELFTEST PASS` with 23/23 checks; `dist/phase20-serial-*.txt` |

Phase 20 is closed with both independent editions and ISO images verified,
documentation updated, fresh Phase 20 evidence captured and no git commits
performed.
