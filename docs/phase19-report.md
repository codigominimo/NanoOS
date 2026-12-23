# Nano OS - Phase 19 report

## 1. Objective

Phase 19 adds `fork` and `exec` to the ring-3 process runtime on top of the
shared open-file-description model from Phase 18, while keeping both Nano OS
editions (Legacy i686/BIOS Multiboot2 and Modern x86-64/BIOS+UEFI Limine
revision 6) building and booting from their ISO images.

The concrete scope delivered was:

- Deep-copied user address spaces for `fork` (the whole 2 MiB user window
  except the guard page), a child ring-3 frame returning 0, preserved
  parent/child descriptors sharing descriptions and offsets, and PID/parent
  linkage through the existing task table.
- `exec` that loads the replacement initrd ELF into a fresh address space
  before mutating the caller, preserves the task slot/PID/parent PID, replaces
  the startup frame and heap break, closes `FD_CLOEXEC` descriptors, keeps the
  remaining descriptors sharing their descriptions and offsets, and leaves the
  caller untouched on failure.
- Syscalls 43 and 44 (`fork`, `exec`) with ring-3 wrappers in
  `kernel/user/src/runtime.rs` and `SYS_ARG` propagation through exec's legacy
  argument word.
- A ring-3 `/bin/nano-cat forkexec` probe, `/bin/nano-helper execprobe` mode
  and self-test check 22, for a total of 22 checks with
  `PHASE19 SELFTEST PASS/FAIL`.
- Version `0.19.0` and Phase 19 banners, updated README, this report and fresh
  build/unit/acceptance/serial logs under `dist/phase19-*`, preserving Phase
  18 evidence and code paths.

Everything remains `no_std`/`no_main` Rust; assembly is still limited to entry,
context, interrupt, CPU and low-level I/O stubs. There are no new external
dependencies. The work does not add signals, mutable environments,
`setuid`/`setgid`, pipes/sockets, threads or copy-on-write/demand paging.

Status: **complete and verified**. The release build succeeded; image-builder
unit tests passed 9/9; `scripts/test.ps1 -SkipBuild` passed 12/12 QEMU cases
(exit code 33); Legacy BIOS, Modern BIOS and Modern UEFI each reported
`22/22` checks `PASS` and `PHASE19 SELFTEST PASS` with a 2 MiB ATA disk, and
the no-disk acceptance run also reported `PHASE19 SELFTEST PASS`.

## 2. What was implemented

### 2.1 `fork` (syscall 43)

- **Address-space deep copy.** `paging::clone_address_space(source_root)`
  rejects a zero or kernel root, creates a fresh address space and walks the
  user window from `USER_WINDOW_BASE` to `USER_WINDOW_END`, skipping
  `USER_GUARD_PAGE`. For every mapped page it allocates a fresh frame, copies
  one `PAGE_SIZE` page, and maps the frame at the same virtual address with the
  source page's writable and executable permissions. Any allocation or mapping
  failure destroys the partial address space and returns `None`, leaving the
  parent untouched.
- **Task creation.** `task::fork_current(new_cr3, frame_address)` runs with
  interrupts disabled while the child slot is built. It selects an
  `Empty`/`Finished` slot (releasing a finished slot first), allocates a 16 KiB
  kernel stack, clones the caller's ring-3 interrupt frame with
  `arch::clone_user_frame` and makes the cloned frame's return value 0, then
  allocates a tagged PID. `user::fork_open_files` copies every live parent
  descriptor to the same fd number in the child, preserving `cloexec` and
  retaining the shared description. The child is published as `Ready` with the
  name `user-fork`, the parent's tagged PID as `parent_pid`, the same `arg`,
  `brk` and `fault_test`, and `runs = 0`. The parent receives the child's
  tagged PID; failure returns `-1` after releasing the unused stack/frame and
  destroys the unpublished address space in the syscall path.
- **Memory isolation.** Parent and child have separate physical pages for every
  mapped user page, so writes in either direction remain private. No
  copy-on-write, demand paging or shared memory is used.

### 2.2 `exec` (syscall 44)

- **Arguments.** `exec` reuses the packed `spawnv` block (canonical
  NUL-terminated path, up to seven extra arguments, terminated by an empty
  string) and receives the legacy argument word in the `c` register slot. On
  success that word becomes the replacement task's `arg`, observable through
  `SYS_ARG` and startup context.
- **Pre-validation and loading.** `SYS_EXEC` parses the block, rejects
  `noexec` mount paths, creates a fresh address space and loads the replacement
  initrd ELF with its startup vectors before touching the caller. Parse,
  policy, ELF-load or mapping failure increments `EXEC_FAILURES`, destroys only
  the newly created address space and returns `-1`; the caller's memory,
  descriptors, flags and offsets are unchanged.
- **In-place replacement.** Only after the new image is ready does
  `task::exec_current` run with interrupts disabled: it switches CR3 to the
  new root, keeps the task slot, tagged PID and parent PID, replaces the task
  name, sets `arg` to the provided word, clears `fault_test` and resets `brk`
  to `USER_HEAP_BASE`, calls `user::close_exec_open_files(slot)` to close every
  `FD_CLOEXEC` descriptor and release its description, resets the ring-3
  interrupt frame with `arch::reset_user_frame` to the new entry and user
  stack top, and destroys the old address space. The old address space is
  destroyed only after the switch. `EXEC_CALLS` is incremented and the new
  image starts with the new entry, stack, startup vectors and heap break.

### 2.3 Descriptor behavior across `fork` and `exec`

- **`fork` inheritance.** `user::fork_open_files(parent_slot, child_slot,
  parent_pid, child_pid)` clears the child table, then copies every live parent
  entry at the same fd number. Each copied entry retains the shared
  `FileDescription`, copies the `FD_CLOEXEC` bit unchanged and is counted in
  `FORKED_FDS`. Unlike `spawn` inheritance, `fork` never skips close-on-exec
  descriptors. On a retain failure, previously retained entries are released
  and the child table is cleared.
- **`exec` cleanup.** `user::close_exec_open_files(slot)` closes every live
  descriptor marked `FD_CLOEXEC`, releases its shared description (dropping the
  tmpfs retain when the last reference disappears) and counts the entries in
  `CLOEXEC_CLOSED`. Unmarked descriptors survive at the same fd numbers and
  keep sharing their descriptions and offsets with any other holder (including
  the parent after `fork`).
- **Exit cleanup remains unchanged.** `task::finish_slot` still calls
  `user::release_task_open_files`, releasing all descriptors of an exiting
  child and each shared description exactly once. Counters `FORK_CALLS`,
  `EXEC_CALLS`, `EXEC_FAILURES`, `FORKED_FDS` and `CLOEXEC_CLOSED` are exposed
  by `stats()` and feed the `User fork` diagnostics.

### 2.4 Ring-3 wrappers, probe and self-test check 22

- **`kernel/user/src/runtime.rs`** adds `SYS_FORK = 43`, `SYS_EXEC = 44`,
  `fork()`, `getpid()`, `execv(block, arg)` and `execv_args(...)` built on the
  existing 512-byte packed block encoder.
- **`kernel/user/src/cat.rs`** adds `check_fork_exec()`, selected by
  `/bin/nano-cat forkexec` (exit status 10). It performs three forks from the
  parent:
  1. Fork 1 verifies the inherited private static marker and changes it in the
     child while the parent changes and verifies its own copy. Before the fork
     the parent writes `abcdef` to `/tmp/fork-a`, marks the descriptor
     `FD_CLOEXEC` and seeks to offset 2; the child verifies `FD_CLOEXEC` is set,
     reads `cd` (moving the shared offset to 4) and exits with status 12. The
     parent reads `ef` at offset 4, verifies end-of-file offset 6 and verifies
     its own marker.
  2. Fork 2 calls `execv` twice with invalid targets (a missing path and
     non-executable `/etc/motd`); both return `-1` and increment
     `exec_failures`. The child verifies its static marker, descriptor access
     mode `O_RDWR`, `FD_CLOEXEC`, still-open descriptor and offset 6 are
     unchanged, then exits with status 13; the parent verifies its own
     descriptor flag, offset and marker.
  3. Fork 3's child opens `/tmp/fork-close` (fd C), marks it `FD_CLOEXEC`, and
     `execv`s `/bin/nano-helper execprobe <pid> <C> <fd_b> 4242`, where B is an
     inherited kept descriptor for `/tmp/fork-keep` (opened by the parent at
     offset 2 without close-on-exec). The helper verifies its PID matches the
     fork child's PID, `SYS_ARG == 4242`, five fresh startup arguments, the
     closed C descriptor rejected by `fcntl`/`read`/`write`, and B still
     `O_RDWR` at offset 2 reading `cd` (offset becomes 4); it exits with status
     10. The parent reaps status 10, reads `ef` from B at offset 4 proving the
     shared description/offset survived exec, and reopens C to verify the file
     content remains in tmpfs after its descriptor was closed.
  4. The probe checks total `fork_calls == 3`, `exec_calls == 1`,
     `exec_failures == 2`, `forked_fds == 3`, `cloexec_closed == 1`, zero open
     fds / zero active descriptions, an empty valid tmpfs, and cleans up its
     temporary files and `/tmp` if it created the directory.
- **`kernel/user/src/helper.rs`** adds the `execprobe` mode, which exits 10 on
  success or a nonzero failure status on mismatch.
- **`kernel/core/src/user.rs`** adds `run_fork_exec_selftest()`: it spawns
  `/bin/nano-cat forkexec` with `spawn_path_args`, joins with a 3000-tick
  bound, verifies reaping and exit status 10, checks the deltas above
  (`fork_calls == 3`, `exec_calls == 1`, `exec_failures == 2`,
  `forked_fds == 3`, `cloexec_closed == 1`), zero active fds/descriptions and
  an empty valid tmpfs, then prints the `[22/22] fork and exec` line.
- **`kernel/core/src/selftest.rs`** invokes `run_fork_exec_selftest()` after
  check 21 and uses `/22` numbering. `kernel/core/src/shell.rs` prints
  `PHASE19 SELFTEST PASS/FAIL` and the updated `help` text. Version strings
  were updated to `0.19.0` in `Cargo.toml`, `Cargo.lock`, `lib.rs`, `ramfs.rs`,
  `user.rs`, `framebuffer.rs`, `boot.rs`, both kernels and the user/helper
  environment (`VERSION=0.19.0`); `boot.rs` prints
  `Phase 19 - fork/exec, deep-copied address spaces, shared descriptors and close-on-exec`.

### 2.5 Acceptance harness and repository documentation

- `scripts/test.ps1` is now the Phase 19 acceptance harness. It checks the
  `Nano OS 0.19.0` banner, the Phase 19 banner line, `/22` numbering,
  `PHASE19 SELFTEST PASS`, the exact check 20, check 21 and check 22 lines,
  `[cat] fds`, `[cat] forkexec`, `[helper] exec probe`, the `User fds` and
  `User fork` lines, updated `User tmpfs`/`User meta` counters and the updated
  `help` text. It still runs the same 12 QEMU cases: the three main disk
  configurations, the no-disk selftest, keyboard and mouse cases, and the
  Legacy reboot-persistence and Modern UEFI corruption/recovery cases.
- `README.md` and this report document the `fork`/`exec` implementation,
  syscalls 43-44, descriptor rules, probe/check 22, measured sizes/hashes/logs
  and limitations. Source doc comments in `user.rs`, `task/mod.rs`,
  `paging/mod.rs` and the runtime describe the new paths.
- Phase 18 files and `dist/phase18-*` evidence were preserved untouched.

## 3. Measured results

Artifacts from the verified Phase 19 release build (`scripts/build.ps1`):

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 999,424 bytes (488 image sectors) |
| `dist/NanoOS-Modern.iso` | 9,414,656 bytes (4,597 image sectors) |
| `nano-kernel-legacy` (i686 ELF) | 257,664 bytes |
| `nano-kernel-modern` (x86-64 ELF) | 283,376 bytes |
| `nano-user` (i686 ELF) | 19,168 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 57,580 bytes |
| `nano-user` (x86-64 ELF) | 15,264 bytes |
| `nano-helper` (x86-64 ELF) | 16,824 bytes |
| `nano-cat` (x86-64 ELF) | 53,704 bytes |
| `dist/phase19-build.log` | 6,624 bytes |
| `dist/phase19-unit.log` | 2,284 bytes |
| `dist/phase19-acceptance.log` | 17,128 bytes |
| `dist/phase19-serial-legacy-bios.txt` | 18,666 bytes |
| `dist/phase19-serial-modern-bios.txt` | 22,134 bytes |
| `dist/phase19-serial-modern-uefi.txt` | 24,179 bytes |

Image hashes:

```text
NanoOS-Legacy.iso  SHA-256 1353C11BD9D25E605288C6BD9846DAB9690A3DF9F79DEE44E12901BE57B7F905
NanoOS-Modern.iso  SHA-256 E8B2D54F8DA2539A0B517189A8072304897352DE4613DF47F42759D58FD74B05
```

The embedded initrd totals **89,329 bytes on Legacy** (19,168 + 12,520 +
57,580 + 54 + 7) and **85,853 bytes on Modern** (15,264 + 16,824 + 53,704 +
54 + 7).

Comparison with Phase 18:

| Metric | Phase 18 | Phase 19 | Difference |
| --- | --- | --- | --- |
| Legacy ISO | 991,232 B | 999,424 B | +8,192 B |
| Modern ISO | 9,402,368 B | 9,414,656 B | +12,288 B |
| Legacy kernel | 249,472 B | 257,664 B | +8,192 B |
| Modern kernel | 271,088 B | 283,376 B | +12,288 B |
| i686 `nano-user` | 19,168 B | 19,168 B | 0 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 49,504 B | 57,580 B | +8,076 B |
| x86-64 `nano-user` | 15,264 B | 15,264 B | 0 B |
| x86-64 `nano-helper` | 12,728 B | 16,824 B | +4,096 B |
| x86-64 `nano-cat` | 49,712 B | 53,704 B | +3,992 B |
| Embedded initrd (Legacy) | 81,253 B | 89,329 B | +8,076 B |
| Embedded initrd (Modern) | 77,765 B | 85,853 B | +8,088 B |
| Legacy BIOS serial log | 18,034 B | 18,666 B | +632 B |
| Modern BIOS serial log | 21,504 B | 22,134 B | +630 B |
| Modern UEFI serial log | 23,549 B | 24,179 B | +630 B |

The kernel growth carries the address-space deep-copy path, fork/exec task
frame helpers, syscalls 43-44, close-on-exec cleanup, check 22 and the extra
diagnostics; `nano-cat` grew for `check_fork_exec()` and the wrappers, and
x86-64 `nano-helper` grew for `execprobe`. `nano-user` ELF sizes did not
change.

Additional measured results from the fresh Phase 19 logs:

- **Build and unit tests:** release build succeeded; only the known `core`
  future-incompatibility warning appeared. `cargo test -p nano-image-builder
  --release` passed **9/9** (`0 failed`).
- **Acceptance:** `scripts/test.ps1 -SkipBuild` passed **12/12** QEMU cases
  with exit code 33, ending with `=== All Phase 19 tests passed ===`, and
  printed `PASS: primary superblock at LBA 0 was repaired to match backup LBA
  1.`
- **All three main disk configurations** (Legacy BIOS, Modern BIOS, Modern
  UEFI) reported **22/22** checks `PASS` and `PHASE19 SELFTEST PASS`. The
  identical new check line was:

  ```text
  [22/22] fork and exec        : PASS (ring-3 probe exit 10, 3 fork, 1 exec, 2 failed exec rolled back, 3 fds inherited by fork, 1 cloexec closed on exec, descriptors 0/0 active, tmpfs empty, reaped)
  ```

  The probes printed `[helper] exec probe: pid, arg, startup vectors, cloexec
  close and shared kept offset ok` and `[cat] forkexec: deep-copied address
  spaces, shared descriptors, failed-exec rollback, exec replacement and
  cloexec ok`. Check 20 and check 21 retained their earlier results under `/22`
  numbering:

  ```text
  [20/22] persistent store     : PASS (CRC32 0xcbf43926, ATA 4096 sectors, slots 8, snapshots 63/106 B, verify ok, restore a/b ok, corrupt payload rejected, backup recovered, ring-3 probe exit 7, save 6 load 4 verify 5 delete 4 status 2, format denied, store 4 save/4 load, tmpfs empty)
  [21/22] shared descriptors  : PASS (ring-3 probe exit 9, fds 3..10, 5 dup, 2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  ```

- **No-disk acceptance case:** the Legacy BIOS no-disk run printed
  `Disk : none detected on the primary IDE channel`,
  `Store : unavailable; tmpfs snapshots remain in-memory only`,
  `[20/22] persistent store     : PASS (CRC32 0xcbf43926, no ATA disk: kernel ops skipped, ring-3 probe exit 7, save 2 load 1 verify 1 delete 1 status 1, format denied, tmpfs empty)`,
  the same check 21 and check 22 lines, `PHASE19 SELFTEST PASS`,
  `Snapshot    : none (0 bytes), 3 saved, 6 restored, 3 discarded`,
  `User store  : no ATA disk (0), 0/8 slots, 2 save, 1 load, 1 verify, 1 delete, 1 status, 1 format denied (syscalls 34-39)`,
  `User fds    : 0 open fds, 0 active shared descriptions (peak 8 of 64), 5 dup, 2 dup2, 31 fcntl, 3 inherited, 1 close-on-spawn skipped; fds 3..10`
  and `User fork   : 3 fork, 1 exec, 2 failed exec, 3 descriptors inherited by
  fork, 1 close-on-exec closed; deep-copied address spaces keep PIDs across
  exec`.
- **Reboot persistence (Legacy BIOS, one 2 MiB image):** boot 1 formatted,
  wrote `/persist` (`phase19`, 7 bytes), saved `keep1` at 62 bytes (slot 0,
  CRC32 `0xf4e75804`, generation 2) and verified it; boot 2 reported
  `Store : formatted, generation 2, 1/8 named snapshots, 62 B stored`, verified
  and loaded `keep1` (`62 bytes, CRC32 0xf4e75804`), read back
  `tmpfs /persist (7 bytes): phase19`, saw `Total: 1 entries (0 dirs, 1 files,
  0 unlinked-open), 7 bytes; heap 1 nodes, 7 B capacity`,
  `Snapshot : none (0 bytes), 0 saved, 1 restored, 0 discarded`, then deleted
  `keep1` to `(no snapshots)` and generation 3.
- **Corruption and recovery (Modern UEFI, one 2 MiB image across three boots):**
  boot 1 saved `keep1` (62 B, CRC32 `0xb95ff4a7`, slot 0) and `keep2` (57 B,
  CRC32 `0xf2881d57`, slot 1), ending at `Total: 2 of 8 slots used, 119 B;
  generation 3`. After flipping payload byte 20 of slot 0, boot 2 reported
  `Store : formatted, generation 3, 2/8 named snapshots, 119 B stored`, failed
  `store verify keep1` and `store load keep1` with `integrity check failed
  (CRC32 or snapshot structure)`, verified `keep2` (`slot 1, 57 bytes, CRC32
  0xf2881d57`), left tmpfs empty and deleted `keep1` (1 slot, 57 B, generation
  4). After zeroing LBA 0, boot 3 reported `recovered from backup superblock`,
  `1 backup recoveries`, verified and deleted `keep2` (generation 5, 0 slots),
  and the harness confirmed LBA 0 matched LBA 1 byte-for-byte with magic
  `N17STORE`.
- **`ramfs` and `tmpfs`:** `ramfs` reported `Total: 5 files, 3 executables,
  89329 bytes` (Legacy) and `85853 bytes` (Modern). `tmpfs` reported
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity`, `Peaks : 13 nodes, 65600 B capacity; 59 data growths` and
  `Snapshot : none (0 bytes), 3 saved, 10 restored, 3 discarded` on all three
  main configurations; `mounts` reported 3 entries and `Total: 3 mount(s),
  8 slot(s)`; `store` reported `Store : formatted, generation 9, 0/8 named
  snapshots, 0 B stored; recovered from backup superblock` and `Counters : 1
  format, 4 save, 4 load, 6 verify, 4 delete, 2 corrupt, 0 I/O errors, 1 backup
  recoveries`.
- **`user` counters (identical deterministic lines on all three main
  configurations):** `User tmpfs : 0 live nodes (0 dirs, 0 files,
  0 unlinked-open, 0 B stored, 0 B capacity, 64 KiB cap), 49 create, 26 mkdir,
  26 rmdir, 8 rename, 3 truncate, 68 file writes (254 bytes), 70 seek,
  46 unlink`; `User meta : 42 stat, 22 chmod, 0 chown, 6 utimens`;
  `User mounts : 3 active policy entries, 0 mount changes, 10 mount_get`;
  `User snap : none (0 B), 2 save, 4 restore, 2 discard`; `User store :
  formatted (9), 0/8 slots, 6 save, 4 load, 5 verify, 4 delete, 2 status,
  1 format denied (syscalls 34-39)`; `User fds : 0 open fds, 0 active shared
  descriptions (peak 8 of 64), 5 dup, 2 dup2, 31 fcntl, 3 inherited,
  1 close-on-spawn skipped; fds 3..10`; `User fork : 3 fork, 1 exec,
  2 failed exec, 3 descriptors inherited by fork, 1 close-on-exec closed;
  deep-copied address spaces keep PIDs across exec`; and `User initrd : 5 files
  (3 executables), 95 open, 72 read (536 bytes), 98 close, 71 brk
  (last 0x20100000, 28 heap pages mapped, 28 released)`. `User ELF` reported
  `19168 + 12520 + 57580` bytes on Legacy and `15264 + 16824 + 53704` bytes on
  Modern. `User ABI`/`User launch` values vary slightly between boots and
  editions (for example 130 writes / 12 yield / 22 wait_status on Legacy
  versus 131 writes / 13 yield / 23 wait_status on Modern, and differing PIDs
  and clock values).
- RTC timestamps, COM1 IRQ counts and boot addresses vary between boots; the
  deterministic assertions are those in `scripts/test.ps1` and the canonical
  serial logs under `dist/phase19-serial-*.txt`.

## 4. Known limitations

- **Process model scope:** `fork` deep-copies the complete 2 MiB user window
  eagerly with no copy-on-write, demand paging or ASLR and fails when frames, a
  task slot or memory are unavailable. `exec` replaces the image only from the
  immutable initrd (`nano-user`, `nano-helper`, `nano-cat`); tmpfs files remain
  data-only. There are no signals, job control, shared memory, threads, pipes,
  sockets, fd passing, `dup3`, `close_range`, mutable environments,
  `setuid`/`setgid` or dynamic task tables beyond eight slots.
- **Descriptor model scope:** each task has a fixed eight-descriptor table
  (fds 3..10) and the system has a fixed 64-description table; `fcntl`
  supports only `F_GETFD`, `F_SETFD` (`FD_CLOEXEC`) and `F_GETFL`; there is no
  `F_DUPFD`, `F_SETFL`, file locking, `F_SETFD` bits other than `FD_CLOEXEC`,
  or open-time `O_CLOEXEC` flag. Offsets are 32-bit. `fork` preserves
  `FD_CLOEXEC` on inherited descriptors, `spawn` still skips close-on-spawn
  entries and clears the flag, and a successful `exec` closes marked
  descriptors while unmarked descriptors keep sharing descriptions/offsets.
- **Inherited storage/tmpfs limits:** persistent store, tmpfs, mount policy,
  metadata and platform scope remain as in Phases 16/17: polled primary-master
  LBA28 ATA PIO only, eight fixed 320-sector snapshot slots with 160 KiB
  payload cap, no journaling/checksum authentication or automatic save/load;
  volatile heap-backed tmpfs with path <= 256 B, component <= 64 B, file <=
  64 KiB, eight mount entries; immutable data-only initrd as the lower layer;
  16-bit uid/gid and RTC-second timestamps.
- **Platform verification:** verified only under QEMU TCG 11.1.0 on Legacy
  BIOS, Modern BIOS and Modern UEFI x64 (with and without a raw 2 MiB IDE
  disk); no real hardware, KVM, real ATA/SATA/AHCI, Secure Boot or USB
  testing. Legacy QEMU does not expose NX or an auxiliary mouse, so its NX
  probe is skipped and `Mouse : not detected` while synthetic decoder tests
  run.

## 5. Verification summary

| Check | Command | Result |
| --- | --- | --- |
| Build | `powershell -ExecutionPolicy Bypass -File scripts/build.ps1` | PASS, both ISOs produced; `dist/phase19-build.log` |
| Unit tests | `cargo test -p nano-image-builder --release` | PASS 9/9; `dist/phase19-unit.log` |
| Acceptance | `powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` | PASS 12/12 cases; `dist/phase19-acceptance.log` |
| Canonical serials | QEMU with 2 MiB `-DiskPath` on Legacy BIOS, Modern BIOS, Modern UEFI | `PHASE19 SELFTEST PASS` with 22/22 checks; `dist/phase19-serial-*.txt` |

Phase 19 is closed with both independent editions and ISO images verified,
documentation updated, and no git commits performed.
