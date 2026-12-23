# Nano OS - Phase 18 report

## 1. Objective

Phase 18 adds a shared open-file description model to the ring-3 process
runtime: reference-counted descriptions shared by descriptors, `dup`/`dup2`/
`fcntl` syscalls, per-descriptor close-on-spawn flags and atomic inheritance
of descriptors across `spawn`, while keeping both Nano OS editions (Legacy
i686/BIOS Multiboot2 and Modern x86-64/BIOS+UEFI Limine revision 6) building
and booting from their ISO images.

The concrete scope delivered was:

- A bounded table of reference-counted file descriptions (up to 64) and up to
  eight descriptors per task (fds 3..10), with one tmpfs inode retain per
  description and offsets shared across duplicates and inherited children.
- Syscalls 40-42 (`dup`, `dup2`, `fcntl`) with ring-3 wrappers in
  `kernel/user/src/runtime.rs`.
- Inheritance in `task::spawn_user` before the child is published to the
  timer, skipping close-on-spawn entries, with task-exit release through
  `task::finish_slot`.
- A ring-3 `/bin/nano-cat fds` probe, `/bin/nano-helper inherit` child modes
  and self-test check 21, for a total of 21 checks with `PHASE18 SELFTEST
  PASS/FAIL`.
- Version `0.18.0` and Phase 18 banners, updated README, this report and fresh
  build/unit/acceptance/serial logs under `dist/phase18-*`.

Everything remains `no_std`/`no_main` Rust; assembly is still limited to entry,
context, interrupt, CPU and low-level I/O stubs. There are no new external
dependencies. The work is limited to the descriptor/inheritance model; it does
not add `fork`/`exec`, signals, `setuid`/`setgid`, pipes/sockets or extra
tasks.

Status: **complete and verified**. The release build succeeded; image-builder
unit tests passed 9/9; `scripts/test.ps1 -SkipBuild` passed 12/12 QEMU cases
(exit code 33); Legacy BIOS, Modern BIOS and Modern UEFI each reported
`21/21` checks `PASS` and `PHASE18 SELFTEST PASS` with a 2 MiB ATA disk, and
the no-disk acceptance run also reported `PHASE18 SELFTEST PASS`.

## 2. What was implemented

### 2.1 Shared open-file descriptions

`kernel/core/src/user.rs` replaces the former per-descriptor file state with:

```rust
struct FileDescription {
    refs: u16,          // descriptor entries sharing this description
    kind: u8,           // KIND_INITRD or KIND_TMPFS
    index: u8,          // initrd catalog index (initrd only)
    handle: tmpfs::Handle,
    flags: u8,          // open flags, including O_APPEND
    offset: u32,        // shared read/write offset
}

struct OpenFd {
    pid: u64,           // owning tagged PID; 0 means unused
    desc: u8,           // one-based description index; 0 means unused
    cloexec: bool,      // skip on ring-3 spawn
}
```

- `MAX_OPEN_FILES = 8`, `FIRST_FILE_FD = 3` and
  `MAX_DESCRIPTIONS = task::MAX_TASKS * MAX_OPEN_FILES = 64`. Descriptors are
  numbered 3..10 per task; fds 1/2 remain console write targets and fds 0 and
  11+ are rejected.
- `alloc_description` finds a slot with `refs == 0`, installs a fresh
  description with `refs = 1`, increments `ACTIVE_DESCRIPTIONS` and updates
  `PEAK_DESCRIPTIONS` with a compare-exchange loop. `retain_description`
  increments `refs` with an overflow check; `release_description` decrements
  `refs` and, when it reaches 0, clears the description, calls
  `tmpfs::release(handle)` once for a tmpfs description and decrements
  `ACTIVE_DESCRIPTIONS`.
- `close_fd_at` clears one task descriptor entry and releases its description.
  `current_fd(fd)` validates the range 3..10, the current task slot, the
  owning tagged PID, the one-based description index and `refs != 0`, so stale
  entries from recycled task slots are never visible.
- `SYS_OPEN` allocates a description with `refs = 1`. A tmpfs inode is retained
  once per description (not once per descriptor); a duplicated or inherited
  descriptor only bumps the description refcount, so an unlinked tmpfs inode
  stays alive until the last descriptor referring to the description closes or
  exits.
- `descriptor_state()` (interrupts disabled while scanning) reports open fds,
  active shared descriptions and the peak; `stats()` exposes `dup_calls`,
  `dup2_calls`, `fcntl_calls`, `inherited_fds` and `cloexec_skipped`.

Existing file syscalls now operate on descriptions:

- `SYS_OPEN` (14) performs the same path, flag and mount-policy checks as
  before, creates the description (flags `O_RDONLY=0`, `O_WRONLY=1`,
  `O_RDWR=2`, `O_CREAT=4`, `O_TRUNC=8`, `O_APPEND=16`) and returns the lowest
  free descriptor. Initrd entries accept only plain `O_RDONLY`; tmpfs opens
  enforce read/write permission bits and apply `O_TRUNC` before allocating the
  description.
- `SYS_READ` (15), `SYS_WRITE` (1) and `SYS_SEEK` (19) check the shared access
  mode, use and update the shared `offset`, reject out-of-range seeks and
  invalid buffers, and return the previous semantics. Writing to fd 1/2 still
  goes to COM1; writing to a file description truncates at the tmpfs capacity
  and `O_APPEND` starts at the current file length.
- `SYS_CLOSE` (16) closes one descriptor through `close_fd_at`; other
  descriptors sharing the description remain usable at the same offset.
- Initrd descriptions are reference-counted as well: duplicating an initrd
  descriptor and closing the original leaves the duplicate readable at the
  shared offset.

### 2.2 `dup`, `dup2` and `fcntl` (syscalls 40-42)

| # | Name | Arguments | Result |
| --- | --- | --- | --- |
| 40 | `dup` | fd | lowest free fd sharing the description, or `-1` |
| 41 | `dup2` | old fd, new fd | `newfd` sharing the description, or `-1` |
| 42 | `fcntl` | fd, command, argument | value or `-1` |

Constants in `user.rs` and the ring-3 runtime:

| Constant | Value |
| --- | --- |
| `SYS_DUP` | 40 |
| `SYS_DUP2` | 41 |
| `SYS_FCNTL` | 42 |
| `F_GETFD` | 1 |
| `F_SETFD` | 2 |
| `F_GETFL` | 3 |
| `FD_CLOEXEC` | 1 |

- **`dup`** validates the source descriptor, finds the lowest unused entry in
  the caller's eight-descriptor table, retains the source description and
  installs a new descriptor at that first free slot with `cloexec = false`.
  It fails with `-1` for an invalid source, a full table or a reference
  overflow.
- **`dup2`** validates the source descriptor and requires `newfd` in 3..10. If
  `oldfd == newfd` it returns `newfd` unchanged (preserving close-on-spawn and
  without changing the refcount). Otherwise it closes any existing target
  descriptor first (releasing its description), retains the source description
  and installs it at the target slot with `cloexec = false`. An invalid source
  leaves the target untouched.
- **`fcntl`** validates the descriptor and dispatches:
  - `F_GETFD` returns `FD_CLOEXEC` (1) if the per-descriptor close-on-spawn bit
    is set, otherwise 0.
  - `F_SETFD` accepts only argument 0 or `FD_CLOEXEC` (other bits return
    `-1`), sets or clears the per-descriptor flag and returns 0.
  - `F_GETFL` returns the shared access mode bits masked with `O_APPEND` from
    the description flags.
  - Any other command returns `-1`. Invalid descriptors, commands and flag
    bits increment `INVALID_CALLS`; valid calls increment `FCNTL_CALLS`.
- **Per-descriptor vs shared state:** the close-on-spawn bit lives in `OpenFd`
  and is not copied by `dup`/`dup2` or inherited by a child. Access mode,
  `O_APPEND`, the file kind/handle and the offset live in `FileDescription`
  and are shared by every descriptor referencing it.

### 2.3 Inheritance across `spawn` and release on task exit

- `task::spawn_user` initializes the child slot and then, with interrupts
  still disabled and before the timer can observe the child, calls
  `crate::user::inherit_open_files(parent, index, parent_pid, pid)` when the
  supplied `parent_pid` is non-zero and matches the current parent task.
  Kernel-context spawns pass `parent_pid = 0`, so they inherit nothing.
- `inherit_open_files` clears all eight child entries, then iterates the
  parent's eight entries. For each live entry owned by `parent_pid`:
  - if `cloexec` is set, the entry is skipped and `CLOEXEC_SKIPPED` is
    incremented;
  - otherwise the description is retained and copied to the child at the same
    fd number with `cloexec = false`; each copied entry increments the local
    inherited count and `INHERITED_FDS` at the end.
  The child therefore sees the same descriptor numbers, the same description
  (shared offset, flags and tmpfs retain) and no copied close-on-spawn bit.
- `task::finish_slot` calls `user::release_task_open_files(index)` after
  marking the task `Finished`. It clears every entry owned by the task and
  releases each description exactly once. A tmpfs inode that was unlinked
  while a parent descriptor was open remains alive if a child inherited the
  descriptor; it is freed when the child's descriptor is closed or the child
  exits.

### 2.4 Ring-3 probe, helper and self-test check 21

- **`kernel/user/src/runtime.rs`** adds syscall constants `SYS_DUP`,
  `SYS_DUP2`, `SYS_FCNTL`, `F_GETFD`, `F_SETFD`, `F_GETFL`, `FD_CLOEXEC` and
  wrappers `dup(fd)`, `dup2(oldfd, newfd)`, `fcntl(fd, command, argument)` and
  `set_cloexec(fd, enabled)`.
- **`kernel/user/src/cat.rs`** adds `check_descriptors()`, selected by
  `/bin/nano-cat fds` (exit status 9). It verifies:
  1. `dup` shares one description and one tmpfs retain (`stat.open_refs == 1`
     for two descriptors), and seeks/reads/writes through either descriptor
     move the common offset (`abcdeXY` content check).
  2. `fcntl(F_GETFL)` reports `O_RDWR`; `F_SETFD`/`F_GETFD` toggle
     `FD_CLOEXEC` on the original without affecting the duplicate; a fresh
     `dup` starts with the flag clear.
  3. `dup2` replaces the target descriptor, drops the target's old description
     retain to zero, shares the source description (readable at the shared
     offset); `dup2(fd, fd)` preserves close-on-spawn; invalid source, fd 2
     and fd 11 targets are rejected while the target remains usable.
  4. All eight descriptors 3..10 fill the table; a ninth open and `dup` fail;
     closing fd 10 lets `dup` reuse fd 10.
  5. An initrd descriptor (`/etc/motd`) can be duplicated and remains readable
     at the shared offset after the original is closed.
  6. Spawned `/bin/nano-helper inherit shared FD` moves the shared offset in
     the child and the parent observes the resulting `abcdXY` content.
  7. In `inherit unlinked`, the parent unlinks `/tmp/fd-unlinked` and closes
     its own descriptor after spawning; the child still reads `ghost` and
     writes `alive` through the inherited descriptor.
  8. In `inherit cloexec`, the child reads the inherited sibling descriptor
     and gets `-1` from `fcntl`/`read` on the close-on-spawn descriptor; the
     parent's flag remains set.
  9. The probe creates `/tmp` only if it did not already exist and removes it
     again if it created it, leaving the overlay empty.
- **`kernel/user/src/helper.rs`** adds the `inherit shared|unlinked|cloexec`
  child modes, each exiting with status 3 on success and 4 on failure. The
  existing `unlinked` task-exit probe is unchanged.
- **`kernel/core/src/selftest.rs`** runs `run_descriptor_selftest()` after
  `run_store_selftest()` and uses `/21` check numbering. Check 21 spawns
  `/bin/nano-cat fds`, joins with a 2000-tick bound, verifies exit status 9
  and reaping, and checks the deltas: `dup == 5`, `dup2 == 2`, `fcntl == 16`,
  `inherited == 3`, `cloexec_skipped == 1`, zero active fds and descriptions,
  peak >= 8, and an empty valid tmpfs.
- `kernel/core/src/shell.rs` prints `PHASE18 SELFTEST PASS/FAIL` and updates
  the `help` text for `selftest` and `user`.
- Version strings were updated to `0.18.0` in `Cargo.toml`, `Cargo.lock`,
  `kernel/core/src/lib.rs`, `ramfs.rs`, `user.rs`, `framebuffer.rs`,
  `boot.rs`, both kernel entry points and the user/helper environment
  (`VERSION=0.18.0`). `boot.rs` prints
  `Phase 18 - shared open-file descriptions, dup/dup2/fcntl and descriptor inheritance`.

### 2.5 Acceptance harness and repository documentation

- `scripts/test.ps1` is now the Phase 18 acceptance harness. It checks the
  `Nano OS 0.18.0` banner, the Phase 18 banner line, `/21` numbering,
  `PHASE18 SELFTEST PASS`, the exact check 20 and check 21 lines,
  `[cat] fds: ...`, the `User fds` line, updated `User tmpfs`/`User meta`
  counters and the updated `help` text. It still exercises the same 12 QEMU
  cases: the three main disk configurations, the no-disk selftest, keyboard
  and mouse cases, and the Legacy reboot-persistence and Modern UEFI
  corruption/recovery cases.
- `README.md` and this report document the new model, syscalls, probe,
  measured sizes/hashes/logs and limitations. Source doc comments in
  `user.rs` and the syscall table include syscalls 40-42 and fds 3..10.

## 3. Measured results

Artifacts from the verified Phase 18 release build (`scripts/build.ps1`):

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 991,232 bytes (484 image sectors) |
| `dist/NanoOS-Modern.iso` | 9,402,368 bytes (4,591 image sectors) |
| `nano-kernel-legacy` (i686 ELF) | 249,472 bytes |
| `nano-kernel-modern` (x86-64 ELF) | 271,088 bytes |
| `nano-user` (i686 ELF) | 19,168 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 49,504 bytes |
| `nano-user` (x86-64 ELF) | 15,264 bytes |
| `nano-helper` (x86-64 ELF) | 12,728 bytes |
| `nano-cat` (x86-64 ELF) | 49,712 bytes |
| `dist/phase18-build.log` | 7,850 bytes |
| `dist/phase18-unit.log` | 899 bytes |
| `dist/phase18-acceptance.log` | 17,128 bytes |
| `dist/phase18-serial-legacy-bios.txt` | 18,034 bytes |
| `dist/phase18-serial-modern-bios.txt` | 21,504 bytes |
| `dist/phase18-serial-modern-uefi.txt` | 23,549 bytes |

Image hashes:

```text
NanoOS-Legacy.iso  SHA-256 4ADC535B425286DF6CA98065C83E6C26CFAE7ADA22C6A3713F16179D6689724B
NanoOS-Modern.iso  SHA-256 39F05E0D1254F97F7F55EAD542400ADD0F62FBE6D3A521C09F7AE9C3B04EFA4C
```

The embedded initrd totals **81,253 bytes on Legacy** (19,168 + 12,520 +
49,504 + 54 + 7) and **77,765 bytes on Modern** (15,264 + 12,728 + 49,712 +
54 + 7).

Comparison with Phase 17:

| Metric | Phase 17 | Phase 18 | Difference |
| --- | --- | --- | --- |
| Legacy ISO | 978,944 B | 991,232 B | +12,288 B |
| Modern ISO | 9,385,984 B | 9,402,368 B | +16,384 B |
| Legacy kernel | 237,184 B | 249,472 B | +12,288 B |
| Modern kernel | 254,704 B | 271,088 B | +16,384 B |
| i686 `nano-user` | 19,168 B | 19,168 B | 0 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 43,088 B | 49,504 B | +6,416 B |
| x86-64 `nano-user` | 15,264 B | 15,264 B | 0 B |
| x86-64 `nano-helper` | 12,728 B | 12,728 B | 0 B |
| x86-64 `nano-cat` | 39,200 B | 49,712 B | +10,512 B |
| Embedded initrd (Legacy) | 74,837 B | 81,253 B | +6,416 B |
| Embedded initrd (Modern) | 67,253 B | 77,765 B | +10,512 B |
| Legacy BIOS serial log | 17,542 B | 18,034 B | +492 B |
| Modern BIOS serial log | 21,012 B | 21,504 B | +492 B |
| Modern UEFI serial log | 23,056 B | 23,549 B | +493 B |

The kernel growth carries the shared description table and reference counting,
`dup`/`dup2`/`fcntl`, spawn/task-exit hooks, check 21 and the extra
diagnostics; `nano-cat` grew for `check_descriptors` and the new wrappers/helper
modes; `nano-user` and `nano-helper` sizes did not change.

Additional measured results from the fresh Phase 18 logs:

- **Build and unit tests:** release build succeeded; only the known `core`
  future-incompatibility warning appeared. `cargo test -p nano-image-builder
  --release` passed **9/9** (`0 failed`).
- **Acceptance:** `scripts/test.ps1 -SkipBuild` passed **12/12** QEMU cases
  with exit code 33, ending with `=== All Phase 18 tests passed ===`, and
  printed `PASS: primary superblock at LBA 0 was repaired to match backup LBA 1.`
- **All three main disk configurations** (Legacy BIOS, Modern BIOS, Modern
  UEFI) reported **21/21** checks `PASS` and `PHASE18 SELFTEST PASS`. The
  identical new check line was:

  ```text
  [21/21] shared descriptors  : PASS (ring-3 probe exit 9, fds 3..10, 5 dup, 2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)
  ```

  The probe line was
  `[cat] fds: shared descriptions, dup/dup2/fcntl, spawn inheritance, cloexec, 8-fd limit ok`.
  Check 20 retained the same store measurements under `/21` numbering:
  `[20/21] persistent store     : PASS (CRC32 0xcbf43926, ATA 4096 sectors,
  slots 8, snapshots 63/106 B, verify ok, restore a/b ok, corrupt payload
  rejected, backup recovered, ring-3 probe exit 7, save 6 load 4 verify 5
  delete 4 status 2, format denied, store 4 save/4 load, tmpfs empty)`.
- **No-disk acceptance case:** the Legacy BIOS no-disk run reported the safe
  `Disk : none detected on the primary IDE channel` /
  `Store : unavailable; tmpfs snapshots remain in-memory only` lines,
  `[20/21] persistent store     : PASS (CRC32 0xcbf43926, no ATA disk: kernel ops skipped, ring-3 probe exit 7, save 2 load 1 verify 1 delete 1 status 1, format denied, tmpfs empty)`,
  the same check 21 line, `PHASE18 SELFTEST PASS`,
  `Snapshot    : none (0 bytes), 3 saved, 6 restored, 3 discarded`,
  `User store  : no ATA disk (0), 0/8 slots, 2 save, 1 load, 1 verify, 1 delete, 1 status, 1 format denied (syscalls 34-39)`
  and `User fds : 0 open fds, 0 active shared descriptions (peak 8 of 64),
  5 dup, 2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped; fds 3..10`.
- **Reboot persistence (Legacy BIOS, one 2 MiB image):** boot 1 formatted,
  wrote `/persist` (`phase18`, 7 bytes), saved `keep1` at 62 bytes (slot 0,
  CRC32 `0xfe78dab4`, generation 2) and verified it; boot 2 reported
  `Store : formatted, generation 2, 1/8 named snapshots, 62 B stored`, verified
  and loaded `keep1` (`62 bytes, CRC32 0xfe78dab4`), read back
  `tmpfs /persist (7 bytes): phase18`, saw `Total: 1 entries (0 dirs, 1 files,
  0 unlinked-open), 7 bytes; heap 1 nodes, 7 B capacity`,
  `Snapshot : none (0 bytes), 0 saved, 1 restored, 0 discarded`, then deleted
  `keep1` to `(no snapshots)` and generation 3.
- **Corruption and recovery (Modern UEFI, one 2 MiB image across three boots):**
  boot 1 saved `keep1` (62 B, CRC32 `0x235ccbbd`, slot 0) and `keep2` (57 B,
  CRC32 `0x4aeafe71`, slot 1), ending at `Total: 2 of 8 slots used, 119 B;
  generation 3`. After flipping payload byte 20 of slot 0, boot 2 reported
  `Store : formatted, generation 3, 2/8 named snapshots, 119 B stored`, failed
  `store verify keep1` and `store load keep1` with
  `integrity check failed (CRC32 or snapshot structure)`, verified `keep2`,
  left tmpfs empty and deleted `keep1` (1 slot, 57 B, generation 4). After
  zeroing LBA 0, boot 3 reported `recovered from backup superblock`,
  `1 backup recoveries`, verified and deleted `keep2` (generation 5, 0 slots),
  and the harness confirmed LBA 0 matched LBA 1 byte-for-byte with magic
  `N17STORE`.
- **`ramfs` and `tmpfs`:** `ramfs` reported `Total: 5 files, 3 executables,
  81253 bytes` (Legacy) and `77765 bytes` (Modern). `tmpfs` reported
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity`, `Peaks : 13 nodes, 65600 B capacity; 56 data growths` and
  `Snapshot : none (0 bytes), 3 saved, 10 restored, 3 discarded` on all three
  main configurations; `mounts` reported 3 entries and `Total: 3 mount(s),
  8 slot(s)`.
- **`user` counters (identical on all three main configurations):**
  `User tmpfs : 0 live nodes (0 dirs, 0 files, 0 unlinked-open, 0 B stored,
  0 B capacity, 64 KiB cap), 46 create, 25 mkdir, 25 rmdir, 8 rename,
  3 truncate, 65 file writes (236 bytes), 62 seek, 43 unlink`;
  `User meta : 40 stat, 22 chmod, 0 chown, 6 utimens`;
  `User mounts : 3 active policy entries, 0 mount changes, 10 mount_get`;
  `User snap : none (0 B), 2 save, 4 restore, 2 discard`;
  `User store : formatted (9), 0/8 slots, 6 save, 4 load, 5 verify, 4 delete,
  2 status, 1 format denied (syscalls 34-39)`;
  `User fds : 0 open fds, 0 active shared descriptions (peak 8 of 64), 5 dup,
  2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped; fds 3..10` and
  `User initrd : 5 files (3 executables), 91 open, 67 read (522 bytes), 95 close, 71 brk (last 0x20100000, 28 heap pages mapped, 28 released)`.
  `User ELF` reported `19168 + 12520 + 49504` bytes on Legacy and
  `15264 + 12728 + 49712` bytes on Modern. `User ABI`/`User launch` values
  vary slightly between boots and editions (for example 127 writes on Legacy
  versus 128 on Modern, and differing PIDs/clock values).
- RTC timestamps, COM1 IRQ counts and boot addresses vary between boots; the
  deterministic assertions are those in `scripts/test.ps1` and the canonical
  serial logs under `dist/phase18-serial-*.txt`.

## 4. Known limitations

- **Descriptor model scope:** each task has a fixed eight-descriptor table
  (fds 3..10) and the system has a fixed 64-description table; there is no
  dynamic expansion, descriptor passing over IPC, `dup3`, `close_range`, or
  `F_DUPFD`. `fcntl` supports only `F_GETFD`, `F_SETFD` (`FD_CLOEXEC`) and
  `F_GETFL`; there is no `F_SETFL`, file locking, `F_SETFD` bits other than
  `FD_CLOEXEC`, or open-time `O_CLOEXEC` flag. Offsets are 32-bit.
- **Process model limits:** no `fork`/`exec` (inheritance happens only across
  `spawn`/`spawn_path`/`spawnv`), no pipes, sockets, signals, job control,
  shared memory, threads, `setuid`/`setgid`, mutable environments or more than
  eight task slots. A kernel-context spawn (`parent_pid = 0`) intentionally
  inherits no descriptors.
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
| Build | `powershell -ExecutionPolicy Bypass -File scripts/build.ps1` | PASS, both ISOs produced; `dist/phase18-build.log` |
| Unit tests | `cargo test -p nano-image-builder --release` | PASS 9/9; `dist/phase18-unit.log` |
| Acceptance | `powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` | PASS 12/12 cases; `dist/phase18-acceptance.log` |
| Canonical serials | QEMU with 2 MiB `-DiskPath` on Legacy BIOS, Modern BIOS, Modern UEFI | `PHASE18 SELFTEST PASS` with 21/21 checks; `dist/phase18-serial-*.txt` |

Phase 18 is closed with both independent editions and ISO images verified,
documentation updated, and no git commits performed.
