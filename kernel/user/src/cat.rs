//! Ring-3 initrd reader, tmpfs probe and heap allocator test (`/bin/nano-cat`).
//!
//! The kernel embeds this program as program id 2 and as `/bin/nano-cat` in
//! the initrd ramfs.  Through the shared [`runtime`] it opens `/etc/motd`,
//! verifies the read-only initrd rejects changing operations, exercises the
//! writable tmpfs overlay (heap-backed directories, create, growth past 512 B
//! to the 64 KiB cap, write, seek, zero-filled gaps, append, truncate, rename
//! with atomic replacement, read-back, open-unlinked descriptors and cleanup),
//! probes Phase 16 metadata, mount policy, permissions, 64/256-byte limits and
//! in-memory snapshots, and then tests heap growth, shrink, regrow and the
//! general allocator.
//!
//! With no extra arguments it exits with status 5 so a parent can verify the
//! named launch.  When spawned with the two arguments `procs` and `alpha`
//! (self-test 19) it validates its startup vectors, calls `spawnv` to launch
//! `/bin/nano-helper` with three arguments, runs the allocator stress test and
//! exits with status 6.

#![no_std]
#![no_main]

mod runtime;

use runtime::*;

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
    .section .text.start,"ax"
    .global _start
    .type _start,@function
_start:
    cld
    mov ax, 0x33
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov rdi, rsp
    and rsp, -16
    xor rbp, rbp
    call user_main
1:
    ud2
    jmp 1b
    "#
);

#[cfg(target_arch = "x86")]
core::arch::global_asm!(
    r#"
    .section .text.start,"ax"
    .global _start
    .type _start,@function
_start:
    cld
    mov ax, 0x2b
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov eax, esp
    and esp, -16
    sub esp, 12
    push eax
    xor ebp, ebp
    call user_main
1:
    ud2
    jmp 1b
    "#
);

fn fail(message: &str) -> ! {
    write_str("  [cat] FAIL: ");
    write_str(message);
    write_str("\r\n");
    exit(4);
}

fn expect(condition: bool, message: &str) {
    if !condition {
        fail(message);
    }
}

fn expected_arch() -> &'static [u8] {
    if cfg!(target_arch = "x86_64") {
        b"x86-64"
    } else {
        b"i686"
    }
}

const LONG64: &[u8] = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn le16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn le32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn le64(bytes: &[u8], offset: usize) -> u64 {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_le_bytes(raw)
}

fn compose_path(parts: &[&[u8]], buffer: &mut [u8]) -> usize {
    let mut length = 0usize;
    for part in parts {
        buffer[length] = b'/';
        length += 1;
        buffer[length..length + part.len()].copy_from_slice(part);
        length += part.len();
    }
    length
}

fn check_mount(
    index: u64,
    path: &[u8],
    fstype: u8,
    flags: u8,
    uid: u16,
    gid: u16,
    file_mode: u16,
    dir_mode: u16,
) {
    let mut record = [0u8; 272];
    expect(mount_get(index, &mut record) == 0, "mount_get failed");
    expect(record[0] == fstype, "mount fstype");
    expect(record[1] == flags, "mount flags");
    expect(le16(&record, 2) == uid, "mount uid");
    expect(le16(&record, 4) == gid, "mount gid");
    expect(le16(&record, 6) == file_mode, "mount file mode");
    expect(le16(&record, 8) == dir_mode, "mount dir mode");
    let path_len = le16(&record, 10) as usize;
    expect(path_len == path.len(), "mount path length");
    expect(&record[16..16 + path_len] == path, "mount path");
}

const KIND_FILE: u8 = 1;
const KIND_DIR: u8 = 2;
const SOURCE_INITRD: u8 = 1;
const SOURCE_TMPFS: u8 = 2;
const FSTYPE_INITRD: u8 = 1;
const FSTYPE_OVERLAY: u8 = 2;
const FSTYPE_TMPFS: u8 = 3;
const MNT_RDONLY: u8 = 1;
const MNT_NOEXEC: u8 = 2;

fn stat_ok(path: &[u8], info: &mut [u8; 32]) {
    expect(stat_path(path, info) == 0, "stat failed");
}

fn expect_meta(info: &[u8; 32], kind: u8, source: u8, mode: u16, uid: u16, gid: u16) {
    expect(info[0] == kind, "stat kind");
    expect(info[1] == source, "stat source");
    expect(le16(info, 2) == mode, "stat mode");
    expect(le16(info, 4) == uid, "stat uid");
    expect(le16(info, 6) == gid, "stat gid");
}

/// Phase 16 ring-3 probe: metadata and timestamps, owner/root rules, default
/// mount table and denied root-only mount changes, read-only/noexec policy,
/// expanded path/component limits and snapshot/restore/discard.
fn check_policy() {
    let mut info = [0u8; 32];

    // Immutable initrd metadata: fixed owners, modes and zero timestamps.
    stat_ok(b"/etc/motd", &mut info);
    expect_meta(&info, KIND_FILE, SOURCE_INITRD, 0o444, 0, 0);
    expect(le64(&info, 8) > 0, "initrd motd size");
    expect(
        le32(&info, 16) == 0 && le32(&info, 20) == 0 && le32(&info, 24) == 0,
        "initrd timestamps must stay zero",
    );
    expect(le32(&info, 28) == 0, "initrd open refs");
    stat_ok(b"/bin/nano-cat", &mut info);
    expect_meta(&info, KIND_FILE, SOURCE_INITRD, 0o555, 0, 0);
    stat_ok(b"/etc", &mut info);
    expect_meta(&info, KIND_DIR, SOURCE_INITRD, 0o555, 0, 0);
    expect(stat_path(b"/missing", &mut info) == -1, "stat missing");
    expect(chmod(b"/etc/motd", 0o666) == -1, "chmod initrd denied");
    expect(chown(b"/bin/nano-cat", 1000, 1000) == -1, "chown initrd denied");
    expect(utimens(b"/etc/motd", 1_700_000_000) == -1, "utimens initrd denied");

    // Default policy table and root-only mount mutation.  The Phase 16
    // harness arms /bin with ro,noexec for its probe; the plain Phase 15-style
    // launch keeps the default ro,exec policy.
    let mut record = [0u8; 272];
    expect(mount_get(2, &mut record) == 0, "mount_get /bin");
    let bin_flags = record[1];
    expect(
        bin_flags == MNT_RDONLY || bin_flags == (MNT_RDONLY | MNT_NOEXEC),
        "unexpected /bin mount flags",
    );
    let noexec_armed = bin_flags & MNT_NOEXEC != 0;
    check_mount(0, b"/", FSTYPE_OVERLAY, 0, 1000, 1000, 0o644, 0o755);
    check_mount(1, b"/tmp", FSTYPE_TMPFS, MNT_NOEXEC, 1000, 1000, 0o666, 0o777);
    check_mount(2, b"/bin", FSTYPE_INITRD, bin_flags, 0, 0, 0o555, 0o755);
    expect(mount_get(3, &mut record) == -1, "mount_get out of range");
    expect(
        mount_apply(0, FSTYPE_OVERLAY, 0, 1000, 1000, 0o600, 0o700, b"/tmp") == -1,
        "ring-3 mount denied",
    );
    expect(
        mount_apply(1, 0, 0, 0, 0, 0, 0, b"/tmp") == -1,
        "ring-3 unmount denied",
    );
    check_mount(1, b"/tmp", FSTYPE_TMPFS, MNT_NOEXEC, 1000, 1000, 0o666, 0o777);

    // noexec policy blocks executable launch through all three spawn calls,
    // while /bin remains readable under its read-only policy.
    if noexec_armed {
        expect(
            syscall3(
                SYS_SPAWN_PATH,
                b"/bin/nano-helper".as_ptr() as u64,
                b"/bin/nano-helper".len() as u64,
                0,
            ) == -1,
            "noexec spawn_path denied",
        );
        expect(syscall3(SYS_SPAWN, 1, 0, 0) == -1, "noexec spawn denied");
        expect(spawnv(b"/bin/nano-helper\0\0", 0) == -1, "noexec spawnv denied");
    }
    let bin_fd = open(O_RDONLY, b"/bin/nano-helper");
    expect(bin_fd >= 3, "read-only exec entry readable");
    expect(close(bin_fd as u64) == 0, "close /bin/nano-helper");
    expect(open(O_WRONLY, b"/bin/nano-helper") == -1, "initrd write denied");

    // Root-owned fixture (installed by the Phase 16 harness): ring-3
    // (uid 1000) can read it but cannot write, chmod, utimens or chown it;
    // open refs are reported by stat.
    let fixture_present = stat_path(b"/root-owned", &mut info) == 0;
    if fixture_present {
        expect_meta(&info, KIND_FILE, SOURCE_TMPFS, 0o644, 0, 0);
        expect(le64(&info, 8) == 5, "fixture size");
        let fd = open(O_RDONLY, b"/root-owned");
        expect(fd >= 3, "open root-owned fixture");
        expect(
            stat_path(b"/root-owned", &mut info) == 0 && le32(&info, 28) == 1,
            "open refs reported by stat",
        );
        let mut tiny = [0u8; 8];
        expect(read(fd as u64, &mut tiny[..5]) == 5, "read root-owned fixture");
        expect(&tiny[..5] == b"root!", "fixture contents");
        expect(close(fd as u64) == 0, "close root-owned fixture");
        expect(
            stat_path(b"/root-owned", &mut info) == 0 && le32(&info, 28) == 0,
            "open refs cleared",
        );
        expect(open(O_WRONLY, b"/root-owned") == -1, "root-owned write denied");
        expect(open(O_RDWR, b"/root-owned") == -1, "root-owned rw denied");
        expect(chmod(b"/root-owned", 0o666) == -1, "chmod foreign denied");
        expect(utimens(b"/root-owned", 1_700_000_000) == -1, "utimens foreign denied");
        expect(chown(b"/root-owned", 1000, 1000) == -1, "chown denied for user");
        stat_ok(b"/root-owned", &mut info);
        expect_meta(&info, KIND_FILE, SOURCE_TMPFS, 0o644, 0, 0);
    }

    // Policy-derived creation under /tmp: 0777 directories, 0666 files,
    // owned by the creating uid/gid 1000.
    expect(mkdir(b"/tmp") == 0, "policy mkdir /tmp");
    stat_ok(b"/tmp", &mut info);
    expect_meta(&info, KIND_DIR, SOURCE_TMPFS, 0o777, 1000, 1000);
    expect(mkdir(b"/tmp/meta-dir") == 0, "policy mkdir meta-dir");
    stat_ok(b"/tmp/meta-dir", &mut info);
    expect_meta(&info, KIND_DIR, SOURCE_TMPFS, 0o777, 1000, 1000);
    let file = b"/tmp/meta-dir/file";
    let fd = open(O_RDWR | O_CREAT | O_TRUNC, file);
    expect(fd >= 3, "policy create file");
    expect(write(fd as u64, b"meta") == 4, "policy write file");
    expect(close(fd as u64) == 0, "policy close file");
    stat_ok(file, &mut info);
    expect_meta(&info, KIND_FILE, SOURCE_TMPFS, 0o666, 1000, 1000);
    expect(le64(&info, 8) == 4 && le32(&info, 28) == 0, "policy file size/refs");
    let created = le32(&info, 16);
    expect(utimens(file, 1_700_000_000) == 0, "utimens owned");
    stat_ok(file, &mut info);
    expect(
        le32(&info, 16) == created
            && le32(&info, 20) == 1_700_000_000
            && le32(&info, 24) == 1_700_000_000,
        "utimens updates atime/mtime only",
    );
    expect(utimens(file, 0) == -1, "utimens zero rejected");
    expect(chmod(file, 0o600) == 0, "chmod owned");
    expect(stat_path(file, &mut info) == 0 && le16(&info, 2) == 0o600, "chmod applied");
    expect(chmod(file, 0o1000) == -1, "chmod invalid mode");
    expect(stat_path(file, &mut info) == 0 && le16(&info, 2) == 0o600, "mode unchanged");

    // Mode bits gate open and O_TRUNC; chmod restores access.
    expect(chmod(file, 0o000) == 0, "chmod 0000");
    expect(open(O_RDONLY, file) == -1, "read denied at 0000");
    expect(open(O_WRONLY, file) == -1, "write denied at 0000");
    expect(open(O_RDWR, file) == -1, "rw denied at 0000");
    expect(chmod(file, 0o400) == 0, "chmod 0400");
    expect(open(O_WRONLY, file) == -1, "write denied at 0400");
    expect(open(O_WRONLY | O_TRUNC, file) == -1, "trunc denied at 0400");
    let fd = open(O_RDONLY, file);
    expect(fd >= 3, "read allowed at 0400");
    let mut data = [0u8; 8];
    expect(read(fd as u64, &mut data[..4]) == 4, "read 0400 content");
    expect(&data[..4] == b"meta", "0400 content intact");
    expect(close(fd as u64) == 0, "close 0400");
    expect(chmod(file, 0o666) == 0, "chmod restore 0666");

    // Directory bits gate creation, mkdir, unlink, rename and traversal.
    expect(chmod(b"/tmp/meta-dir", 0o500) == 0, "chmod dir 0500");
    expect(open(O_RDONLY | O_CREAT, b"/tmp/meta-dir/new") == -1, "create denied in 0500 dir");
    expect(open(O_WRONLY | O_CREAT, b"/tmp/meta-dir/new") == -1, "write create denied in 0500 dir");
    expect(mkdir(b"/tmp/meta-dir/sub") == -1, "mkdir denied in 0500 dir");
    expect(unlink(file) == -1, "unlink denied in 0500 dir");
    expect(rename(file, b"/tmp/meta-dir/moved") == -1, "rename denied in 0500 dir");
    expect(stat_path(file, &mut info) == 0 && le64(&info, 8) == 4, "file survives denied mutations");
    expect(chmod(b"/tmp/meta-dir", 0o777) == 0, "chmod dir restore 0777");
    expect(chmod(b"/tmp/meta-dir", 0o600) == 0, "chmod dir 0600");
    expect(stat_path(file, &mut info) == -1, "stat denied without dir exec");
    expect(open(O_RDONLY, file) == -1, "open denied without dir exec");
    expect(chmod(b"/tmp/meta-dir", 0o777) == 0, "chmod dir restore exec");

    // Expanded limits: 64-byte components, paths over 128 bytes and a file at
    // exactly 256 bytes; a 65-byte component and a 257-byte path are rejected.
    {
        let mut b1 = [0u8; 160];
        let mut b2 = [0u8; 160];
        let mut b3 = [0u8; 160];
        let n1 = compose_path(&[b"tmp", LONG64], &mut b1);
        let n2 = compose_path(&[b"tmp", LONG64, LONG64], &mut b2);
        let n3 = compose_path(&[b"tmp", LONG64, LONG64, b"leaf"], &mut b3);
        expect(n1 == 69 && n2 == 134 && n3 == 139, "long path lengths");
        expect(mkdir(&b1[..n1]) == 0, "mkdir 64-byte component");
        expect(mkdir(&b2[..n2]) == 0, "mkdir path over 128 bytes");
        let fd = open(O_RDWR | O_CREAT | O_TRUNC, &b3[..n3]);
        expect(fd >= 3, "create file over 128-byte path");
        expect(write(fd as u64, b"long") == 4, "write long-path file");
        expect(close(fd as u64) == 0, "close long-path file");
        stat_ok(&b3[..n3], &mut info);
        expect_meta(&info, KIND_FILE, SOURCE_TMPFS, 0o666, 1000, 1000);
        expect(le64(&info, 8) == 4, "long-path file size");
        expect(unlink(&b3[..n3]) == 0, "unlink long-path file");
        expect(rmdir(&b2[..n2]) == 0, "rmdir long nested dir");
        expect(rmdir(&b1[..n1]) == 0, "rmdir 64-byte dir");
    }
    {
        let name65 = [b'x'; 65];
        let mut b = [0u8; 80];
        let n = compose_path(&[b"tmp", &name65], &mut b);
        expect(n == 70, "65-byte path length");
        expect(mkdir(&b[..n]) == -1, "65-byte component mkdir rejected");
        expect(open(O_WRONLY | O_CREAT, &b[..n]) == -1, "65-byte component create rejected");
        expect(stat_path(&b[..n], &mut info) == -1, "65-byte component stat rejected");
    }
    {
        let c63 = &LONG64[..63];
        let mut d1 = [0u8; 256];
        let mut d2 = [0u8; 256];
        let mut d3 = [0u8; 256];
        let mut f256 = [0u8; 256];
        let mut too = [0u8; 264];
        let n1 = compose_path(&[c63], &mut d1);
        let n2 = compose_path(&[c63, c63], &mut d2);
        let n3 = compose_path(&[c63, c63, c63], &mut d3);
        let nf = compose_path(&[c63, c63, c63, c63], &mut f256);
        let nt = compose_path(&[c63, c63, c63, LONG64], &mut too);
        expect(n1 == 64 && n2 == 128 && n3 == 192 && nf == 256 && nt == 257, "boundary path lengths");
        expect(mkdir(&d1[..n1]) == 0, "mkdir 64 path");
        expect(mkdir(&d2[..n2]) == 0, "mkdir 128 path");
        expect(mkdir(&d3[..n3]) == 0, "mkdir 192 path");
        let fd = open(O_RDWR | O_CREAT | O_TRUNC, &f256[..nf]);
        expect(fd >= 3, "create at 256-byte path");
        expect(write(fd as u64, b"max") == 3, "write at 256-byte path");
        expect(close(fd as u64) == 0, "close 256-byte path");
        stat_ok(&f256[..nf], &mut info);
        expect(le64(&info, 8) == 3, "256-byte path size");
        expect(open(O_WRONLY | O_CREAT, &too[..nt]) == -1, "257-byte path create rejected");
        expect(mkdir(&too[..nt]) == -1, "257-byte path mkdir rejected");
        expect(stat_path(&too[..nt], &mut info) == -1, "257-byte path stat rejected");
        expect(unlink(&f256[..nf]) == 0, "unlink 256-byte file");
        expect(rmdir(&d3[..n3]) == 0, "rmdir 192 path");
        expect(rmdir(&d2[..n2]) == 0, "rmdir 128 path");
        expect(rmdir(&d1[..n1]) == 0, "rmdir 64 path");
    }

    // Snapshot save captures names, data, metadata and timestamps; restore is
    // rejected while a tmpfs descriptor is open, succeeds after close, keeps
    // the snapshot for reuse and fails after discard.
    expect(chmod(file, 0o640) == 0, "snapshot chmod setup");
    expect(utimens(file, 1_700_000_123) == 0, "snapshot utimens setup");
    let saved = snapshot_save();
    expect(saved > 16, "snapshot_save returns serialized length");
    let fd = open(O_RDWR | O_CREAT | O_TRUNC, b"/tmp/after-snap");
    expect(fd >= 3, "snapshot create later file");
    expect(write(fd as u64, b"after") == 5, "snapshot write later file");
    expect(close(fd as u64) == 0, "snapshot close later file");
    expect(chmod(file, 0o644) == 0, "snapshot chmod after save");
    expect(utimens(file, 1_700_000_999) == 0, "snapshot utimens after save");
    let hold = open(O_RDONLY, file);
    expect(hold >= 3, "snapshot hold open");
    expect(stat_path(file, &mut info) == 0 && le32(&info, 28) == 1, "snapshot open refs");
    expect(snapshot_restore() == -1, "restore blocked by open descriptor");
    expect(close(hold as u64) == 0, "snapshot close hold");
    expect(snapshot_restore() == 0, "snapshot restore");
    expect(stat_path(b"/tmp/after-snap", &mut info) == -1, "restore removes later file");
    stat_ok(file, &mut info);
    expect_meta(&info, KIND_FILE, SOURCE_TMPFS, 0o640, 1000, 1000);
    expect(le64(&info, 8) == 4, "restored size");
    expect(
        le32(&info, 16) == created
            && le32(&info, 20) == 1_700_000_123
            && le32(&info, 24) == 1_700_000_123,
        "restored timestamps",
    );
    let fd = open(O_RDONLY, file);
    expect(fd >= 3, "open restored file");
    let mut buf = [0u8; 8];
    let count = read(fd as u64, &mut buf[..8]);
    expect(count == 4 && &buf[..4] == b"meta", "restored contents");
    expect(close(fd as u64) == 0, "close restored file");
    expect(chmod(file, 0o666) == 0, "chmod before second restore");
    expect(snapshot_restore() == 0, "snapshot reusable");
    expect(stat_path(file, &mut info) == 0 && le16(&info, 2) == 0o640, "second restore mode");
    expect(snapshot_discard() == 0, "snapshot discard");
    expect(snapshot_discard() == -1, "double discard rejected");
    expect(snapshot_restore() == -1, "restore after discard rejected");

    // Clean up the probe tree and the root-owned fixture.
    expect(unlink(file) == 0, "policy unlink file");
    expect(rmdir(b"/tmp/meta-dir") == 0, "policy rmdir meta-dir");
    expect(rmdir(b"/tmp") == 0, "policy rmdir tmp");
    if fixture_present {
        expect(unlink(b"/root-owned") == 0, "unlink root-owned fixture");
    }
    write_str("  [cat] policy: metadata, mounts, permissions, 64/256 limits, snapshot ok\r\n");
}

fn check_startup(startup: &Startup) {
    expect(startup.argc() >= 1, "startup argc");
    expect(
        startup.arg(0) == Some(&b"/bin/nano-cat"[..]),
        "startup argv[0]",
    );
    expect(startup.env_count() == 4, "startup env count");
    expect(
        startup.env_get(b"OS") == Some(&b"Nano OS"[..]),
        "startup OS",
    );
    expect(
        startup.env_get(b"VERSION") == Some(&b"0.29.0"[..]),
        "startup VERSION",
    );
    expect(
        startup.env_get(b"PATH") == Some(&b"/bin"[..]),
        "startup PATH",
    );
    expect(
        startup.env_get(b"ARCH") == Some(expected_arch()),
        "startup ARCH",
    );
    expect(startup.env_get(b"MISSING").is_none(), "startup missing env");
}

fn check_initrd() {
    let path = b"/etc/motd";
    let fd = open(O_RDONLY, path);
    expect(fd >= 3, "open /etc/motd");
    let fd = fd as u64;
    let mut buffer = [0u8; 160];
    let count = read(fd, &mut buffer);
    expect(count > 0 && (count as usize) < buffer.len(), "read /etc/motd");
    expect(read(fd, &mut buffer[..8]) == 0, "read did not reach EOF");
    expect(close(fd) == 0, "close /etc/motd");
    let length = count as usize;
    expect(
        buffer[..length].starts_with(b"Nano OS 0.29.0 initrd"),
        "unexpected /etc/motd contents",
    );

    // Negative checks against the immutable initrd.
    expect(open(O_RDONLY, b"/bin/missing") == -1, "missing open");
    expect(open(O_WRONLY, path) == -1, "writable initrd open");
    expect(open(O_RDONLY | O_TRUNC, path) == -1, "initrd truncate open");
    expect(open(O_RDONLY | O_APPEND, path) == -1, "initrd append open");
    expect(unlink(path) == -1, "unlink initrd");
    expect(open(0x40, path) == -1, "unknown open flag");
    expect(read(99, &mut buffer[..4]) == -1, "bad read fd");
    expect(close(99) == -1, "bad close fd");
    expect(seek(99, 0, SEEK_SET) == -1, "bad seek fd");
    expect(write(99, b"x") == -1, "bad write fd");

    write_str("  [cat] /etc/motd: ");
    write_bytes(&buffer[..length]);
}

fn check_tmpfs() {
    let nested = b"/tmp/cat-dir/sub/probe";
    let _ = unlink(nested);

    // Heap-backed directories: canonical paths, duplicates, missing parents
    // and immutable initrd directories/entries are rejected.
    expect(mkdir(b"/tmp") == 0, "tmpfs mkdir /tmp");
    expect(mkdir(b"/tmp") == -1, "tmpfs mkdir duplicate");
    expect(mkdir(b"/tmp/cat-dir") == 0, "tmpfs mkdir cat-dir");
    expect(mkdir(b"/tmp/cat-dir/sub") == 0, "tmpfs mkdir sub");
    expect(mkdir(b"/tmp/cat-empty") == 0, "tmpfs mkdir cat-empty");
    expect(mkdir(b"/tmp/missing/child") == -1, "tmpfs mkdir missing parent");
    expect(mkdir(b"/etc") == -1, "tmpfs mkdir initrd dir");
    expect(mkdir(b"/bin") == -1, "tmpfs mkdir initrd bin dir");
    expect(mkdir(b"/etc/motd") == -1, "tmpfs mkdir initrd file");
    expect(mkdir(b"relative") == -1, "tmpfs mkdir relative path");
    expect(mkdir(b"/tmp/") == -1, "tmpfs mkdir trailing slash");
    expect(mkdir(b"/tmp/./x") == -1, "tmpfs mkdir dot component");
    expect(mkdir(b"/tmp/../x") == -1, "tmpfs mkdir dotdot component");
    expect(mkdir(b"/") == -1, "tmpfs mkdir root");
    expect(open(O_RDONLY, b"/tmp/cat-dir") == -1, "open directory as file");
    expect(unlink(b"/tmp/cat-dir") == -1, "unlink directory");
    expect(rmdir(b"/") == -1, "rmdir root");
    expect(rmdir(b"/etc") == -1, "rmdir initrd dir");
    expect(rmdir(b"/tmp/missing") == -1, "rmdir missing");
    expect(rmdir(b"/tmp/cat-dir") == -1, "rmdir non-empty");
    expect(rmdir(b"/tmp/cat-empty") == 0, "rmdir empty");
    expect(rmdir(b"/tmp/cat-empty") == -1, "rmdir twice");

    let fd = open(O_RDWR | O_CREAT | O_TRUNC, nested);
    expect(fd >= 3, "tmpfs create nested");
    let fd = fd as u64;
    expect(write(fd, b"hello tmpfs") == 11, "tmpfs write");
    expect(seek(fd, 0, SEEK_SET) == 0, "tmpfs seek start");
    let mut data = [0u8; 64];
    expect(read(fd, &mut data[..11]) == 11, "tmpfs read back");
    expect(&data[..11] == b"hello tmpfs", "tmpfs contents");

    // SEEK_END relative overwrite, then grow past the old 512-byte cap.
    expect(seek(fd, -5, SEEK_END) == 6, "tmpfs seek end-relative");
    expect(write(fd, b"WORLD") == 5, "tmpfs overwrite");
    expect(seek(fd, 0, SEEK_END) == 11, "tmpfs length after overwrite");
    expect(seek(fd, 500, SEEK_SET) == 500, "tmpfs seek past end");
    let tail = [0x41u8; 20];
    expect(write(fd, &tail) == 20, "tmpfs grow past 512 B");
    expect(seek(fd, 0, SEEK_END) == 520, "tmpfs length 520");
    expect(seek(fd, 100, SEEK_SET) == 100, "tmpfs seek gap");
    let gap = read(fd, &mut data[..4]);
    expect(gap == 4 && data[..4].iter().all(|&byte| byte == 0), "tmpfs zero gap");

    // 64 KiB cap: of a 10-byte write at offset 65530 only 6 bytes fit, and a
    // write at the cap stores nothing.
    expect(seek(fd, 65530, SEEK_SET) == 65530, "tmpfs seek near 64 KiB cap");
    expect(write(fd, &[0x42u8; 10]) == 6, "tmpfs 64 KiB truncation");
    expect(seek(fd, 0, SEEK_END) == 65536, "tmpfs length at 64 KiB");
    expect(write(fd, b"X") == 0, "tmpfs full write");
    expect(seek(fd, 65536, SEEK_SET) == 65536, "tmpfs seek to cap");
    expect(seek(fd, 65537, SEEK_SET) == -1, "tmpfs seek past 64 KiB cap");
    expect(seek(fd, -1, SEEK_SET) == -1, "tmpfs seek before start");
    expect(seek(fd, 0, 7) == -1, "tmpfs bad whence");

    // SEEK_CUR and readback of head, zero gap and truncated tail.
    expect(seek(fd, 0, SEEK_SET) == 0, "tmpfs rewind");
    expect(read(fd, &mut data[..11]) == 11, "tmpfs head");
    expect(&data[..11] == b"hello WORLD", "tmpfs head contents");
    expect(seek(fd, 5, SEEK_CUR) == 16, "tmpfs seek relative");
    expect(seek(fd, 500, SEEK_SET) == 500, "tmpfs seek tail");
    let mut twenty = [0u8; 20];
    expect(read(fd, &mut twenty) == 20, "tmpfs tail read");
    expect(twenty.iter().all(|&byte| byte == 0x41), "tmpfs tail contents");
    expect(seek(fd, 65530, SEEK_SET) == 65530, "tmpfs seek tail at cap");
    let mut six = [0u8; 6];
    expect(read(fd, &mut six) == 6, "tmpfs cap tail read");
    expect(six.iter().all(|&byte| byte == 0x42), "tmpfs cap tail contents");
    expect(read(fd, &mut six[..1]) == 0, "tmpfs EOF at cap");
    expect(close(fd) == 0, "tmpfs close");

    // Reopen read-only: data persisted, and write is rejected.
    let fd = open(O_RDONLY, nested);
    expect(fd >= 3, "reopen tmpfs");
    let fd = fd as u64;
    let mut big = [0u8; 600];
    expect(seek(fd, 0, SEEK_SET) == 0, "persisted rewind");
    expect(read(fd, &mut big[..11]) == 11, "tmpfs persisted head read");
    expect(&big[..11] == b"hello WORLD", "tmpfs persisted head");
    expect(seek(fd, 500, SEEK_SET) == 500, "persisted seek tail");
    expect(read(fd, &mut big[..20]) == 20, "tmpfs persisted tail read");
    expect(&big[..20] == &tail[..], "tmpfs persisted tail");
    expect(seek(fd, 0, SEEK_END) == 65536, "tmpfs persisted length");
    expect(read(fd, &mut big[..8]) == 0, "tmpfs EOF");
    expect(write(fd, b"x") == -1, "write to read-only fd");
    expect(close(fd) == 0, "tmpfs close 2");

    // O_TRUNC empties the file on open; a write-only fd cannot be read.
    let fd = open(O_WRONLY | O_TRUNC, nested);
    expect(fd >= 3, "truncate open");
    let fd = fd as u64;
    expect(read(fd, &mut data[..4]) == -1, "read from write-only fd");
    expect(close(fd) == 0, "truncate close");
    let fd = open(O_RDONLY, nested);
    expect(fd >= 3, "reopen after truncate");
    let fd = fd as u64;
    expect(seek(fd, 0, SEEK_END) == 0, "truncated length");
    expect(read(fd, &mut data[..4]) == 0, "truncated EOF");
    expect(close(fd) == 0, "close after truncate");

    // O_APPEND always writes at the current end even after a seek.
    let fd = open(O_WRONLY | O_APPEND, nested);
    expect(fd >= 3, "append open");
    let fd = fd as u64;
    expect(write(fd, b"tail") == 4, "append write");
    expect(write(fd, b"-end") == 4, "append write 2");
    expect(close(fd) == 0, "append close");
    let fd = open(O_RDWR | O_APPEND, nested);
    expect(fd >= 3, "append rw open");
    let fd = fd as u64;
    expect(seek(fd, 0, SEEK_SET) == 0, "append seek");
    expect(write(fd, b"go") == 2, "append write 3");
    expect(seek(fd, 0, SEEK_SET) == 0, "append rewind");
    let length = read(fd, &mut data[..32]);
    expect(length == 10 && &data[..10] == b"tail-endgo", "append contents");
    expect(close(fd) == 0, "append close 2");

    // rename of a closed file and of a directory containing it.
    let renamed = b"/tmp/cat-dir/sub/renamed";
    expect(rename(nested, renamed) == 0, "rename file");
    expect(open(O_RDONLY, nested) == -1, "old name gone after rename");
    let fd = open(O_RDONLY, renamed);
    expect(fd >= 3, "open renamed");
    let fd = fd as u64;
    expect(seek(fd, 0, SEEK_SET) == 0, "renamed rewind");
    expect(read(fd, &mut data[..10]) == 10, "renamed read");
    expect(&data[..10] == b"tail-endgo", "renamed contents");
    expect(close(fd) == 0, "renamed close");
    expect(rename(b"/tmp/cat-dir/sub", b"/tmp/cat-dir/sub2") == 0, "rename directory");
    expect(open(O_RDONLY, renamed) == -1, "old dir name gone");
    let moved = b"/tmp/cat-dir/sub2/renamed";
    let fd = open(O_RDONLY, moved);
    expect(fd >= 3, "open moved");
    let fd = fd as u64;
    expect(seek(fd, 0, SEEK_SET) == 0, "moved rewind");
    expect(read(fd, &mut data[..10]) == 10, "moved read");
    expect(&data[..10] == b"tail-endgo", "moved contents");
    expect(close(fd) == 0, "moved close");

    // Negative renames: directory into its own subtree, over initrd entries,
    // and onto or from missing parents.
    expect(mkdir(b"/tmp/cat-dir/sub2/inner") == 0, "mkdir inner for cycle");
    expect(rename(b"/tmp/cat-dir/sub2", b"/tmp/cat-dir/sub2/inner/loop") == -1, "rename cycle");
    expect(rename(b"/tmp/cat-dir/sub2", b"/bin") == -1, "rename over initrd dir");
    expect(rename(b"/tmp/cat-dir/sub2", b"/etc") == -1, "rename over initrd etc");
    expect(rename(b"/etc/motd", b"/tmp/x") == -1, "rename initrd source");
    expect(rename(b"/tmp/missing", b"/tmp/x") == -1, "rename missing source");
    expect(rename(moved, b"/tmp/missing/dst") == -1, "rename missing dest parent");
    expect(rename(moved, b"/etc/motd") == -1, "rename over initrd file");

    // Rename into an initrd directory materialises the lower /etc directory;
    // removing the child prunes it again and initrd entries stay untouched.
    expect(rename(moved, b"/etc/cat-lower") == 0, "rename into lower dir");
    let fd = open(O_RDONLY, b"/etc/cat-lower");
    expect(fd >= 3, "open lower overlay file");
    let fd = fd as u64;
    expect(read(fd, &mut data[..10]) == 10, "lower overlay read");
    expect(&data[..10] == b"tail-endgo", "lower overlay contents");
    expect(close(fd) == 0, "lower overlay close");
    expect(unlink(b"/etc/cat-lower") == 0, "unlink lower overlay file");
    expect(rmdir(b"/etc") == -1, "rmdir initrd lower dir");
    expect(unlink(b"/etc/motd") == -1, "unlink initrd still rejected");
    expect(rmdir(b"/tmp/cat-dir/sub2/inner") == 0, "rmdir sub2 inner");
    expect(rmdir(b"/tmp/cat-dir/sub2") == 0, "rmdir emptied sub2");

    // Atomic replacement keeps descriptors on both inodes readable.
    let old_path = b"/tmp/cat-dir/old";
    let new_path = b"/tmp/cat-dir/new";
    let old_fd = open(O_RDWR | O_CREAT | O_TRUNC, old_path);
    expect(old_fd >= 3, "create old");
    let old_fd = old_fd as u64;
    expect(write(old_fd, b"old") == 3, "write old");
    let new_fd = open(O_RDWR | O_CREAT | O_TRUNC, new_path);
    expect(new_fd >= 3, "create new");
    let new_fd = new_fd as u64;
    expect(write(new_fd, b"new") == 3, "write new");
    expect(rename(new_path, old_path) == 0, "atomic replace");
    expect(open(O_RDONLY, new_path) == -1, "replaced name gone");
    expect(seek(old_fd, 0, SEEK_SET) == 0, "old fd rewind");
    expect(read(old_fd, &mut data[..3]) == 3 && &data[..3] == b"old", "old inode preserved");
    expect(seek(new_fd, 0, SEEK_SET) == 0, "new fd rewind");
    expect(read(new_fd, &mut data[..3]) == 3 && &data[..3] == b"new", "new inode readable");
    let current = open(O_RDONLY, old_path);
    expect(current >= 3, "open replaced target");
    let current = current as u64;
    expect(read(current, &mut data[..3]) == 3 && &data[..3] == b"new", "target is new inode");
    expect(close(current) == 0, "close replaced target");
    expect(close(new_fd) == 0, "close new fd");
    expect(close(old_fd) == 0, "close old fd");
    expect(unlink(old_path) == 0, "unlink replaced target");

    // Unlink while open: the name disappears immediately, both descriptors
    // keep sharing the inode, and the last close frees it.
    let linger = b"/tmp/cat-dir/linger";
    let fd_a = open(O_RDWR | O_CREAT | O_TRUNC, linger);
    expect(fd_a >= 3, "create linger");
    let fd_a = fd_a as u64;
    expect(write(fd_a, b"one") == 3, "write linger");
    let fd_b = open(O_RDONLY, linger);
    expect(fd_b >= 3, "second descriptor");
    let fd_b = fd_b as u64;
    expect(unlink(linger) == 0, "unlink open tmpfs file");
    expect(unlink(linger) == -1, "double unlink tmpfs file");
    expect(open(O_RDONLY, linger) == -1, "open after unlink");
    expect(seek(fd_b, 0, SEEK_SET) == 0, "unlinked fd rewind");
    expect(read(fd_b, &mut data[..3]) == 3 && &data[..3] == b"one", "unlinked fd read");
    expect(seek(fd_a, 0, SEEK_SET) == 0, "unlinked writer rewind");
    expect(write(fd_a, b"two") == 3, "unlinked writer write");
    expect(seek(fd_b, 0, SEEK_SET) == 0, "unlinked reader rewind 2");
    expect(read(fd_b, &mut data[..3]) == 3 && &data[..3] == b"two", "shared unlinked inode");
    expect(close(fd_a) == 0, "close first unlinked fd");
    expect(seek(fd_b, 0, SEEK_SET) == 0, "unlinked reader rewind 3");
    expect(read(fd_b, &mut data[..3]) == 3 && &data[..3] == b"two", "inode survives first close");
    expect(close(fd_b) == 0, "close last unlinked fd");

    // More files than the old fixed eight-slot table.
    let bulk: [&[u8]; 10] = [
        b"/tmp/cat-dir/b0",
        b"/tmp/cat-dir/b1",
        b"/tmp/cat-dir/b2",
        b"/tmp/cat-dir/b3",
        b"/tmp/cat-dir/b4",
        b"/tmp/cat-dir/b5",
        b"/tmp/cat-dir/b6",
        b"/tmp/cat-dir/b7",
        b"/tmp/cat-dir/b8",
        b"/tmp/cat-dir/b9",
    ];
    for path in bulk {
        let fd = open(O_WRONLY | O_CREAT | O_TRUNC, path);
        expect(fd >= 3, "bulk create");
        let fd = fd as u64;
        expect(write(fd, b"x") == 1, "bulk write");
        expect(close(fd) == 0, "bulk close");
    }
    for path in bulk {
        expect(unlink(path) == 0, "bulk unlink");
    }

    // Remove every directory again; the overlay must end empty.
    expect(rmdir(b"/tmp/cat-dir") == 0, "rmdir cat-dir after cleanup");
    expect(rmdir(b"/tmp") == 0, "rmdir tmp");
    expect(rmdir(b"/tmp") == -1, "rmdir tmp twice");
    expect(open(O_RDONLY, b"/tmp") == -1, "open removed tmp");

    write_str("  [cat] tmpfs: dirs, rename, atomic replace, open-unlinked fds, 64 KiB growth ok\r\n");
}

fn file_equals(path: &[u8], expected: &[u8]) -> bool {
    let fd = open(O_RDONLY, path);
    if fd < 3 {
        return false;
    }
    let mut buffer = [0u8; 128];
    let wanted = expected.len().min(buffer.len());
    let count = read(fd as u64, &mut buffer[..wanted]);
    let closed = close(fd as u64) == 0;
    closed && count == wanted as i64 && &buffer[..wanted] == expected
}

/// Phase 17 ring-3 probe: persistent store syscalls 34-39.  Formatting must
/// be denied; named snapshots are saved, verified (CRC32 + length), loaded over
/// the live tmpfs tree, checked, deleted and missing names rejected.  With no
/// disk all store operations are rejected cleanly.
fn check_store() {
    let mut status = [0u8; 64];
    expect(store_status(&mut status) == 0, "store status syscall");
    expect(le32(&status, 12) == 8, "store slot count");
    let present = status[0] == 1;
    let formatted = status[1] == 1;
    let initial_slots = le32(&status, 16);
    expect(store_format() == -1, "ring-3 store format denied");
    let mut proof = [0u8; 8];
    if !present {
        expect(store_save(b"cat-a") == -1, "no disk save rejected");
        expect(store_load(b"cat-a") == -1, "no disk load rejected");
        expect(store_verify(b"cat-a", &mut proof) == -1, "no disk verify rejected");
        expect(store_delete(b"cat-a") == -1, "no disk delete rejected");
        expect(store_save(b"") == -1, "empty name rejected");
        write_str("  [cat] store: no ATA disk, save/load/verify/delete rejected, format denied\r\n");
        return;
    }
    expect(formatted, "store must be formatted for the ring-3 probe");
    let long_name = [b'a'; 33];
    expect(store_save(b"") == -1, "empty store name rejected");
    expect(store_save(b"bad/name") == -1, "slash store name rejected");
    expect(store_save(b"bad name") == -1, "space store name rejected");
    expect(store_save(&long_name) == -1, "33-char store name rejected");
    expect(store_load(b"missing") == -1, "missing load rejected");
    expect(store_verify(b"missing", &mut proof) == -1, "missing verify rejected");
    expect(store_delete(b"missing") == -1, "missing delete rejected");

    let path_a = b"/cat-store-a";
    let path_b = b"/cat-store-b";
    let _ = unlink(path_a);
    let _ = unlink(path_b);

    // State A: only cat-store-a = "one".
    let fd = open(O_RDWR | O_CREAT | O_TRUNC, path_a);
    expect(fd >= 3, "store create a");
    let fd = fd as u64;
    expect(write(fd, b"one") == 3, "store write a");
    expect(close(fd) == 0, "store close a");
    expect(store_save(b"cat-a") > 16, "store save cat-a");

    // State B: cat-store-a = "two-a" and cat-store-b = "two-b".
    let fd = open(O_WRONLY | O_TRUNC, path_a);
    expect(fd >= 3, "store truncate a");
    let fd = fd as u64;
    expect(write(fd, b"two-a") == 5, "store rewrite a");
    expect(close(fd) == 0, "store close rewritten a");
    let fd = open(O_RDWR | O_CREAT | O_TRUNC, path_b);
    expect(fd >= 3, "store create b");
    let fd = fd as u64;
    expect(write(fd, b"two-b") == 5, "store write b");
    expect(close(fd) == 0, "store close b");
    expect(store_save(b"cat-b") > 16, "store save cat-b");

    let mut proof_a = [0u8; 8];
    let mut proof_b = [0u8; 8];
    expect(store_verify(b"cat-a", &mut proof_a) == 0, "verify cat-a");
    expect(store_verify(b"cat-b", &mut proof_b) == 0, "verify cat-b");
    expect(le32(&proof_a, 4) > 16 && le32(&proof_b, 4) > 16, "verified lengths");
    expect(le32(&proof_a, 0) != le32(&proof_b, 0), "distinct payload CRCs");

    expect(store_load(b"cat-a") == 0, "load cat-a");
    expect(file_equals(path_a, b"one"), "restored state A file a");
    expect(open(O_RDONLY, path_b) == -1, "restored state A removes b");
    expect(store_verify(b"cat-a", &mut proof) == 0, "re-verify cat-a");

    expect(store_load(b"cat-b") == 0, "load cat-b");
    expect(
        file_equals(path_a, b"two-a") && file_equals(path_b, b"two-b"),
        "restored state B files",
    );

    expect(store_delete(b"cat-a") == 0, "delete cat-a");
    expect(store_delete(b"cat-b") == 0, "delete cat-b");
    expect(store_delete(b"cat-a") == -1, "double delete rejected");
    expect(store_load(b"cat-a") == -1, "load deleted rejected");
    expect(store_verify(b"cat-a", &mut proof) == -1, "verify deleted rejected");

    expect(unlink(path_a) == 0 && unlink(path_b) == 0, "store cleanup files");
    expect(store_status(&mut status) == 0, "final store status");
    expect(le32(&status, 16) == initial_slots, "deleted slots freed");
    write_str("  [cat] store: ATA PIO, CRC32 + structure, 2 named snapshots saved/verified/loaded, missing rejected, deletes ok, format denied\r\n");
}

fn check_heap() {
    // Grow the private user heap by three pages and check zero fill plus a
    // cross-page pattern.
    let base = current_brk();
    expect(base > 0 && (base as u64 & 0xfff) == 0, "brk query");
    let base = base as u64;
    let target = base + 3 * PAGE_SIZE;
    expect(brk(target) == target as i64, "brk grow");
    let base_address = base as usize;
    let offsets = [0usize, PAGE_SIZE as usize, (2 * PAGE_SIZE) as usize];
    let patterns = [0xA5u8, 0x5Au8, 0xC3u8];
    for index in 0..3 {
        let pointer = (base_address + offsets[index]) as *const u8;
        expect(unsafe { core::ptr::read_volatile(pointer) } == 0, "new heap page was not zeroed");
    }
    for index in 0..3 {
        let pointer = (base_address + offsets[index]) as *mut u8;
        unsafe {
            core::ptr::write_volatile(pointer, patterns[index]);
        }
    }
    let last = (target - 1) as *mut u8;
    unsafe {
        core::ptr::write_volatile(last, 0x3C);
    }
    for index in 0..3 {
        let pointer = (base_address + offsets[index]) as *const u8;
        expect(unsafe { core::ptr::read_volatile(pointer) } == patterns[index], "heap pattern mismatch");
    }
    expect(unsafe { core::ptr::read_volatile(last) } == 0x3C, "heap last byte mismatch");
    expect(brk(base + 4 * 1024 * 1024) == -1, "out-of-range brk accepted");

    // Shrink releases the three pages; growing again maps fresh zeroed frames.
    expect(brk(base) == base as i64, "brk shrink");
    expect(current_brk() == base as i64, "brk query after shrink");
    let one = base + PAGE_SIZE;
    expect(brk(one) == one as i64, "brk regrow");
    let first_byte = base_address as *const u8;
    expect(unsafe { core::ptr::read_volatile(first_byte) } == 0, "regrown page was not zeroed");
    unsafe {
        core::ptr::write_volatile(first_byte as *mut u8, 0x7E);
    }
    expect(unsafe { core::ptr::read_volatile(first_byte) } == 0x7E, "regrown write");
    expect(brk(base) == base as i64, "brk shrink 2");
    expect(current_brk() == base as i64, "brk query after second shrink");

    write_str("  [cat] heap: grew 3 pages at ");
    write_hex(base);
    write_str(", zeroed and pattern ok; shrink/regrow ok\r\n");
}

/// General runtime allocator: first fit, splitting, coalescing, move-on-grow
/// and in-place realloc, invalid free rejection, page release and a 64-block
/// mixed-size stress pass.
fn check_allocator() {
    let base_value = current_brk();
    expect(
        base_value > 0 && (base_value as u64 & 0xfff) == 0,
        "allocator brk query",
    );
    let base = base_value as u64;
    let mut heap = match Heap::new() {
        Some(heap) => heap,
        None => fail("heap allocator init"),
    };

    let first = match heap.alloc(128, 16) {
        Some(pointer) => pointer,
        None => fail("heap alloc 128"),
    };
    expect((first as usize & 15) == 0, "heap first alignment");
    let second = match heap.alloc(2048, 8) {
        Some(pointer) => pointer,
        None => fail("heap alloc 2048"),
    };
    expect((second as usize & 7) == 0, "heap second alignment");
    expect(second as usize >= first as usize + 128, "heap overlap");
    unsafe {
        core::ptr::write_volatile(first, 0x11);
        core::ptr::write_volatile(first.add(127), 0x22);
        core::ptr::write_volatile(second.add(2047), 0x33);
    }

    // Invalid frees: interior pointer, misaligned pointer and null.
    expect(!heap.free(unsafe { second.add(16) }), "interior free accepted");
    expect(!heap.free(unsafe { first.add(1) }), "misaligned free accepted");
    expect(!heap.free(core::ptr::null_mut()), "null free accepted");

    // The used second block forces realloc to move; then shrink in place.
    let grown = match heap.realloc(first, 300) {
        Some(pointer) => pointer,
        None => fail("heap realloc grow"),
    };
    expect(grown != first, "realloc grow did not move past the used block");
    expect((grown as usize & 15) == 0, "heap grown alignment");
    expect(unsafe { core::ptr::read_volatile(grown) } == 0x11, "heap grow head");
    expect(unsafe { core::ptr::read_volatile(grown.add(127)) } == 0x22, "heap grow tail");
    expect(unsafe { core::ptr::read_volatile(second.add(2047)) } == 0x33, "heap second marker");
    let shrunk = match heap.realloc(grown, 64) {
        Some(pointer) => pointer,
        None => fail("heap realloc shrink"),
    };
    expect(shrunk == grown, "realloc shrink moved the block");
    expect(unsafe { core::ptr::read_volatile(shrunk) } == 0x11, "heap shrink head");
    unsafe {
        core::ptr::write_volatile(shrunk, 0x7E);
    }
    expect(heap.free(second), "free second");
    expect(heap.free(shrunk), "free shrunk");
    expect(!heap.free(shrunk), "double free accepted");
    expect(heap.live_blocks() == 0 && heap.bytes_in_use() == 0, "allocator leak");
    expect(
        heap.brk_end() == base && current_brk() == base as i64,
        "allocator pages not released",
    );

    // First fit reuses a freed middle block after splitting off a tail.
    let block_a = match heap.alloc(100, 16) {
        Some(pointer) => pointer,
        None => fail("heap alloc a"),
    };
    let block_b = match heap.alloc(100, 16) {
        Some(pointer) => pointer,
        None => fail("heap alloc b"),
    };
    let block_c = match heap.alloc(100, 16) {
        Some(pointer) => pointer,
        None => fail("heap alloc c"),
    };
    expect(heap.free(block_b), "free middle block");
    let reused = match heap.alloc(80, 16) {
        Some(pointer) => pointer,
        None => fail("heap alloc reused"),
    };
    expect(reused == block_b, "first-fit did not reuse the middle block");
    expect(unsafe { core::ptr::read_volatile(reused.add(79)) } == 0, "reused memory not zero");
    unsafe {
        core::ptr::write_volatile(reused, 0x44);
    }
    expect(heap.free(reused), "free reused");
    expect(heap.free(block_c), "free block c");
    expect(heap.free(block_a), "free block a");
    expect(heap.live_blocks() == 0, "coalesce leak");
    expect(
        heap.brk_end() == base && current_brk() == base as i64,
        "coalesce pages not released",
    );

    // Realloc grows in place into an adjacent freed block.
    let in_place = match heap.alloc(64, 16) {
        Some(pointer) => pointer,
        None => fail("heap alloc in-place"),
    };
    let next_block = match heap.alloc(64, 16) {
        Some(pointer) => pointer,
        None => fail("heap alloc next"),
    };
    unsafe {
        core::ptr::write_volatile(in_place, 0x51);
        core::ptr::write_volatile(next_block, 0x62);
    }
    expect(heap.free(next_block), "free next block");
    let regrown = match heap.realloc(in_place, 128) {
        Some(pointer) => pointer,
        None => fail("heap realloc in place"),
    };
    expect(regrown == in_place, "realloc did not grow into the free neighbor");
    expect(unsafe { core::ptr::read_volatile(regrown) } == 0x51, "in-place grow lost data");
    unsafe {
        core::ptr::write_volatile(regrown.add(127), 0x73);
    }
    expect(heap.free(regrown), "free in-place grown");
    expect(
        heap.brk_end() == base && current_brk() == base as i64,
        "in-place pages not released",
    );

    // Mixed-size stress: 64 blocks, free half, check survivors, free the rest.
    let mut pointers = [core::ptr::null_mut::<u8>(); 64];
    let mut sizes = [0usize; 64];
    for index in 0..64 {
        let size = 16 + (index % 7) * 24;
        let pointer = match heap.alloc(size, 16) {
            Some(pointer) => pointer,
            None => fail("stress alloc"),
        };
        expect((pointer as usize & 15) == 0, "stress alignment");
        unsafe {
            core::ptr::write_volatile(pointer, (index as u8).wrapping_add(1));
            core::ptr::write_volatile(pointer.add(size - 1), 0xA0 | (index as u8 & 0x0F));
        }
        pointers[index] = pointer;
        sizes[index] = size;
    }
    for index in (0..64).step_by(2) {
        expect(heap.free(pointers[index]), "stress free even");
        pointers[index] = core::ptr::null_mut();
    }
    for index in 0..64 {
        if !pointers[index].is_null() {
            expect(
                unsafe { core::ptr::read_volatile(pointers[index]) }
                    == (index as u8).wrapping_add(1),
                "stress head marker",
            );
            expect(
                unsafe { core::ptr::read_volatile(pointers[index].add(sizes[index] - 1)) }
                    == (0xA0 | (index as u8 & 0x0F)),
                "stress tail marker",
            );
        }
    }
    for index in (1..64).step_by(2) {
        expect(heap.free(pointers[index]), "stress free odd");
        pointers[index] = core::ptr::null_mut();
    }
    expect(heap.live_blocks() == 0 && heap.bytes_in_use() == 0, "stress leak");
    expect(
        heap.brk_end() == base && current_brk() == base as i64,
        "stress pages not released",
    );

    write_str("  [cat] allocator: first-fit, coalesce, realloc, 64-block stress ok\r\n");
}

fn wait_for_child(child: i64) -> i64 {
    if child <= 0 {
        return -1;
    }
    let mut status = -1;
    let mut spins = 0u32;
    while spins < 400 {
        status = syscall3(SYS_WAIT_STATUS, child as u64, 0, 0);
        if status != -1 {
            break;
        }
        yield_now();
        spins += 1;
    }
    if status == -1 {
        return -1;
    }
    let reaped = syscall3(SYS_WAIT, child as u64, 0, 0);
    if reaped != status {
        return -1;
    }
    status
}

fn spawn_inherited(mode: &[u8], fd: u64, second: Option<u64>) -> i64 {
    let mut fd_text = [0u8; 20];
    let fd_len = format_u64(fd, &mut fd_text);
    if fd_len == 0 {
        return -1;
    }
    match second {
        Some(value) => {
            let mut second_text = [0u8; 20];
            let second_len = format_u64(value, &mut second_text);
            if second_len == 0 {
                return -1;
            }
            let args: [&[u8]; 4] = [
                &b"inherit"[..],
                mode,
                &fd_text[..fd_len],
                &second_text[..second_len],
            ];
            spawnv_args(b"/bin/nano-helper", &args)
        }
        None => {
            let args: [&[u8]; 3] = [&b"inherit"[..], mode, &fd_text[..fd_len]];
            spawnv_args(b"/bin/nano-helper", &args)
        }
    }
}

/// Phase 18 ring-3 probe: shared open-file descriptions and descriptor
/// inheritance.  Exercises dup/dup2/fcntl, shared offsets and tmpfs retains,
/// descriptor table limits, initrd sharing, spawn inheritance of offsets,
/// an unlinked inode kept alive by an inherited descriptor after the parent
/// closes it, and close-on-spawn exclusion.
fn check_descriptors() {
    let mut info = [0u8; 32];
    let mut buffer = [0u8; 64];

    let tmp_existed = stat_path(b"/tmp", &mut info) == 0;
    if !tmp_existed {
        expect(mkdir(b"/tmp") == 0, "fd probe mkdir /tmp");
    }

    // dup shares one description (and therefore one tmpfs retain) and offset.
    let path = b"/tmp/fd-a";
    let fd = open(O_RDWR | O_CREAT | O_TRUNC, path);
    expect(fd >= 3, "fd dup create");
    let fd = fd as u64;
    expect(write(fd, b"abcdef") == 6, "fd dup write");
    let dup_fd = dup(fd);
    expect(dup_fd >= 3 && dup_fd as u64 != fd, "dup returns new fd");
    let dup_fd = dup_fd as u64;
    expect(fcntl(dup_fd, F_GETFD, 0) == 0, "dup clears cloexec");
    expect(fcntl(fd, F_GETFL, 0) == O_RDWR as i64, "fcntl getfl");
    stat_ok(path, &mut info);
    expect(le32(&info, 28) == 1, "dup shares one tmpfs retain");
    expect(seek(dup_fd, 3, SEEK_SET) == 3, "dup seek");
    expect(
        read(fd, &mut buffer[..2]) == 2 && &buffer[..2] == b"de",
        "dup shared offset read",
    );
    expect(write(dup_fd, b"XY") == 2, "dup shared offset write");
    expect(read(fd, &mut buffer[..1]) == 0, "dup eof at shared offset");
    expect(fcntl(fd, F_SETFD, FD_CLOEXEC) == 0, "fcntl set cloexec");
    expect(
        fcntl(fd, F_GETFD, 0) == FD_CLOEXEC as i64,
        "fcntl get cloexec",
    );
    expect(fcntl(dup_fd, F_GETFD, 0) == 0, "dup does not copy cloexec");
    let extra = dup(fd);
    expect(extra >= 3, "dup with cloexec set");
    let extra = extra as u64;
    expect(fcntl(extra, F_GETFD, 0) == 0, "new dup cloexec clear");
    expect(close(extra) == 0, "close extra dup");
    expect(fcntl(fd, F_SETFD, 0) == 0, "fcntl clear cloexec");
    expect(seek(fd, 0, SEEK_SET) == 0, "rewind shared fd");
    expect(
        read(fd, &mut buffer[..7]) == 7 && &buffer[..7] == b"abcdeXY",
        "dup shared content",
    );

    // dup2 replaces a target descriptor and closes its old description.
    let path_b = b"/tmp/fd-b";
    let other = open(O_RDWR | O_CREAT | O_TRUNC, path_b);
    expect(other >= 3, "dup2 create target");
    let other = other as u64;
    expect(write(other, b"zzz") == 3, "dup2 target write");
    stat_ok(path_b, &mut info);
    expect(le32(&info, 28) == 1, "dup2 target retained");
    expect(dup2(fd, other) == other as i64, "dup2 replace target");
    stat_ok(path_b, &mut info);
    expect(le32(&info, 28) == 0, "dup2 closed old target description");
    expect(seek(other, 0, SEEK_SET) == 0, "dup2 target shares offset");
    expect(
        read(other, &mut buffer[..2]) == 2 && &buffer[..2] == b"ab",
        "dup2 target reads source",
    );
    expect(fcntl(fd, F_SETFD, FD_CLOEXEC) == 0, "cloexec before self dup2");
    expect(dup2(fd, fd) == fd as i64, "dup2 self");
    expect(
        fcntl(fd, F_GETFD, 0) == FD_CLOEXEC as i64,
        "dup2 self preserves cloexec",
    );
    expect(fcntl(fd, F_SETFD, 0) == 0, "clear cloexec after self dup2");
    // An invalid source must leave the destination open and unchanged.
    expect(dup2(99, other) == -1, "dup2 invalid source rejected");
    expect(
        fcntl(other, F_GETFL, 0) == O_RDWR as i64,
        "dup2 invalid source keeps target",
    );
    expect(dup2(fd, 2) == -1, "dup2 stdio target rejected");
    expect(dup2(fd, 11) == -1, "dup2 out of range target rejected");
    let extra = dup(fd);
    expect(extra >= 3, "dup after invalid dup2");
    expect(close(extra as u64) == 0, "close dup after invalid dup2");
    expect(dup(99) == -1, "dup invalid fd rejected");
    expect(dup(1) == -1, "dup console fd rejected");
    expect(fcntl(99, F_GETFD, 0) == -1, "fcntl invalid fd rejected");
    expect(fcntl(fd, 99, 0) == -1, "fcntl invalid command rejected");
    expect(fcntl(fd, F_SETFD, 2) == -1, "fcntl invalid cloexec bits rejected");
    expect(close(dup_fd) == 0, "close dup fd");
    expect(close(other) == 0, "close dup2 target");
    expect(close(fd) == 0, "close origin fd");
    stat_ok(path, &mut info);
    expect(le32(&info, 28) == 0, "all shared descriptors released");
    expect(unlink(path) == 0, "unlink fd-a");
    expect(unlink(path_b) == 0, "unlink fd-b");

    // Descriptor table limit: eight open fds (3..10), a ninth open and dup fail.
    let fill = b"/tmp/fd-fill";
    let fill_create = open(O_RDWR | O_CREAT | O_TRUNC, fill);
    expect(fill_create >= 3, "fill create");
    expect(close(fill_create as u64) == 0, "fill close create");
    let mut fds = [0u64; 8];
    for slot in 0..8 {
        let value = open(O_RDONLY, fill);
        expect(value == 3 + slot as i64, "fill descriptor number");
        fds[slot] = value as u64;
    }
    expect(open(O_RDONLY, fill) == -1, "ninth open rejected");
    expect(dup(fds[0]) == -1, "dup rejected when table full");
    expect(close(fds[7]) == 0, "fill close last");
    let reused = dup(fds[0]);
    expect(reused == 10, "dup reuses freed fd 10");
    expect(close(reused as u64) == 0, "close reused dup");
    for slot in 0..7 {
        expect(close(fds[slot]) == 0, "fill close descriptor");
    }
    stat_ok(fill, &mut info);
    expect(le32(&info, 28) == 0, "fill descriptors released");
    expect(unlink(fill) == 0, "unlink fill");

    // An initrd descriptor can be duplicated and survives closing the original.
    let motd = open(O_RDONLY, b"/etc/motd");
    expect(motd >= 3, "initrd dup open");
    let motd = motd as u64;
    let motd_dup = dup(motd);
    expect(motd_dup >= 3, "initrd dup");
    let motd_dup = motd_dup as u64;
    expect(
        read(motd, &mut buffer[..4]) == 4 && &buffer[..4] == b"Nano",
        "initrd dup first read",
    );
    expect(
        read(motd_dup, &mut buffer[..4]) == 4 && &buffer[..4] == b" OS ",
        "initrd dup shared offset",
    );
    expect(seek(motd_dup, 0, SEEK_SET) == 0, "initrd dup rewind");
    expect(close(motd) == 0, "initrd close original");
    expect(
        read(motd_dup, &mut buffer[..8]) == 8 && &buffer[..8] == b"Nano OS ",
        "initrd dup survives original close",
    );
    expect(fcntl(motd_dup, F_GETFL, 0) == O_RDONLY as i64, "initrd getfl");
    expect(close(motd_dup) == 0, "initrd close dup");

    // Spawn inheritance shares the offset with the child, which moves it.
    let shared_path = b"/tmp/fd-shared";
    let shared_fd = open(O_RDWR | O_CREAT | O_TRUNC, shared_path);
    expect(shared_fd >= 3, "inherit shared create");
    let shared_fd = shared_fd as u64;
    expect(write(shared_fd, b"abcdef") == 6, "inherit shared write");
    let child = spawn_inherited(b"shared", shared_fd, None);
    let status = wait_for_child(child);
    expect(status == 3, "inherit shared child status");
    expect(
        read(shared_fd, &mut buffer[..1]) == 0,
        "inherit shared offset moved",
    );
    expect(seek(shared_fd, 0, SEEK_SET) == 0, "inherit shared rewind");
    expect(
        read(shared_fd, &mut buffer[..6]) == 6 && &buffer[..6] == b"abcdXY",
        "inherit shared content",
    );
    expect(close(shared_fd) == 0, "inherit shared close");
    stat_ok(shared_path, &mut info);
    expect(le32(&info, 28) == 0, "inherit shared released");
    expect(unlink(shared_path) == 0, "unlink shared");

    // An inherited descriptor keeps an unlinked inode alive after the parent
    // unlinks it and closes its own descriptor.
    let unlinked_path = b"/tmp/fd-unlinked";
    let unlinked_fd = open(O_RDWR | O_CREAT | O_TRUNC, unlinked_path);
    expect(unlinked_fd >= 3, "inherit unlinked create");
    let unlinked_fd = unlinked_fd as u64;
    expect(write(unlinked_fd, b"ghost") == 5, "inherit unlinked write");
    let child = spawn_inherited(b"unlinked", unlinked_fd, None);
    expect(child > 0, "inherit unlinked spawn");
    expect(unlink(unlinked_path) == 0, "inherit unlinked unlink");
    expect(close(unlinked_fd) == 0, "inherit unlinked parent close");
    let status = wait_for_child(child);
    expect(status == 3, "inherit unlinked child status");
    expect(stat_path(unlinked_path, &mut info) == -1, "unlinked path gone");
    expect(open(O_RDONLY, unlinked_path) == -1, "unlinked open gone");

    // A close-on-spawn descriptor is skipped while its sibling is inherited.
    let clo_open_path = b"/tmp/fd-clo-open";
    let clo_closed_path = b"/tmp/fd-clo-closed";
    let fd_open = open(O_RDWR | O_CREAT | O_TRUNC, clo_open_path);
    expect(fd_open >= 3, "cloexec open descriptor");
    let fd_open = fd_open as u64;
    expect(write(fd_open, b"open") == 4, "cloexec open write");
    let fd_closed = open(O_RDWR | O_CREAT | O_TRUNC, clo_closed_path);
    expect(fd_closed >= 3, "cloexec closed descriptor");
    let fd_closed = fd_closed as u64;
    expect(write(fd_closed, b"shut") == 4, "cloexec closed write");
    expect(fcntl(fd_closed, F_SETFD, FD_CLOEXEC) == 0, "mark cloexec");
    let child = spawn_inherited(b"cloexec", fd_open, Some(fd_closed));
    let status = wait_for_child(child);
    expect(status == 3, "cloexec child status");
    expect(
        fcntl(fd_closed, F_GETFD, 0) == FD_CLOEXEC as i64,
        "parent cloexec preserved",
    );
    expect(fcntl(fd_open, F_GETFD, 0) == 0, "parent open flag clear");
    expect(close(fd_open) == 0, "cloexec close open");
    expect(close(fd_closed) == 0, "cloexec close closed");
    expect(unlink(clo_open_path) == 0, "cloexec unlink open");
    expect(unlink(clo_closed_path) == 0, "cloexec unlink closed");
    if !tmp_existed {
        expect(rmdir(b"/tmp") == 0, "fd probe rmdir /tmp");
    }

    write_str("  [cat] fds: shared descriptions, dup/dup2/fcntl, spawn inheritance, cloexec, 8-fd limit ok\r\n");
}

/// Writable data page used by the `fork` probe to prove that the child's
/// deep-copied address space is private in both directions.
static mut FORK_MARKER: u32 = 0x1111_2222;

fn fork_marker() -> u32 {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(FORK_MARKER)) }
}

fn set_fork_marker(value: u32) {
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!(FORK_MARKER), value);
    }
}

/// Phase 19 ring-3 probe: `fork` deep-copies the user address space, returns
/// the child's tagged PID to the parent and 0 to the child, and shares open
/// file descriptions together with the close-on-exec flag.  Failed `exec`
/// calls leave the caller's memory, descriptors and flags intact; a successful
/// `exec` replaces the forked child's image and startup frame while preserving
/// its PID/parent link, closes close-on-exec descriptors and keeps the rest
/// with their shared offset.  The replacement `/bin/nano-helper` verifies the
/// PID, startup vectors, closed descriptor and surviving shared offset.
fn check_fork_exec() {
    let mut info = [0u8; 32];
    let mut buffer = [0u8; 64];

    let tmp_existed = stat_path(b"/tmp", &mut info) == 0;
    if !tmp_existed {
        expect(mkdir(b"/tmp") == 0, "forkexec mkdir /tmp");
    }

    // ---- fork 1: private address space, shared offset, cloexec inherited ----
    let path_a = b"/tmp/fork-a";
    let fd_a = open(O_RDWR | O_CREAT | O_TRUNC, path_a);
    expect(fd_a >= 3, "fork-a create");
    let fd_a = fd_a as u64;
    expect(write(fd_a, b"abcdef") == 6, "fork-a write");
    expect(fcntl(fd_a, F_SETFD, FD_CLOEXEC) == 0, "fork-a cloexec set");
    expect(seek(fd_a, 2, SEEK_SET) == 2, "fork-a seek");

    let initial_marker = 0x1357_9BDFu32;
    let child_marker = 0x2468_ACE0u32;
    let parent_marker = 0x0BAD_F00Du32;
    set_fork_marker(initial_marker);

    let pid1 = fork();
    if pid1 == 0 {
        let entered_ok = fork_marker() == initial_marker
            && fcntl(fd_a, F_GETFD, 0) == FD_CLOEXEC as i64
            && read(fd_a, &mut buffer[..2]) == 2
            && &buffer[..2] == b"cd";
        set_fork_marker(child_marker);
        if entered_ok && fork_marker() == child_marker {
            exit(12);
        }
        write_str("  [cat] fork child 1 FAILED\r\n");
        exit(21);
    }
    expect(pid1 > 0, "fork 1 returns child pid");
    let pid1 = pid1 as u64;
    set_fork_marker(parent_marker);
    let status1 = wait_for_child(pid1 as i64);
    expect(status1 == 12, "fork 1 child exit status");
    expect(fork_marker() == parent_marker, "fork isolates parent data page");
    expect(
        read(fd_a, &mut buffer[..2]) == 2 && &buffer[..2] == b"ef",
        "fork shares descriptor offset",
    );
    expect(seek(fd_a, 0, SEEK_CUR) == 6, "fork shared offset at eof");

    // ---- fork 2: failed exec keeps descriptors, flags and memory intact ----
    let child2_marker = 0x5555_AAAAu32;
    let pid2 = fork();
    if pid2 == 0 {
        set_fork_marker(child2_marker);
        let start_ok = fcntl(fd_a, F_GETFD, 0) == FD_CLOEXEC as i64
            && seek(fd_a, 0, SEEK_CUR) == 6;
        let first = execv(b"/bin/missing\0\0", 0) == -1
            && fcntl(fd_a, F_GETFD, 0) == FD_CLOEXEC as i64
            && fcntl(fd_a, F_GETFL, 0) == O_RDWR as i64
            && seek(fd_a, 0, SEEK_CUR) == 6
            && fork_marker() == child2_marker;
        let second = execv(b"/etc/motd\0\0", 11) == -1
            && fcntl(fd_a, F_GETFD, 0) == FD_CLOEXEC as i64
            && fcntl(fd_a, F_GETFL, 0) == O_RDWR as i64
            && seek(fd_a, 0, SEEK_CUR) == 6
            && fork_marker() == child2_marker;
        if start_ok && first && second && fork_marker() == child2_marker {
            exit(13);
        }
        write_str("  [cat] fork child 2 failed-exec rollback FAILED\r\n");
        exit(22);
    }
    expect(pid2 > 0, "fork 2 returns child pid");
    let status2 = wait_for_child(pid2);
    expect(status2 == 13, "fork 2 child exit status");
    expect(fork_marker() == parent_marker, "failed exec keeps parent data");
    expect(
        fcntl(fd_a, F_GETFD, 0) == FD_CLOEXEC as i64
            && fcntl(fd_a, F_GETFL, 0) == O_RDWR as i64
            && seek(fd_a, 0, SEEK_CUR) == 6,
        "failed exec keeps parent descriptor and flag",
    );
    expect(close(fd_a) == 0, "fork-a close");
    stat_ok(path_a, &mut info);
    expect(le32(&info, 28) == 0, "fork-a descriptor released");
    expect(unlink(path_a) == 0, "fork-a unlink");

    // ---- fork 3: successful exec in the child replaces image, keeps slot ----
    let path_b = b"/tmp/fork-keep";
    let path_c = b"/tmp/fork-close";
    let fd_b = open(O_RDWR | O_CREAT | O_TRUNC, path_b);
    expect(fd_b >= 3, "fork-keep create");
    let fd_b = fd_b as u64;
    expect(write(fd_b, b"abcdef") == 6, "fork-keep write");
    expect(seek(fd_b, 2, SEEK_SET) == 2, "fork-keep seek");
    expect(fcntl(fd_b, F_GETFD, 0) == 0, "fork-keep not cloexec");

    let pid3 = fork();
    if pid3 == 0 {
        if fcntl(fd_b, F_GETFD, 0) != 0 {
            write_str("  [cat] fork child 3 descriptor flag FAILED\r\n");
            exit(23);
        }
        let fd_c = open(O_RDWR | O_CREAT | O_TRUNC, path_c);
        if fd_c < 3 {
            write_str("  [cat] fork child 3 close target open FAILED\r\n");
            exit(24);
        }
        let fd_c = fd_c as u64;
        if write(fd_c, b"closed") != 6
            || fcntl(fd_c, F_SETFD, FD_CLOEXEC) != 0
            || fcntl(fd_c, F_GETFD, 0) != FD_CLOEXEC as i64
        {
            write_str("  [cat] fork child 3 cloexec setup FAILED\r\n");
            exit(25);
        }
        let pid = getpid();
        if pid <= 0 {
            write_str("  [cat] fork child 3 getpid FAILED\r\n");
            exit(26);
        }
        let mut pid_text = [0u8; 20];
        let mut closed_text = [0u8; 20];
        let mut kept_text = [0u8; 20];
        let pid_len = format_u64(pid as u64, &mut pid_text);
        let closed_len = format_u64(fd_c, &mut closed_text);
        let kept_len = format_u64(fd_b, &mut kept_text);
        if pid_len == 0 || closed_len == 0 || kept_len == 0 {
            write_str("  [cat] fork child 3 format FAILED\r\n");
            exit(27);
        }
        let args: [&[u8]; 4] = [
            &b"execprobe"[..],
            &pid_text[..pid_len],
            &closed_text[..closed_len],
            &kept_text[..kept_len],
        ];
        let _ = execv_args(b"/bin/nano-helper", &args, 4242);
        write_str("  [cat] fork child 3 exec returned unexpectedly\r\n");
        exit(28);
    }
    expect(pid3 > 0, "fork 3 returns child pid");
    let pid3 = pid3 as u64;
    let status3 = wait_for_child(pid3 as i64);
    expect(status3 == 10, "exec child status from nano-helper");
    expect(
        read(fd_b, &mut buffer[..2]) == 2 && &buffer[..2] == b"ef",
        "exec kept descriptor and shared offset",
    );

    // The keep-on-exec file was created by the child and survives; its
    // close-on-exec companion was closed by exec but remains in tmpfs.
    let c_fd = open(O_RDONLY, path_c);
    expect(c_fd >= 3, "fork-close reopen");
    let c_fd = c_fd as u64;
    expect(
        read(c_fd, &mut buffer[..6]) == 6 && &buffer[..6] == b"closed",
        "fork-close content",
    );
    expect(close(c_fd) == 0, "fork-close close");
    expect(close(fd_b) == 0, "fork-keep close parent");
    stat_ok(path_b, &mut info);
    expect(le32(&info, 28) == 0, "fork-keep descriptor released");
    expect(unlink(path_b) == 0, "fork-keep unlink");
    expect(unlink(path_c) == 0, "fork-close unlink");
    if !tmp_existed {
        expect(rmdir(b"/tmp") == 0, "forkexec rmdir /tmp");
    }
    write_str("  [cat] forkexec: deep-copied address spaces, shared descriptors, failed-exec rollback, exec replacement and cloexec ok\r\n");
}

fn all_value(bytes: &[u8], value: u8) -> bool {
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] != value {
            return false;
        }
        index += 1;
    }
    true
}

/// Phase 20 ring-3 probe: anonymous pipes with a bounded 1024-byte ring.
/// Exercises blocking reads/writes across `fork`, wake-ups on data and EOF,
/// partial/wrapping writes after a blocked ring-full writer, `O_NONBLOCK`
/// creation and `fcntl` `F_GETFL`/`F_SETFL` toggling, broken-pipe failures,
/// `PIPE_CLOEXEC` spawn exclusion and inherited pipe descriptors across spawn.
fn check_pipes() {
    let mut fds = [0u32; 2];
    let mut denied = [0u32; 2];
    let mut one = [0u8; 1];
    let mut buffer = [0u8; 1024];

    expect(
        syscall3(SYS_PIPE, 8, denied.as_mut_ptr() as u64, 0) == -1,
        "pipe invalid flags rejected",
    );
    expect(
        syscall3(SYS_PIPE, 0, 0, 0) == -1,
        "pipe invalid output rejected",
    );

    // ---- blocking read: forked writer sleeps, writes and exits (EOF) ----
    expect(pipe_flags(0, &mut fds) == 0, "pipe create");
    expect(fds[0] == 3 && fds[1] == 4, "pipe first fds 3 and 4");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    expect(
        fcntl(read_fd, F_GETFL, 0) == O_RDONLY as i64
            && fcntl(write_fd, F_GETFL, 0) == O_WRONLY as i64,
        "pipe access modes",
    );
    expect(
        fcntl(read_fd, F_GETFD, 0) == 0 && fcntl(write_fd, F_GETFD, 0) == 0,
        "pipe not cloexec by default",
    );
    expect(
        read(write_fd, &mut one) == -1,
        "read on pipe writer rejected",
    );
    expect(
        write(read_fd, b"x") == -1,
        "write on pipe reader rejected",
    );
    let pid = fork();
    if pid == 0 {
        let _ = close(read_fd);
        if syscall3(SYS_SLEEP, 8, 0, 0) != 0 {
            exit(31);
        }
        let wrote = write(write_fd, b"pipe!");
        let _ = close(write_fd);
        if wrote == 5 {
            exit(30);
        }
        exit(31);
    }
    expect(pid > 0, "pipe read fork");
    expect(close(write_fd) == 0, "pipe parent close writer");
    expect(
        read(read_fd, &mut buffer[..5]) == 5 && &buffer[..5] == b"pipe!",
        "pipe blocking read data",
    );
    expect(
        read(read_fd, &mut buffer[..1]) == 0,
        "pipe EOF after child writer exit",
    );
    expect(wait_for_child(pid) == 30, "pipe writer child status");
    expect(close(read_fd) == 0, "pipe read close");

    // ---- blocking write: full ring, child reads 512, write unblocks/wraps ----
    expect(pipe_flags(0, &mut fds) == 0, "pipe write create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let fill = [0xA5u8; 1024];
    expect(write(write_fd, &fill) == 1024, "pipe fill 1024 bytes");
    let second = [0x5Au8; 512];
    let pid = fork();
    if pid == 0 {
        let _ = close(write_fd);
        if syscall3(SYS_SLEEP, 8, 0, 0) != 0 {
            exit(33);
        }
        let mut first = [0u8; 512];
        let got = read(read_fd, &mut first);
        let _ = close(read_fd);
        if got == 512 && all_value(&first, 0xA5) {
            exit(32);
        }
        exit(33);
    }
    expect(pid > 0, "pipe write fork");
    expect(
        write(write_fd, &second) == 512,
        "pipe blocked write completes",
    );
    expect(wait_for_child(pid) == 32, "pipe reader child status");
    expect(read(read_fd, &mut buffer) == 1024, "pipe wrapped read length");
    expect(
        all_value(&buffer[..512], 0xA5) && all_value(&buffer[512..], 0x5A),
        "pipe ring order after wrap",
    );
    expect(close(write_fd) == 0, "pipe write close writer");
    expect(read(read_fd, &mut one) == 0, "pipe EOF after close writer");
    expect(close(read_fd) == 0, "pipe write close reader");

    // ---- O_NONBLOCK, fcntl F_SETFL toggling and broken pipe ----
    expect(
        pipe_flags(PIPE_NONBLOCK, &mut fds) == 0,
        "pipe nonblock create",
    );
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    expect(
        fcntl(read_fd, F_GETFL, 0) == (O_RDONLY | O_NONBLOCK) as i64
            && fcntl(write_fd, F_GETFL, 0) == (O_WRONLY | O_NONBLOCK) as i64,
        "pipe nonblock flags",
    );
    expect(
        fcntl(read_fd, F_GETFD, 0) == 0 && fcntl(write_fd, F_GETFD, 0) == 0,
        "pipe nonblock not cloexec",
    );
    expect(
        read(read_fd, &mut one) == -1,
        "pipe nonblock empty read rejected",
    );
    expect(write(write_fd, b"n") == 1, "pipe nonblock write");
    expect(
        read(read_fd, &mut one) == 1 && one[0] == b'n',
        "pipe nonblock read data",
    );
    expect(fcntl(write_fd, F_SETFL, 0) == 0, "pipe clear nonblock");
    expect(
        fcntl(write_fd, F_GETFL, 0) == O_WRONLY as i64,
        "pipe cleared nonblock flags",
    );
    let fill = [0x33u8; 1024];
    expect(write(write_fd, &fill) == 1024, "pipe blocking fill");
    expect(
        fcntl(write_fd, F_SETFL, O_NONBLOCK) == 0,
        "pipe set nonblock",
    );
    expect(
        fcntl(write_fd, F_GETFL, 0) == (O_WRONLY | O_NONBLOCK) as i64,
        "pipe set nonblock flags",
    );
    expect(
        write(write_fd, b"x") == -1,
        "pipe nonblock full write rejected",
    );
    expect(
        fcntl(write_fd, F_SETFL, O_NONBLOCK | O_APPEND) == -1,
        "pipe F_SETFL invalid bits rejected",
    );
    expect(
        fcntl(write_fd, F_SETFL, 0x100) == -1,
        "pipe F_SETFL nonflag rejected",
    );
    expect(
        fcntl(write_fd, F_GETFL, 0) == (O_WRONLY | O_NONBLOCK) as i64,
        "pipe failed F_SETFL keeps flags",
    );
    expect(close(read_fd) == 0, "pipe close last reader");
    expect(write(write_fd, b"y") == -1, "pipe broken write rejected");
    expect(close(write_fd) == 0, "pipe broken close writer");

    // ---- bounded partial write, ring wrap and isolation between four pipes ----
    expect(
        pipe_flags(PIPE_NONBLOCK, &mut fds) == 0,
        "pipe ring create",
    );
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let large = [0x11u8; 1025];
    expect(
        write(write_fd, &large) == 1024,
        "pipe oversized nonblock write is partial",
    );
    expect(
        read(read_fd, &mut buffer) == 1024 && all_value(&buffer, 0x11),
        "pipe partial write data",
    );
    let first = [0x22u8; 600];
    expect(write(write_fd, &first) == 600, "pipe ring first write");
    expect(
        read(read_fd, &mut buffer[..200]) == 200 && all_value(&buffer[..200], 0x22),
        "pipe ring middle read",
    );
    let second = [0x33u8; 600];
    expect(
        write(write_fd, &second) == 600,
        "pipe ring wrapping write",
    );
    expect(
        read(read_fd, &mut buffer[..1000]) == 1000
            && all_value(&buffer[..400], 0x22)
            && all_value(&buffer[400..1000], 0x33),
        "pipe ring wrap order",
    );
    expect(
        close(read_fd) == 0 && close(write_fd) == 0,
        "pipe ring close",
    );

    let mut pipes = [[0u32; 2]; 4];
    for index in 0..4 {
        expect(
            pipe_flags(PIPE_NONBLOCK, &mut pipes[index]) == 0,
            "pipe multi create",
        );
        expect(
            pipes[index][0] == 3 + (index as u32) * 2
                && pipes[index][1] == 4 + (index as u32) * 2,
            "pipe multi fd allocation",
        );
        let pattern = [0x40u8 + index as u8];
        expect(write(pipes[index][1] as u64, &pattern) == 1, "pipe multi write");
    }
    expect(
        pipe_flags(PIPE_NONBLOCK, &mut denied) == -1,
        "pipe rejected when 8 fds occupied",
    );
    for index in 0..4 {
        let mut byte = [0u8; 1];
        expect(
            read(pipes[index][0] as u64, &mut byte) == 1 && byte[0] == 0x40 + index as u8,
            "pipe multi isolation",
        );
        expect(
            close(pipes[index][0] as u64) == 0 && close(pipes[index][1] as u64) == 0,
            "pipe multi close",
        );
    }

    // ---- PIPE_CLOEXEC: both ends skipped by spawn ----
    expect(
        pipe_flags(PIPE_CLOEXEC, &mut fds) == 0,
        "pipe cloexec create",
    );
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    expect(
        fcntl(read_fd, F_GETFD, 0) == FD_CLOEXEC as i64
            && fcntl(write_fd, F_GETFD, 0) == FD_CLOEXEC as i64,
        "pipe cloexec marks both ends",
    );
    let child = spawnv_args(b"/bin/nano-helper", &[&b"pipeclosed"[..]]);
    expect(child > 0, "pipe cloexec spawn");
    expect(wait_for_child(child) == 3, "pipe cloexec helper status");
    expect(
        close(read_fd) == 0 && close(write_fd) == 0,
        "pipe cloexec close",
    );

    // ---- spawn inherits pipe writer; helper delay, write and exit (EOF) ----
    expect(pipe_flags(0, &mut fds) == 0, "pipe spawn create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let child = spawn_inherited(b"pipewrite", write_fd, None);
    expect(child > 0, "pipe spawn inherited writer");
    expect(close(write_fd) == 0, "pipe spawn parent close writer");
    expect(
        read(read_fd, &mut buffer[..5]) == 5 && &buffer[..5] == b"spawn",
        "pipe spawn writer data",
    );
    expect(
        read(read_fd, &mut buffer[..1]) == 0,
        "pipe spawn EOF after helper exit",
    );
    expect(wait_for_child(child) == 3, "pipe spawn helper status");
    expect(close(read_fd) == 0, "pipe spawn close reader");

    // ---- blocked writer woken by last reader closing (broken pipe) ----
    expect(pipe_flags(0, &mut fds) == 0, "pipe reader-close create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let fill = [0x44u8; 1024];
    expect(write(write_fd, &fill) == 1024, "pipe reader-close fill");
    let pid = fork();
    if pid == 0 {
        let _ = close(write_fd);
        if syscall3(SYS_SLEEP, 8, 0, 0) != 0 {
            exit(35);
        }
        let _ = close(read_fd);
        exit(34);
    }
    expect(pid > 0, "pipe reader-close fork");
    expect(
        close(read_fd) == 0,
        "pipe reader-close parent close reader",
    );
    expect(
        write(write_fd, b"z") == -1,
        "pipe blocked write broken after reader close",
    );
    expect(close(write_fd) == 0, "pipe reader-close close writer");
    expect(wait_for_child(pid) == 34, "pipe reader-close child status");

    write_str("  [cat] pipes: blocking/nonblocking ring, fork/spawn transfers, EOF/broken wakeups, cloexec and fcntl ok\r\n");
}

/// Phase 21 ring-3 probe: `SYS_POLL` descriptor readiness multiplexing.
/// Exercises argument validation, immediate pipe read/write readiness and
/// full-ring transitions, blocking waits woken by a forked writer, EOF/HUP on
/// the read end, ERR on a broken write end, timeouts, `POLLNVAL`/negative fd
/// handling, regular tmpfs/initrd files and a child poll woken by the parent.
fn check_poll() {
    let mut fds = [0u32; 2];
    let mut one = [0u8; 1];
    let mut buffer = [0u8; 8];

    // ---- argument validation ----
    expect(
        syscall3(SYS_POLL, 0, 1, 0) == -1,
        "poll null array rejected",
    );
    let mut overflow = [PollFd::new(3, POLLIN); POLL_MAX_FDS + 1];
    expect(
        syscall3(
            SYS_POLL,
            overflow.as_mut_ptr() as u64,
            overflow.len() as u64,
            0,
        ) == -1,
        "poll oversized count rejected",
    );
    expect(
        syscall3(SYS_POLL, 0, 0, 0) == 0,
        "poll empty immediate returns zero",
    );

    // ---- pipe readiness transitions ----
    expect(pipe_flags(0, &mut fds) == 0, "poll pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let mut empty = [PollFd::new(read_fd as i32, POLLIN)];
    expect(
        poll(&mut empty, 0) == 0 && empty[0].revents == 0,
        "poll empty pipe read not ready",
    );
    expect(write(write_fd, b"abc") == 3, "poll pipe write abc");
    let mut both = [
        PollFd::new(read_fd as i32, POLLIN),
        PollFd::new(write_fd as i32, POLLOUT),
    ];
    expect(
        poll(&mut both, 0) == 2
            && both[0].revents == POLLIN
            && both[1].revents == POLLOUT,
        "poll pipe read/write ready",
    );
    expect(read(read_fd, &mut buffer[..3]) == 3 && &buffer[..3] == b"abc", "poll drain abc");
    let fill = [0x5Au8; 1024];
    expect(write(write_fd, &fill) == 1024, "poll fill pipe");
    let mut full = [
        PollFd::new(read_fd as i32, POLLIN),
        PollFd::new(write_fd as i32, POLLOUT),
    ];
    expect(
        poll(&mut full, 0) == 1 && full[0].revents == POLLIN && full[1].revents == 0,
        "poll full pipe write not ready",
    );
    expect(
        read(read_fd, &mut one) == 1 && one[0] == 0x5A,
        "poll read one byte",
    );
    let mut space = [PollFd::new(write_fd as i32, POLLOUT)];
    expect(
        poll(&mut space, 0) == 1 && space[0].revents == POLLOUT,
        "poll freed space makes write ready",
    );
    let mut wrong = [
        PollFd::new(read_fd as i32, POLLOUT),
        PollFd::new(write_fd as i32, POLLIN),
    ];
    expect(
        poll(&mut wrong, 0) == 0 && wrong[0].revents == 0 && wrong[1].revents == 0,
        "poll mismatched events ignored",
    );
    expect(
        close(read_fd) == 0 && close(write_fd) == 0,
        "poll readiness close",
    );

    // ---- blocking poll woken by forked writer, then EOF/HUP ----
    expect(pipe_flags(0, &mut fds) == 0, "poll wake pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let pid = fork();
    if pid == 0 {
        let _ = close(read_fd);
        if syscall3(SYS_SLEEP, 6, 0, 0) != 0 {
            exit(39);
        }
        let wrote = write(write_fd, b"wake");
        let _ = close(write_fd);
        if wrote == 4 {
            exit(36);
        }
        exit(39);
    }
    expect(pid > 0, "poll wake fork");
    expect(close(write_fd) == 0, "poll wake parent close writer");
    let mut wait_read = [PollFd::new(read_fd as i32, POLLIN)];
    expect(
        poll(&mut wait_read, 1000) == 1 && wait_read[0].revents & POLLIN != 0,
        "poll blocks until child writes",
    );
    expect(
        read(read_fd, &mut buffer[..4]) == 4 && &buffer[..4] == b"wake",
        "poll wake data",
    );
    expect(wait_for_child(pid) == 36, "poll wake child status");
    let mut eof = [PollFd::new(read_fd as i32, POLLIN)];
    expect(
        poll(&mut eof, 0) == 1 && eof[0].revents == (POLLIN | POLLHUP),
        "poll EOF reports POLLIN and POLLHUP",
    );
    let mut hup_only = [PollFd::new(read_fd as i32, 0)];
    expect(
        poll(&mut hup_only, 0) == 1 && hup_only[0].revents == POLLHUP,
        "poll HUP reported even without requested events",
    );
    expect(read(read_fd, &mut one) == 0, "poll EOF read");
    expect(close(read_fd) == 0, "poll wake close reader");

    // ---- timeout with no writer activity ----
    expect(pipe_flags(0, &mut fds) == 0, "poll timeout pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let mut timeout = [PollFd::new(read_fd as i32, POLLIN)];
    expect(
        poll(&mut timeout, 30) == 0 && timeout[0].revents == 0,
        "poll timeout returns zero",
    );
    expect(
        close(read_fd) == 0 && close(write_fd) == 0,
        "poll timeout close",
    );

    // ---- broken pipe reports ERR ----
    expect(pipe_flags(0, &mut fds) == 0, "poll broken pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    expect(close(read_fd) == 0, "poll broken close reader");
    let mut broken = [PollFd::new(write_fd as i32, POLLOUT)];
    expect(
        poll(&mut broken, 0) == 1 && broken[0].revents == POLLERR,
        "poll broken pipe reports POLLERR",
    );
    expect(close(write_fd) == 0, "poll broken close writer");

    // ---- mixed array: pipes, regular files, negative and invalid fds ----
    expect(pipe_flags(0, &mut fds) == 0, "poll mixed pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let path = b"/poll-file";
    let file_fd = open(O_RDWR | O_CREAT | O_TRUNC, path);
    expect(file_fd >= 3, "poll mixed tmpfs open");
    expect(write(file_fd as u64, b"file") == 4, "poll mixed tmpfs write");
    let initrd_fd = open(O_RDONLY, b"/etc/motd");
    expect(initrd_fd >= 3, "poll mixed initrd open");
    let mut mixed = [
        PollFd::new(read_fd as i32, POLLIN),
        PollFd::new(write_fd as i32, POLLOUT),
        PollFd::new(-1, POLLIN),
        PollFd::new(99, POLLIN),
        PollFd::new(file_fd as i32, POLLIN | POLLOUT),
        PollFd::new(initrd_fd as i32, POLLIN | POLLOUT),
        PollFd::new(0, POLLIN),
    ];
    expect(
        poll(&mut mixed, 0) == 5
            && mixed[0].revents == 0
            && mixed[1].revents == POLLOUT
            && mixed[2].revents == 0
            && mixed[3].revents == POLLNVAL
            && mixed[4].revents == (POLLIN | POLLOUT)
            && mixed[5].revents == POLLIN
            && mixed[6].revents == POLLNVAL,
        "poll mixed array readiness",
    );
    expect(
        close(read_fd) == 0
            && close(write_fd) == 0
            && close(file_fd as u64) == 0
            && close(initrd_fd as u64) == 0,
        "poll mixed close",
    );
    expect(unlink(path) == 0, "poll mixed unlink");

    // ---- child blocks in poll, parent writes to wake it ----
    expect(pipe_flags(0, &mut fds) == 0, "poll child pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let pid = fork();
    if pid == 0 {
        let _ = close(write_fd);
        let mut child_fd = [PollFd::new(read_fd as i32, POLLIN)];
        let ready = poll(&mut child_fd, -1);
        let mut got = [0u8; 2];
        let ok = ready == 1
            && child_fd[0].revents & POLLIN != 0
            && read(read_fd, &mut got) == 2
            && &got == b"go";
        let _ = close(read_fd);
        if ok {
            exit(37);
        }
        exit(38);
    }
    expect(pid > 0, "poll child fork");
    expect(close(read_fd) == 0, "poll child parent close reader");
    expect(syscall3(SYS_SLEEP, 5, 0, 0) == 0, "poll child parent sleep");
    expect(write(write_fd, b"go") == 2, "poll child parent write");
    expect(close(write_fd) == 0, "poll child parent close writer");
    expect(wait_for_child(pid) == 37, "poll child status");

    write_str("  [cat] poll: pipes/files readiness, blocking fork wakeups, timeout, EOF/HUP, ERR and NVAL ok\r\n");
}

/// Phase 22 ring-3 probe: Linux-style epoll readiness objects over the same
/// file/pipe model.  Exercises `SYS_EPOLL_CREATE1` flags and CLOEXEC,
/// `SYS_EPOLL_CTL` ADD/MOD/DEL validation and cookies, registration order and
/// `maxevents`, pipe readiness transitions, blocked waits woken by a forked
/// writer, retained target descriptions after closing the original fd, EOF/HUP
/// and broken-pipe ERR reporting, timeouts, files, cleanup and epoll nesting
/// rejection.
fn check_epoll() {
    let mut fds = [0u32; 2];
    let mut one = [0u8; 1];
    let mut buffer = [0u8; 8];
    let mut events = [EpollEvent::new(0, 0); EPOLL_MAX_EVENTS];

    // ---- argument validation and first epoll object ----
    expect(
        epoll_create1(2) == -1,
        "epoll invalid create1 flags rejected",
    );
    expect(
        epoll_ctl(3, EPOLL_CTL_ADD, 3, Some(&EpollEvent::new(EPOLLIN, 0))) == -1,
        "epoll ctl invalid epoll fd rejected",
    );

    let epfd = epoll_create1(EPOLL_CLOEXEC);
    expect(epfd >= 3, "epoll create1 cloexec");
    expect(
        fcntl(epfd as u64, F_GETFD, 0) == FD_CLOEXEC as i64,
        "epoll cloexec flag set",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 0,
        "epoll empty immediate returns zero",
    );
    expect(
        epoll_wait(9, &mut events, 0) == -1,
        "epoll wait invalid epoll fd rejected",
    );

    expect(pipe_flags(0, &mut fds) == 0, "epoll pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let read_cookie = 0x1111_2222_3333_4444u64;
    let write_cookie = 0x5555_6666_7777_8888u64;
    let read_event = EpollEvent::new(EPOLLIN, read_cookie);
    let write_event = EpollEvent::new(EPOLLOUT, write_cookie);

    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_ADD, 2, Some(&read_event)) == -1,
        "epoll non-file target rejected",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_ADD, 9, Some(&read_event)) == -1,
        "epoll unopened target rejected",
    );
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_ADD,
            epfd as u64,
            Some(&EpollEvent::new(EPOLLIN, 0x9)),
        ) == -1,
        "epoll nesting rejected",
    );
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_ADD,
            read_fd,
            Some(&EpollEvent::new(0x0002_0000, 0)),
        ) == -1,
        "epoll bad event mask rejected",
    );
    expect(
        syscall3(
            SYS_EPOLL_CTL,
            epfd as u64,
            (EPOLL_CTL_ADD << 8) | read_fd,
            0,
        ) == -1,
        "epoll add null event pointer rejected",
    );
    expect(
        epoll_wait(epfd as u64, &mut events[..0], 0) == -1,
        "epoll wait zero maxevents rejected",
    );
    let mut oversized = [EpollEvent::new(0, 0); EPOLL_MAX_EVENTS + 1];
    expect(
        epoll_wait(epfd as u64, &mut oversized, 0) == -1,
        "epoll wait oversized maxevents rejected",
    );
    expect(
        syscall3(SYS_EPOLL_WAIT, epfd as u64, 0, 0) == -1,
        "epoll wait null request rejected",
    );
    let mut bad_request = [0u8; 16];
    bad_request[8] = 1;
    expect(
        syscall3(
            SYS_EPOLL_WAIT,
            epfd as u64,
            bad_request.as_mut_ptr() as u64,
            0,
        ) == -1,
        "epoll wait null events buffer rejected",
    );

    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_ADD, read_fd, Some(&read_event)) == 0,
        "epoll add read interest",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_ADD, read_fd, Some(&read_event)) == -1,
        "epoll duplicate add rejected",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_ADD, write_fd, Some(&write_event)) == 0,
        "epoll add write interest",
    );

    // ---- immediate readiness, order, maxevents, full pipe transition ----
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 1
            && events[0].events() == EPOLLOUT
            && events[0].data() == write_cookie,
        "epoll immediate write ready with cookie",
    );
    expect(write(write_fd, b"abc") == 3, "epoll pipe write abc");
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 2
            && events[0].events() == EPOLLIN
            && events[0].data() == read_cookie
            && events[1].events() == EPOLLOUT
            && events[1].data() == write_cookie,
        "epoll read/write ready in registration order",
    );
    expect(
        epoll_wait(epfd as u64, &mut events[..1], 0) == 1
            && events[0].events() == EPOLLIN
            && events[0].data() == read_cookie,
        "epoll wait truncates to maxevents",
    );
    expect(
        read(read_fd, &mut buffer[..3]) == 3 && &buffer[..3] == b"abc",
        "epoll drain abc",
    );
    let fill = [0x6Bu8; 1024];
    expect(write(write_fd, &fill) == 1024, "epoll fill pipe");
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 1
            && events[0].events() == EPOLLIN
            && events[0].data() == read_cookie,
        "epoll full pipe reports only read ready",
    );
    expect(
        read(read_fd, &mut one) == 1 && one[0] == 0x6B,
        "epoll read one byte",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 2
            && events[0].events() == EPOLLIN
            && events[1].events() == EPOLLOUT,
        "epoll freed space makes write ready",
    );

    // ---- MOD and DEL validation and cookie updates ----
    let mod_cookie = 0x9999_aaaa_bbbb_ccccu64;
    let mod_read = EpollEvent::new(EPOLLIN, mod_cookie);
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_MOD, read_fd, Some(&mod_read)) == 0,
        "epoll mod read interest",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 2
            && events[0].events() == EPOLLIN
            && events[0].data() == mod_cookie
            && events[1].events() == EPOLLOUT
            && events[1].data() == write_cookie,
        "epoll mod updates events and cookie",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_MOD, 9, Some(&mod_read)) == -1,
        "epoll mod unopened target rejected",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_DEL, read_fd, None) == 0,
        "epoll del read interest",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_DEL, read_fd, None) == -1,
        "epoll duplicate del rejected",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_MOD, read_fd, Some(&mod_read)) == -1,
        "epoll mod after del rejected",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_DEL, write_fd, None) == 0,
        "epoll del write interest",
    );
    expect(
        close(read_fd) == 0 && close(write_fd) == 0,
        "epoll transition pipe close",
    );

    // ---- retained target, blocking wait woken by forked writer, EOF/HUP ----
    expect(pipe_flags(0, &mut fds) == 0, "epoll wake pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let wake_cookie = 0x0bad_f00d_1234_5678u64;
    let wake_event = EpollEvent::new(EPOLLIN, wake_cookie);
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_ADD, read_fd, Some(&wake_event)) == 0,
        "epoll retain read interest",
    );
    expect(close(read_fd) == 0, "epoll close original read fd");
    let pid = fork();
    if pid == 0 {
        let _ = close(epfd as u64);
        if syscall3(SYS_SLEEP, 6, 0, 0) != 0 {
            exit(43);
        }
        let wrote = write(write_fd, b"wake");
        let _ = close(write_fd);
        if wrote == 4 {
            exit(40);
        }
        exit(43);
    }
    expect(pid > 0, "epoll wake fork");
    expect(close(write_fd) == 0, "epoll wake parent close writer");
    expect(
        epoll_wait(epfd as u64, &mut events, 1000) == 1
            && events[0].events() & EPOLLIN != 0
            && events[0].data() == wake_cookie,
        "epoll blocks until child writes",
    );
    expect(wait_for_child(pid) == 40, "epoll wake child status");
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 1
            && events[0].events() == (EPOLLIN | EPOLLHUP)
            && events[0].data() == wake_cookie,
        "epoll retained interest reports EPOLLIN and EPOLLHUP",
    );
    expect(
        close(epfd as u64) == 0,
        "epoll close releases retained interest",
    );

    // ---- second epoll object: timeout, broken pipe ERR, mixed files ----
    let epfd = epoll_create1(0);
    expect(epfd >= 3, "epoll create1 without flags");
    expect(pipe_flags(0, &mut fds) == 0, "epoll timeout pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_ADD,
            read_fd,
            Some(&EpollEvent::new(EPOLLIN, 0x101)),
        ) == 0,
        "epoll timeout add",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 30) == 0,
        "epoll timeout returns zero",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_DEL, read_fd, None) == 0,
        "epoll timeout del",
    );
    expect(
        close(read_fd) == 0 && close(write_fd) == 0,
        "epoll timeout pipe close",
    );

    expect(pipe_flags(0, &mut fds) == 0, "epoll broken pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_ADD,
            write_fd,
            Some(&EpollEvent::new(EPOLLIN, 0x202)),
        ) == 0,
        "epoll broken add",
    );
    expect(close(read_fd) == 0, "epoll broken close reader");
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 1
            && events[0].events() == EPOLLERR
            && events[0].data() == 0x202,
        "epoll broken pipe reports EPOLLERR",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_DEL, write_fd, None) == 0,
        "epoll broken del",
    );
    expect(close(write_fd) == 0, "epoll broken close writer");

    expect(pipe_flags(0, &mut fds) == 0, "epoll mixed pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let path = b"/epoll-file";
    let file_fd = open(O_RDWR | O_CREAT | O_TRUNC, path);
    expect(file_fd >= 3, "epoll mixed tmpfs open");
    expect(write(file_fd as u64, b"file") == 4, "epoll mixed tmpfs write");
    let initrd_fd = open(O_RDONLY, b"/etc/motd");
    expect(initrd_fd >= 3, "epoll mixed initrd open");
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_ADD,
            read_fd,
            Some(&EpollEvent::new(EPOLLIN, 0x301)),
        ) == 0,
        "epoll mixed add read",
    );
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_ADD,
            write_fd,
            Some(&EpollEvent::new(EPOLLOUT, 0x302)),
        ) == 0,
        "epoll mixed add write",
    );
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_ADD,
            file_fd as u64,
            Some(&EpollEvent::new(EPOLLIN | EPOLLOUT, 0x303)),
        ) == 0,
        "epoll mixed add tmpfs",
    );
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_ADD,
            initrd_fd as u64,
            Some(&EpollEvent::new(EPOLLIN | EPOLLOUT, 0x304)),
        ) == 0,
        "epoll mixed add initrd",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 3
            && events[0].events() == EPOLLOUT
            && events[0].data() == 0x302
            && events[1].events() == (EPOLLIN | EPOLLOUT)
            && events[1].data() == 0x303
            && events[2].events() == EPOLLIN
            && events[2].data() == 0x304,
        "epoll mixed readiness in registration order",
    );
    expect(
        epoll_wait(epfd as u64, &mut events[..2], 0) == 2
            && events[0].data() == 0x302
            && events[1].data() == 0x303,
        "epoll mixed respects maxevents",
    );
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_MOD,
            initrd_fd as u64,
            Some(&EpollEvent::new(EPOLLOUT, 0x305)),
        ) == 0,
        "epoll mixed mod initrd",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 2
            && events[0].data() == 0x302
            && events[1].data() == 0x303,
        "epoll mod hides read-only interest",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_DEL, read_fd, None) == 0,
        "epoll mixed del read",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_DEL, write_fd, None) == 0,
        "epoll mixed del write",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_DEL, file_fd as u64, None) == 0,
        "epoll mixed del tmpfs",
    );
    expect(
        epoll_ctl(epfd as u64, EPOLL_CTL_DEL, initrd_fd as u64, None) == 0,
        "epoll mixed del initrd",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 0,
        "epoll empty after deletions",
    );
    expect(
        close(read_fd) == 0
            && close(write_fd) == 0
            && close(file_fd as u64) == 0
            && close(initrd_fd as u64) == 0,
        "epoll mixed close",
    );
    expect(unlink(path) == 0, "epoll mixed unlink");
    expect(close(epfd as u64) == 0, "epoll close second");

    write_str("  [cat] epoll: create/ctl/wait, cookies and order, blocking fork wakeups, HUP/ERR, timeout and cleanup ok\r\n");
}

/// Phase 23 ring-3 probe: `SYS_SELECT` fd-set bitmap multiplexing over the
/// same file/pipe readiness model, plus epoll `EPOLLET` and `EPOLLONESHOT`
/// interest modes.  Exercises select argument validation, nfds masking,
/// console/file/pipe readiness, full-pipe transitions, timeouts, blocking
/// fork wakeups, EOF/HUP and broken-pipe ERR bits across sets, plus edge
/// transitions and one-shot re-arming through `EPOLL_CTL_MOD`.
fn check_select() {
    let mut fds = [0u32; 2];
    let mut one = [0u8; 1];
    let mut buffer = [0u8; 8];
    let mut events = [EpollEvent::new(0, 0); EPOLL_MAX_EVENTS];
    let mut set = SelectSet::new();

    // ---- argument validation and nfds masking ----
    expect(
        syscall3(SYS_SELECT, 0, 1, 0) == -1,
        "select null block rejected",
    );
    expect(select(&mut set, SELECT_MAX_FDS + 1, 0) == -1, "select nfds above 64 rejected");
    let mut wide = SelectSet {
        readfds: u64::MAX,
        writefds: u64::MAX,
        exceptfds: u64::MAX,
    };
    expect(
        select(&mut wide, 0, 0) == 0
            && wide.readfds == 0
            && wide.writefds == 0
            && wide.exceptfds == 0,
        "select zero nfds masks all bits",
    );
    let mut bad = SelectSet::new();
    bad.readfds = 1;
    expect(
        select(&mut bad, 1, 0) == -1 && bad.readfds == 1,
        "select invalid fd 0 rejected without writing",
    );
    bad.readfds = 1u64 << 9;
    expect(select(&mut bad, 10, 0) == -1, "select unopened fd rejected");
    let mut masked = SelectSet::new();
    masked.readfds = (1u64 << 1) | (1u64 << 9);
    expect(
        select(&mut masked, 3, 0) == 0
            && masked.readfds == 0
            && masked.writefds == 0
            && masked.exceptfds == 0,
        "select ignores bits at or above nfds",
    );
    let mut console = SelectSet::new();
    console.writefds = 1u64 << 1;
    expect(
        select(&mut console, 2, 0) == 1
            && console.writefds == (1u64 << 1)
            && console.readfds == 0
            && console.exceptfds == 0,
        "select console write ready",
    );

    // ---- pipes: immediate, full-ring transitions, timeout ----
    expect(pipe_flags(0, &mut fds) == 0, "select pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    expect(read_fd < 64 && write_fd < 64, "select pipe fd range");
    let read_bit = 1u64 << (read_fd as u32);
    let write_bit = 1u64 << (write_fd as u32);
    set.clear();
    set.readfds = read_bit;
    set.writefds = write_bit;
    expect(
        select(&mut set, 64, 0) == 1
            && set.readfds == 0
            && set.writefds == write_bit
            && set.exceptfds == 0,
        "select immediate write ready only",
    );
    expect(write(write_fd, b"abc") == 3, "select pipe write abc");
    set.clear();
    set.readfds = read_bit;
    set.writefds = write_bit;
    expect(
        select(&mut set, 64, 0) == 2
            && set.readfds == read_bit
            && set.writefds == write_bit
            && set.exceptfds == 0,
        "select read and write ready",
    );
    set.clear();
    set.readfds = read_bit;
    set.writefds = read_bit;
    expect(
        select(&mut set, 64, 0) == 1
            && set.readfds == read_bit
            && set.writefds == 0
            && set.exceptfds == 0,
        "select read end not writable",
    );
    expect(
        read(read_fd, &mut buffer[..3]) == 3 && &buffer[..3] == b"abc",
        "select drain abc",
    );
    set.clear();
    set.readfds = read_bit;
    set.writefds = read_bit;
    expect(
        select(&mut set, 64, 0) == 0
            && set.readfds == 0
            && set.writefds == 0
            && set.exceptfds == 0,
        "select empty read end has no write readiness",
    );
    let fill = [0x5Au8; 1024];
    expect(write(write_fd, &fill) == 1024, "select fill pipe");
    set.clear();
    set.readfds = read_bit;
    set.writefds = write_bit;
    expect(
        select(&mut set, 64, 0) == 1
            && set.readfds == read_bit
            && set.writefds == 0
            && set.exceptfds == 0,
        "select full pipe reports read only",
    );
    expect(read(read_fd, &mut one) == 1 && one[0] == 0x5A, "select read one byte");
    set.clear();
    set.readfds = read_bit;
    set.writefds = write_bit;
    expect(
        select(&mut set, 64, 0) == 2
            && set.readfds == read_bit
            && set.writefds == write_bit,
        "select freed space makes write ready",
    );
    let mut drain = [0u8; 1024];
    expect(read(read_fd, &mut drain) == 1023, "select drain rest");
    set.clear();
    set.readfds = read_bit;
    expect(
        select(&mut set, 64, 30) == 0
            && set.readfds == 0
            && set.writefds == 0
            && set.exceptfds == 0,
        "select timeout returns zero",
    );

    // ---- blocking select woken by a forked writer, EOF/HUP ----
    let pid = fork();
    if pid == 0 {
        if syscall3(SYS_SLEEP, 6, 0, 0) != 0 {
            exit(41);
        }
        let wrote = write(write_fd, b"sel");
        let _ = close(write_fd);
        if wrote == 3 {
            exit(42);
        }
        exit(41);
    }
    expect(pid > 0, "select wake fork");
    expect(close(write_fd) == 0, "select parent close writer");
    set.clear();
    set.readfds = read_bit;
    expect(
        select(&mut set, 64, 1000) == 1
            && set.readfds == read_bit
            && set.writefds == 0
            && set.exceptfds == 0,
        "select blocks until child writes",
    );
    expect(wait_for_child(pid) == 42, "select wake child status");
    expect(
        read(read_fd, &mut buffer[..3]) == 3 && &buffer[..3] == b"sel",
        "select drain sel",
    );
    set.clear();
    set.readfds = read_bit;
    set.exceptfds = read_bit;
    expect(
        select(&mut set, 64, 0) == 2
            && set.readfds == read_bit
            && set.writefds == 0
            && set.exceptfds == read_bit,
        "select EOF ready in read and except sets",
    );
    expect(close(read_fd) == 0, "select close read end");

    // ---- broken pipe ERR across write and except sets ----
    expect(pipe_flags(0, &mut fds) == 0, "select broken pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    expect(close(read_fd) == 0, "select broken close reader");
    let write_bit = 1u64 << (write_fd as u32);
    set.clear();
    set.writefds = write_bit;
    set.exceptfds = write_bit;
    expect(
        select(&mut set, 64, 0) == 2
            && set.readfds == 0
            && set.writefds == write_bit
            && set.exceptfds == write_bit,
        "select broken pipe ready in write and except sets",
    );
    expect(close(write_fd) == 0, "select broken close writer");

    // ---- mixed tmpfs/initrd files ----
    let path = b"/select-file";
    let file_fd = open(O_RDWR | O_CREAT | O_TRUNC, path);
    expect(file_fd >= 3, "select tmpfs open");
    expect(write(file_fd as u64, b"data") == 4, "select tmpfs write");
    let initrd_fd = open(O_RDONLY, b"/etc/motd");
    expect(initrd_fd >= 3, "select initrd open");
    let file_bit = 1u64 << (file_fd as u32);
    let initrd_bit = 1u64 << (initrd_fd as u32);
    set.clear();
    set.readfds = file_bit | initrd_bit;
    set.writefds = file_bit;
    expect(
        select(&mut set, 64, 0) == 3
            && set.readfds == (file_bit | initrd_bit)
            && set.writefds == file_bit
            && set.exceptfds == 0,
        "select mixed tmpfs rw and initrd ro",
    );
    let wo_path = b"/select-wo";
    let wo_fd = open(O_WRONLY | O_CREAT | O_TRUNC, wo_path);
    expect(wo_fd >= 3, "select write-only open");
    let wo_bit = 1u64 << (wo_fd as u32);
    set.clear();
    set.readfds = wo_bit;
    set.writefds = wo_bit;
    expect(
        select(&mut set, 64, 0) == 1
            && set.readfds == 0
            && set.writefds == wo_bit
            && set.exceptfds == 0,
        "select write-only tmpfs not readable",
    );
    expect(
        close(wo_fd as u64) == 0 && unlink(wo_path) == 0,
        "select write-only cleanup",
    );
    expect(
        close(file_fd as u64) == 0 && close(initrd_fd as u64) == 0,
        "select mixed close",
    );
    expect(unlink(path) == 0, "select mixed unlink");

    // ---- epoll edge-triggered and one-shot modes ----
    let epfd = epoll_create1(0);
    expect(epfd >= 3, "select probe epoll create");
    expect(pipe_flags(0, &mut fds) == 0, "select probe epoll pipe");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_ADD,
            write_fd,
            Some(&EpollEvent::new(EPOLLOUT | EPOLLET, 0xE1)),
        ) == 0,
        "epoll et add",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 1
            && events[0].events() == EPOLLOUT
            && events[0].data() == 0xE1,
        "epoll et reports initial edge",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 0,
        "epoll et stays quiet while ready",
    );
    let fill = [0x33u8; 1024];
    expect(write(write_fd, &fill) == 1024, "epoll et fill");
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 0,
        "epoll et full pipe not ready",
    );
    expect(read(read_fd, &mut one) == 1, "epoll et read one");
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 1
            && events[0].events() == EPOLLOUT
            && events[0].data() == 0xE1,
        "epoll et reports new edge after stall",
    );
    expect(read(read_fd, &mut drain) == 1023, "epoll et drain");
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_MOD,
            write_fd,
            Some(&EpollEvent::new(EPOLLOUT | EPOLLONESHOT, 0xE2)),
        ) == 0,
        "epoll oneshot mod",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 1
            && events[0].events() == EPOLLOUT
            && events[0].data() == 0xE2,
        "epoll oneshot first delivery",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 0,
        "epoll oneshot disarmed",
    );
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_MOD,
            write_fd,
            Some(&EpollEvent::new(EPOLLOUT | EPOLLONESHOT, 0xE3)),
        ) == 0,
        "epoll oneshot rearm",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 1
            && events[0].events() == EPOLLOUT
            && events[0].data() == 0xE3,
        "epoll oneshot rearmed delivery",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 0,
        "epoll oneshot disarmed again",
    );
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_ADD,
            read_fd,
            Some(&EpollEvent::new(EPOLLIN | EPOLLET, 0xE4)),
        ) == 0,
        "epoll read et add",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 0,
        "epoll read et idle",
    );
    expect(write(write_fd, b"edge") == 4, "epoll read et write");
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 1
            && events[0].events() == EPOLLIN
            && events[0].data() == 0xE4,
        "epoll read et first edge",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 0,
        "epoll read et quiet with data",
    );
    expect(read(read_fd, &mut drain[..1]) == 1, "epoll read et one byte");
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 0,
        "epoll read et still quiet after partial read",
    );
    expect(read(read_fd, &mut drain[..3]) == 3, "epoll read et drain rest");
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 0,
        "epoll read et clears after drain",
    );
    expect(write(write_fd, b"xy") == 2, "epoll read et write again");
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 1
            && events[0].events() == EPOLLIN
            && events[0].data() == 0xE4,
        "epoll read et fresh edge",
    );
    expect(
        epoll_wait(epfd as u64, &mut events, 0) == 0,
        "epoll read et quiet again",
    );
    expect(
        close(read_fd) == 0 && close(write_fd) == 0 && close(epfd as u64) == 0,
        "select probe epoll close",
    );

    write_str("  [cat] select: bitmaps, masking, timeouts, blocking fork wakeups, EOF/ERR and epoll ET/ONESHOT modes ok\r\n");
}

/// Phase 24 ring-3 probe: blocking full-buffer pipe writes across ring wraps,
/// Linux-flag pipe2, nonblocking partial writes, O_NONBLOCK open flags, per-pipe
/// 1024..4096-byte ring resizing that preserves wrapped data, POLLRDHUP and
/// EPOLLRDHUP readiness, shared epoll interest pools, and distinct
/// pselect/ppoll/epoll_pwait entry points.
fn check_io_blocking() {
    let mut fds = [0u32; 2];
    expect(pipe_flags(0, &mut fds) == 0, "io blocking pipe create");
    let read_fd = fds[0] as u64;
    let write_fd = fds[1] as u64;
    let mut tmp = [0u8; 1024];

    // Leave 256 bytes at the head, then fill the 1024-byte ring so a
    // subsequent 2048-byte write starts with no free space and must sleep.
    tmp[..512].fill(0xA5);
    expect(write(write_fd, &tmp[..512]) == 512, "io blocking prefill");
    expect(
        read(read_fd, &mut tmp[..256]) == 256 && tmp[..256].iter().all(|&b| b == 0xA5),
        "io blocking partial drain",
    );
    tmp[..768].fill(0x3C);
    expect(write(write_fd, &tmp[..768]) == 768, "io blocking fill ring");

    let mut big = [0u8; 2048];
    big[..1024].fill(0x5A);
    big[1024..].fill(0xC3);
    let pid = fork();
    if pid == 0 {
        if syscall3(SYS_SLEEP, 6, 0, 0) != 0 {
            exit(41);
        }
        let mut child_buf = [0u8; 1024];
        if read(read_fd, &mut child_buf) != 1024 {
            exit(41);
        }
        if !child_buf[..256].iter().all(|&b| b == 0xA5)
            || !child_buf[256..].iter().all(|&b| b == 0x3C)
        {
            exit(41);
        }
        if syscall3(SYS_SLEEP, 6, 0, 0) != 0 {
            exit(41);
        }
        if read(read_fd, &mut child_buf) != 1024
            || !child_buf.iter().all(|&b| b == 0x5A)
        {
            exit(41);
        }
        exit(42);
    }
    expect(pid > 0, "io blocking fork");
    expect(
        write(write_fd, &big) == 2048,
        "io blocking write transfers full buffer",
    );
    expect(wait_for_child(pid) == 42, "io blocking child status");
    let mut rest = [0u8; 1024];
    expect(
        read(read_fd, &mut rest) == 1024 && rest.iter().all(|&b| b == 0xC3),
        "io blocking final chunk preserved",
    );
    expect(
        close(read_fd) == 0 && close(write_fd) == 0,
        "io blocking close",
    );
}

/// Phase 24 epoll pool probe: fill 32 interests in one instance (and the
/// shared 128-node pool across four instances), reject overflow, verify
/// registration order, then delete one kept interest to make a free node usable
/// by a fifth instance before tearing everything down.
fn check_io_pool() {
    let path = b"/io-pool-file";
    let seed = open(O_RDWR | O_CREAT | O_TRUNC, path);
    expect(seed >= 3, "io pool seed open");
    expect(close(seed as u64) == 0, "io pool seed close");

    let ep1 = epoll_create1(0);
    let ep2 = epoll_create1(0);
    let ep3 = epoll_create1(0);
    let ep4 = epoll_create1(0);
    expect(
        ep1 >= 3 && ep2 >= 3 && ep3 >= 3 && ep4 >= 3,
        "io pool epoll creates",
    );
    let mut events = [EpollEvent::new(0, 0); EPOLL_MAX_EVENTS];
    let instances = [ep1, ep2, ep3, ep4];

    // 31 shared target descriptions are each registered in all four epoll
    // instances, so the shared 128-node pool reaches capacity without
    // exceeding the 64-description system limit (31 targets + 4 epolls).
    for index in 0..31u64 {
        let fd = open(O_RDONLY, path);
        expect(fd >= 3, "io pool shared target open");
        let mut which = 0usize;
        while which < instances.len() {
            let cookie = ((which as u64) + 1) * 0x1000 + index;
            expect(
                epoll_ctl(
                    instances[which] as u64,
                    EPOLL_CTL_ADD,
                    fd as u64,
                    Some(&EpollEvent::new(EPOLLIN, cookie)),
                ) == 0,
                "io pool shared add",
            );
            which += 1;
        }
        expect(close(fd as u64) == 0, "io pool shared target close");
    }
    let kept = open(O_RDONLY, path);
    expect(kept >= 3, "io pool kept open");
    let mut which = 0usize;
    while which < instances.len() {
        let cookie = ((which as u64) + 1) * 0x1000 + 0x1F;
        expect(
            epoll_ctl(
                instances[which] as u64,
                EPOLL_CTL_ADD,
                kept as u64,
                Some(&EpollEvent::new(EPOLLIN, cookie)),
            ) == 0,
            "io pool add 32nd shared interest",
        );
        which += 1;
    }
    let overflow = open(O_RDONLY, path);
    expect(overflow >= 3, "io pool overflow open");
    expect(
        epoll_ctl(
            ep1 as u64,
            EPOLL_CTL_ADD,
            overflow as u64,
            Some(&EpollEvent::new(EPOLLIN, 0xDEAD)),
        ) == -1,
        "io pool per-instance cap rejects 33rd interest",
    );
    expect(close(overflow as u64) == 0, "io pool overflow close");

    expect(
        epoll_wait(ep1 as u64, &mut events, 0) == EPOLL_MAX_EVENTS as i64,
        "io pool wait returns maxevents",
    );
    let mut index = 0usize;
    while index < EPOLL_MAX_EVENTS {
        expect(
            events[index].events() == EPOLLIN
                && events[index].data() == 0x1000 + index as u64,
            "io pool registration order",
        );
        index += 1;
    }

    let ep5 = epoll_create1(0);
    expect(ep5 >= 3, "io pool fifth epoll create");
    let blocked_fd = open(O_RDONLY, path);
    expect(blocked_fd >= 3, "io pool blocked open");
    expect(
        epoll_ctl(
            ep5 as u64,
            EPOLL_CTL_ADD,
            blocked_fd as u64,
            Some(&EpollEvent::new(EPOLLIN, 0x5001)),
        ) == -1,
        "io pool shared 128-node pool exhaustion",
    );
    expect(
        epoll_ctl(ep1 as u64, EPOLL_CTL_DEL, kept as u64, None) == 0,
        "io pool delete frees node",
    );
    expect(
        epoll_ctl(
            ep5 as u64,
            EPOLL_CTL_ADD,
            blocked_fd as u64,
            Some(&EpollEvent::new(EPOLLIN, 0x5002)),
        ) == 0,
        "io pool freed node reusable",
    );
    expect(
        epoll_wait(ep5 as u64, &mut events, 0) == 1
            && events[0].events() == EPOLLIN
            && events[0].data() == 0x5002,
        "io pool fifth instance ready event",
    );
    expect(
        close(blocked_fd as u64) == 0 && close(kept as u64) == 0,
        "io pool target close",
    );
    expect(
        close(ep5 as u64) == 0
            && close(ep1 as u64) == 0
            && close(ep2 as u64) == 0
            && close(ep3 as u64) == 0
            && close(ep4 as u64) == 0,
        "io pool epoll cleanup",
    );
    expect(unlink(path) == 0, "io pool unlink");
}

fn check_io() {
    let mut fds = [0u32; 2];
    let mut buffer = [0u8; 1024];
    let path = b"/io-file";

    // ---- Linux-flag pipe2, validation, nonblocking partial writes ----
    expect(pipe2(1, &mut fds) == -1, "io pipe2 low flag rejected");
    expect(pipe2(0x10, &mut fds) == -1, "io pipe2 unknown flag rejected");
    expect(
        syscall3(SYS_PIPE2, PIPE2_CLOEXEC, 0, 0) == -1,
        "io pipe2 null output rejected",
    );
    expect(pipe2(0, &mut fds) == 0, "io pipe2 plain create");
    let plain_r = fds[0] as u64;
    let plain_w = fds[1] as u64;
    expect(
        fcntl(plain_r, F_GETFD, 0) == 0
            && fcntl(plain_w, F_GETFD, 0) == 0
            && (fcntl(plain_r, F_GETFL, 0) & O_NONBLOCK as i64) == 0
            && (fcntl(plain_w, F_GETFL, 0) & O_NONBLOCK as i64) == 0,
        "io pipe2 plain flags clear",
    );
    expect(close(plain_r) == 0 && close(plain_w) == 0, "io pipe2 plain close");

    expect(
        pipe2(PIPE2_CLOEXEC | PIPE2_NONBLOCK, &mut fds) == 0,
        "io pipe2 cloexec nonblock create",
    );
    let nb_r = fds[0] as u64;
    let nb_w = fds[1] as u64;
    expect(
        fcntl(nb_r, F_GETFD, 0) == FD_CLOEXEC as i64
            && fcntl(nb_w, F_GETFD, 0) == FD_CLOEXEC as i64,
        "io pipe2 cloexec descriptors",
    );
    expect(
        (fcntl(nb_r, F_GETFL, 0) & O_NONBLOCK as i64) != 0
            && (fcntl(nb_w, F_GETFL, 0) & O_NONBLOCK as i64) != 0,
        "io pipe2 nonblock descriptions",
    );
    let first = [0x11u8; 700];
    let second = [0x22u8; 700];
    expect(write(nb_w, &first) == 700, "io nb write 700");
    expect(write(nb_w, &second) == 324, "io nb partial write 324");
    expect(write(nb_w, &second) == -1, "io nb full write returns -1");
    expect(read(nb_r, &mut buffer) == 1024, "io nb read full ring");
    expect(
        buffer[..700].iter().all(|&b| b == 0x11)
            && buffer[700..].iter().all(|&b| b == 0x22),
        "io nb partial bytes ordered",
    );
    expect(close(nb_r) == 0 && close(nb_w) == 0, "io nb close");

    // ---- O_NONBLOCK in open flags is accepted and reported by F_GETFL ----
    let file_fd = open(O_RDWR | O_CREAT | O_TRUNC | O_NONBLOCK, path);
    expect(file_fd >= 3, "io nonblock open tmpfs");
    let flags = fcntl(file_fd as u64, F_GETFL, 0);
    expect(
        (flags & O_NONBLOCK as i64) != 0 && (flags & 3) == O_RDWR as i64,
        "io nonblock open flags reported",
    );
    expect(write(file_fd as u64, b"nb") == 2, "io nonblock write");
    expect(close(file_fd as u64) == 0, "io nonblock tmpfs close");
    let read_fd = open(O_RDONLY | O_NONBLOCK, path);
    expect(read_fd >= 3, "io nonblock reopen");
    expect(
        (fcntl(read_fd as u64, F_GETFL, 0) & O_NONBLOCK as i64) != 0,
        "io nonblock reopen flags",
    );
    expect(
        read(read_fd as u64, &mut buffer[..2]) == 2 && &buffer[..2] == b"nb",
        "io nonblock file read",
    );
    expect(close(read_fd as u64) == 0, "io nonblock read close");
    let initrd_fd = open(O_RDONLY | O_NONBLOCK, b"/etc/motd");
    expect(initrd_fd >= 3, "io nonblock initrd open");
    expect(
        (fcntl(initrd_fd as u64, F_GETFL, 0) & O_NONBLOCK as i64) != 0,
        "io nonblock initrd flags",
    );
    expect(
        read(initrd_fd as u64, &mut buffer[..8]) == 8 && &buffer[..8] == b"Nano OS ",
        "io nonblock initrd read",
    );
    expect(close(initrd_fd as u64) == 0, "io nonblock initrd close");

    // ---- per-pipe rings: default, resize, wrap preservation, validation ----
    expect(pipe_flags(0, &mut fds) == 0, "io size pipe create");
    let sr = fds[0] as u64;
    let sw = fds[1] as u64;
    expect(
        fcntl(sr, F_GETPIPE_SZ, 0) == 1024 && fcntl(sw, F_GETPIPE_SZ, 0) == 1024,
        "io default pipe size 1024",
    );
    expect(
        fcntl(sr, F_SETPIPE_SZ, 0) == -1
            && fcntl(sr, F_SETPIPE_SZ, 1023) == -1
            && fcntl(sr, F_SETPIPE_SZ, 4097) == -1,
        "io out of range pipe size rejected",
    );
    let size_file = open(O_RDONLY, path);
    expect(size_file >= 3, "io size probe file open");
    expect(
        fcntl(size_file as u64, F_GETPIPE_SZ, 0) == -1
            && fcntl(size_file as u64, F_SETPIPE_SZ, 2048) == -1,
        "io pipe size commands reject non-pipe",
    );
    expect(close(size_file as u64) == 0, "io size probe file close");

    // Put 900 bytes logically in the default ring spanning its wrap point.
    for index in 0..800 {
        buffer[index] = (index % 251) as u8;
    }
    expect(write(sw, &buffer[..800]) == 800, "io wrap write 800");
    for index in 0..600 {
        buffer[index] = (index % 251) as u8;
    }
    expect(read(sr, &mut buffer[..600]) == 600, "io wrap read 600");
    expect(
        buffer[..600]
            .iter()
            .enumerate()
            .all(|(i, &b)| b == (i % 251) as u8),
        "io wrap first pattern",
    );
    for index in 0..700 {
        buffer[index] = ((index * 3 + 7) % 251) as u8;
    }
    expect(write(sw, &buffer[..700]) == 700, "io wrap write 700");
    expect(fcntl(sw, F_SETPIPE_SZ, 1500) == 2048, "io resize rounds up");
    expect(fcntl(sr, F_GETPIPE_SZ, 0) == 2048, "io resized size shared");
    expect(
        read(sr, &mut buffer[..900]) == 900,
        "io read wrapped preserved bytes",
    );
    for index in 0..200 {
        expect(
            buffer[index] == ((600 + index) % 251) as u8,
            "io resized first segment",
        );
    }
    for index in 0..700 {
        expect(
            buffer[200 + index] == ((index * 3 + 7) % 251) as u8,
            "io resized second segment",
        );
    }

    buffer.fill(0x66);
    expect(write(sw, &buffer[..1024]) == 1024, "io fill 1024");
    expect(write(sw, &buffer[..476]) == 476, "io fill 476");
    expect(
        fcntl(sr, F_SETPIPE_SZ, 1024) == -1,
        "io shrink below buffered length rejected",
    );
    expect(fcntl(sr, F_GETPIPE_SZ, 0) == 2048, "io failed shrink keeps size");
    expect(read(sr, &mut buffer[..1024]) == 1024, "io drain 1024");
    expect(read(sr, &mut buffer[..476]) == 476, "io drain 476");
    expect(fcntl(sr, F_SETPIPE_SZ, 1024) == 1024, "io shrink after drain");
    expect(fcntl(sw, F_GETPIPE_SZ, 0) == 1024, "io shrink visible both ends");
    expect(fcntl(sw, F_SETPIPE_SZ, 4096) == 4096, "io grow to 4096");
    expect(fcntl(sr, F_GETPIPE_SZ, 0) == 4096, "io max size visible");
    expect(close(sr) == 0 && close(sw) == 0, "io size pipe close");

    // ---- blocking full write across wraps with a forked reader ----
    check_io_blocking();

    // ---- ppoll/pselect/epoll_pwait aliases and EPOLLRDHUP ----
    expect(pipe_flags(0, &mut fds) == 0, "io alias pipe create");
    let ar = fds[0] as u64;
    let aw = fds[1] as u64;
    let mut pfds = [
        PollFd::new(ar as i32, POLLIN | POLLRDHUP),
        PollFd::new(aw as i32, POLLOUT),
    ];
    expect(
        ppoll(&mut pfds, 0) == 1 && pfds[0].revents == 0 && pfds[1].revents == POLLOUT,
        "io ppoll initial write ready",
    );
    expect(write(aw, b"io") == 2, "io alias write");
    pfds[0].revents = 0;
    pfds[1].revents = 0;
    expect(
        ppoll(&mut pfds, 0) == 2
            && pfds[0].revents == POLLIN
            && pfds[1].revents == POLLOUT,
        "io ppoll read and write ready",
    );
    let mut set = SelectSet::new();
    let read_bit = 1u64 << (ar as u32);
    let write_bit = 1u64 << (aw as u32);
    set.readfds = read_bit;
    set.writefds = write_bit;
    expect(
        pselect(&mut set, 64, 0) == 2
            && set.readfds == read_bit
            && set.writefds == write_bit
            && set.exceptfds == 0,
        "io pselect ready bitmaps",
    );
    expect(
        read(ar, &mut buffer[..2]) == 2 && &buffer[..2] == b"io",
        "io alias drain",
    );
    let mut read_set = SelectSet::new();
    read_set.readfds = read_bit;
    expect(
        pselect(&mut read_set, 64, 30) == 0 && read_set.readfds == 0,
        "io pselect timeout clears set",
    );
    let mut one_poll = [PollFd::new(ar as i32, POLLIN)];
    expect(ppoll(&mut one_poll, 30) == 0, "io ppoll timeout");
    expect(
        syscall3(SYS_PSELECT, 0, 64, 0) == -1,
        "io pselect null set rejected",
    );
    expect(
        syscall3(SYS_PPOLL, 0, 1, 0) == -1,
        "io ppoll null array rejected",
    );

    let epfd = epoll_create1(0);
    expect(epfd >= 3, "io alias epoll create");
    let cookie = 0xD00Du64;
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_ADD,
            ar,
            Some(&EpollEvent::new(EPOLLIN | EPOLLRDHUP, cookie)),
        ) == 0,
        "io epoll add rd hup interest",
    );
    let mut events = [EpollEvent::new(0, 0); EPOLL_MAX_EVENTS];
    expect(
        epoll_pwait(epfd as u64, &mut events, 30) == 0,
        "io epoll pwait timeout",
    );
    expect(close(aw) == 0, "io alias close writer");
    expect(
        epoll_pwait(epfd as u64, &mut events, 0) == 1
            && events[0].data() == cookie
            && (events[0].events() & EPOLLIN) != 0
            && (events[0].events() & EPOLLRDHUP) != 0
            && (events[0].events() & EPOLLHUP) != 0,
        "io epoll pwait reports rd hup",
    );
    expect(
        epoll_ctl(
            epfd as u64,
            EPOLL_CTL_MOD,
            ar,
            Some(&EpollEvent::new(EPOLLIN, 0xD00E)),
        ) == 0,
        "io epoll mod drops rd hup request",
    );
    expect(
        epoll_pwait(epfd as u64, &mut events, 0) == 1
            && events[0].data() == 0xD00E
            && events[0].events() == (EPOLLIN | EPOLLHUP),
        "io epoll pwait hup without rd hup",
    );
    let mut rd_poll = [PollFd::new(ar as i32, POLLIN | POLLRDHUP)];
    expect(
        ppoll(&mut rd_poll, 0) == 1
            && (rd_poll[0].revents & POLLIN) != 0
            && (rd_poll[0].revents & POLLRDHUP) != 0
            && (rd_poll[0].revents & POLLHUP) != 0,
        "io ppoll reports rd hup at EOF",
    );
    expect(
        syscall3(SYS_EPOLL_PWAIT, epfd as u64, 0, 0) == -1,
        "io epoll pwait null request rejected",
    );
    expect(close(ar) == 0 && close(epfd as u64) == 0, "io alias close");

    // ---- shared epoll interest pool: 32 per instance, 128 shared ----
    check_io_pool();
    expect(unlink(path) == 0, "io tmpfs cleanup");

    write_str("  [cat] io: pipe2, nonblock partial writes, 1..4 KiB ring resizes, full blocking wrap write, shared epoll pool and pselect/ppoll/epoll_pwait aliases ok\r\n");
}

fn check_spawnv() {
    let block = b"/bin/nano-helper\0run\0one\0two\0\0";
    let child = spawnv(block, 0);
    expect(child > 0, "spawnv /bin/nano-helper");
    let mut status = -1;
    for _ in 0..200 {
        status = syscall3(SYS_WAIT_STATUS, child as u64, 0, 0);
        if status != -1 {
            break;
        }
        yield_now();
    }
    expect(status == 3, "spawnv helper did not exit 3");
    expect(syscall3(SYS_WAIT, child as u64, 0, 0) == 3, "spawnv helper reap");
    write_str("  [cat] spawnv: /bin/nano-helper argc=4 status=3 reaped\r\n");

    // Negative blocks: unterminated, missing path, non-executable, too many
    // arguments, an oversized argument and an empty block.
    expect(spawnv(b"/bin/nano-helper\0run", 0) == -1, "spawnv missing terminator");
    expect(spawnv(b"/bin/missing\0\0", 0) == -1, "spawnv missing path");
    expect(spawnv(b"/etc/motd\0\0", 0) == -1, "spawnv non-executable");
    expect(
        spawnv(b"/bin/nano-helper\0a\0b\0c\0d\0e\0f\0g\0h\0\0", 0) == -1,
        "spawnv too many arguments",
    );
    expect(
        spawnv(
            b"/bin/nano-helper\0abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklm\0\0",
            0,
        ) == -1,
        "spawnv oversized argument",
    );
    expect(spawnv(b"\0", 0) == -1, "spawnv empty block");
}

#[no_mangle]
pub extern "C" fn user_main(start: *const usize) -> ! {
    let startup = unsafe { Startup::from_stack(start) };
    check_startup(&startup);
    if startup.argc() > 1 {
        if startup.argc() == 2 && startup.arg(1) == Some(&b"store"[..]) {
            write_str("  [cat] startup: argc=2 argv=[/bin/nano-cat, store]\r\n");
            check_store();
            exit(7);
        }
        if startup.argc() == 2 && startup.arg(1) == Some(&b"fds"[..]) {
            write_str("  [cat] startup: argc=2 argv=[/bin/nano-cat, fds]\r\n");
            check_descriptors();
            exit(9);
        }
        if startup.argc() == 2 && startup.arg(1) == Some(&b"forkexec"[..]) {
            write_str("  [cat] startup: argc=2 argv=[/bin/nano-cat, forkexec]\r\n");
            check_fork_exec();
            exit(10);
        }
        if startup.argc() == 2 && startup.arg(1) == Some(&b"pipes"[..]) {
            write_str("  [cat] startup: argc=2 argv=[/bin/nano-cat, pipes]\r\n");
            check_pipes();
            exit(11);
        }
        if startup.argc() == 2 && startup.arg(1) == Some(&b"poll"[..]) {
            write_str("  [cat] startup: argc=2 argv=[/bin/nano-cat, poll]\r\n");
            check_poll();
            exit(12);
        }
        if startup.argc() == 2 && startup.arg(1) == Some(&b"epoll"[..]) {
            write_str("  [cat] startup: argc=2 argv=[/bin/nano-cat, epoll]\r\n");
            check_epoll();
            exit(13);
        }
        if startup.argc() == 2 && startup.arg(1) == Some(&b"select"[..]) {
            write_str("  [cat] startup: argc=2 argv=[/bin/nano-cat, select]\r\n");
            check_select();
            exit(14);
        }
        if startup.argc() == 2 && startup.arg(1) == Some(&b"io"[..]) {
            write_str("  [cat] startup: argc=2 argv=[/bin/nano-cat, io]\r\n");
            check_io();
            exit(15);
        }
        expect(startup.argc() == 3, "process mode argc");
        expect(
            startup.arg(1) == Some(&b"procs"[..]),
            "process mode argv[1]",
        );
        expect(
            startup.arg(2) == Some(&b"alpha"[..]),
            "process mode argv[2]",
        );
        write_str("  [cat] startup: argc=3 argv=[/bin/nano-cat, procs, alpha]\r\n");
        write_str("  [cat] env: OS=Nano OS VERSION=0.29.0 PATH=/bin ARCH=");
        write_bytes(expected_arch());
        write_str("\r\n");
        check_allocator();
        check_spawnv();
        exit(6);
    }
    check_initrd();
    check_tmpfs();
    check_policy();
    check_heap();
    check_allocator();
    exit(5);
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    runtime::write_bytes(b"cat panic\r\n");
    runtime::exit(4);
}
