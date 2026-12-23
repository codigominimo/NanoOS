# Nano OS - Phase 16 report

## 1. Objective

Phase 16 adds a mount/policy layer and per-node metadata over the Phase 15
heap-backed tmpfs, while keeping the embedded initrd ramfs as the immutable
read-only lower layer. The required scope was:

- A user-visible mount table and policy above the immutable initrd lower layer
  with default mounts for `/`, `/tmp` and `/bin` and least-privilege flags
  (`MNT_RDONLY`, `MNT_NOEXEC`).
- Per-node metadata: kind, origin source, mode, uid, gid, size, creation /
  modification / access timestamps and open-reference count.
- Ownership and permission enforcement for ring-3 tasks (uid/gid 1000) versus
  kernel context (root uid 0), including root-only `chown` and mount changes.
- Wider tmpfs limits: path <= 256 bytes, component <= 64 bytes, file <= 64 KiB,
  mode mask `0777`, ids <= 65534.
- Syscalls 25-33: `stat`, `chmod`, `chown`, `utimens`, `mount`, `mount_get`,
  `snapshot_save`, `snapshot_restore`, `snapshot_discard`.
- An in-memory tmpfs snapshot/restore/discard path on the kernel heap.
- Updated shell diagnostics (`tmpfs` extensions, `mounts`/`mount`, `snapshot`),
  ring-3 probes, acceptance script and the 19-check self-test, versioned
  `0.16.0`.
- Verified builds and tests for Legacy BIOS, Modern BIOS and Modern UEFI.

The two independent editions and images remain unchanged in structure:

| Image | Architecture | Firmware | Boot protocol |
| --- | --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 / x86 (32-bit) | BIOS | Multiboot2 (Limine) |
| `NanoOS-Modern.iso` | x86-64 (64-bit) | BIOS **and** UEFI x64 | Limine protocol (base revision 6) |

The implementation remains `no_std`/`no_main` Rust for all kernel and ring-3
code. Assembly is still limited to entry, context, interrupt, CPU and other
low-level initialization paths. There is no Linux, libc, Python, WebAssembly or
extra build dependency.

Status: **complete and verified**. The fresh build succeeded; the
image-builder unit tests passed 9/9; all six QEMU acceptance cases passed; and
the 19-check self-test reported `PHASE16 SELFTEST PASS` on Legacy BIOS, Modern
BIOS and Modern UEFI.

## 2. What was implemented

### 2.1 Metadata model and limits

`kernel/core/src/tmpfs.rs` keeps the Phase 15 dynamic tree and extends each
`Node` with metadata:

- `mode` (masked with `MODE_MASK = 0o777`), `uid`, `gid`, `created`,
  `modified`, `accessed`, `kind` (file/dir), and the origin source
  (`SOURCE_INITRD = 1` for initrd entries, `SOURCE_TMPFS = 2` for tmpfs nodes).
- The implicit root reports owner `1000:1000` and mode `0755`. New tmpfs nodes
  inherit owner uid/gid and default file/directory modes from the matching
  mount policy entry.
- Initrd entries report fixed metadata: owner `0:0`, mode `0444` for
  `/etc/motd`, `0555` for executable initrd files and `0555` for initrd
  directories, and immutable zero created/modified/accessed timestamps.
- Limits were widened to `MAX_PATH = 256` bytes, `MAX_NAME = 64` bytes,
  `MAX_FILE_BYTES = 65536` bytes (unchanged from Phase 15), mode mask `0777`
  and `MAX_ID = 65534`. Canonical path rules remain: absolute, case-sensitive,
  no NUL, no empty components, no `.`/`..`, no trailing slash.
- `StatInfo` exposes a 32-byte record: `kind` u8 @0, `source` u8 @1, `mode`
  u16 @2, `uid` u16 @4, `gid` u16 @6, `size` u64 @8..16, `created` u32 @16,
  `modified` u32 @20, `accessed` u32 @24, `open_refs` u32 @28.
- Timestamps use RTC seconds via `crate::rtc::correlated_seconds()` when
  available (and non-zero), otherwise 0. Reads update `accessed` through
  `touch_access`; `utimens` sets both `accessed` and `modified` and leaves
  `created` unchanged.

### 2.2 Mount policy table

`tmpfs.rs` keeps a table of up to `MOUNT_MAX = 8` policy entries
(`MountEntry`: filesystem type, flags, uid, gid, file mode, directory mode and
canonical path). Lookup picks the entry whose path is the longest
component-boundary prefix of the target path (so `/tmp` matches `/tmp` and
`/tmp/...`, not `/tmpx`).

Filesystem type and flag constants:

- `FSTYPE_INITRD = 1`, `FSTYPE_OVERLAY = 2`, `FSTYPE_TMPFS = 3`.
- `MNT_RDONLY = 1`, `MNT_NOEXEC = 2`.

Default entries installed at boot and by `mount_reset_defaults()`:

| Path | Type | Flags | Owner | File mode | Dir mode |
| --- | --- | --- | --- | --- | --- |
| `/` | overlay | rw,exec | 1000:1000 | 0644 | 0755 |
| `/tmp` | tmpfs | rw,noexec | 1000:1000 | 0666 | 0777 |
| `/bin` | initrd | ro,exec | 0000:0000 | 0555 | 0755 |

`mount_apply` validates the packed 272-byte block (operation 0 removes an
entry, operation 1/2/3 adds or updates a policy entry with type/flags/uid/gid/
modes/path), rejecting invalid paths, invalid flags/types/ids/modes and
duplicate or full-table conditions. `mount_get` returns a table record;
`mount_count` reports the active entries. Mount changes are root-only in the
syscall layer.

The `/bin` entry is armed with `MNT_RDONLY | MNT_NOEXEC` by the check 18 kernel
harness for the ring-3 policy probe; the harness then restores the default
three entries with `mount_reset_defaults()` and requires them to be back. The
plain default `/bin` is `ro,exec` so initrd executables can still spawn when
`selftest` is not running.

### 2.3 Ownership, modes and permission enforcement

- `user::current_uid()` returns 1000 for ring-3 tasks and 0 for kernel context
  (shell/self-test); `current_gid()` returns the same value.
- `mode_allows` checks owner/group/other read/write/execute bits; root (uid 0)
  bypasses checks.
- Opening for read, write or read/write and `O_TRUNC` require the matching file
  permission bits and a writable mount (`MNT_RDONLY` rejects mutations).
  Directory traversal and creation/mkdir/unlink/rmdir/rename require parent
  `write|exec` where applicable.
- `chown` and mount-table changes are root-only. On tmpfs nodes, root or the
  owning uid can `chmod`/`utimens`; initrd nodes reject those calls. `chmod`
  validates the mode against `0777`; `utimens` rejects zero seconds.
- `MNT_NOEXEC` blocks executable launch for paths under the mount: `spawn`,
  `spawn_path` and `spawnv` return -1 for an initrd executable under a noexec
  mount. Tmpfs files remain data-only and are never executed; the initrd lower
  layer remains immutable and cannot be hidden or modified by tmpfs entries.
- Open-unlinked nodes keep their write access (they no longer have a path) and
  remain subject to the Phase 15 lifetime rules (`open_refs` and last-close/
  task-exit cleanup).

### 2.4 Syscall ABI additions and snapshot support

Syscalls 1-24 keep their Phase 15 ABI and semantics. Phase 16 adds:

| # | Name | Arguments | Result |
| --- | --- | --- | --- |
| 25 | `stat` | path pointer, length, 32-byte out pointer | 0 or -1 |
| 26 | `chmod` | path pointer, length, mode | 0 or -1 |
| 27 | `chown` | path pointer, length, `uid << 16 \| gid` | 0 or -1 |
| 28 | `utimens` | path pointer, length, seconds | 0 or -1 |
| 29 | `mount` | 272-byte policy block pointer, length, 0 | 0 or -1 |
| 30 | `mount_get` | index, 272-byte out pointer, 0 | 0 or -1 |
| 31 | `snapshot_save` | - | serialized bytes or -1 |
| 32 | `snapshot_restore` | - | 0 or -1 |
| 33 | `snapshot_discard` | - | 0 or -1 |

Implementation details:

- `stat` validates the path and writes the 32-byte `StatInfo` record, reporting
  `open_refs` live.
- `chown` packs uid and gid as `uid << 16 | gid` and only succeeds in kernel
  (root) context; both ids must be <= 65534.
- `mount` uses the 272-byte block layout: operation/type u8 @0, flags u8 @1,
  uid u16 @2, gid u16 @4, file mode u16 @6, dir mode u16 @8, path length u16
  @10, reserved bytes @12..16 and path bytes @16.. up to 256 bytes.
  `mount_get` writes the same 272-byte layout with the stored type at @0,
  flags at @1, uid u16 @2, gid u16 @4, file mode u16 @6, dir mode u16 @8,
  path length u16 @10 and path bytes @16.. .
- The kernel syscall layer counts accepted metadata, mount and snapshot calls
  (`stat_calls`, `chmod_calls`, `chown_calls`, `utimens_calls`, `mount_calls`,
  `mount_get_calls`, snapshot save/restore/discard counters) and rejected calls;
  ring-3 attempts that require root are rejected before success counters
  increment.

Snapshots are implemented in `tmpfs.rs`:

- `SNAPSHOT_MAX_BYTES = 160 * 1024`, header 16 bytes (`N16SNAP1` magic, node
  count, total byte length), per-node record 32 bytes of metadata plus name and
  file data. The serialized image is allocated on the kernel heap.
- `snapshot_save` validates the live tree, computes the serialized size,
  rejects an empty/invalid tree or an image larger than the cap, and returns
  the serialized length (the syscall returns that length or -1).
- `snapshot_restore` rejects missing or invalid snapshots and rejects while any
  tmpfs node has open references (`open_refs != 0`). It preserves the snapshot
  buffer on failure, replaces the live tree on success (restoring contents,
  metadata and timestamps, removing nodes created after the save) and keeps
  the saved snapshot reusable until discarded.
- `snapshot_discard` frees the snapshot buffer and resets saved state; a second
  discard returns -1. Snapshots are volatile kernel memory only.

### 2.5 Diagnostics, ring-3 probes and self-tests

- `tmpfs::print_status` keeps the Phase 15 table/peak totals and adds:
  - `Limits      : path <= 256 B, component <= 64 B, file <= 65536 B, mode mask
    0777, ids <= 65534`
  - `Mounts      : 3 active policy entries, longest-prefix matching (run
    'mounts')`
  - `Snapshot    : none (0 bytes), 3 saved, 6 restored, 3 discarded`
- `tmpfs::print_mounts` prints the policy table for the `mounts`/`mount` shell
  commands, and the shell `snapshot [status|save|restore|discard]` command
  reports or controls the in-memory snapshot.
- `tmpfs::validate()` was extended to verify the default mount table and
  longest-prefix matching, custom mount apply/reset, metadata and timestamps,
  permission/root-only behavior, read-only/noexec policy enforcement, expanded
  64-byte component and 256-byte path limits, snapshot save/restore/discard,
  and cleanup to an empty overlay with matching kernel-heap usage.
  `tmpfs::run_kernel_selftest()` runs those root-side checks before the ring-3
  probe inside check 18.
- Check 18 (`user.rs::run_tmpfs_selftest`) now:
  1. runs the kernel tmpfs selftest,
  2. creates the root-owned fixture `/root-owned` (content `root!`, owner
     `0:0`, mode `0644`),
  3. arms `/bin` with `MNT_RDONLY | MNT_NOEXEC` for the ring-3 probe,
  4. spawns `/bin/nano-cat` in tmpfs validation mode (`check_tmpfs` followed by
     `check_policy`) and validates the expanded counters,
  5. always restores the default mount table and requires three entries, even
     on spawn failure,
  6. runs `/bin/nano-helper unlinked` (exit 8) and requires `open_refs == 0`,
     no unlinked-open nodes, empty overlay, no snapshot stored, heap release
     and reaped tasks.
- The ring-3 `check_policy()` probe (`kernel/user/src/cat.rs`) validates
  immutable initrd metadata and zero timestamps; default mount entries via
  `mount_get`, out-of-range index and root-only `mount` rejection; `noexec`
  rejection on `spawn_path`, `spawn` and `spawnv` while `/bin` remains
  readable and read-only; the `/root-owned` fixture (read allowed, write/O_RDWR
  denied, foreign `chmod`/`utimens`/`chown` denied, `stat` open refs 1 then 0);
  creation modes/owner under `/tmp` (`0777` dirs, `0666` files, `1000:1000`);
  `utimens` and `chmod` behavior including `0000`, `0400`, `0500` and `0600`
  denial paths; expanded limits (64-byte component, over-128-byte paths,
  boundary 64/128/192/256 paths, 65-byte component rejected, 257-byte path
  rejected); and snapshot save, restore blocked by an open descriptor, restore
  after close, second restore reuse, discard and post-discard rejection.
  It prints:

  ```text
  [cat] policy: metadata, mounts, permissions, 64/256 limits, snapshot ok
  ```

- The self-test driver still reports 19 checks. The shell prints
  `PHASE16 SELFTEST PASS` when the driver returns success and
  `PHASE16 SELFTEST FAIL` otherwise.

### 2.6 Version, shell, scripts and documentation

- Workspace/package version is `0.16.0` (`Cargo.toml`, `Cargo.lock`).
- Boot banner reports `Nano OS 0.16.0` and
  `Phase 16 - mounts, policy and metadata over the heap-backed tmpfs`.
- The embedded `/etc/version` reports `0.16.0`; `/etc/motd` reports
  `Nano OS 0.16.0 initrd (ramfs): 5 files, 3 executables`, matching the fresh
  initrd totals of 69,557 bytes on Legacy and 66,061 bytes on Modern.
- Shell help text adds `mounts`/`mount` and `snapshot`, updates `tmpfs` and
  `selftest` descriptions, and retains the existing commands.
- `scripts/test.ps1` is updated for Phase 16: expects `Nano OS 0.16.0`, the
  Phase 16 banner, `PHASE16 SELFTEST PASS`, checks 17-19 with the new counts,
  the `[cat] policy` line, the extended `tmpfs`/`mounts`/`snapshot` reports,
  the `User meta`/`User mounts`/`User snap` lines, and the updated help text.
- `README.md` was rewritten for Phase 16 and `docs/phase16-report.md` was
  added.

## 3. Files touched

The Phase 16 work is concentrated in these files:

| File | Role |
| --- | --- |
| `kernel/core/src/tmpfs.rs` | Node metadata, mount policy table, permission helpers, timestamps, snapshot save/restore/discard, extended validation and status/mount output |
| `kernel/core/src/user.rs` | Syscalls 25-33, identity helpers, metadata/mount/snapshot counters and handlers, fixture/noexec setup and mount reset in check 18, expanded check 18 expectations and `User meta/mounts/snap` status |
| `kernel/core/src/shell.rs` | `mounts`/`mount` and `snapshot` commands, help text, `PHASE16 SELFTEST` strings |
| `kernel/core/src/ramfs.rs` | Updated embedded `/etc/motd` and `/etc/version` text |
| `kernel/core/src/lib.rs`, `boot.rs`, `framebuffer.rs`, `selftest.rs` | Version/Phase 16 banner text |
| `kernel/legacy/src/main.rs`, `kernel/modern/src/main.rs` | Version/Phase 16 references |
| `kernel/user/src/runtime.rs` | Syscall constants 25-33, `PATH_LIMIT = 256`, metadata/mount/snapshot wrappers and constants |
| `kernel/user/src/cat.rs` | Ring-3 `check_policy` metadata/mount/permission/limit/snapshot probe and version strings |
| `kernel/user/src/helper.rs` | Version string (retains `unlinked` exit-8 probe) |
| `Cargo.toml`, `Cargo.lock` | Version `0.16.0` |
| `scripts/test.ps1` | Phase 16 acceptance expectations and new shell commands |
| `README.md` | Phase 16 rewrite |
| `docs/phase16-report.md` | This report |

## 4. Verification

### 4.1 Build and unit tests

Build command:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/build.ps1
```

The fresh build succeeded and wrote `dist/phase16-build.log` (6,624 bytes).
The log contained only the known future-incompatibility warning about the
`core` package; no build error occurred.

Artifacts produced:

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 954,368 bytes (466 sectors) |
| `dist/NanoOS-Modern.iso` | 9,365,504 bytes (4,573 sectors) |
| `nano-kernel-legacy` (i686 ELF) | 212,128 bytes |
| `nano-kernel-modern` (x86-64 ELF) | 233,672 bytes |
| `nano-user` (i686 ELF) | 19,168 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 37,808 bytes |
| `nano-user` (x86-64 ELF) | 15,264 bytes |
| `nano-helper` (x86-64 ELF) | 12,728 bytes |
| `nano-cat` (x86-64 ELF) | 38,008 bytes |

Image hashes recorded from the built ISOs:

```text
NanoOS-Legacy.iso  SHA-256 7A880970AE0F9F5DB6C0EB3BE77B63B9506F1C47CC4B64071873079DE98E7481
NanoOS-Modern.iso  SHA-256 95B19DAEAD1CA3BDDEC6672904B2BE7C8636FA7ED358C3EAF4926469E15019C8
```

Embedded initrd totals: 69,557 bytes on Legacy (19,168 + 12,520 + 37,808 +
54 + 7) and 66,061 bytes on Modern (15,264 + 12,728 + 38,008 + 54 + 7).

Unit test command and result:

```powershell
cargo test -p nano-image-builder --release
```

- 9 tests passed, 0 failed, 0 ignored (`dist/phase16-unit.log`, 801 bytes):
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

`dist/phase16-acceptance.log` (7,186 bytes) ends with
`=== All Phase 16 tests passed ===`.

| Case | Edition / firmware | Input mode | Result |
| --- | --- | --- | --- |
| 1 | Legacy / BIOS (i686, Multiboot2), 64 MiB | Serial TCP, full command sequence | PASS, QEMU exit 33 |
| 2 | Modern / BIOS (x86-64, Limine), 256 MiB | Serial TCP, full command sequence | PASS, QEMU exit 33 |
| 3 | Modern / UEFI x64 (x86-64, Limine), 256 MiB | Serial TCP, full command sequence | PASS, QEMU exit 33 |
| 4 | Legacy / BIOS, 64 MiB | PS/2 keyboard via monitor (`help`) then `exit` | PASS, QEMU exit 33 |
| 5 | Modern / BIOS, 256 MiB | PS/2 keyboard via monitor (`help`), `mouse`, `exit` | PASS, QEMU exit 33 |
| 6 | Modern / BIOS, 256 MiB | PS/2 mouse moves + left click via monitor, `mouse`, `exit` | PASS, QEMU exit 33 |

Every case reported kernel boot success and verified expected output. The full
command sequence for cases 1-3 was `selftest`, `ramfs`, `tmpfs`, `mounts`,
`snapshot`, `display`, `keyboard`, `input`, `mouse`, `clock`, `user`, `uptime`,
`tasks`, `yield`, `sleep`, `exit`. Fresh serial logs were saved as:

- `dist/phase16-serial-legacy-bios.txt` (15,523 bytes)
- `dist/phase16-serial-modern-bios.txt` (18,990 bytes)
- `dist/phase16-serial-modern-uefi.txt` (20,958 bytes)

### 4.3 Self-test results

Representative complete self-test tail from the fresh Modern BIOS run (the
three configurations agree on checks 17-19):

```text
  [12/19] user mode           : PASS (ring 3 ELF, int 0x80, exit 0, 44 writes, 47 syscalls, 15 rejected, helper+child wait 7, wait_status non-reaping ok, slept 20 ticks, clock ok, named spawn ok, files 1/2/1, heap 5 pages/5 released, orphan reaped)
  [14/19] wall clock          : PASS (2026-12-21 17:59:36 CMOS RTC, boot latch correlated, resync ok, subsecond 170 ms, 64-bit tick 217)
  [15/19] user fault handling  : PASS (ring-3 #PF vector 14, error 0x4, ip 0x20000de7, addr 0x20200000, status -15, user access, address ok, reaped)
  [16/19] user protections    : PASS (rodata write blocked, guard page 0x201fa000 blocked, NX data blocked)
  [cat] /etc/motd: Nano OS 0.16.0 initrd (ramfs): 5 files, 3 executables
  [cat] tmpfs: dirs, rename, atomic replace, open-unlinked fds, 64 KiB growth ok
  [cat] policy: metadata, mounts, permissions, 64/256 limits, snapshot ok
  [cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok; shrink/regrow ok
  [cat] allocator: first-fit, coalesce, realloc, 64-block stress ok
  [17/19] initrd ramfs        : PASS (5 files, 3 executables, lookup ok, named spawn exit 5, file open/read/close 33/24/33, heap 9 pages, reaped)
  [cat] /etc/motd: Nano OS 0.16.0 initrd (ramfs): 5 files, 3 executables
  [cat] tmpfs: dirs, rename, atomic replace, open-unlinked fds, 64 KiB growth ok
  [cat] policy: metadata, mounts, permissions, 64/256 limits, snapshot ok
  [cat] heap: grew 3 pages at 0x20100000, zeroed and pattern ok; shrink/regrow ok
  [cat] allocator: first-fit, coalesce, realloc, 64-block stress ok
  [18/19] writable tmpfs     : PASS (create 18, mkdir 12, rmdir 12, rename 4, truncate 1, writes 26/90 B, seek 27, unlink 17, stat 19, chmod 11, chown 0, utimens 3, mount 0, mount_get 5, snapshot 1/2/1, heap released 9 pages, overlay empty, exit cleanup freed, reaped)
  [cat] startup: argc=3 argv=[/bin/nano-cat, procs, alpha]
  [cat] env: OS=Nano OS VERSION=0.16.0 PATH=/bin ARCH=x86-64
  [cat] spawnv: /bin/nano-helper argc=4 status=3 reaped
  [19/19] process runtime    : PASS (argv/env stack, spawnv 1, last argc 4, allocator brk 15, 5 pages mapped/5 released, 6 rejected, reaped)
PHASE16 SELFTEST PASS
```

Differences observed in the fresh Legacy and Modern UEFI logs:

- Legacy check 1 is `PIC/PIT timer : PASS (5 ticks observed)`; check 4 is
  `PASS (PAE, 4 GiB identity, 2 MiB pages)`; check 10 is `display console :
  PASS (VGA text 80x25, cell ok)`; check 12 reported `45 syscalls`; check 14
  reported `2026-12-21 17:59:29`, `subsecond 430 ms`, tick `143`; check 15
  reported error `0x5` and ip `0x20001301`; check 16 reported `NX data not
  advertised (skipped)`.
- Modern UEFI check 12 reported `47 syscalls`; check 14 reported `2026-12-21
  17:59:49`, `subsecond 70 ms`, tick `207`.
- Checks 17-19 were identical on all three configurations, as were the
  `[cat]` probe lines and `PHASE16 SELFTEST PASS`.

### 4.4 Feature evidence for Phase 16

- **Extended check 18 counters:** on all three configurations the exact line
  was
  `PASS (create 18, mkdir 12, rmdir 12, rename 4, truncate 1, writes 26/90 B,
  seek 27, unlink 17, stat 19, chmod 11, chown 0, utimens 3, mount 0, mount_get
  5, snapshot 1/2/1, heap released 9 pages, overlay empty, exit cleanup freed,
  reaped)`.
  The `[cat] policy: metadata, mounts, permissions, 64/256 limits, snapshot ok`
  line appeared on all three. `chown` and `mount` success counts are 0 because
  the ring-3 probe's attempts are denied by the root-only checks and counted as
  rejected; `mount_get` is 5 successful calls across the ring-3 policy checks
  (an additional out-of-range `mount_get` is counted as rejected) and snapshot
  counters are 1 save / 2 restores / 1 discard on the ring-3 side.
- **Kernel-side selftest:** check 18 ran `tmpfs::run_kernel_selftest()` before
  the ring-3 probe. Its root-side checks are not reflected in the syscall
  counters; it leaves the overlay empty and the default mount table restored
  before the ring-3 launch.
- **Mount table reporting:** the `mounts` command printed the three defaults
  (`/` overlay `rw,exec` `1000:1000` `0644` `0755`; `/tmp` tmpfs `rw,noexec`
  `1000:1000` `0666` `0777`; `/bin` initrd `ro,exec` `0000:0000` `0555` `0755`)
  and `Total: 3 mount(s), 8 slot(s); new nodes inherit owner/mode from the
  matching policy` on all three configurations after the self-test restored
  defaults.
- **Tmpfs command reporting:** the `tmpfs` command after the self-test printed
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity`, `Limits : path <= 256 B, component <= 64 B, file <= 65536 B,
  mode mask 0777, ids <= 65534`, `Mounts : 3 active policy entries,
  longest-prefix matching (run 'mounts')` and `Snapshot : none (0 bytes), 3
  saved, 6 restored, 3 discarded` on all three.
- **Snapshot reporting:** the `snapshot` command printed `Snapshot : none (0
  bytes), 3 saved, 6 restored, 3 discarded; in-memory only` on all three. The
  counts reflect check 18's kernel snapshot checks plus the two ring-3
  snapshot cycles.
- **Cumulative user counters:** the `user` command reported on all three:
  `User tmpfs : 0 live nodes (0 dirs, 0 files, 0 unlinked-open, 0 B stored, 0 B
  capacity, 64 KiB cap), 37 create, 24 mkdir, 24 rmdir, 8 rename, 2 truncate,
  53 file writes (186 bytes), 54 seek, 34 unlink`;
  `User meta : 34 stat, 22 chmod, 0 chown, 6 utimens; paths <= 256 B,
  components <= 64 B, owner/mode from mount policy`;
  `User mounts : 3 active policy entries, 0 mount changes, 10 mount_get;
  longest-prefix match, ro/noexec enforced`;
  `User snap : none (0 B), 2 save, 4 restore, 2 discard; in-memory only`.
- **Initrd immutability and ramfs catalog:** check 17 passed with `file
  open/read/close 33/24/33` and `heap 9 pages` on all three. The `ramfs`
  command printed 5 files, 3 executables and:
  - Legacy: `Total: 5 files, 3 executables, 69557 bytes; immutable, no
    directories or allocation`
  - Modern: `Total: 5 files, 3 executables, 66061 bytes; immutable, no
    directories or allocation`
- **Startup vectors, spawnv and allocator preserved:** check 19 passed on all
  three with `argv/env stack, spawnv 1, last argc 4, allocator brk 15, 5 pages
  mapped/5 released, 6 rejected, reaped`. The probe printed `[cat] startup:
  argc=3 argv=[/bin/nano-cat, procs, alpha]`, `[cat] env: OS=Nano OS
  VERSION=0.16.0 PATH=/bin ARCH=x86-64` (Legacy `ARCH=i686`), `[helper] argv:
  argc=4 /bin/nano-helper run one two`, the matching `[helper] env:` line and
  `[cat] spawnv: /bin/nano-helper argc=4 status=3 reaped`.
- **Other regression checks:** checks 1-16 all passed on all three
  configurations, including user fault handling, protections, wall clock,
  mouse input, keyboard/GUI display tests and wait queues. The acceptance
  keyboard and mouse cases also passed their expected output checks, including
  the new `mounts`/`snapshot` help lines.

### 4.5 Measured consumption and counters

#### Artifact sizes

| Artifact | Phase 15 (historical) | Phase 16 | Difference |
| --- | --- | --- | --- |
| `NanoOS-Legacy.iso` | 915,456 B | 954,368 B | +38,912 B |
| `NanoOS-Modern.iso` | 9,326,592 B | 9,365,504 B | +38,912 B |
| `nano-kernel-legacy` | 173,052 B | 212,128 B | +39,076 B |
| `nano-kernel-modern` | 194,592 B | 233,672 B | +39,080 B |
| i686 `nano-user` | 19,168 B | 19,168 B | 0 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 26,456 B | 37,808 B | +11,352 B |
| x86-64 `nano-user` | 15,264 B | 15,264 B | 0 B |
| x86-64 `nano-helper` | 12,728 B | 12,728 B | 0 B |
| x86-64 `nano-cat` | 26,584 B | 38,008 B | +11,424 B |
| Legacy serial log | 14,163 B | 15,523 B | +1,360 B |
| Modern BIOS serial log | 17,631 B | 18,990 B | +1,359 B |
| Modern UEFI serial log | 19,599 B | 20,958 B | +1,359 B |
| Embedded initrd (Legacy) | 58,205 B | 69,557 B | +11,352 B |
| Embedded initrd (Modern) | 54,637 B | 66,061 B | +11,424 B |

Phase 15 historical sizes are taken from `docs/phase15-report.md`. Phase 16's
kernel growth reflects the metadata fields, mount table, permission helpers,
syscalls 25-33 and snapshot implementation; the `nano-cat` ELF growth reflects
the ring-3 policy probe; `nano-user` and `nano-helper` sizes did not change in
this build.

#### Fresh diagnostic counters

- `User ABI`: Legacy `123 write calls (2591 bytes), 11 exit calls, 4 getpid, 7
  yield, 2 sleep, 4 uptime`; Modern BIOS/UEFI `124 write calls (2637 bytes), 11
  exit calls, 4 getpid, 8 yield, 2 sleep, 4 uptime`.
- `User launch`: `3 spawn, 1 named spawn, 1 spawnv (last argc 4), 5 wait (last
  child pid 2308 on Legacy, 2309 on Modern, status 3)`, `11 wait_status` on
  Legacy and `12 wait_status` on Modern BIOS/UEFI, `11 arg` on Legacy and `12
  arg` on Modern, plus one `clock` and one `clock_ms` call.
- `COM1 TX` at the end of `user`: Legacy `8107 queued, 8107 sent by THRE IRQ, 0
  polled, 5280 THRE interrupts, 0 pending, high water 123`; Modern BIOS `9815
  queued, 9815 sent, 0 polled, 6824 THRE interrupts, 0 pending, high water
  123`; Modern UEFI `9814 queued, 9814 sent, 0 polled, 6823 THRE interrupts, 0
  pending, high water 123`.
- Check 12 `user mode`: Legacy `44 writes, 45 syscalls, 15 rejected`; Modern
  BIOS/UEFI `44 writes, 47 syscalls, 15 rejected`.
- Check 14 `wall clock`: Legacy `2026-12-21 17:59:29` with `subsecond 430 ms`,
  64-bit tick `143`; Modern BIOS `2026-12-21 17:59:36`, `subsecond 170 ms`,
  tick `217`; Modern UEFI `2026-12-21 17:59:49`, `subsecond 70 ms`, tick `207`.

## 5. Implementation decisions and notes

- **Policy entries are metadata, not new block filesystems:** the existing
  single heap-backed tmpfs tree remains the data store; mount entries add
  longest-prefix type/flags/owner/mode policy above it. This keeps the initrd
  immutable while making `/`, `/tmp` and `/bin` policy explicit and testable.
- **Root-only mount and chown:** ring-3 tasks run as uid/gid 1000 and kernel
  context (shell, self-test) as root 0. Mount changes and `chown` require root;
  the ring-3 probe verifies they are rejected. This matches the minimal
  identity model without adding a user database or `setuid`.
- **Mount reset in check 18:** to prove `MNT_NOEXEC` policy enforcement without
  permanently disabling the initrd executables, the kernel harness temporarily
  arms `/bin` with `ro,noexec`, runs the ring-3 probe, and always resets the
  table to the three defaults afterwards (including on spawn failure).
- **Snapshot rollback and reuse:** restoring replaces the live tree, refuses
  while descriptors are open, and keeps the saved buffer so repeated restores
  and a later discard can be verified. Snapshots are in-memory only and sized
  by a 160 KiB cap to bound kernel-heap use.
- **Limits widened conservatively:** 256-byte paths and 64-byte components are
  validated on exact boundary cases in both kernel and ring-3 tests; the 64 KiB
  file cap is unchanged from Phase 15.
- **Diagnostics remain additive:** the `tmpfs` command keeps the Phase 15 table
  and peak-total format, appending limits/mounts/snapshot lines; `mounts` and
  `snapshot` are separate commands so existing scripts and test substrings
  remain stable apart from intended Phase 16 updates.
- **No external dependencies or new toolchain requirements:** the new code uses
  the existing kernel heap, interrupt masking and `println!`; no filesystem
  library or host tool was added.

## 6. Known limitations

- **Volatile snapshots:** snapshot buffers live in kernel heap memory; there
  is no disk persistence, import/export path, automatic snapshot or multiple
  named snapshot slots. Restore is rejected while tmpfs descriptors are open,
  and `snapshot_save` rejects an empty tree or a serialized image over 160 KiB.
- **Mount policy scope:** the table has eight fixed slots and supports only the
  built-in initrd/overlay/tmpfs policy types; there is no block-device
  mounting, real filesystem driver, quota, per-mount inode namespace,
  symlink/hardlink/device node support or persistence across reset.
- **Metadata and permission scope:** uid/gid are 16-bit values capped at 65534;
  no supplementary groups, setuid/setgid/sticky bits, ACLs, capabilities or
  user database. Ring-3 always runs as 1000:1000 and kernel context as 0:0 (no
  `setuid`/`setgid` syscall). Timestamps use RTC seconds when available and 0
  otherwise; initrd timestamps stay 0. `utimens` sets atime and mtime to one
  non-zero caller-supplied value and leaves created unchanged. The
  `open(O_CREAT)` creation branch checks the parent and policy but does not
  re-check permissions on the newly created file itself.
- **Bounded paths, files and heap:** canonical absolute paths max 256 bytes
  with 64-byte components; max file size 64 KiB; total live entries, bytes and
  snapshot buffers are bounded by available kernel heap (256 KiB initial heap
  in tested boots) and fail cleanly when exhausted. `rename` of a directory
  does not replace an existing entry and does not implement full POSIX
  cross-directory replacement rules.
- **Initrd lower layer:** the embedded initrd ramfs remains immutable and
  compiled into the kernel; tmpfs entries cannot hide/modify/rename/unlink
  initrd entries and executable loading accepts only initrd ELFs. Tmpfs files
  remain data-only and are never executed; `noexec` policy blocks spawning
  initrd executables under a noexec mount.
- **Process model and syscalls:** no `fork`/`exec`, descriptor inheritance
  across spawn, `dup`, pipes, sockets, special files, signals, job control,
  process groups or shared memory. Each task has four descriptor slots
  `fd 3..6` keyed by tagged PID. Spawning always loads a fresh address space
  from an initrd ELF. Startup vectors remain fixed-size and the environment is
  the fixed four-entry `OS`, `VERSION`, `PATH`, `ARCH` list; no `auxv`,
  mutable environment, command-line quoting/expansion or libc. `write`/`read`
  are capped at 4096 bytes per call; `int 0x80` is used on both editions; and
  software pointer validation checks ranges in the mapped user window but does
  not re-check per-page permissions for every syscall path.
- **Allocator scope:** kernel heap is a first-fit free-list allocator with
  fixed initial capacity (256 KiB in tested boots); tmpfs nodes, growth and
  snapshot buffers fail cleanly as -1 when exhausted. Ring-3 `Heap` is
  single-threaded linear first-fit, alignment up to one page, bounded by the
  fixed user window/guard page; no `mmap`/`munmap`, leak detection, compaction/
  GC or automatic interior-shrink.
- **Scheduler and task limits unchanged:** eight task slots, 16 KiB kernel
  stacks, generation-tagged 32-bit PIDs, strict round-robin with a 10 ms tick,
  500-tick `wait` timeout, FIFO/timed wait queues, sleeping/timed-lock mutex,
  reparenting to PID 0 and idle orphan reaping. No SMP, priorities, condition
  variables, semaphores or events. Ring-3 faults terminate only the faulting
  task (`status = -(vector + 1)`), while kernel-mode faults halt.
- **User-mode constraints:** fixed 2 MiB user window
  (`0x2000_0000..0x2020_0000`), ELF segments below `0x2010_0000`, four stack
  pages and an explicit unmapped guard page at `0x201FA000`; no demand paging,
  ASLR, copy-on-write, swapping or threads.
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
  See `docs/phase13-report.md`, `docs/phase14-report.md` and
  `docs/phase15-report.md` for earlier consolidated limitations that still
  apply.

## 7. Recommended next task: Phase 17

1. **Durable storage and snapshots:** persist the tmpfs snapshot/overlay to a
   real block device or disk image (or provide a host-visible dump/import path)
   with integrity checks, multiple named snapshots and crash/reboot recovery
   testing.
2. **Process model completion:** `fork`/`exec` or a descriptor-inheriting spawn
   variant, mutable/custom environments and command-line handling, signals,
   `setuid`/`setgid`, and a dynamic or larger task table; add tests for many
   concurrent children, orphan reaping and descriptor reuse.
3. **Synchronisation and GUI:** condition variables/semaphores, sorted wait
   deadlines and multi-task contention stress, plus overlapping/draggable
   windows with back buffers, damage rectangles, widgets and a terminal
   surface consumer.
4. **Platform verification:** real-hardware trial (PS/2 mouse on Legacy, UART
   timing), an NX-capable Legacy CPU test, ACPI MADT parsing, KVM and Secure
   Boot evaluation, and broader serial TX/RX stress.
