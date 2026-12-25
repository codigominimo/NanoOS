//! Shared ring-3 runtime for nano-user, nano-helper and nano-cat.
//!
//! Every user program is a separate `no_std` binary, so this file is included
//! as a module (`mod runtime;`) by each of them.  It wraps `int 0x80` with the
//! 32-bit (`ebx/ecx/edx` -> `edx:eax`) and 64-bit (`rdi/rsi/rdx` -> `rax`)
//! conventions, provides console and formatted-output helpers (64-bit clean on
//! both targets), typed file-system wrappers, accessors for the startup stack
//! and a general-purpose `brk`-based heap allocator.
//!
//! Startup stack contract: the kernel enters `_start` with the initial stack
//! pointer pointing at the `argc` word.  The word array that follows is
//! `argv[0..argc]`, a null pointer, `envp[0..envc]` and another null pointer;
//! the strings live above the arrays and are NUL-terminated.  `_start` passes
//! that pointer to `user_main(start)`, which wraps it in [`Startup`].
//!
//! Heap allocator contract: [`Heap`] manages a contiguous sequence of 16-byte
//! aligned blocks starting at the initial program break.  Each block begins
//! with a 16-byte header holding its total size (low bit set while used) and
//! the size of the preceding physical block.  `alloc` is first-fit with
//! splitting, `free` coalesces with free neighbours, `realloc` grows or
//! shrinks in place when possible and otherwise moves the contents, and any
//! trailing free space is returned to the kernel by shrinking `brk` in whole
//! pages.  Memory is zero on first use but is *not* re-zeroed when a freed
//! block is reused.

#![allow(dead_code)]

pub const SYS_WRITE: u64 = 1;
pub const SYS_EXIT: u64 = 2;
pub const SYS_GETPID: u64 = 3;
pub const SYS_YIELD: u64 = 4;
pub const SYS_SLEEP: u64 = 5;
pub const SYS_UPTIME: u64 = 6;
pub const SYS_FAULT_PROBE: u64 = 7;
pub const SYS_SPAWN: u64 = 8;
pub const SYS_WAIT: u64 = 9;
pub const SYS_ARG: u64 = 10;
pub const SYS_CLOCK: u64 = 11;
pub const SYS_CLOCK_MS: u64 = 12;
pub const SYS_WAIT_STATUS: u64 = 13;
pub const SYS_OPEN: u64 = 14;
pub const SYS_READ: u64 = 15;
pub const SYS_CLOSE: u64 = 16;
pub const SYS_SPAWN_PATH: u64 = 17;
pub const SYS_BRK: u64 = 18;
pub const SYS_SEEK: u64 = 19;
pub const SYS_UNLINK: u64 = 20;
pub const SYS_SPAWNV: u64 = 21;
pub const SYS_MKDIR: u64 = 22;
pub const SYS_RENAME: u64 = 23;
pub const SYS_RMDIR: u64 = 24;
pub const SYS_STAT: u64 = 25;
pub const SYS_CHMOD: u64 = 26;
pub const SYS_CHOWN: u64 = 27;
pub const SYS_UTIMENS: u64 = 28;
pub const SYS_MOUNT: u64 = 29;
pub const SYS_MOUNT_GET: u64 = 30;
pub const SYS_SNAPSHOT_SAVE: u64 = 31;
pub const SYS_SNAPSHOT_RESTORE: u64 = 32;
pub const SYS_SNAPSHOT_DISCARD: u64 = 33;
pub const SYS_STORE_FORMAT: u64 = 34;
pub const SYS_STORE_SAVE: u64 = 35;
pub const SYS_STORE_LOAD: u64 = 36;
pub const SYS_STORE_VERIFY: u64 = 37;
pub const SYS_STORE_DELETE: u64 = 38;
pub const SYS_STORE_STATUS: u64 = 39;
pub const SYS_DUP: u64 = 40;
pub const SYS_DUP2: u64 = 41;
pub const SYS_FCNTL: u64 = 42;
pub const SYS_FORK: u64 = 43;
pub const SYS_EXEC: u64 = 44;
pub const SYS_PIPE: u64 = 45;
pub const SYS_POLL: u64 = 46;
pub const SYS_EPOLL_CREATE1: u64 = 47;
pub const SYS_EPOLL_CTL: u64 = 48;
pub const SYS_EPOLL_WAIT: u64 = 49;
pub const SYS_SELECT: u64 = 50;
pub const SYS_PIPE2: u64 = 51;
pub const SYS_PSELECT: u64 = 52;
pub const SYS_PPOLL: u64 = 53;
pub const SYS_EPOLL_PWAIT: u64 = 54;

pub const F_GETFD: u64 = 1;
pub const F_SETFD: u64 = 2;
pub const F_GETFL: u64 = 3;
pub const F_SETFL: u64 = 4;
pub const F_SETPIPE_SZ: u64 = 1031;
pub const F_GETPIPE_SZ: u64 = 1032;
pub const FD_CLOEXEC: u64 = 1;
pub const O_NONBLOCK: u64 = 32;
pub const PIPE_CLOEXEC: u64 = 1;
pub const PIPE_NONBLOCK: u64 = 2;
pub const PIPE2_CLOEXEC: u64 = 0x8_0000;
pub const PIPE2_NONBLOCK: u64 = 0x800;

pub const POLLIN: i16 = 0x0001;
pub const POLLOUT: i16 = 0x0004;
pub const POLLERR: i16 = 0x0008;
pub const POLLHUP: i16 = 0x0010;
pub const POLLRDHUP: i16 = 0x2000;
pub const POLLNVAL: i16 = 0x0020;
pub const POLL_MAX_FDS: usize = 16;

pub const EPOLL_CLOEXEC: u64 = 1;
pub const EPOLL_CTL_ADD: u64 = 1;
pub const EPOLL_CTL_DEL: u64 = 2;
pub const EPOLL_CTL_MOD: u64 = 3;
pub const EPOLLIN: u32 = 0x001;
pub const EPOLLOUT: u32 = 0x004;
pub const EPOLLERR: u32 = 0x008;
pub const EPOLLHUP: u32 = 0x010;
pub const EPOLLRDHUP: u32 = 0x2000;
pub const EPOLLONESHOT: u32 = 1 << 30;
pub const EPOLLET: u32 = 1 << 31;
pub const EPOLL_MAX_EVENTS: usize = 16;
pub const SELECT_MAX_FDS: u32 = 64;

/// One packed 12-byte `epoll_event` record matching the `SYS_EPOLL_*` ABI:
/// `events` at offset 0 and the opaque `data` cookie at offset 4.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct EpollEvent {
    events: u32,
    data: u64,
}

impl EpollEvent {
    pub const fn new(events: u32, data: u64) -> Self {
        Self { events, data }
    }

    pub fn events(&self) -> u32 {
        unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(self.events)) }
    }

    pub fn data(&self) -> u64 {
        unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(self.data)) }
    }
}

/// 16-byte packed request block for `SYS_EPOLL_WAIT`: output record pointer
/// at offset 0, maximum record count at offset 8 and signed timeout in
/// milliseconds at offset 12.
#[repr(C)]
struct EpollWaitBlock {
    events: u64,
    maxevents: u32,
    timeout_ms: i32,
}

/// 24-byte packed fd-set block for `SYS_SELECT`: three `u64` bitmaps where
/// bit `fd` (0..63) selects descriptor `fd`.  Ready bits replace the inputs.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SelectSet {
    pub readfds: u64,
    pub writefds: u64,
    pub exceptfds: u64,
}

impl SelectSet {
    pub const fn new() -> Self {
        Self {
            readfds: 0,
            writefds: 0,
            exceptfds: 0,
        }
    }

    pub fn clear(&mut self) {
        self.readfds = 0;
        self.writefds = 0;
        self.exceptfds = 0;
    }
}

/// One 8-byte `pollfd` record matching the `SYS_POLL` ABI.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

impl PollFd {
    pub const fn new(fd: i32, events: i16) -> Self {
        Self {
            fd,
            events,
            revents: 0,
        }
    }
}

pub const KIND_FILE: u8 = 1;
pub const KIND_DIR: u8 = 2;
pub const SOURCE_INITRD: u8 = 1;
pub const SOURCE_TMPFS: u8 = 2;
pub const FSTYPE_INITRD: u8 = 1;
pub const FSTYPE_OVERLAY: u8 = 2;
pub const FSTYPE_TMPFS: u8 = 3;
pub const MNT_RDONLY: u8 = 1;
pub const MNT_NOEXEC: u8 = 2;
pub const PATH_LIMIT: usize = 256;

pub const PAGE_SIZE: u64 = 4096;

pub const O_RDONLY: u64 = 0;
pub const O_WRONLY: u64 = 1;
pub const O_RDWR: u64 = 2;
pub const O_CREAT: u64 = 4;
pub const O_TRUNC: u64 = 8;
pub const O_APPEND: u64 = 16;

pub const SEEK_SET: u64 = 0;
pub const SEEK_CUR: u64 = 1;
pub const SEEK_END: u64 = 2;

#[cfg(target_arch = "x86_64")]
pub fn syscall3(number: u64, a: u64, b: u64, c: u64) -> i64 {
    let result: i64;
    unsafe {
        core::arch::asm!(
            "int 0x80",
            inlateout("rax") number as i64 => result,
            in("rdi") a,
            in("rsi") b,
            in("rdx") c,
            options(nostack)
        );
    }
    result
}

#[cfg(target_arch = "x86")]
pub fn syscall3(number: u64, a: u64, b: u64, c: u64) -> i64 {
    // 64-bit results come back as edx:eax; 32-bit services leave edx = 0.
    let low: u32;
    let high: u32;
    unsafe {
        core::arch::asm!(
            "int 0x80",
            inlateout("eax") number as u32 => low,
            in("ebx") a as u32,
            in("ecx") b as u32,
            inlateout("edx") c as u32 => high,
            options(nostack)
        );
    }
    (((high as u64) << 32) | low as u64) as i64
}

pub fn exit(code: u64) -> ! {
    syscall3(SYS_EXIT, code, 0, 0);
    loop {}
}

pub fn yield_now() -> i64 {
    syscall3(SYS_YIELD, 0, 0, 0)
}

pub fn getpid() -> i64 {
    syscall3(SYS_GETPID, 0, 0, 0)
}

/// Duplicate the calling ring-3 task.  The parent receives the child's tagged
/// PID and the child receives 0; both share the same open-file descriptions.
pub fn fork() -> i64 {
    syscall3(SYS_FORK, 0, 0, 0)
}

/// Replace the calling task's address space and startup frame with the ELF
/// named by a packed `spawnv`-style block (path, extra args, empty string).
/// `arg` becomes the new legacy `SYS_ARG` word.  Only returns (with -1) when
/// validation or loading fails, leaving the caller and its descriptors intact.
pub fn execv(block: &[u8], arg: u64) -> i64 {
    syscall3(SYS_EXEC, block.as_ptr() as u64, block.len() as u64, arg)
}

pub fn write(fd: u64, bytes: &[u8]) -> i64 {
    syscall3(SYS_WRITE, fd, bytes.as_ptr() as u64, bytes.len() as u64)
}

pub fn write_bytes(bytes: &[u8]) -> i64 {
    write(1, bytes)
}

pub fn write_str(text: &str) -> i64 {
    write_bytes(text.as_bytes())
}

pub fn write_u64(mut value: u64) {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    if value == 0 {
        write_str("0");
        return;
    }
    while value > 0 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    let mut text = [0u8; 20];
    for index in 0..count {
        text[index] = digits[count - index - 1];
    }
    write_bytes(&text[..count]);
}

pub fn write_i64(value: i64) {
    if value < 0 {
        write_str("-");
        write_u64(value.unsigned_abs());
    } else {
        write_u64(value as u64);
    }
}

pub fn write_hex(value: u64) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    write_str("0x");
    if value == 0 {
        write_str("0");
        return;
    }
    let mut started = false;
    let mut shift = 60i32;
    while shift >= 0 {
        let digit = ((value >> (shift as u32)) & 0xF) as usize;
        if digit != 0 || started {
            started = true;
            let byte = [HEX[digit]];
            write_bytes(&byte);
        }
        shift -= 4;
    }
}

pub fn open(flags: u64, path: &[u8]) -> i64 {
    syscall3(SYS_OPEN, flags, path.as_ptr() as u64, path.len() as u64)
}

pub fn read(fd: u64, buffer: &mut [u8]) -> i64 {
    syscall3(SYS_READ, fd, buffer.as_mut_ptr() as u64, buffer.len() as u64)
}

pub fn close(fd: u64) -> i64 {
    syscall3(SYS_CLOSE, fd, 0, 0)
}

/// Duplicate `fd` to the lowest free descriptor, sharing the open-file
/// description (and its offset); the new descriptor has close-on-spawn clear.
pub fn dup(fd: u64) -> i64 {
    syscall3(SYS_DUP, fd, 0, 0)
}

/// Make `newfd` refer to the same description as `oldfd`, closing any previous
/// descriptor at `newfd`.  The new descriptor has close-on-spawn clear.
pub fn dup2(oldfd: u64, newfd: u64) -> i64 {
    syscall3(SYS_DUP2, oldfd, newfd, 0)
}

/// `fcntl` subset: `F_GETFD`/`F_SETFD` (per-descriptor close-on-spawn using
/// `FD_CLOEXEC`), `F_GETFL` (shared access mode plus `O_APPEND`/`O_NONBLOCK`)
/// and `F_SETFL` (`O_NONBLOCK` on pipe descriptions).
pub fn fcntl(fd: u64, command: u64, argument: u64) -> i64 {
    syscall3(SYS_FCNTL, fd, command, argument)
}

/// Create an anonymous pipe.  `flags` may combine `PIPE_CLOEXEC` (both new
/// descriptors close-on-spawn/exec) and `PIPE_NONBLOCK` (both ends start
/// nonblocking).  On success writes `[read_fd, write_fd]` to `fds` and returns
/// 0; returns -1 without side effects on invalid flags, buffer, fd capacity or
/// resource exhaustion.
pub fn pipe_flags(flags: u64, fds: &mut [u32; 2]) -> i64 {
    syscall3(SYS_PIPE, flags, fds.as_mut_ptr() as u64, 0)
}

/// Linux-flag anonymous pipe (`SYS_PIPE2`): `PIPE2_CLOEXEC` marks both new
/// descriptors close-on-exec and `PIPE2_NONBLOCK` starts both ends
/// nonblocking.  Writes `[read_fd, write_fd]` and returns 0, or -1 without
/// side effects on invalid flags, buffer or resource exhaustion.
pub fn pipe2(flags: u64, fds: &mut [u32; 2]) -> i64 {
    syscall3(SYS_PIPE2, flags, fds.as_mut_ptr() as u64, 0)
}

/// Wait for readiness on up to `POLL_MAX_FDS` descriptors.  `timeout_ms < 0`
/// waits indefinitely, `0` polls immediately, and a positive value sleeps for
/// at most that many milliseconds; returns the number of entries with nonzero
/// `revents`, `0` on timeout, or `-1` on invalid arguments.  The timeout is a
/// signed 32-bit millisecond value on both architectures.
pub fn poll(fds: &mut [PollFd], timeout_ms: i32) -> i64 {
    syscall3(
        SYS_POLL,
        fds.as_mut_ptr() as u64,
        fds.len() as u64,
        timeout_ms as u64,
    )
}

/// Create an epoll instance.  `flags` may be `0` or `EPOLL_CLOEXEC`; returns a
/// new descriptor or `-1`.
pub fn epoll_create1(flags: u64) -> i64 {
    syscall3(SYS_EPOLL_CREATE1, flags, 0, 0)
}

/// Add (`EPOLL_CTL_ADD`), modify (`EPOLL_CTL_MOD`) or remove (`EPOLL_CTL_DEL`)
/// the interest for `fd` in `epfd`.  `ADD`/`MOD` read the packed 12-byte
/// `EpollEvent` at `event`; `DEL` ignores the pointer.  The kernel receives
/// the operation in bits 8..15 and the target fd in bits 0..7 of argument `b`.
pub fn epoll_ctl(epfd: u64, op: u64, fd: u64, event: Option<&EpollEvent>) -> i64 {
    if op > 0xff || fd > 0xff {
        return -1;
    }
    let event_pointer = event.map_or(0, |value| value as *const EpollEvent as u64);
    syscall3(
        SYS_EPOLL_CTL,
        epfd,
        (op << 8) | fd,
        event_pointer,
    )
}

/// Wait for ready interests in `epfd`.  Returns the number of packed
/// `EpollEvent` records written to `events`, `0` on timeout, or `-1` on
/// invalid arguments.  `timeout_ms < 0` waits indefinitely, `0` polls
/// immediately and a positive value sleeps for at most that many milliseconds.
pub fn epoll_wait(epfd: u64, events: &mut [EpollEvent], timeout_ms: i32) -> i64 {
    let block = EpollWaitBlock {
        events: events.as_mut_ptr() as u64,
        maxevents: events.len() as u32,
        timeout_ms,
    };
    syscall3(
        SYS_EPOLL_WAIT,
        epfd,
        &block as *const EpollWaitBlock as u64,
        0,
    )
}

/// `epoll_wait` with the `epoll_pwait` ABI (`SYS_EPOLL_PWAIT`).  Signals are
/// not implemented, so the implicit signal mask is always empty and the
/// readiness engine and timeout behavior match `epoll_wait`.
pub fn epoll_pwait(epfd: u64, events: &mut [EpollEvent], timeout_ms: i32) -> i64 {
    let block = EpollWaitBlock {
        events: events.as_mut_ptr() as u64,
        maxevents: events.len() as u32,
        timeout_ms,
    };
    syscall3(
        SYS_EPOLL_PWAIT,
        epfd,
        &block as *const EpollWaitBlock as u64,
        0,
    )
}

/// Wait using `SYS_SELECT` over three 64-bit fd-set bitmaps.  `nfds` (0..64)
/// bounds the descriptors examined; bits at or above it are ignored.  Bit
/// `fd` corresponds to descriptor `fd` in each set.  Ready bits replace the
/// input masks in `set` and the total number of ready bits is returned, `0`
/// on timeout, or `-1` on invalid arguments or an invalid requested fd.
pub fn select(set: &mut SelectSet, nfds: u32, timeout_ms: i32) -> i64 {
    syscall3(
        SYS_SELECT,
        set as *mut SelectSet as u64,
        nfds as u64,
        timeout_ms as u64,
    )
}

/// `select` with the `pselect` ABI (`SYS_PSELECT`).  Signals are not
/// implemented, so the implicit signal mask is always empty and the three
/// 64-bit fd-set bitmaps and timeout semantics match `select`.
pub fn pselect(set: &mut SelectSet, nfds: u32, timeout_ms: i32) -> i64 {
    syscall3(
        SYS_PSELECT,
        set as *mut SelectSet as u64,
        nfds as u64,
        timeout_ms as u64,
    )
}

/// `poll` with the `ppoll` ABI (`SYS_PPOLL`).  Signals are not implemented,
/// so the implicit signal mask is always empty and the readiness engine and
/// timeout behavior match `poll`.
pub fn ppoll(fds: &mut [PollFd], timeout_ms: i32) -> i64 {
    syscall3(
        SYS_PPOLL,
        fds.as_mut_ptr() as u64,
        fds.len() as u64,
        timeout_ms as u64,
    )
}

/// Mark (or unmark) descriptor `fd` as close-on-spawn for later spawns.
pub fn set_cloexec(fd: u64, enabled: bool) -> i64 {
    fcntl(
        fd,
        F_SETFD,
        if enabled { FD_CLOEXEC } else { 0 },
    )
}

/// Move the descriptor offset.  `offset` is a signed 32-bit value in the
/// kernel ABI, so both targets carry it in one register (`esi`/`ecx`).
pub fn seek(fd: u64, offset: i64, whence: u64) -> i64 {
    syscall3(SYS_SEEK, fd, offset as u64, whence)
}

pub fn unlink(path: &[u8]) -> i64 {
    syscall3(SYS_UNLINK, path.as_ptr() as u64, path.len() as u64, 0)
}

pub fn mkdir(path: &[u8]) -> i64 {
    syscall3(SYS_MKDIR, path.as_ptr() as u64, path.len() as u64, 0)
}

pub fn rmdir(path: &[u8]) -> i64 {
    syscall3(SYS_RMDIR, path.as_ptr() as u64, path.len() as u64, 0)
}

/// Rename or atomically replace `old_path` with `new_path`.  The kernel ABI
/// packs both NUL-terminated paths into one block.
pub fn rename(old_path: &[u8], new_path: &[u8]) -> i64 {
    let mut block = [0u8; PATH_LIMIT * 2 + 2];
    if old_path.is_empty()
        || new_path.is_empty()
        || old_path.len() > PATH_LIMIT
        || new_path.len() > PATH_LIMIT
    {
        return -1;
    }
    let mut length = 0usize;
    block[..old_path.len()].copy_from_slice(old_path);
    length += old_path.len();
    block[length] = 0;
    length += 1;
    block[length..length + new_path.len()].copy_from_slice(new_path);
    length += new_path.len();
    block[length] = 0;
    length += 1;
    syscall3(SYS_RENAME, block.as_ptr() as u64, length as u64, 0)
}

/// Fetch the 32-byte stat record for `path` (kind, source, mode, uid, gid,
/// u64 size, created/modified/accessed, open_refs).
pub fn stat_path(path: &[u8], out: &mut [u8; 32]) -> i64 {
    syscall3(
        SYS_STAT,
        path.as_ptr() as u64,
        path.len() as u64,
        out.as_mut_ptr() as u64,
    )
}

pub fn chmod(path: &[u8], mode: u64) -> i64 {
    syscall3(SYS_CHMOD, path.as_ptr() as u64, path.len() as u64, mode)
}

pub fn chown(path: &[u8], uid: u64, gid: u64) -> i64 {
    let packed = ((uid & 0xffff) << 16) | (gid & 0xffff);
    syscall3(SYS_CHOWN, path.as_ptr() as u64, path.len() as u64, packed)
}

pub fn utimens(path: &[u8], seconds: u64) -> i64 {
    syscall3(SYS_UTIMENS, path.as_ptr() as u64, path.len() as u64, seconds)
}

/// Apply (op 0) or remove (op 1) a mount policy entry.  The control block is
/// `op, fstype, flags, 0, uid:u16, gid:u16, file_mode:u16, dir_mode:u16,
/// path_len:u16, 0:u16, path...` in little endian.
pub fn mount_apply(
    op: u8,
    fstype: u8,
    flags: u8,
    uid: u16,
    gid: u16,
    file_mode: u16,
    dir_mode: u16,
    path: &[u8],
) -> i64 {
    if path.is_empty() || path.len() > PATH_LIMIT {
        return -1;
    }
    let mut block = [0u8; 16 + PATH_LIMIT];
    block[0] = op;
    block[1] = fstype;
    block[2] = flags;
    block[3] = 0;
    block[4] = uid as u8;
    block[5] = (uid >> 8) as u8;
    block[6] = gid as u8;
    block[7] = (gid >> 8) as u8;
    block[8] = file_mode as u8;
    block[9] = (file_mode >> 8) as u8;
    block[10] = dir_mode as u8;
    block[11] = (dir_mode >> 8) as u8;
    block[12] = path.len() as u8;
    block[13] = (path.len() >> 8) as u8;
    block[14] = 0;
    block[15] = 0;
    block[16..16 + path.len()].copy_from_slice(path);
    syscall3(
        SYS_MOUNT,
        block.as_ptr() as u64,
        (16 + path.len()) as u64,
        0,
    )
}

/// Read one 272-byte mount policy record: fstype, flags, uid, gid, file_mode,
/// dir_mode, path_len, reserved, then 256 path bytes.
pub fn mount_get(index: u64, out: &mut [u8; 272]) -> i64 {
    syscall3(SYS_MOUNT_GET, index, out.as_mut_ptr() as u64, 0)
}

pub fn snapshot_save() -> i64 {
    syscall3(SYS_SNAPSHOT_SAVE, 0, 0, 0)
}

pub fn snapshot_restore() -> i64 {
    syscall3(SYS_SNAPSHOT_RESTORE, 0, 0, 0)
}

pub fn snapshot_discard() -> i64 {
    syscall3(SYS_SNAPSHOT_DISCARD, 0, 0, 0)
}

/// Formatting the persistent store is kernel/shell-only; ring 3 gets -1.
pub fn store_format() -> i64 {
    syscall3(SYS_STORE_FORMAT, 0, 0, 0)
}

pub fn store_save(name: &[u8]) -> i64 {
    syscall3(SYS_STORE_SAVE, name.as_ptr() as u64, name.len() as u64, 0)
}

pub fn store_load(name: &[u8]) -> i64 {
    syscall3(SYS_STORE_LOAD, name.as_ptr() as u64, name.len() as u64, 0)
}

/// Verify a named snapshot.  On success `out` receives the payload CRC32 at
/// bytes 0..4 and the payload length at bytes 4..8 (little endian).
pub fn store_verify(name: &[u8], out: &mut [u8; 8]) -> i64 {
    syscall3(
        SYS_STORE_VERIFY,
        name.as_ptr() as u64,
        name.len() as u64,
        out.as_mut_ptr() as u64,
    )
}

pub fn store_delete(name: &[u8]) -> i64 {
    syscall3(SYS_STORE_DELETE, name.as_ptr() as u64, name.len() as u64, 0)
}

/// Read the 64-byte store status record (present, formatted, recovered,
/// generation, disk sectors, slot count, used slots, bytes, counters).
pub fn store_status(out: &mut [u8; 64]) -> i64 {
    syscall3(SYS_STORE_STATUS, out.as_mut_ptr() as u64, 0, 0)
}

/// Spawn an executable by path with arguments.  `block` is a sequence of
/// NUL-terminated strings (path first, then the extra arguments) terminated by
/// an empty string, i.e. ending in two NUL bytes; `arg` is the legacy `SYS_ARG`
/// startup word.
pub fn spawnv(block: &[u8], arg: u64) -> i64 {
    syscall3(
        SYS_SPAWNV,
        block.as_ptr() as u64,
        block.len() as u64,
        arg,
    )
}

/// Format `value` as decimal ASCII digits into `out`, returning the length.
pub fn format_u64(mut value: u64, out: &mut [u8]) -> usize {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    if value == 0 {
        if out.is_empty() {
            return 0;
        }
        out[0] = b'0';
        return 1;
    }
    while value > 0 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    if out.len() < count {
        return 0;
    }
    let mut index = 0usize;
    while index < count {
        out[index] = digits[count - 1 - index];
        index += 1;
    }
    count
}

/// Build a `spawnv` block from a path and extra arguments and invoke it.  The
/// encoded block is at most 512 bytes with each argument at most 64 bytes.
pub fn spawnv_args(path: &[u8], arguments: &[&[u8]]) -> i64 {
    let mut block = [0u8; 512];
    let length = match encode_spawnv_block(path, arguments, &mut block) {
        Some(length) => length,
        None => return -1,
    };
    spawnv(&block[..length], 0)
}

/// Build the same packed block for `exec` and invoke it with `arg`.
pub fn execv_args(path: &[u8], arguments: &[&[u8]], arg: u64) -> i64 {
    let mut block = [0u8; 512];
    let length = match encode_spawnv_block(path, arguments, &mut block) {
        Some(length) => length,
        None => return -1,
    };
    execv(&block[..length], arg)
}

fn encode_spawnv_block(path: &[u8], arguments: &[&[u8]], block: &mut [u8; 512]) -> Option<usize> {
    let mut length = 0usize;
    let mut emit = |part: &[u8]| -> bool {
        if part.is_empty() || part.len() > 64 || length + part.len() + 1 > block.len() - 1 {
            return false;
        }
        block[length..length + part.len()].copy_from_slice(part);
        length += part.len();
        block[length] = 0;
        length += 1;
        true
    };
    if !emit(path) {
        return None;
    }
    for argument in arguments {
        if !emit(argument) {
            return None;
        }
    }
    block[length] = 0;
    length += 1;
    Some(length)
}

pub fn current_brk() -> i64 {
    syscall3(SYS_BRK, 0, 0, 0)
}

pub fn brk(address: u64) -> i64 {
    syscall3(SYS_BRK, address, 0, 0)
}

/// Accessor for the process startup stack built by the kernel.
///
/// The pointer must be the value passed to `user_main` by `_start`; the
/// referenced stack words and strings stay valid for the lifetime of the
/// process.
#[derive(Clone, Copy)]
pub struct Startup {
    base: *const usize,
}

impl Startup {
    /// # Safety
    /// `stack` must point at the `argc` word of the initial user stack.
    pub unsafe fn from_stack(stack: *const usize) -> Self {
        Self { base: stack }
    }

    pub fn argc(&self) -> usize {
        unsafe { *self.base }
    }

    fn argv_slot(&self, index: usize) -> *const *const u8 {
        unsafe { (self.base.add(1) as *const *const u8).add(index) }
    }

    fn envp_base(&self) -> *const *const u8 {
        unsafe { (self.base.add(1) as *const *const u8).add(self.argc() + 1) }
    }

    fn string_at(slot: *const *const u8) -> Option<&'static [u8]> {
        unsafe {
            let pointer = *slot;
            if pointer.is_null() {
                return None;
            }
            let mut length = 0usize;
            loop {
                if length > 4096 {
                    return None;
                }
                if *pointer.add(length) == 0 {
                    break;
                }
                length += 1;
            }
            Some(core::slice::from_raw_parts(pointer, length))
        }
    }

    /// The `index`-th argument, or `None` when out of range.
    pub fn arg(&self, index: usize) -> Option<&'static [u8]> {
        if index >= self.argc() {
            return None;
        }
        Self::string_at(self.argv_slot(index))
    }

    /// Number of `NAME=value` environment strings.
    pub fn env_count(&self) -> usize {
        let base = self.envp_base();
        let mut count = 0usize;
        loop {
            if unsafe { *base.add(count) }.is_null() {
                return count;
            }
            count += 1;
            if count > 64 {
                return count;
            }
        }
    }

    /// The `index`-th environment string, or `None` when out of range.
    pub fn env(&self, index: usize) -> Option<&'static [u8]> {
        let base = self.envp_base();
        let mut current = 0usize;
        loop {
            if current > 64 {
                return None;
            }
            let entry = Self::string_at(unsafe { base.add(current) })?;
            if current == index {
                return Some(entry);
            }
            current += 1;
        }
    }

    /// Look up an environment variable and return its value (bytes after `=`).
    pub fn env_get(&self, name: &[u8]) -> Option<&'static [u8]> {
        let mut index = 0usize;
        loop {
            let entry = self.env(index)?;
            if entry.len() > name.len()
                && &entry[..name.len()] == name
                && entry[name.len()] == b'='
            {
                return Some(&entry[name.len() + 1..]);
            }
            index += 1;
        }
    }
}

fn align_up(value: u64, alignment: u64) -> Option<u64> {
    let add = alignment.checked_sub(1)?;
    let sum = value.checked_add(add)?;
    Some(sum & !add)
}

/// General-purpose free-list heap allocator on top of `SYS_BRK`.
///
/// Blocks are kept in address order and carry boundary tags so `free` can
/// coalesce with both neighbours and `realloc` can grow or shrink in place
/// when the adjacent free space allows.  `alloc` serves the first block that
/// fits (splitting off a free front padding block for alignments above 16 and
/// a free tail block when the remainder is at least [`Heap::MIN_BLOCK`]).
/// When no block fits, the trailing free block is extended or a fresh block is
/// appended, growing `brk` a page at a time.  `free` shrinks `brk` whenever
/// the top of the heap is free, returning whole pages to the kernel.
pub struct Heap {
    base: u64,
    blocks_end: u64,
    mapped_end: u64,
    allocations: u32,
    frees: u32,
    reallocs: u32,
    brk_grows: u32,
    brk_shrinks: u32,
}

impl Heap {
    /// Size of the header in front of every block.
    pub const HEADER: u64 = 16;
    /// Smallest block (header plus 16 bytes of payload) the allocator uses.
    pub const MIN_BLOCK: u64 = 32;
    /// Alignment granularity of block sizes and returned pointers.
    pub const GRANULARITY: u64 = 16;
    const USED_BIT: u64 = 1;
    const SIZE_MASK: u64 = !0xF;

    /// Query the initial program break.  Fails if `brk` is unavailable or the
    /// break is not page aligned.
    pub fn new() -> Option<Self> {
        let base = current_brk();
        if base <= 0 {
            return None;
        }
        let base = base as u64;
        if base & (PAGE_SIZE - 1) != 0 {
            return None;
        }
        Some(Self {
            base,
            blocks_end: base,
            mapped_end: base,
            allocations: 0,
            frees: 0,
            reallocs: 0,
            brk_grows: 0,
            brk_shrinks: 0,
        })
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    /// Current end of the mapped heap (the value last passed to `brk`).
    pub fn brk_end(&self) -> u64 {
        self.mapped_end
    }

    /// Sum of the payload capacities of all live blocks.
    pub fn bytes_in_use(&self) -> u64 {
        let mut total = 0u64;
        let mut current = self.base;
        unsafe {
            while current < self.blocks_end {
                let flags = Self::read_word(current);
                let size = flags & Self::SIZE_MASK;
                if size < Self::MIN_BLOCK {
                    break;
                }
                if flags & Self::USED_BIT != 0 {
                    total += size - Self::HEADER;
                }
                current += size;
            }
        }
        total
    }

    /// Number of currently allocated blocks.
    pub fn live_blocks(&self) -> usize {
        let mut count = 0usize;
        let mut current = self.base;
        unsafe {
            while current < self.blocks_end {
                let flags = Self::read_word(current);
                let size = flags & Self::SIZE_MASK;
                if size < Self::MIN_BLOCK {
                    break;
                }
                if flags & Self::USED_BIT != 0 {
                    count += 1;
                }
                current += size;
            }
        }
        count
    }

    pub fn allocation_count(&self) -> u32 {
        self.allocations
    }

    pub fn free_count(&self) -> u32 {
        self.frees
    }

    pub fn realloc_count(&self) -> u32 {
        self.reallocs
    }

    pub fn brk_grow_count(&self) -> u32 {
        self.brk_grows
    }

    pub fn brk_shrink_count(&self) -> u32 {
        self.brk_shrinks
    }

    unsafe fn read_word(address: u64) -> u64 {
        core::ptr::read_volatile(address as *const u64)
    }

    unsafe fn write_word(address: u64, value: u64) {
        core::ptr::write_volatile(address as *mut u64, value);
    }

    unsafe fn block_size(address: u64) -> u64 {
        Self::read_word(address) & Self::SIZE_MASK
    }

    unsafe fn block_used(address: u64) -> bool {
        Self::read_word(address) & Self::USED_BIT != 0
    }

    unsafe fn block_prev(address: u64) -> u64 {
        Self::read_word(address + 8)
    }

    unsafe fn write_header(address: u64, size: u64, used: bool, prev_size: u64) {
        let flags = size | if used { Self::USED_BIT } else { 0 };
        Self::write_word(address, flags);
        Self::write_word(address + 8, prev_size);
    }

    /// Compute the front padding needed to return a pointer aligned to
    /// `align` and the minimum total size of the used block.  Returns
    /// `(front, min_used)` where `front` is 0 or at least `MIN_BLOCK`.
    fn layout(start: u64, align: u64, payload: u64) -> Option<(u64, u64)> {
        let min_used = Self::HEADER.checked_add(payload)?;
        let mut aligned = align_up(start.checked_add(Self::HEADER)?, align)?;
        let mut front = aligned
            .checked_sub(Self::HEADER)?
            .checked_sub(start)?;
        if front != 0 && front < Self::MIN_BLOCK {
            aligned = aligned.checked_add(align)?;
            front = aligned
                .checked_sub(Self::HEADER)?
                .checked_sub(start)?;
        }
        Some((front, min_used))
    }

    fn ensure_mapped(&mut self, end: u64) -> bool {
        if end <= self.mapped_end {
            return true;
        }
        let Some(target) = align_up(end, PAGE_SIZE) else {
            return false;
        };
        if target == 0 || brk(target) != target as i64 {
            return false;
        }
        self.mapped_end = target;
        self.brk_grows += 1;
        true
    }

    /// Turn the free block `[block, block + block_total)` into a used block
    /// (optionally preceded by `front` bytes of free padding) and a free tail
    /// when enough room remains.  Coalesces the tail with a free next block.
    fn take_block(
        &mut self,
        block: u64,
        block_total: u64,
        front: u64,
        payload: u64,
    ) -> *mut u8 {
        let min_used = Self::HEADER + payload;
        let used_start = block + front;
        let original_prev = unsafe { Self::block_prev(block) };
        let next_block = block + block_total;
        let remaining = block_total - front - min_used;
        let used_prev = if front > 0 { front } else { original_prev };
        if front > 0 {
            unsafe {
                Self::write_header(block, front, false, original_prev);
            }
        }
        if remaining >= Self::MIN_BLOCK {
            let used_total = min_used;
            unsafe {
                Self::write_header(used_start, used_total, true, used_prev);
            }
            let tail_start = used_start + used_total;
            let mut tail_size = remaining;
            let mut tail_end = next_block;
            if next_block < self.blocks_end && !unsafe { Self::block_used(next_block) } {
                let next_size = unsafe { Self::block_size(next_block) };
                tail_size += next_size;
                tail_end = next_block + next_size;
            }
            unsafe {
                Self::write_header(tail_start, tail_size, false, used_total);
            }
            if tail_end < self.blocks_end {
                unsafe {
                    Self::write_word(tail_end + 8, tail_size);
                }
            }
        } else {
            let used_total = block_total - front;
            unsafe {
                Self::write_header(used_start, used_total, true, used_prev);
            }
            if next_block < self.blocks_end {
                unsafe {
                    Self::write_word(next_block + 8, used_total);
                }
            }
        }
        self.allocations += 1;
        (used_start + Self::HEADER) as *mut u8
    }

    /// Allocate `size` bytes aligned to `align` (a power of two up to 4096).
    /// Returns a pointer that is at least 16-byte aligned (and `align`-byte
    /// aligned), or `None` when `size` is zero, `align` is invalid or `brk`
    /// cannot grow.  The first use of a freshly mapped page reads as zero;
    /// reused memory keeps whatever the previous owner left there.
    pub fn alloc(&mut self, size: usize, align: usize) -> Option<*mut u8> {
        if size == 0 || !align.is_power_of_two() || align > PAGE_SIZE as usize {
            return None;
        }
        let payload = align_up(size as u64, Self::GRANULARITY)?;
        if payload == 0 {
            return None;
        }
        let align = align as u64;

        // First fit over the existing physical block chain.
        let mut current = self.base;
        let mut last_start = 0u64;
        let mut last_total = 0u64;
        while current < self.blocks_end {
            let size_flags = unsafe { Self::read_word(current) };
            let total = size_flags & Self::SIZE_MASK;
            if total < Self::MIN_BLOCK {
                return None;
            }
            let next = current + total;
            if next > self.blocks_end {
                return None;
            }
            last_start = current;
            last_total = total;
            if size_flags & Self::USED_BIT == 0 {
                if let Some((front, min_used)) = Self::layout(current, align, payload) {
                    if let Some(required) = front.checked_add(min_used) {
                        if required <= total {
                            return Some(self.take_block(current, total, front, payload));
                        }
                    }
                }
            }
            current = next;
        }

        // No existing block fits.  Extend a trailing free block when present so
        // two free blocks never sit next to each other.
        if self.blocks_end > self.base {
            let last = last_start;
            if !unsafe { Self::block_used(last) } {
                let (front, min_used) = Self::layout(last, align, payload)?;
                let required = front.checked_add(min_used)?;
                let block_total = if required > last_total {
                    let extra = required - last_total;
                    let new_end = self.blocks_end.checked_add(extra)?;
                    if !self.ensure_mapped(new_end) {
                        return None;
                    }
                    let prev = unsafe { Self::block_prev(last) };
                    unsafe {
                        Self::write_header(last, required, false, prev);
                    }
                    self.blocks_end = new_end;
                    required
                } else {
                    last_total
                };
                return Some(self.take_block(last, block_total, front, payload));
            }
        }

        // Append a fresh block at the end of the block chain.
        let start = self.blocks_end;
        let (front, min_used) = Self::layout(start, align, payload)?;
        let total = front.checked_add(min_used)?;
        let end = start.checked_add(total)?;
        if !self.ensure_mapped(end) {
            return None;
        }
        let prev_size = if start == self.base { 0 } else { last_total };
        unsafe {
            Self::write_header(start, total, false, prev_size);
        }
        self.blocks_end = end;
        Some(self.take_block(start, total, front, payload))
    }

    /// Release a block returned by [`Heap::alloc`] or [`Heap::realloc`].
    /// Returns `false` (changing nothing) for a null pointer, an interior or
    /// foreign pointer, or a block that is already free.
    pub fn free(&mut self, pointer: *mut u8) -> bool {
        if pointer.is_null() {
            return false;
        }
        let address = pointer as u64;
        if address & 0xF != 0 || address < self.base + Self::HEADER {
            return false;
        }
        let start = address - Self::HEADER;
        if start >= self.blocks_end {
            return false;
        }
        let size_flags = unsafe { Self::read_word(start) };
        if size_flags & Self::USED_BIT == 0 {
            return false;
        }
        let mut size = size_flags & Self::SIZE_MASK;
        if size < Self::MIN_BLOCK || start + size > self.blocks_end {
            return false;
        }
        unsafe {
            Self::write_word(start, size);
        }

        // Coalesce with a free next block.
        let next = start + size;
        if next < self.blocks_end && !unsafe { Self::block_used(next) } {
            let next_size = unsafe { Self::block_size(next) };
            if next_size < Self::MIN_BLOCK || next + next_size > self.blocks_end {
                return false;
            }
            size += next_size;
            unsafe {
                Self::write_word(start, size);
            }
            let after = next + next_size;
            if after < self.blocks_end {
                unsafe {
                    Self::write_word(after + 8, size);
                }
            }
        }

        // Coalesce with a free previous block.
        let prev_size = unsafe { Self::block_prev(start) };
        if prev_size != 0 {
            if let Some(prev) = start.checked_sub(prev_size) {
                if prev >= self.base && !unsafe { Self::block_used(prev) } {
                    let prev_total = unsafe { Self::block_size(prev) };
                    let merged = prev_total + size;
                    unsafe {
                        Self::write_word(prev, merged);
                    }
                    let after = start + size;
                    if after < self.blocks_end {
                        unsafe {
                            Self::write_word(after + 8, merged);
                        }
                    }
                }
            }
        }
        self.frees += 1;
        self.shrink_tail();
        true
    }

    /// Shrink the used block at `start` to `payload` bytes and return the
    /// remainder as a free coalesced tail block when it is large enough.
    fn split_used_tail(&mut self, start: u64, payload: u64) -> bool {
        let total = unsafe { Self::block_size(start) };
        let needed = Self::HEADER + payload;
        if total < needed || total - needed < Self::MIN_BLOCK {
            return false;
        }
        let prev_size = unsafe { Self::block_prev(start) };
        unsafe {
            Self::write_header(start, needed, true, prev_size);
        }
        let tail = start + needed;
        let end = start + total;
        let mut tail_size = total - needed;
        let mut tail_end = end;
        if end < self.blocks_end && !unsafe { Self::block_used(end) } {
            let next_size = unsafe { Self::block_size(end) };
            if next_size < Self::MIN_BLOCK || end + next_size > self.blocks_end {
                return false;
            }
            tail_size += next_size;
            tail_end = end + next_size;
        }
        unsafe {
            Self::write_header(tail, tail_size, false, needed);
        }
        if tail_end < self.blocks_end {
            unsafe {
                Self::write_word(tail_end + 8, tail_size);
            }
        }
        self.shrink_tail();
        true
    }

    /// Resize a block, preserving its contents up to the smaller of the old
    /// and new sizes.  Shrinking never moves the block; growing uses a free
    /// next block when available and otherwise allocates a fresh block with
    /// 16-byte alignment and frees the old one.  Returns `None` without
    /// touching the block for a null/foreign/already-free pointer or a zero
    /// size.
    pub fn realloc(&mut self, pointer: *mut u8, new_size: usize) -> Option<*mut u8> {
        if pointer.is_null() || new_size == 0 {
            return None;
        }
        let address = pointer as u64;
        if address & 0xF != 0 || address < self.base + Self::HEADER {
            return None;
        }
        let start = address - Self::HEADER;
        if start >= self.blocks_end {
            return None;
        }
        let size_flags = unsafe { Self::read_word(start) };
        if size_flags & Self::USED_BIT == 0 {
            return None;
        }
        let old_total = size_flags & Self::SIZE_MASK;
        if old_total < Self::MIN_BLOCK || start + old_total > self.blocks_end {
            return None;
        }
        let old_payload = old_total - Self::HEADER;
        let payload = align_up(new_size as u64, Self::GRANULARITY)?;
        if payload == 0 {
            return None;
        }

        if payload <= old_payload {
            self.reallocs += 1;
            self.split_used_tail(start, payload);
            return Some(pointer);
        }

        // Grow in place into a free next block when it is large enough.
        let next = start + old_total;
        if next < self.blocks_end && !unsafe { Self::block_used(next) } {
            let next_size = unsafe { Self::block_size(next) };
            let available = old_total.checked_add(next_size)?;
            let needed = Self::HEADER.checked_add(payload)?;
            if needed <= available {
                let prev_size = unsafe { Self::block_prev(start) };
                let remaining = available - needed;
                let end = start + available;
                if remaining >= Self::MIN_BLOCK {
                    unsafe {
                        Self::write_header(start, needed, true, prev_size);
                    }
                    let tail = start + needed;
                    let mut tail_size = remaining;
                    let mut tail_end = end;
                    if end < self.blocks_end && !unsafe { Self::block_used(end) } {
                        let extra = unsafe { Self::block_size(end) };
                        tail_size += extra;
                        tail_end = end + extra;
                    }
                    unsafe {
                        Self::write_header(tail, tail_size, false, needed);
                    }
                    if tail_end < self.blocks_end {
                        unsafe {
                            Self::write_word(tail_end + 8, tail_size);
                        }
                    }
                    self.shrink_tail();
                } else {
                    unsafe {
                        Self::write_header(start, available, true, prev_size);
                    }
                    if end < self.blocks_end {
                        unsafe {
                            Self::write_word(end + 8, available);
                        }
                    }
                }
                self.reallocs += 1;
                return Some(pointer);
            }
        }

        // Move to a freshly allocated block and copy the old contents.
        let new_pointer = self.alloc(new_size, 16)?;
        let copy_bytes = core::cmp::min(old_payload, new_size as u64) as usize;
        unsafe {
            core::ptr::copy_nonoverlapping(pointer, new_pointer, copy_bytes);
        }
        self.free(pointer);
        self.reallocs += 1;
        Some(new_pointer)
    }

    /// Return trailing whole pages to the kernel by shrinking `brk`.
    fn shrink_tail(&mut self) {
        if self.blocks_end == self.base {
            if self.mapped_end > self.base && brk(self.base) == self.base as i64 {
                self.mapped_end = self.base;
                self.brk_shrinks += 1;
            }
            return;
        }
        let mut last = self.base;
        loop {
            let size = unsafe { Self::block_size(last) };
            if size < Self::MIN_BLOCK {
                return;
            }
            let next = last + size;
            if next >= self.blocks_end {
                break;
            }
            last = next;
        }
        if unsafe { Self::block_used(last) } {
            return;
        }
        let Some(keep) = align_up(last, PAGE_SIZE) else {
            return;
        };
        if keep >= self.mapped_end {
            return;
        }
        if keep == last {
            if brk(keep) == keep as i64 {
                self.mapped_end = keep;
                self.blocks_end = last;
                self.brk_shrinks += 1;
            }
        } else if keep - last >= Self::MIN_BLOCK {
            if brk(keep) == keep as i64 {
                unsafe {
                    Self::write_word(last, keep - last);
                }
                self.mapped_end = keep;
                self.blocks_end = keep;
                self.brk_shrinks += 1;
            }
        } else if brk(keep) == keep as i64 {
            // Less than MIN_BLOCK fits in the last page: leave that page
            // mapped as slack and drop the free block.
            self.mapped_end = keep;
            self.blocks_end = last;
            self.brk_shrinks += 1;
        }
    }
}
