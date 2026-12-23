# Nano OS - Phase 11 report

## 1. Objective

Phase 11 implemented a bounded, testable subset of the Phase 10
recommendations for user programs and memory protection: it added a second
embedded ring-3 program selectable by `spawn`, enforced per-segment user page
permissions with W^X rejection, enabled NX for user stack/data where the CPU
advertises it, added an explicit unmapped user stack guard page, and updated
the self-test, shell diagnostics, acceptance script, version and
documentation:

- Build two independent ring-3 ELF programs per target (`nano-user` id 0 and
  `nano-helper` id 1), embed both in each kernel and let `SYS_SPAWN` select
  one by program id in its first argument.
- Derive per-page user permissions from each ELF `PT_LOAD` segment's flags
  (`PF_W`/`PF_X`): `.text` RX, `.rodata` R, `.data`/`.bss` RW, stack RW
  non-executable, and reject writable+executable segments.
- Enable `IA32_EFER.NXE` and set `NO_EXECUTE` on non-executable user pages
  when CPUID advertises NX; report NX as unavailable and skip the NX probe
  when it does not (Legacy `qemu32`).
- Leave the page below the four-page user stack (`0x201FA000`) explicitly
  unmapped in every user address space and refuse to map it.
- Bump the system to 0.11.0, extend the self-test from 15 to 16 checks (the
  new `[16/16] user protections` check plus an updated check 12), update the
  `build.ps1`/`test.ps1` scripts, the help/status diagnostics and the
  documentation.

The two targets and boot paths remain independent:

| Image | Architecture | Firmware / boot protocol |
| --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 | BIOS / Multiboot2 (Limine 12.11.3) |
| `NanoOS-Modern.iso` | x86-64 | BIOS and UEFI x64 / Limine protocol (revision 6) |

## 2. What was implemented

### 2.1 Two embedded ring-3 programs and `spawn` program ids

- `kernel/user/Cargo.toml` now declares two binaries in the `nano-user`
  package: `nano-user` (`src/main.rs`) and `nano-helper` (`src/helper.rs`).
  Both are built for i686 and x86-64 by `scripts/build.ps1` with the existing
  linker scripts and code model flags, and both produce linked ELFs at
  `0x2000_0000`.
- New `kernel/user/src/helper.rs`: a small ring-3 program whose `.rodata`
  holds a magic word (`0x1357_2468`) and whose `.data` holds a writable word.
  It reads the magic, writes it to the data word, verifies both and prints
  `  [helper] ring-3 helper program (id 1), rodata/data ok` before exiting
  with status 3 (or exits with status 4 after printing a failure line if
  either access is wrong).
- `kernel/core/build.rs` copies both `nano-user.elf` and `nano-helper.elf`
  from the target directory into `OUT_DIR`.
- `kernel/core/src/user.rs` embeds both with `include_bytes!`, keeps
  `program_elf(id)` (`0 => nano-user`, `1 => nano-helper`, anything else
  `None`) and routes `SYS_SPAWN` through it. `SYS_SPAWN` argument `a` now
  selects the program:
  - `a = 0`: loads `nano-user` with startup argument 1 (the existing child
    mode).
  - `a = 1`: loads `nano-helper` with startup argument 0.
  - Any other id increments the invalid-call counter and returns `-1`.
  Valid spawns increment `SPAWN_CALLS` and record the child's tagged PID in
  `LAST_CHILD_PID` as before.
- The main program (`kernel/user/src/main.rs`) now spawns the helper first
  (program id 1), polls `wait_status` until the zombie status is 3, verifies
  that `wait_status` and `wait` on the helper both return 3 and that the
  helper slot is reaped, and only then runs the existing child (id 0):
  polling `wait_status` until 7, peeking a second `wait_status` (still 7),
  reaping with `wait` (7), then confirming `wait_status` and a second `wait`
  reject the stale PID with `-1`. It also makes `SYS_SPAWN` with program id
  99 one of its negative checks.
- The orphan-parent mode (startup argument 2), the fault-test mode
  (`fault_probe`), the protection-probe modes (arguments 3, 4 and 5) and the
  child mode (argument 1) of `nano-user` remain in the same ELF.

### 2.2 User page permissions and W^X

- `kernel/core/src/paging/mod.rs` adds `ADDRESS_MASK` (physical address bits
  without the NX bit), `NO_EXECUTE` (bit 63), `USER_GUARD_PAGE`
  (`0x201FA000`), `paging::map_user_page(root, virtual, physical, writable,
  executable)` and `paging::nx_enabled()`.
- `map_user_page` maps one 4 KiB page, sets `PRESENT | USER`, adds `WRITABLE`
  only when `writable`, and adds `NO_EXECUTE` when `!executable &&
  nx_enabled()`. It rejects unaligned and guard-page addresses on both
  editions; Legacy's mapper additionally rejects addresses outside
  `0x2000_0000..0x2020_0000` and a zero root, while Modern's mapper rejects
  non-canonical addresses (`>= 0x0000_8000_0000_0000`). The ELF loader enforces
  the user-window bounds for every `PT_LOAD` segment and entry point.
- Legacy (`paging/x86.rs`): user address spaces split the 2 MiB window into a
  fresh 4 KiB page table that starts completely empty, so only pages the
  loader or stack mapper explicitly installs are present and user-accessible.
  Kernel memory remains supervisor 2 MiB identity mappings. `destroy_address_space`
  frees the user frames, the split page table and the page directories.
- Modern (`paging/x86_64.rs`): user address spaces allocate the low-half user
  page tables and map the same window with per-page U/S, R/W and NX flags.
- `kernel/core/src/user.rs`'s loader reads each `PT_LOAD` segment's flags,
  derives `writable = flags & 2` and `executable = flags & 1`, and maps pages
  through `map_user_page`. A segment with both flags set fails the load with
  `ELF segment is both writable and executable`. The linker scripts place
  `.text` in an RX `PT_LOAD`, `.rodata` in an R `PT_LOAD` and `.data`/`.bss`
  in an RW `PT_LOAD`, so read-only rodata, executable text, writable data and
  a writable non-executable stack are distinct in the page tables. The loader
  still zeroes each page before copying file bytes (BSS support), validates
  the ELF header/program headers and segment bounds, and maps the four stack
  pages `[0x201FB000, 0x201FF000)` writable and non-executable. The guard page
  immediately below the stack is never mapped.

### 2.3 NX enablement and the guard page

- Legacy `paging/x86.rs` and Modern `paging/x86_64.rs` each add `enable_nx()`:
  it checks CPUID extended maximum leaf for `0x8000_0001` and bit 20 (NX) of
  extended `EDX`; if advertised it sets bit 11 (`NXE`) of `IA32_EFER` with
  `wrmsr` for the low 32 bits, records the result in `NX_ACTIVE`, and
  `nx_enabled()` reports it. Each edition's `init` calls it, so
  `map_user_page` sets `NO_EXECUTE` only when the CPU advertised NX and `NXE`
  was set. On QEMU's `qemu32` CPU (Legacy) NX is not advertised, so no NX bit
  is ever set and the NX probe is skipped; on QEMU's `qemu64` CPU (Modern) NX
  is advertised, `NX_ACTIVE` is true, and non-executable pages receive
  `NO_EXECUTE`.
- `USER_GUARD_PAGE = USER_STACK_TOP - USER_STACK_PAGES * PAGE_SIZE - PAGE_SIZE
  = 0x201FA000`. It is the page directly below the four-page stack and is
  rejected by `map_user_page` on both editions. Because Legacy's 4 KiB window
  table starts empty, the guard page is non-present there too, so a ring-3
  read raises `#PF` with error `0x4` and CR2 `0x201FA000` on both editions
  (the earlier Legacy user fault probe at `0x20200000` still reports error
  `0x5` because the surrounding window page directory entry is present and
  supervisor, as before).

### 2.4 Self-test check 16, check 12 and status output

- `kernel/core/src/selftest.rs` renumbers all checks to `/16` and adds
  `user::run_protection_selftest()` after the user-fault check. The check is
  printed as `[16/16] user protections    : PASS/FAIL (...)`.
- `kernel/core/src/user.rs` adds `run_protection_probe(name, mode)` and
  `run_protection_selftest()`:
  - `mode = 3`: `nano-user` prints `protect: writing read-only rodata` and
    writes to `PROTECTED_RODATA` in the R-only `.rodata` segment. The check
    requires one new fault, vector 14, all error bits `0x7` (present, write,
    user), IP and fault address inside the user window, status `-15` and the
    slot reaped.
  - `mode = 4`: prints `protect: reading stack guard page` and reads
    `0x201FA000`. The check requires one new fault, vector 14, error bit `0x4`
    set, CR2 exactly `USER_GUARD_PAGE`, IP inside the user window, status
    `-15` and the slot reaped.
  - `mode = 5`: only when `paging::nx_enabled()` is true, prints `protect:
    executing NX data page` and calls into `NX_DATA_TARGET` (a 16-byte array
    in `.data` filled with `0xC3`). The check requires one new fault, vector
    14, error bits `0x15` (present, user, instruction fetch), IP and fault
    address inside the user window, status `-15` and the slot reaped. When NX
    is not advertised the probe is skipped and the check reports `NX data not
    advertised (skipped)`.
  - If a probe does not fault, it exits with status 1 instead of `-15`, which
    fails `run_protection_probe`.
- `run_selftest` (check 12) now requires `spawns >= 2` and the helper
  spawn/peek/reap inside the user program (status 3) before the child flow;
  its printed text is `... helper+child wait 7, wait_status non-reaping ok ...`.
- `print_status` now prints two ELF sizes:
  `User ELF    : <n> bytes (program 0) + <n> bytes (program 1) embedded, last
  pid ..., <n> invalid calls`, and a new line
  `User pages  : NX enabled/not advertised, explicit guard page 0x201fa000,
  two embedded program images`.
- The user program's fault-test task still reads `0x20200000`; check 15 now
  prints `[15/16]` and remains PASS with the same expectations.

### 2.5 Version, shell, build/acceptance scripts and documentation

- Version 0.11.0 in `Cargo.toml`/`Cargo.lock`, `nano-core::VERSION`, both
  kernel banners, the `Nano Core 0.11.0` boot key/value, the framebuffer
  header and the Console window title.
- Boot phase line: `Phase 11 - multiple embedded ring-3 programs, per-segment
  W^X, NX stack/data and guard page`; both kernels print `Nano OS Phase 11
  ready`.
- Shell success/failure strings are `PHASE11 SELFTEST PASS/FAIL`; help and
  command descriptions mention the helper program, W^X/NX/guard protection
  and the updated self-test.
- `scripts/build.ps1` validates both `nano-user` and `nano-helper` outputs
  for each target before building the ISOs.
- `scripts/test.ps1` was updated for Phase 11: serial log prefix
  `nano-os-phase11-`, version `0.11.0`, the new phase banner, 16-check
  markers (`11/16] serial console`), `PHASE11 SELFTEST PASS`, helper output
  (`[helper] ring-3 helper program (id 1), rodata/data ok`, `helper pid=`,
  `status=3`), child `arg=1`, `user protections    : PASS`, `rodata write
  blocked`, `guard page 0x201fa000 blocked`, `User pages  :`, `two embedded
  program images`, the Legacy `NX data not advertised (skipped)` /
  `User pages  : NX not advertised` expectations, the Modern `NX data blocked`
  / `User pages  : NX enabled` expectations, and the updated help text. It
  also compares expected strings with case-sensitive `Contains` instead of the
  previous wildcard match after a mismatch surfaced on the long `User
  launch`/`User faults` lines, and it drops the old `User faults` CR2
  `addr` expectation that is no longer the last recorded fault (the last
  fault is now the NX probe at `0x20001020` on Modern or the guard probe at
  `0x201FA000` on Legacy).
- `README.md` updated for Phase 11 (milestone summary, 16-check self-test
  sample and Legacy differences, new protection-check description, build
  commands, layout, boot paths, implementation notes, measured results,
  limitations and next recommendations).
- New `docs/phase11-report.md` (this file).

## 3. Files touched

- Modified: `Cargo.toml`, `Cargo.lock`, `kernel/core/build.rs`,
  `kernel/core/src/lib.rs`, `kernel/core/src/boot.rs`,
  `kernel/core/src/paging/mod.rs`, `kernel/core/src/paging/x86.rs`,
  `kernel/core/src/paging/x86_64.rs`, `kernel/core/src/user.rs`,
  `kernel/core/src/selftest.rs`, `kernel/core/src/shell.rs`,
  `kernel/core/src/framebuffer.rs`, `kernel/user/src/main.rs`,
  `kernel/user/Cargo.toml`, `kernel/legacy/src/main.rs`,
  `kernel/modern/src/main.rs`, `scripts/build.ps1`, `scripts/test.ps1`,
  `README.md`.
- New: `kernel/user/src/helper.rs`, `docs/phase11-report.md`.
- Regenerated: `dist/NanoOS-Legacy.iso`, `dist/NanoOS-Modern.iso` and the
  three `dist/serial-*.txt` logs (fresh Phase 11 full-command runs).
- No changes were needed in `scripts/run-qemu.ps1` or the image builder
  sources.

## 4. Verification

### 4.1 Build and unit tests

`powershell -ExecutionPolicy Bypass -File scripts/build.ps1` completed with
exit code 0 and produced both ISOs and all six ELFs. The build log contained
only the usual future-incompatibility warning about the `core` package built
through `-Z build-std`; the three earlier unused-item warnings (`PAGE_MASK`
import, `SPLIT_WINDOW` constant, `ProtectionProbe.status`) were removed before
the final build.

`cargo test -p nano-image-builder --release` passed all 9 unit tests
(exit code 0).

### 4.2 Acceptance matrix

`powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` ran the
six QEMU cases after the final `scripts/test.ps1` update and reported
`=== All Phase 11 tests passed ===` (6/6, exit code 0):

| Case | Edition / firmware | Input under test | Result |
| --- | --- | --- | --- |
| 1 | Legacy / BIOS | COM1 command sequence | PASS, exit 33 |
| 2 | Modern / BIOS | COM1 command sequence | PASS, exit 33 |
| 3 | Modern / UEFI x64 | COM1 command sequence | PASS, exit 33 |
| 4 | Legacy / BIOS | PS/2 keyboard via monitor `sendkey` | PASS, exit 33 |
| 5 | Modern / BIOS | PS/2 keyboard via monitor `sendkey`, then `mouse` | PASS, exit 33 |
| 6 | Modern / BIOS | PS/2 mouse moves/click via monitor, then `mouse` | PASS, exit 33 |

The first three cases sent `selftest`, `display`, `keyboard`, `input`,
`mouse`, `clock`, `user`, `uptime`, `tasks`, `yield`, `sleep` and `exit`, and
verified all sixteen self-test lines, `PHASE11 SELFTEST PASS`, the helper
output and status 3, the helper+child wait 7, the non-reaping `wait_status`
peeks and post-reap `-1`, the orphan auto-reap proof, the three protection
probe outcomes (NX skipped on Legacy), the `User pages` NX/guard/two-ELF line,
the two ELF sizes, the updated task table (`PID`, `Parent`), `User faults`
with the last fault details, and no `SELFTEST FAIL`.

### 4.3 Self-test results

All sixteen checks passed on Legacy/BIOS, Modern/BIOS and Modern/UEFI. Key
Phase 11 check lines from the fresh Modern/BIOS serial log:

```text
  [8/16] wait queue          : PASS (blocked 3 ticks, 1 wakeup, per-task join, sleeping mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed)
  [10/16] display windows    : PASS (1280x800 @ 32 bpp, 3 windows, 116x45 console, 7 then 0 redraws, pixel ok, pointer/focus ok, key edit ok)
  [11/16] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 2391 TX by IRQ4, 2391 THRE interrupts, 0 pending)
  [helper] ring-3 helper program (id 1), rodata/data ok
  [user] helper pid=1285 status=3
  [user] wait_status before reap=7
  [user] child pid=1541 wait status=7
  [user] wait_status after reap=-1
  [user] orphan parent: child pid=  [user] child entered: arg=1
1797 exiting with code 9
  [user] child pid=1797, exiting with code 7
  [12/16] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 37 writes, 28 syscalls, 6 rejected, helper+child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, orphan reaped)
  [14/16] wall clock          : PASS (2026-12-18 15:11:25 CMOS RTC, boot latch correlated, resync ok, subsecond 760 ms, 64-bit tick 276)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x4 ip 0x20000690 addr 0x20200000, exit status -15
  [15/16] user fault handling  : PASS (ring-3 #PF vector 14, error 0x4, ip 0x20000690, addr 0x20200000, status -15, user access, address ok, reaped)
  [user] protect: writing read-only rodata
  [FAULT] ring-3 task 'user-prot-rodata' terminated: vector 14 error 0x7 ip 0x20000394 addr 0x20001030, exit status -15
  [user] protect: reading stack guard page
  [FAULT] ring-3 task 'user-prot-guard' terminated: vector 14 error 0x4 ip 0x2000031b addr 0x201fa000, exit status -15
  [user] protect: executing NX data page
  [FAULT] ring-3 task 'user-prot-nx' terminated: vector 14 error 0x15 ip 0x20001020 addr 0x20001020, exit status -15
  [16/16] user protections    : PASS (rodata write blocked, guard page 0x201fa000 blocked, NX data blocked)
PHASE11 SELFTEST PASS
```

Legacy/BIOS reported the expected platform differences:

```text
  [8/16] wait queue          : PASS (blocked 2 ticks, 1 wakeup, per-task join, sleeping mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok, reclaimed)
  [10/16] display console     : PASS (VGA text 80x25, cell ok)
  [11/16] serial console     : PASS (COM1 115200 8N1, 9 RX bytes, 1506 TX by IRQ4, 1506 THRE interrupts, 0 pending)
  [12/16] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 37 writes, 28 syscalls, 6 rejected, helper+child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, orphan reaped)
  [14/16] wall clock          : PASS (2026-12-18 15:11:23 CMOS RTC, boot latch correlated, resync ok, subsecond 800 ms, 64-bit tick 180)
  [FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x5 ip 0x200005a9 addr 0x20200000, exit status -15
  [15/16] user fault handling  : PASS (ring-3 #PF vector 14, error 0x5, ip 0x200005a9, addr 0x20200000, status -15, user access, address ok, reaped)
  [user] protect: writing read-only rodata
  [FAULT] ring-3 task 'user-prot-rodata' terminated: vector 14 error 0x7 ip 0x20000365 addr 0x20001024, exit status -15
  [user] protect: reading stack guard page
  [FAULT] ring-3 task 'user-prot-guard' terminated: vector 14 error 0x4 ip 0x20000301 addr 0x201fa000, exit status -15
  [16/16] user protections    : PASS (rodata write blocked, guard page 0x201fa000 blocked, NX data not advertised (skipped))
PHASE11 SELFTEST PASS
```

Modern/UEFI matched Modern/BIOS on the fault/protection paths (`error 0x7`
rodata at `0x20001030`, `error 0x4` guard at `0x201fa000`, `error 0x15` NX at
`0x20001020`, `PHASE11 SELFTEST PASS`) and reported `8 then 0 redraws ...
key edit ok`, `9 RX bytes, 2391 TX by IRQ4, 2391 THRE interrupts, 0 pending`,
check 12 with 26 syscalls, and check 14 `subsecond 250 ms, 64-bit tick 225`.
Self-test PIDs in check 12 were 2307/1284 (helper) and 1540/1541
(child) on Legacy/Modern, orphan children 1796/1797 and live `user` command
PIDs 3587 (Legacy) / 3844 (Modern) with helper 2052/2053 and child
2308/2309.

### 4.4 Feature evidence

- **Two embedded programs / `SYS_SPAWN` selection:** the `user` status line
  shows `User ELF : 10088 bytes (program 0) + 12520 bytes (program 1) embedded`
  on Legacy and `10200 + 12640` on Modern. The helper program ran from its own
  ELF, printed `[helper] ring-3 helper program (id 1), rodata/data ok`, and
  exited with status 3, which the main program verified with `helper pid=...
  status=3` and reaped with `wait`. `User launch` counted `3 spawn, 3 wait
  (last child pid ..., status 7)` after the self-tests (helper, child and
  orphan parent) and the separate `user` command ran the helper and child
  again; the invalid call count included program id 99.
- **W^X page permissions:** the rodata probe wrote to `PROTECTED_RODATA` in
  the R-only segment and was stopped by `#PF` error `0x7` (present, write,
  user) with CR2 inside the user window (`0x20001024` Legacy,
  `0x20001030` Modern). `.text` and `.data` are mapped from separate
  `PT_LOAD` segments; the loader rejects W+X segments (no such segment exists
  in the embedded ELFs; the rejection path is present but not triggered by a
  built image).
- **NX stack/data:** Modern (`qemu64`, NX advertised) enabled NX, reported
  `User pages  : NX enabled, explicit guard page 0x201fa000, two embedded
  program images`, and stopped a call into the 16-byte `0xC3` NX data array
  with `#PF` error `0x15` at `0x20001020`, status `-15`. Legacy (`qemu32`, NX
  not advertised) reported `User pages  : NX not advertised, ...` and
  check 16 recorded `NX data not advertised (skipped)`.
- **Explicit guard page:** both editions faulted a ring-3 read of
  `0x201FA000` with vector 14, error `0x4` (non-present), CR2
  `0x201FA000`, status `-15`; the guard page is the page between the stack
  bottom `0x201FB000` and the lower window.
- **Fault containment:** every probe (rodata write, guard read, NX execute)
  terminated only its own ring-3 task with status `-15`, was reaped, and the
  kernel kept running the remaining probes and shell; the final
  `User faults` line reflected the last probe (3 terminated on Legacy, 4 on
  Modern, including the ordinary fault test).
- **Cumulative `user` command counters:** Legacy `57 write calls (1124
  bytes), 5 exit calls, 4 getpid, 5 yield, 2 sleep, 4 uptime`; Modern BIOS
  `58 write calls (1166 bytes), 5 exit calls, 4 getpid, 5 yield, 2 sleep, 4
  uptime`; Modern UEFI the same with `4 yield`. `User launch` showed `12 arg`
  on Modern (`11` on Legacy), `1 clock`, `1 clock_ms`, `7 wait_status (last
  -1)` on Legacy and Modern BIOS or `6` on Modern UEFI, and 10 invalid calls.
  The live `user` command printed `pid=3844`, helper `pid=2053 status=3`,
  child `pid=2309`, non-reaping `wait_status` 7 twice, reaped wait status 7
  and post-reap `-1` on Modern (Legacy `pid=3587`, helper `2052`, child
  `2308`), ending with `User task : slot 3` (Legacy `slot 2`), exit status 0,
  reaped.
- **Regression checks:** PS/2 keyboard case reported `10 key events`, `GUI
  keys : last code 0x1c release`, `GUI routes : console 5, system 0, tasks 0
  keys; last 0x0d` and the committed 4-byte console line; the mouse case
  reported `4 mouse events (2 moves)`, pointer `690,420 visible`, one console
  click and 4 packets decoded from 12 bytes with zero drops. Display
  self-test, COM1 input/RX ring, `yield`, `sleep`, `tasks`, FIFO/timeout/
  lock-timeout/generation/reparent checks and RTC resync all remained PASS.
- **Fault handling:** one ring-3 task terminated with vector 14 (`#PF`),
  CR2 `0x20200000`, status `-15`, slot reaped; error `0x4` on Modern (IP
  `0x20000690`) and `0x5` on Legacy (IP `0x200005a9`).

### 4.5 Measured consumption and timing

Artifacts from the verified build:

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 854,016 bytes |
| `dist/NanoOS-Modern.iso` | 9,263,104 bytes |
| `nano-kernel-legacy` (ELF) | 111,480 bytes |
| `nano-kernel-modern` (ELF) | 132,992 bytes |
| `nano-user` (i686 ELF) | 10,088 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-user` (x86-64 ELF) | 10,200 bytes |
| `nano-helper` (x86-64 ELF) | 12,640 bytes |
| `dist/serial-legacy-bios.txt` | 10,848 bytes |
| `dist/serial-modern-bios.txt` | 14,311 bytes |
| `dist/serial-modern-uefi.txt` | 16,437 bytes |

Headless wall time measured with a PowerShell stopwatch around
`scripts/run-qemu.ps1` (single sample on this host, not a benchmark; includes
QEMU startup/shutdown and OVMF firmware for UEFI):

| Configuration | Boot + `exit` | Boot + full command sequence |
| --- | --- | --- |
| Legacy / BIOS | 3.06 s | 6.05 s |
| Modern / BIOS | 3.98 s | 8.54 s |
| Modern / UEFI | 8.41 s | 12.93 s |

The full sequence runs `selftest`, `display`, `keyboard`, `input`, `mouse`,
`clock`, `user`, `uptime`, `tasks`, `yield`, `sleep`, `exit`; it creates
twelve ring-3 tasks on Modern (eleven on Legacy, where the NX probe is
skipped): during the self-test the main program plus its helper and child
(3), the orphan-reaping parent and child (2), the fault-test task (1) and the
protection probes (3 Modern / 2 Legacy), then the `user` command runs the main
program plus its helper and child again (3). Three runs (self-test main,
fault-test task and `user` command main) include a 20-tick sleep. Phase 11's
images and logs are larger than Phase 10's because each kernel embeds two ELF
images (about 9.6-12.6 KiB each), the protection check adds up to three more
probe tasks, the helper prints output and the acceptance script/status report
more fields; the timing sample is not a kernel performance benchmark.

Additional measured counters from the fresh serial logs:

- Display refresh at `display`: Modern BIOS `13 frames, 79 row redraws, 208
  rows skipped`, console `cursor 23,44 scrolls 149`; Modern UEFI `11 frames,
  64 row redraws, 177 rows skipped`, `scrolls 167`. The `display windows`
  self-test measured `7 then 0` redraws on Modern BIOS and `8 then 0` on
  Modern UEFI with `pixel ok, pointer/focus ok, key edit ok`.
- Serial input at `input` on all three configurations: 32 serial bytes, 0
  keyboard bytes; wait queue `4 blocks, 4 wakeups (0 from timer polls)`; RX
  ring `32 bytes received by IRQ4, 0 dropped`. TX: Legacy `4432 queued, 4432
  sent by THRE IRQ, 0 polled, 3006 THRE interrupts, 0 pending, high water
  123`; Modern BIOS and UEFI `6136 queued, 6136 sent by THRE IRQ, 0 polled,
  4550 THRE interrupts, 0 pending, high water 123`. Every transmit byte took
  the THRE IRQ path; no fallback polling occurred.
- Serial self-test check 11: `9 RX bytes, 2391 TX by IRQ4, 2391 THRE
  interrupts, 0 pending` on both Modern configurations, and `9 RX bytes, 1506
  TX by IRQ4, 1506 THRE interrupts, 0 pending` on Legacy.
- Wait-queue self-test check 8: blocked 3 ticks on Modern BIOS, 5 ticks on
  Modern UEFI and 2 ticks on Legacy, 1 wakeup, with `per-task join, sleeping
  mutex ok, FIFO ok, timeout ok, lock timeout ok, generation ok, reparent ok,
  reclaimed`.
- User-mode self-test check 12: 37 writes, 6 rejected invalid calls,
  `helper+child wait 7`, `wait_status non-reaping ok`, slept 20 ticks,
  `clock ok`, `orphan reaped`; total syscalls 28 on Legacy and Modern BIOS and
  26 on Modern UEFI (the child-status polling loop yielded a different
  number of times before the child became a zombie).
- Protection self-test check 16: Legacy rodata error `0x7` IP `0x20000365`
  address `0x20001024`, guard error `0x4` IP `0x20000301` address
  `0x201FA000`, NX skipped; Modern rodata error `0x7` IP `0x20000394`
  address `0x20001030`, guard error `0x4` IP `0x2000031B` address
  `0x201FA000`, NX error `0x15` IP and address `0x20001020`. All probe tasks
  exited via the fault path with status `-15` and were reaped.
- Generation-tagged PIDs seen in `tasks`: `idle` 257, `shell` 258 and `gui`
  259 (slots 0, 1, 2, generation 1), parent 0. Final `tasks` table dispatch
  counters: Legacy `356 timer entries, 256 context switches` (idle 91 runs,
  shell 100); Modern BIOS `516 timer entries, 443 context switches` (idle 43,
  shell 128, gui 196); Modern UEFI `441 timer entries, 388 context switches`
  (idle 42, shell 107, gui 169).
- RTC: latch taken at tick 0 on all three configurations. At `clock`: Modern
  BIOS reported 4 RTC reads, 1 offset increase, wall time `.160` with offset
  `+1 s`, 64-bit ticks 416, epoch `850921887` and `850921887200 ms`; Modern
  UEFI reported 4 reads, 1 offset increase, `.550`, offset `+1 s`, ticks 355,
  epoch `850921891` and `850921891550 ms`; Legacy reported 3 reads, 1 offset
  increase, `.810`, offset `+1 s`, ticks 281, epoch `850921884` and
  `850921884830 ms`. Check 14 reported subsecond 800/760/250 ms and 64-bit
  ticks 180/276/225 on Legacy/Modern BIOS/Modern UEFI. No lagging reads or
  busy skips were observed, and the host date was 2026-12-18.
- Acceptance matrix: all six QEMU cases passed (QEMU exit 33, kernel reported
  successful boot, expected output verified, ending `All Phase 11 tests
  passed`); `cargo test -p nano-image-builder --release` passed 9/9 tests.

## 5. Defects found during bring-up

- **Per-segment permissions needed a loader flag path:** the Phase 10 loader
  mapped every segment user-accessible and writable regardless of `PF_W`. It
  now derives `writable`/`executable` from the ELF program header flags,
  rejects `PF_W | PF_X` segments, maps each page through the new
  `map_user_page` flags and leaves Legacy's user page table empty until pages
  are mapped (so the guard page and unused window slots are non-present).
- **Legacy NX availability:** QEMU's Legacy `qemu32` CPU does not advertise
  NX (`Features` lacks `nx`, extended CPUID `EDX` has no NX bit), so setting
  NX PTE bits on Legacy would cause reserved-bit page faults. `enable_nx()`
  probes CPUID and sets `IA32_EFER.NXE` only when advertised, and
  `map_user_page` sets `NO_EXECUTE` only when `nx_enabled()`; check 16 skips
  the NX probe on Legacy and prints `NX data not advertised (skipped)`.
- **User page-table leak fixes:** since the 4 KiB page window can now be
  mapped per page and the guard page is intentionally unmapped, Legacy's
  `destroy_address_space` was completed to free mapped user frames, the split
  page table and the page directories, so repeated spawns do not leak frames.
- **The protection probe tasks initially lacked a safe fallback:** a probe
  that succeeded would have fallen through to the normal program flow and
  exited 0, which would not match the expected `-15`. Each probe branch now
  prints a "not blocked" line and exits with status 1 after the attempted
  operation, so a missing protection fails the check.
- **Compiler warnings in the new paging/probe code:** unused `PAGE_MASK`
  import and `SPLIT_WINDOW` constant in `paging/x86.rs` and the unused
  `status` field in `ProtectionProbe` were removed before the final build.
- **Acceptance script expectations lagged new output:** `scripts/test.ps1`
  needed the Phase 11 version/banner/phase strings, 16-check labels, helper
  output, protection-check strings, `User pages`/two-ELF lines and the Legacy
  vs Modern NX expectations. A wildcard-match bug in the script's `Expected`
  loop (`-notlike "*$text*"`) made long expected strings containing `[` or
  `]` fail; it was replaced with case-sensitive `Contains`. The old
  `User faults` `addr 0x0000000020200000` expectation was replaced by the
  `User faults` header because the last recorded fault after Phase 11 is the
  NX probe (`0x20001020`) on Modern or the guard probe (`0x201FA000`) on
  Legacy.
- **Test log interleaving:** the orphan-parent PID line and the child's
  first line are printed by concurrent tasks and can interleave on the serial
  port (observed on Modern BIOS as `child pid=  [user] child entered: arg=1`
  followed by `1797 exiting with code 9`). This is expected concurrent output,
  not a lost character; the acceptance script matches the stable prefixes.

No other build or runtime failures occurred during final verification. The
Legacy/BIOS `Mouse : not detected` condition is the same QEMU headless
limitation documented in earlier phases, not a Phase 11 regression.

## 6. Known limitations

- **User programs are still static and few:** two compiled-in ELF programs
  (`nano-user` id 0, `nano-helper` id 1) are linked at `0x2000_0000` and
  selected by numeric program id; there is no ramfs/initrd file lookup, no
  program names, no `fork`/`exec`, no filesystem and no dynamic linker. Each
  spawn reloads the ELF from scratch. `spawn` rejects ids other than 0 and 1.
- **User address space:** one fixed 2 MiB window (`0x2000_0000..0x2020_0000`),
  four stack pages (`0x201FB000..0x201FF000`) and an unmapped guard page
  (`0x201FA000`); no demand paging, ASLR, copy-on-write, shared memory or
  swapping. ELF segments must lie below the stack bottom and be 4 KiB
  page-mappable; there is no support for overlapping/unaligned segment
  permission changes within a page (the later mapping wins) and the loader
  does not validate `PF_R` separately (all mapped user pages are readable).
- **NX on Legacy:** Legacy's tested QEMU `qemu32` CPU does not advertise NX,
  so `IA32_EFER.NXE` is not enabled there and non-executable pages are not
  enforced on Legacy; its protection coverage is the rodata write and guard
  page read. An NX-capable 32-bit CPU would enable NX and run the probe, but
  that variant was not tested. NX does not cover kernel mappings on either
  edition (kernel pages remain executable in this test setup).
- **W^X rejection path untested by a real image:** the loader rejects ELF
  segments that are both writable and executable, but both embedded programs
  use well-formed separate RX/R/RW segments, so the rejection branch is
  compiled in and reviewed rather than exercised by the acceptance matrix.
- **System calls:** `int 0x80` on both editions (not x86-64 `syscall`/`sysret`).
  Services 1-13 exist: `write`, `exit`, `getpid`, `yield`, `sleep`, `uptime`,
  `fault_probe`, `spawn`, `wait`, `arg`, `clock`, `clock_ms` and
  `wait_status`. `write` truncates at 4096 bytes and writes to COM1.
  Software pointer validation checks only that a buffer range lies in the
  fixed window and is mapped; per-segment permissions are enforced by the
  hardware page tables, not re-checked before kernel copies.
- **Process model:** generation-tagged PIDs encode the slot in the low byte
  and a 24-bit per-slot generation in the upper bits (stored as `u32` in the
  stats); the generation wraps after 16,777,215 allocations of the same slot.
  `wait` only accepts the direct parent, uses a fixed 500-tick timeout and
  reaps on success; a timed-out wait leaves the child as a zombie for a later
  wait or orphan reaping. `wait_status` only reports finished zombie children
  (no running/stopped states, no asynchronous signals). When a parent exits,
  its children are reparented to PID 0 and finished user orphans are reaped by
  the idle task; running orphans keep running until they exit. `reap_orphans`
  releases only finished user orphans with `cr3 != 0`; finished kernel orphans
  stay until reaped or reused. `spawn` fails when the eight task slots are
  full.
- **Fault handling:** ring-3 CPU faults terminate only the faulting task with
  status `-(vector + 1)`; CR2 is recorded only for `#PF` (other vectors store
  0), and a kernel-mode fault still halts the machine. The fault and
  protection self-tests exercise ring-3 `#PF` exceptions only. The last
  recorded fault is overwritten by each new fault, so `User faults` shows only
  the most recent probe.
- **Synchronisation, scheduling and the rest of the system** are unchanged
  from Phase 10: strict round-robin with a 10 ms quantum, no priorities;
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

## 7. Recommended next task: Phase 12

1. **Programs and filesystem:** add a small ramfs/initrd or filesystem with
   named executables passed to `spawn`, a table-driven ELF loader, user heap
   growth and argument passing beyond a single word; add stress tests for
   many children/orphans across slot reuse.
2. **Synchronisation and scheduling:** condition variables/semaphores, sorted
   wait-queue deadlines, `lock_timeout` under real multi-task contention, and
   priority or fair-share scheduling if needed.
3. **GUI framework:** overlap/drag support with a back buffer and rectangular
   damage regions, per-window event queues/widgets, an in-OS consumer for
   committed editor lines or a terminal surface, and Ctrl/Alt chord delivery.
4. **Platform and verification:** real-hardware input retest (PS/2 mouse on
   Legacy, UART at physical speeds), NX-capable Legacy CPU verification,
   ACPI MADT parsing, KVM and Secure Boot evaluation, and broader serial
   TX/RX stress.

See [README.md](../README.md) for the full build/test instructions, measured
results and consolidated limitations, and
[phase10-report.md](phase10-report.md) for the Phase 10 baseline.
