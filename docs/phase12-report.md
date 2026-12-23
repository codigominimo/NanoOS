# Nano OS - Phase 12 report

## 1. Objective

Phase 12 implemented a bounded, testable subset of the Phase 11
recommendations for user programs and files: it added a read-only embedded
initrd/ramfs, named ELF spawning by path, basic read-only file syscalls, a
growable per-process user heap, a third ring-3 program (`/bin/nano-cat`), and
updated the self-test, shell diagnostics, acceptance script, version and
documentation:

- Embed a fixed, immutable catalog of five files (`/bin/nano-user`,
  `/bin/nano-helper`, `/bin/nano-cat`, `/etc/motd`, `/etc/version`) in both
  kernels and expose it through a new `ramfs` module shared by spawning, file
  syscalls and diagnostics.
- Add `SYS_SPAWN_PATH` (17) to spawn any executable catalog entry by exact
  path with a startup argument, and route `SYS_SPAWN` (8) program ids 0, 1 and
  2 through the same ramfs lookup and loader.
- Add `SYS_OPEN` (14), `SYS_READ` (15) and `SYS_CLOSE` (16) for read-only
  access to catalog entries with four per-task descriptors (`3..6`) tagged
  with the owning generation-tagged PID.
- Add `SYS_BRK` (18) to query and grow the process heap from
  `USER_HEAP_BASE = 0x2010_0000` up to the unmapped guard page
  `USER_HEAP_LIMIT = 0x201FA000`, mapping zeroed writable non-executable pages
  in the caller's address space with full rollback on failure.
- Add the ring-3 program `/bin/nano-cat`, which reads `/etc/motd`, validates
  EOF/close and rejected file operations, grows its heap three pages and exits
  with status 5.
- Bump the system to 0.12.0, extend the self-test from 16 to 17 checks (the
  new `[17/17] initrd ramfs` check plus an updated check 12), update the
  `build.ps1`/`test.ps1` scripts, the help/status diagnostics and the
  documentation.

The two targets and boot paths remain independent:

| Image | Architecture | Firmware / boot protocol |
| --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 | BIOS / Multiboot2 (Limine 12.11.3) |
| `NanoOS-Modern.iso` | x86-64 | BIOS and UEFI x64 / Limine protocol (revision 6) |

## 2. What was implemented

### 2.1 Read-only embedded initrd/ramfs

- New `kernel/core/src/ramfs.rs` owns the static initrd catalog. Three static
  byte slices are pulled from `OUT_DIR` with `include_bytes!`
  (`nano-user.elf`, `nano-helper.elf`, `nano-cat.elf`), which
  `kernel/core/build.rs` copies from the linked user ELFs for both targets. Two
  literal text files complete the catalog:
  - `/etc/motd`: `Nano OS 0.12.0 initrd (ramfs): 5 files, 3 executables\n`
    (54 bytes).
  - `/etc/version`: `0.12.0\n` (7 bytes).
- The five-entry `static FILES: [File; 5]` array stores for each entry the
  exact absolute `path`, a short task `name` (`nano-user`, `nano-helper`,
  `nano-cat`, `motd`, `version`), the static data slice and an `executable`
  flag. The catalog is immutable and flat: there are no directory objects,
  mounts, allocation, creation, write, truncation, seek, unlink or rename
  operations.
- `lookup(path)` performs an exact, case-sensitive string comparison against
  the full path, so `/bin/nano-cat` resolves while `/bin/missing`, `/etc` and
  `nano-cat` do not. `executable_at(index)` returns a catalog entry only when
  it is marked executable, `catalog()` exposes the full slice,
  `total_bytes()` sums the entry sizes and `executable_count()` counts the
  executable entries.
- `validate()` is the kernel-side catalog sanity check used by the self-test:
  it requires exactly five entries and three executables, the three `/bin`
  entries present and non-empty with `executable == true`, `/etc/motd` and
  `/etc/version` present as non-executable files with the expected contents,
  `/bin/missing` and `/etc` absent, and every path/non-empty/name/uniqueness
  invariant satisfied.
- `print_status()` backs the new `ramfs` shell command and prints each path,
  kind (`exec`/`file`) and size plus the total and the immutable/no-directory
  note. The catalog totals 36,241 bytes on Legacy and 36,749 bytes on Modern.

### 2.2 Named ELF spawning and `/bin/nano-cat`

- `kernel/user/Cargo.toml` now declares a third binary in the `nano-user`
  package, `nano-cat` (`src/cat.rs`). `scripts/build.ps1` builds it for i686
  and x86-64 with the same linker scripts and code model flags as the other
  programs, and `kernel/core/build.rs` copies all three ELFs into `OUT_DIR`.
- New `kernel/user/src/cat.rs`: a ring-3 program that opens `/etc/motd` with
  flags `0`, reads it into a stack buffer, checks that a second read returns
  `0` at EOF, closes the descriptor, and rejects a missing path, non-zero open
  flags, a bad read descriptor, a bad close descriptor and a bad spawn path.
  It then queries its initial
  break with `brk(0)`, grows three pages with one `brk` call, verifies that the
  new pages start zeroed and keep a cross-page pattern and the correct last
  byte, rejects an out-of-range growth and a shrinking `brk`, prints
  `[cat] /etc/motd: Nano OS 0.12.0 initrd (ramfs): 5 files, 3 executables`
  and `[cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok`, and
  exits with status 5 (or prints a diagnostic and exits with status 4 on a
  failure).
- `kernel/core/src/user.rs` no longer embeds ELF bytes itself. `program_entry`
  maps program ids to catalog entries: `0` = `/bin/nano-user` (startup
  argument 1 for `spawn`), `1` = `/bin/nano-helper` (argument 0), `2` =
  `/bin/nano-cat` (argument 0). `SYS_SPAWN` still uses program id `a`, and any
  unknown id increments the invalid-call counter and returns `-1`.
- `spawn_path(path, arg, fault_test, parent_pid)` resolves an exact path
  through `ramfs::lookup`, requires the executable flag, creates a fresh
  address space, loads the ELF with the same table-driven loader, initialises
  the task break to `USER_HEAP_BASE`, records the parent and spawns the task;
  a load or spawn failure destroys the new address space. `SYS_SPAWN_PATH`
  (17) takes `(path_ptr, path_len, arg)`, validates a user path of at most 64
  bytes, requires an executable catalog entry and returns the new tagged PID
  or `-1`; success increments `NAMED_SPAWN_CALLS` and `SPAWN_CALLS` (shared
  with numbered spawn) and records `LAST_CHILD_PID`. Invalid or non-executable
  paths increment `INVALID_CALLS`.
- The loader now requires every `PT_LOAD` segment and the entry point to lie
  below `USER_HEAP_BASE` (`0x2010_0000`) so the new heap region cannot overlap
  loaded segments; the existing W^X rejection and per-segment permissions are
  unchanged.

### 2.3 File syscalls and descriptor state

- `SYS_OPEN` (14) takes `(flags, path_ptr, path_len)`. It requires flags `0`
  (read-only), a non-empty path of at most 64 bytes (`MAX_PATH`) that is
  readable from user memory, and an exact catalog match. It allocates the
  first free descriptor in the caller's slot, sets its file index and offset 0,
  and returns descriptor `3..6` (`FIRST_FILE_FD = 3`, `MAX_OPEN_FILES = 4`); a
  missing path, non-zero flags, an invalid pointer/length or a full descriptor
  table increments `INVALID_CALLS` and returns `-1`.
- `SYS_READ` (15) takes `(fd, buf_ptr, len)`. It validates `fd` in `3..6` and
  that the descriptor belongs to the current tagged PID, rejects lengths above
  `MAX_WRITE` (4096 bytes) or a buffer that is not mapped writable, copies
  `min(remaining, len)` bytes from the current file offset into the user
  buffer, advances the offset, adds the copied count to `READ_BYTES` and
  returns the count. `len == 0` returns `0`; a read at or past EOF returns `0`
  without copying. Every valid call increments `READ_CALLS`.
- `SYS_CLOSE` (16) takes `fd`, validates the same range and PID ownership,
  clears the descriptor to `OpenFile::EMPTY`, increments `CLOSE_CALLS` and
  returns `0`. Invalid or stale descriptors increment `INVALID_CALLS` and
  return `-1`.
- Descriptor state lives in a fixed per-slot table (`OpenFile { pid, file,
  offset }`). Entries are keyed by the current generation-tagged PID, so a
  descriptor left in a slot by an exited or reaped process is never visible to
  a new process that reuses that slot; no explicit close-on-exit sweep is
  needed. Descriptors starting at 3 keep the existing `write` convention where
  fd 1/2 write to COM1; `write` and `read` do not share descriptor state.

### 2.4 Growable user heap (`brk`)

- `SYS_BRK` (18) takes a single address argument. `brk(0)` returns the current
  break and records it in `LAST_BRK`; every call increments `BRK_CALLS`.
- A non-zero request is rounded up to 4 KiB with an overflow-checked add, and
  the result must satisfy `current <= rounded <= USER_HEAP_LIMIT`
  (`0x201FA000`, the guard page). Shrinking (`rounded < current`) and
  out-of-range requests increment `INVALID_CALLS` and return `-1`; a request
  that rounds to the current break returns the current break unchanged.
- For growth, the syscall maps each new page at its virtual address in the
  caller's own address-space root using the existing `map_new_page` helper:
  a frame is allocated and zeroed, and the page is mapped writable and
  non-executable (`map_user_page(root, va, pa, true, false)`, so NX is applied
  when the CPU advertises it). Mapped pages accumulate in `HEAP_PAGES_MAPPED`.
  If any allocation or mapping fails, every page mapped by that call is
  unmapped and deallocated, the break is left unchanged and the syscall
  returns `-1`. On success the task's break is updated and the rounded break is
  returned.
- Each spawned task starts with its break at `USER_HEAP_BASE = 0x2010_0000`, so
  heap pages are allocated lazily on the first growth. Reaping a task destroys
  its address space, and the existing page-table walk frees every mapped user
  frame including heap pages, so heap memory returns to the frame allocator
  when the task is reaped.
- `paging::map_user_page` and `paging::unmap_user_page` in both backends issue
  `invlpg` when the affected page belongs to the currently active root, so heap
  growth is visible immediately in the running process without a CR3 reload.

### 2.5 Self-test check 17, check 12 and status output

- `kernel/core/src/selftest.rs` renumbers every check to `/17` and adds
  `user::run_initrd_selftest()` after the protection checks. The check is
  printed as `[17/17] initrd ramfs        : PASS/FAIL (...)`.
- `user::run_initrd_selftest()` first requires `ramfs::validate()`, then
  spawns `/bin/nano-cat` by path, joins it with a 500-tick timeout, requires
  exit status 5, at least one `open`, two `read` calls, one `close` call, four
  `brk` calls and at least three mapped heap pages, and requires the slot and
  address space to be reaped. Its pass line reads
  `(5 files, 3 executables, lookup ok, named spawn exit 5, file
  open/read/close 1/2/1, heap 3 pages, reaped)`.
- Check 12 (`run_selftest`) now requires the main program's `/etc/motd`
  open/read/EOF/close sequence, named `/bin/nano-helper` spawn/wait/reap with
  status 3, three-page `brk` growth with zero and cross-page pattern checks,
  rejection of an out-of-range growth and a shrink, and reports
  `named spawn ok, files 1/2/1, heap 3 pages`. Its thresholds are at least one
  named spawn, one open, two reads, one close and four `brk` calls, alongside
  the existing write/exit/status/clock/orphan requirements (exactly four
  `exit` calls: named helper, embedded helper, child and parent; at least ten
  rejected invalid calls).
- `print_status` now reports three ELF sizes and the initrd counters:
  `User ELF    : <n> bytes (program 0) + <n> bytes (program 1) + <n> bytes
  (program 2) in initrd, last pid ..., <n> invalid calls`, `User pages  : ...,
  three embedded program images`, `User launch : ... <named spawn> ...` and a
  new `User initrd : 5 files (3 executables), <open> open, <read> read (<n>
  bytes), <close> close, <brk> brk (last <break>, <n> heap pages mapped)`.
  `LAST_CHILD_PID` is updated by every successful `spawn`/`spawn_path` and by
  a successful `wait`, so after the self-test the `last child pid` is the
  orphan parent's child PID while `last child status` remains the waited status
  7; `wait_status` is non-reaping and updates only its own counter and
  last-value field.
- The `nano-user` test ordering keeps the observable expectations stable: the
  named helper spawn/wait happens before the numbered helper, child and orphan
  flows so the reported child status remains 7, and a post-reap `wait_status`
  sets the reported last status to `-1`.

### 2.6 Version, shell, build/acceptance scripts and documentation

- Version 0.12.0 in `Cargo.toml`/`Cargo.lock`, `nano-core::VERSION`, both
  kernel banners, the `Nano Core 0.12.0` boot key/value, the framebuffer
  header and the Console window title.
- Boot phase line updated for Phase 12; both kernels print
  `Nano OS Phase 12 ready`.
- Shell success/failure strings are `PHASE12 SELFTEST PASS/FAIL`; a new
  `ramfs` command prints the initrd catalog; help and command descriptions
  mention the initrd, the three programs, file/heap syscalls and the updated
  17-check self-test.
- `scripts/build.ps1` builds and validates `nano-user`, `nano-helper` and
  `nano-cat` for both targets before building the bootloader images and ISOs.
- `scripts/test.ps1` was updated for Phase 12: `nano-os-phase12-` serial log
  prefix, version `0.12.0`, `Nano OS Phase 12 ready`, 17-check markers
  (`11/17] serial console`), `PHASE12 SELFTEST PASS`, the `selftest` and
  `ramfs` command sequence, `[cat]`/`[17/17] initrd ramfs` expectations, the
  `ramfs` catalog lines (`/bin/nano-cat`, `Total: 5 files, 3 executables`),
  `User ELF`/`User initrd`/three-program-image expectations, `named spawn ok,
  files 1/2/1, heap 3 pages`, and the updated help text.
- `README.md` updated for Phase 12 (milestone summary, 17-check self-test
  sample and Legacy differences, new initrd/files/heap descriptions, build
  commands, layout, boot paths, implementation notes, measured results,
  limitations and next recommendation).
- New `docs/phase12-report.md` (this file).

## 3. Files touched

- Modified: `Cargo.toml`, `Cargo.lock`, `kernel/core/build.rs`,
  `kernel/core/src/lib.rs`, `kernel/core/src/boot.rs`,
  `kernel/core/src/user.rs`, `kernel/core/src/task/mod.rs`,
  `kernel/core/src/paging/mod.rs`, `kernel/core/src/paging/x86.rs`,
  `kernel/core/src/paging/x86_64.rs`, `kernel/core/src/selftest.rs`,
  `kernel/core/src/shell.rs`, `kernel/core/src/console.rs`,
  `kernel/core/src/framebuffer.rs`, `kernel/core/src/frames.rs`,
  `kernel/core/src/heap.rs`, `kernel/core/src/keyboard.rs`,
  `kernel/core/src/mouse.rs`, `kernel/core/src/rtc.rs`,
  `kernel/user/Cargo.toml`, `kernel/user/src/main.rs`,
  `kernel/legacy/src/main.rs`, `kernel/modern/src/main.rs`,
  `scripts/build.ps1`, `scripts/test.ps1`, `README.md`.
- New: `kernel/core/src/ramfs.rs`, `kernel/user/src/cat.rs`,
  `docs/phase12-report.md`.
- Regenerated: `dist/NanoOS-Legacy.iso`, `dist/NanoOS-Modern.iso` and the
  three `dist/serial-*.txt` logs (fresh Phase 12 full-command runs).
- No changes were needed in `scripts/run-qemu.ps1` or the image builder
  sources.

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
`=== All Phase 12 tests passed ===` (6/6, exit code 0):

| Case | Edition / firmware | Input under test | Result |
| --- | --- | --- | --- |
| 1 | Legacy / BIOS | COM1 command sequence | PASS, exit 33 |
| 2 | Modern / BIOS | COM1 command sequence | PASS, exit 33 |
| 3 | Modern / UEFI x64 | COM1 command sequence | PASS, exit 33 |
| 4 | Legacy / BIOS | PS/2 keyboard via monitor `sendkey` | PASS, exit 33 |
| 5 | Modern / BIOS | PS/2 keyboard via monitor `sendkey`, then `mouse` | PASS, exit 33 |
| 6 | Modern / BIOS | PS/2 mouse moves/click via monitor, then `mouse` | PASS, exit 33 |

The first three cases sent `selftest`, `ramfs`, `display`, `keyboard`,
`input`, `mouse`, `clock`, `user`, `uptime`, `tasks`, `yield`, `sleep` and
`exit`, and verified all seventeen self-test lines, `PHASE12 SELFTEST PASS`,
the `nano-user` `/etc/motd` and heap output, `spawn_path /bin/nano-helper:
status=3 reaped`, the helper and child lifecycle, the `nano-cat` output and
`[17/17] initrd ramfs` pass line, the `ramfs` catalog, the `User ELF`,
`User launch`, `User initrd` and `User faults` lines, the protection probes
(NX skipped on Legacy), the updated task table (`PID`, `Parent`), and no
`SELFTEST FAIL`.

### 4.3 Self-test results

All seventeen checks passed on Legacy/BIOS, Modern/BIOS and Modern/UEFI. Key
Phase 12 check lines from the fresh Modern/BIOS serial log:

```text
  [8/17] wait queue          : PASS (blocked 3 ticks, 1 wakeup, per-task join, sleeping mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed)
  [10/17] display windows    : PASS (1280x800 @ 32 bpp, 3 windows, 116x45 console, 8 then 0 redraws, pixel ok, pointer/focus ok, key edit ok)
  [11/17] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 2391 TX by IRQ4, 2391 THRE interrupts, 0 pending)
  [user] /etc/motd: Nano OS 0.12.0 initrd (ramfs): 5 files, 3 executables
  [user] heap: grew 3 pages at 537919488, zeroed and pattern ok
  [helper] ring-3 helper program (id 1), rodata/data ok
  [user] spawn_path /bin/nano-helper: status=3 reaped
  [user] helper pid=1541 status=3
  [user] child entered: arg=1
  [user] child pid=1797, exiting with code 7
  [user] wait_status before reap=7
  [user] child pid=1797 wait status=7
  [user] wait_status after reap=-1
  [user] orphan parent: child pid=2053 exiting with code 9
  [user] child pid=2053, exiting with code 7
  [12/17] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 44 writes, 41 syscalls, 13 rejected, helper+child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, named spawn ok, files 1/2/1, heap 3 pages, orphan reaped)
  [13/17] mouse input         : PASS (3-byte decode, buttons, overflow, queue ok)
  [14/17] wall clock          : PASS (2026-12-18 15:43:58 CMOS RTC, boot latch correlated, resync ok, subsecond 440 ms, 64-bit tick 244)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x4 ip 0x20000696 addr 0x20200000, exit status -15
  [15/17] user fault handling  : PASS (ring-3 #PF vector 14, error 0x4, ip 0x20000696, addr 0x20200000, status -15, user access, address ok, reaped)
  [user] protect: writing read-only rodata
  [FAULT] ring-3 task 'user-prot-rodata' terminated: vector 14 error 0x7 ip 0x2000039a addr 0x20002040, exit status -15
  [user] protect: reading stack guard page
  [FAULT] ring-3 task 'user-prot-guard' terminated: vector 14 error 0x4 ip 0x20000321 addr 0x201fa000, exit status -15
  [user] protect: executing NX data page
  [FAULT] ring-3 task 'user-prot-nx' terminated: vector 14 error 0x15 ip 0x20002030 addr 0x20002030, exit status -15
  [16/17] user protections    : PASS (rodata write blocked, guard page 0x201fa000 blocked, NX data blocked)
  [cat] /etc/motd: Nano OS 0.12.0 initrd (ramfs): 5 files, 3 executables
  [cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok
  [17/17] initrd ramfs        : PASS (5 files, 3 executables, lookup ok, named spawn exit 5, file open/read/close 1/2/1, heap 3 pages, reaped)
PHASE12 SELFTEST PASS
```

The orphan parent's PID line and the child's first line are printed by
concurrent tasks and may interleave on the serial port; the fresh Modern BIOS
run printed them un-interleaved as shown, while the fresh Legacy run printed
`orphan parent: child pid=  [user] child entered: arg=1` followed by
`2052 exiting with code 9`. The acceptance script matches the stable
prefixes; this is expected concurrent output, not lost data.

Legacy/BIOS reported the expected platform differences:

```text
  [8/17] wait queue          : PASS (blocked 2 ticks, 1 wakeup, per-task join, sleeping mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed)
  [10/17] display console     : PASS (VGA text 80x25, cell ok)
  [11/17] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 1506 TX by IRQ4, 1506 THRE interrupts, 0 pending)
  [12/17] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 44 writes, 39 syscalls, 13 rejected, helper+child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, named spawn ok, files 1/2/1, heap 3 pages, orphan reaped)
  [14/17] wall clock          : PASS (2026-12-18 15:43:50 CMOS RTC, boot latch correlated, resync ok, subsecond 550 ms, 64-bit tick 155)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x5 ip 0x200005ac addr 0x20200000, exit status -15
  [15/17] user fault handling  : PASS (ring-3 #PF vector 14, error 0x5, ip 0x200005ac, addr 0x20200000, status -15, user access, address ok, reaped)
  [user] protect: writing read-only rodata
  [FAULT] ring-3 task 'user-prot-rodata' terminated: vector 14 error 0x7 ip 0x20000368 addr 0x20002034, exit status -15
  [user] protect: reading stack guard page
  [FAULT] ring-3 task 'user-prot-guard' terminated: vector 14 error 0x4 ip 0x20000304 addr 0x201fa000, exit status -15
  [16/17] user protections    : PASS (rodata write blocked, guard page 0x201fa000 blocked, NX data not advertised (skipped))
  [cat] /etc/motd: Nano OS 0.12.0 initrd (ramfs): 5 files, 3 executables
  [cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok
  [17/17] initrd ramfs        : PASS (5 files, 3 executables, lookup ok, named spawn exit 5, file open/read/close 1/2/1, heap 3 pages, reaped)
PHASE12 SELFTEST PASS
```

Modern/UEFI matched Modern/BIOS on the fault, protection and initrd paths
(`error 0x4` fault probe at `0x20200000`, `error 0x7` rodata at `0x20002040`,
`error 0x4` guard at `0x201fa000`, `error 0x15` NX at `0x20002030`, check 12
with `41 syscalls`, check 17, `PHASE12 SELFTEST PASS`) and reported `8 then 0
redraws ... key edit ok`, `9 RX bytes, 2391 TX by IRQ4, 2391 THRE interrupts,
0 pending`, and check 14 `subsecond 330 ms, 64-bit tick 233`.

### 4.4 Feature evidence

- **Initrd catalog:** `ramfs::validate()` passed inside check 17 on all three
  configurations; the `ramfs` shell command printed five entries totaling
  `36241` bytes on Legacy and `36749` on Modern, with `immutable, no
  directories or allocation`. `/etc/motd` was read identically by the main
  program and by `nano-cat`; `/bin/missing` and `/etc` lookups were rejected.
- **Named ELF spawning:** `nano-user` called `spawn_path("/bin/nano-helper",
  0)` and received a tagged child PID; the named helper printed its
  `rodata/data ok` line and exited with status 3, which the parent observed
  with `wait_status` and `wait`, printing `spawn_path /bin/nano-helper:
  status=3 reaped`. Check 17 spawned `/bin/nano-cat` by path and required exit
  status 5; an invalid `spawn_path("/bin/missing")` call was rejected with
  `-1`. `User launch` on the live `user` command showed `3 spawn, 1 named
  spawn, 4 wait (last child pid 2053, status 7)` on Modern and `last child pid
  2052` on Legacy.
- **File syscalls:** check 12 observed `files 1/2/1` (open/read/close) for
  `nano-user`, and check 17 observed `file open/read/close 1/2/1` for
  `nano-cat`; the cumulative `User initrd` line printed `5 files (3
  executables), 2 open, 4 read (108 bytes), 2 close`. The two 54-byte reads
  account for 108 bytes: one full read and one EOF read per task (four `read`
  calls total, two returning the 54 bytes and two returning `0` at EOF).
  Missing paths, non-zero open flags, bad descriptors and a missing spawn path
  were all rejected and counted in `INVALID_CALLS`.
- **Growable user heap:** both `nano-user` and `nano-cat` queried `brk(0)`,
  received `0x20100000` (`537919488`), grew three pages in one call, verified
  the pages were zero-filled and kept a pattern up to the last byte, and
  rejected an out-of-range `brk` and a shrinking `brk`. `User initrd` reported
  `8 brk (last 0x20103000, 6 heap pages mapped)`: four `brk` calls and three
  mapped pages per program, six pages across the two self-test programs, with
  the last break at `0x20103000`. Heap pages become ordinary mapped user
  frames that the address-space destructor frees on reap; the acceptance runs
  completed without allocation failures across the 15 Modern / 14 Legacy
  ring-3 task creations (no separate frame-leak measurement was taken).
- **Regression of earlier user and protection checks:** check 12 still
  reported `44 writes`, `13 rejected`, `helper+child wait 7`, `wait_status
  non-reaping ok`, `slept 20 ticks`, `clock ok`, `orphan reaped`; check 15
  fault probe, check 16 rodata/guard/NX probes and the existing helper/child/
  orphan lifecycle all passed with the same fault evidence as Phase 11 apart
  from shifted IPs/addresses from the rebuilt ELFs (`0x200005ac`/`0x20000696`
  for the fault probe, `0x20002034`/`0x20002040` for rodata, `0x20002030` for
  the NX probe).
- **Fault containment and reaping:** every probe terminated only its own
  ring-3 task with status `-15` and was reaped; `User faults` showed 3
  terminated on Legacy and 4 on Modern, with the final entry being the last
  executed probe (guard on Legacy: error `0x4`, IP `0x0000000020000304`, CR2
  `0x00000000201fa000`; NX on Modern: error `0x15`, IP and CR2
  `0x0000000020002030`). `User task` showed the live `user` command reaped at
  slot 3 on Modern (slot 2 on Legacy) with exit status 0.
- **Regression checks:** the PS/2 keyboard and mouse acceptance cases, the
  display/keyboard/input/clock/tasks/yield/sleep shell commands, the
  FIFO/timeout/lock-timeout/generation/reparent checks, COM1 RX/TX and RTC
  resync all remained PASS with the fresh counts listed below.

### 4.5 Measured consumption and timing

Artifacts from the verified build:

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 874,496 bytes |
| `dist/NanoOS-Modern.iso` | 9,287,680 bytes |
| `nano-kernel-legacy` (ELF) | 132,024 bytes |
| `nano-kernel-modern` (ELF) | 157,632 bytes |
| `nano-user` (i686 ELF) | 14,872 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 8,788 bytes |
| `nano-user` (x86-64 ELF) | 15,072 bytes |
| `nano-helper` (x86-64 ELF) | 12,640 bytes |
| `nano-cat` (x86-64 ELF) | 8,976 bytes |
| `dist/serial-legacy-bios.txt` | 12,282 bytes |
| `dist/serial-modern-bios.txt` | 15,745 bytes |
| `dist/serial-modern-uefi.txt` | 17,871 bytes |

The embedded initrd totals 36,241 bytes on Legacy and 36,749 bytes on Modern.
Legacy's ISO grew by 20,480 bytes and Modern's by 24,576 bytes relative to
Phase 11 (the extra ELF images and alignment padding in the ISO/FAT images).

Headless wall time measured with a PowerShell stopwatch around
`scripts/run-qemu.ps1` (single sample on this host, not a benchmark; includes
QEMU startup/shutdown and OVMF firmware for UEFI):

| Configuration | Boot + `exit` | Boot + full command sequence |
| --- | --- | --- |
| Legacy / BIOS | 2.92 s | 6.15 s |
| Modern / BIOS | 3.91 s | 8.50 s |
| Modern / UEFI | 8.21 s | 13.05 s |

The full sequence runs `selftest`, `ramfs`, `display`, `keyboard`, `input`,
`mouse`, `clock`, `user`, `uptime`, `tasks`, `yield`, `sleep`, `exit`; it
creates fifteen ring-3 tasks on Modern (fourteen on Legacy, where the NX probe
is skipped): during the self-test the main program plus its named helper,
embedded helper and child (4), the orphan-reaping parent and child (2), the
fault-test task (1), the protection probes (3 Modern / 2 Legacy) and the
`nano-cat` task (1), then the `user` command runs the main program plus its
named helper, embedded helper and child again (4). Three runs (self-test main,
fault-test task and `user` command main) include a 20-tick sleep. Phase 12's
images and logs are larger than Phase 11's because each kernel embeds the
three ELF images plus the two text files and adds the file/heap syscall paths,
the 17th check and the `ramfs` output; the timing sample is not a kernel
performance benchmark.

Additional measured counters from the fresh serial logs:

- Display refresh at `display`: Modern BIOS `13 frames, 84 row redraws, 202
  rows skipped`, console `cursor 23,44 scrolls 169`; Modern UEFI `13 frames,
  81 row redraws, 205 rows skipped`, `scrolls 187`. The `display windows`
  self-test measured `8 then 0` redraws on Modern BIOS and Modern UEFI with
  `pixel ok, pointer/focus ok, key edit ok`.
- Serial input at `input` on all three configurations: `38 serial bytes, 0
  keyboard bytes`; wait queue `5 blocks, 5 wakeups (0 from timer polls)`; RX
  ring `38 bytes received by IRQ4, 0 dropped`. TX: Legacy `5448 queued, 5448
  sent by THRE IRQ, 0 polled, 3655 THRE interrupts, 0 pending, high water
  123`; Modern BIOS and UEFI `7152 queued, 7152 sent by THRE IRQ, 0 polled,
  5199 THRE interrupts, 0 pending, high water 123`. Every transmit byte took
  the THRE IRQ path; no fallback polling occurred.
- Serial self-test check 11: `9 RX bytes, 2391 TX by IRQ4, 2391 THRE
  interrupts, 0 pending` on both Modern configurations, and `9 RX bytes, 1506
  TX by IRQ4, 1506 THRE interrupts, 0 pending` on Legacy.
- Wait-queue self-test check 8: blocked 3 ticks on Modern BIOS and UEFI and 2
  ticks on Legacy, 1 wakeup, with `per-task join, sleeping mutex ok, FIFO ok,
  timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed`.
- User-mode self-test check 12: `44 writes`, `13 rejected invalid calls`,
  syscall total 39 on Legacy and 41 on Modern BIOS/UEFI; `named spawn ok,
  files 1/2/1, heap 3 pages` on all three. PIDs in the self-test were
  2307/2308 (main), 1540/1541 (embedded helper), 1796/1797 (child) and
  2052/2053 (orphan child) on Legacy/Modern.
- Initrd self-test check 17: `2 open, 4 read (108 bytes), 2 close, 8 brk (last
  0x20103000, 6 heap pages mapped)` cumulative at `User initrd`; check 12 and
  check 17 each accounted for `1/2/1` open/read/close and three heap pages.
- Cumulative `user` command counters: Legacy `79 write calls (1513 bytes), 7
  exit calls, 4 getpid, 5 yield, 2 sleep, 4 uptime`; Modern BIOS and UEFI `80
  write calls (1555 bytes), 7 exit calls, 4 getpid, 6 yield, 2 sleep, 4
  uptime`. `User ELF` showed `14872 + 12520 + 8788` bytes on Legacy and `15072
  + 12640 + 8976` on Modern, `23 invalid calls`, last pid 2819/2820. `User
  launch` showed `3 spawn, 1 named spawn, 4 wait (last child pid 2052/2053,
  status 7)`, `8 wait_status (last -1)` on Legacy and `9` on Modern, `11 arg`
  on Legacy and `12` on Modern, one `clock` (Legacy `850923830 s`, Modern BIOS
  `850923837 s`, UEFI `850923849 s`) and one `clock_ms` (`850923830310`,
  `850923837070`, `850923849940` ms). The live `user` command ran `pid=3843`
  on Legacy and `pid=4100` on Modern, helper `pid=2564/2565 status=3`, child
  `pid=2820/2821`, and reaped at slot 2 (Legacy) / slot 3 (Modern).
- Generation-tagged PIDs seen in `tasks`: `idle` 257, `shell` 258 and `gui`
  259 (slots 0, 1, 2, generation 1), parent 0. Final `tasks` dispatch
  counters: Legacy `324 timer entries, 232 context switches` (idle 78 runs,
  shell 89); Modern BIOS `489 timer entries, 427 context switches` (idle 41,
  shell 122, gui 188); Modern UEFI `481 timer entries, 430 context switches`
  (idle 42, shell 124, gui 189).
- RTC: latch taken at tick 0 on all three configurations. At `clock`: Modern
  BIOS reported 4 RTC reads, 1 offset increase, wall time `.940` with offset
  `+1 s`, 64-bit ticks 394, epoch `850923839` and `850923839940 ms`; Modern
  UEFI reported 4 reads, 1 offset increase, `.830`, offset `+1 s`, ticks 383,
  epoch `850923852` and `850923852850 ms`; Legacy reported 3 reads, 0 offset
  increases, `.550`, offset `+0 s`, ticks 255, epoch `850923831` and
  `850923831550 ms`. Check 14 reported subsecond 550/440/330 ms and 64-bit
  ticks 155/244/233 on Legacy/Modern BIOS/Modern UEFI. No lagging reads or
  busy skips were observed, and the host date was 2026-12-18.
- Acceptance matrix: all six QEMU cases passed (QEMU exit 33, kernel reported
  successful boot, expected output verified, ending `All Phase 12 tests
  passed`); `cargo test -p nano-image-builder --release` passed 9/9; the build
  log contained only the known `core` future-incompatibility warning.

## 5. Implementation decisions and notes

- **Single ramfs source of truth:** all three ELFs and both text files live in
  `ramfs.rs`; `user.rs` loads programs exclusively through `ramfs::lookup` or
  `program_entry`, so numbered `spawn`, named `spawn_path`, the `ramfs`
  command and the self-test cannot disagree about the catalog.
- **Loader bounds versus heap:** user ELF segments were previously allowed up
  to the stack guard page. Because `brk` now grows upward from
  `0x2010_0000`, the loader rejects entry points or `PT_LOAD` segments at or
  above `USER_HEAP_BASE` so loaded data cannot collide with mapped heap pages;
  the stack guard page remains at `0x201FA000`.
- **TLB maintenance for heap growth:** `map_user_page` and `unmap_user_page`
  in both paging backends execute `invlpg` when the modified page belongs to
  the currently active root, so the newly mapped heap pages are usable by the
  running process immediately and rollback unmaps are effective before the
  next user instruction executes.
- **Descriptor isolation across slot reuse:** the fixed four-entry per-slot
  file table tags each entry with the owning generation-tagged PID. `open`
  reuses any entry whose tag differs from the current PID, while `read` and
  `close` reject such stale entries as invalid. This matches the existing
  tagged-PID design for tasks and avoids an explicit cleanup hook when a task
  exits without closing.
- **Heap rollback and reaping:** a failed `brk` growth unmaps and deallocates
  every page mapped by that call and leaves the break untouched. Successfully
  grown pages are ordinary mapped user frames, so the existing
  `destroy_address_space` walk frees them with the ELF and stack frames when
  the task is reaped; no separate heap accounting is needed.
- **Test ordering and stable status:** the `nano-user` integration test runs
  the named helper spawn/wait before the embedded helper and child flows so
  `LAST_CHILD_PID`/`LAST_CHILD_STATUS` finish at the expected child PID and
  status 7, and the post-reap `wait_status` still leaves the reported last
  status at `-1`.
- **Concurrent output interleaving:** the orphan-parent PID line and the
  child's first line are emitted by concurrent tasks and may interleave on the
  serial port (observed on the fresh Legacy run as `orphan parent: child pid=
  [user] child entered: arg=1` followed by `2052 exiting with code 9`). The
  acceptance script checks stable prefixes; this is expected behavior, not a
  fault.
- **Build warnings:** the only warning in the final build is the pre-existing
  `core` future-incompatibility notice from `-Z build-std`; verification
  runs produced no new warnings.

No build or runtime failures occurred during final verification. The
Legacy/BIOS `Mouse : not detected` condition is the same QEMU headless
limitation documented in earlier phases, not a Phase 12 regression.

## 6. Known limitations

- **Initrd is embedded and read-only:** five immutable entries in a static
  array; no directories, mounts, allocation, creation, writing, truncation,
  seeking, unlinking or renaming. Paths are exact, case-sensitive and must
  start with `/` and fit in 64 bytes; only the five hard-coded paths resolve.
  The catalog is compiled into every kernel, so adding a file requires a
  rebuild, and `/bin` and `/etc` are naming conventions rather than real
  directories.
- **File descriptor model is small:** four descriptors per task slot
  (`3..6`), one global lock-protected table, offsets held per descriptor, no
  `write`, `seek`, `dup`, pipes, sockets or special files, and flags other than
  `0` are rejected. Descriptor entries are tagged with the owning PID and
  reusable after slot reuse; only `read` and `close` check that ownership, and
  `read`/`close` on fds `0..2` or `>= 7` are rejected.
- **Heap only grows:** `brk` rounds up to 4 KiB, rejects shrinking and any
  target outside `0x2010_0000..0x201FA000`, and leaves each new page zeroed
  and writable/non-executable (NX only where advertised). There is no
  `munmap`-style heap shrink, no `mmap`, no user-space allocator on top of
  `brk`, no guard page between heap and stack beyond the fixed `0x201FA000`
  guard page, and no per-page user access beyond the existing RW mapping.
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
  `syscall`/`sysret`). Services 1-18 exist: `write`, `exit`, `getpid`,
  `yield`, `sleep`, `uptime`, `fault_probe`, `spawn`, `wait`, `arg`, `clock`,
  `clock_ms`, `wait_status`, `open`, `read`, `close`, `spawn_path` and `brk`.
  `write` truncates at 4096 bytes and writes to COM1; `read` reads at most
  4096 bytes. Software pointer validation checks only that a buffer range lies
  in the fixed window and is mapped writable for `read`/`write`; per-segment
  permissions are enforced by the hardware page tables rather than re-checked
  before kernel copies, so a syscall touching a non-readable user page would
  fault in kernel mode (no tested path does this).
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
  from Phase 11: strict round-robin with a 10 ms quantum, no priorities;
  eight task slots with fixed 16 KiB kernel stacks; FIFO wait queues bounded
  to eight waiters, tick-granular timeouts, no condition variable/semaphore/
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

## 7. Recommended next task: Phase 13

1. **Processes and user runtime:** `fork`/`exec` (or argument vectors and
   environment for `spawn`), a minimal shared user-space runtime and allocator
   on top of `brk`, and stress tests for many children/orphans and open file
   descriptors across slot reuse.
2. **Writable storage:** a writable filesystem or RAM-backed tmpfs with file
   creation, write, seek, unlink, directories and a mount point, heap
   shrinking and demand paging, keeping the embedded initrd as the read-only
   lower layer.
3. **Synchronisation and GUI framework:** condition variables/semaphores,
   sorted wait-queue deadlines, `lock_timeout` under real multi-task
   contention, overlap/drag support with a back buffer and rectangular damage
   regions, per-window event queues/widgets, and an in-OS consumer for
   committed editor lines or a terminal surface.
4. **Platform and verification:** real-hardware input retest (PS/2 mouse on
   Legacy, UART at physical speeds), NX-capable Legacy CPU verification, ACPI
   MADT parsing, KVM and Secure Boot evaluation, and broader serial TX/RX
   stress.

See [README.md](../README.md) for the full build/test instructions, measured
results and consolidated limitations, and
[phase11-report.md](phase11-report.md) for the Phase 11 baseline.
