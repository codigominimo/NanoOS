# Nano OS - Phase 14 report

## 1. Objective

Phase 14 implemented the first item recommended by Phase 13's report within a
bounded, testable scope: kernel-built `argv`/`envp` startup vectors on the user
stack, the `spawnv` system call for passing arguments to a spawned program, a
general-purpose free-list user heap allocator (splitting, coalescing,
`realloc`, page release) and stress tests for it, plus the corresponding
self-test, program updates, version and documentation changes:

- Build the initial process stack in the kernel: `argc`, `argv[0..argc]`, a
  null word, `envp[0..4]`, a second null word and NUL-terminated strings, with
  `argv[0]` always the executable's initrd path and a fixed default
  environment (`OS=Nano OS`, `VERSION=0.14.0`, `PATH=/bin`,
  `ARCH=x86-64`/`i686`). Pass the initial stack pointer to ring-3 `_start`
  (which must preserve it before aligning the stack) and expose read accessors
  through the shared runtime's `Startup` type.
- Add `SYS_SPAWNV` (21): a packed NUL-terminated argument block (path first,
  then extra arguments, terminated by an empty string / trailing double NUL).
  Limits: block 1..=512 bytes, at most seven extra arguments, 1..=64 bytes
  per extra argument. Spawn the executable from the initrd with its startup
  vectors and record `SPAWNV_CALLS` and `LAST_ARGC` only on success.
- Replace the runtime's strict-LIFO bump `Heap` with a general free-list
  allocator on top of `brk`: 16-byte headers with boundary tags, first-fit
  allocation with alignment padding and block splitting, `free` with
  coalescing of both neighbours, `realloc` in place or by moving, trailing
  page release back to `brk`, and a 64-block mixed-size stress test.
- Extend the three ring-3 programs: `nano-user` validates its startup vectors
  and exercises the new allocator; `nano-helper` validates `argv`/`envp` and,
  in `spawnv` mode (`argc = 4`: `run one two`), echoes and exits 3; `nano-cat`
  validates its vectors always and, when spawned with the two extra arguments
  `procs alpha` (`argc = 3`), runs the allocator stress test, spawns
  `/bin/nano-helper` through `spawnv` with `run one two`, checks rejection of
  six invalid `spawnv` blocks and exits 6 (otherwise it keeps the Phase 13
  initrd/tmpfs/heap probe and exits 5).
- Bump the system to 0.14.0 and extend the self-test from 18 to 19 checks
  with `[19/19] process runtime`, renumber the other checks to `/19`, update
  the acceptance script, README and this report.

The two targets and boot paths remain independent:

| Image | Architecture | Firmware / boot protocol |
| --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 | BIOS / Multiboot2 (Limine 12.11.3) |
| `NanoOS-Modern.iso` | x86-64 | BIOS and UEFI x64 / Limine protocol (revision 6) |

## 2. What was implemented

### 2.1 Kernel-built startup stack

- `kernel/core/src/user.rs` adds `write_user_bytes`, `write_user_word` and
  `build_startup_stack(root, argv, env)`. Because the new address space is not
  the active one while a process is being created, words and strings are
  copied through the physical frame behind each mapped stack page
  (`paging::user_page` + `paging::phys_to_virt`), handling writes that span
  page boundaries.
- Stack layout from the returned stack pointer upwards, word-sized (`usize`)
  for each target:
  `argc`, `argv[0..argc]` pointers, one null word, `envp[0..envc]` pointers,
  a second null word, then the NUL-terminated argument and environment strings
  in the same order. The stack pointer is 16-byte aligned and strings are
  written directly above the arrays.
- Size limit: the computed `words * word_size + sum(len + 1)` must not exceed
  `STARTUP_STACK_MARGIN = 1024` bytes on the top user stack page, and the
  resulting pointer must stay at or above `USER_STACK_TOP - 4 * PAGE_SIZE`.
  The stack pages were already mapped writable, zeroed and non-executable by
  the ELF loader.
- `load_elf(root, bytes, path, extra_args)` now returns `(entry, startup_sp)`.
  It enforces `extra_args.len() <= MAX_EXTRA_ARGS = 7`, builds `argv` with
  `argv[0] = path.as_bytes()` and the extra arguments after it, appends
  `default_env()`, and builds the startup stack.
- `spawn_path_args(path, extra_args, arg, fault_test, parent_pid)` validates
  the initrd path (executable entry), argument count and each extra argument
  (non-empty, at most `MAX_ARG_LEN = 64` bytes), then calls
  `spawn_program_mode(name, path, elf, extra_args, arg, fault_test, parent_pid)`.
  `spawn_program` now passes `/bin/nano-user` as `argv[0]`, and `spawn_path`
  forwards its path with no extra arguments. `spawn_program_mode` passes the
  returned `startup_sp` to `task::spawn_user`, which already accepted an
  initial stack pointer.
- Default environment (fixed, four entries): `OS=Nano OS`,
  `VERSION=0.14.0`, `PATH=/bin`, and `ARCH=x86-64` on Modern or `ARCH=i686`
  on Legacy.

### 2.2 `SYS_SPAWNV` (system call 21)

- New constants in both `user.rs` and `runtime.rs`: `SYS_SPAWNV = 21`,
  `MAX_SPAWN_BLOCK = 512`, `MAX_EXTRA_ARGS = 7`, `MAX_ARG_LEN = 64`.
- `runtime::spawnv(block, arg)` invokes `int 0x80` with the block pointer,
  block length and the legacy startup `arg` word.
- Kernel parsing (`parse_spawnv` in `user.rs`): the block must be 1..=512
  bytes and is split on NUL bytes into non-empty NUL-terminated parts until
  an empty string is found; the block must end immediately after that
  terminator (trailing bytes or a missing double NUL are rejected). The first
  part is the path (1..=64 bytes, valid UTF-8, exact initrd lookup, must be
  executable); each subsequent part is an extra argument (1..=64 bytes, at
  most seven). An empty block, missing path, non-executable path, too many
  arguments and oversized argument all fail.
- On success the kernel spawns through `spawn_program_mode` with
  `argv[0] = file.path` and the extra arguments, increments `SPAWNV_CALLS`,
  sets `LAST_CHILD_PID`, and sets `LAST_ARGC` to `extra_count + 1` (observed
  `4` for `/bin/nano-helper run one two`). Any parse rejection increments
  `INVALID_CALLS` and returns `-1`; `LAST_ARGC` is left unchanged by failed
  calls because it is only stored after a successful spawn.
- New stats fields `spawnv_calls` and `last_argc` feed the `User launch` line:
  `... 1 spawnv (last argc 4) ...`.

### 2.3 Shared ring-3 runtime: `Startup` and general `Heap`

- `kernel/user/src/runtime.rs` is still compiled into all three ring-3
  programs as `mod runtime;` and now defines syscall 21 plus the startup
  accessors and the rewritten allocator.
- `Startup::from_stack(stack)` wraps the pointer passed by `_start` and
  provides `argc()`, `arg(index) -> Option<&[u8]>`, `env_count()`,
  `env(index)` and `env_get(name) -> Option<&[u8]>` (returns the value bytes
  after `=`). Strings are bounded to 4096 bytes, environment scans stop at 64
  entries, and null pointers are handled without dereferencing.
- `Heap` layout: every block starts with a 16-byte header `(size_with_flags,
  previous_size)` at a 16-byte-aligned address. `word0` stores the total block
  size (header + payload, low bits masked) with bit 0 set while used; `word1`
  stores the previous physical block's size as a boundary tag. Blocks live
  contiguously from the initial page-aligned break (`base`) to `blocks_end`;
  `mapped_end` tracks the last value passed to `brk`. `MIN_BLOCK = 32`,
  `GRANULARITY = 16`; payload sizes are rounded up to 16 bytes.
- `alloc(size, align)`: rejects zero size, non-power-of-two alignment or
  alignment above `PAGE_SIZE` (4096). It scans the block chain for the first
  free block that fits, inserting front padding for alignments above 16
  (padding is either zero or at least `MIN_BLOCK`) and splitting off a free
  tail block when the remainder is at least `MIN_BLOCK`. If no block fits, a
  trailing free block is extended (growing `brk` in whole pages through
  `ensure_mapped`) or a fresh block is appended. Returned pointers are
  payload starts and 16-byte aligned; freshly mapped pages read as zero.
- `free(pointer)`: rejects null pointers, misaligned pointers, interior or
  foreign pointers, out-of-range blocks and already-free blocks without
  changing state. On success it clears the used bit, coalesces with a free
  next block and then with a free previous block using the boundary tags,
  updates the following block's `prev_size`, increments the free counter and
  calls `shrink_tail()`.
- `realloc(pointer, new_size)`: rejects null/foreign/free pointers and zero
  sizes. A request no larger than the current payload splits off a free tail
  in place (when large enough) and returns the same pointer. Growing first
  tries to merge with a free next block; if it fits, it grows in place and
  splits/absorbs the remainder. Otherwise it allocates a new 16-byte-aligned
  block, copies `min(old_payload, new_size)` bytes, frees the old block and
  returns the new pointer. `reallocs` is incremented on each successful call.
- `shrink_tail()` returns trailing whole pages by calling `brk` to the
  page-rounded start of the last free block, releasing pages at the top of
  the heap while keeping `blocks_end`/`mapped_end` consistent; when the heap
  becomes completely free it shrinks back to `base`. At most one partially
  used page remains mapped as slack when the remaining free size is below
  `MIN_BLOCK`.
- Counters and getters: `base()`, `brk_end()`, `bytes_in_use()`,
  `live_blocks()`, `allocation_count()`, `free_count()`, `realloc_count()`,
  `brk_grow_count()` and `brk_shrink_count()`.

### 2.4 Ring-3 programs

- **`_start` in all three programs** now captures the initial stack pointer
  before aligning the stack. On x86-64: `mov rdi, rsp; and rsp, -16; xor rbp,
  rbp; call user_main`. On i686: `mov eax, esp; and esp, -16; sub esp, 12;
  push eax; xor ebp, ebp; call user_main` (the saved SP becomes the first
  argument on the stack). `user_main(start: *const usize)` constructs
  `Startup::from_stack(start)`.
- **`nano-user`** verifies at startup `argc == 1`, `argv[0] ==
  "/bin/nano-user"`, `env_count == 4` and all four environment values (plus a
  missing lookup returning `None`), printing
  `[user] startup stack vectors mismatch` and exiting 1 on failure. Its
  existing lifecycle, protection-mode (`arg` 3/4/5) and initrd/tmpfs/heap
  probes remain, and its allocator test now uses the general `Heap`:
  allocate 128 bytes (align 16) and 2048 bytes (align 8), write markers at
  block start/tail, grow the first block to 300 bytes with `realloc`, verify
  alignment and preserved bytes, shrink it to 64 bytes and require the same
  pointer and preserved head, write `0x7E`, free the second and shrunk blocks,
  reject a double free, require `live_blocks() == 0`, `bytes_in_use() == 0`,
  `brk_end() == heap_base` and `SYS_BRK` query equal to `base`. The success
  line is `[user] heap: grew 3 pages at 537919488, zeroed and pattern ok;
  shrink/regrow and allocator ok`.
- **`nano-cat`** validates its startup vectors (argc >= 1, argv[0] ==
  `/bin/nano-cat`, four environment entries and their values) and any failed
  expectation prints `[cat] FAIL: ...` and exits 4. With `argc == 1` it keeps
  the Phase 13 `/etc/motd` read/EOF/close checks, negative initrd/tmpfs
  checks, the full 512-byte tmpfs probe, heap grow/shrink/regrow checks and
  the allocator check, printing `[cat] allocator: first-fit, coalesce,
  realloc, 64-block stress ok` and exiting 5. With extra arguments it requires
  exactly `argc == 3`, `argv[1] == "procs"` and `argv[2] == "alpha"`, prints
  `[cat] startup: argc=3 argv=[/bin/nano-cat, procs, alpha]` and
  `[cat] env: OS=Nano OS VERSION=0.14.0 PATH=/bin ARCH=<arch>`, runs
  `check_allocator()`, runs `check_spawnv()` and exits 6.
- **`check_allocator()`** in `nano-cat` exercises: first-fit layout with two
  blocks, alignment, non-overlap, invalid frees (interior, misaligned, null),
  a growing `realloc` that must move because the second block is live,
  preserved head/tail data and second-block marker, an in-place shrinking
  `realloc` returning the same pointer, double-free rejection, zero live
  blocks/bytes and `brk` restored to base. It then allocates three 100-byte
  blocks, frees the middle one, allocates 80 bytes and requires reuse of the
  middle address (first-fit) with zero-filled content, frees everything and
  checks the break; then allocates two 64-byte blocks, frees the second and
  requires realloc of the first to 128 bytes to stay in place with data
  intact, then frees and checks the break. Finally it allocates 64 blocks of
  sizes `16 + (index % 7) * 24` bytes (16..160 bytes, align 16), writes head
  and tail markers, frees the even blocks and verifies all odd survivors'
  markers, frees the odd blocks, and requires `live_blocks() == 0`,
  `bytes_in_use() == 0`, `brk_end() == base` and `current_brk() == base`.
- **`check_spawnv()`** in `nano-cat` spawns `/bin/nano-helper` with the block
  `/bin/nano-helper\0run\0one\0two\0\0`, polls `wait_status` up to 200 times
  (yielding), requires status 3, reaps with `wait` (also 3) and prints
  `[cat] spawnv: /bin/nano-helper argc=4 status=3 reaped`. It then checks six
  rejected calls: a block missing the terminator, a missing path, a
  non-executable `/etc/motd`, eight extra arguments (limit is seven), an
  oversized 63-byte-plus argument, and an empty block `"\0"`. Each must
  return `-1`, and those failures increment the kernel's invalid-call counter.
- **`nano-helper`** validates its vectors on every launch and exits 4 on
  failure; it keeps the `.rodata`/`.data` read/write check. If `argc > 1` it
  requires exactly `argc == 4` with `argv[1] == "run"`, `argv[2] == "one"`,
  `argv[3] == "two"`, prints
  `[helper] argv: argc=4 /bin/nano-helper run one two` and `[helper] env:
  OS=Nano OS VERSION=0.14.0 PATH=/bin ARCH=<arch>`, and exits 4 if validation
  fails. It still prints `[helper] ring-3 helper program (id 1), rodata/data
  ok` and exits 3.

### 2.5 Self-test changes

- `selftest.rs` now runs 19 checks and calls
  `crate::user::run_process_selftest()` as check 19. All check prefixes were
  renumbered from `/18` to `/19`.
- **Check 12 (`[12/19] user mode`)** has the same thresholds as Phase 13
  (ring-3 ELF, four exits, named helper status 3, embedded helper, child
  status 7, non-reaping `wait_status`, orphan reaping, at least ten rejected
  calls, >=5 `brk` calls, >=4 mapped heap pages and >=1 released page) and its
  evidence now includes the new allocator's `brk` traffic; fresh runs report
  `heap 5 pages/5 released`.
- **Check 17 (`[17/19] initrd ramfs`)** and **check 18 (`[18/19] writable
  tmpfs`)** keep their requirements; the allocator stress test adds break
  traffic so both fresh `nano-cat` runs now report `heap 9 pages` (check 17)
  and `heap released 9 pages` (check 18) instead of 7.
- **Check 19 (`[19/19] process runtime`)** snapshots the stats, spawns
  `/bin/nano-cat` with extra arguments `["procs", "alpha"]` via
  `spawn_path_args`, joins it with a 1000-tick timeout, requires it finished
  and reaped with exit status 6, and requires `spawnv` delta exactly 1,
  `last_argc == 4`, at least four `brk` calls, at least two mapped and two
  released heap pages, and at least six rejected calls. On success it prints
  `[19/19] process runtime    : PASS (argv/env stack, spawnv 1, last argc 4,
  allocator brk 15, 5 pages mapped/5 released, 6 rejected, reaped)` and the
  run ends with `PHASE14 SELFTEST PASS`.

### 2.6 Version, shell, scripts and documentation

- Cargo manifests/lockfile and kernel version strings were bumped to 0.14.0:
  `nano-core` `VERSION`, `/etc/motd` (`Nano OS 0.14.0 initrd ...`) and
  `/etc/version`, the boot banner (`Nano OS 0.14.0 ...` and the Phase 14
  description), the framebuffer console title and the `info`/`version` output.
- `shell.rs` updates the `user`/`selftest` help lines and the `User` summary
  line to mention argv/env, `spawnv` and the process runtime; the self-test
  wrapper prints `PHASE14 SELFTEST PASS/FAIL`.
- `scripts/test.ps1` is the Phase 14 acceptance test: Phase 14 banner and
  version, `PHASE14 SELFTEST PASS`, `/19` check numbering, the `User launch`
  `spawnv (last argc 4)` text, `wait_status (last 3)`, 0.14.0 motd/cat/helper
  expectations, the updated `[cat] allocator`, `[cat] startup`, `[cat] env`,
  `[helper] argv`, `[helper] env` and `[cat] spawnv` lines, `[17/19]`/`[18/19]`
  with `heap 9 pages`/`heap released 9 pages`, `[19/19] process runtime` with
  `argv/env stack, spawnv 1, last argc 4` and `5 pages mapped/5 released, 6
  rejected, reaped`, updated help text for `selftest`, and `All Phase 14 tests
  passed` / `Phase 14 test(s) failed`.
- `README.md` was updated for Phase 14 (milestone, features, 19-check sample,
  command table, samples, acceptance description, layout, boot descriptions,
  implementation notes, measured results, limitations and Phase 15
  recommendation). This report is new.

## 3. Files touched

- Modified: `Cargo.toml`, `Cargo.lock`, `kernel/core/src/lib.rs`,
  `kernel/core/src/ramfs.rs`, `kernel/core/src/user.rs`,
  `kernel/core/src/selftest.rs`, `kernel/core/src/shell.rs`,
  `kernel/core/src/boot.rs`, `kernel/core/src/framebuffer.rs`,
  `kernel/user/src/runtime.rs`, `kernel/user/src/main.rs`,
  `kernel/user/src/helper.rs`, `kernel/user/src/cat.rs`,
  `kernel/legacy/src/main.rs`, `kernel/modern/src/main.rs`,
  `scripts/test.ps1`, `README.md`.
- New: `docs/phase14-report.md`.
- Regenerated: `dist/NanoOS-Legacy.iso`, `dist/NanoOS-Modern.iso`,
  `dist/phase14-acceptance.log` and three fresh `dist/serial-*.txt` logs.
- No changes were needed in `scripts/build.ps1`, `scripts/run-qemu.ps1`,
  `kernel/core/build.rs`, `tools/image-builder`, `kernel/core/src/tmpfs.rs`,
  the task module, or the paging backends: `task::spawn_user` and the paging
  helpers already accepted an initial stack pointer, and the image builder
  already embedded the three ring-3 ELFs.

## 4. Verification

### 4.1 Build and unit tests

`powershell -ExecutionPolicy Bypass -File scripts/build.ps1` completed with
exit code 0 and produced both ISOs and all ELFs (two kernels and three user
programs per target). The build log contained only the known
future-incompatibility warning about the `core` package built through
`-Z build-std`; no new compiler warnings appeared.

`cargo test -p nano-image-builder --release` passed all 9 unit tests (exit
code 0).

### 4.2 Acceptance matrix

`powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` ran the
six QEMU cases after the final `scripts/test.ps1` update and reported
`=== All Phase 14 tests passed ===` (6/6, exit code 0). The log was saved as
`dist/phase14-acceptance.log`:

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
`exit`, and verified all nineteen self-test lines, `PHASE14 SELFTEST PASS`, the
0.14.0 motd/heap lines, `[cat]` tmpfs/heap/allocator/startup/env/spawnv lines,
the `[helper] argv`/`env` lines, `[17/19]`, `[18/19]` and `[19/19]` pass lines,
the `ramfs` catalog, the `tmpfs` heading and empty total, the `User ELF`,
`User launch` (with `spawnv (last argc 4)` and `wait_status (last 3)`),
`User initrd`, `User tmpfs` and `User faults` lines, the protection probes
(NX skipped on Legacy), the task table (`PID`, `Parent`), and no `SELFTEST
FAIL`.

### 4.3 Self-test results

All nineteen checks passed on Legacy/BIOS, Modern/BIOS and Modern/UEFI. Key
Phase 14 check lines from the fresh Modern/BIOS serial log:

```text
  [8/19] wait queue          : PASS (blocked 3 ticks, 1 wakeup, per-task join, sleeping mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed)
  [10/19] display windows    : PASS (1280x800 @ 32 bpp, 3 windows, 116x45 console, 8 then 0 redraws, pixel ok, pointer/focus ok, key edit ok)
  [11/19] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 2391 TX by IRQ4, 2391 THRE interrupts, 0 pending)
  [user] pid=2308 syscall ABI int 0x80
  [user] /etc/motd: Nano OS 0.14.0 initrd (ramfs): 5 files, 3 executables
  [user] heap: grew 3 pages at 537919488, zeroed and pattern ok; shrink/regrow and allocator ok
  [helper] ring-3 helper program (id 1), rodata/data ok
  [user] spawn_path /bin/nano-helper: status=3 reaped
  [user] helper pid=1541 status=3
  [user] child pid=1797, exiting with code 7
  [user] wait_status before reap=7
  [user] child pid=1797 wait status=7
  [user] wait_status after reap=-1
  [user] orphan parent: spawning child and exiting without wait
  [user] child pid=2053, exiting with code 7
  [user] orphan parent: child pid=2053 exiting with code 9
  [12/19] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 44 writes, 45 syscalls, 15 rejected, helper+child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, named spawn ok, files 1/2/1, heap 5 pages/5 released, orphan reaped)
  [13/19] mouse input        : PASS (3-byte decode, buttons, overflow, queue ok)
  [14/19] wall clock          : PASS (2026-12-20 09:34:46 CMOS RTC, boot latch correlated, resync ok, subsecond 230 ms, 64-bit tick 223)
  [user] fault test: dereferencing address 0x20200000 in ring 3
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x4 ip 0x20000de7 addr 0x20200000, exit status -15
  [15/19] user fault handling  : PASS (ring-3 #PF vector 14, error 0x4, ip 0x20000de7, addr 0x20200000, status -15, user access, address ok, reaped)
  [user] protect: writing read-only rodata
  [FAULT] ring-3 task 'user-prot-rodata' terminated: vector 14 error 0x7 ip 0x20000b0e addr 0x20002040, exit status -15
  [user] protect: reading stack guard page
  [FAULT] ring-3 task 'user-prot-guard' terminated: vector 14 error 0x4 ip 0x20000b4d addr 0x201fa000, exit status -15
  [user] protect: executing NX data page
  [FAULT] ring-3 task 'user-prot-nx' terminated: vector 14 error 0x15 ip 0x20002030 addr 0x20002030, exit status -15
  [16/19] user protections    : PASS (rodata write blocked, guard page 0x201fa000 blocked, NX data blocked)
  [cat] /etc/motd: Nano OS 0.14.0 initrd (ramfs): 5 files, 3 executables
  [cat] tmpfs: create/write/seek/truncate/append/read/unlink ok (512 B cap)
  [cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok; shrink/regrow ok
  [cat] allocator: first-fit, coalesce, realloc, 64-block stress ok
  [17/19] initrd ramfs        : PASS (5 files, 3 executables, lookup ok, named spawn exit 5, file open/read/close 8/9/8, heap 9 pages, reaped)
  [cat] /etc/motd: Nano OS 0.14.0 initrd (ramfs): 5 files, 3 executables
  [cat] tmpfs: create/write/seek/truncate/append/read/unlink ok (512 B cap)
  [cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok; shrink/regrow ok
  [cat] allocator: first-fit, coalesce, realloc, 64-block stress ok
  [18/19] writable tmpfs     : PASS (create 2, truncate 1, writes 8/43 B, seek 12, unlink 2, heap released 9 pages, overlay empty, reaped)
  [cat] startup: argc=3 argv=[/bin/nano-cat, procs, alpha]
  [cat] env: OS=Nano OS VERSION=0.14.0 PATH=/bin ARCH=x86-64
  [cat] allocator: first-fit, coalesce, realloc, 64-block stress ok
  [helper] argv: argc=4 /bin/nano-helper run one two
  [helper] env: OS=Nano OS VERSION=0.14.0 PATH=/bin ARCH=x86-64
  [helper] ring-3 helper program (id 1), rodata/data ok
  [cat] spawnv: /bin/nano-helper argc=4 status=3 reaped
  [19/19] process runtime    : PASS (argv/env stack, spawnv 1, last argc 4, allocator brk 15, 5 pages mapped/5 released, 6 rejected, reaped)
PHASE14 SELFTEST PASS
```

The orphan parent's `child pid=` line and the child's output can interleave on
the serial port because they are concurrent tasks; the fresh Legacy log shows
`orphan parent: child pid=  [user] child entered: arg=1` followed by the
child's own PID line, while Modern logs show both un-interleaved (or a
different ordering). The acceptance script matches stable prefixes; this is
expected concurrent output, not lost data.

Legacy/BIOS reported the expected platform differences:

```text
  [1/19] PIC/PIT timer       : PASS (5 ticks observed)
  [4/19] paging              : PASS (PAE, 4 GiB identity, 2 MiB pages)
  [8/19] wait queue          : PASS (blocked 2 ticks, 1 wakeup, per-task join, sleeping mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed)
  [10/19] display console     : PASS (VGA text 80x25, cell ok)
  [11/19] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 1506 TX by IRQ4, 1506 THRE interrupts, 0 pending)
  [12/19] user mode          : PASS (ring 3 ELF, int 0x80, exit 0, 44 writes, 45 syscalls, 15 rejected, helper+child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, named spawn ok, files 1/2/1, heap 5 pages/5 released, orphan reaped)
  [14/19] wall clock          : PASS (2026-12-20 09:34:38 CMOS RTC, boot latch correlated, resync ok, subsecond 450 ms, 64-bit tick 145)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x5 ip 0x20001301 addr 0x20200000, exit status -15
  [15/19] user fault handling : PASS (ring-3 #PF vector 14, error 0x5, ip 0x20001301, addr 0x20200000, status -15, user access, address ok, reaped)
  [FAULT] ring-3 task 'user-prot-rodata' terminated: vector 14 error 0x7 ip 0x200010de addr 0x20002034, exit status -15
  [FAULT] ring-3 task 'user-prot-guard' terminated: vector 14 error 0x4 ip 0x20001114 addr 0x201fa000, exit status -15
  [16/19] user protections   : PASS (rodata write blocked, guard page 0x201fa000 blocked, NX data not advertised (skipped))
  [17/19] initrd ramfs       : PASS (5 files, 3 executables, lookup ok, named spawn exit 5, file open/read/close 8/9/8, heap 9 pages, reaped)
  [18/19] writable tmpfs     : PASS (create 2, truncate 1, writes 8/43 B, seek 12, unlink 2, heap released 9 pages, overlay empty, reaped)
  [cat] startup: argc=3 argv=[/bin/nano-cat, procs, alpha]
  [cat] env: OS=Nano OS VERSION=0.14.0 PATH=/bin ARCH=i686
  [helper] argv: argc=4 /bin/nano-helper run one two
  [helper] env: OS=Nano OS VERSION=0.14.0 PATH=/bin ARCH=i686
  [19/19] process runtime    : PASS (argv/env stack, spawnv 1, last argc 4, allocator brk 15, 5 pages mapped/5 released, 6 rejected, reaped)
PHASE14 SELFTEST PASS
```

Modern/UEFI matched Modern/BIOS on the fault, protection, ramfs, tmpfs,
startup and process-runtime paths (`error 0x4` at `0x20200000`, `error 0x7` at
`0x20002040`, `error 0x4` guard at `0x201fa000`, `error 0x15` NX at
`0x20002030`, `ramfs` total 48,309 bytes, check 12 `44 writes, 47 syscalls`,
check 17 `file open/read/close 8/9/8, heap 9 pages`, check 18 `create 2,
truncate 1, writes 8/43 B, seek 12, unlink 2, heap released 9 pages`, check 19
`spawnv 1, last argc 4, allocator brk 15, 5 pages mapped/5 released, 6
rejected`, `PHASE14 SELFTEST PASS`) and differed only in run-to-run counters:
check 10 `8 then 0 redraws`, check 14 `subsecond 160 ms, 64-bit tick 216`.

### 4.4 Feature evidence

- **Startup vectors:** every ring-3 program validated `argc`, `argv[0] ==
  initrd path` and the four default environment entries (`OS=Nano OS`,
  `VERSION=0.14.0`, `PATH=/bin`, `ARCH=x86-64` on Modern or `i686` on Legacy)
  on every launch, including the main `nano-user`, the embedded and named
  helpers and all `nano-cat` runs. `[cat] startup: argc=3 argv=[/bin/nano-cat,
  procs, alpha]` and `[helper] argv: argc=4 /bin/nano-helper run one two`
  prove that the two extra arguments passed by check 19 and the three extra
  arguments passed by `spawnv` arrive in order and NUL-terminated; the `env:`
  lines show the fixed environment. The startup check ran in every user
  program (self-test main, both helpers, child, orphan parent/child, fault and
  protection probes, both regular `nano-cat` runs and the `user` command), so
  a layout mistake would have caused an exit 1/4 instead of PASS.
- **`spawnv`:** check 19's `nano-cat` called `spawnv` once (`spawnv 1`), the
  helper validated `argc == 4` and exited 3, `nano-cat` reaped it with status
  3, `last_argc` became 4, and the six invalid blocks (missing terminator,
  missing path, non-executable `/etc/motd`, eight extra arguments, oversized
  argument, empty block) were all rejected as `-1` and counted (`6 rejected`).
  Failed calls did not overwrite `last_argc` (still 4).
- **General allocator:** both `nano-user` and `nano-cat` printed the allocator
  success lines on all three configurations, covering first-fit reuse,
  alignment, splitting, coalescing with neighbours, in-place grow/shrink
  `realloc`, moving grow, invalid/double-free rejection, 64-block mixed-size
  stress and `brk` release back to the heap base. Check 19's spawned
  `nano-cat` alone contributed `allocator brk 15, 5 pages mapped/5 released`
  and left the heap back at `0x20100000`; the cumulative `User initrd` line
  reported `71 brk (last 0x20100000, 28 heap pages mapped, 28 released)`,
  showing that all mapped heap pages were returned. Limit/move semantics were
  observed directly: the two-block test requires `grown != first`, the
  in-place shrink/regrow tests require the same pointer, and the first-fit
  test requires reuse of the freed middle block's address.
- **Initrd and tmpfs regression:** `ramfs` printed the five entries with
  `/bin/nano-cat` and `Total: 5 files, 3 executables, 48309 bytes` on Modern
  and `51853 bytes` on Legacy; `tmpfs` printed `Total: 0 files, 0 bytes (8
  slots x 512 B max; flat paths, unlink only when closed)` on all three. The
  two regular `nano-cat` runs still printed the 0.14.0 motd line, tmpfs
  512-byte probe and heap shrink/regrow line, and checks 17/18 reported the
  same tmpfs deltas as Phase 13 (`create 2, truncate 1, writes 8/43 B, seek
  12, unlink 2`) with the added allocator traffic (`heap 9 pages` / `heap
  released 9 pages`). The `User tmpfs` cumulative counters stayed `0 of 8
  files (512 B max each), 4 create, 2 truncate, 16 file writes (86 bytes), 24
  seek, 4 unlink`, and `User initrd` stayed `5 files (3 executables), 17 open,
  20 read (1258 bytes), 17 close` with `71 brk` and 28/28 pages.
- **Fault containment and protection:** the ordinary fault probe recorded one
  fault per run, vector 14, CR2 `0x20200000`, status `-15` (Modern error
  `0x4` at `0x20000de7`; Legacy error `0x5` at `0x20001301`); the rodata write
  fault recorded error `0x7` at `0x20002040` (Modern, IP `0x20000b0e`) or
  `0x20002034` (Legacy, IP `0x200010de`); the guard read fault recorded error
  `0x4`, address `0x201fa000`, IP `0x20000b4d` (Modern) or `0x20001114`
  (Legacy); on Modern the NX execute fault recorded error `0x15`, IP/CR2
  `0x20002030`. All probes had status `-15` and were reaped. Legacy's QEMU
  `qemu32` CPU does not advertise NX, so its check 16 prints `NX data not
  advertised (skipped)`. `User faults` showed 4 terminated on Modern (last
  entry the NX probe) and 3 on Legacy (last entry the guard probe).
- **Regression of earlier checks:** checks 1-11 and 13-16 passed with the same
  evidence as Phase 13 apart from shifted user IPs and counted `brk`/syscall
  deltas. The PS/2 keyboard and mouse acceptance cases, `display`, `keyboard`,
  `input`, `mouse`, `clock`, `tasks`, `yield` and `sleep` commands and the
  COM1 RX/TX and RTC resync paths all passed in the fresh runs.

### 4.5 Measured consumption and timing

Artifacts from the verified build:

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 899,072 bytes |
| `dist/NanoOS-Modern.iso` | 9,308,160 bytes |
| `nano-kernel-legacy` (ELF) | 156,600 bytes |
| `nano-kernel-modern` (ELF) | 178,112 bytes |
| `nano-user` (i686 ELF) | 19,168 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 20,104 bytes |
| `nano-user` (x86-64 ELF) | 15,264 bytes |
| `nano-helper` (x86-64 ELF) | 12,728 bytes |
| `nano-cat` (x86-64 ELF) | 20,256 bytes |
| `dist/serial-legacy-bios.txt` | 13,985 bytes |
| `dist/serial-modern-bios.txt` | 17,452 bytes |
| `dist/serial-modern-uefi.txt` | 19,577 bytes |
| `dist/phase14-acceptance.log` | 7,078 bytes |

The embedded initrd totals 51,853 bytes on Legacy and 48,309 bytes on Modern
(sum of the three ELFs plus the 54-byte `/etc/motd` and 7-byte
`/etc/version`). Relative to Phase 13:

| Metric | Phase 13 | Phase 14 | Difference |
| --- | --- | --- | --- |
| Legacy ISO | 886,784 B | 899,072 B | +12,288 B |
| Modern ISO | 9,295,872 B | 9,308,160 B | +12,288 B |
| Legacy kernel | 144,312 B | 156,600 B | +12,288 B |
| Modern kernel | 165,824 B | 178,112 B | +12,288 B |
| i686 `nano-user` | 14,888 B | 19,168 B | +4,280 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 14,556 B | 20,104 B | +5,548 B |
| x86-64 `nano-user` | 15,088 B | 15,264 B | +176 B |
| x86-64 `nano-helper` | 12,640 B | 12,728 B | +88 B |
| x86-64 `nano-cat` | 14,704 B | 20,256 B | +5,552 B |
| Legacy log | 13,371 B | 13,985 B | +614 B |
| Modern BIOS log | 16,834 B | 17,452 B | +618 B |
| Modern UEFI log | 18,959 B | 19,577 B | +618 B |

The kernel growth comes from the startup-stack writer, `spawnv` parsing and
dispatch, updated self-test/check 19 and diagnostics; both kernels grew by
12,288 bytes. The larger `nano-cat` and `nano-user` ELFs include the new
startup accessors and allocator code; `nano-helper` on i686 did not change
size, and its x86-64 build grew by 88 bytes. The ISO growth follows in 4 KiB
steps around the larger kernels and ELFs.

Headless wall time measured with a PowerShell stopwatch around
`scripts/run-qemu.ps1` (single sample on this host, not a benchmark; includes
QEMU startup/shutdown and OVMF firmware for UEFI):

| Configuration | Boot + `exit` | Boot + full command sequence |
| --- | --- | --- |
| Legacy / BIOS | 3.57 s | 6.74 s |
| Modern / BIOS | 4.31 s | 8.83 s |
| Modern / UEFI | 7.55 s | 12.10 s |

The full sequence runs `selftest`, `ramfs`, `tmpfs`, `display`, `keyboard`,
`input`, `mouse`, `clock`, `user`, `uptime`, `tasks`, `yield`, `sleep`,
`exit`. It creates eighteen ring-3 tasks on Modern (seventeen on Legacy, where
the NX probe is skipped): during the self-test the main program plus its named
helper, embedded helper and child (4), the orphan-reaping parent and child
(2), the fault-test task (1), the protection probes (3 Modern / 2 Legacy), one
`nano-cat` for check 17, one for check 18, and one `nano-cat` plus its
`spawnv` helper for check 19 (2); then the `user` command runs the main
program plus its named helper, embedded helper and child again (4). Three
runs (self-test main, fault-test task and `user` command main) include a
20-tick sleep. The timing sample is not a kernel performance benchmark and
single-sample variation is comparable to Phase 13's values (Phase 13 measured
2.81/6.37 s, 3.93/8.73 s and 8.08/12.45 s on the same test shape).

Additional measured counters from the fresh Phase 14 serial logs:

- Display refresh at `display`: Modern BIOS `14 frames, 91 row redraws, 220
  rows skipped`, console `cursor 23,44 scrolls 193`; Modern UEFI `14 frames,
  71 row redraws, 234 rows skipped`, `scrolls 211`. The `display windows`
  self-test measured `8 then 0` redraws on all Modern configurations with
  `pixel ok, pointer/focus ok, key edit ok`; Legacy reported `VGA text 80x25,
  cell ok`.
- Serial input at `input` on all three configurations: `44 serial bytes, 0
  keyboard bytes`, wait queue `6 blocks, 6 wakeups (0 from timer polls)`, RX
  ring `44 bytes received by IRQ4, 0 dropped`. TX: Legacy `6918 queued, 6918
  sent by THRE IRQ, 0 polled, 4249 THRE interrupts, 0 pending, high water
  123`; Modern BIOS and UEFI `8626 queued, 8626 sent by THRE IRQ, 0 polled,
  5793 THRE interrupts, 0 pending, high water 123`. Every transmit byte took
  the THRE IRQ path; no fallback polling occurred. Serial self-test check 11
  measured `9 RX bytes, 2391 TX by IRQ4, 2391 THRE interrupts, 0 pending` on
  Modern and `9 RX bytes, 1506 TX by IRQ4, 1506 THRE interrupts, 0 pending`
  on Legacy.
- Wait-queue self-test check 8: blocked 3 ticks on Modern BIOS and UEFI and 2
  ticks on Legacy, 1 wakeup, with `per-task join, sleeping mutex ok, FIFO ok,
  timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed`.
- User-mode self-test check 12: `44 writes`, `15 rejected invalid calls`,
  `helper+child wait 7`, `wait_status non-reaping ok`, `slept 20 ticks`,
  `clock ok`, `named spawn ok, files 1/2/1, heap 5 pages/5 released, orphan
  reaped` on all three; syscall totals were 45 on Legacy and Modern BIOS and
  47 on Modern UEFI. The main program printed `/etc/motd: Nano OS 0.14.0
  initrd (ramfs): 5 files, 3 executables`, `heap: grew 3 pages at 537919488,
  zeroed and pattern ok; shrink/regrow and allocator ok`, and `spawn_path
  /bin/nano-helper: status=3 reaped`. The embedded helper printed `[helper]
  ring-3 helper program (id 1), rodata/data ok` and the parent printed
  `helper pid=1540 status=3` (Legacy) or `1541` (Modern). The child printed
  `child entered: arg=1`, `child pid=1796` (Legacy) / `1797` (Modern) and
  exited with code 7; the non-reaping peeks returned 7 and `-1` after reap.
  The orphan parent printed child `pid=2052` (Legacy) / `2053` (Modern),
  exited with code 9 without waiting, and the idle orphan reaper released the
  child.
- Initrd/tmpfs/process checks 17-19: both regular `nano-cat` runs printed
  `[cat] /etc/motd: Nano OS 0.14.0 initrd (ramfs): 5 files, 3 executables`,
  `[cat] tmpfs: create/write/seek/truncate/append/read/unlink ok (512 B cap)`,
  `[cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok; shrink/regrow
  ok` and `[cat] allocator: first-fit, coalesce, realloc, 64-block stress ok`.
  Check 17 reported `PASS (5 files, 3 executables, lookup ok, named spawn exit
  5, file open/read/close 8/9/8, heap 9 pages, reaped)`; check 18 reported
  `PASS (create 2, truncate 1, writes 8/43 B, seek 12, unlink 2, heap released
  9 pages, overlay empty, reaped)`; check 19's probe printed `[cat] startup:
  argc=3 argv=[/bin/nano-cat, procs, alpha]`, `[cat] env: OS=Nano OS
  VERSION=0.14.0 PATH=/bin ARCH=x86-64` (or `i686`), `[cat] allocator:
  first-fit, coalesce, realloc, 64-block stress ok`, `[helper] argv: argc=4
  /bin/nano-helper run one two`, the matching `[helper] env:` line, and
  `[cat] spawnv: /bin/nano-helper argc=4 status=3 reaped`. Check 19 reported
  `PASS (argv/env stack, spawnv 1, last argc 4, allocator brk 15, 5 pages
  mapped/5 released, 6 rejected, reaped)` on all three. The `ramfs` command
  printed `Total: 5 files, 3 executables, 51853 bytes` (Legacy) or `48309
  bytes` (Modern); `tmpfs` printed `Total: 0 files, 0 bytes (8 slots x 512 B
  max; flat paths, unlink only when closed)` on all three. The self-test ended
  with `PHASE14 SELFTEST PASS`.
- Cumulative counters printed by the `user` command after the self-tests:
  Legacy `123 write calls (2431 bytes), 10 exit calls, 4 getpid, 6 yield, 2
  sleep, 4 uptime`; Modern BIOS and UEFI `124 write calls (2477 bytes), 10
  exit calls, 4 getpid, 7 yield, 2 sleep, 4 uptime`. `User ELF` showed `19168
  + 12520 + 20104` bytes on Legacy and `15264 + 12728 + 20256` bytes on
  Modern (`in initrd, last pid 2819/2820, 69 invalid calls`). `User launch`
  showed `3 spawn, 1 named spawn, 1 spawnv (last argc 4), 5 wait (last child
  pid 2308/2309, status 3)`, `10 wait_status (last 3)` on Legacy and `11` on
  Modern, `11 arg` on Legacy and `12` on Modern, one `clock` (Legacy last
  `851074477 s`, Modern BIOS `851074485 s`, UEFI `851074498 s`) and one
  `clock_ms` (`851074477230`, `851074485890`, `851074498790` ms). `User
  initrd` showed `5 files (3 executables), 17 open, 20 read (1258 bytes), 17
  close, 71 brk (last 0x20100000, 28 heap pages mapped, 28 released)` on all
  three. `User tmpfs` showed `0 of 8 files (512 B max each), 4 create, 2
  truncate, 16 file writes (86 bytes), 24 seek, 4 unlink` on all three. `User
  pages` reported `NX enabled, explicit guard page 0x201fa000, three embedded
  program images + shared runtime` on Modern and `NX not advertised, ...` on
  Legacy. `User faults` showed `4 terminated, last vector 14, error 0x15, ip
  0x0000000020002030, addr 0x0000000020002030` on Modern, and `3 terminated,
  last vector 14, error 0x4, ip 0x0000000020001114, addr
  0x00000000201fa000` on Legacy. The live `user` command ran `pid=4612` on
  Modern (`pid=4355` on Legacy), helper `pid=2821`/`2820 status=3` and child
  `pid=3077`/`3076`, reaped at `User task : slot 3` (Legacy `slot 2`) with
  exit status 0.
- Generation-tagged PIDs seen in the self-test: main `2307`/`2308`, embedded
  helper `1540`/`1541`, child `1796`/`1797`, orphan child `2052`/`2053` on
  Legacy/Modern. Final `tasks` dispatch counters: Legacy `331 timer entries,
  242 context switches`; Modern BIOS `501 timer entries, 455 context
  switches`; Modern UEFI `479 timer entries, 437 context switches`. RTC
  latch at tick 0: `clock` reported Legacy 3 reads/1 offset increase (epoch
  `851074479`, wall time `.610`, ticks 261, uptime 2.65 s), Modern BIOS 4
  reads/0 increases (epoch `851074488`, `.010`, ticks 401, uptime 4.09 s),
  Modern UEFI 4 reads/0 increases (epoch `851074500`, `.750`, ticks 375,
  uptime 3.83 s). Check 14 reported subsecond 450/230/160 ms and 64-bit ticks
  145/223/216; no lagging reads or busy skips were observed, and the host date
  was 2026-12-20.
- Acceptance matrix: all six QEMU cases passed (QEMU exit 33, kernel reported
  successful boot, expected output verified, ending `All Phase 14 tests
  passed`); `cargo test -p nano-image-builder --release` passed 9/9; the build
  log contained only the known future-incompatibility warning about the `core`
  package.

## 5. Implementation decisions and notes

- **Startup vectors are built before the task runs:** the new address space is
  not active while `load_elf` runs, so the kernel copies the words and strings
  by translating each user stack page to its physical frame through the
  per-process page table. `task::spawn_user` then starts ring 3 as before; no
  special register or stack-initialisation path was needed beyond the
  existing initial-SP support. The startup area is bounded to the top 1024
  bytes of the four-page stack, keeping the rest of the stack usable and
  detecting an overflow with an error instead of writing past the mapping.
- **`_start` must capture SP before alignment:** the kernel's startup pointer
  is 16-byte aligned but the ABI needs a 16-byte-aligned stack at the `call`
  instruction. Both assembly stubs therefore save the incoming stack pointer
  first (`mov rdi, rsp` on x86-64; `mov eax, esp` then `and esp,-16` with a
  12-byte pad and `push eax` on i686) and pass it to `user_main`. This keeps
  the startup pointer available as a normal Rust argument and is why the
  Phase 13 `_start` stubs were changed in all three programs.
- **`spawnv` block format:** a single flat block of NUL-terminated strings was
  chosen instead of an array of user pointers so the kernel validates one
  contiguous user range, needs no nested pointer probing and bounds the total
  input to 512 bytes. The first string is the path, subsequent non-empty
  strings are extra arguments and an empty string terminates the block; the
  trailing double NUL is required so an unterminated block is rejected. The
  helper/`nano-cat` modes use this format directly from static byte slices,
  and the shared runtime wraps the syscall without allocating.
- **Separate `SYS_SPAWNV` instead of changing `SYS_SPAWN_PATH`:** Phase 13's
  `spawn_path(path, arg)` and `spawn(program_id, arg)` stay source- and
  ABI-compatible (no extra arguments, `argv[0]` only). `spawnv` adds
  arguments without overloading the existing three-register calls, and
  `LAST_ARGC` records the last successful argument vector length for
  diagnostics and check 19.
- **Allocator header and boundary tags:** each block carries its total size
  (used bit in bit 0) and the previous physical block's size. The trailing
  boundary tag is what makes backward coalescing in `free` and shrinking
  `realloc` O(1) per neighbour; the first-fit scan walks the chain, and a
  free tail is extended in place or a new block appended. 16-byte headers and
  a 16-byte granularity keep payload alignment simple for both target
  architectures and let alignment padding become a free front block when it
  is large enough. Free memory is not re-zeroed; only fresh pages are zeroed
  by `brk` growth, and the tests only require zero on never-written/reused
  untouched bytes.
- **`realloc` semantics:** shrinking never moves and only splits off a tail
  block when the remainder is at least `MIN_BLOCK`; growing first tries the
  adjacent free block, otherwise allocates a fresh 16-aligned block, copies
  the smaller of old/new payload and frees the old block. Realloc failure
  leaves the old block untouched in the moving case (the new allocation is
  attempted before the old block is freed), and invalid pointers or zero
  sizes return `None`. The allocator counters make the syscall traffic visible
  through `brk` without changing the kernel ABI.
- **Page release on `free`/`realloc`:** `shrink_tail` finds the last physical
  block; when it is free it computes the page-rounded `brk` target and calls
  `SYS_BRK` to release trailing pages. If the free tail is smaller than
  `MIN_BLOCK` beyond that rounded target, the page stays mapped as slack and
  the free block is dropped from the chain; when all blocks are free the heap
  shrinks completely back to `base`. Thus repeated alloc/free cycles return
  whole pages without relying on LIFO order.
- **Test shapes chosen to force each path:** the `nano-cat` allocator test
  deliberately keeps the second block live while growing the first so the
  move path is exercised (`grown != first`), frees the adjacent block before
  growing to exercise in-place growth, frees a middle block and allocates a
  smaller block to prove first-fit reuse, and uses 64 mixed-size blocks with
  even/odd frees to stress coalescing and survivor integrity. Check 19's
  strict deltas (`spawnv == 1`, `last_argc == 4`, `brk >= 4`, `mapped >= 2`,
  `released >= 2`, `invalid >= 6`) isolate exactly the new syscall and
  allocator behaviour from the rest of the self-test.
- **Program modes keep the previous tests:** `nano-cat` without extra
  arguments still performs the full Phase 13 initrd/tmpfs/heap/allocator probe
  and exits 5, so checks 17 and 18 keep working while now observing 9 heap
  pages because of the extra allocator `brk` calls. `nano-helper` without
  arguments still exits 3 after the rodata/data check; only when `argc > 1`
  does it require the `run one two` argument vector. `nano-cat` in argument
  mode exits 6, distinct from 4 (validation failure) and 5 (normal probe).
- **`LAST_ARGC` only updates on success:** failed `spawnv` calls increment
  the invalid-call counter and return `-1` without touching `LAST_ARGC`, so
  check 19's later assertions see the successful `argc = 4` even after the
  six intentional rejections. The check's `invalid >= 6` threshold leaves room
  for other invalid calls in the same window.
- **No change to task/paging internals:** `spawn_user` already took an initial
  stack pointer and the stack mapper already wrote the four stack pages
  through the user page table, so Phase 14 only added the vector writer in
  `user.rs`. The `Starting`/`Startup` reader lives in user space and only
  dereferences pointers the kernel wrote.
- **Concurrent output interleaving:** the orphan parent's `child pid=` and the
  child's own output are emitted by concurrent tasks and may interleave on the
  serial port (observed on Legacy as `orphan parent: child pid=  [user] child
  entered: arg=1` followed by the child's own line). The acceptance script
  checks stable prefixes; this is expected behavior, not a fault.
- **Build warnings:** the only warning in the final build is the existing
  `core` future-incompatibility notice from `-Z build-std`; verification runs
  produced no new warnings.

No build or runtime failures occurred during final verification. The
Legacy/BIOS `Mouse : not detected` condition is the same QEMU headless
limitation documented in earlier phases, not a Phase 14 regression.

## 6. Known limitations

- **Startup vectors are fixed-size and immutable:** at most seven extra
  arguments (`MAX_EXTRA_ARGS = 7`), each 1..=64 bytes, an argument block of at
  most 512 bytes and a total startup area of 1024 bytes. `argc`/`argv`/`envp`
  are built by the kernel and never change during the process lifetime; there
  is no API to mutate the environment, no `environ` export, no shell-style
  expansion, no auxiliary vector (`auxv`) and no command-line parsing. The
  environment is always the fixed four entries `OS`, `VERSION`, `PATH` and
  `ARCH` with compile-time values.
- **No `fork`/`exec` or signals:** `spawn`, `spawn_path` and `spawnv` always
  create a new process from an initrd ELF with a fresh address space; there
  is no way to replace the current image, inherit descriptors or memory
  across `exec`, send signals, suspend/resume or wait on a process group. A
  parent can only wait for its direct children; `wait_status` only reports
  finished zombie children.
- **Allocator scope:** the general `Heap` lives in user space on top of one
  `brk` region and is single-threaded with no locking; it manages one
  contiguous sequence of blocks with linear first-fit search (no free-list
  bins, size classes, redzones or leak detection), alignment requests only up
  to one page (`PAGE_SIZE = 4096`), and memory is not re-zeroed when reused.
  There is no `calloc`, `mmap`/`munmap`, per-process isolation beyond the
  address space or a libc-style API; `brk` itself operates in whole 4 KiB
  pages and the heap is bounded by the fixed window guard page at
  `0x201FA000`. `realloc` failure on grow returns `None` and leaves the old
  block valid in the moving path, but there is no arena/GC or automatic
  shrink of interior fragmentation.
- **Initrd and tmpfs stay as in Phase 13:** five immutable initrd entries
  (three ELFs and two text files) and a fixed eight-slot, 64-byte-path,
  512-byte-per-file tmpfs overlay in static BSS; no directories, mounts,
  permissions, timestamps, links, rename or atomic replace; `unlink` requires
  a closed file and there are no open-unlinked-file semantics. Descriptor
  tables remain four entries per task (`3..6`), keyed by tagged PID.
- **User-mode support is still deliberately small:** one fixed 2 MiB window
  (`0x2000_0000..0x2020_0000`), ELF segments below `0x2010_0000`, four stack
  pages and the unmapped guard page at `0x201FA000`; no demand paging, ASLR,
  copy-on-write, shared memory or swapping. Three embedded ELFs are linked at
  `0x2000_0000`; they are test programs, not a general userland, and every
  spawn reloads the ELF from scratch.
- **System calls:** services 1..21 exist (`spawnv` is 21); `write` to console
  or a file and `read` are capped at 4096 bytes per call. Pointer validation
  checks that a buffer range is inside the fixed user window and mapped, while
  per-segment execute/read/write permissions are enforced by the user page
  tables rather than software checks (a syscall touching a non-readable user
  page would fault in kernel mode; no tested path does this). `int 0x80` is
  used on both editions, not `syscall`/`sysret`.
- **NX on Legacy:** Legacy's tested QEMU `qemu32` CPU does not advertise NX,
  so `IA32_EFER.NXE` is not enabled and data/stack pages are executable in
  practice; its protection coverage is the rodata-write and guard-page-read
  probes. Modern's NX probe runs and reports `NX data blocked`. NX does not
  cover kernel mappings on either edition.
- **Process model and scheduling unchanged:** eight task slots, 16 KiB kernel
  stacks, generation-tagged 32-bit PIDs (24-bit per-slot generation, wrapping
  after 16,777,215 allocations of one slot), 500-tick `wait` timeout,
  reparenting to PID 0 and idle-task orphan reaping for finished user
  orphans; strict round-robin with a 10 ms tick, no priorities, no condition
  variable/semaphore/event, no `dup`, pipes, sockets or special files. Ring-3
  faults terminate only the faulting task with status `-(vector + 1)`; a
  kernel-mode fault still halts the machine.
- **Platform and scope unchanged from Phase 13:** single CPU, 4 GiB frame
  allocator, QEMU TCG-only testing (Legacy BIOS, Modern BIOS, Modern UEFI
  x64); no SMP, USB, ACPI MADT parsing, Secure Boot, KVM, real-hardware or
  NX-capable Legacy testing. Legacy headless QEMU does not expose a PS/2
  auxiliary mouse, so Legacy reports `Mouse : not detected` while its decoder
  is verified synthetically. The GUI remains the fixed three-window text-mode
  window manager with no drag/back-buffer/widgets and the shell uses its own
  serial line editor. The RTC resync is coarse and one-directional; no
  timezone/DST/NTP. See `docs/phase13-report.md` for the full storage, GUI,
  input and platform limitation list, which still applies.

## 7. Recommended next task: Phase 15

1. **Richer storage:** replace the fixed tmpfs table with a larger dynamic
   tmpfs backed by frames or the kernel heap (directories, path traversal,
   mount points, metadata, rename/atomic replace, open-unlinked-file
   semantics), keeping the embedded initrd as the read-only lower layer and
   adding a user-visible mount policy and optional persistence/dump path.
2. **Process model completion:** `fork`/`exec` (or a descriptor-inheriting
   spawn variant), mutable/custom environment and command-line handling,
   signals, and a larger process table or dynamic task slots; extend the
   stress suite to many concurrent children, orphans and descriptor reuse.
3. **Synchronisation and GUI framework:** condition variables/semaphores,
   sorted wait deadlines, multi-task `lock_timeout` contention, overlapping/
   draggable windows with a back buffer and rectangular damage, per-window
   event queues/widgets, and an in-OS consumer for committed editor lines or
   a terminal surface.
4. **Platform and verification:** real-hardware input retest (PS/2 mouse on
   Legacy, UART at physical speeds), NX-capable Legacy CPU verification, ACPI
   MADT parsing, KVM and Secure Boot evaluation, and broader serial TX/RX
   stress.

See [README.md](../README.md) for the full build/test instructions, measured
results and consolidated limitations, and
[phase13-report.md](phase13-report.md) for the Phase 13 baseline.
