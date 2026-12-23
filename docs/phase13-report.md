# Nano OS - Phase 13 report

## 1. Objective

Phase 13 implemented the writable-storage and user-runtime items left open by
Phase 12 within a bounded, testable scope: a writable RAM overlay above the
immutable initrd, extended file syscalls, a shrinkable per-process heap, a
shared ring-3 runtime with a small heap allocator, an extended `/bin/nano-cat`
probe, and the corresponding self-test, shell diagnostics, acceptance script,
version and documentation updates:

- Embed a fixed writable tmpfs overlay in the kernel: eight static slots, each
  holding a flat case-sensitive absolute path of up to 64 bytes and at most 512
  bytes of data, stored in static BSS without using kernel heap or frames. The
  initrd remains the immutable lower layer and tmpfs paths may never shadow
  initrd entries.
- Extend `SYS_OPEN` (14) with `O_WRONLY`, `O_RDWR`, `O_CREAT`, `O_TRUNC` and
  `O_APPEND`; initrd entries still accept only exactly `O_RDONLY`. Extend
  `SYS_WRITE` (1) so descriptors 3..6 can write to tmpfs files, and add
  `SYS_SEEK` (19) with signed 32-bit offsets and `SEEK_SET`/`SEEK_CUR`/
  `SEEK_END`, plus `SYS_UNLINK` (20) for closed tmpfs files.
- Make `SYS_BRK` (18) shrinkable as well as growable: shrinking unmaps and
  frees every page above the new page-rounded break and counts the released
  pages; a later growth maps fresh zeroed pages.
- Add a shared ring-3 runtime (`kernel/user/src/runtime.rs`) compiled into all
  three user programs, providing syscall wrappers, console/formatting helpers
  and a strict-LIFO bump allocator (`Heap`) on top of `brk` that returns
  trailing pages when the most recent block is freed.
- Extend `/bin/nano-cat` into a full tmpfs, heap shrink/regrow and allocator
  probe while keeping the initrd read/EOF/close checks and the Phase 12
  negative checks.
- Bump the system to 0.13.0, extend the self-test from 17 to 18 checks with
  `[18/18] writable tmpfs`, update checks 12 and 17, add the `tmpfs` shell
  command, update the acceptance script, README and this report.

The two targets and boot paths remain independent:

| Image | Architecture | Firmware / boot protocol |
| --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 | BIOS / Multiboot2 (Limine 12.11.3) |
| `NanoOS-Modern.iso` | x86-64 | BIOS and UEFI x64 / Limine protocol (revision 6) |

## 2. What was implemented

### 2.1 Writable tmpfs overlay (`tmpfs.rs`)

- New `kernel/core/src/tmpfs.rs` owns the writable overlay. Its public limits
  are `MAX_FILES = 8`, `MAX_FILE_BYTES = 512` and `MAX_PATH = 64`.
- The storage is `static mut FILES: [File; 8]` in BSS. Each `File` contains
  `used`, `path_len`, a 64-byte `path` buffer, a `u16` `len` and a 512-byte
  `data` buffer (580 bytes before padding, about 4.6 KiB for the table). No
  kernel heap allocation or physical frame is used when files are created,
  written, truncated or removed.
- `valid_path` requires a non-empty path of at most 64 bytes starting with `/`
  and containing no NUL byte. Paths are exact and case-sensitive and there are
  no directories, mounts, permissions or timestamps.
- `find` returns the index of an existing used slot by exact path comparison.
  `create` rejects invalid paths, duplicate paths, paths already present in
  `ramfs` (no initrd shadowing) and a full table, and returns the first unused
  slot. `remove` clears `used`, `path_len` and `len`. `length` and `bytes`
  expose the live size and data view of a used slot. `truncate` sets `len` to
  zero.
- `write_at(index, offset, data)` rejects offsets greater than 512 and unused
  slots. It computes how many bytes fit in `512 - offset`; a count of zero
  (full file or zero-length write) returns `Some(0)`. If `offset` is past the
  current length, the gap is zero-filled; the bytes are copied at the offset,
  the length is extended if needed and the number of bytes actually stored is
  returned. Writes at offset 512 therefore store nothing and succeed with 0,
  while offsets above 512 fail.
- `validate()` disables interrupts, resets the table, runs `validate_inner`
  (create, duplicate and initrd-shadow rejection, second create on another
  slot, remove and double-remove rejection, `length`/`bytes` checks, write at
  0, in-place overwrite, truncate, write at 4 producing a zero-filled gap,
  write at 508 with a 4-byte input storing only 2 bytes and reaching exactly
  512, a write at 512 returning 0, an offset-513 write returning `None`, and
  remove), resets the table again and restores the interrupt flag. It leaves
  the overlay empty.
- `print_status()` snapshots the used entries into a small stack array with
  interrupts disabled, then prints the heading
  `Writable tmpfs (RAM overlay; read-only initrd stays immutable)`, a path/byte
  table and the totals line `Total: N files, M bytes (8 slots x 512 B max; flat
  paths, unlink only when closed)`. It backs the new `tmpfs` shell command.
- Mutating entry points are called from system-call context with interrupts
  disabled; the shell and validation paths save/disable/restore interrupts
  around table access. `SYS_SPAWN_PATH` continues to resolve executables only
  through `ramfs::lookup`, so nothing in tmpfs can be executed.

### 2.2 Open flags, file write, seek and unlink

- `sys_open` validates flags with `a & !O_VALID == 0` where `O_VALID` covers
  `O_RDONLY = 0`, `O_WRONLY = 1`, `O_RDWR = 2`, `O_CREAT = 4`, `O_TRUNC = 8`
  and `O_APPEND = 16`. Access mode above `O_RDWR` is rejected, as is
  `O_TRUNC` or `O_APPEND` combined with `O_RDONLY`. Empty or over-64-byte
  paths and invalid user pointer ranges are rejected.
- A descriptor slot is chosen as the first of the four per-task entries whose
  owning tagged PID differs from the caller's current PID, returning file
  descriptors 3..6.
- Path resolution order: an exact initrd catalog match requires flags to be
  exactly `O_RDONLY` (any other flag is rejected and counted invalid);
  otherwise an existing tmpfs file is opened, and `O_TRUNC` truncates it and
  increments `TRUNCATE_CALLS`; otherwise `O_CREAT` creates a new tmpfs file and
  increments `CREATE_CALLS`; otherwise the open fails. `O_CREAT` on an existing
  tmpfs file simply opens it without a create count. `O_TRUNC` on a path that
  did not exist yet is satisfied by creation at length zero and does not
  increment the truncate counter.
- The opened entry records the kind (initrd or tmpfs), index, open flags and a
  zero initial offset. `open` increments `OPEN_CALLS`.
- `SYS_WRITE` still handles fds 1 and 2 as COM1 writes (with the existing
  4096-byte argument limit) and returns the byte count. For other descriptors
  it requires a live tmpfs descriptor, a writable access mode (`O_WRONLY` or
  `O_RDWR`) and length at most 4096; otherwise it returns `-1` and counts an
  invalid call. The user buffer is validated as before. The write offset is
  the descriptor offset, or the current tmpfs file length when `O_APPEND` is
  set. `tmpfs::write_at` is called with that offset; the descriptor offset is
  updated to `offset + written`, and `FILE_WRITE_CALLS` increments by one and
  `FILE_WRITE_BYTES` by the bytes actually stored (not the requested length).
  The return value is the stored count, so it can be 0 when the file is full.
- `SYS_READ` now requires a readable descriptor (`O_RDONLY` or `O_RDWR`),
  copies from either the initrd catalog slice or the live tmpfs bytes view at
  the descriptor offset, advances the offset by the copied count and returns
  the count (0 at EOF or for a zero-length read). Writes to initrd or
  read-only descriptors and reads from write-only descriptors are rejected.
- `SYS_SEEK` (19) accepts fd 3..6, reads the 32-bit argument `b` as a signed
  two's-complement offset (`b as u32 as i32 as i64`), requires whence 0
  (`SEEK_SET`, base 0), 1 (`SEEK_CUR`, base = current descriptor offset) or 2
  (`SEEK_END`, base = current file length), and adds base and offset with
  overflow checking. Results outside `0..=file_len` for initrd or
  `0..=512` for tmpfs are rejected (including negative results with `-1`), as
  are invalid fds and unknown whence values. On success the new offset is
  stored and returned and `SEEK_CALLS` increments. Seeking does not extend a
  file; it may move up to offset 512 in tmpfs so a following write can create
  a zero-filled gap.
- `SYS_UNLINK` (20) validates the path, rejects initrd entries and missing
  paths, and checks `tmpfs_in_use(index)`: any descriptor entry in any slot
  owned by a non-empty, non-finished task (the task-table state filter ignores
  slots with no PID and finished tasks) blocks removal. Only a closed tmpfs
  file can be removed; on success the slot is cleared, `UNLINK_CALLS`
  increments and the call returns 0.
- `SYS_CLOSE` clears the descriptor and returns 0. Descriptor entries remain
  keyed by the generation-tagged PID, so stale entries from an exited task are
  not visible to a new task reusing the slot.
- New counters and last-value fields were added to the user stats struct:
  `CREATE_CALLS`, `TRUNCATE_CALLS`, `FILE_WRITE_CALLS`, `FILE_WRITE_BYTES`,
  `SEEK_CALLS`, `UNLINK_CALLS` and `HEAP_PAGES_RELEASED`. They feed the
  `User tmpfs`, `User initrd` and `[18/18]` diagnostics.

### 2.3 Shrinkable and growable `brk`

- `SYS_BRK` (18) still returns the current page-aligned break for argument 0,
  rounds nonzero targets up to 4 KiB with overflow checking, accepts targets in
  `USER_HEAP_BASE..USER_HEAP_LIMIT` (`0x2010_0000..0x201FA000`), returns the
  rounded break unchanged when it equals the current break, and counts invalid
  calls for rejected values.
- Growth is the Phase 12 path: each page is allocated, zeroed, mapped
  writable and non-executable in the caller's active root, a failure rolls
  back all pages mapped by that call, and only a fully successful growth
  updates the task break, `LAST_BRK` and `HEAP_PAGES_MAPPED`.
- Shrinking (`rounded < current`) walks pages from `rounded` up to `current`:
  each mapped page is unmapped from the caller's root through
  `paging::unmap_user_page`, its physical frame is returned with
  `paging::deallocate_frame`, and the released count increases. The task break
  and `LAST_BRK` are set to the rounded value, `HEAP_PAGES_RELEASED` is
  incremented by the released page count and the rounded break is returned.
  Both paging backends issue `invlpg` when unmapping from the active root.
- Because every later growth goes through `map_new_page`, any regrown page is
  freshly allocated and explicitly zeroed before it is mapped, so stale heap
  contents do not reappear after shrink and regrow.

### 2.4 Shared ring-3 runtime and LIFO allocator

- New `kernel/user/src/runtime.rs` is included by `nano-user`, `nano-helper`
  and `nano-cat` as `mod runtime;`. It defines syscall numbers 1..20 (including
  `SYS_SEEK = 19` and `SYS_UNLINK = 20`), `PAGE_SIZE = 4096`, the `O_*` open
  flags, `SEEK_SET`/`SEEK_CUR`/`SEEK_END`, and the architecture-specific
  `syscall3(number, a, b, c) -> i64` wrapper: `int 0x80` with
  `rax/rdi/rsi/rdx` on x86-64 and `eax/ebx/ecx/edx` on i686, where 64-bit
  results are reassembled from `edx:eax`.
- Runtime helpers: `exit(code) -> !`, `yield_now`, `write(fd, bytes)`,
  `write_bytes` (fd 1), `write_str`, `write_u64`, `write_i64`, `write_hex`,
  typed `open(flags, path)`, `read(fd, buffer)`, `close(fd)`,
  `seek(fd, offset, whence)`, `unlink(path)`, `current_brk()` and `brk(addr)`.
  Formatting helpers are 64-bit clean on both targets. `nano-user`,
  `nano-helper` and `nano-cat` now use this runtime for their syscall and
  output helpers (`nano-user` keeps a small local `write_usize` wrapper).
- `Heap` is a copyable bump allocator on top of `SYS_BRK` with
  `MAX_BLOCKS = 16`. `Heap::new()` queries the current break, requiring a
  positive page-aligned value; `alloc(size, align)` rejects zero size,
  non-power-of-two alignment and a full block stack, aligns the bump cursor,
  calls `brk` to round the mapped end up one or more pages only when the new
  block crosses it, records the block start and size and returns the aligned
  pointer. `bytes_in_use`, `brk_end`, `base` and `live_blocks` expose its
  state.
- `free_last(pointer, size)` accepts only the block returned by the most
  recently successful `alloc`. It pops that block, rolls the bump cursor back
  to its start, computes the page-rounded keep address (at least `base`), and
  if it is below the mapped end calls `brk(keep)` to shrink the mapping and
  return the trailing pages to the frame allocator. Out-of-order frees and
  mismatched pointer/size pairs are rejected without modifying state. Memory
  is zero on first use but is not re-zeroed when a freed region is reused.

### 2.5 `/bin/nano-cat` probe

- `nano-cat` continues to be one of the three embedded initrd executables
  (program id 2 and `/bin/nano-cat`); its ELF grew from 8,788 to 14,556 bytes
  on i686 and from 8,976 to 14,704 bytes on x86-64 because it now links the
  shared runtime and carries the tmpfs/heap/allocator probes. `/etc/motd` and
  `/etc/version` now carry 0.13.0 while keeping their 54-byte and 7-byte
  lengths.
- `check_initrd` opens `/etc/motd` read-only, reads it, verifies EOF on a
  second read, closes it and checks the prefix `Nano OS 0.13.0 initrd`. It then
  rejects a missing open, writable/truncate/append opens of the initrd file,
  unlink of the initrd file, an unknown open flag `0x40`, and bad read, close,
  seek and write descriptors before printing the motd line.
- `check_tmpfs` first calls `_ = unlink("/tmp/cat-probe")` to remove a stale
  file from an interrupted earlier run. It then creates `/tmp/cat-probe` with
  `O_RDWR|O_CREAT|O_TRUNC`, writes `hello tmpfs`, reads it back, seeks with
  `SEEK_END` and offset `-5`, overwrites `WORLD`, and checks the length is 11.
  It seeks to 500 and writes 20 bytes, expecting 12 stored and length 512,
  then writes `X` and expects 0, reads four bytes at offset 100 to verify the
  zero-filled gap, checks head contents `hello WORLD`, `SEEK_CUR` (`5` from
  offset 11 gives 16), and rejects `seek(513, SET)`, `seek(-1, SET)` and
  whence 7. It rejects unlinking while its descriptor is open, checks an empty
  console write returns 0, closes, reopens read-only, reads 512 bytes (head and
  `0x41` tail persisted), gets EOF and rejects a write. It reopens with
  `O_WRONLY|O_TRUNC`, checks a read on a write-only descriptor is rejected,
  closes and verifies the length is 0. It then opens `O_WRONLY|O_APPEND`,
  writes `tail` (4) and `-end` (4), closes, opens `O_RDWR|O_APPEND`, seeks to
  0, writes `go` (2) and verifies the 10-byte contents are `tail-endgo`,
  proving append ignores the seek and the descriptor offset ends at the
  appended position. Finally it unlinks the closed file, rejects a second
  unlink and a reopen, creates `/tmp/cat-two` in the reused slot, writes
  `reuse`, closes, unlinks and rejects reopening it.
- `check_heap` queries the base break, grows three pages, verifies zero on
  each first byte, writes patterns `0xA5`/`0x5A`/`0xC3` on each page and
  `0x3C` on the last byte, and rejects a `brk` of base + 4 MiB. It shrinks to
  base, verifies the query, regrows one page and reads zero, writes `0x7E` and
  reads it back, then shrinks again. The runtime `Heap` test then allocates
  5000 bytes with alignment 16 (checking alignment and that `brk_end` becomes
  base + two pages), allocates 32 bytes with alignment 8 (no overlap with the
  first block), verifies data at the start/end of both blocks, verifies
  non-LIFO free of the first block is rejected, frees the second and first
  blocks in LIFO order, checks `brk_end`, `current_brk` and `bytes_in_use`
  returned to base/zero, allocates 16 bytes at alignment 16 and verifies the
  returned pointer equals base, frees it and checks the break again.
- `nano-cat` prints `[cat] /etc/motd: ...`, `[cat] tmpfs: ...`,
  `[cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok;
  shrink/regrow ok`, `[cat] runtime: heap allocator LIFO blocks ok, pages
  released` and exits with status 5; any failed expectation prints
  `[cat] FAIL: ...` and exits with status 4.
- `nano-helper` now uses the shared runtime too. `nano-user` keeps its
  existing lifecycle checks, adds `seek`/`unlink`/missing-tmpfs negative
  probes, shrink/regrow-zero and second-shrink checks, the runtime `Heap` test
  (128-byte and 2048-byte blocks, alignment, data, non-LIFO rejection, LIFO
  releases back to `heap_base`), and prints
  `[user] heap: grew 3 pages at 537919488, zeroed and pattern ok;
  shrink/regrow and allocator ok`.

### 2.6 Self-test checks 12, 17, 18 and status output

- The self-test chain in `selftest.rs` now runs 18 checks; checks 1..11 and
  13..16 are unchanged in behavior and their printed lines now use `/18`.
- **Check 12 (`[12/18] user mode`)** keeps the Phase 12 requirements (ring-3
  ELF, four exits, named helper spawn/wait status 3, embedded helper, child
  status 7, non-reaping `wait_status`, orphan reaping, at least ten rejected
  calls, etc.) and raises the heap thresholds to at least five `brk` calls,
  four mapped heap pages and one released page. The main program's commands
  account for the observed `heap 5 pages/5 released`; the line now includes
  `heap 5 pages/5 released`.
- **Check 17 (`[17/18] initrd ramfs`)** validates `ramfs::validate()` and
  spawns `/bin/nano-cat` by path. It keeps the requirements of exit status 5,
  at least one open, two reads, one close, four `brk` calls and three mapped
  heap pages (the extended probe accounts for `file open/read/close 8/9/8,
  heap 7 pages`); check 18 additionally checks the released-page count.
- **Check 18 (`[18/18] writable tmpfs`)** first requires `tmpfs::validate()`
  and an empty overlay (`count() == 0`, `total_bytes() == 0`). It then spawns
  `/bin/nano-cat` by path and requires exit status 5, the slot joined,
  finished and reaped, at least two creates, one truncate, six file writes,
  30 file-write bytes, eight seeks, two unlinks and five released heap pages,
  plus an empty overlay after the probe (no files, zero bytes). It prints
  `PASS (create 2, truncate 1, writes 8/43 B, seek 12, unlink 2, heap
  released 7 pages, overlay empty, reaped)` on success, ending the run with
  `PHASE13 SELFTEST PASS`.
- `User tmpfs` in `user::print_status()` prints the live file count out of
  eight, the 512-byte per-file limit, and the cumulative create, truncate,
  file-write/byte, seek and unlink counters. `User initrd` now also reports
  mapped/released heap pages, and `User pages` mentions the shared runtime.

### 2.7 Version, shell, scripts and documentation

- Cargo manifests/lockfile and kernel version strings were bumped to 0.13.0:
  `nano-core` `VERSION`, the initrd `/etc/motd` and `/etc/version`, the boot
  banner (`Nano OS 0.13.0 ...`), the framebuffer console title and the
  `info`/`version` output.
- `shell.rs` adds the `tmpfs` command (calls `tmpfs::print_status()`), updates
  the `user`/`selftest`/`ramfs` help text and adds the `tmpfs` help line
  (`writable RAM overlay on the initrd (8 slots x 512 B, unlink when
  closed)`). The self-test wrapper prints `PHASE13 SELFTEST PASS/FAIL`.
- `scripts/test.ps1` is now the Phase 13 acceptance test: banner, version
  0.13.0, `PHASE13 SELFTEST PASS`, 18-check prefixes, the `tmpfs` command in
  the full serial sequence (`selftest, ramfs, tmpfs, display, keyboard,
  input, mouse, clock, user, uptime, tasks, yield, sleep, exit`), the `tmpfs`
  heading and `Total: 0 files, 0 bytes` expectation, updated 0.13.0 motd/cat
  expectations, check 17/18 text, `[cat] tmpfs`/`[cat] runtime` lines,
  heap `5 pages/5 released`, updated keyboard help expectations, and
  `All Phase 13 tests passed` / `Phase 13 test(s) failed`.
- `README.md` was updated for Phase 13: milestone, tmpfs/syscall/heap/runtime
  descriptions, 18-check sample output, commands table, shell samples (including
  `ramfs`/`tmpfs` output), acceptance description, repository layout, boot
  descriptions, implementation notes, measured results, limitations and the
  Phase 14 recommendation. This report is new.

## 3. Files touched

- Modified: `Cargo.toml`, `Cargo.lock`, `kernel/core/src/lib.rs`,
  `kernel/core/src/ramfs.rs`, `kernel/core/src/user.rs`,
  `kernel/core/src/selftest.rs`, `kernel/core/src/shell.rs`,
  `kernel/core/src/boot.rs`, `kernel/core/src/framebuffer.rs`,
  `kernel/user/src/main.rs`, `kernel/user/src/helper.rs`,
  `kernel/user/src/cat.rs`, `kernel/legacy/src/main.rs`,
  `kernel/modern/src/main.rs`, `scripts/test.ps1`, `README.md`.
- New: `kernel/core/src/tmpfs.rs`, `kernel/user/src/runtime.rs`,
  `docs/phase13-report.md`.
- Regenerated: `dist/NanoOS-Legacy.iso`, `dist/NanoOS-Modern.iso`,
  `dist/phase13-acceptance.log` and the three fresh `dist/serial-*.txt` logs.
- No changes were needed in `scripts/build.ps1`, `scripts/run-qemu.ps1`,
  `kernel/core/build.rs` or the image builder sources; the existing build
  script already compiles the three user binaries and embeds them.

## 4. Verification

### 4.1 Build and unit tests

`powershell -ExecutionPolicy Bypass -File scripts/build.ps1` completed with
exit code 0 and produced both ISOs and all eight ELFs (two kernels and three
user programs for each target). The build log contained only the known
future-incompatibility warning about the `core` package built through
`-Z build-std`; no new compiler warnings appeared.

`cargo test -p nano-image-builder --release` passed all 9 unit tests (exit
code 0).

### 4.2 Acceptance matrix

`powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` ran the
six QEMU cases after the final `scripts/test.ps1` update and reported
`=== All Phase 13 tests passed ===` (6/6, exit code 0):

| Case | Edition / firmware | Input under test | Result |
| --- | --- | --- | --- |
| 1 | Legacy / BIOS | COM1 command sequence | PASS, exit 33 |
| 2 | Modern / BIOS | COM1 command sequence | PASS, exit 33 |
| 3 | Modern / UEFI x64 | COM1 command sequence | PASS, exit 33 |
| 4 | Legacy / BIOS | PS/2 keyboard via monitor `sendkey` | PASS, exit 33 |
| 5 | Modern / BIOS | PS/2 keyboard via monitor `sendkey`, then `mouse` | PASS, exit 33 |
| 6 | Modern / BIOS | PS/2 mouse moves/click via monitor, then `mouse` | PASS, exit 33 |

The first three cases sent `selftest`, `ramfs`, `tmpfs`, `display`, `keyboard`,
`input`, `mouse`, `clock`, `user`, `uptime`, `tasks`, `yield`, `sleep` and
`exit`, and verified all eighteen self-test lines, `PHASE13 SELFTEST PASS`, the
updated `nano-user` motd/heap lines, `[cat]` tmpfs/heap/runtime output,
`[17/18]` and `[18/18]` pass lines, the `ramfs` catalog, the `tmpfs` heading
and empty total, the `User ELF`, `User launch`, `User initrd`, `User tmpfs`
and `User faults` lines, the protection probes (NX skipped on Legacy), the
task table (`PID`, `Parent`), and no `SELFTEST FAIL`.

### 4.3 Self-test results

All eighteen checks passed on Legacy/BIOS, Modern/BIOS and Modern/UEFI. Key
Phase 13 check lines from the fresh Modern/BIOS serial log:

```text
  [8/18] wait queue          : PASS (blocked 3 ticks, 1 wakeup, per-task join, sleeping mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed)
  [10/18] display windows    : PASS (1280x800 @ 32 bpp, 3 windows, 116x45 console, 4 then 0 redraws, pixel ok, pointer/focus ok, key edit ok)
  [11/18] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 2391 TX by IRQ4, 2391 THRE interrupts, 0 pending)
  [user] /etc/motd: Nano OS 0.13.0 initrd (ramfs): 5 files, 3 executables
  [user] heap: grew 3 pages at 537919488, zeroed and pattern ok; shrink/regrow and allocator ok
  [helper] ring-3 helper program (id 1), rodata/data ok
  [user] spawn_path /bin/nano-helper: status=3 reaped
  [helper] ring-3 helper program (id 1), rodata/data ok
  [user] helper pid=1541 status=3
  [user] child entered: arg=1
  [user] child pid=1797, exiting with code 7
  [user] wait_status before reap=7
  [user] child pid=1797 wait status=7
  [user] wait_status after reap=-1
  [user] orphan parent: child pid=2053 exiting with code 9
  [12/18] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 44 writes, 45 syscalls, 15 rejected, helper+child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, named spawn ok, files 1/2/1, heap 5 pages/5 released, orphan reaped)
  [13/18] mouse input        : PASS (3-byte decode, buttons, overflow, queue ok)
  [14/18] wall clock         : PASS (2026-12-19 14:05:45 CMOS RTC, boot latch correlated, resync ok, subsecond 380 ms, 64-bit tick 238)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x4 ip 0x20000680 addr 0x20200000, exit status -15
  [15/18] user fault handling : PASS (ring-3 #PF vector 14, error 0x4, ip 0x20000680, addr 0x20200000, status -15, user access, address ok, reaped)
  [user] protect: writing read-only rodata
  [FAULT] ring-3 task 'user-prot-rodata' terminated: vector 14 error 0x7 ip 0x20000384 addr 0x20002040, exit status -15
  [user] protect: reading stack guard page
  [FAULT] ring-3 task 'user-prot-guard' terminated: vector 14 error 0x4 ip 0x2000030b addr 0x201fa000, exit status -15
  [user] protect: executing NX data page
  [FAULT] ring-3 task 'user-prot-nx' terminated: vector 14 error 0x15 ip 0x20002030 addr 0x20002030, exit status -15
  [16/18] user protections   : PASS (rodata write blocked, guard page 0x201fa000 blocked, NX data blocked)
  [cat] /etc/motd: Nano OS 0.13.0 initrd (ramfs): 5 files, 3 executables
  [cat] tmpfs: create/write/seek/truncate/append/read/unlink ok (512 B cap)
  [cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok; shrink/regrow ok
  [cat] runtime: heap allocator LIFO blocks ok, pages released
  [17/18] initrd ramfs       : PASS (5 files, 3 executables, lookup ok, named spawn exit 5, file open/read/close 8/9/8, heap 7 pages, reaped)
  [cat] /etc/motd: Nano OS 0.13.0 initrd (ramfs): 5 files, 3 executables
  [cat] tmpfs: create/write/seek/truncate/append/read/unlink ok (512 B cap)
  [cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok; shrink/regrow ok
  [cat] runtime: heap allocator LIFO blocks ok, pages released
  [18/18] writable tmpfs     : PASS (create 2, truncate 1, writes 8/43 B, seek 12, unlink 2, heap released 7 pages, overlay empty, reaped)
PHASE13 SELFTEST PASS
```

The orphan parent's PID line and the child's first line are printed by
concurrent tasks and may interleave on the serial port; the fresh Modern BIOS
and Modern UEFI runs printed `orphan parent: child pid=  [user] child entered:
arg=1` followed by `2053 exiting with code 9`, while the Legacy run printed
them un-interleaved. The acceptance script matches the stable prefixes; this is
expected concurrent output, not lost data.

Legacy/BIOS reported the expected platform differences:

```text
  [8/18] wait queue          : PASS (blocked 2 ticks, 1 wakeup, per-task join, sleeping mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed)
  [10/18] display console     : PASS (VGA text 80x25, cell ok)
  [11/18] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 1506 TX by IRQ4, 1506 THRE interrupts, 0 pending)
  [12/18] user mode          : PASS (ring 3 ELF, int 0x80, exit 0, 44 writes, 45 syscalls, 15 rejected, helper+child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, named spawn ok, files 1/2/1, heap 5 pages/5 released, orphan reaped)
  [14/18] wall clock         : PASS (2026-12-19 14:05:37 CMOS RTC, boot latch correlated, resync ok, subsecond 560 ms, 64-bit tick 156)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x5 ip 0x20000694 addr 0x20200000, exit status -15
  [15/18] user fault handling : PASS (ring-3 #PF vector 14, error 0x5, ip 0x20000694, addr 0x20200000, status -15, user access, address ok, reaped)
  [user] protect: writing read-only rodata
  [FAULT] ring-3 task 'user-prot-rodata' terminated: vector 14 error 0x7 ip 0x20000450 addr 0x20002034, exit status -15
  [user] protect: reading stack guard page
  [FAULT] ring-3 task 'user-prot-guard' terminated: vector 14 error 0x4 ip 0x200003ec addr 0x201fa000, exit status -15
  [16/18] user protections   : PASS (rodata write blocked, guard page 0x201fa000 blocked, NX data not advertised (skipped))
  [17/18] initrd ramfs       : PASS (5 files, 3 executables, lookup ok, named spawn exit 5, file open/read/close 8/9/8, heap 7 pages, reaped)
  [18/18] writable tmpfs     : PASS (create 2, truncate 1, writes 8/43 B, seek 12, unlink 2, heap released 7 pages, overlay empty, reaped)
PHASE13 SELFTEST PASS
```

Modern/UEFI matched Modern/BIOS on the fault, protection, ramfs and tmpfs paths
(`error 0x4` fault probe at `0x20200000`, `error 0x7` rodata at `0x20002040`,
`error 0x4` guard at `0x201fa000`, `error 0x15` NX at `0x20002030`, check 17
`8/9/8` with 7 heap pages, check 18 `create 2, truncate 1, writes 8/43 B, seek
12, unlink 2, heap released 7 pages`, `PHASE13 SELFTEST PASS`) and differed
only in run-to-run counters: check 12 `47 syscalls`, check 10 `7 then 0
redraws`, check 14 `subsecond 170 ms, 64-bit tick 217`.

### 4.4 Feature evidence

- **Writable tmpfs kernel-side validation:** check 18 called
  `tmpfs::validate()` on all three configurations and it passed, covering
  creation, duplicate and initrd-shadow rejection, removal and double-remove
  rejection, in-place writes, zero-filled gaps, truncation, the 512-byte cap,
  zero stored bytes at the cap, out-of-range offsets and the empty table
  before and after. The `tmpfs` shell command printed
  `Writable tmpfs (RAM overlay; read-only initrd stays immutable)` with the
  empty total `0 files, 0 bytes (8 slots x 512 B max; flat paths, unlink only
  when closed)` on all three fresh runs because the probes clean up after
  themselves.
- **Tmpfs operations from ring 3:** check 18's spawned `nano-cat` exercised
  create (2), truncate (1), file writes (8 calls, 43 stored bytes), seek (12
  successful calls), unlink (2) and left the overlay empty; `User tmpfs`
  cumulative counters after the self-tests were `0 of 8 files (512 B max
  each), 4 create, 2 truncate, 16 file writes (86 bytes), 24 seek, 4 unlink`
  on all three. The write-byte total reflects stored bytes: the full-file
  write in the probe returned 0 and added 0 bytes, while the capacity-clipped
  write stored 12 of the 20 requested bytes, and the append sequence stored
  `tail` (4) + `-end` (4) + `go` (2) = 10 bytes as `tail-endgo`.
- **Initrd immutability and no shadowing:** `nano-cat` rejected writable,
  `O_TRUNC` and `O_APPEND` opens of `/etc/motd`, unlink of `/etc/motd`, the
  unknown flag `0x40` and bad descriptors; `nano-user` rejected opening a
  missing tmpfs path and a closed descriptor seek. `tmpfs::create` rejects
  `/etc/motd`; `spawn_path` still resolved only the three initrd executables.
  Check 17 still required `file open/read/close 8/9/8, heap 7 pages` and the
  cumulative `User initrd` line reported `5 files (3 executables), 17 open, 20
  read (1258 bytes), 17 close, 40 brk (last 0x20100000, 19 heap pages mapped,
  19 released)`. The open/read/close counts include the main program's motd
  read plus both `nano-cat` probes; the released-page count equals the mapped
  pages because both probes shrink their heaps back to base and the runtime
  allocator frees its trailing pages.
- **Heap shrink and regrow:** the main program and both `nano-cat` runs grew
  three pages, verified zero fill and patterns, rejected out-of-range growth,
  shrank to base and regrew one page that read back zero, then shrank again;
  `[cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok;
  shrink/regrow ok` and the main program's
  `heap: grew 3 pages at 537919488, zeroed and pattern ok; shrink/regrow and
  allocator ok` were printed on all three configurations. `User initrd`
  reported 19 mapped and 19 released heap pages across the self-test, and
  check 18 additionally observed 7 released pages in its own `nano-cat` run.
- **Shared runtime allocator:** both `nano-user` and `nano-cat` printed their
  allocator success lines after strict-LIFO behavior, alignment, data
  integrity, block-stack rejection and break restoration checks; the helper
  binaries built and ran through the same runtime module. The embedded ELF
  sizes printed by `User ELF` were `14888 + 12520 + 14556` on Legacy and
  `15088 + 12640 + 14704` on Modern.
- **Regression of earlier checks:** checks 1-11 and 13-16 passed on all three
  configurations with the same evidence as Phase 12 apart from shifted IPs in
  the rebuilt ELFs: fault-probe IP `0x20000694` on Legacy and `0x20000680` on
  Modern; rodata probe IP `0x20000450`/`0x20000384`; guard probe IP
  `0x200003ec`/`0x2000030b`; NX probe error `0x15` at `0x20002030` on Modern
  with NX skipped on Legacy. The PS/2 keyboard and mouse acceptance cases,
  the display/keyboard/input/clock/tasks/yield/sleep commands, FIFO/timeout/
  lock-timeout/generation/reparent checks, COM1 RX/TX and RTC resync all
  remained PASS with the fresh counts below.
- **Fault containment and reaping:** every probe terminated only its own
  ring-3 task with status `-15` and was reaped; `User faults` showed 3
  terminated on Legacy and 4 on Modern, with the last entry being the final
  executed probe (guard on Legacy: error `0x4`, IP `0x00000000200003ec`, CR2
  `0x00000000201fa000`; NX on Modern: error `0x15`, IP and CR2
  `0x0000000020002030`). `User task` showed the live `user` command reaped at
  slot 3 on Modern (slot 2 on Legacy) with exit status 0.

### 4.5 Measured consumption and timing

Artifacts from the verified build:

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 886,784 bytes |
| `dist/NanoOS-Modern.iso` | 9,295,872 bytes |
| `nano-kernel-legacy` (ELF) | 144,312 bytes |
| `nano-kernel-modern` (ELF) | 165,824 bytes |
| `nano-user` (i686 ELF) | 14,888 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 14,556 bytes |
| `nano-user` (x86-64 ELF) | 15,088 bytes |
| `nano-helper` (x86-64 ELF) | 12,640 bytes |
| `nano-cat` (x86-64 ELF) | 14,704 bytes |
| `dist/serial-legacy-bios.txt` | 13,371 bytes |
| `dist/serial-modern-bios.txt` | 16,834 bytes |
| `dist/serial-modern-uefi.txt` | 18,959 bytes |

The embedded initrd totals 42,025 bytes on Legacy and 42,493 bytes on Modern
(sum of the three ELFs plus the 54-byte `/etc/motd` and 7-byte
`/etc/version`). Relative to Phase 12:

| Metric | Phase 12 | Phase 13 | Difference |
| --- | --- | --- | --- |
| Legacy ISO | 874,496 B | 886,784 B | +12,288 B |
| Modern ISO | 9,287,680 B | 9,295,872 B | +8,192 B |
| Legacy kernel | 132,024 B | 144,312 B | +12,288 B |
| Modern kernel | 157,632 B | 165,824 B | +8,192 B |
| i686 `nano-user` | 14,872 B | 14,888 B | +16 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 8,788 B | 14,556 B | +5,768 B |
| x86-64 `nano-user` | 15,072 B | 15,088 B | +16 B |
| x86-64 `nano-helper` | 12,640 B | 12,640 B | 0 B |
| x86-64 `nano-cat` | 8,976 B | 14,704 B | +5,728 B |
| Legacy log | 12,282 B | 13,371 B | +1,089 B |
| Modern BIOS log | 15,745 B | 16,834 B | +1,089 B |
| Modern UEFI log | 17,871 B | 18,959 B | +1,088 B |

The kernel growth comes from the new tmpfs module and static table
(about 4.6 KiB of BSS plus code), the extended open/write/seek/unlink paths,
the shrink branch of `brk`, the updated self-test and diagnostics. The ISO
growth is in 4 KiB/8 KiB image-alignment steps around the larger kernels and
`nano-cat` ELF. The static tmpfs table itself does not consume heap or frame
allocator entries at runtime.

Headless wall time measured with a PowerShell stopwatch around
`scripts/run-qemu.ps1` (single sample on this host, not a benchmark; includes
QEMU startup/shutdown and OVMF firmware for UEFI):

| Configuration | Boot + `exit` | Boot + full command sequence |
| --- | --- | --- |
| Legacy / BIOS | 2.81 s | 6.37 s |
| Modern / BIOS | 3.93 s | 8.73 s |
| Modern / UEFI | 8.08 s | 12.45 s |

The full sequence now runs `selftest`, `ramfs`, `tmpfs`, `display`,
`keyboard`, `input`, `mouse`, `clock`, `user`, `uptime`, `tasks`, `yield`,
`sleep`, `exit`; it creates sixteen ring-3 tasks on Modern (fifteen on Legacy,
where the NX probe is skipped): during the self-test the main program plus its
named helper, embedded helper and child (4), the orphan-reaping parent and
child (2), the fault-test task (1), the protection probes (3 Modern / 2
Legacy) and two `nano-cat` tasks for checks 17 and 18 (2), then the `user`
command runs the main program plus its named helper, embedded helper and
child again (4). Three runs (self-test main, fault-test task and `user`
command main) include a 20-tick sleep. The timing sample is not a kernel
performance benchmark and single-sample variation of a few tenths of a second
is comparable to the Phase 12-to-13 changes.

Additional measured counters from the fresh Phase 13 serial logs:

- Display refresh at `display`: Modern BIOS `14 frames, 74 row redraws, 229
  rows skipped`, console `cursor 23,44 scrolls 183`; Modern UEFI `13 frames,
  78 row redraws, 208 rows skipped`, `scrolls 201`. The `display windows`
  self-test measured `4 then 0` redraws on Modern BIOS and `7 then 0` on
  Modern UEFI with `pixel ok, pointer/focus ok, key edit ok`; Legacy reported
  `VGA text 80x25, cell ok`.
- Serial input at `input` on all three configurations: `44 serial bytes, 0
  keyboard bytes`; wait queue `6 blocks, 6 wakeups (0 from timer polls)`; RX
  ring `44 bytes received by IRQ4, 0 dropped`. TX: Legacy `6346 queued, 6346
  sent by THRE IRQ, 0 polled, 4080 THRE interrupts, 0 pending, high water
  123`; Modern BIOS and UEFI `8050 queued, 8050 sent by THRE IRQ, 0 polled,
  5624 THRE interrupts, 0 pending, high water 123`. Every transmit byte took
  the THRE IRQ path; no fallback polling occurred.
- Serial self-test check 11: `9 RX bytes, 2391 TX by IRQ4, 2391 THRE
  interrupts, 0 pending` on both Modern configurations, and `9 RX bytes, 1506
  TX by IRQ4, 1506 THRE interrupts, 0 pending` on Legacy.
- Wait-queue self-test check 8: blocked 3 ticks on Modern BIOS and UEFI and 2
  ticks on Legacy, 1 wakeup, with `per-task join, sleeping mutex ok, FIFO ok,
  timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed`.
- User-mode self-test check 12: `44 writes`, `15 rejected invalid calls`,
  syscall total 45 on Legacy and Modern BIOS and 47 on Modern UEFI; `named
  spawn ok, files 1/2/1, heap 5 pages/5 released` on all three. PIDs in the
  self-test were 2307/2308 (main), 1540/1541 (embedded helper), 1796/1797
  (child) and 2052/2053 (orphan child) on Legacy/Modern.
- Initrd/tmpfs self-test checks 17 and 18: check 17 reported `file
  open/read/close 8/9/8, heap 7 pages` and check 18 reported `create 2,
  truncate 1, writes 8/43 B, seek 12, unlink 2, heap released 7 pages, overlay
  empty` on all three.
- Cumulative `user` command counters: Legacy `96 write calls (2001 bytes), 8
  exit calls, 4 getpid, 5 yield, 2 sleep, 4 uptime`; Modern BIOS `97 write
  calls (2043 bytes), 8 exit calls, 4 getpid, 5 yield, 2 sleep, 4 uptime`;
  Modern UEFI the same with 6 yield calls and 2043 bytes. `User ELF` showed
  `14888 + 12520 + 14556` bytes on Legacy and `15088 + 12640 + 14704` on
  Modern, `63 invalid calls`, last pid 2819/2820. `User launch` showed `3
  spawn, 1 named spawn, 4 wait (last child pid 2052/2053, status 7)`, `8
  wait_status (last -1)` on Legacy and Modern BIOS and `9` on Modern UEFI,
  `11 arg` on Legacy and `12` on Modern, one `clock` (Legacy `851004337 s`,
  Modern BIOS `851004344 s`, UEFI `851004356 s`) and one `clock_ms`
  (`851004337300`, `851004344040`, `851004356780` ms). `User initrd` showed
  `5 files (3 executables), 17 open, 20 read (1258 bytes), 17 close, 40 brk
  (last 0x20100000, 19 heap pages mapped, 19 released)` on all three. `User
  tmpfs` showed `0 of 8 files (512 B max each), 4 create, 2 truncate, 16 file
  writes (86 bytes), 24 seek, 4 unlink` on all three. The live `user` command
  ran `pid=4099` on Legacy and `pid=4356` on Modern, helper `pid=2564/2565
  status=3`, child `pid=2820/2821`, and reaped at slot 2 (Legacy) / slot 3
  (Modern).
- Generation-tagged PIDs seen in `tasks`: `idle` 257, `shell` 258 and `gui`
  259 (slots 0, 1, 2, generation 1), parent 0. Final `tasks` dispatch
  counters: Legacy `334 timer entries, 238 context switches` (idle 81 runs,
  shell 90); Modern BIOS `508 timer entries, 450 context switches` (idle 46,
  shell 127, gui 199); Modern UEFI `496 timer entries, 450 context switches`
  (idle 45, shell 124, gui 199).
- RTC: latch taken at tick 0 on all three configurations. At `clock`: Legacy
  reported 3 RTC reads, 0 offset increases, wall time `.650` with offset
  `+0 s`, 64-bit ticks 265, epoch `851004338` and `851004338670 ms`; Modern
  BIOS reported 4 reads, 1 offset increase, `.100`, offset `+1 s`, ticks 410,
  epoch `851004347` and `851004347120 ms`; Modern UEFI reported 4 reads, 0
  offset increases, `.920`, offset `+0 s`, ticks 392, epoch `851004358` and
  `851004358940 ms`. Check 14 reported subsecond 560/380/170 ms and 64-bit
  ticks 156/238/217 on Legacy/Modern BIOS/Modern UEFI. No lagging reads or
  busy skips were observed, and the host date was 2026-12-19.
- Acceptance matrix: all six QEMU cases passed (QEMU exit 33, kernel reported
  successful boot, expected output verified, ending `All Phase 13 tests
  passed`); `cargo test -p nano-image-builder --release` passed 9/9; the build
  log contained only the known `core` future-incompatibility warning.

## 5. Implementation decisions and notes

- **Static overlay instead of dynamic storage:** the tmpfs table lives in BSS
  and never calls the kernel heap or frame allocator, keeping file operations
  bounded and independent of memory pressure. The trade-off is a hard limit of
  eight files with 64-byte paths and 512 bytes each; the limits are declared as
  constants and printed in diagnostics.
- **The initrd stays the read-only lower layer:** path resolution checks the
  initrd catalog first; an existing initrd path only opens with exactly
  `O_RDONLY` and can never be shadowed by `create` or removed by `unlink`.
  `SYS_SPAWN_PATH` resolves only ramfs entries, so tmpfs files are data files,
  not executable images.
- **Open semantics are deliberately simple:** there is no separate `creat` or
  `stat`. A missing path needs `O_CREAT`; `O_TRUNC` on an existing tmpfs file
  sets its length to zero during `open`; `O_APPEND` is recorded in the
  descriptor flags and applied by each `write`; `O_CREAT` on an existing tmpfs
  file just opens it. Rejecting `O_TRUNC`/`O_APPEND` with `O_RDONLY` prevents a
  read-only open from modifying data. Flags are validated as a bitmask, so
  unknown bits fail rather than being ignored.
- **Descriptor selection by PID:** each open scans the four per-slot entries
  for one whose owning PID is not the current tagged PID. This is the same
  stale-entry-isolation rule introduced in Phase 12 and requires no cleanup
  hook when a task exits without closing.
- **Write returns stored bytes:** writes past the 512-byte cap are clipped by
  `write_at`, which returns the number of bytes actually stored. A full file
  therefore accepts a write call and returns 0, while an offset beyond 512
  returns `-1`. `O_APPEND` resolves its offset from the live tmpfs length on
  each call and then records `offset + written` in the descriptor, so a
  subsequent read on the same descriptor starts at the end of the appended
  data. `FILE_WRITE_BYTES` counts stored bytes, not requested bytes.
- **Seek uses a signed 32-bit offset:** the syscall ABI passes all three
  arguments in registers and the i686 stub zero-extends the saved `ecx`; the
  kernel explicitly reinterprets the low 32 bits as `i32` before sign
  extending to `i64`, so both 32-bit and 64-bit callers can pass negative
  offsets in one register. Results are bounded by the initrd file length or
  tmpfs's 512-byte capacity; `seek` itself never changes file length, but
  moving to 512 in tmpfs lets a later write create a zero-filled gap up to
  that position.
- **Unlink requires a closed file:** `tmpfs_in_use` scans the descriptor
  tables and ignores entries whose owning slot is empty or finished, so a
  finished task that never closed its descriptors does not pin a tmpfs file
  forever. Live tasks, including the caller itself, do block unlink. There is
  no deferred-free or open-unlinked-file state; the probe explicitly tests the
  rejection and then unlinks after `close`.
- **Shrink is page-granular and eager:** `brk` works in whole 4 KiB pages.
  Shrinking unmaps and deallocates each page above the new break immediately;
  `unmap_user_page` issues `invlpg` when the root is active, so the unmap is
  effective before returning to ring 3. Growth always allocates fresh frames
  and `map_new_page` zeroes each page, which makes shrink/regrow zero-fill
  deterministic without a separate clearing pass. The frame allocator's hint
  logic then makes freed frames reusable.
- **Counter placement:** `FILE_WRITE_CALLS`/`FILE_WRITE_BYTES` live in the
  user stats alongside the other syscall counters, `TRUNCATE_CALLS` counts
  only an actual truncation of an existing tmpfs file, `CREATE_CALLS` counts
  only new tmpfs files, and `HEAP_PAGES_RELEASED` counts pages actually
  unmapped by shrinking `brk`. The self-test differences isolate each check's
  contribution.
- **Shared runtime without a libc:** each user binary is still a separate
  `no_std` crate target with its own `_start`; `runtime.rs` is included as a
  module by path and uses only `core`. The 64-bit return path on i686
  (`edx:eax`) preserves `clock_ms` and signed returns, and `write_hex` is
  64-bit clean on both targets. The allocator is intentionally a small LIFO
  bump allocator rather than a general `malloc`: it proves the shrink path and
  page-release accounting while keeping the runtime small and reviewable.
- **Test ordering and repeated probes:** `nano-cat` begins its tmpfs probe
  with a best-effort `unlink("/tmp/cat-probe")` so an interrupted earlier run
  cannot leave a stale slot that turns the next create into an open. Checks 17
  and 18 each spawn a fresh `nano-cat`, so the `User initrd`/`User tmpfs`
  cumulative counters include both probes; the main program runs its own
  negative probes and allocator test before spawning helpers.
- **Concurrent output interleaving:** the orphan-parent PID line and the
  child's first line are emitted by concurrent tasks and may interleave on the
  serial port (observed on the fresh Modern runs as `orphan parent: child pid=
  [user] child entered: arg=1` followed by `2053 exiting with code 9`). The
  acceptance script checks stable prefixes; this is expected behavior, not a
  fault.
- **Build warnings:** the only warning in the final build is the pre-existing
  `core` future-incompatibility notice from `-Z build-std`; verification runs
  produced no new warnings.

No build or runtime failures occurred during final verification. The
Legacy/BIOS `Mouse : not detected` condition is the same QEMU headless
limitation documented in earlier phases, not a Phase 13 regression.

## 6. Known limitations

- **Tmpfs is fixed and volatile:** eight static slots, at most 512 bytes per
  file, flat case-sensitive absolute paths of at most 64 bytes, no directory
  objects, mount points, permissions, ownership, timestamps, links, rename or
  atomic replace, and no dynamic growth or reclaim policy beyond emptying a
  slot. All contents are lost on reboot. The overlay uses about 4.6 KiB of
  static BSS regardless of use.
- **Tmpfs file semantics are minimal:** `O_TRUNC` only empties an existing
  tmpfs file on open; `O_APPEND` is applied per write; a file cannot be
  unlinked while any live task holds a descriptor, so there are no
  open-unlinked files or deferred deletion. A write is limited to a 4096-byte
  argument and clipped to the 512-byte capacity; a write starting at offset
  512 stores zero bytes and returns 0, and an offset above 512 fails. `seek`
  accepts only signed 32-bit offsets and whence values 0/1/2 and never extends
  a file; tmpfs offsets may move up to 512 so a later write can create a
  zero-filled gap.
- **Initrd is embedded and read-only:** five immutable entries in a static
  array; initrd paths accept only exactly `O_RDONLY`, and no creation, write,
  truncation, append, seek-based modification, unlink or rename is possible.
  Paths are exact and case-sensitive; only the five hard-coded paths resolve.
  The catalog is compiled into every kernel, so adding a file requires a
  rebuild, and `/bin` and `/etc` are naming conventions rather than real
  directories.
- **File descriptor model is small:** four descriptors per task slot (`3..6`),
  offsets held per descriptor, no `dup`, shared offsets, pipes, sockets or
  special files. Descriptor entries are tagged with the owning PID and are
  reusable after slot reuse; `read`/`write`/`seek`/`close` on fds `0..2` or
  `>= 7` are rejected (except the console `write` path for fds 1 and 2).
  `nano-cat` uses files and fds only through the shared `int 0x80` wrappers.
- **Heap shrink is page-granular; allocator is LIFO only:** `brk` rounds up to
  4 KiB and only changes mapping in whole pages; there is no `mmap`/`munmap`,
  no demand paging, no guard page between heap and stack beyond the fixed
  `0x201FA000` guard page, and no per-page user access beyond the existing
  RW/non-executable mapping. The runtime `Heap` tracks at most 16 live blocks,
  requires strict LIFO frees, does not re-zero reused freed memory, and has no
  coalescing or size-class recycling. Freed pages return to the frame
  allocator only when the top block is freed and the break can shrink.
- **Small fixed user address space:** one 2 MiB window
  (`0x2000_0000..0x2020_0000`), ELF segments and entry points must lie below
  `0x2010_0000`, four stack pages `0x201FB000..0x201FF000` and the unmapped
  guard page `0x201FA000`; no demand paging, ASLR, copy-on-write, shared memory
  or swapping, and each spawn reloads the ELF from scratch.
- **User programs remain static and minimal:** three compiled-in ELFs linked
  at `0x2000_0000`; no `fork`/`exec`, no dynamic linker, no argv/environment
  vectors (only the single-word `arg`), no signals, no threads inside a
  process and no shell inside user space. `nano-user`, `nano-helper` and
  `nano-cat` are test programs, not a general userland.
- **System calls:** `int 0x80` on both editions (not x86-64
  `syscall`/`sysret`). Services 1-20 exist: `write`, `exit`, `getpid`, `yield`,
  `sleep`, `uptime`, `fault_probe`, `spawn`, `wait`, `arg`, `clock`,
  `clock_ms`, `wait_status`, `open`, `read`, `close`, `spawn_path`, `brk`,
  `seek` and `unlink`. `write` to the console or a file accepts at most 4096
  bytes per call; `read` reads at most 4096 bytes. Software pointer validation
  checks that a buffer range lies in the fixed window and is mapped (writable
  for `read`/`write`); per-segment permissions are enforced by the hardware
  page tables rather than re-checked before kernel copies, so a syscall
  touching a non-readable user page would fault in kernel mode (no tested path
  does this).
- **NX on Legacy:** Legacy's tested QEMU `qemu32` CPU does not advertise NX,
  so `IA32_EFER.NXE` is not enabled there and heap/stack/data pages are
  executable in practice even though mapped with `executable = false`; its
  protection coverage is the rodata write and guard page read. An NX-capable
  32-bit CPU would enable NX and run the probe, but that variant was not
  tested. NX does not cover kernel mappings on either edition.
- **Process model:** generation-tagged PIDs encode the slot in the low byte
  and a 24-bit per-slot generation in the upper bits (stored as `u32` in the
  stats); the generation wraps after 16,777,215 allocations of the same slot.
  `wait` only accepts the direct parent, uses a fixed 500-tick timeout and
  reaps on success; a timed-out wait leaves the child as a zombie for a later
  wait or orphan reaping. `wait_status` only reports finished zombie children.
  When a parent exits, its children are reparented to PID 0 and finished user
  orphans are reaped by the idle task; running orphans keep running until they
  exit. `reap_orphans` releases only finished user orphans with `cr3 != 0`.
  `spawn`/`spawn_path` fail when the eight task slots are full.
- **Fault handling:** ring-3 CPU faults terminate only the faulting task with
  status `-(vector + 1)`; CR2 is recorded only for `#PF` (other vectors store
  0), and a kernel-mode fault still halts the machine. The fault and
  protection self-tests exercise ring-3 `#PF` exceptions only. The last
  recorded fault is overwritten by each new fault, so `User faults` shows only
  the most recent probe.
- **Synchronisation, scheduling and the rest of the system** are unchanged
  from Phase 12: strict round-robin with a 10 ms quantum, no priorities; eight
  task slots with fixed 16 KiB kernel stacks; FIFO wait queues bounded to
  eight waiters, tick-granular timeouts, no condition variable/semaphore/
  event/priority inheritance, untimed `SleepMutex::lock` plus self-contention
  `lock_timeout` coverage; the GUI still has three fixed non-overlapping
  text-mode windows with no dragging/back buffer/widgets, and Legacy has no
  window manager (VGA text 80x25).
- **Platform:** single CPU, 4 GiB frame allocator, no SMP/USB/ACPI MADT/Secure
  Boot, no timezone/DST/NTP, QEMU TCG-only testing (Legacy BIOS, Modern BIOS,
  Modern UEFI x64). Real hardware, KVM/Hyper-V and Secure Boot are untested.
  Legacy headless QEMU does not expose a PS/2 auxiliary mouse, so Legacy
  reports `Mouse : not detected`; its mouse decoder is verified synthetically,
  while real IRQ12 packet delivery/click dispatch is exercised on Modern.

## 7. Recommended next task: Phase 14

1. **Processes and user runtime:** 64-bit `argv`/environment vectors for
   spawned programs, `fork`/`exec` (or argument-vector spawn variants), and a
   more general user allocator (free list with coalescing, `realloc`, reuse
   without re-zero assumptions) shared through `runtime.rs`; stress tests for
   many children/orphans and open descriptors across slot reuse.
2. **Richer storage:** a larger dynamic tmpfs backed by frames or the kernel
   heap with directories, path traversal, mounts and file metadata, while
   keeping the embedded initrd as the read-only lower layer; add rename/atomic
   replace and open-unlinked-file semantics (unlink while a live descriptor
   still holds the file), plus a user-visible mount policy and a dump or
   persistence mechanism if required.
3. **Synchronisation and GUI framework:** condition variables/semaphores,
   sorted wait-queue deadlines, `lock_timeout` under true multi-task
   contention, overlap/drag support with a back buffer and rectangular damage
   regions, per-window event queues/widgets, and an in-OS consumer for
   committed editor lines or a terminal surface.
4. **Platform and verification:** real-hardware input retest (PS/2 mouse on
   Legacy, UART at physical speeds), NX-capable Legacy CPU verification, ACPI
   MADT parsing, KVM and Secure Boot evaluation, and broader serial TX/RX
   stress.

See [README.md](../README.md) for the full build/test instructions, measured
results and consolidated limitations, and
[phase12-report.md](phase12-report.md) for the Phase 12 baseline.
