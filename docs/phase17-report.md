# Nano OS - Phase 17 report

## 1. Objective

Phase 17 adds durable storage for the live tmpfs tree on an ATA disk: named
snapshots that survive reboot, CRC32-protected superblocks and payloads, safe
no-disk behaviour, multiple named slots and recovery from corrupted metadata or
payload. The required scope was:

- A polled ATA PIO driver for the primary master disk (no DMA and no interrupt
  requirement) that detects the absence of a disk safely and bounds every wait.
- A CRC32 implementation and a disk layout with primary and backup superblocks
  plus multiple named snapshot slots.
- Operations to format, save, verify, load and delete named snapshots, reusing
  the Phase 16 `N16SNAP1` tmpfs serialization and full structural validation
  before restoring the live tree.
- New syscalls and shell commands for the persistent store, plus a ring-3 probe
  and a twentieth self-test check.
- Acceptance coverage with a raw disk attached to Legacy BIOS, Modern BIOS and
  Modern UEFI, including the same disk image reused across QEMU reboots,
  external payload corruption and external primary-superblock destruction.
- Updated documentation, version `0.17.0` and logs `dist/phase17-*`.

The two independent editions and images remain unchanged in structure:

| Image | Architecture | Firmware | Boot protocol |
| --- | --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 / x86 (32-bit) | BIOS | Multiboot2 (Limine) |
| `NanoOS-Modern.iso` | x86-64 (64-bit) | BIOS **and** UEFI x64 | Limine protocol (base revision 6) |

All kernel and ring-3 code remains `no_std`/`no_main` Rust; assembly is still
limited to entry, context, interrupt, CPU and low-level I/O paths. There is no
Linux, libc, Python, WebAssembly or new build dependency.

Status: **complete and verified**. The fresh build succeeded; the
image-builder unit tests passed 9/9; all twelve QEMU acceptance cases passed;
the 20-check self-test reported `PHASE17 SELFTEST PASS` on Legacy BIOS, Modern
BIOS and Modern UEFI with a 2 MiB ATA disk; and the no-disk path reported
`PHASE17 SELFTEST PASS` without a disk attached.

## 2. What was implemented

### 2.1 CRC32 and ATA PIO driver

- `kernel/core/src/crc32.rs` implements the reflected IEEE 802.3 CRC-32
  polynomial `0xEDB88320` with incremental `update(crc, bytes)` and `crc32(bytes)`.
  The self-test checks the standard vector `crc32(b"123456789") == 0xCBF43926`.
- `kernel/core/src/port.rs` adds `inw`/`outw` alongside the existing
  `inb`/`outb`/`io_wait` helpers.
- `kernel/core/src/ata.rs` is a polled ATA PIO driver for the **primary master**
  (legacy ports `0x1F0..0x1F7` and alternate status/control `0x3F6`):
  - `IDENTIFY` (`0xEC`) detects the drive. A missing or floating bus is
    rejected (`status == 0` or `0xFF`), and ATAPI/non-plain-ATA devices are
    rejected when the LBA mid/high signature is non-zero.
  - Geometry comes from words 60/61 (LBA28) and words 100..103 (LBA48); a disk
    is usable only when it reports a non-zero sector count. LBA28 commands are
    used for sector access and addresses above 28 bits are rejected.
  - `read_sector`/`write_sector` transfer one 512-byte sector through the data
    port; `flush` issues `FLUSH CACHE EXT` (`0xEA`) when the drive advertises
    LBA48 (or falls back to `FLUSH CACHE`, `0xE7`).
  - Every status poll has a fixed spin bound (`WAIT_LIMIT = 2_000_000`), and a
    status of `0xFF` aborts immediately, so an absent, floating or wedged bus
    cannot hang the kernel. Accesses are serialized with a spin lock while
    interrupts stay enabled (no IDE IRQ is routed or required).
- With no disk the store reports `no ATA primary master disk` and all disk
  operations return errors; ring-3 receives `-1` rather than faulting.

### 2.2 Disk layout and integrity format

`kernel/core/src/store.rs` defines the persistent format. Sectors are 512
bytes; the tested acceptance disk is a raw 2 MiB image (4,096 sectors). The
minimum usable disk is `REQUIRED_SECTORS = 32 + 8 * 320 = 2,592` sectors.

| LBA / range | Contents |
| --- | --- |
| 0 | Primary superblock (512 bytes, CRC32 at offset 508) |
| 1 | Backup superblock (identical copy when healthy) |
| 2..31 | Reserved (unused, not required to be zero) |
| 32..2591 | Eight fixed slots of 320 sectors each (163,840 payload bytes maximum per slot) |

The superblock contains:

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 8 | Magic `N17STORE` |
| 8 | 4 | Format version (`1`) |
| 12 | 4 | Sector size (`512`) |
| 16 | 4 | Total disk sectors recorded at format time |
| 20 | 4 | Slot count (`8`) |
| 24 | 4 | Sectors per slot (`320`) |
| 28 | 4 | First data sector (`32`) |
| 32 | 4 | Generation (non-zero; 1 after format, incremented on save/delete) |
| 36 | 4 | Format time (RTC seconds since 2000 or 0) |
| 40..59 | 20 | Reserved (zero) |
| 60 + slot*56 | 56 | Slot entry |
| 508 | 4 | CRC32 over bytes 0..507 |

Each 56-byte slot entry has: state u8 @0 (0 free, 1 used), name length u8 @1,
reserved @2..3, 32-byte name @4..35, data sector count u32 @36, payload length
u32 @40, payload CRC32 u32 @44, saved time u32 @48, reserved @52..55. Names are
1..32 bytes from `A-Z a-z 0-9 _ - .`, excluding `.` and `..`; duplicate names
in a valid superblock and any out-of-range entry length/sector count are
rejected during parsing. A valid payload length is at most `SNAPSHOT_MAX_BYTES`
(160 KiB, exactly 320 sectors), matching `tmpfs::SNAPSHOT_MAX_BYTES`.

Superblock parsing requires the magic, matching CRC32, version/geometry
constants, a valid total-sector range and well-formed entries. The payload
format is the Phase 16 tmpfs snapshot serialization (`N16SNAP1`, 16-byte
header, 32-byte record per node plus name and file bytes) capped at 320
sectors. `verify` and `load` therefore check both the disk payload CRC32 and
the full `N16SNAP1` tree structure before trusting or restoring data.

### 2.3 Store operations and recovery

`store.rs` exposes `format`, `save`, `verify`, `load`, `delete`, `status`,
`reload`, `slot_data_sector`, `valid_slot_count`, `print_status` and
`print_list`:

- **Format** writes a fresh empty superblock (generation 1). It refuses when
  no disk is present or the disk is smaller than 2,592 sectors. Formatting is
  privileged: the shell command can call it, ring-3 syscall 34 always returns
  `-1`.
- **Save** serializes the live tmpfs tree with `tmpfs::snapshot_serialize`;
  a serialization failure or an oversized tree is rejected. It reuses the
  existing slot for the same name or picks the first free slot, writes the
  payload sectors, flushes the drive, updates the named entry and payload
  CRC32, increments the generation and persists the superblock. All eight
  slots in use with a new name returns `no free snapshot slot or out of
  memory`.
- **Verify** reads the slot payload from disk into a temporary kernel-heap
  buffer, checks the CRC32 and calls `tmpfs::snapshot_validate` (no live tree
  mutation). A mismatch increments the corrupt counter and returns
  `integrity check failed (CRC32 or snapshot structure)`.
- **Load** performs the same CRC32 + structural validation and then calls
  `tmpfs::snapshot_restore_data` to replace the live tree. The existing tmpfs
  rule still applies: restore is refused while any tmpfs descriptor is open
  (`restore refused (open tmpfs descriptors or invalid tree)`); the loaded
  buffer is freed after the call.
- **Delete** clears the named entry in the superblock, increments the
  generation and rewrites the superblock. Deleting a missing name fails with
  `named snapshot not found`.
- **Superblock writes** write the backup at LBA 1 first and the primary at LBA
  0 last, then flush. On load:
  - if the primary is valid it is used; a missing/corrupt backup is rewritten
    from it;
  - if the primary is invalid but the backup parses, the backup is used, the
    recovery counter increments and LBA 0 is repaired from the backup;
  - if neither parses the store is unformatted.
  `store status` reports the recovered flag for that boot.
- **Diagnostics** report ATA geometry, formatted state, generation, used slots,
  stored bytes, limits, integrity policy and counters for formats, saves,
  loads, verifies, deletes, corrupt detections, I/O errors and backup
  recoveries. `store list` prints the slot table (slot, name, bytes, CRC32,
  saved time) and the generation/valid-superblock footer; listing does not read
  payload data.

### 2.4 tmpfs integration and syscalls

`kernel/core/src/tmpfs.rs` factored the snapshot validation and restore logic
into `snapshot_validate(buffer)` and `snapshot_restore_data(buffer)` (backed by
`snapshot_validate_unlocked`/`snapshot_restore_slice_unlocked`), reused by both
the in-memory Phase 16 restore and the disk-backed store. Disk loads increment
the same tmpfs `SNAPSHOT_RESTORES` counter, so the canonical full run reports
`3 saved, 10 restored, 3 discarded` (6 in-memory restores from check 18 plus 4
disk restores from check 20's kernel and ring-3 probes).

Phase 17 adds syscalls 34-39:

| # | Name | Arguments | Result |
| --- | --- | --- | --- |
| 34 | `store_format` | - | always `-1` from ring 3 (kernel/shell only) |
| 35 | `store_save` | name pointer, length | serialized bytes saved or `-1` |
| 36 | `store_load` | name pointer, length | `0` or `-1` |
| 37 | `store_verify` | name pointer, length, 8-byte output | `0` or `-1` |
| 38 | `store_delete` | name pointer, length | `0` or `-1` |
| 39 | `store_status` | 64-byte output | `0` or `-1` |

The 8-byte `store_verify` output is payload CRC32 u32 LE @0 and payload length
u32 LE @4. The 64-byte `store_status` record is: byte 0 present, byte 1
formatted, byte 2 recovered, byte 3 reserved, then 11 u32 LE fields starting at
offset 4: generation, disk sectors, slot count, used slots, stored bytes,
format calls, save calls, load calls, verify calls, delete calls and corrupt
detections (with the remaining bytes 48..63 zero). Syscall wrappers were
added to `kernel/user/src/runtime.rs`. All name pointers are validated against
the user window with length 1..32, all output buffers are checked writable,
and `store_format` increments its call and invalid-call counters while
returning `-1`.

### 2.5 Shell, ring-3 probe and self-test check 20

- `kernel/core/src/shell.rs` adds the `store` command:
  `store [status]`, `store list`, `store format`, `store save NAME`,
  `store load NAME`, `store verify NAME` and `store delete NAME` (alias
  `store rm NAME`). It also adds the single-word helpers
  `tmpfs write PATH TEXT`, `tmpfs read PATH` and `tmpfs rm PATH` for manual
  shell checks, and updates `help`.
- The boot report adds a "Persistent snapshot store" section after heap
  statistics, printed on both editions via `store::print_status`.
- `kernel/core/src/user.rs` adds `run_store_selftest()` as check 20 and the
  `User store` line in `user::print_status`. `selftest.rs` runs 20 checks and
  the shell prints `PHASE17 SELFTEST PASS/FAIL`.
- Check 20 verifies the CRC32 vector, then with an ATA disk present:
  1. formats the disk if necessary and checks the empty tmpfs tree;
  2. creates `/store-a` (`alpha-v1`, 8 bytes), saves `selftest-a` (63 B),
     updates it to `alpha-v2`, creates `/store-b` (`beta`, 4 bytes), saves
     `selftest-b` (106 B), unlinks `/store-b` and updates `/store-a` to
     `alpha-v3`;
  3. verifies both snapshots (lengths/CRCs match the saves and differ from
     each other); loads `selftest-a` (restores only `/store-a` = `alpha-v1`),
     then loads `selftest-b` (restores `/store-a` = `alpha-v2` and `/store-b` =
     `beta`);
  4. flips the first payload byte of `selftest-a` on disk with a direct ATA
     sector write and flush, proves `verify` and `load` both fail as corrupt,
     proves the live tmpfs files are unchanged and `selftest-b` still verifies;
  5. deletes both snapshots and proves `verify` reports not found;
  6. zeroes the primary superblock at LBA 0, flushes, calls `store::reload`
     and verifies recovery from the backup superblock with unchanged generation
     and used slots and one additional recovery;
  7. removes the test tmpfs files and requires an empty, valid overlay.

  It then spawns `/bin/nano-cat store` as the ring-3 probe and requires probe
  exit status 7, six save calls (two valid plus four rejected names), four load
  calls (two valid plus two rejected), five verify calls (three valid plus two
  rejected), four delete calls (two valid plus two rejected), at least one
  status call, one denied format call, and an empty valid tmpfs afterward. With
  no disk, the kernel-side store block is skipped and checks the ring-3 probe's
  clean no-disk rejection path instead.
- `kernel/user/src/cat.rs` adds `check_store()` and a `store` mode for
  `/bin/nano-cat`. It checks the store status record (slot count 8, initial
  counters), format denial, rejection of empty/slash/space/33-character names
  and missing snapshots, saves `cat-a` (one file `one`) and `cat-b` (`two-a`
  and `two-b`), verifies lengths and distinct CRCs, loads `cat-a` and checks
  that only `cat-a`'s single file returns, loads `cat-b` and checks both files,
  deletes both and checks double delete/deleted load/verify rejection, then
  checks freed slot count. Its success line is
  `[cat] store: ATA PIO, CRC32 + structure, 2 named snapshots saved/verified/loaded, missing rejected, deletes ok, format denied`
  and it exits 7. Without a disk it prints the no-disk line and also exits 7.

### 2.6 Acceptance harness and runner changes

- `scripts/run-qemu.ps1` accepts `-DiskPath` for a raw disk image (must exist
  and be at least 512 bytes). Legacy/Modern BIOS attach it as
  `-drive file=<img>,format=raw,if=ide,index=0,media=disk`; Modern UEFI adds
  `-machine q35` with `piix3-ide` and `ide-hd` on `ide.0`; `-boot order=d` is
  added so the ISO remains the boot medium. The runner prints the disk path and
  mode.
- `scripts/test.ps1` now creates fresh 2 MiB raw disk images in the temp
  directory for the three main target/firmware cases and checks the full store
  output (`Disk`, `Store`, `Limits`, `Integrity`, `Counters`, `store list`,
  checks 17-20, `User store`, `PHASE17 SELFTEST PASS`, and no
  `SELFTEST FAIL`). It keeps the three interactive keyboard/mouse cases (no
  disk) plus a dedicated no-disk self-test case. It then boots the same image
  twice on Legacy BIOS (format/save/verify/list, then reload/re-read/delete)
  and reuses one image across three Modern UEFI boots:
  - boot 1 formats and saves `keep1` (62 B) and `keep2` (57 B);
  - between boots the harness flips one payload byte of slot 0
    (`32*512 + 20`), and boot 2 requires `verify`/`load` of `keep1` to fail with
    the integrity error while `keep2` verifies and `keep1` is deleted;
  - between boots the harness zeroes LBA 0, and boot 3 requires the store to
    report `recovered from backup superblock` and `keep2` to verify/delete; the
    script finally reads LBA 0 and LBA 1 and requires the primary superblock to
    have been repaired byte-for-byte to match the backup and start with
    `N17STORE`.

## 3. Measured results

Artifacts from the verified Phase 17 build (release, via
`scripts/build.ps1`):

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 978,944 bytes (478 image sectors) |
| `dist/NanoOS-Modern.iso` | 9,385,984 bytes (4,583 image sectors) |
| `nano-kernel-legacy` (i686 ELF) | 237,184 bytes |
| `nano-kernel-modern` (x86-64 ELF) | 254,704 bytes |
| `nano-user` (i686 ELF) | 19,168 bytes |
| `nano-helper` (i686 ELF) | 12,520 bytes |
| `nano-cat` (i686 ELF) | 43,088 bytes |
| `nano-user` (x86-64 ELF) | 15,264 bytes |
| `nano-helper` (x86-64 ELF) | 12,728 bytes |
| `nano-cat` (x86-64 ELF) | 39,200 bytes |
| `dist/phase17-build.log` | 7,324 bytes |
| `dist/phase17-unit.log` | 2,332 bytes |
| `dist/phase17-acceptance.log` | 17,128 bytes |
| `dist/phase17-serial-legacy-bios.txt` | 17,542 bytes |
| `dist/phase17-serial-modern-bios.txt` | 21,012 bytes |
| `dist/phase17-serial-modern-uefi.txt` | 23,056 bytes |

Image hashes recorded from the built ISOs:

```text
NanoOS-Legacy.iso  SHA-256 D9E1585A64F7537B7BC672BE195EAB15EA2328DFDCCCD16FB7B2189C71B81B40
NanoOS-Modern.iso  SHA-256 1085C2B89CB76DD7619C1086456509599C61FF19E4A7C9B0B4C4ACBD98C34BD8
```

The embedded initrd totals **74,837 bytes on Legacy** (19,168 + 12,520 +
43,088 + 54 + 7) and **67,253 bytes on Modern** (15,264 + 12,728 + 39,200 +
54 + 7).

Comparison with Phase 16:

| Metric | Phase 16 | Phase 17 | Difference |
| --- | --- | --- | --- |
| Legacy ISO | 954,368 B | 978,944 B | +24,576 B |
| Modern ISO | 9,365,504 B | 9,385,984 B | +20,480 B |
| Legacy kernel | 212,128 B | 237,184 B | +25,056 B |
| Modern kernel | 233,672 B | 254,704 B | +21,032 B |
| i686 `nano-user` | 19,168 B | 19,168 B | 0 B |
| i686 `nano-helper` | 12,520 B | 12,520 B | 0 B |
| i686 `nano-cat` | 37,808 B | 43,088 B | +5,280 B |
| x86-64 `nano-user` | 15,264 B | 15,264 B | 0 B |
| x86-64 `nano-helper` | 12,728 B | 12,728 B | 0 B |
| x86-64 `nano-cat` | 38,008 B | 39,200 B | +1,192 B |
| Embedded initrd (Legacy) | 69,557 B | 74,837 B | +5,280 B |
| Embedded initrd (Modern) | 66,061 B | 67,253 B | +1,192 B |
| Legacy BIOS serial log | 15,523 B | 17,542 B | +2,019 B |
| Modern BIOS serial log | 18,990 B | 21,012 B | +2,022 B |
| Modern UEFI serial log | 20,958 B | 23,056 B | +2,098 B |

The kernel growth carries the CRC32, ATA PIO and store modules plus the new
syscalls, shell command and boot report; `nano-cat` grew for `check_store`.
`nano-user` and `nano-helper` ELF sizes did not change.

Additional measured results:

- **Build and unit tests:** build succeeded with no warnings from Nano OS
  sources (only the known `core` future-incompatibility notice);
  `cargo test -p nano-image-builder --release` passed **9/9**, `0 failed`.
- **Acceptance:** `scripts/test.ps1 -SkipBuild` passed **12/12** QEMU cases with
  exit code 33, ending with `=== All Phase 17 tests passed ===`:
  Legacy/BIOS + disk main run; Modern/BIOS + disk main run; Modern/UEFI + disk
  main run; Legacy/BIOS no-disk selftest; Legacy/BIOS keyboard; Modern/BIOS
  keyboard; Modern/BIOS mouse; Legacy/BIOS persistent store boot 1; Legacy/BIOS
  persistent store boot 2; Modern/UEFI corruption boot 1; Modern/UEFI
  corruption boot 2; Modern/UEFI backup-superblock boot 3. The script also
  reported `PASS: primary superblock at LBA 0 was repaired to match backup LBA
  1.`
- **Full self-test on all three main configurations with a 2 MiB (4,096-sector)
  disk:** all 20 checks printed `PASS` and `PHASE17 SELFTEST PASS`, including
  the identical check 20 line:
  `[20/20] persistent store     : PASS (CRC32 0xcbf43926, ATA 4096 sectors, slots 8, snapshots 63/106 B, verify ok, restore a/b ok, corrupt payload rejected, backup recovered, ring-3 probe exit 7, save 6 load 4 verify 5 delete 4 status 2, format denied, store 4 save/4 load, tmpfs empty)`.
  Check 20's `[cat] store` probe printed
  `[cat] store: ATA PIO, CRC32 + structure, 2 named snapshots saved/verified/loaded, missing rejected, deletes ok, format denied`.
- **Boot report and `store` output with a fresh disk:** boot reported
  `Disk : ATA primary master, 4096 sectors (2048 KiB), LBA28 PIO` and
  `Store : unformatted (run 'store format' to create the superblock)` with all
  counters 0. After the self-test, `store` reported
  `Store : formatted, generation 9, 0/8 named snapshots, 0 B stored; recovered from backup superblock`,
  `Limits : 8 slots x 320 sectors, payload <= 163840 B, name <= 32 chars`,
  `Integrity : CRC32 superblocks (LBA 0 primary + LBA 1 backup), CRC32 payload, full structure check on verify/load`
  and
  `Counters : 1 format, 4 save, 4 load, 6 verify, 4 delete, 2 corrupt, 0 I/O errors, 1 backup recoveries`.
  `store list` printed `(no snapshots)` and `Total: 0 of 8 slots used, 0 B;
  generation 9, primary+backup superblocks valid`.
- **No-disk path:** the dedicated acceptance case printed the no-disk boot
  report, check 20 PASS line `(CRC32 0xcbf43926, no ATA disk: kernel ops
  skipped, ring-3 probe exit 7, save 2 load 1 verify 1 delete 1 status 1,
  format denied, tmpfs empty)`, `[cat] store: no ATA disk, save/load/verify/delete rejected, format denied`,
  `PHASE17 SELFTEST PASS`, `Snapshot : none (0 bytes), 3 saved, 6 restored, 3
  discarded` and
  `User store : no ATA disk (0), 0/8 slots, 2 save, 1 load, 1 verify, 1 delete, 1 status, 1 format denied (syscalls 34-39)`.
- **Persistence across reboot (Legacy BIOS, same 2 MiB image):** boot 1 printed
  `Store formatted: 8 slots x 320 sectors, primary and backup superblocks written`,
  `tmpfs file written: /persist (7 bytes)`,
  `Snapshot 'keep1' saved: 62 bytes, CRC32 0x<hex>, slot 0`,
  `Snapshot 'keep1' verified: slot 0, 62 bytes, CRC32 0x...` and
  `Total: 1 of 8 slots used, 62 B; generation 2, primary+backup superblocks valid`.
  Boot 2 on the same image printed
  `Store : formatted, generation 2, 1/8 named snapshots, 62 B stored`,
  verified and loaded `keep1` (`Snapshot 'keep1' loaded from slot 0: 62 bytes,
  CRC32 0x...; live tmpfs replaced`), reported
  `tmpfs /persist (7 bytes): phase17`,
  `Total: 1 entries (0 dirs, 1 files, 0 unlinked-open), 7 bytes; heap 1 nodes, 7 B capacity`,
  `Snapshot : none (0 bytes), 0 saved, 1 restored, 0 discarded`, then
  `Snapshot 'keep1' deleted from slot 0`, `(no snapshots)` and
  `Total: 0 of 8 slots used, 0 B; generation 3, primary+backup superblocks valid`.
- **Corruption and recovery across boots (Modern UEFI, same 2 MiB image):**
  boot 1 saved `keep1` (62 B) and `keep2` (57 B) and listed
  `Total: 2 of 8 slots used, 119 B; generation 3, primary+backup superblocks valid`.
  After flipping payload byte 20 of slot 0 between boots, boot 2 listed
  `Store : formatted, generation 3, 2/8 named snapshots, 119 B stored`,
  printed `Store verify 'keep1' failed: integrity check failed (CRC32 or snapshot structure)`,
  `Snapshot 'keep2' verified: slot 1, 57 bytes, CRC32 0x...`,
  `Store load 'keep1' failed: integrity check failed (CRC32 or snapshot structure)`,
  left tmpfs at `Total: 0 entries ...`, deleted `keep1` and ended at
  `Total: 1 of 8 slots used, 57 B; generation 4, primary+backup superblocks valid`.
  After zeroing LBA 0 between boots, boot 3 printed
  `Store : formatted, generation 4, 1/8 named snapshots, 57 B stored; recovered from backup superblock`,
  `Counters : 0 format, 0 save, 0 load, 0 verify, 0 delete, 0 corrupt, 0 I/O errors, 1 backup recoveries`,
  verified and deleted `keep2` (ending generation 5, 0 used slots), and the
  harness confirmed LBA 0 matched LBA 1 byte-for-byte with magic `N17STORE`.
- **`user` counters on the three main disk configurations (identical):**
  `User tmpfs : 0 live nodes (0 dirs, 0 files, 0 unlinked-open, 0 B stored, 0 B capacity, 64 KiB cap), 39 create, 24 mkdir, 24 rmdir, 8 rename, 3 truncate, 56 file writes (199 bytes), 54 seek, 36 unlink`;
  `User meta : 34 stat, 22 chmod, 0 chown, 6 utimens`;
  `User mounts : 3 active policy entries, 0 mount changes, 10 mount_get`;
  `User snap : none (0 B), 2 save, 4 restore, 2 discard`; and
  `User store : formatted (9), 0/8 slots, 6 save, 4 load, 5 verify, 4 delete, 2 status, 1 format denied (syscalls 34-39)`.
  `User initrd` reported `75 open, 54 read (478 bytes), 74 close, 71 brk (last
  0x20100000, 28 heap pages mapped, 28 released)` on all three.
- **`tmpfs` summary after the disk self-test** reported
  `Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes,
  0 B capacity`, `Limits : path <= 256 B, component <= 64 B, file <= 65536 B,
  mode mask 0777, ids <= 65534`, `Mounts : 3 active policy entries, longest-prefix matching (run 'mounts')`
  and `Snapshot : none (0 bytes), 3 saved, 10 restored, 3 discarded` on all
  three main configurations.
- **`ramfs` catalog:** 5 files, 3 executables with totals `74837 bytes`
  (Legacy) and `67253 bytes` (Modern); the file sizes matched the ELF sizes in
  the table above.
- The reported RTC/COM1/counter lines in `dist/phase17-serial-*.txt` vary in
  exact timestamps and IRQ counts between boots, as expected; the deterministic
  test assertions are the ones listed in section 2.6 and `scripts/test.ps1`.

## 4. Known limitations

- **Single disk, polled PIO only:** only the primary ATA master on the legacy
  IDE channel is used (no secondary channel, slave, ATAPI/SATA/AHCI, DMA or
  interrupt-driven I/O). LBA28 addressing limits addressable sectors to 2^28
  (128 GiB); partitions, MBR/GPT and filesystems are not interpreted. The
  512-byte sector layout is fixed. With no disk or a disk under 2,592 sectors
  the store is unavailable and tmpfs stays volatile.
- **Store capacity and fixed layout:** eight named slots of 320 sectors, each
  capped at the 160 KiB serialized snapshot limit, with a fixed 32-sector
  metadata area; there is no dynamic allocation of slots, resizing, sparse
  layout, compaction or snapshots larger than 160 KiB. Replacing a slot
  rewrites payload sectors before the superblock; if power is lost mid-save
  the new payload may fail its CRC even
  though the superblock still names the slot. Superblock updates write backup
  first and primary last; if power is lost between them, the valid primary is
  preferred on the next boot (the older state) and the backup is rewritten on
  the next mutation. A valid primary with a valid but older/different backup is
  not compared by generation.
- **Corruption handling:** CRC32 detects accidental corruption (payload and
  superblock) and full structural validation catches malformed trees, but
  there is no cryptographic authentication, versioning history, journaling,
  wear levelling, bad-sector remapping or offline repair tool. `store list`
  only trusts a valid superblock and does not verify payload CRCs. A corrupted
  payload is rejected on verify/load but remains in its slot until deleted and
  re-saved. Formatting does not erase old payload sectors (only the superblock
  slot states change).
- **Shell and ring-3 policy:** `store format` is intentionally shell/kernel
  only; ring-3 syscalls 34-39 cover save/load/verify/delete/status with
  invalid-name and pointer checks, but there is no `store list` syscall or
  file-descriptor/stream interface to snapshot contents. Loading a snapshot
  replaces the entire live tmpfs tree (requires no open tmpfs descriptors) and
  does not merge with or snapshot the initrd lower layer.
- **tmpfs, metadata and mount policy carry only Phase 16 scope:** in-memory
  tmpfs remains volatile between boots unless explicitly saved and loaded;
  there is no automatic save-on-shutdown or background persistence. The
  Phase 16 mount policy table, metadata (16-bit uid/gid up to 65534, single
  `utimens` seconds value, RTC-second timestamps), 64 KiB files, 256-byte paths,
  64-byte components and data-only tmpfs files are unchanged. The embedded
  initrd remains an immutable read-only lower layer and only initrd ELFs can be
  spawned.
- **Process model, allocator, scheduling and user mode are unchanged from
  Phase 16:** no `fork`/`exec`, descriptor inheritance, signals, pipes, sockets,
  SMP, priorities, demand paging, ASLR or dynamic linking; fixed eight task
  slots, 16 KiB kernel stacks, 2 MiB user window, 256 KiB initial kernel heap
  (the store allocates temporary payload buffers from it for verify/load and
  save, so a payload plus existing heap usage must fit) and fixed four-entry
  environment. See `docs/phase16-report.md` and earlier reports for the full
  inherited limitation lists.
- **Platform verification scope:** verified under QEMU TCG 11.1.0 on Legacy
  BIOS, Modern BIOS and Modern UEFI x64 with raw IDE disk images; no real
  hardware, KVM, real ATA disks/SATA/AHCI, Secure Boot or legacy IDE IRQ path
  testing. The ATA driver's absence path is verified by all no-disk QEMU cases,
  while present-disk paths are verified by the 2 MiB QEMU IDE disk cases. QEMU's
  `isa-debug-exit` device remains the shutdown mechanism (exit code 33).

## 5. Verification summary

| Check | Command | Result |
| --- | --- | --- |
| Build | `powershell -ExecutionPolicy Bypass -File scripts/build.ps1` | PASS, both ISOs produced; `dist/phase17-build.log` |
| Unit tests | `cargo test -p nano-image-builder --release` | PASS 9/9; `dist/phase17-unit.log` |
| Acceptance | `powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` | PASS 12/12 cases; `dist/phase17-acceptance.log` |
| Canonical serials | QEMU with `-DiskPath` (2 MiB fresh disk) on Legacy BIOS, Modern BIOS, Modern UEFI | `PHASE17 SELFTEST PASS` with 20/20 checks; `dist/phase17-serial-*.txt` |

The Phase 17 work is closed with the two independent images and both editions
verified, documentation updated, and no git repository commits performed.
