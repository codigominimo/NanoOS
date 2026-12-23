# Nano OS - Phase 15 report

## 1. Objective

Phase 15 replaces the fixed eight-slot, 512-byte-per-file tmpfs table from
Phase 13/14 with a dynamic writable filesystem overlay backed by the kernel
heap, while keeping the embedded initrd ramfs as an immutable read-only lower
layer. The required scope was:

- Heap-backed tmpfs nodes and file data with no fixed slot table.
- Canonical absolute paths, nested directories and directory removal.
- File writes and seeks up to a 64 KiB per-file cap, including zero-filled
  seek gaps and truncation at the cap.
- Rename and atomic replacement of an existing tmpfs file, preserving open
  descriptors on both the replaced and replacing inodes.
- POSIX-style open-unlinked-file lifetime: unlinking an open file detaches the
  name immediately, while descriptors keep the inode alive until the last
  close or task exit.
- Task-exit descriptor cleanup so an exiting task cannot leak an unlinked
  inode or its data buffer.
- Updated ring-3 probes, acceptance script and the 19-check self-test,
  versioned `0.15.0`.
- Verified builds for Legacy BIOS, Modern BIOS and Modern UEFI.

The two independent editions and images remain unchanged in structure:

| Image | Architecture | Firmware | Boot protocol |
| --- | --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 / x86 (32-bit) | BIOS | Multiboot2 (Limine) |
| `NanoOS-Modern.iso` | x86-64 (64-bit) | BIOS **and** UEFI x64 | Limine protocol (base revision 6) |

The implementation remains `no_std`/`no_main` Rust for all kernel and ring-3
code. Assembly is still limited to entry, context, interrupt, CPU and other
low-level initialization paths. There is no Linux, libc, Python, WebAssembly
or extra build dependency.

Status: **complete and verified**. The fresh build succeeded; the
image-builder unit tests passed 9/9; all six QEMU acceptance cases passed; and
the 19-check self-test reported `PHASE15 SELFTEST PASS` on Legacy BIOS, Modern
BIOS and Modern UEFI.

## 2. What was implemented

### 2.1 Heap-backed tmpfs data model

`kernel/core/src/tmpfs.rs` now implements a dynamically allocated tree:

- The root directory is the implicit static `ROOT` node. Every other node is
  allocated on the kernel first-fit heap via `heap::alloc`; data buffers are
  also allocated there.
- `Node` contains global-list and tree links (`all_next`, `sibling`, `child`,
  `parent`), data buffer pointer, `capacity`, `length`, open-descriptor count
  `open_refs`, `kind`, `linked`, `lower`, a name-length byte and a 32-byte
  inline name.
- The global live-node list (`ALL_HEAD`) is used for statistics, snapshot
  output, validation teardown and freeing. A live `tmpfs::Handle` wraps a node
  pointer and is only created by this module; `Handle::NONE` is the inert
  handle.
- File data starts with a 64-byte capacity allocation (`INITIAL_FILE_CAPACITY`)
  and doubles on growth (`grow_file`) until the 64 KiB cap
  (`MAX_FILE_BYTES = 64 * 1024`). Growth copies the old valid bytes and frees
  the old buffer. `write_at` zero-fills any gap between the old length and the
  write offset, clamps the stored byte count to `MAX_FILE_BYTES`, and returns
  the number of bytes actually stored (0 when already full). Writes at the cap
  or spanning it are truncated cleanly.
- `truncate` frees the data buffer and resets `capacity` and `length` to zero.
  `bytes` exposes a length-limited slice of the live file for `read`.
- `destroy_node` removes the node from the global list, frees its data buffer
  if present, zeroes its counters and frees the node allocation. `reset` frees
  every live node and resets the implicit root.
- `stats` snapshots live node counts (directories, linked files and
  open-unlinked files), stored bytes, capacity, peak node count, peak capacity
  and the cumulative data-growth count. `count`, `total_bytes` and
  `unlinked_count` expose the summary counters used by self-test check 18.

### 2.2 Canonical paths and immutable lower layer

Path rules are enforced by `valid_path` and `split_parent`:

- Paths must be non-empty, start with `/`, be at most 128 bytes
  (`MAX_PATH = 128`), contain no NUL bytes, have no empty components, and
  contain neither `.` nor `..`; trailing slashes are rejected. `/` is valid;
  each component is at most 32 bytes (`MAX_NAME = 32`). Paths are
  case-sensitive.
- `ensure_dir` walks parent components and creates tmpfs directory nodes as
  needed. Directories that exist only because the initrd has entries below
  them (`/bin`, `/etc`) are materialised as nodes flagged `lower`.
- The initrd catalog in `ramfs.rs` stays immutable and compiled into the
  kernel. Tmpfs create, mkdir, unlink, rmdir and rename reject initrd files
  and initrd directories as sources or destinations, so a tmpfs entry can
  never shadow or replace an initrd entry. `prune_lower_dirs` removes empty
  `lower` directories again after their last tmpfs child disappears.
- `find_file` only returns live, linked file nodes. `retain` and `release`
  check live-file identity and `linked` state before changing `open_refs`.
- `SYS_SPAWN_PATH` continues to resolve executables from the read-only initrd
  catalog only; tmpfs files remain data-only.

### 2.3 Directories, unlink, rename and atomic replacement

- `create_dir` creates an empty directory under an existing or
  materialisable parent; it rejects root, initrd entries, existing names and
  invalid/missing parents. `remove_dir` removes only a linked, empty,
  non-lower tmpfs directory; root, initrd directories, non-empty directories
  and missing paths are rejected.
- `create_file` requires an existing or materialisable parent and rejects
  existing names, initrd entries and initrd directories. `unlink` removes only
  a linked tmpfs file. It detaches the name immediately, marks the node
  unlinked, and destroys it immediately when `open_refs == 0`; otherwise the
  inode and its data remain live until the last descriptor release, then
  `release` destroys the node. Lower directories left empty are pruned.
- `rename` parses source and destination canonical paths. The source must be a
  linked tmpfs entry; destination parents may be materialised lower
  directories, but existing initrd entries/directories cannot be overwritten.
  Moving a directory into its own subtree is rejected. Existing destination
  entries are replaced only when both source and destination are files: the
  destination is detached and marked unlinked (or freed when no descriptor
  refers to it), then the source is detached and relinked with the new name.
  Open descriptors on either file keep pointing at their own inode, so the
  replaced inode survives until its last descriptor closes. Renaming a file
  onto itself succeeds without change.
- If any allocation or validation step fails, the source is not moved. Lower
  directories created while probing a failed destination parent are pruned
  again.

### 2.4 Syscall ABI additions and descriptor lifetime

Syscalls 1-21 retain the Phase 14 ABI and semantics. Phase 15 adds:

| # | Name | Arguments | Result |
| --- | --- | --- | --- |
| 22 | `mkdir` | path pointer, length | 0 or -1 |
| 23 | `rename` | packed `old\0new\0` pointer, length | 0 or -1 |
| 24 | `rmdir` | path pointer, length | 0 or -1 |

Implementation details in `kernel/core/src/user.rs`:

- `SYS_MKDIR`, `SYS_RMDIR` and `SYS_UNLINK` validate the user path (length
  1..=128 bytes) and call the corresponding tmpfs operation. `SYS_RENAME`
  validates a packed two-path block of 3..=`MAX_RENAME_BLOCK` bytes
  (`MAX_PATH * 2 + 2 = 258`) and calls `tmpfs::rename`.
- Failures increment `invalid_calls` and return -1. Successful operations
  increment the dedicated counters (`mkdir_calls`, `rename_calls`,
  `rmdir_calls`, `unlink_calls`, and the existing create/truncate/write/seek
  counters).
- Each task slot has four open-file entries for `fd 3..6`, keyed by the
  current tagged PID. Entries record `KIND_INITRD` with a catalog index or
  `KIND_TMPFS` with a tmpfs handle, plus open flags and offset.
- `open` accepts `O_RDONLY = 0`, `O_WRONLY = 1`, `O_RDWR = 2`, `O_CREAT = 4`,
  `O_TRUNC = 8` and `O_APPEND = 16`. Initrd files accept only plain
  `O_RDONLY`. Opening an existing tmpfs file with `O_TRUNC` truncates it and
  counts a truncate call; creating a new tmpfs file counts a create call.
  Successful tmpfs opens call `tmpfs::retain`. `close` clears the descriptor
  entry and calls `tmpfs::release` for tmpfs entries.
- `write` to an ordinary open descriptor writes at the descriptor offset
  (appending at the current end when `O_APPEND` was set), and `seek` supports
  `SEEK_SET = 0`, `SEEK_CUR = 1` and `SEEK_END = 2`. For tmpfs descriptors,
  seeks allow offsets `0..=65536`; read and write remain capped at 4096 bytes
  per call.
- `kernel/core/src/task/mod.rs::finish_slot` now calls
  `crate::user::release_task_open_files(index)` when a task finishes. That
  helper releases every tmpfs handle owned by the slot's tagged PID and clears
  its descriptor entries, ensuring open-unlinked inodes and data buffers are
  freed even when the task exits without closing descriptors.

### 2.5 Diagnostics, ring-3 probes and self-tests

- `tmpfs::print_status` snapshots up to `MAX_SNAPSHOT = 12` live nodes under
  disabled interrupts, builds canonical paths, marks unlinked files as
  `(unlinked)`, insertion-sorts the snapshot by path and prints a table plus
  totals for all live nodes, bytes, heap nodes/capacity, peaks and data grows.
  The `tmpfs` shell command calls it.
- `tmpfs::validate` disables interrupts, records `heap::stats().used`, resets
  the tree, runs kernel-side validation, resets again, checks the tree is
  empty and the kernel heap used bytes match the starting value. Validation
  covers path rules, initrd rejection, nested directories, lower-directory
  materialisation/pruning, file growth from 64 bytes through 512 bytes up to
  the 64 KiB cap, zero gaps, truncation, rename/atomic replacement,
  open-unlinked descriptor lifetime, more than eight live entries and cleanup.
- `/bin/nano-cat`'s default ring-3 probe (`kernel/user/src/cat.rs::check_tmpfs`)
  exercises: nested `mkdir`, duplicates, missing parents, initrd/root/relative/
  trailing-slash/dot/dotdot rejection, `open` of a directory failing, `unlink`
  of a directory failing, `rmdir` of root/initrd/missing/non-empty failing and
  empty `rmdir` succeeding, nested file creation/read/write, `SEEK_END`
  relative overwrite, growth past 520 bytes with zero gap readback, growth to
  64 KiB with write clamping at 65530/65536 and a 0-byte full write, seeks
  past the cap/before zero/bad whence rejected, head/gap/tail readback,
  reopen read-only persistence and write rejection, `O_TRUNC` empty file,
  write-only read rejection, `O_APPEND` at end even after seek, file and
  directory rename, missing/initrd/cycle rename rejection, materialisation of
  lower `/etc` for a renamed file then unlink and `/etc` still immutable,
  atomic replacement with descriptors on both old and new inodes, an
  open-unlinked file shared by two descriptors surviving the first close and
  freed on the last close, and ten bulk files created/written/unlinked followed
  by directory cleanup to an empty overlay. It then prints:

  ```text
  [cat] tmpfs: dirs, rename, atomic replace, open-unlinked fds, 64 KiB growth ok
  ```

- `/bin/nano-helper unlinked` creates `/exit-open`, writes `linger`, unlinks
  the open file and exits with status 8 without closing the descriptor. This
  verifies that `release_task_open_files` frees the unlinked inode and data.
- Shell test check 17 (`run_filesystem_selftest`) still validates the ramfs
  catalog, spawns `/bin/nano-cat` by path and checks file syscalls/heap/reap.
  Check 18 (`run_tmpfs_selftest`) runs `tmpfs::validate`, spawns `/bin/nano-cat`
  and validates its counters, then spawns `/bin/nano-helper unlinked` and
  requires status 8, an empty overlay (0 nodes, 0 bytes, 0 unlinked-open) and a
  reaped task. Check 19 (`run_process_selftest`) preserves the Phase 14
  ring-3 `spawnv`/argv/env/allocator probe.
- The self-test driver still reports 19 checks. The shell prints
  `PHASE15 SELFTEST PASS` when the driver returns success and
  `PHASE15 SELFTEST FAIL` otherwise.

### 2.6 Version, shell, scripts and documentation

- Workspace/package version is `0.15.0` (`Cargo.toml`, `Cargo.lock`).
- Boot banner reports `Nano OS 0.15.0` and
  `Phase 15 - heap-backed tmpfs with directories, rename/atomic replace and
  open-unlinked files`.
- The embedded `/etc/version` reports `0.15.0`; `/etc/motd` reports
  `Nano OS 0.15.0 initrd (ramfs): 5 files, 3 executables`, matching the
  fresh initrd totals of 58,205 bytes on Legacy and 54,637 bytes on Modern.
- The shell help text describes the heap-backed tmpfs overlay and retains the
  same commands, including `tmpfs`, `ramfs`, `selftest`, `user`, `tasks`,
  `yield`, `sleep` and `exit`.
- `scripts/test.ps1` is updated for Phase 15: it expects `Nano OS 0.15.0`,
  the Phase 15 banner, `PHASE15 SELFTEST PASS`, checks 17-19 with the new
  counts/output, the new `[cat] tmpfs:` line, `User tmpfs` counters, the
  `ramfs` catalog with `nano-cat`, and the `tmpfs` empty-overlay report.
- `README.md` was rewritten for Phase 15 and `docs/phase15-report.md` was
  added.

## 3. Files touched

The Phase 15 work is concentrated in these files:

| File | Role |
| --- | --- |
| `kernel/core/src/tmpfs.rs` | Heap-backed tmpfs node tree, paths, directories, growth, truncate, unlink, rename/atomic replace, open-unlinked refcounts, stats, validation and status output |
| `kernel/core/src/user.rs` | Syscalls 22-24, tmpfs file operations, open-unlinked semantics, per-task release helper, updated checks 17-19 and counters |
| `kernel/core/src/task/mod.rs` | `finish_slot` calls `user::release_task_open_files` |
| `kernel/core/src/ramfs.rs` | Updated embedded `/etc/motd` and `/etc/version` text |
| `kernel/core/src/boot.rs`, `shell.rs`, `selftest.rs` | Phase 15 banner, help/status strings, self-test version text |
| `kernel/legacy/src/main.rs`, `kernel/modern/src/main.rs` | Version/Phase 15 references |
| `kernel/user/src/cat.rs` | Ring-3 tmpfs/directory/rename/atomic-replace/open-unlinked/64 KiB probe |
| `kernel/user/src/helper.rs` | `unlinked` task-exit cleanup probe (exit 8) |
| `kernel/user/src/runtime.rs` | Ring-3 wrappers/constants for `mkdir`, `rmdir`, `rename` |
| `kernel/user/src/main.rs` | Updated version strings |
| `Cargo.toml`, `Cargo.lock` | Version `0.15.0` |
| `scripts/test.ps1` | Phase 15 acceptance expectations |
| `README.md` | Phase 15 rewrite |
| `docs/phase15-report.md` | This report |

## 4. Verification

### 4.1 Build and unit tests

Build command:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/build.ps1
```

The fresh build succeeded and wrote `dist/phase15-build.log` (7,324 bytes).
The log contained only the known future-incompatibility warning about the
`core` package; no build error occurred.

Artifacts produced:

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 915,456 bytes (447 sectors) |
| `dist/NanoOS-Modern.iso` | 9,326,592 bytes (4,554 sectors) |
| `nano-kernel-legacy` (i686 ELF) | 173,052 bytes |
| `nano-kernel-modern` (x86-64 ELF) | 194,592 bytes |
| `nano-user` (i686 ELF) | 19,168 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 26,456 bytes |
| `nano-user` (x86-64 ELF) | 15,264 bytes |
| `nano-helper` (x86-64 ELF) | 12,728 bytes |
| `nano-cat` (x86-64 ELF) | 26,584 bytes |

Image hashes recorded from the built ISOs:

```text
NanoOS-Legacy.iso  SHA-256 43E2105197D3DA8DCF121ADF1BAB8D8089E41A78A1BA63D36787ED30FAAD225E
NanoOS-Modern.iso  SHA-256 20DC74C736DE7679A85499A24DF048C902BFEF11D2A81C399F2C378925FEC603
```

Embedded initrd totals: 58,205 bytes on Legacy (19,168 + 12,520 + 26,456 +
54 + 7) and 54,637 bytes on Modern (15,264 + 12,728 + 26,584 + 54 + 7).

Unit test command and result:

```powershell
cargo test -p nano-image-builder --release
```

- 9 tests passed, 0 failed, 0 ignored (`dist/phase15-unit.log`, 2,482 bytes):
  `fat16::tests::lfn_checksum_matches_reference_algorithm`,
  `fat16::tests::long_config_name_gets_lfn`, `fat16::tests::short_name_is_83`,
  `fat16::tests::builds_a_fat_image_with_efi_files`,
  `iso9660::tests::both_endian_u16`, `iso9660::tests::both_endian_u32`,
  `iso9660::tests::identifier_is_uppercased_and_validated`,
  `iso9660::tests::records_stay_within_sector`,
  `iso9660::tests::validation_checksum_is_zero`.

### 4.2 Acceptance matrix

Command:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild
```

`dist/phase15-acceptance.log` (7,078 bytes) ends with
`=== All Phase 15 tests passed ===`.

| Case | Edition / firmware | Input mode | Result |
| --- | --- | --- | --- |
| 1 | Legacy / BIOS (i686, Multiboot2), 64 MiB | Serial TCP, full command sequence | PASS, QEMU exit 33 |
| 2 | Modern / BIOS (x86-64, Limine), 256 MiB | Serial TCP, full command sequence | PASS, QEMU exit 33 |
| 3 | Modern / UEFI x64 (x86-64, Limine), 256 MiB | Serial TCP, full command sequence | PASS, QEMU exit 33 |
| 4 | Legacy / BIOS, 64 MiB | PS/2 keyboard via monitor (`help`) then `exit` | PASS, QEMU exit 33 |
| 5 | Modern / BIOS, 256 MiB | PS/2 keyboard via monitor (`help`), `mouse`, `exit` | PASS, QEMU exit 33 |
| 6 | Modern / BIOS, 256 MiB | PS/2 mouse moves + left click via monitor, `mouse`, `exit` | PASS, QEMU exit 33 |

Every case reported kernel boot success and verified expected output. The full
command sequence for cases 1-3 was `selftest`, `ramfs`, `tmpfs`, `display`,
`keyboard`, `input`, `mouse`, `clock`, `user`, `uptime`, `tasks`, `yield`,
`sleep`, `exit`. Fresh serial logs were saved as:

- `dist/serial-legacy-bios.txt` (14,163 bytes)
- `dist/serial-modern-bios.txt` (17,631 bytes)
- `dist/serial-modern-uefi.txt` (19,599 bytes)

### 4.3 Self-test results

Representative complete self-test output from the fresh Modern BIOS run
(Modern UEFI is identical except where noted):

```text
  [1/19] APIC timer          : PASS (5 ticks observed)
  [2/19] IDT breakpoint      : PASS (int3 returned)
  [3/19] frame allocator     : PASS (8 frames, pattern verified, freed, reused)
  [4/19] paging              : PASS (4-level, kernel mapped, scratch page mapped/unmapped)
  [5/19] heap allocator      : PASS (32 + 1024 + 4096 + 16384 B, alignment verified, balanced)
  [6/19] context switch      : PASS (A: 5 runs/4 loops, B: 5 runs/4 loops, reclaimed)
  [7/19] sleep/wakeup        : PASS (slept 5 ticks, 2 schedules, reclaimed)
  [8/19] wait queue          : PASS (blocked 3 ticks, 1 wakeup, per-task join, sleeping mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed)
  [9/19] keyboard input      : PASS (scancode decode, modifiers, multi-key repeat, 1 make/release events, ring ok)
  [10/19] display windows    : PASS (1280x800 @ 32 bpp, 3 windows, 116x45 console, 8 then 0 redraws, pixel ok, pointer/focus ok, key edit ok)
  [11/19] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 2391 TX by IRQ4, 2391 THRE interrupts, 0 pending)
  [12/19] user mode          : PASS (ring 3 ELF, int 0x80, exit 0, 44 writes, 43 syscalls, 15 rejected, helper+child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, named spawn ok, files 1/2/1, heap 5 pages/5 released, orphan reaped)
  [13/19] mouse input        : PASS (3-byte decode, buttons, overflow, queue ok)
  [14/19] wall clock         : PASS (2026-12-20 10:05:27 CMOS RTC, boot latch correlated, resync ok, subsecond 150 ms, 64-bit tick 215)
  [15/19] user fault handling: PASS (ring-3 #PF vector 14, error 0x4, ip 0x20000de7, addr 0x20200000, status -15, user access, address ok, reaped)
  [16/19] user protections   : PASS (rodata write blocked, guard page 0x201fa000 blocked, NX data blocked)
  [17/19] initrd ramfs       : PASS (5 files, 3 executables, lookup ok, named spawn exit 5, file open/read/close 25/22/25, heap 9 pages, reaped)
  [18/19] writable tmpfs     : PASS (create 14, mkdir 5, rmdir 5, rename 4, truncate 1, writes 22/74 B, seek 27, unlink 13, heap released 9 pages, overlay empty, exit cleanup freed, reaped)
  [19/19] process runtime    : PASS (argv/env stack, spawnv 1, last argc 4, allocator brk 15, 5 pages mapped/5 released, 6 rejected, reaped)
```

The self-test ended with `PHASE15 SELFTEST PASS` on all three main
configurations.

Differences observed in the fresh Legacy and Modern UEFI logs:

- Legacy check 1 is `PIC/PIT timer : PASS (5 ticks observed)`; check 4 is
  `PASS (PAE, 4 GiB identity, 2 MiB pages)`; check 7 slept 6 ticks; check 8
  blocked 2 ticks; check 10 is `display console : PASS (VGA text 80x25, cell
  ok)`; check 11 measured 1506 TX by IRQ4 and 1506 THRE interrupts; check 12
  reported 43 syscalls; check 14 reported subsecond 420 ms and 64-bit tick
  142; check 15 reported error 0x5 and ip 0x20001301; check 16 reported
  `NX data not advertised (skipped)`.
- Modern UEFI check 12 reported 45 syscalls; check 14 reported subsecond
  70 ms and 64-bit tick 207. Checks 17-19 were identical on all three
  configurations.

Fresh user-mode instrumentation printed during check 12 on Modern BIOS
(`[user]` lines, child pid 1797, exit status 7; orphan parent exited with
code 9; `wait_status` before reap 7, after reap -1) ended with:

```text
[user] helper pid=1541 status=3
[user] child pid=1797, exiting with code 7
[user] wait_status before reap=7
[user] child pid=1797 wait status=7
[user] wait_status after reap=-1
[user] orphan parent: spawning child and exiting without wait
[user] child pid=2053, exiting with code 9
```

### 4.4 Feature evidence for Phase 15

- **Heap-backed directories, rename and atomic replacement:** check 18's
  counter line on all three configurations is exactly
  `PASS (create 14, mkdir 5, rmdir 5, rename 4, truncate 1, writes 22/74 B,
  seek 27, unlink 13, heap released 9 pages, overlay empty, exit cleanup
  freed, reaped)`. The ring-3 probe printed
  `[cat] tmpfs: dirs, rename, atomic replace, open-unlinked fds, 64 KiB growth
  ok` on all three.
- **64 KiB growth and peak usage:** the `tmpfs` shell command after the
  self-test reported
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity, peak 13 nodes / 65536 B, 55 data grows` on all three
  configurations, demonstrating the peak 64 KiB file buffer and 13 live nodes
  (more than the old 8-slot table).
- **Open-unlinked and task-exit cleanup:** the `/bin/nano-helper unlinked`
  probe (part of check 18) created and unlinked `/exit-open` with `linger`
  still open and exited with status 8; the check passed only when the overlay
  had 0 nodes/bytes/unlinked-open afterward (`exit cleanup freed`).
- **Initrd immutability and ramfs catalog:** check 17 passed with `file
  open/read/close 25/22/25` and `heap 9 pages` on all three. The `ramfs`
  command printed 5 files, 3 executables and totals:
  - Legacy: `Total: 5 files, 3 executables, 58205 bytes; immutable, no
    directories or allocation`
  - Modern: `Total: 5 files, 3 executables, 54637 bytes; immutable, no
    directories or allocation`
- **Cumulative user tmpfs counters:** the `user` command reported on all three
  configurations:
  `User tmpfs : 0 live nodes (0 dirs, 0 files, 0 unlinked-open, 0 B stored,
  0 B capacity, 64 KiB cap), 29 create, 10 mkdir, 10 rmdir, 8 rename, 2
  truncate, 45 file writes (154 bytes), 54 seek, 27 unlink`.
  `User initrd` reported `5 files (3 executables), 52 open, 46 read (444
  bytes), 51 close, 71 brk (last 0x20100000, 28 heap pages mapped, 28
  released)` on all three.
- **Startup vectors, spawnv and allocator preserved:** check 19 passed on all
  three with `argv/env stack, spawnv 1, last argc 4, allocator brk 15, 5 pages
  mapped/5 released, 6 rejected, reaped`. The probe printed
  `[cat] startup: argc=3 argv=[/bin/nano-cat, procs, alpha]`, `[cat] env:
  OS=Nano OS VERSION=0.15.0 PATH=/bin ARCH=x86-64` (Legacy `ARCH=i686`),
  `[helper] argv: argc=4 /bin/nano-helper run one two`, the matching
  `[helper] env:` line and `[cat] spawnv: /bin/nano-helper argc=4 status=3
  reaped`.
- **Other regression checks:** checks 1-16 all passed on all three
  configurations, including user fault handling, protections, wall clock,
  mouse input, keyboard/GUI display tests and wait queues. The acceptance
  keyboard and mouse cases also passed their expected output checks.

### 4.5 Measured consumption, counters and timing

#### Artifact sizes

| Artifact | Phase 14 (historical) | Phase 15 | Difference |
| --- | --- | --- | --- |
| `NanoOS-Legacy.iso` | 899,072 B | 915,456 B | +16,384 B |
| `NanoOS-Modern.iso` | 9,308,160 B | 9,326,592 B | +18,432 B |
| `nano-kernel-legacy` | 156,600 B | 173,052 B | +16,452 B |
| `nano-kernel-modern` | 178,112 B | 194,592 B | +16,480 B |
| i686 `nano-user` | 19,168 B | 19,168 B | 0 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 20,104 B | 26,456 B | +6,352 B |
| x86-64 `nano-user` | 15,264 B | 15,264 B | 0 B |
| x86-64 `nano-helper` | 12,728 B | 12,728 B | 0 B |
| x86-64 `nano-cat` | 20,256 B | 26,584 B | +6,328 B |
| Legacy serial log | 13,985 B | 14,163 B | +178 B |
| Modern BIOS serial log | 17,452 B | 17,631 B | +179 B |
| Modern UEFI serial log | 19,577 B | 19,599 B | +22 B |
| Embedded initrd (Legacy) | 51,853 B | 58,205 B | +6,352 B |
| Embedded initrd (Modern) | 48,309 B | 54,637 B | +6,328 B |

Phase 14 historical sizes are taken from `docs/phase14-report.md`. Phase 15's
kernel growth reflects the new `tmpfs.rs`, syscall handlers (22-24), cleanup
hook, counters/diagnostics and selftest changes. The `nano-cat` ELF growth
reflects the ring-3 tmpfs probe; `nano-user` and `nano-helper` sizes did not
change in this build.

#### Headless timing

Single-sample PowerShell stopwatch around `scripts/run-qemu.ps1` (includes
QEMU startup/shutdown and OVMF for UEFI; not a benchmark):

| Configuration | Boot + `exit` | Boot + full command sequence |
| --- | --- | --- |
| Legacy / BIOS | 2.48 s | 5.91 s |
| Modern / BIOS | 3.28 s | 8.10 s |
| Modern / UEFI | 6.39 s | 11.34 s |

The timing logs were written to temporary files; the canonical fresh serial
logs are the `dist/serial-*.txt` files listed in section 4.2.

#### Fresh diagnostic counters

- Boot heap report: `Heap : 256.0 KiB total, 0 B used, 256.0 KiB free, 1
  chunks` on all three; frame allocator reported 15,973 total/free frames on
  Legacy, 64,970 on Modern BIOS and 51,881 on Modern UEFI.
- Display refresh at `display`: Legacy `VGA text 80x25, mirrored`; Modern BIOS
  `14 frames, 76 row redraws, 237 rows skipped` with console `cursor 23,44
  scrolls 193`; Modern UEFI `15 frames, 86 row redraws, 248 rows skipped` with
  `scrolls 209`.
- Serial input at `input` (all three): `44 serial bytes, 0 keyboard bytes`,
  wait queue `6 blocks, 6 wakeups (0 from timer polls)`, RX ring `44 bytes
  received by IRQ4, 0 dropped`. COM1 TX:
  - Legacy: `7030 queued, 7030 sent by THRE IRQ, 0 polled, 4351 THRE
    interrupts, 0 pending, high water 123`.
  - Modern BIOS: `8738 queued, 8738 sent by THRE IRQ, 0 polled, 5895 THRE
    interrupts, 0 pending, high water 123`.
  - Modern UEFI: `8737 queued, 8737 sent by THRE IRQ, 0 polled, 5894 THRE
    interrupts, 0 pending, high water 123`.
- `user` command cumulative `User ABI`:
  - Legacy: `121 write calls (2441 bytes), 11 exit calls, 4 getpid, 5 yield,
    2 sleep, 4 uptime`.
  - Modern BIOS: `122 write calls (2487 bytes), 11 exit calls, 4 getpid, 6
    yield, 2 sleep, 4 uptime`.
  - Modern UEFI: `122 write calls (2487 bytes), 11 exit calls, 4 getpid, 8
    yield, 2 sleep, 4 uptime`.
- `User launch` on all three: `3 spawn, 1 named spawn, 1 spawnv (last argc
  4), 5 wait (last child pid 2308 on Legacy, 2309 on Modern, status 3)`;
  `wait_status` total was 9 on Legacy and 10 on Modern BIOS/UEFI; `arg` total
  was 11 on Legacy and 12 on Modern; one `clock` and one `clock_ms` call
  remained.
- `User faults`: Legacy `3 terminated, last vector 14, error 0x4, ip
  0x0000000020001114, addr 0x00000000201fa000`; Modern `4 terminated, last
  vector 14, error 0x15, ip 0x0000000020002030, addr
  0x0000000020002030`.
- `User task` completed with exit status 0 in slot 2 on Legacy and slot 3 on
  Modern; final `tasks` dispatch counters were Legacy `350 timer entries, 258
  context switches`, Modern BIOS `497 timer entries, 449 context switches`,
  Modern UEFI `494 timer entries, 456 context switches`.
- RTC/wall-clock check 14 dates were 2026-12-20 on all three: Legacy 10:05:20
  (420 ms, 64-bit tick 142), Modern BIOS 10:05:27 (150 ms, tick 215), Modern
  UEFI 10:05:39 (70 ms, tick 207). `clock` resync reported 3 RTC reads/1
  offset increase on Legacy and 4 reads/0 increases on both Modern
  configurations, with 0 lagging reads and 0 busy skips.

## 5. Implementation decisions and notes

- **Dynamic tree instead of fixed slots:** each tmpfs file or directory is a
  separate heap node; sibling/child lists provide path lookup by component.
  This removes the old eight-entry static array and fixed path/component
  limits while still rejecting invalid path forms instead of normalizing them.
- **64 KiB cap and doubling growth:** initial 64-byte buffers avoid allocating
  64 KiB for small files. Growth doubles capacity, copies current bytes and
  frees the old buffer; writes beyond the cap store the fitting prefix and
  return the stored count, matching the ring-3 truncation assertions.
- **Lower-layer materialisation:** keeping initrd immutable while allowing
  writes such as `/etc/cat-lower` requires materialised directory nodes for
  existing initrd directories. Flagging them `lower` lets the implementation
  prune them when empty and reject `rmdir` on them, preserving the read-only
  view without a general mount system.
- **Open-unlinked inode lifetime:** `linked` plus `open_refs` on the node is
  the minimal state needed to keep a file's data readable after its name is
  gone. `retain` is called on `open`, `release` on `close`; `unlink` and
  atomic replacement both detach names and defer destruction while references
  remain. `release_task_open_files` closes this lifetime on task exit without
  requiring every task to close descriptors explicitly.
- **Atomic replacement:** destination file nodes are marked unlinked and
  detached before the source is relinked. Existing descriptors keep their
  private handle, so both old and replaced inodes remain readable until their
  respective last closes. Directories cannot be replaced.
- **Introspection:** peak counters and data-growth counts are retained as
  process-lifetime statistics for diagnostics (`tmpfs` shell command and
  self-test output); live counts and bytes return to zero after cleanup.
- **No external dependencies or new toolchain requirements:** the module uses
  the existing kernel heap, interrupt masking and `println!`; no allocator,
  filesystem library or host tool was added.

## 6. Known limitations

- **No mount points, policy, metadata or persistence:** tmpfs is a single
  writable overlay above the immutable initrd; there is no user-visible mount
  table, mount/unmount syscall, quota policy, permissions, ownership, mode
  bits, timestamps, hard/symbolic links, device nodes or persistence across
  reset/shutdown. The overlay is volatile kernel heap memory and is lost on
  reset.
- **Bounded paths and files:** canonical absolute paths max 128 bytes with
  32-byte components; max file size 64 KiB; total live entries and bytes are
  bounded by available kernel heap (256 KiB initial heap in the tested boots)
  and can fail cleanly when exhausted. `rename` of a directory does not
  replace an existing entry and does not implement full POSIX cross-directory
  replacement rules.
- **Process model unchanged:** no `fork`/`exec`, descriptor inheritance across
  spawn, `dup`, pipes, sockets, special files, signals, job control, process
  groups or shared memory. Each task has four descriptor slots `fd 3..6`
  keyed by tagged PID. Spawning always loads a fresh address space from an
  initrd ELF; tmpfs files are data-only and cannot be executed.
- **Fixed startup vectors:** at most seven extra arguments of 1..64 bytes,
  packed `spawnv` block at most 512 bytes, startup area 1024 bytes, fixed
  four-entry environment (`OS`, `VERSION`, `PATH`, `ARCH`); no `auxv`,
  mutable environment, command-line quoting/expansion or libc.
- **Syscall limits:** `write`/`read` capped at 4096 bytes per call; tmpfs
  seeks allow offsets `0..=65536`; `int 0x80` used on both editions; pointer
  validation checks ranges are in the mapped user window but software does
  not re-check per-page read/write permissions for every syscall path.
- **Allocator scope:** kernel heap is first-fit free-list with fixed initial
  capacity; ring-3 `Heap` is single-threaded linear first-fit, alignment up to
  one page, bounded by the fixed user window/guard page; no `mmap`/`munmap`,
  leak detection, compaction/GC or automatic interior-shrink.
- **Scheduler and task limits unchanged:** eight task slots, 16 KiB kernel
  stacks, generation-tagged 32-bit PIDs, strict round-robin with a 10 ms
  tick, 500-tick `wait` timeout, FIFO/timed wait queues, sleeping/timed-lock
  mutex, reparenting to PID 0 and idle orphan reaping. No SMP, priorities,
  condition variables, semaphores or events. Ring-3 faults terminate only the
  faulting task (`status = -(vector + 1)`), while kernel-mode faults halt.
- **User-mode constraints:** fixed 2 MiB user window
  (`0x2000_0000..0x2020_0000`), ELF segments below `0x2010_0000`, four stack
  pages and an explicit unmapped guard page at `0x201FA000`; no demand
  paging, ASLR, copy-on-write, swapping or threads.
- **Legacy specifics:** Limine Multiboot2 is used instead of GRUB (GRUB not
  tested or shipped). Legacy's raw E820 map and top-down Limine allocations
  require long-lived kernel allocations not to assume the top of RAM is free.
  Legacy uses PAE 2 MiB supervisor identity mappings plus 4 KiB user pages.
  Its tested CPU does not advertise NX, so `IA32_EFER.NXE` is off and the NX
  probe is skipped; its fault-test #PF reports error `0x5` because address 0
  is mapped present-supervisor rather than non-present.
- **Platform and verification scope:** only QEMU TCG on Legacy BIOS, Modern
  BIOS and Modern UEFI x64 was tested; no real hardware, KVM, SMP, USB, ACPI
  MADT parsing or Secure Boot. Legacy headless QEMU does not expose a PS/2
  auxiliary mouse (`Mouse : not detected`), though the decoder is exercised
  synthetically; Modern reports `Mouse : present, streaming`. The GUI is the
  fixed three-window text-mode window manager without dragging, back buffer
  or widgets. RTC resync is coarse and one-directional; no timezone/DST/NTP.
  See `docs/phase13-report.md` and `docs/phase14-report.md` for earlier
  consolidated limitations that still apply.

## 7. Recommended next task: Phase 16

1. **Mount-layer and metadata work:** add a mount table/policy above the
   immutable initrd, per-file metadata (permissions, ownership, timestamps),
   stronger directory-entry invariants, wider path/name limits and an optional
   snapshot/dump/persistence path for tmpfs.
2. **Process model completion:** `fork`/`exec` or a descriptor-inheriting
   spawn variant, mutable/custom environment and argument handling, signals,
   and a larger/dynamic task table; stress-test concurrent children, orphans
   and descriptor reuse across task exit.
3. **Synchronisation and GUI framework:** condition variables/semaphores,
   sorted wait deadlines, multi-task lock contention stress, and
   overlapping/draggable windows with a back buffer, rectangular damage,
   widgets and a terminal surface consumer.
4. **Platform and verification:** real-hardware trial (PS/2 mouse on Legacy,
   UART timing), NX-capable Legacy CPU verification, ACPI MADT parsing, KVM
   and Secure Boot evaluation, and broader serial TX/RX stress.
