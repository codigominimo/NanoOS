//! Ring-3 user programs, ELF loading, the initrd ramfs and system calls.
//!
//! Each user process owns a private address space created by
//! [`crate::paging::create_address_space`].  The three built-in programs
//! (`nano-user`, `nano-helper`, `nano-cat`) and two text files live in the
//! embedded read-only [`crate::ramfs`] initrd and are loaded by the minimal
//! ELF loader in this module into the fixed user window at `0x2000_0000`.
//! Executable segments must end below the growable heap at `0x2010_0000`.
//!
//! User code runs with CPL 3 and can reach Nano Core only through the `int
//! 0x80` gate (DPL 3, IDT vector 128).  Arguments follow the Linux/x86 register
//! convention (`rax` = number, `rdi`/`rsi`/`rdx`; on i686 `eax` = number,
//! `ebx`/`ecx`/`edx`).  Services:
//!
//! | # | Name       | Arguments                         | Result |
//! |---|------------|-----------------------------------|--------|
//! | 1 | `write`    | fd (1/2 console, 3..10 file), pointer, length | bytes written or -1 |
//! | 2 | `exit`     | status                            | never returns |
//! | 3 | `getpid`   | -                                 | tagged PID |
//! | 4 | `yield`    | -                                 | 0 |
//! | 5 | `sleep`    | ticks                             | 0 |
//! | 6 | `uptime`   | -                                 | timer ticks |
//! | 7 | `fault_probe` | -                              | 1 for the fault-test task, else 0 |
//! | 8 | `spawn`    | program id (0/1/2)               | child tagged PID or -1 |
//! | 9 | `wait`     | pid                               | child exit status after reaping, or -1 |
//! | 10 | `arg`     | -                                 | task startup argument |
//! | 11 | `clock`   | -                                 | seconds since 2000-01-01 or -1 |
//! | 12 | `clock_ms`| -                                 | milliseconds since 2000-01-01 or -1 |
//! | 13 | `wait_status` | pid                            | zombie child's exit status without reaping, or -1 |
//! | 14 | `open`    | flags, path pointer, length       | fd >= 3 or -1 |
//! | 15 | `read`    | fd, buffer pointer, length        | bytes read (0 at EOF) or -1 |
//! | 16 | `close`   | fd                                | 0 or -1 |
//! | 17 | `spawn_path` | path pointer, length, arg     | child tagged PID or -1 |
//! | 18 | `brk`     | new heap end (0 to query)         | current/aligned heap end or -1 |
//! | 19 | `seek`    | fd, signed offset, whence (0/1/2) | new offset or -1 |
//! | 20 | `unlink`  | path pointer, length              | 0 or -1 |
//! | 21 | `spawnv`  | argument block pointer, block length, legacy arg | child tagged PID or -1 |
//! | 22 | `mkdir`   | path pointer, length              | 0 or -1 |
//! | 23 | `rename`  | packed `old\0new\0` pointer, length | 0 or -1 |
//! | 24 | `rmdir`   | path pointer, length              | 0 or -1 |
//! | 25 | `stat`    | path pointer, length, out pointer | 0 or -1 |
//! | 26 | `chmod`   | path pointer, length, mode        | 0 or -1 |
//! | 27 | `chown`   | path pointer, length, packed uid:gid | 0 or -1 |
//! | 28 | `utimens` | path pointer, length, seconds     | 0 or -1 |
//! | 29 | `mount`   | policy block pointer, length, 0   | 0 or -1 |
//! | 30 | `mount_get` | index, output pointer, 0        | 0 or -1 |
//! | 31 | `snapshot_save` | -                            | serialized bytes or -1 |
//! | 32 | `snapshot_restore` | -                         | 0 or -1 |
//! | 33 | `snapshot_discard` | -                         | 0 or -1 |
//! | 34 | `store_format` | -                              | always -1 (kernel/shell only) |
//! | 35 | `store_save` | name pointer, length              | serialized bytes saved or -1 |
//! | 36 | `store_load` | name pointer, length              | 0 or -1 |
//! | 37 | `store_verify` | name pointer, length, output   | 0 or -1 |
//! | 38 | `store_delete` | name pointer, length            | 0 or -1 |
//! | 39 | `store_status` | 64-byte output pointer          | 0 or -1 |
//! | 40 | `dup`      | fd                                | new fd sharing the description or -1 |
//! | 41 | `dup2`     | old fd, new fd                    | new fd sharing the description or -1 |
//! | 42 | `fcntl`    | fd, command (1 getfd/2 setfd/3 getfl/4 setfl), arg | value or -1 |
//! | 43 | `fork`     | -                                 | child tagged PID in parent, 0 in child, or -1 |
//! | 44 | `exec`     | packed path/args pointer, length, legacy arg | never returns on success, -1 on failure |
//! | 45 | `pipe`     | flags (`CLOEXEC` 1, `NONBLOCK` 2), out pointer, 0 | 0 and two u32 fds written, or -1 |
//! | 46 | `poll`     | `pollfd` array pointer, count (0..16), timeout ms | ready entries, 0 on timeout, or -1 |
//! | 47 | `epoll_create1` | flags (`EPOLL_CLOEXEC` 1)     | epoll fd or -1 |
//! | 48 | `epoll_ctl` | epoll fd, packed target/op, event pointer | 0 or -1 |
//! | 49 | `epoll_wait` | epoll fd, 16-byte request pointer | ready events, 0 on timeout, or -1 |
//! | 50 | `select`   | 24-byte bitmap block pointer, nfds (0..64), timeout ms | ready-bit total, 0 on timeout, or -1 |
//! | 51 | `pipe2`    | Linux flags (`O_CLOEXEC` 0x80000, `O_NONBLOCK` 0x800), out pointer | 0 and two u32 fds written, or -1 |
//! | 52 | `pselect`  | same as `select` (no signals: implicit empty mask) | ready-bit total, 0 on timeout, or -1 |
//! | 53 | `ppoll`    | same as `poll` (no signals: implicit empty mask) | ready entries, 0 on timeout, or -1 |
//! | 54 | `epoll_pwait` | same as `epoll_wait` (no signals: implicit empty mask) | ready events, 0 on timeout, or -1 |
//!
//! Every user process starts with an argument and environment vector on its
//! stack: the initial stack pointer points at an `argc` word followed by
//! `argc` pointers to NUL-terminated argument strings, a null pointer, pointers
//! to `NAME=value` environment strings and a second null pointer.  `argv[0]`
//! is the executable's initrd path.  `spawn`/`spawn_path` pass only `argv[0]`;
//! `spawnv` takes a block of NUL-terminated strings (path first, then extra
//! arguments) terminated by an empty string (a trailing double NUL) and
//! appends them to `argv[0]` (at most seven extra arguments, 64 bytes each,
//! block at most 512 bytes).  The environment is the fixed default list
//! `OS=Nano OS`, `VERSION=0.29.0`, `PATH=/bin` and `ARCH=x86-64`/`i686`.
//!
//! `open` flags are `O_RDONLY` (0), `O_WRONLY` (1), `O_RDWR` (2), `O_CREAT`
//! (4), `O_TRUNC` (8) and `O_APPEND` (16).  Initrd entries accept only plain
//! read-only opens; writable files live in the heap-backed [`crate::tmpfs`]
//! overlay (dynamic directory tree, files up to 64 KiB, canonical paths up to
//! 256 bytes, components up to 64 bytes).  The overlay supports `mkdir`,
//! `rmdir`, path traversal, `rename` with atomic replacement of an existing
//! file, and open-unlinked files: `unlink` detaches the name while descriptors
//! keep the inode readable until the last close or task exit.  `write` to fds
//! 1/2 prints to COM1 and `write` to an open file descriptor stores data at its
//! offset (truncated at capacity).  `brk` grows and shrinks the heap in whole
//! 4 KiB pages; shrinking unmaps and releases the pages above the new break.
//!
//! Phase 16 adds per-node metadata (`mode`, `uid`, `gid`, creation/modification/
//! access timestamps), a longest-prefix mount policy table (`/` overlay rw,
//! `/tmp` tmpfs rw+noexec, `/bin` initrd read-only+exec), `stat`, `chmod`,
//! `chown`, `utimens`, privileged `mount`/`mount_get` calls and an in-memory
//! snapshot/restore/discard path.  Ring-3 tasks run as uid/gid 1000; kernel
//! context (shell and self-test) runs as root (uid 0).  Writable opens require
//! the matching permission bits and a writable mount, and spawning an initrd
//! executable is refused when its longest-prefix mount policy is `noexec`.
//!
//! Phase 17 adds persistent named tmpfs snapshots on the ATA primary master
//! (polled LBA28 PIO, CRC32-protected primary and backup superblocks, eight
//! fixed payload slots).  `store_format` is refused from ring 3; `store_save`,
//! `store_load`, `store_verify`, `store_delete` and `store_status` validate
//! pointers, reject invalid names and verify both the payload CRC32 and the
//! serialized tmpfs structure before replacing the live tree.
//!
//! Phase 18 adds shared open-file descriptions: each task holds up to eight
//! descriptors (fds 3..10) that refer to reference-counted descriptions
//! holding the file kind, access flags, shared offset and a single tmpfs
//! retain.  `dup` allocates the lowest free descriptor sharing the description
//! (clearing close-on-spawn), `dup2` replaces a target descriptor atomically,
//! and `fcntl` queries the shared flags (`F_GETFL`), reads or sets the
//! per-descriptor close-on-spawn bit (`F_GETFD`/`F_SETFD`, `FD_CLOEXEC`).
//! Every ring-3 child created by `spawn`, `spawn_path` or `spawnv` inherits
//! the caller's descriptors at the same numbers (sharing the descriptions and
//! therefore the offsets) except entries marked close-on-spawn; inherited
//! descriptors arrive with close-on-spawn cleared.  An unlinked tmpfs inode
//! stays alive until the last descriptor of the last task closes or exits.
//!
//! Phase 19 adds `fork` and `exec` on top of the shared-description model.
//! `fork` deep-copies the caller's user address space (every mapped page and
//! permission except the guard page) into a private child, clones the saved
//! ring-3 interrupt frame so the child returns 0 while the parent receives the
//! child's tagged PID, and inherits every descriptor including entries marked
//! close-on-exec (sharing descriptions and offsets).  `exec` validates and
//! loads the replacement initrd ELF into a fresh address space before changing
//! any state, then atomically switches roots and the startup frame while
//! keeping the task's slot, PID and parent PID: `FD_CLOEXEC` descriptors are
//! closed and the rest survive; a failed `exec` leaves the caller untouched.
//!
//! Phase 20 adds anonymous pipes (`SYS_PIPE`, `PIPE_CLOEXEC` and
//! `PIPE_NONBLOCK`) as bounded 1024-byte shared rings: up to eight pipes exist
//! at once, each with separate read and write open-file descriptions and wait
//! queues.  Blocking readers sleep until data arrives or every writer
//! description closes (EOF after buffered bytes drain); blocking writers sleep
//! on a full ring and wake as readers free space or fail when every reader
//! closes (broken pipe).  `O_NONBLOCK` creation and `fcntl` `F_SETFL` toggle
//! nonblocking behavior (`F_GETFL` reports it); partial reads and writes follow
//! the free ring capacity.  Pipe descriptions inherit through `fork`, `spawn`
//! and `exec` using the shared-description rules, and task exit releases them.
//!
//! Phase 21 adds descriptor readiness multiplexing through `SYS_POLL`: up to
//! sixteen 8-byte `pollfd` records (`fd: i32`, `events: i16`, `revents: i16`)
//! report `POLLIN`/`POLLOUT` readiness for regular files, pipe read/write ends
//! (`POLLHUP` at end-of-file after the last writer closes, `POLLERR` when the
//! last reader closes) and console write descriptors 1/2, plus `POLLNVAL` for
//! invalid descriptors.  A zero timeout probes immediately, a positive timeout
//! sleeps on a shared poll wait queue until readiness or the millisecond
//! deadline, and a negative timeout waits indefinitely; pipe data/space changes
//! and end releases wake waiting pollers.
//!
//! Phase 22 adds Linux-style epoll readiness objects over the same file/pipe
//! readiness model: `SYS_EPOLL_CREATE1` creates a descriptor-backed epoll
//! instance (up to eight, optionally `EPOLL_CLOEXEC`), `SYS_EPOLL_CTL` registers
//! up to sixteen target descriptions per instance with a readiness mask and an
//! opaque 64-bit `data` cookie (`ADD`/`MOD`/`DEL`), and `SYS_EPOLL_WAIT` returns
//! packed 12-byte `EpollEvent` records (`events: u32`, `data: u64`) in
//! registration order, sleeping on the shared poll wait queue until readiness or
//! the signed millisecond timeout.  Interests retain their target descriptions
//! until removed or the last epoll descriptor closes, so targets survive closing
//! the original fd and clean up through the reference-counted lifecycle.
//! Phase 23 adds the `EPOLLET` edge-triggered and `EPOLLONESHOT` one-shot
//! interest flags (one-shot re-arms through `EPOLL_CTL_MOD`) and `SYS_SELECT`
//! over three 64-bit fd-set bitmaps (`readfds`/`writefds`/`exceptfds`, up to 64
//! descriptors): ready bits replace the bitmaps, `exceptfds` reports `POLLERR`
//! and `POLLHUP`, and the ready-bit total is returned; timeouts and blocking
//! waits share the poll wait queue.
//! Phase 24 expands readiness and I/O: blocking pipe writes retry across ring
//! wrap until the entire user buffer is transferred (nonblocking writes keep
//! partial semantics), `SYS_PIPE2` accepts Linux `O_CLOEXEC`/`O_NONBLOCK`
//! numeric flags, `open` accepts `O_NONBLOCK` and `fcntl` supports
//! `F_GETPIPE_SZ`/`F_SETPIPE_SZ` for per-pipe 1 KiB..4 KiB rings (default
//! 1 KiB), epoll interests use a shared dynamic pool (32 per instance, 128
//! total) with `EPOLLRDHUP`, `pselect`/`ppoll`/`epoll_pwait` expose distinct
//! entry points over the same readiness engine (signals are not implemented,
//! so their signal masks are implicitly empty).
//!
//! PIDs pack the slot index in the low byte and a per-slot generation in the
//! upper bits, so a stale PID from a recycled slot is rejected.  Finished user
//! tasks remain zombies until `wait`/`reap` collects them; children of an
//! exiting parent are reparented to the kernel orphan reaper.
//!
//! A ring-3 CPU exception (for example the #PF caused by the fault-test task
//! reading address 0) terminates only that task; the kernel records a negative
//! status and wakes joiners.
//!
//! All kernel pointers are validated against the user window and page tables
//! before being dereferenced; write buffers must map writable user pages.  A
//! task's address space is released when the slot is reaped; stale open-file
//! entries are ignored because they record the owning tagged PID.

use core::sync::atomic::{AtomicU32, Ordering};

use crate::interrupts;
use crate::paging::{
    self, USER_HEAP_BASE, USER_HEAP_LIMIT, USER_STACK_PAGES, USER_STACK_TOP, USER_WINDOW_BASE,
    USER_WINDOW_END,
};
use crate::ramfs;
use crate::sync::WaitQueue;
use crate::tmpfs;
use crate::{console, println, task};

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

const MAX_WRITE: u64 = 4096;
const MAX_PATH: u64 = 256;
const MAX_RENAME_BLOCK: u64 = MAX_PATH * 2 + 2;
const MAX_MOUNT_BLOCK: u64 = 16 + MAX_PATH;
const MAX_MOUNT_RECORD: u64 = 16 + MAX_PATH;
const STAT_RECORD: u64 = 32;
const STORE_STATUS_RECORD: u64 = 64;
const STORE_NAME_MAX: u64 = 32;
/// Limits on the packed `spawnv` argument block and on startup vectors.
const MAX_SPAWN_BLOCK: u64 = 512;
const MAX_EXTRA_ARGS: usize = 7;
const MAX_ARG_LEN: usize = 64;
/// Bytes of the user stack reserved for startup vectors and their strings.
const STARTUP_STACK_MARGIN: u64 = 1024;

const ENV_OS: &[u8] = b"OS=Nano OS";
const ENV_VERSION: &[u8] = b"VERSION=0.29.0";
const ENV_PATH: &[u8] = b"PATH=/bin";
#[cfg(target_arch = "x86_64")]
const ENV_ARCH: &[u8] = b"ARCH=x86-64";
#[cfg(target_arch = "x86")]
const ENV_ARCH: &[u8] = b"ARCH=i686";

fn default_env() -> [&'static [u8]; 4] {
    [ENV_OS, ENV_VERSION, ENV_PATH, ENV_ARCH]
}

/// Numeric identity of the current context: ring-3 tasks run as uid/gid 1000,
/// kernel context (shell and self-test) runs as root.
pub fn current_uid() -> u16 {
    if task::current_is_user() {
        1000
    } else {
        0
    }
}

pub fn current_gid() -> u16 {
    current_uid()
}
/// Per-process descriptors: fds 0..2 stay reserved and open fds start at 3.
const MAX_OPEN_FILES: usize = 8;
const FIRST_FILE_FD: u64 = 3;
/// Shared descriptions are bounded by every descriptor slot in the system.
const MAX_DESCRIPTIONS: usize = task::MAX_TASKS * MAX_OPEN_FILES;

const O_ACCMODE: u64 = 3;
const O_RDONLY: u64 = 0;
const O_WRONLY: u64 = 1;
const O_RDWR: u64 = 2;
const O_CREAT: u64 = 4;
const O_TRUNC: u64 = 8;
const O_APPEND: u64 = 16;
const O_VALID: u64 = O_ACCMODE | O_CREAT | O_TRUNC | O_APPEND | O_NONBLOCK;

const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const F_SETPIPE_SZ: u64 = 1031;
const F_GETPIPE_SZ: u64 = 1032;
const FD_CLOEXEC: u64 = 1;
const O_NONBLOCK: u64 = 32;
/// Linux numeric `pipe2` flags (distinct from the internal fcntl `O_NONBLOCK`).
const PIPE2_CLOEXEC: u64 = 0x8_0000;
const PIPE2_NONBLOCK: u64 = 0x800;
/// Flags accepted by `SYS_PIPE`: mark both ends close-on-exec, and/or
/// create both ends nonblocking (`O_NONBLOCK`).
const PIPE_CLOEXEC: u64 = 1;
const PIPE_NONBLOCK: u64 = 2;

const KIND_INITRD: u8 = 1;
const KIND_TMPFS: u8 = 2;
const KIND_PIPE: u8 = 3;
const MAX_PIPES: usize = 8;
const PIPE_BUFFER_SIZE: usize = 1024;
const MAX_PIPE_BUFFER_SIZE: usize = 4096;
/// `SYS_POLL` readiness flags (Linux values) and record limit.
const POLLIN: u16 = 0x0001;
const POLLOUT: u16 = 0x0004;
const POLLERR: u16 = 0x0008;
const POLLHUP: u16 = 0x0010;
const POLLRDHUP: u16 = 0x2000;
const POLLNVAL: u16 = 0x0020;
const MAX_POLL_FDS: usize = 16;

const KIND_EPOLL: u8 = 4;
const MAX_EPOLLS: usize = 8;
const MAX_EPOLL_ENTRIES: usize = 32;
const MAX_EPOLL_INTERESTS: usize = 128;
const EPOLL_NONE: u8 = u8::MAX;
const MAX_EPOLL_EVENTS: usize = 16;
const EPOLL_CLOEXEC: u64 = 1;
const EPOLL_CTL_ADD: u64 = 1;
const EPOLL_CTL_DEL: u64 = 2;
const EPOLL_CTL_MOD: u64 = 3;
const EPOLLIN: u32 = 0x001;
const EPOLLOUT: u32 = 0x004;
const EPOLLERR: u32 = 0x008;
const EPOLLHUP: u32 = 0x010;
const EPOLLRDHUP: u32 = 0x2000;
const EPOLL_EVENT_MASK: u32 = EPOLLIN | EPOLLOUT | EPOLLERR | EPOLLHUP | EPOLLRDHUP;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;
const EPOLL_CTL_MASK: u32 = EPOLL_EVENT_MASK | EPOLLONESHOT | EPOLLET;
const SELECT_BLOCK_SIZE: u64 = 24;
const MAX_SELECT_FDS: u32 = 64;

const PROGRAM_USER: u64 = 0;
const PROGRAM_HELPER: u64 = 1;
const PROGRAM_CAT: u64 = 2;

fn program_entry(program_id: u64) -> Option<&'static ramfs::File> {
    match program_id {
        PROGRAM_USER => ramfs::lookup("/bin/nano-user"),
        PROGRAM_HELPER => ramfs::lookup("/bin/nano-helper"),
        PROGRAM_CAT => ramfs::lookup("/bin/nano-cat"),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct FileDescription {
    /// Number of descriptor entries (across all tasks) sharing this description.
    refs: u16,
    /// [`KIND_INITRD`] or [`KIND_TMPFS`].
    kind: u8,
    /// Catalog index in [`ramfs::catalog`] (initrd descriptions only).
    index: u8,
    /// Opaque tmpfs inode handle retained once per description.
    handle: tmpfs::Handle,
    /// Open flags (access mode, create/truncate history plus `O_APPEND`).
    flags: u8,
    /// Current read/write offset shared by every descriptor.
    offset: u32,
}

impl FileDescription {
    const EMPTY: Self = Self {
        refs: 0,
        kind: 0,
        index: 0,
        handle: tmpfs::Handle::NONE,
        flags: 0,
        offset: 0,
    };

    fn access(&self) -> u8 {
        self.flags & O_ACCMODE as u8
    }

    fn readable(&self) -> bool {
        self.access() != O_WRONLY as u8
    }

    fn writable(&self) -> bool {
        self.access() != O_RDONLY as u8
    }
}

/// Per-task descriptor entry.  Several entries (in one task or across tasks
/// after spawn inheritance) may reference the same [`FileDescription`].
#[derive(Clone, Copy)]
struct OpenFd {
    /// Tagged PID of the owning task; 0 means the slot is unused.
    pid: u64,
    /// One-based description index (0 means the slot is unused).
    desc: u8,
    /// Close this descriptor instead of inheriting it on ring-3 spawn, and
    /// close it when the owning task successfully `exec`s.
    cloexec: bool,
}

impl OpenFd {
    const EMPTY: Self = Self {
        pid: 0,
        desc: 0,
        cloexec: false,
    };
}

/// Open descriptors per task slot.  Entries are keyed by the owning tagged
/// PID, so a stale entry left by an exited process is never visible to a new
/// process that reuses the slot.
static mut OPEN_FILES: [[OpenFd; MAX_OPEN_FILES]; task::MAX_TASKS] =
    [[OpenFd::EMPTY; MAX_OPEN_FILES]; task::MAX_TASKS];

/// Shared open-file descriptions with reference counts.
static mut DESCRIPTIONS: [FileDescription; MAX_DESCRIPTIONS] =
    [FileDescription::EMPTY; MAX_DESCRIPTIONS];

fn open_files() -> &'static mut [[OpenFd; MAX_OPEN_FILES]; task::MAX_TASKS] {
    unsafe { &mut *core::ptr::addr_of_mut!(OPEN_FILES) }
}

fn descriptions() -> &'static mut [FileDescription; MAX_DESCRIPTIONS] {
    unsafe { &mut *core::ptr::addr_of_mut!(DESCRIPTIONS) }
}

/// One anonymous pipe: a bounded byte ring shared by the read and write
/// descriptions that point at it.  `readers`/`writers` count live descriptions
/// (each shared by any number of descriptor slots), so closing the last writer
/// gives readers EOF and closing the last reader makes writers fail.
#[derive(Clone, Copy)]
struct Pipe {
    used: bool,
    readers: u16,
    writers: u16,
    head: u16,
    tail: u16,
    len: u16,
    capacity: u16,
    data: [u8; MAX_PIPE_BUFFER_SIZE],
}

impl Pipe {
    const EMPTY: Self = Self {
        used: false,
        readers: 0,
        writers: 0,
        head: 0,
        tail: 0,
        len: 0,
        capacity: PIPE_BUFFER_SIZE as u16,
        data: [0; MAX_PIPE_BUFFER_SIZE],
    };
}

static mut PIPES: [Pipe; MAX_PIPES] = [Pipe::EMPTY; MAX_PIPES];
static PIPE_READ_WAIT: [WaitQueue; MAX_PIPES] = [const { WaitQueue::new() }; MAX_PIPES];
static PIPE_WRITE_WAIT: [WaitQueue; MAX_PIPES] = [const { WaitQueue::new() }; MAX_PIPES];
static POLL_WAIT: WaitQueue = WaitQueue::new();
static mut PIPE_RESIZE_SCRATCH: [u8; MAX_PIPE_BUFFER_SIZE] = [0; MAX_PIPE_BUFFER_SIZE];

fn resize_scratch() -> &'static mut [u8; MAX_PIPE_BUFFER_SIZE] {
    unsafe { &mut *core::ptr::addr_of_mut!(PIPE_RESIZE_SCRATCH) }
}

fn pipes() -> &'static mut [Pipe; MAX_PIPES] {
    unsafe { &mut *core::ptr::addr_of_mut!(PIPES) }
}

/// One registered interest in an epoll instance.  `desc` is the shared
/// description index retained by the interest entry; `events` is the requested
/// `EPOLLIN`/`EPOLLOUT` mask (with optional `EPOLLERR`/`EPOLLHUP` bits and the
/// `EPOLLET`/`EPOLLONESHOT` control flags) and `data` is the opaque cookie
/// returned with ready events.  `armed` tracks one-shot delivery and
/// `last_revents` records the edge-triggered readiness already observed.
#[derive(Clone, Copy)]
struct EpollEntry {
    used: bool,
    desc: u8,
    events: u32,
    data: u64,
    armed: bool,
    last_revents: u32,
    next: u8,
}

impl EpollEntry {
    const EMPTY: Self = Self {
        used: false,
        desc: 0,
        events: 0,
        data: 0,
        armed: false,
        last_revents: 0,
        next: EPOLL_NONE,
    };
}

/// One epoll object shared by descriptor references (`dup`, `fork` and
/// inherited descriptors point at the same instance).  Interests are nodes in
/// a shared 128-entry pool linked in registration order, so any instance can
/// hold up to 32 interests while the total across all epolls stays bounded.
#[derive(Clone, Copy)]
struct EpollInstance {
    used: bool,
    head: u8,
    tail: u8,
    count: u8,
}

impl EpollInstance {
    const EMPTY: Self = Self {
        used: false,
        head: EPOLL_NONE,
        tail: EPOLL_NONE,
        count: 0,
    };
}

#[derive(Clone, Copy)]
struct EpollResult {
    events: u32,
    data: u64,
}

static mut EPOLLS: [EpollInstance; MAX_EPOLLS] = [EpollInstance::EMPTY; MAX_EPOLLS];
static mut EPOLL_POOL: [EpollEntry; MAX_EPOLL_INTERESTS] =
    [EpollEntry::EMPTY; MAX_EPOLL_INTERESTS];

fn epolls() -> &'static mut [EpollInstance; MAX_EPOLLS] {
    unsafe { &mut *core::ptr::addr_of_mut!(EPOLLS) }
}

fn epoll_pool() -> &'static mut [EpollEntry; MAX_EPOLL_INTERESTS] {
    unsafe { &mut *core::ptr::addr_of_mut!(EPOLL_POOL) }
}

/// Number of live epoll objects.
pub fn active_epoll_count() -> u32 {
    let restore = interrupts::enabled();
    interrupts::disable();
    let count = epolls().iter().filter(|epoll| epoll.used).count() as u32;
    if restore {
        interrupts::enable();
    }
    count
}

/// Number of registered interests across all live epoll objects.
pub fn active_epoll_entries() -> u32 {
    let restore = interrupts::enabled();
    interrupts::disable();
    let total = epoll_pool().iter().filter(|entry| entry.used).count() as u32;
    if restore {
        interrupts::enable();
    }
    total
}

/// Number of pipe slots currently holding a live reader or writer description.
pub fn active_pipe_count() -> u32 {
    let restore = interrupts::enabled();
    interrupts::disable();
    let count = pipes().iter().filter(|pipe| pipe.used).count() as u32;
    if restore {
        interrupts::enable();
    }
    count
}

/// Whether a blocked reader should re-check its pipe: data arrived, the last
/// writer closed (EOF), or the description was torn down unexpectedly.
fn pipe_read_ready(index: usize) -> bool {
    let pipe = &mut pipes()[index];
    !pipe.used || pipe.len != 0 || pipe.writers == 0
}

/// Whether a blocked writer should re-check its pipe: free buffer space
/// appeared, the last reader closed (broken pipe), or the slot vanished.
fn pipe_write_ready(index: usize) -> bool {
    let pipe = &mut pipes()[index];
    !pipe.used
        || pipe.readers == 0
        || (pipe.len as usize) < pipe.capacity as usize
}

/// Read from an anonymous pipe into a validated writable user buffer.
/// Blocking readers sleep on the pipe's read queue until data, EOF or a
/// wake-up; `O_NONBLOCK` returns -1 instead of sleeping.  Buffered bytes are
/// always drained before EOF, even after the last writer closed.
fn pipe_read(desc_index: usize, destination: u64, length: usize) -> i64 {
    if desc_index >= MAX_DESCRIPTIONS {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let pipe_index = descriptions()[desc_index].index as usize;
    if pipe_index >= MAX_PIPES {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    PIPE_READ_CALLS.fetch_add(1, Ordering::Relaxed);
    let restore = interrupts::enabled();
    loop {
        interrupts::disable();
        let flags = descriptions()[desc_index].flags;
        let pipe = &mut pipes()[pipe_index];
        if !pipe.used {
            if restore {
                interrupts::enable();
            }
            INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
            return -1;
        }
        if pipe.len != 0 {
            let capacity = pipe.capacity as usize;
            let count = core::cmp::min(length, pipe.len as usize);
            let head = pipe.head as usize;
            let first = core::cmp::min(count, capacity - head);
            unsafe {
                core::ptr::copy_nonoverlapping(
                    pipe.data.as_ptr().add(head),
                    destination as *mut u8,
                    first,
                );
                if count > first {
                    core::ptr::copy_nonoverlapping(
                        pipe.data.as_ptr(),
                        (destination as *mut u8).add(first),
                        count - first,
                    );
                }
            }
            pipe.head = ((head + count) % capacity) as u16;
            pipe.len -= count as u16;
            PIPE_WRITE_WAIT[pipe_index].wake_all();
            POLL_WAIT.wake_all();
            PIPE_READ_BYTES.fetch_add(count as u32, Ordering::Relaxed);
            if restore {
                interrupts::enable();
            }
            return count as i64;
        }
        if pipe.writers == 0 {
            PIPE_EOF_READS.fetch_add(1, Ordering::Relaxed);
            if restore {
                interrupts::enable();
            }
            return 0;
        }
        if flags & O_NONBLOCK as u8 != 0 {
            PIPE_WOULD_BLOCK.fetch_add(1, Ordering::Relaxed);
            if restore {
                interrupts::enable();
            }
            return -1;
        }
        let blocked = task::wait_on(&PIPE_READ_WAIT[pipe_index], u32::MAX, || {
            pipe_read_ready(pipe_index)
        });
        if blocked {
            PIPE_BLOCKED_READS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Write to an anonymous pipe from a validated readable user buffer.
/// Blocking writes transfer the entire buffer, sleeping on a full ring between
/// chunks and continuing across ring wrap after readers free space.  A
/// nonblocking write transfers what currently fits (possibly partial) and
/// returns -1 with no progress when the ring is full.  A pipe with no remaining
/// reader descriptions fails as a broken pipe.
fn pipe_write(desc_index: usize, bytes: &[u8]) -> i64 {
    if desc_index >= MAX_DESCRIPTIONS {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let pipe_index = descriptions()[desc_index].index as usize;
    if pipe_index >= MAX_PIPES {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    PIPE_WRITE_CALLS.fetch_add(1, Ordering::Relaxed);
    let mut total = 0usize;
    let restore = interrupts::enabled();
    loop {
        interrupts::disable();
        let flags = descriptions()[desc_index].flags;
        {
            let pipe = &mut pipes()[pipe_index];
            if !pipe.used {
                if restore {
                    interrupts::enable();
                }
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            if pipe.readers == 0 {
                PIPE_BROKEN_WRITES.fetch_add(1, Ordering::Relaxed);
                if restore {
                    interrupts::enable();
                }
                return if total == 0 { -1 } else { total as i64 };
            }
            if total == bytes.len() {
                if restore {
                    interrupts::enable();
                }
                return total as i64;
            }
            let capacity = pipe.capacity as usize;
            let free = capacity.saturating_sub(pipe.len as usize);
            if free != 0 {
                let remaining = &bytes[total..];
                let count = core::cmp::min(remaining.len(), free);
                let tail = pipe.tail as usize;
                let first = core::cmp::min(count, capacity - tail);
                pipe.data[tail..tail + first].copy_from_slice(&remaining[..first]);
                if count > first {
                    pipe.data[..count - first].copy_from_slice(&remaining[first..count]);
                }
                pipe.tail = ((tail + count) % capacity) as u16;
                pipe.len += count as u16;
                PIPE_READ_WAIT[pipe_index].wake_all();
                POLL_WAIT.wake_all();
                PIPE_WRITE_BYTES.fetch_add(count as u32, Ordering::Relaxed);
                total += count;
                if total == bytes.len() {
                    if restore {
                        interrupts::enable();
                    }
                    return total as i64;
                }
                if flags & O_NONBLOCK as u8 != 0 {
                    if restore {
                        interrupts::enable();
                    }
                    return total as i64;
                }
            } else if flags & O_NONBLOCK as u8 != 0 {
                if total == 0 {
                    PIPE_WOULD_BLOCK.fetch_add(1, Ordering::Relaxed);
                }
                if restore {
                    interrupts::enable();
                }
                return if total == 0 { -1 } else { total as i64 };
            }
        }
        let blocked = task::wait_on(&PIPE_WRITE_WAIT[pipe_index], u32::MAX, || {
            pipe_write_ready(pipe_index)
        });
        if blocked {
            PIPE_BLOCKED_WRITES.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Create an anonymous pipe with one read and one write description sharing
/// a default-capacity ring, optionally marking both descriptors close-on-exec
/// or nonblocking.  Writes the two u32 descriptors to `out_ptr` and returns 0,
/// or -1 without consuming resources on exhaustion.  Must be called from a
/// ring-3 syscall context; interrupts are disabled only around allocation.
fn pipe_create_impl(cloexec: bool, nonblock: bool, out_ptr: u64) -> i64 {
    if !user_writable(out_ptr, 8) {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let Some(slot) = task::current_index() else {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    let pid = task::current_pid();
    let restore = interrupts::enabled();
    interrupts::disable();

    let mut first_free: Option<usize> = None;
    let mut second_free: Option<usize> = None;
    for (index, entry) in open_files()[slot].iter().enumerate() {
        if entry.pid != pid || entry.desc == 0 {
            if first_free.is_none() {
                first_free = Some(index);
            } else {
                second_free = Some(index);
                break;
            }
        }
    }
    let (Some(read_slot), Some(write_slot)) = (first_free, second_free) else {
        if restore {
            interrupts::enable();
        }
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    let Some(pipe_index) = pipes().iter().position(|pipe| !pipe.used) else {
        if restore {
            interrupts::enable();
        }
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    let extra = if nonblock { O_NONBLOCK as u8 } else { 0 };
    let Some(read_desc) = alloc_description(FileDescription {
        refs: 1,
        kind: KIND_PIPE,
        index: pipe_index as u8,
        handle: tmpfs::Handle::NONE,
        flags: (O_RDONLY as u8) | extra,
        offset: 0,
    }) else {
        if restore {
            interrupts::enable();
        }
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    let Some(write_desc) = alloc_description(FileDescription {
        refs: 1,
        kind: KIND_PIPE,
        index: pipe_index as u8,
        handle: tmpfs::Handle::NONE,
        flags: (O_WRONLY as u8) | extra,
        offset: 0,
    }) else {
        release_description(read_desc);
        if restore {
            interrupts::enable();
        }
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    pipes()[pipe_index] = Pipe {
        used: true,
        readers: 1,
        writers: 1,
        head: 0,
        tail: 0,
        len: 0,
        capacity: PIPE_BUFFER_SIZE as u16,
        data: [0; MAX_PIPE_BUFFER_SIZE],
    };
    open_files()[slot][read_slot] = OpenFd {
        pid,
        desc: (read_desc + 1) as u8,
        cloexec,
    };
    open_files()[slot][write_slot] = OpenFd {
        pid,
        desc: (write_desc + 1) as u8,
        cloexec,
    };
    let read_fd = (FIRST_FILE_FD + read_slot as u64) as u32;
    let write_fd = (FIRST_FILE_FD + write_slot as u64) as u32;
    unsafe {
        core::ptr::write_unaligned(out_ptr as *mut u32, read_fd);
        core::ptr::write_unaligned((out_ptr + 4) as *mut u32, write_fd);
    }
    if restore {
        interrupts::enable();
    }
    0
}

/// Compute readiness for one live shared description.  `POLLERR`/`POLLHUP`
/// are always reported for pipe ends, while `POLLIN`/`POLLOUT` require a
/// matching request.  Used by both `SYS_POLL` and epoll interest evaluation.
fn description_revents(desc_index: usize, events: u16) -> u16 {
    if desc_index >= MAX_DESCRIPTIONS {
        return POLLNVAL;
    }
    let entry = descriptions()[desc_index];
    if entry.refs == 0 {
        return POLLNVAL;
    }
    let mut revents = 0u16;
    match entry.kind {
        KIND_INITRD | KIND_TMPFS => {
            if entry.readable() && events & POLLIN != 0 {
                revents |= POLLIN;
            }
            if entry.writable() && events & POLLOUT != 0 {
                revents |= POLLOUT;
            }
        }
        KIND_PIPE => {
            let pipe_index = entry.index as usize;
            if pipe_index >= MAX_PIPES || !pipes()[pipe_index].used {
                return POLLNVAL;
            }
            let pipe = &pipes()[pipe_index];
            match (entry.flags & O_ACCMODE as u8) as u64 {
                O_RDONLY => {
                    if events & POLLIN != 0 && (pipe.len != 0 || pipe.writers == 0) {
                        revents |= POLLIN;
                    }
                    if events & POLLRDHUP != 0 && pipe.writers == 0 {
                        revents |= POLLRDHUP;
                    }
                    if pipe.writers == 0 {
                        revents |= POLLHUP;
                    }
                }
                O_WRONLY => {
                    if events & POLLOUT != 0
                        && pipe.readers != 0
                        && (pipe.len as usize) < pipe.capacity as usize
                    {
                        revents |= POLLOUT;
                    }
                    if pipe.readers == 0 {
                        revents |= POLLERR;
                    }
                }
                _ => return POLLNVAL,
            }
        }
        _ => return POLLNVAL,
    }
    revents
}

/// Compute `revents` for one `SYS_POLL` entry.  `POLLERR`/`POLLHUP`/`POLLNVAL`
/// are always reported, while `POLLIN`/`POLLOUT` require a matching request.
fn poll_entry_revents(fd: i32, events: u16) -> u16 {
    if fd < 0 {
        return 0;
    }
    if fd == 1 || fd == 2 {
        return if events & POLLOUT != 0 { POLLOUT } else { 0 };
    }
    let Some((_slot, _fd_index, desc_index)) = current_fd(fd as u64) else {
        return POLLNVAL;
    };
    description_revents(desc_index, events)
}

/// Scan `count` 8-byte `pollfd` records at `pointer`, optionally writing the
/// computed `revents` fields.  Returns `(ready_entries, nval_entries)`.
/// Callers must have validated the buffer and hold interrupts disabled.
fn poll_evaluate(pointer: u64, count: usize, commit: bool) -> (u32, u32) {
    let mut ready = 0u32;
    let mut nval = 0u32;
    let mut index = 0usize;
    while index < count {
        let base = pointer + (index as u64) * 8;
        let fd = unsafe { core::ptr::read_unaligned(base as *const i32) };
        let events = unsafe { core::ptr::read_unaligned((base + 4) as *const u16) };
        let revents = poll_entry_revents(fd, events);
        if commit {
            unsafe {
                core::ptr::write_unaligned((base + 6) as *mut u16, revents);
            }
        }
        if revents != 0 {
            ready += 1;
            if revents & POLLNVAL != 0 {
                nval += 1;
            }
        }
        index += 1;
    }
    (ready, nval)
}

/// Convert a millisecond timeout to timer ticks (10 ms each), rounding up.
/// Negative timeouts return `None` (wait indefinitely).
fn poll_timeout_ticks(timeout_ms: i64) -> Option<u32> {
    if timeout_ms < 0 {
        return None;
    }
    let ticks = (timeout_ms as u64).saturating_add(9) / 10;
    Some(ticks.min(1_000_000) as u32)
}

/// `SYS_POLL` wait loop: probe immediately, otherwise sleep on the shared poll
/// queue until one of the entries becomes ready or the timeout expires.
fn poll_wait_impl(pointer: u64, count: usize, timeout_ms: i64) -> i64 {
    let timeout = poll_timeout_ticks(timeout_ms);
    let start = interrupts::ticks();
    let deadline = match timeout {
        None => u32::MAX,
        Some(ticks) => start.wrapping_add(ticks),
    };
    let mut blocked = false;
    loop {
        let restore = interrupts::enabled();
        interrupts::disable();
        let (ready, nval) = poll_evaluate(pointer, count, true);
        if restore {
            interrupts::enable();
        }
        if ready > 0 {
            POLL_READY_FDS.fetch_add(ready, Ordering::Relaxed);
            POLL_NVAL.fetch_add(nval, Ordering::Relaxed);
            if blocked {
                POLL_BLOCKED.fetch_add(1, Ordering::Relaxed);
            }
            return ready as i64;
        }
        if let Some(ticks) = timeout {
            if ticks == 0
                || interrupts::ticks().wrapping_sub(start) >= ticks
            {
                POLL_NVAL.fetch_add(nval, Ordering::Relaxed);
                if ticks != 0 {
                    POLL_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                }
                if blocked {
                    POLL_BLOCKED.fetch_add(1, Ordering::Relaxed);
                }
                return 0;
            }
        }
        let slept = task::wait_on(&POLL_WAIT, deadline, || {
            let (ready, _) = poll_evaluate(pointer, count, false);
            ready > 0
        });
        if slept {
            blocked = true;
        }
    }
}

/// Find the interest node in `ep_index` retaining `desc_index`, walking the
/// registration-order linked list from its head.
fn epoll_find(ep_index: usize, desc_index: usize) -> Option<usize> {
    if ep_index >= MAX_EPOLLS || !epolls()[ep_index].used {
        return None;
    }
    let mut cursor = epolls()[ep_index].head;
    while cursor != EPOLL_NONE {
        let node = cursor as usize;
        if node >= MAX_EPOLL_INTERESTS {
            return None;
        }
        let entry = epoll_pool()[node];
        if !entry.used {
            return None;
        }
        if entry.desc as usize == desc_index {
            return Some(node);
        }
        cursor = entry.next;
    }
    None
}

/// Allocate one free node from the shared epoll interest pool.
fn epoll_alloc_entry() -> Option<usize> {
    epoll_pool().iter().position(|entry| !entry.used)
}

/// Append an allocated node at the tail of an instance's interest list.
fn epoll_append(ep_index: usize, entry_index: usize) {
    if ep_index >= MAX_EPOLLS || entry_index >= MAX_EPOLL_INTERESTS {
        return;
    }
    let tail = epolls()[ep_index].tail;
    epoll_pool()[entry_index].next = EPOLL_NONE;
    if tail != EPOLL_NONE && (tail as usize) < MAX_EPOLL_INTERESTS {
        epoll_pool()[tail as usize].next = entry_index as u8;
    }
    let instance = &mut epolls()[ep_index];
    if instance.count == 0 {
        instance.head = entry_index as u8;
    }
    instance.tail = entry_index as u8;
    instance.count = instance.count.saturating_add(1);
}

/// Unlink and clear one interest node from an instance's linked list.
fn epoll_unlink(ep_index: usize, entry_index: usize) -> bool {
    if ep_index >= MAX_EPOLLS || !epolls()[ep_index].used || entry_index >= MAX_EPOLL_INTERESTS {
        return false;
    }
    let mut previous = EPOLL_NONE;
    let mut cursor = epolls()[ep_index].head;
    while cursor != EPOLL_NONE {
        let node = cursor as usize;
        if node >= MAX_EPOLL_INTERESTS {
            return false;
        }
        let entry = epoll_pool()[node];
        if node == entry_index {
            let next = entry.next;
            if previous == EPOLL_NONE {
                epolls()[ep_index].head = next;
            } else if (previous as usize) < MAX_EPOLL_INTERESTS {
                epoll_pool()[previous as usize].next = next;
            }
            if epolls()[ep_index].tail == cursor {
                epolls()[ep_index].tail = previous;
            }
            epolls()[ep_index].count = epolls()[ep_index].count.saturating_sub(1);
            epoll_pool()[node] = EpollEntry::EMPTY;
            return true;
        }
        previous = cursor;
        cursor = entry.next;
    }
    false
}

/// Release one epoll instance and every description reference retained by its
/// interest list.  Called with interrupts disabled when the last descriptor
/// referring to the epoll description is dropped.  Added interest targets are
/// never epoll descriptions, so recursive release stops at files or pipes.
fn epoll_release(index: usize) {
    if index >= MAX_EPOLLS || !epolls()[index].used {
        return;
    }
    let mut cursor = epolls()[index].head;
    while cursor != EPOLL_NONE {
        let node = cursor as usize;
        if node >= MAX_EPOLL_INTERESTS {
            break;
        }
        let entry = epoll_pool()[node];
        let next = entry.next;
        let desc = entry.desc;
        epoll_pool()[node] = EpollEntry::EMPTY;
        release_description(desc as usize);
        cursor = next;
    }
    epolls()[index] = EpollInstance::EMPTY;
}

/// Evaluate one registered interest against its retained description.  Epoll
/// event bits share the low poll readiness bit positions; `POLLNVAL` is never
/// reported because the interest owns a valid reference.
fn epoll_entry_revents(desc_index: usize, requested: u32) -> u32 {
    let bits = description_revents(desc_index, (requested & 0xffff) as u16);
    if bits & POLLNVAL != 0 {
        0
    } else {
        (bits as u32) & EPOLL_EVENT_MASK
    }
}

/// Collect ready interest entries in registration order up to `max_events`.
/// Level-triggered entries report whenever ready; `EPOLLET` entries report
/// only newly ready bits compared with `last_revents`; `EPOLLONESHOT` entries
/// disarm after one delivery until `EPOLL_CTL_MOD` re-arms them.  The caller
/// holds interrupts disabled and supplies a validated count.  The shared pool
/// is traversed through each instance's linked list so interests beyond the
/// old fixed per-instance array capacity work without copying node storage.
fn epoll_collect(
    index: usize,
    max_events: usize,
    results: &mut [EpollResult; MAX_EPOLL_EVENTS],
) -> usize {
    if index >= MAX_EPOLLS || !epolls()[index].used {
        return 0;
    }
    let mut count = 0usize;
    let mut cursor = epolls()[index].head;
    while cursor != EPOLL_NONE && count < max_events {
        let node = cursor as usize;
        if node >= MAX_EPOLL_INTERESTS {
            break;
        }
        let entry = epoll_pool()[node];
        let next = entry.next;
        if entry.used {
            let current = epoll_entry_revents(entry.desc as usize, entry.events);
            if current == 0 {
                if entry.events & EPOLLET != 0 {
                    epoll_pool()[node].last_revents = 0;
                }
            } else {
                let oneshot = entry.events & EPOLLONESHOT != 0;
                let edge = entry.events & EPOLLET != 0;
                if (!oneshot || entry.armed) && (!edge || current & !entry.last_revents != 0) {
                    results[count] = EpollResult {
                        events: current,
                        data: entry.data,
                    };
                    count += 1;
                    if oneshot {
                        epoll_pool()[node].armed = false;
                    }
                    if edge {
                        epoll_pool()[node].last_revents = current;
                    }
                }
            }
        }
        cursor = next;
    }
    count
}

/// Readiness predicate used by `task::wait_on` while a task sleeps in
/// `SYS_EPOLL_WAIT`; runs with interrupts disabled.  Edge-triggered entries
/// clear their observed mask when readiness drops to zero so a later return
/// to readiness is a fresh edge.  The shared pool is traversed through the
/// instance's linked list in registration order.
fn epoll_any_ready(index: usize) -> bool {
    if index >= MAX_EPOLLS || !epolls()[index].used {
        return false;
    }
    let mut cursor = epolls()[index].head;
    while cursor != EPOLL_NONE {
        let node = cursor as usize;
        if node >= MAX_EPOLL_INTERESTS {
            break;
        }
        let entry = epoll_pool()[node];
        let next = entry.next;
        if entry.used {
            let current = epoll_entry_revents(entry.desc as usize, entry.events);
            if current == 0 {
                if entry.events & EPOLLET != 0 && entry.last_revents != 0 {
                    epoll_pool()[node].last_revents = 0;
                }
            } else if (entry.events & EPOLLONESHOT == 0 || entry.armed)
                && (entry.events & EPOLLET == 0 || current & !entry.last_revents != 0)
            {
                return true;
            }
        }
        cursor = next;
    }
    false
}

/// Create an epoll object and install its descriptor in the lowest free slot.
fn epoll_create_impl(flags: u64) -> i64 {
    if flags & !EPOLL_CLOEXEC != 0 {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let Some(slot) = task::current_index() else {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    let pid = task::current_pid();
    let restore = interrupts::enabled();
    interrupts::disable();
    let free = open_files()[slot]
        .iter()
        .position(|entry| entry.pid != pid || entry.desc == 0);
    let ep_index = epolls().iter().position(|epoll| !epoll.used);
    let (Some(free), Some(ep_index)) = (free, ep_index) else {
        if restore {
            interrupts::enable();
        }
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    epolls()[ep_index] = EpollInstance::EMPTY;
    epolls()[ep_index].used = true;
    let Some(desc_index) = alloc_description(FileDescription {
        refs: 1,
        kind: KIND_EPOLL,
        index: ep_index as u8,
        handle: tmpfs::Handle::NONE,
        flags: 0,
        offset: 0,
    }) else {
        epolls()[ep_index] = EpollInstance::EMPTY;
        if restore {
            interrupts::enable();
        }
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    open_files()[slot][free] = OpenFd {
        pid,
        desc: (desc_index + 1) as u8,
        cloexec: flags & EPOLL_CLOEXEC != 0,
    };
    let fd = (FIRST_FILE_FD + free as u64) as i64;
    EPOLL_CREATE_CALLS.fetch_add(1, Ordering::Relaxed);
    if restore {
        interrupts::enable();
    }
    fd
}

/// Apply `SYS_EPOLL_CTL`.  `packed` carries the operation in bits 8..15 and the
/// target fd in bits 0..7.  ADD/MOD read a 12-byte packed `EpollEvent`
/// (`u32 events` @0, `u64 data` @4) from `event_ptr`; DEL ignores the pointer.
fn epoll_ctl_impl(epfd: u64, packed: u64, event_ptr: u64) -> i64 {
    if packed >> 16 != 0 {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let target_fd = packed & 0xff;
    let op = (packed >> 8) & 0xff;
    if (op != EPOLL_CTL_ADD && op != EPOLL_CTL_DEL && op != EPOLL_CTL_MOD)
        || target_fd < FIRST_FILE_FD
        || target_fd >= FIRST_FILE_FD + MAX_OPEN_FILES as u64
    {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let mut events = 0u32;
    let mut data = 0u64;
    if op != EPOLL_CTL_DEL {
        if event_ptr == 0 {
            INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
            return -1;
        }
        let Some(block) = user_buffer(event_ptr, 12) else {
            INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
            return -1;
        };
        events = match read_u32(block, 0) {
            Some(value) => value,
            None => {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
        };
        data = unsafe { core::ptr::read_unaligned(block.as_ptr().add(4) as *const u64) };
        if events & !EPOLL_CTL_MASK != 0 {
            INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
            return -1;
        }
    }

    let restore = interrupts::enabled();
    interrupts::disable();
    let Some((_slot, _fd_index, ep_desc)) = current_fd(epfd) else {
        if restore {
            interrupts::enable();
        }
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    let ep_index = descriptions()[ep_desc].index as usize;
    if descriptions()[ep_desc].kind != KIND_EPOLL
        || ep_index >= MAX_EPOLLS
        || !epolls()[ep_index].used
    {
        if restore {
            interrupts::enable();
        }
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let Some((_target_slot, _target_index, target_desc)) = current_fd(target_fd) else {
        if restore {
            interrupts::enable();
        }
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    if descriptions()[target_desc].kind == KIND_EPOLL {
        if restore {
            interrupts::enable();
        }
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }

    let found = epoll_find(ep_index, target_desc);
    match op {
        EPOLL_CTL_ADD => {
            if found.is_some()
                || epolls()[ep_index].count >= MAX_EPOLL_ENTRIES as u8
                || !retain_description(target_desc)
            {
                if restore {
                    interrupts::enable();
                }
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let Some(entry_index) = epoll_alloc_entry() else {
                release_description(target_desc);
                if restore {
                    interrupts::enable();
                }
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            epoll_pool()[entry_index] = EpollEntry {
                used: true,
                desc: target_desc as u8,
                events,
                data,
                armed: true,
                last_revents: 0,
                next: EPOLL_NONE,
            };
            epoll_append(ep_index, entry_index);
        }
        EPOLL_CTL_MOD => {
            let Some(entry_index) = found else {
                if restore {
                    interrupts::enable();
                }
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let entry = &mut epoll_pool()[entry_index];
            entry.events = events;
            entry.data = data;
            entry.armed = true;
            entry.last_revents = 0;
        }
        _ => {
            let Some(entry_index) = found else {
                if restore {
                    interrupts::enable();
                }
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let desc = epoll_pool()[entry_index].desc;
            if !epoll_unlink(ep_index, entry_index) {
                if restore {
                    interrupts::enable();
                }
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            release_description(desc as usize);
        }
    }
    POLL_WAIT.wake_all();
    EPOLL_CTL_SUCCESSES.fetch_add(1, Ordering::Relaxed);
    if restore {
        interrupts::enable();
    }
    0
}

/// `SYS_EPOLL_WAIT`: read the 16-byte request block (`u64 events_ptr` @0,
/// `u32 maxevents` @8, `i32 timeout_ms` @12), then probe or sleep on the shared
/// `POLL_WAIT` queue until at least one registered interest is ready or the
/// timeout expires.  Ready records are written as packed 12-byte
/// `EpollEvent`s in registration order up to `maxevents`.
fn epoll_wait_impl(epfd: u64, wait_ptr: u64) -> i64 {
    if wait_ptr == 0 {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let Some(block) = user_buffer(wait_ptr, 16) else {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    let events_ptr = unsafe { core::ptr::read_unaligned(block.as_ptr() as *const u64) };
    let maxevents =
        unsafe { core::ptr::read_unaligned(block.as_ptr().add(8) as *const u32) } as usize;
    let timeout_ms = unsafe { core::ptr::read_unaligned(block.as_ptr().add(12) as *const i32) };
    if maxevents == 0
        || maxevents > MAX_EPOLL_EVENTS
        || events_ptr == 0
        || !user_writable(events_ptr, (maxevents as u64) * 12)
    {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let Some((_slot, _fd_index, ep_desc)) = current_fd(epfd) else {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    let ep_index = descriptions()[ep_desc].index as usize;
    if descriptions()[ep_desc].kind != KIND_EPOLL
        || ep_index >= MAX_EPOLLS
        || !epolls()[ep_index].used
    {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let timeout = poll_timeout_ticks(timeout_ms as i64);
    let start = interrupts::ticks();
    let deadline = match timeout {
        None => u32::MAX,
        Some(ticks) => start.wrapping_add(ticks),
    };
    let mut blocked = false;
    let mut results = [EpollResult { events: 0, data: 0 }; MAX_EPOLL_EVENTS];
    loop {
        let restore = interrupts::enabled();
        interrupts::disable();
        let count = epoll_collect(ep_index, maxevents, &mut results);
        if count != 0 {
            let mut index = 0usize;
            while index < count {
                let base = events_ptr + (index as u64) * 12;
                unsafe {
                    core::ptr::write_unaligned(base as *mut u32, results[index].events);
                    core::ptr::write_unaligned((base + 4) as *mut u64, results[index].data);
                }
                index += 1;
            }
            if restore {
                interrupts::enable();
            }
            EPOLL_READY_EVENTS.fetch_add(count as u32, Ordering::Relaxed);
            if blocked {
                EPOLL_BLOCKED.fetch_add(1, Ordering::Relaxed);
            }
            return count as i64;
        }
        if restore {
            interrupts::enable();
        }
        if let Some(ticks) = timeout {
            if ticks == 0 || interrupts::ticks().wrapping_sub(start) >= ticks {
                if ticks != 0 {
                    EPOLL_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                }
                if blocked {
                    EPOLL_BLOCKED.fetch_add(1, Ordering::Relaxed);
                }
                return 0;
            }
        }
        let slept = task::wait_on(&POLL_WAIT, deadline, || epoll_any_ready(ep_index));
        if slept {
            blocked = true;
        }
    }
}

/// Evaluate the three 64-bit fd-set bitmaps used by `SYS_SELECT`.  Bit `fd`
/// corresponds to descriptor `fd` (0..63).  A set bit requests that descriptor
/// in that set; the returned masks contain only ready descriptors and the
/// count is the total number of ready bits across the three returned sets.
/// Any requested descriptor that is not a valid readable/writable descriptor
/// returns `Err(())`, matching select's single error result.
fn select_masks(readfds: u64, writefds: u64, exceptfds: u64) -> Result<(u64, u64, u64, u32), ()> {
    let mut ready_read = 0u64;
    let mut ready_write = 0u64;
    let mut ready_except = 0u64;
    let mut count = 0u32;
    let mut fd = 0u32;
    while fd < MAX_SELECT_FDS {
        let bit = 1u64 << fd;
        if (readfds | writefds | exceptfds) & bit != 0 {
            let base = poll_entry_revents(fd as i32, POLLIN | POLLOUT);
            if base & POLLNVAL != 0 {
                return Err(());
            }
            if readfds & bit != 0 && base & (POLLIN | POLLHUP) != 0 {
                ready_read |= bit;
                count += 1;
            }
            if writefds & bit != 0 && base & (POLLOUT | POLLERR) != 0 {
                ready_write |= bit;
                count += 1;
            }
            if exceptfds & bit != 0 && base & (POLLERR | POLLHUP) != 0 {
                ready_except |= bit;
                count += 1;
            }
        }
        fd += 1;
    }
    Ok((ready_read, ready_write, ready_except, count))
}

/// Write the three result bitmaps back to the 24-byte select block.
fn select_write_block(pointer: u64, readfds: u64, writefds: u64, exceptfds: u64) {
    unsafe {
        core::ptr::write_unaligned(pointer as *mut u64, readfds);
        core::ptr::write_unaligned((pointer + 8) as *mut u64, writefds);
        core::ptr::write_unaligned((pointer + 16) as *mut u64, exceptfds);
    }
}

/// `SYS_SELECT`: arguments are a pointer to a 24-byte block of three `u64`
/// bitmaps (`readfds` @0, `writefds` @8, `exceptfds` @16), `nfds` (0..64) and
/// a signed millisecond timeout in argument `c`.  Bits at or above `nfds` are
/// ignored.  Ready bits replace the input bitmaps and the ready-bit total is
/// returned; `0` means timeout, `-1` means invalid arguments or an invalid
/// requested descriptor (reported as select's single error result).
fn select_impl(block_ptr: u64, nfds: u64, timeout_raw: u64) -> i64 {
    if block_ptr == 0 || nfds > MAX_SELECT_FDS as u64 {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let timeout_ms = timeout_raw as u32 as i32 as i64;
    let Some(_block) = user_buffer(block_ptr, SELECT_BLOCK_SIZE) else {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    };
    if !user_writable(block_ptr, SELECT_BLOCK_SIZE) {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }
    let mask = if nfds == 0 {
        0
    } else if nfds >= MAX_SELECT_FDS as u64 {
        u64::MAX
    } else {
        (1u64 << nfds) - 1
    };
    let readfds = unsafe { core::ptr::read_unaligned(block_ptr as *const u64) } & mask;
    let writefds = unsafe { core::ptr::read_unaligned((block_ptr + 8) as *const u64) } & mask;
    let exceptfds = unsafe { core::ptr::read_unaligned((block_ptr + 16) as *const u64) } & mask;
    let (mut out_read, mut out_write, mut out_except, mut ready) =
        match select_masks(readfds, writefds, exceptfds) {
            Ok(values) => values,
            Err(()) => {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
        };
    let timeout = poll_timeout_ticks(timeout_ms);
    let start = interrupts::ticks();
    let deadline = match timeout {
        None => u32::MAX,
        Some(ticks) => start.wrapping_add(ticks),
    };
    let mut blocked = false;
    loop {
        if ready != 0 {
            select_write_block(block_ptr, out_read, out_write, out_except);
            SELECT_READY_FDS.fetch_add(ready, Ordering::Relaxed);
            if blocked {
                SELECT_BLOCKED.fetch_add(1, Ordering::Relaxed);
            }
            return ready as i64;
        }
        if let Some(ticks) = timeout {
            if ticks == 0 || interrupts::ticks().wrapping_sub(start) >= ticks {
                if ticks != 0 {
                    SELECT_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                }
                if blocked {
                    SELECT_BLOCKED.fetch_add(1, Ordering::Relaxed);
                }
                select_write_block(block_ptr, 0, 0, 0);
                return 0;
            }
        }
        let slept = task::wait_on(&POLL_WAIT, deadline, || {
            match select_masks(readfds, writefds, exceptfds) {
                Ok((_read, _write, _except, count)) => count != 0,
                Err(()) => false,
            }
        });
        if slept {
            blocked = true;
        }
        match select_masks(readfds, writefds, exceptfds) {
            Ok((read, write, except, count)) => {
                out_read = read;
                out_write = write;
                out_except = except;
                ready = count;
            }
            Err(()) => {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
        }
    }
}

static ACTIVE_DESCRIPTIONS: AtomicU32 = AtomicU32::new(0);
static PEAK_DESCRIPTIONS: AtomicU32 = AtomicU32::new(0);

/// Allocate a fresh description with `refs = 1`.  Must run with interrupts
/// disabled (every caller is a syscall, task spawn or task finish path).
fn alloc_description(description: FileDescription) -> Option<usize> {
    let table = descriptions();
    let index = table.iter().position(|entry| entry.refs == 0)?;
    table[index] = description;
    let active = ACTIVE_DESCRIPTIONS.fetch_add(1, Ordering::Relaxed) + 1;
    let mut peak = PEAK_DESCRIPTIONS.load(Ordering::Relaxed);
    while active > peak {
        match PEAK_DESCRIPTIONS.compare_exchange_weak(
            peak,
            active,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(current) => peak = current,
        }
    }
    Some(index)
}

/// Add one descriptor reference to a live description.
fn retain_description(index: usize) -> bool {
    if index >= MAX_DESCRIPTIONS {
        return false;
    }
    let entry = &mut descriptions()[index];
    if entry.refs == 0 {
        return false;
    }
    match entry.refs.checked_add(1) {
        Some(refs) => {
            entry.refs = refs;
            true
        }
        None => false,
    }
}

/// Drop one end reference to a pipe description.  Counts live descriptions
/// (shared by descriptors), not descriptor slots.  Closing the last writer
/// wakes blocked readers for EOF; closing the last reader wakes blocked
/// writers so they fail instead of blocking forever.
fn pipe_end_release(index: usize, flags: u8) {
    if index >= MAX_PIPES {
        return;
    }
    let p = &mut pipes()[index];
    if !p.used {
        return;
    }
    let mut changed = false;
    match (flags & O_ACCMODE as u8) as u64 {
        O_RDONLY => {
            p.readers = p.readers.saturating_sub(1);
            if p.readers == 0 {
                PIPE_WRITE_WAIT[index].wake_all();
                changed = true;
            }
        }
        O_WRONLY => {
            p.writers = p.writers.saturating_sub(1);
            if p.writers == 0 {
                PIPE_READ_WAIT[index].wake_all();
                changed = true;
            }
        }
        _ => {}
    }
    if p.readers == 0 && p.writers == 0 {
        *p = Pipe::EMPTY;
        changed = true;
    }
    if changed {
        POLL_WAIT.wake_all();
    }
}

/// Drop one descriptor reference, releasing the tmpfs inode or pipe end when
/// the last descriptor of the last task goes away.
fn release_description(index: usize) {
    if index >= MAX_DESCRIPTIONS {
        return;
    }
    let table = descriptions();
    let entry = &mut table[index];
    if entry.refs == 0 {
        return;
    }
    entry.refs -= 1;
    if entry.refs == 0 {
        let kind = entry.kind;
        let index = entry.index;
        let handle = entry.handle;
        let flags = entry.flags;
        *entry = FileDescription::EMPTY;
        if kind == KIND_TMPFS {
            tmpfs::release(handle);
        } else if kind == KIND_PIPE {
            pipe_end_release(index as usize, flags);
        } else if kind == KIND_EPOLL {
            epoll_release(index as usize);
        }
        ACTIVE_DESCRIPTIONS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Drop the descriptor in `slot`/`fd_index`, releasing its description.
fn close_fd_at(slot: usize, fd_index: usize) {
    if slot >= task::MAX_TASKS || fd_index >= MAX_OPEN_FILES {
        return;
    }
    let entry = open_files()[slot][fd_index];
    if entry.pid == 0 && entry.desc == 0 {
        return;
    }
    open_files()[slot][fd_index] = OpenFd::EMPTY;
    if entry.desc != 0 {
        release_description((entry.desc - 1) as usize);
    }
}

/// Descriptor table occupancy and peak shared descriptions, for diagnostics.
#[derive(Clone, Copy)]
pub struct DescriptorState {
    pub active_fds: u32,
    pub active_descriptions: u32,
    pub peak_descriptions: u32,
}

pub fn descriptor_state() -> DescriptorState {
    let restore = interrupts::enabled();
    interrupts::disable();
    let mut active_fds = 0u32;
    for slot in 0..task::MAX_TASKS {
        for entry in open_files()[slot].iter() {
            if entry.desc != 0 {
                active_fds += 1;
            }
        }
    }
    let mut active_descriptions = 0u32;
    for entry in descriptions().iter() {
        if entry.refs != 0 {
            active_descriptions += 1;
        }
    }
    let peak_descriptions = PEAK_DESCRIPTIONS.load(Ordering::Relaxed);
    if restore {
        interrupts::enable();
    }
    DescriptorState {
        active_fds,
        active_descriptions,
        peak_descriptions,
    }
}

static WRITE_CALLS: AtomicU32 = AtomicU32::new(0);
static WRITE_BYTES: AtomicU32 = AtomicU32::new(0);
static EXIT_CALLS: AtomicU32 = AtomicU32::new(0);
static GETPID_CALLS: AtomicU32 = AtomicU32::new(0);
static YIELD_CALLS: AtomicU32 = AtomicU32::new(0);
static SLEEP_CALLS: AtomicU32 = AtomicU32::new(0);
static UPTIME_CALLS: AtomicU32 = AtomicU32::new(0);
static PROBE_CALLS: AtomicU32 = AtomicU32::new(0);
static SPAWN_CALLS: AtomicU32 = AtomicU32::new(0);
static WAIT_CALLS: AtomicU32 = AtomicU32::new(0);
static ARG_CALLS: AtomicU32 = AtomicU32::new(0);
static CLOCK_CALLS: AtomicU32 = AtomicU32::new(0);
static CLOCK_MS_CALLS: AtomicU32 = AtomicU32::new(0);
static WAIT_STATUS_CALLS: AtomicU32 = AtomicU32::new(0);
static INVALID_CALLS: AtomicU32 = AtomicU32::new(0);
static LAST_PID: AtomicU32 = AtomicU32::new(0);
static LAST_CHILD_PID: AtomicU32 = AtomicU32::new(0);
static LAST_CHILD_STATUS: AtomicU32 = AtomicU32::new(0);
static LAST_WAIT_STATUS: AtomicU32 = AtomicU32::new(0);
static LAST_CLOCK: AtomicU32 = AtomicU32::new(0);
static LAST_CLOCK_MS_LOW: AtomicU32 = AtomicU32::new(0);
static LAST_CLOCK_MS_HIGH: AtomicU32 = AtomicU32::new(0);
static SLEEP_TICKS_OBSERVED: AtomicU32 = AtomicU32::new(0);
static OPEN_CALLS: AtomicU32 = AtomicU32::new(0);
static READ_CALLS: AtomicU32 = AtomicU32::new(0);
static READ_BYTES: AtomicU32 = AtomicU32::new(0);
static CLOSE_CALLS: AtomicU32 = AtomicU32::new(0);
static NAMED_SPAWN_CALLS: AtomicU32 = AtomicU32::new(0);
static BRK_CALLS: AtomicU32 = AtomicU32::new(0);
static HEAP_PAGES_MAPPED: AtomicU32 = AtomicU32::new(0);
static HEAP_PAGES_RELEASED: AtomicU32 = AtomicU32::new(0);
static LAST_BRK: AtomicU32 = AtomicU32::new(0);
static CREATE_CALLS: AtomicU32 = AtomicU32::new(0);
static TRUNCATE_CALLS: AtomicU32 = AtomicU32::new(0);
static FILE_WRITE_CALLS: AtomicU32 = AtomicU32::new(0);
static FILE_WRITE_BYTES: AtomicU32 = AtomicU32::new(0);
static SEEK_CALLS: AtomicU32 = AtomicU32::new(0);
static UNLINK_CALLS: AtomicU32 = AtomicU32::new(0);
static SPAWNV_CALLS: AtomicU32 = AtomicU32::new(0);
static MKDIR_CALLS: AtomicU32 = AtomicU32::new(0);
static RENAME_CALLS: AtomicU32 = AtomicU32::new(0);
static RMDIR_CALLS: AtomicU32 = AtomicU32::new(0);
static STAT_CALLS: AtomicU32 = AtomicU32::new(0);
static CHMOD_CALLS: AtomicU32 = AtomicU32::new(0);
static CHOWN_CALLS: AtomicU32 = AtomicU32::new(0);
static UTIMENS_CALLS: AtomicU32 = AtomicU32::new(0);
static MOUNT_CALLS: AtomicU32 = AtomicU32::new(0);
static MOUNT_GET_CALLS: AtomicU32 = AtomicU32::new(0);
static SNAPSHOT_SAVE_CALLS: AtomicU32 = AtomicU32::new(0);
static SNAPSHOT_RESTORE_CALLS: AtomicU32 = AtomicU32::new(0);
static SNAPSHOT_DISCARD_CALLS: AtomicU32 = AtomicU32::new(0);
static STORE_FORMAT_CALLS: AtomicU32 = AtomicU32::new(0);
static STORE_SAVE_CALLS: AtomicU32 = AtomicU32::new(0);
static STORE_LOAD_CALLS: AtomicU32 = AtomicU32::new(0);
static STORE_VERIFY_CALLS: AtomicU32 = AtomicU32::new(0);
static STORE_DELETE_CALLS: AtomicU32 = AtomicU32::new(0);
static STORE_STATUS_CALLS: AtomicU32 = AtomicU32::new(0);
static DUP_CALLS: AtomicU32 = AtomicU32::new(0);
static DUP2_CALLS: AtomicU32 = AtomicU32::new(0);
static FCNTL_CALLS: AtomicU32 = AtomicU32::new(0);
static INHERITED_FDS: AtomicU32 = AtomicU32::new(0);
static CLOEXEC_SKIPPED: AtomicU32 = AtomicU32::new(0);
static LAST_ARGC: AtomicU32 = AtomicU32::new(0);
static FORK_CALLS: AtomicU32 = AtomicU32::new(0);
static EXEC_CALLS: AtomicU32 = AtomicU32::new(0);
static EXEC_FAILURES: AtomicU32 = AtomicU32::new(0);
static FORKED_FDS: AtomicU32 = AtomicU32::new(0);
static CLOEXEC_CLOSED: AtomicU32 = AtomicU32::new(0);
static PIPE_CALLS: AtomicU32 = AtomicU32::new(0);
static PIPE2_CALLS: AtomicU32 = AtomicU32::new(0);
static PIPE_RESIZE_CALLS: AtomicU32 = AtomicU32::new(0);
static PIPE_READ_CALLS: AtomicU32 = AtomicU32::new(0);
static PIPE_WRITE_CALLS: AtomicU32 = AtomicU32::new(0);
static PIPE_READ_BYTES: AtomicU32 = AtomicU32::new(0);
static PIPE_WRITE_BYTES: AtomicU32 = AtomicU32::new(0);
static PIPE_BLOCKED_READS: AtomicU32 = AtomicU32::new(0);
static PIPE_BLOCKED_WRITES: AtomicU32 = AtomicU32::new(0);
static PIPE_EOF_READS: AtomicU32 = AtomicU32::new(0);
static PIPE_BROKEN_WRITES: AtomicU32 = AtomicU32::new(0);
static PIPE_WOULD_BLOCK: AtomicU32 = AtomicU32::new(0);
static POLL_CALLS: AtomicU32 = AtomicU32::new(0);
static POLL_BLOCKED: AtomicU32 = AtomicU32::new(0);
static POLL_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
static POLL_READY_FDS: AtomicU32 = AtomicU32::new(0);
static POLL_NVAL: AtomicU32 = AtomicU32::new(0);
static EPOLL_CREATE_CALLS: AtomicU32 = AtomicU32::new(0);
static EPOLL_CTL_SUCCESSES: AtomicU32 = AtomicU32::new(0);
static EPOLL_READY_EVENTS: AtomicU32 = AtomicU32::new(0);
static EPOLL_WAIT_CALLS: AtomicU32 = AtomicU32::new(0);
static EPOLL_BLOCKED: AtomicU32 = AtomicU32::new(0);
static EPOLL_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
static SELECT_CALLS: AtomicU32 = AtomicU32::new(0);
static SELECT_BLOCKED: AtomicU32 = AtomicU32::new(0);
static SELECT_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
static SELECT_READY_FDS: AtomicU32 = AtomicU32::new(0);
static PSELECT_CALLS: AtomicU32 = AtomicU32::new(0);
static PPOLL_CALLS: AtomicU32 = AtomicU32::new(0);
static EPOLL_PWAIT_CALLS: AtomicU32 = AtomicU32::new(0);

/// Counters exposed to the `user` command and the self-test.
#[derive(Clone, Copy)]
pub struct Stats {
    pub write_calls: u32,
    pub write_bytes: u32,
    pub exit_calls: u32,
    pub getpid_calls: u32,
    pub yield_calls: u32,
    pub sleep_calls: u32,
    pub uptime_calls: u32,
    pub probe_calls: u32,
    pub spawn_calls: u32,
    pub wait_calls: u32,
    pub arg_calls: u32,
    pub clock_calls: u32,
    pub clock_ms_calls: u32,
    pub wait_status_calls: u32,
    pub invalid_calls: u32,
    pub last_pid: u32,
    pub last_child_pid: u32,
    pub last_child_status: u32,
    pub last_wait_status: u32,
    pub last_clock: u32,
    pub last_clock_ms: u64,
    pub sleep_ticks_observed: u32,
    pub open_calls: u32,
    pub read_calls: u32,
    pub read_bytes: u32,
    pub close_calls: u32,
    pub named_spawn_calls: u32,
    pub brk_calls: u32,
    pub heap_pages_mapped: u32,
    pub heap_pages_released: u32,
    pub last_brk: u32,
    pub create_calls: u32,
    pub truncate_calls: u32,
    pub file_write_calls: u32,
    pub file_write_bytes: u32,
    pub seek_calls: u32,
    pub unlink_calls: u32,
    pub spawnv_calls: u32,
    pub mkdir_calls: u32,
    pub rename_calls: u32,
    pub rmdir_calls: u32,
    pub stat_calls: u32,
    pub chmod_calls: u32,
    pub chown_calls: u32,
    pub utimens_calls: u32,
    pub mount_calls: u32,
    pub mount_get_calls: u32,
    pub snapshot_save_calls: u32,
    pub snapshot_restore_calls: u32,
    pub snapshot_discard_calls: u32,
    pub store_format_calls: u32,
    pub store_save_calls: u32,
    pub store_load_calls: u32,
    pub store_verify_calls: u32,
    pub store_delete_calls: u32,
    pub store_status_calls: u32,
    pub dup_calls: u32,
    pub dup2_calls: u32,
    pub fcntl_calls: u32,
    pub inherited_fds: u32,
    pub cloexec_skipped: u32,
    pub last_argc: u32,
    pub fork_calls: u32,
    pub exec_calls: u32,
    pub exec_failures: u32,
    pub forked_fds: u32,
    pub cloexec_closed: u32,
    pub pipe_calls: u32,
    pub pipe2_calls: u32,
    pub pipe_resize_calls: u32,
    pub pipe_read_calls: u32,
    pub pipe_write_calls: u32,
    pub pipe_read_bytes: u32,
    pub pipe_write_bytes: u32,
    pub pipe_blocked_reads: u32,
    pub pipe_blocked_writes: u32,
    pub pipe_eof_reads: u32,
    pub pipe_broken_writes: u32,
    pub pipe_would_block: u32,
    pub poll_calls: u32,
    pub poll_blocked: u32,
    pub poll_timeouts: u32,
    pub poll_ready_fds: u32,
    pub poll_nval: u32,
    pub epoll_create_calls: u32,
    pub epoll_ctl_successes: u32,
    pub epoll_ready_events: u32,
    pub epoll_wait_calls: u32,
    pub epoll_blocked: u32,
    pub epoll_timeouts: u32,
    pub select_calls: u32,
    pub select_blocked: u32,
    pub select_timeouts: u32,
    pub select_ready_fds: u32,
    pub pselect_calls: u32,
    pub ppoll_calls: u32,
    pub epoll_pwait_calls: u32,
}

pub fn stats() -> Stats {
    Stats {
        write_calls: WRITE_CALLS.load(Ordering::Relaxed),
        write_bytes: WRITE_BYTES.load(Ordering::Relaxed),
        exit_calls: EXIT_CALLS.load(Ordering::Relaxed),
        getpid_calls: GETPID_CALLS.load(Ordering::Relaxed),
        yield_calls: YIELD_CALLS.load(Ordering::Relaxed),
        sleep_calls: SLEEP_CALLS.load(Ordering::Relaxed),
        uptime_calls: UPTIME_CALLS.load(Ordering::Relaxed),
        probe_calls: PROBE_CALLS.load(Ordering::Relaxed),
        spawn_calls: SPAWN_CALLS.load(Ordering::Relaxed),
        wait_calls: WAIT_CALLS.load(Ordering::Relaxed),
        arg_calls: ARG_CALLS.load(Ordering::Relaxed),
        clock_calls: CLOCK_CALLS.load(Ordering::Relaxed),
        clock_ms_calls: CLOCK_MS_CALLS.load(Ordering::Relaxed),
        wait_status_calls: WAIT_STATUS_CALLS.load(Ordering::Relaxed),
        invalid_calls: INVALID_CALLS.load(Ordering::Relaxed),
        last_pid: LAST_PID.load(Ordering::Relaxed),
        last_child_pid: LAST_CHILD_PID.load(Ordering::Relaxed),
        last_child_status: LAST_CHILD_STATUS.load(Ordering::Relaxed),
        last_wait_status: LAST_WAIT_STATUS.load(Ordering::Relaxed),
        last_clock: LAST_CLOCK.load(Ordering::Relaxed),
        last_clock_ms: LAST_CLOCK_MS_LOW.load(Ordering::Relaxed) as u64
            | ((LAST_CLOCK_MS_HIGH.load(Ordering::Relaxed) as u64) << 32),
        sleep_ticks_observed: SLEEP_TICKS_OBSERVED.load(Ordering::Relaxed),
        open_calls: OPEN_CALLS.load(Ordering::Relaxed),
        read_calls: READ_CALLS.load(Ordering::Relaxed),
        read_bytes: READ_BYTES.load(Ordering::Relaxed),
        close_calls: CLOSE_CALLS.load(Ordering::Relaxed),
        named_spawn_calls: NAMED_SPAWN_CALLS.load(Ordering::Relaxed),
        brk_calls: BRK_CALLS.load(Ordering::Relaxed),
        heap_pages_mapped: HEAP_PAGES_MAPPED.load(Ordering::Relaxed),
        heap_pages_released: HEAP_PAGES_RELEASED.load(Ordering::Relaxed),
        last_brk: LAST_BRK.load(Ordering::Relaxed),
        create_calls: CREATE_CALLS.load(Ordering::Relaxed),
        truncate_calls: TRUNCATE_CALLS.load(Ordering::Relaxed),
        file_write_calls: FILE_WRITE_CALLS.load(Ordering::Relaxed),
        file_write_bytes: FILE_WRITE_BYTES.load(Ordering::Relaxed),
        seek_calls: SEEK_CALLS.load(Ordering::Relaxed),
        unlink_calls: UNLINK_CALLS.load(Ordering::Relaxed),
        spawnv_calls: SPAWNV_CALLS.load(Ordering::Relaxed),
        mkdir_calls: MKDIR_CALLS.load(Ordering::Relaxed),
        rename_calls: RENAME_CALLS.load(Ordering::Relaxed),
        rmdir_calls: RMDIR_CALLS.load(Ordering::Relaxed),
        stat_calls: STAT_CALLS.load(Ordering::Relaxed),
        chmod_calls: CHMOD_CALLS.load(Ordering::Relaxed),
        chown_calls: CHOWN_CALLS.load(Ordering::Relaxed),
        utimens_calls: UTIMENS_CALLS.load(Ordering::Relaxed),
        mount_calls: MOUNT_CALLS.load(Ordering::Relaxed),
        mount_get_calls: MOUNT_GET_CALLS.load(Ordering::Relaxed),
        snapshot_save_calls: SNAPSHOT_SAVE_CALLS.load(Ordering::Relaxed),
        snapshot_restore_calls: SNAPSHOT_RESTORE_CALLS.load(Ordering::Relaxed),
        snapshot_discard_calls: SNAPSHOT_DISCARD_CALLS.load(Ordering::Relaxed),
        store_format_calls: STORE_FORMAT_CALLS.load(Ordering::Relaxed),
        store_save_calls: STORE_SAVE_CALLS.load(Ordering::Relaxed),
        store_load_calls: STORE_LOAD_CALLS.load(Ordering::Relaxed),
        store_verify_calls: STORE_VERIFY_CALLS.load(Ordering::Relaxed),
        store_delete_calls: STORE_DELETE_CALLS.load(Ordering::Relaxed),
        store_status_calls: STORE_STATUS_CALLS.load(Ordering::Relaxed),
        dup_calls: DUP_CALLS.load(Ordering::Relaxed),
        dup2_calls: DUP2_CALLS.load(Ordering::Relaxed),
        fcntl_calls: FCNTL_CALLS.load(Ordering::Relaxed),
        inherited_fds: INHERITED_FDS.load(Ordering::Relaxed),
        cloexec_skipped: CLOEXEC_SKIPPED.load(Ordering::Relaxed),
        last_argc: LAST_ARGC.load(Ordering::Relaxed),
        fork_calls: FORK_CALLS.load(Ordering::Relaxed),
        exec_calls: EXEC_CALLS.load(Ordering::Relaxed),
        exec_failures: EXEC_FAILURES.load(Ordering::Relaxed),
        forked_fds: FORKED_FDS.load(Ordering::Relaxed),
        cloexec_closed: CLOEXEC_CLOSED.load(Ordering::Relaxed),
        pipe_calls: PIPE_CALLS.load(Ordering::Relaxed),
        pipe2_calls: PIPE2_CALLS.load(Ordering::Relaxed),
        pipe_resize_calls: PIPE_RESIZE_CALLS.load(Ordering::Relaxed),
        pipe_read_calls: PIPE_READ_CALLS.load(Ordering::Relaxed),
        pipe_write_calls: PIPE_WRITE_CALLS.load(Ordering::Relaxed),
        pipe_read_bytes: PIPE_READ_BYTES.load(Ordering::Relaxed),
        pipe_write_bytes: PIPE_WRITE_BYTES.load(Ordering::Relaxed),
        pipe_blocked_reads: PIPE_BLOCKED_READS.load(Ordering::Relaxed),
        pipe_blocked_writes: PIPE_BLOCKED_WRITES.load(Ordering::Relaxed),
        pipe_eof_reads: PIPE_EOF_READS.load(Ordering::Relaxed),
        pipe_broken_writes: PIPE_BROKEN_WRITES.load(Ordering::Relaxed),
        pipe_would_block: PIPE_WOULD_BLOCK.load(Ordering::Relaxed),
        poll_calls: POLL_CALLS.load(Ordering::Relaxed),
        poll_blocked: POLL_BLOCKED.load(Ordering::Relaxed),
        poll_timeouts: POLL_TIMEOUTS.load(Ordering::Relaxed),
        poll_ready_fds: POLL_READY_FDS.load(Ordering::Relaxed),
        poll_nval: POLL_NVAL.load(Ordering::Relaxed),
        epoll_create_calls: EPOLL_CREATE_CALLS.load(Ordering::Relaxed),
        epoll_ctl_successes: EPOLL_CTL_SUCCESSES.load(Ordering::Relaxed),
        epoll_ready_events: EPOLL_READY_EVENTS.load(Ordering::Relaxed),
        epoll_wait_calls: EPOLL_WAIT_CALLS.load(Ordering::Relaxed),
        epoll_blocked: EPOLL_BLOCKED.load(Ordering::Relaxed),
        epoll_timeouts: EPOLL_TIMEOUTS.load(Ordering::Relaxed),
        select_calls: SELECT_CALLS.load(Ordering::Relaxed),
        select_blocked: SELECT_BLOCKED.load(Ordering::Relaxed),
        select_timeouts: SELECT_TIMEOUTS.load(Ordering::Relaxed),
        select_ready_fds: SELECT_READY_FDS.load(Ordering::Relaxed),
        pselect_calls: PSELECT_CALLS.load(Ordering::Relaxed),
        ppoll_calls: PPOLL_CALLS.load(Ordering::Relaxed),
        epoll_pwait_calls: EPOLL_PWAIT_CALLS.load(Ordering::Relaxed),
    }
}

pub fn print_status() {
    let stats = stats();
    let user_size = ramfs::lookup("/bin/nano-user").map_or(0, |file| file.data.len());
    let helper_size = ramfs::lookup("/bin/nano-helper").map_or(0, |file| file.data.len());
    let cat_size = ramfs::lookup("/bin/nano-cat").map_or(0, |file| file.data.len());
    println!(
        "  User ABI    : int 0x80, {} write calls ({} bytes), {} exit calls, {} getpid, {} yield, {} sleep, {} uptime",
        stats.write_calls,
        stats.write_bytes,
        stats.exit_calls,
        stats.getpid_calls,
        stats.yield_calls,
        stats.sleep_calls,
        stats.uptime_calls
    );
    println!(
        "  User ELF    : {} bytes (program 0) + {} bytes (program 1) + {} bytes (program 2) in initrd, last pid {}, {} invalid calls",
        user_size,
        helper_size,
        cat_size,
        stats.last_pid,
        stats.invalid_calls
    );
    println!(
        "  User pages  : NX {}, explicit guard page {:#x}, three embedded program images + shared runtime",
        if paging::nx_enabled() { "enabled" } else { "not advertised" },
        paging::USER_GUARD_PAGE
    );
    println!(
        "  User launch : {} spawn, {} named spawn, {} spawnv (last argc {}), {} wait (last child pid {}, status {}), {} wait_status (last {}), {} arg, {} clock (last {} s), {} clock_ms (last {} ms)",
        stats.spawn_calls,
        stats.named_spawn_calls,
        stats.spawnv_calls,
        stats.last_argc,
        stats.wait_calls,
        stats.last_child_pid,
        stats.last_child_status as i32,
        stats.wait_status_calls,
        stats.last_wait_status as i32,
        stats.arg_calls,
        stats.clock_calls,
        stats.last_clock,
        stats.clock_ms_calls,
        stats.last_clock_ms
    );
    println!(
        "  User initrd : {} files ({} executables), {} open, {} read ({} bytes), {} close, {} brk (last {:#x}, {} heap pages mapped, {} released)",
        ramfs::catalog().len(),
        ramfs::executable_count(),
        stats.open_calls,
        stats.read_calls,
        stats.read_bytes,
        stats.close_calls,
        stats.brk_calls,
        stats.last_brk,
        stats.heap_pages_mapped,
        stats.heap_pages_released
    );
    let tmpfs_stats = tmpfs::stats();
    println!(
        "  User tmpfs  : {} live nodes ({} dirs, {} files, {} unlinked-open, {} B stored, {} B capacity, 64 KiB cap), {} create, {} mkdir, {} rmdir, {} rename, {} truncate, {} file writes ({} bytes), {} seek, {} unlink",
        tmpfs_stats.nodes,
        tmpfs_stats.directories,
        tmpfs_stats.files,
        tmpfs_stats.unlinked,
        tmpfs_stats.bytes,
        tmpfs_stats.capacity,
        stats.create_calls,
        stats.mkdir_calls,
        stats.rmdir_calls,
        stats.rename_calls,
        stats.truncate_calls,
        stats.file_write_calls,
        stats.file_write_bytes,
        stats.seek_calls,
        stats.unlink_calls
    );
    let snapshot = tmpfs::snapshot_stats();
    println!(
        "  User meta   : {} stat, {} chmod, {} chown, {} utimens; paths <= 256 B, components <= 64 B, owner/mode from mount policy",
        stats.stat_calls,
        stats.chmod_calls,
        stats.chown_calls,
        stats.utimens_calls
    );
    println!(
        "  User mounts : {} active policy entries, {} mount changes, {} mount_get; longest-prefix match, ro/noexec enforced",
        tmpfs::mount_count(),
        stats.mount_calls,
        stats.mount_get_calls
    );
    println!(
        "  User snap   : {} ({} B), {} save, {} restore, {} discard; in-memory only",
        if snapshot.saved { "present" } else { "none" },
        snapshot.length,
        stats.snapshot_save_calls,
        stats.snapshot_restore_calls,
        stats.snapshot_discard_calls
    );
    let disk = crate::store::status();
    println!(
        "  User store  : {} ({}), {}/{} slots, {} save, {} load, {} verify, {} delete, {} status, {} format denied (syscalls 34-39)",
        if !disk.present {
            "no ATA disk"
        } else if disk.formatted {
            "formatted"
        } else {
            "unformatted"
        },
        disk.generation,
        disk.used_slots,
        disk.slot_count,
        stats.store_save_calls,
        stats.store_load_calls,
        stats.store_verify_calls,
        stats.store_delete_calls,
        stats.store_status_calls,
        stats.store_format_calls
    );
    let descriptors = descriptor_state();
    let descriptor_totals = self::stats();
    println!(
        "  User fds    : {} open fds, {} active shared descriptions (peak {} of {}), {} dup, {} dup2, {} fcntl, {} inherited, {} close-on-spawn skipped; fds 3..{}",
        descriptors.active_fds,
        descriptors.active_descriptions,
        descriptors.peak_descriptions,
        MAX_DESCRIPTIONS,
        descriptor_totals.dup_calls,
        descriptor_totals.dup2_calls,
        descriptor_totals.fcntl_calls,
        descriptor_totals.inherited_fds,
        descriptor_totals.cloexec_skipped,
        FIRST_FILE_FD + MAX_OPEN_FILES as u64 - 1
    );
    println!(
        "  User fork   : {} fork, {} exec, {} failed exec, {} descriptors inherited by fork, {} close-on-exec closed; deep-copied address spaces keep PIDs across exec",
        descriptor_totals.fork_calls,
        descriptor_totals.exec_calls,
        descriptor_totals.exec_failures,
        descriptor_totals.forked_fds,
        descriptor_totals.cloexec_closed
    );
    println!(
        "  User pipes  : {} active of {} (rings {}..{} B), {} pipe, {} pipe2, {} read ({} B), {} write ({} B), {} resizes, {} blocked reads, {} blocked writes, {} EOF reads, {} broken writes, {} would-block",
        active_pipe_count(),
        MAX_PIPES,
        PIPE_BUFFER_SIZE,
        MAX_PIPE_BUFFER_SIZE,
        descriptor_totals.pipe_calls,
        descriptor_totals.pipe2_calls,
        descriptor_totals.pipe_read_calls,
        descriptor_totals.pipe_read_bytes,
        descriptor_totals.pipe_write_calls,
        descriptor_totals.pipe_write_bytes,
        descriptor_totals.pipe_resize_calls,
        descriptor_totals.pipe_blocked_reads,
        descriptor_totals.pipe_blocked_writes,
        descriptor_totals.pipe_eof_reads,
        descriptor_totals.pipe_broken_writes,
        descriptor_totals.pipe_would_block
    );
    println!(
        "  User poll   : {} poll, {} ppoll, {} blocked, {} timed out, {} ready fds, {} nval; POLLIN/POLLOUT on files and pipes",
        descriptor_totals.poll_calls,
        descriptor_totals.ppoll_calls,
        descriptor_totals.poll_blocked,
        descriptor_totals.poll_timeouts,
        descriptor_totals.poll_ready_fds,
        descriptor_totals.poll_nval
    );
    println!(
        "  User epoll  : {} create1, {} ctl successes, {} ready events, {} epoll_wait, {} epoll_pwait, {} blocked, {} timed out; {} epolls and {} interests active of {}/{}",
        descriptor_totals.epoll_create_calls,
        descriptor_totals.epoll_ctl_successes,
        descriptor_totals.epoll_ready_events,
        descriptor_totals.epoll_wait_calls,
        descriptor_totals.epoll_pwait_calls,
        descriptor_totals.epoll_blocked,
        descriptor_totals.epoll_timeouts,
        active_epoll_count(),
        active_epoll_entries(),
        MAX_EPOLLS,
        MAX_EPOLL_INTERESTS
    );
    println!(
        "  User select : {} select, {} pselect, {} blocked, {} timed out, {} ready fds; three 64-bit fd-set bitmaps (nfds 0..64)",
        descriptor_totals.select_calls,
        descriptor_totals.pselect_calls,
        descriptor_totals.select_blocked,
        descriptor_totals.select_timeouts,
        descriptor_totals.select_ready_fds
    );
    let faults = task::fault_stats();
    println!(
        "  User faults : {} terminated, last vector {}, error {:#x}, status {}, ip {:#018x}, addr {:#018x}",
        faults.faults,
        faults.vector,
        faults.error,
        faults.status,
        faults.instruction_pointer,
        faults.address
    );
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice = bytes.get(offset..end)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(target_arch = "x86_64")]
fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice = bytes.get(offset..end)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

struct ElfHeader {
    entry: u64,
    phoff: usize,
    phentsize: usize,
    phnum: usize,
}

fn parse_header(bytes: &[u8]) -> Option<ElfHeader> {
    if bytes.len() < 64 || &bytes[0..4] != b"\x7fELF" {
        return None;
    }

    #[cfg(target_arch = "x86_64")]
    {
        if bytes[4] != 2 || bytes[5] != 1 || read_u16(bytes, 18)? != 0x3E {
            return None;
        }
        if read_u16(bytes, 16)? != 2 {
            return None;
        }
        Some(ElfHeader {
            entry: read_u64(bytes, 24)?,
            phoff: read_u64(bytes, 32)? as usize,
            phentsize: read_u16(bytes, 54)? as usize,
            phnum: read_u16(bytes, 56)? as usize,
        })
    }

    #[cfg(target_arch = "x86")]
    {
        if bytes[4] != 1 || bytes[5] != 1 || read_u16(bytes, 18)? != 0x03 {
            return None;
        }
        if read_u16(bytes, 16)? != 2 {
            return None;
        }
        Some(ElfHeader {
            entry: read_u32(bytes, 24)? as u64,
            phoff: read_u32(bytes, 28)? as usize,
            phentsize: read_u16(bytes, 42)? as usize,
            phnum: read_u16(bytes, 44)? as usize,
        })
    }
}

struct ProgramHeader {
    kind: u32,
    flags: u32,
    offset: usize,
    vaddr: u64,
    filesz: usize,
    memsz: usize,
}

fn parse_program_header(bytes: &[u8], offset: usize) -> Option<ProgramHeader> {
    #[cfg(target_arch = "x86_64")]
    {
        Some(ProgramHeader {
            kind: read_u32(bytes, offset)?,
            flags: read_u32(bytes, offset + 4)?,
            offset: read_u64(bytes, offset + 8)? as usize,
            vaddr: read_u64(bytes, offset + 16)?,
            filesz: read_u64(bytes, offset + 32)? as usize,
            memsz: read_u64(bytes, offset + 40)? as usize,
        })
    }

    #[cfg(target_arch = "x86")]
    {
        Some(ProgramHeader {
            kind: read_u32(bytes, offset)?,
            offset: read_u32(bytes, offset + 4)? as usize,
            vaddr: read_u32(bytes, offset + 8)? as u64,
            filesz: read_u32(bytes, offset + 16)? as usize,
            memsz: read_u32(bytes, offset + 20)? as usize,
            flags: read_u32(bytes, offset + 24)?,
        })
    }
}

const STACK_BOTTOM: u64 = USER_STACK_TOP - (USER_STACK_PAGES as u64) * paging::PAGE_SIZE;

/// Copy `bytes` into the user address space at `address`.
///
/// The new address space is not active while the process is being created, so
/// startup vectors are written through the physical frames behind the mapped
/// stack pages.
fn write_user_bytes(root: u64, mut address: u64, mut bytes: &[u8]) -> Result<(), &'static str> {
    while !bytes.is_empty() {
        let page = address & paging::PAGE_MASK;
        let info = paging::user_page(root, page).ok_or("startup stack page not mapped")?;
        let offset = (address - page) as usize;
        let chunk = core::cmp::min(bytes.len(), paging::PAGE_SIZE as usize - offset);
        unsafe {
            let destination = (paging::phys_to_virt(info.physical) as *mut u8).add(offset);
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), destination, chunk);
        }
        address += chunk as u64;
        bytes = &bytes[chunk..];
    }
    Ok(())
}

fn write_user_word(root: u64, address: u64, value: usize) -> Result<(), &'static str> {
    write_user_bytes(root, address, &value.to_le_bytes())
}

/// Build the initial process stack and return the stack pointer the kernel
/// hands to the program.
///
/// Layout from the returned pointer upwards: `argc`, `argv[0..argc]`, a null
/// word, `envp[0..envc]`, a second null word and the NUL-terminated strings.
/// The arrays are word sized (`usize`), matching the target architecture.
fn build_startup_stack(
    root: u64,
    argv: &[&[u8]],
    env: &[&[u8]],
) -> Result<u64, &'static str> {
    let word = core::mem::size_of::<usize>();
    let words = 1 + argv.len() + 1 + env.len() + 1;
    let mut total = words * word;
    for argument in argv {
        total = total
            .checked_add(argument.len() + 1)
            .ok_or("startup stack overflow")?;
    }
    for variable in env {
        total = total
            .checked_add(variable.len() + 1)
            .ok_or("startup stack overflow")?;
    }
    if total as u64 > STARTUP_STACK_MARGIN {
        return Err("startup vectors exceed the reserved stack margin");
    }
    let stack = (USER_STACK_TOP - total as u64) & !0xF;
    if stack < STACK_BOTTOM {
        return Err("startup stack below the mapped stack");
    }

    let mut cursor = stack;
    write_user_word(root, cursor, argv.len())?;
    cursor += word as u64;
    let mut string_cursor = stack + (words * word) as u64;
    for argument in argv {
        write_user_word(root, cursor, string_cursor as usize)?;
        cursor += word as u64;
        write_user_bytes(root, string_cursor, argument)?;
        write_user_bytes(root, string_cursor + argument.len() as u64, &[0])?;
        string_cursor += (argument.len() + 1) as u64;
    }
    write_user_word(root, cursor, 0)?;
    cursor += word as u64;
    for variable in env {
        write_user_word(root, cursor, string_cursor as usize)?;
        cursor += word as u64;
        write_user_bytes(root, string_cursor, variable)?;
        write_user_bytes(root, string_cursor + variable.len() as u64, &[0])?;
        string_cursor += (variable.len() + 1) as u64;
    }
    write_user_word(root, cursor, 0)?;
    Ok(stack)
}

/// Allocate and zero one user page, map it into `root` and return its frame.
/// On error nothing extra remains allocated in the address space.
unsafe fn map_new_page(
    root: u64,
    virtual_address: u64,
    writable: bool,
    executable: bool,
) -> Result<u64, &'static str> {
    let frame = paging::allocate_frame().ok_or("frame allocator exhausted")?;
    let pointer = paging::phys_to_virt(frame) as *mut u8;
    for index in 0..paging::PAGE_SIZE as usize {
        core::ptr::write_volatile(pointer.add(index), 0);
    }
    if !paging::map_user_page(root, virtual_address, frame, writable, executable) {
        paging::deallocate_frame(frame);
        return Err("could not map user page");
    }
    Ok(frame)
}

/// Load an ELF executable into a fresh address space, map its user stack and
/// build the startup vectors.  Returns `(entry, initial_stack_pointer)`.
fn load_elf(
    root: u64,
    bytes: &[u8],
    path: &str,
    extra_args: &[&[u8]],
) -> Result<(u64, u64), &'static str> {
    let header = parse_header(bytes).ok_or("invalid ELF header")?;
    if header.phentsize == 0 || header.phnum == 0 {
        return Err("ELF has no program headers");
    }
    if header.entry < USER_WINDOW_BASE || header.entry >= USER_HEAP_BASE {
        return Err("ELF entry outside user code window");
    }

    for index in 0..header.phnum {
        let ph_offset = header
            .phoff
            .checked_add(index.checked_mul(header.phentsize).ok_or("phdr overflow")?)
            .ok_or("phdr overflow")?;
        if ph_offset.checked_add(header.phentsize).map_or(true, |end| end > bytes.len()) {
            return Err("ELF program header outside file");
        }
        let header_size = if cfg!(target_arch = "x86_64") { 56 } else { 32 };
        if header.phentsize < header_size {
            return Err("ELF program header too small");
        }
        let program = parse_program_header(bytes, ph_offset).ok_or("bad program header")?;
        if program.kind != 1 || program.memsz == 0 {
            continue;
        }
        if program.filesz > program.memsz {
            return Err("ELF segment file size exceeds memory size");
        }
        let file_end = program
            .offset
            .checked_add(program.filesz)
            .ok_or("ELF segment overflow")?;
        if file_end > bytes.len() {
            return Err("ELF segment outside file");
        }
        let segment_end = program
            .vaddr
            .checked_add(program.memsz as u64)
            .ok_or("ELF segment address overflow")?;
        if program.vaddr < USER_WINDOW_BASE || segment_end > USER_HEAP_BASE {
            return Err("ELF segment outside user window");
        }

        let first_page = program.vaddr & paging::PAGE_MASK;
        let writable = program.flags & 2 != 0;
        let executable = program.flags & 1 != 0;
        if executable && writable {
            return Err("ELF segment is both writable and executable");
        }
        let mut page = first_page;
        while page < segment_end {
            let frame = unsafe {
                map_new_page(root, page, writable, executable).map_err(|error| error)?
            };

            // Copy the part of the file image that lands in this page.  The
            // rest of the page stays zero, which provides the BSS.
            let page_end = page + paging::PAGE_SIZE;
            let copy_start = core::cmp::max(page, program.vaddr);
            let copy_end = core::cmp::min(page_end, program.vaddr + program.filesz as u64);
            if copy_start < copy_end {
                let source = program.offset + (copy_start - program.vaddr) as usize;
                let length = (copy_end - copy_start) as usize;
                let destination =
                    (paging::phys_to_virt(frame) + (copy_start - page)) as *mut u8;
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        bytes.as_ptr().add(source),
                        destination,
                        length,
                    );
                }
            }
            page = page_end;
        }
    }

    // Map the fixed four-page user stack writable, zeroed and non-executable.
    // The explicit guard page directly below the stack is never mapped.
    let mut page = STACK_BOTTOM;
    while page < USER_STACK_TOP {
        unsafe {
            map_new_page(root, page, true, false)?;
        }
        page += paging::PAGE_SIZE;
    }

    if extra_args.len() > MAX_EXTRA_ARGS {
        return Err("too many startup arguments");
    }
    let mut argv: [&[u8]; 1 + MAX_EXTRA_ARGS] = [&[]; 1 + MAX_EXTRA_ARGS];
    argv[0] = path.as_bytes();
    for (index, argument) in extra_args.iter().enumerate() {
        argv[index + 1] = argument;
    }
    let env = default_env();
    let startup = build_startup_stack(root, &argv[..1 + extra_args.len()], &env)?;
    Ok((header.entry, startup))
}

/// Create an address space, load `nano-user` from the initrd and spawn its task.
pub fn spawn_program(name: &'static str) -> Result<usize, &'static str> {
    let file = ramfs::lookup("/bin/nano-user").ok_or("missing /bin/nano-user in initrd")?;
    spawn_program_mode(name, file.path, file.data, &[], 0, false, 0)
}

/// Spawn the executable at `path` from the initrd with startup argument `arg`.
pub fn spawn_path(
    path: &str,
    arg: u64,
    fault_test: bool,
    parent_pid: u64,
) -> Result<usize, &'static str> {
    spawn_path_args(path, &[], arg, fault_test, parent_pid)
}

/// Spawn the executable at `path` with extra `argv[1..]` strings.  `argv[0]`
/// is always the initrd path of the executable.
pub fn spawn_path_args(
    path: &str,
    extra_args: &[&[u8]],
    arg: u64,
    fault_test: bool,
    parent_pid: u64,
) -> Result<usize, &'static str> {
    let file = ramfs::lookup(path).ok_or("path not found in initrd")?;
    if !file.executable {
        return Err("initrd entry is not executable");
    }
    if extra_args.len() > MAX_EXTRA_ARGS
        || extra_args
            .iter()
            .any(|argument| argument.is_empty() || argument.len() > MAX_ARG_LEN)
    {
        return Err("invalid startup arguments");
    }
    spawn_program_mode(file.name, file.path, file.data, extra_args, arg, fault_test, parent_pid)
}

fn spawn_program_mode(
    name: &'static str,
    path: &'static str,
    elf: &[u8],
    extra_args: &[&[u8]],
    arg: u64,
    fault_test: bool,
    parent_pid: u64,
) -> Result<usize, &'static str> {
    let root = paging::create_address_space().ok_or("could not create address space")?;
    let (entry, startup) = match load_elf(root, elf, path, extra_args) {
        Ok(loaded) => loaded,
        Err(error) => {
            paging::destroy_address_space(root);
            return Err(error);
        }
    };
    match task::spawn_user(name, entry, root, startup, arg, fault_test, parent_pid) {
        Some(slot) => Ok(slot),
        None => {
            paging::destroy_address_space(root);
            Err("no free task slot or kernel stack frame")
        }
    }
}

/// Run the embedded program once, wait for exit and release its slot.
///
/// Used by the `user` shell command.  The caller is normally the shell task, so
/// `join` blocks on the exit queue and the user task gets the CPU.
pub fn run_demo(name: &'static str) -> bool {
    let slot = match spawn_program(name) {
        Ok(slot) => slot,
        Err(error) => {
            println!("  User program: FAIL ({})", error);
            return false;
        }
    };
    let joined = task::join(slot, 1000);
    let status = task::exit_code(slot);
    let finished = task::info(slot).map_or(false, |info| info.state == task::State::Finished);
    let reclaimed = task::reap(slot);
    println!(
        "  User task   : slot {}, waiting {}, exit status {}, {}",
        slot,
        if joined && finished { "completed" } else { "timed out" },
        status,
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    joined && finished && status == 0 && reclaimed
}

/// Validate that `[pointer, pointer + length)` is a mapped user buffer.
fn user_buffer(pointer: u64, length: u64) -> Option<&'static [u8]> {
    if length == 0 {
        return Some(&[]);
    }
    let end = pointer.checked_add(length)?;
    if pointer < USER_WINDOW_BASE || end > USER_WINDOW_END {
        return None;
    }
    let root = task::current_cr3();
    if root == 0 {
        return None;
    }
    let mut page = pointer & paging::PAGE_MASK;
    while page < end {
        paging::user_page(root, page)?;
        page += paging::PAGE_SIZE;
    }
    Some(unsafe { core::slice::from_raw_parts(pointer as *const u8, length as usize) })
}

/// Whether every page of `[pointer, pointer + length)` is mapped writable.
fn user_writable(pointer: u64, length: u64) -> bool {
    if length == 0 {
        return true;
    }
    let Some(end) = pointer.checked_add(length) else {
        return false;
    };
    if pointer < USER_WINDOW_BASE || end > USER_WINDOW_END {
        return false;
    }
    let root = task::current_cr3();
    if root == 0 {
        return false;
    }
    let mut page = pointer & paging::PAGE_MASK;
    while page < end {
        match paging::user_page(root, page) {
            Some(info) if info.writable => {}
            _ => return false,
        }
        page += paging::PAGE_SIZE;
    }
    true
}

/// Read and validate a null-terminated-free UTF-8 path from user memory.
fn user_path(pointer: u64, length: u64) -> Option<&'static str> {
    if length == 0 || length > MAX_PATH {
        return None;
    }
    let bytes = user_buffer(pointer, length)?;
    core::str::from_utf8(bytes).ok()
}

/// Parse a packed `spawnv` block: NUL-terminated strings, the first a path
/// followed by extra arguments, terminated by an empty string (a trailing
/// double NUL).  Returns the executable, the extra arguments and their count.
fn parse_spawnv(
    pointer: u64,
    length: u64,
) -> Option<(
    &'static ramfs::File,
    [&'static [u8]; MAX_EXTRA_ARGS],
    usize,
)> {
    if length == 0 || length > MAX_SPAWN_BLOCK {
        return None;
    }
    let block = user_buffer(pointer, length)?;
    let mut parts: [&'static [u8]; 1 + MAX_EXTRA_ARGS] = [&[]; 1 + MAX_EXTRA_ARGS];
    let mut count = 0usize;
    let mut start = 0usize;
    let mut index = 0usize;
    loop {
        let byte = *block.get(index)?;
        if byte == 0 {
            let part = block.get(start..index)?;
            if part.is_empty() {
                index += 1;
                break;
            }
            if count == parts.len() {
                return None;
            }
            parts[count] = part;
            count += 1;
            index += 1;
            start = index;
        } else {
            index += 1;
        }
    }
    if index != block.len() || count == 0 {
        return None;
    }
    let path_bytes = parts[0];
    if path_bytes.is_empty() || path_bytes.len() > MAX_PATH as usize {
        return None;
    }
    let path = core::str::from_utf8(path_bytes).ok()?;
    let file = ramfs::lookup(path)?;
    if !file.executable {
        return None;
    }
    let extra_count = count - 1;
    if extra_count > MAX_EXTRA_ARGS {
        return None;
    }
    let mut extras: [&'static [u8]; MAX_EXTRA_ARGS] = [&[]; MAX_EXTRA_ARGS];
    for index in 0..extra_count {
        let argument = parts[index + 1];
        if argument.is_empty() || argument.len() > MAX_ARG_LEN {
            return None;
        }
        extras[index] = argument;
    }
    Some((file, extras, extra_count))
}

/// Resolve an open file descriptor belonging to the running task, returning
/// `(task slot, descriptor slot, shared description index)`.
fn current_fd(fd: u64) -> Option<(usize, usize, usize)> {
    if fd < FIRST_FILE_FD || fd >= FIRST_FILE_FD + MAX_OPEN_FILES as u64 {
        return None;
    }
    let slot = task::current_index()?;
    let fd_index = (fd - FIRST_FILE_FD) as usize;
    let entry = open_files()[slot][fd_index];
    if entry.pid == 0 || entry.pid != task::current_pid() || entry.desc == 0 {
        return None;
    }
    let desc_index = (entry.desc - 1) as usize;
    if desc_index >= MAX_DESCRIPTIONS || descriptions()[desc_index].refs == 0 {
        return None;
    }
    Some((slot, fd_index, desc_index))
}

/// Parse a packed `rename` block: exactly two NUL-terminated UTF-8 paths
/// (`old\0new\0`) ending at the end of the supplied block.
fn parse_two_paths(pointer: u64, length: u64) -> Option<(&'static str, &'static str)> {
    if length < 3 || length > MAX_RENAME_BLOCK {
        return None;
    }
    let block = user_buffer(pointer, length)?;
    let separator = block.iter().position(|&byte| byte == 0)?;
    let end = block.len() - 1;
    if block[end] != 0 || separator == end {
        return None;
    }
    let second = block[separator + 1..]
        .iter()
        .position(|&byte| byte == 0)?
        + separator
        + 1;
    if second != end || separator == 0 {
        return None;
    }
    let old = core::str::from_utf8(&block[..separator]).ok()?;
    let new = core::str::from_utf8(&block[separator + 1..second]).ok()?;
    Some((old, new))
}

fn put_le_u16(buffer: &mut [u8], offset: usize, value: u16) {
    let raw = value.to_le_bytes();
    buffer[offset] = raw[0];
    buffer[offset + 1] = raw[1];
}

fn put_le_u32(buffer: &mut [u8], offset: usize, value: u32) {
    let raw = value.to_le_bytes();
    buffer[offset] = raw[0];
    buffer[offset + 1] = raw[1];
    buffer[offset + 2] = raw[2];
    buffer[offset + 3] = raw[3];
}

fn put_le_u64(buffer: &mut [u8], offset: usize, value: u64) {
    let raw = value.to_le_bytes();
    let mut index = 0usize;
    while index < 8 {
        buffer[offset + index] = raw[index];
        index += 1;
    }
}

/// Copy a small kernel-built record into a writable user buffer.
fn store_user_record(pointer: u64, bytes: &[u8]) -> bool {
    if !user_writable(pointer, bytes.len() as u64) {
        return false;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer as *mut u8, bytes.len());
    }
    true
}

struct MountRequest<'a> {
    op: u8,
    fstype: u8,
    flags: u8,
    uid: u16,
    gid: u16,
    file_mode: u16,
    dir_mode: u16,
    path: &'a str,
}

/// Parse the fixed control block used by `SYS_MOUNT`.
fn parse_mount_block(pointer: u64, length: u64) -> Option<MountRequest<'static>> {
    if length < 16 || length > MAX_MOUNT_BLOCK {
        return None;
    }
    let block = user_buffer(pointer, length)?;
    let path_len = read_u16(block, 12)? as u64;
    if path_len == 0 || path_len > MAX_PATH || 16 + path_len != length {
        return None;
    }
    let path_bytes = block.get(16..16 + path_len as usize)?;
    let path = core::str::from_utf8(path_bytes).ok()?;
    Some(MountRequest {
        op: block[0],
        fstype: block[1],
        flags: block[2],
        uid: read_u16(block, 4)?,
        gid: read_u16(block, 6)?,
        file_mode: read_u16(block, 8)?,
        dir_mode: read_u16(block, 10)?,
        path,
    })
}

/// Close every descriptor owned by a finishing task, dropping its reference to
/// each shared description.  An unlinked tmpfs inode survives while another
/// task (for example a child that inherited the descriptor) still holds a
/// reference.  Called with interrupts disabled from `finish_slot`.
pub(crate) fn release_task_open_files(slot: usize) {
    if slot >= task::MAX_TASKS {
        return;
    }
    for fd_index in 0..MAX_OPEN_FILES {
        let entry = open_files()[slot][fd_index];
        if entry.pid != 0 || entry.desc != 0 {
            open_files()[slot][fd_index] = OpenFd::EMPTY;
            if entry.desc != 0 {
                release_description((entry.desc - 1) as usize);
            }
        }
    }
}

/// Inherit the parent's descriptors into a freshly spawned child at the same
/// fd numbers.  Descriptions are shared (incrementing their reference count)
/// so offsets stay common; entries marked close-on-spawn are skipped and
/// inherited entries arrive with the flag cleared.  (`fork` uses
/// [`fork_open_files`] instead, which copies every entry including the flag.)
/// Runs with interrupts disabled from `task::spawn_user`.
pub(crate) fn inherit_open_files(
    parent_slot: usize,
    child_slot: usize,
    parent_pid: u64,
    child_pid: u64,
) -> u32 {
    if parent_slot >= task::MAX_TASKS
        || child_slot >= task::MAX_TASKS
        || parent_slot == child_slot
        || parent_pid == 0
    {
        return 0;
    }
    for fd_index in 0..MAX_OPEN_FILES {
        open_files()[child_slot][fd_index] = OpenFd::EMPTY;
    }
    let mut inherited = 0u32;
    for fd_index in 0..MAX_OPEN_FILES {
        let entry = open_files()[parent_slot][fd_index];
        if entry.desc == 0 || entry.pid != parent_pid {
            continue;
        }
        if entry.cloexec {
            CLOEXEC_SKIPPED.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let desc_index = (entry.desc - 1) as usize;
        if !retain_description(desc_index) {
            continue;
        }
        open_files()[child_slot][fd_index] = OpenFd {
            pid: child_pid,
            desc: entry.desc,
            cloexec: false,
        };
        inherited += 1;
    }
    if inherited != 0 {
        INHERITED_FDS.fetch_add(inherited, Ordering::Relaxed);
    }
    inherited
}

/// Inherit every descriptor of the parent into a freshly forked child at the
/// same descriptor numbers.  Unlike [`inherit_open_files`], `fork` copies the
/// close-on-exec flag too and never skips a marked descriptor: the child gets
/// the same descriptor table, sharing the reference-counted descriptions (and
/// hence their offsets).  On failure all retained descriptions are released
/// and the child table is left empty.  Runs with interrupts disabled from
/// `task::fork_current`.
pub(crate) fn fork_open_files(
    parent_slot: usize,
    child_slot: usize,
    parent_pid: u64,
    child_pid: u64,
) -> bool {
    if parent_slot >= task::MAX_TASKS
        || child_slot >= task::MAX_TASKS
        || parent_slot == child_slot
        || parent_pid == 0
        || child_pid == 0
    {
        return false;
    }
    for fd_index in 0..MAX_OPEN_FILES {
        open_files()[child_slot][fd_index] = OpenFd::EMPTY;
    }
    let mut copied = 0u32;
    for fd_index in 0..MAX_OPEN_FILES {
        let entry = open_files()[parent_slot][fd_index];
        if entry.desc == 0 || entry.pid != parent_pid {
            continue;
        }
        let desc_index = (entry.desc - 1) as usize;
        if desc_index >= MAX_DESCRIPTIONS || !retain_description(desc_index) {
            for undo in 0..fd_index {
                let prior = open_files()[child_slot][undo];
                if prior.desc != 0 {
                    open_files()[child_slot][undo] = OpenFd::EMPTY;
                    release_description((prior.desc - 1) as usize);
                }
            }
            return false;
        }
        open_files()[child_slot][fd_index] = OpenFd {
            pid: child_pid,
            desc: entry.desc,
            cloexec: entry.cloexec,
        };
        copied += 1;
    }
    if copied != 0 {
        FORKED_FDS.fetch_add(copied, Ordering::Relaxed);
    }
    true
}

/// Close every descriptor marked close-on-exec after a successful `exec`.
/// Unmarked descriptors stay in the same slots and keep sharing their
/// descriptions.  Runs with interrupts disabled from `task::exec_current`.
pub(crate) fn close_exec_open_files(slot: usize) {
    if slot >= task::MAX_TASKS {
        return;
    }
    let mut closed = 0u32;
    for fd_index in 0..MAX_OPEN_FILES {
        let entry = open_files()[slot][fd_index];
        if entry.desc == 0 || !entry.cloexec {
            continue;
        }
        open_files()[slot][fd_index] = OpenFd::EMPTY;
        release_description((entry.desc - 1) as usize);
        closed += 1;
    }
    if closed != 0 {
        CLOEXEC_CLOSED.fetch_add(closed, Ordering::Relaxed);
    }
}

fn user_elf() -> &'static [u8] {
    ramfs::lookup("/bin/nano-user").map_or(&[], |file| file.data)
}

/// System-call dispatcher called from the vector-128 interrupt gate.
///
/// The gate is DPL 3, so `int 0x80` is only accepted from user mode; calls that
/// somehow arrive from CPL 0 are rejected.  The return value is placed in the
/// saved accumulator of the interrupted user context.
fn user_name(pointer: u64, length: u64) -> Option<&'static str> {
    if length == 0 || length > STORE_NAME_MAX {
        return None;
    }
    let bytes = user_buffer(pointer, length)?;
    let name = core::str::from_utf8(bytes).ok()?;
    if crate::store::valid_name(name) {
        Some(name)
    } else {
        None
    }
}

pub fn syscall(
    number: u64,
    a: u64,
    b: u64,
    c: u64,
    frame_address: usize,
    from_user: bool,
) -> i64 {
    if !from_user {
        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
        return -1;
    }

    match number {
        SYS_WRITE => {
            if a == 1 || a == 2 {
                if c > MAX_WRITE {
                    INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                    return -1;
                }
                let Some(bytes) = user_buffer(b, c) else {
                    INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                    return -1;
                };
                WRITE_CALLS.fetch_add(1, Ordering::Relaxed);
                WRITE_BYTES.fetch_add(bytes.len() as u32, Ordering::Relaxed);
                for byte in bytes {
                    console::put_byte(*byte);
                }
                return bytes.len() as i64;
            }
            let Some((_slot, _fd_index, desc_index)) = current_fd(a) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let entry = descriptions()[desc_index];
            if !entry.writable() || c > MAX_WRITE {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let Some(bytes) = user_buffer(b, c) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if entry.kind == KIND_PIPE {
                return pipe_write(desc_index, bytes);
            }
            if entry.kind != KIND_TMPFS {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let mut offset = entry.offset as usize;
            if entry.flags & O_APPEND as u8 != 0 {
                offset = tmpfs::length(entry.handle).unwrap_or(0);
            }
            let Some(written) = tmpfs::write_at(entry.handle, offset, bytes) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            descriptions()[desc_index].offset = (offset + written) as u32;
            FILE_WRITE_CALLS.fetch_add(1, Ordering::Relaxed);
            FILE_WRITE_BYTES.fetch_add(written as u32, Ordering::Relaxed);
            written as i64
        }
        SYS_EXIT => {
            EXIT_CALLS.fetch_add(1, Ordering::Relaxed);
            task::finish_user(a as i32)
        }
        SYS_GETPID => {
            GETPID_CALLS.fetch_add(1, Ordering::Relaxed);
            let pid = task::current_pid();
            LAST_PID.store(pid as u32, Ordering::Relaxed);
            pid as i64
        }
        SYS_YIELD => {
            YIELD_CALLS.fetch_add(1, Ordering::Relaxed);
            if task::yield_now() {
                0
            } else {
                -1
            }
        }
        SYS_SLEEP => {
            if a > 10_000 {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            SLEEP_CALLS.fetch_add(1, Ordering::Relaxed);
            let before = interrupts::ticks();
            let woke = task::sleep_ticks(a as u32);
            let elapsed = interrupts::ticks().wrapping_sub(before);
            SLEEP_TICKS_OBSERVED.fetch_add(elapsed, Ordering::Relaxed);
            if woke {
                0
            } else {
                -1
            }
        }
        SYS_UPTIME => {
            UPTIME_CALLS.fetch_add(1, Ordering::Relaxed);
            interrupts::ticks() as i64
        }
        SYS_FAULT_PROBE => {
            PROBE_CALLS.fetch_add(1, Ordering::Relaxed);
            if task::current_fault_test() {
                1
            } else {
                0
            }
        }
        SYS_SPAWN => {
            let Some(entry) = program_entry(a) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if tmpfs::path_noexec(entry.path) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            SPAWN_CALLS.fetch_add(1, Ordering::Relaxed);
            let parent_pid = task::current_pid();
            let (name, arg) = match a {
                PROGRAM_HELPER => ("user-helper", 0),
                PROGRAM_CAT => ("nano-cat", 0),
                _ => ("user-child", 1),
            };
            match spawn_program_mode(name, entry.path, entry.data, &[], arg, false, parent_pid) {
                Ok(slot) => match task::pid_of(slot) {
                    Some(pid) => {
                        LAST_CHILD_PID.store(pid as u32, Ordering::Relaxed);
                        pid as i64
                    }
                    None => -1,
                },
                Err(_) => -1,
            }
        }
        SYS_WAIT => {
            WAIT_CALLS.fetch_add(1, Ordering::Relaxed);
            if a == 0 || task::slot_for_pid(a).is_none() {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            match task::wait_child(a, 500) {
                Some(status) => {
                    LAST_CHILD_PID.store(a as u32, Ordering::Relaxed);
                    LAST_CHILD_STATUS.store(status as u32, Ordering::Relaxed);
                    status as i64
                }
                None => -1,
            }
        }
        SYS_WAIT_STATUS => {
            WAIT_STATUS_CALLS.fetch_add(1, Ordering::Relaxed);
            if a == 0 || task::slot_for_pid(a).is_none() {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                LAST_WAIT_STATUS.store((-1i32) as u32, Ordering::Relaxed);
                return -1;
            }
            match task::peek_child_status(a) {
                Some(status) => {
                    LAST_WAIT_STATUS.store(status as u32, Ordering::Relaxed);
                    status as i64
                }
                None => {
                    LAST_WAIT_STATUS.store((-1i32) as u32, Ordering::Relaxed);
                    -1
                }
            }
        }
        SYS_ARG => {
            ARG_CALLS.fetch_add(1, Ordering::Relaxed);
            task::current_arg() as i64
        }
        SYS_CLOCK => {
            CLOCK_CALLS.fetch_add(1, Ordering::Relaxed);
            match crate::rtc::correlated_seconds() {
                Some(seconds) => {
                    LAST_CLOCK.store(seconds as u32, Ordering::Relaxed);
                    seconds
                }
                None => -1,
            }
        }
        SYS_CLOCK_MS => {
            CLOCK_MS_CALLS.fetch_add(1, Ordering::Relaxed);
            match crate::rtc::correlated_millis() {
                Some(millis) => {
                    let bits = millis as u64;
                    LAST_CLOCK_MS_LOW.store(bits as u32, Ordering::Relaxed);
                    LAST_CLOCK_MS_HIGH.store((bits >> 32) as u32, Ordering::Relaxed);
                    millis
                }
                None => -1,
            }
        }
        SYS_OPEN => {
            if a & !O_VALID != 0 || c == 0 || c > MAX_PATH {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let access = a & O_ACCMODE;
            if access > O_RDWR
                || (a & (O_TRUNC | O_APPEND) != 0 && access == O_RDONLY)
            {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let Some(path) = user_path(b, c) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let Some(slot) = task::current_index() else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let pid = task::current_pid();
            let Some(free) = open_files()[slot]
                .iter()
                .position(|entry| entry.pid != pid || entry.desc == 0)
            else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };

            let mut kind = KIND_INITRD;
            let mut index = 0u8;
            let mut handle = tmpfs::Handle::NONE;
            if let Some(file_index) =
                ramfs::catalog().iter().position(|file| file.path == path)
            {
                // Initrd entries are immutable: only O_RDONLY (optionally
                // O_NONBLOCK) opens work; mutating flags stay rejected.
                if a & !(O_NONBLOCK as u64) != O_RDONLY {
                    INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                    return -1;
                }
                index = file_index as u8;
            } else if let Some(tmp_handle) = tmpfs::find_file(path) {
                let read_wanted = access != O_WRONLY;
                let write_wanted = access != O_RDONLY;
                if !tmpfs::file_allows(tmp_handle, read_wanted, write_wanted) {
                    INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                    return -1;
                }
                if a & O_TRUNC != 0 {
                    if !tmpfs::truncate(tmp_handle) {
                        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    }
                    TRUNCATE_CALLS.fetch_add(1, Ordering::Relaxed);
                }
                kind = KIND_TMPFS;
                handle = tmp_handle;
            } else if a & O_CREAT != 0 {
                let Some(tmp_handle) = tmpfs::create_file(path) else {
                    INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                    return -1;
                };
                CREATE_CALLS.fetch_add(1, Ordering::Relaxed);
                kind = KIND_TMPFS;
                handle = tmp_handle;
            } else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if kind == KIND_TMPFS && !tmpfs::retain(handle) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let Some(desc_index) = alloc_description(FileDescription {
                refs: 1,
                kind,
                index,
                handle,
                flags: a as u8,
                offset: 0,
            }) else {
                if kind == KIND_TMPFS {
                    tmpfs::release(handle);
                }
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };

            open_files()[slot][free] = OpenFd {
                pid,
                desc: (desc_index + 1) as u8,
                cloexec: false,
            };
            OPEN_CALLS.fetch_add(1, Ordering::Relaxed);
            (FIRST_FILE_FD + free as u64) as i64
        }
        SYS_READ => {
            let Some((_slot, _fd_index, desc_index)) = current_fd(a) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let entry = descriptions()[desc_index];
            if !entry.readable() {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            if c == 0 {
                READ_CALLS.fetch_add(1, Ordering::Relaxed);
                return 0;
            }
            if c > MAX_WRITE || !user_writable(b, c) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            if entry.kind == KIND_PIPE {
                return pipe_read(desc_index, b, c as usize);
            }
            let offset = entry.offset as usize;
            let count = match entry.kind {
                KIND_INITRD => {
                    let Some(file) = ramfs::catalog().get(entry.index as usize) else {
                        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    };
                    let remaining = file.data.len().saturating_sub(offset);
                    let count = remaining.min(c as usize);
                    if count > 0 {
                        let source = unsafe { file.data.as_ptr().add(offset) };
                        unsafe {
                            core::ptr::copy_nonoverlapping(source, b as *mut u8, count);
                        }
                    }
                    count
                }
                KIND_TMPFS => {
                    let Some(data) = tmpfs::bytes(entry.handle) else {
                        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    };
                    let remaining = data.len().saturating_sub(offset);
                    let count = remaining.min(c as usize);
                    if count > 0 {
                        let source = unsafe { data.as_ptr().add(offset) };
                        unsafe {
                            core::ptr::copy_nonoverlapping(source, b as *mut u8, count);
                        }
                    }
                    count
                }
                _ => {
                    INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                    return -1;
                }
            };
            if entry.kind == KIND_TMPFS {
                tmpfs::touch_access(entry.handle);
            }
            descriptions()[desc_index].offset = offset.saturating_add(count) as u32;
            READ_CALLS.fetch_add(1, Ordering::Relaxed);
            READ_BYTES.fetch_add(count as u32, Ordering::Relaxed);
            count as i64
        }
        SYS_CLOSE => {
            let Some((slot, fd_index, _desc_index)) = current_fd(a) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            close_fd_at(slot, fd_index);
            CLOSE_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_DUP => {
            let pid = task::current_pid();
            let Some((slot, _fd_index, desc_index)) = current_fd(a) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let Some(free) = open_files()[slot]
                .iter()
                .position(|entry| entry.pid != pid || entry.desc == 0)
            else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if !retain_description(desc_index) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            open_files()[slot][free] = OpenFd {
                pid,
                desc: (desc_index + 1) as u8,
                cloexec: false,
            };
            DUP_CALLS.fetch_add(1, Ordering::Relaxed);
            (FIRST_FILE_FD + free as u64) as i64
        }
        SYS_DUP2 => {
            let pid = task::current_pid();
            let Some((slot, _old_index, desc_index)) = current_fd(a) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if b < FIRST_FILE_FD || b >= FIRST_FILE_FD + MAX_OPEN_FILES as u64 {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let new_index = (b - FIRST_FILE_FD) as usize;
            if a == b {
                DUP2_CALLS.fetch_add(1, Ordering::Relaxed);
                return b as i64;
            }
            let target = open_files()[slot][new_index];
            if target.desc != 0 {
                close_fd_at(slot, new_index);
            } else if target.pid != 0 {
                open_files()[slot][new_index] = OpenFd::EMPTY;
            }
            // The source descriptor entry is still intact after closing the
            // target, and its description stays live even if both shared it.
            if !retain_description(desc_index) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            open_files()[slot][new_index] = OpenFd {
                pid,
                desc: (desc_index + 1) as u8,
                cloexec: false,
            };
            DUP2_CALLS.fetch_add(1, Ordering::Relaxed);
            b as i64
        }
        SYS_FCNTL => {
            let Some((slot, fd_index, desc_index)) = current_fd(a) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            match b {
                F_GETFD => {
                    let entry = open_files()[slot][fd_index];
                    FCNTL_CALLS.fetch_add(1, Ordering::Relaxed);
                    if entry.cloexec {
                        FD_CLOEXEC as i64
                    } else {
                        0
                    }
                }
                F_SETFD => {
                    if c & !FD_CLOEXEC != 0 {
                        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    }
                    open_files()[slot][fd_index].cloexec = c & FD_CLOEXEC != 0;
                    FCNTL_CALLS.fetch_add(1, Ordering::Relaxed);
                    0
                }
                F_GETFL => {
                    let flags = descriptions()[desc_index].flags as u64;
                    FCNTL_CALLS.fetch_add(1, Ordering::Relaxed);
                    (flags & (O_ACCMODE | O_APPEND | O_NONBLOCK)) as i64
                }
                F_SETFL => {
                    if c & !O_NONBLOCK != 0
                        || descriptions()[desc_index].kind == KIND_EPOLL
                    {
                        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    }
                    let entry = &mut descriptions()[desc_index];
                    entry.flags =
                        (entry.flags & !(O_NONBLOCK as u8)) | ((c as u8) & O_NONBLOCK as u8);
                    FCNTL_CALLS.fetch_add(1, Ordering::Relaxed);
                    0
                }
                F_GETPIPE_SZ => {
                    let entry = descriptions()[desc_index];
                    let pipe_index = entry.index as usize;
                    if entry.kind != KIND_PIPE
                        || pipe_index >= MAX_PIPES
                        || !pipes()[pipe_index].used
                    {
                        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    }
                    FCNTL_CALLS.fetch_add(1, Ordering::Relaxed);
                    pipes()[pipe_index].capacity as i64
                }
                F_SETPIPE_SZ => {
                    if c < PIPE_BUFFER_SIZE as u64 || c > MAX_PIPE_BUFFER_SIZE as u64 {
                        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    }
                    let requested = ((c as usize + (PIPE_BUFFER_SIZE - 1))
                        / PIPE_BUFFER_SIZE)
                        * PIPE_BUFFER_SIZE;
                    let entry = descriptions()[desc_index];
                    let pipe_index = entry.index as usize;
                    if entry.kind != KIND_PIPE || pipe_index >= MAX_PIPES {
                        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    }
                    let restore = interrupts::enabled();
                    interrupts::disable();
                    let pipe = &mut pipes()[pipe_index];
                    if !pipe.used || pipe.len as usize > requested {
                        if restore {
                            interrupts::enable();
                        }
                        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    }
                    let len = pipe.len as usize;
                    let old_capacity = pipe.capacity as usize;
                    let head = pipe.head as usize;
                    {
                        let scratch = resize_scratch();
                        let first = core::cmp::min(len, old_capacity - head);
                        if first != 0 {
                            scratch[..first]
                                .copy_from_slice(&pipe.data[head..head + first]);
                        }
                        if len > first {
                            scratch[first..len]
                                .copy_from_slice(&pipe.data[..len - first]);
                        }
                        pipe.data[..len].copy_from_slice(&scratch[..len]);
                    }
                    pipe.head = 0;
                    pipe.tail = (len % requested) as u16;
                    pipe.capacity = requested as u16;
                    PIPE_WRITE_WAIT[pipe_index].wake_all();
                    PIPE_READ_WAIT[pipe_index].wake_all();
                    POLL_WAIT.wake_all();
                    PIPE_RESIZE_CALLS.fetch_add(1, Ordering::Relaxed);
                    FCNTL_CALLS.fetch_add(1, Ordering::Relaxed);
                    if restore {
                        interrupts::enable();
                    }
                    requested as i64
                }
                _ => {
                    INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                    -1
                }
            }
        }
        SYS_SEEK => {
            let Some((_slot, _fd_index, desc_index)) = current_fd(a) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let entry = descriptions()[desc_index];
            let end = match entry.kind {
                KIND_INITRD => match ramfs::catalog().get(entry.index as usize) {
                    Some(file) => file.data.len(),
                    None => {
                        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    }
                },
                KIND_TMPFS => match tmpfs::length(entry.handle) {
                    Some(length) => length,
                    None => {
                        INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    }
                },
                _ => {
                    INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                    return -1;
                }
            };
            let base = match c {
                0 => 0i64,
                1 => entry.offset as i64,
                2 => end as i64,
                _ => {
                    INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                    return -1;
                }
            };
            let delta = b as u32 as i32 as i64;
            let Some(new_offset) = base.checked_add(delta) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let limit = if entry.kind == KIND_TMPFS {
                tmpfs::MAX_FILE_BYTES
            } else {
                end
            };
            if new_offset < 0 || new_offset > limit as i64 {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            descriptions()[desc_index].offset = new_offset as u32;
            SEEK_CALLS.fetch_add(1, Ordering::Relaxed);
            new_offset
        }
        SYS_UNLINK => {
            let Some(path) = user_path(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if !tmpfs::unlink(path) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            UNLINK_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_MKDIR => {
            let Some(path) = user_path(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if !tmpfs::create_dir(path) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            MKDIR_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_RENAME => {
            let Some((old_path, new_path)) = parse_two_paths(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if !tmpfs::rename(old_path, new_path) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            RENAME_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_RMDIR => {
            let Some(path) = user_path(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if !tmpfs::remove_dir(path) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            RMDIR_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_STAT => {
            let Some(path) = user_path(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let Some(info) = tmpfs::stat_path(path) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let mut record = [0u8; STAT_RECORD as usize];
            record[0] = info.kind;
            record[1] = info.source;
            put_le_u16(&mut record, 2, info.mode);
            put_le_u16(&mut record, 4, info.uid);
            put_le_u16(&mut record, 6, info.gid);
            put_le_u64(&mut record, 8, info.size);
            put_le_u32(&mut record, 16, info.created);
            put_le_u32(&mut record, 20, info.modified);
            put_le_u32(&mut record, 24, info.accessed);
            put_le_u32(&mut record, 28, info.open_refs);
            if !store_user_record(c, &record) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            STAT_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_CHMOD => {
            let Some(path) = user_path(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if c > 0o777 || !tmpfs::chmod(path, c as u16) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            CHMOD_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_CHOWN => {
            let Some(path) = user_path(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let uid = ((c >> 16) & 0xffff) as u16;
            let gid = (c & 0xffff) as u16;
            if !tmpfs::chown(path, uid, gid) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            CHOWN_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_UTIMENS => {
            let Some(path) = user_path(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if c > u32::MAX as u64 || !tmpfs::utimens(path, c as u32) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            UTIMENS_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_MOUNT => {
            if current_uid() != 0 {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let Some(request) = parse_mount_block(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if !tmpfs::mount_apply(
                request.op,
                request.fstype,
                request.flags,
                request.uid,
                request.gid,
                request.file_mode,
                request.dir_mode,
                request.path,
            ) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            MOUNT_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_MOUNT_GET => {
            let Some(info) = tmpfs::mount_get(a as usize) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let mut record = [0u8; MAX_MOUNT_RECORD as usize];
            record[0] = info.fstype;
            record[1] = info.flags;
            put_le_u16(&mut record, 2, info.uid);
            put_le_u16(&mut record, 4, info.gid);
            put_le_u16(&mut record, 6, info.file_mode);
            put_le_u16(&mut record, 8, info.dir_mode);
            put_le_u16(&mut record, 10, info.path_len);
            let length = info.path_len as usize;
            if length > 0 && length <= info.path.len() {
                record[16..16 + length].copy_from_slice(&info.path[..length]);
            }
            if !store_user_record(b, &record) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            MOUNT_GET_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_SNAPSHOT_SAVE => match tmpfs::snapshot_save() {
            Some(length) => {
                SNAPSHOT_SAVE_CALLS.fetch_add(1, Ordering::Relaxed);
                length as i64
            }
            None => {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                -1
            }
        },
        SYS_SNAPSHOT_RESTORE => {
            if !tmpfs::snapshot_restore() {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            SNAPSHOT_RESTORE_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_SNAPSHOT_DISCARD => {
            if !tmpfs::snapshot_discard() {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            SNAPSHOT_DISCARD_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_SPAWN_PATH => {
            let Some(path) = user_path(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if tmpfs::path_noexec(path)
                || !ramfs::lookup(path).map_or(false, |file| file.executable)
            {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let parent_pid = task::current_pid();
            match spawn_path(path, c, false, parent_pid) {
                Ok(slot) => match task::pid_of(slot) {
                    Some(pid) => {
                        NAMED_SPAWN_CALLS.fetch_add(1, Ordering::Relaxed);
                        LAST_CHILD_PID.store(pid as u32, Ordering::Relaxed);
                        pid as i64
                    }
                    None => -1,
                },
                Err(_) => -1,
            }
        }
        SYS_SPAWNV => {
            let Some((file, extras, extra_count)) = parse_spawnv(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if tmpfs::path_noexec(file.path) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let parent_pid = task::current_pid();
            match spawn_program_mode(
                file.name,
                file.path,
                file.data,
                &extras[..extra_count],
                c,
                false,
                parent_pid,
            ) {
                Ok(slot) => match task::pid_of(slot) {
                    Some(pid) => {
                        SPAWNV_CALLS.fetch_add(1, Ordering::Relaxed);
                        LAST_ARGC.store((extra_count + 1) as u32, Ordering::Relaxed);
                        LAST_CHILD_PID.store(pid as u32, Ordering::Relaxed);
                        pid as i64
                    }
                    None => -1,
                },
                Err(_) => -1,
            }
        }
        SYS_BRK => {
            BRK_CALLS.fetch_add(1, Ordering::Relaxed);
            let current = task::current_brk();
            if a == 0 {
                LAST_BRK.store(current as u32, Ordering::Relaxed);
                return current as i64;
            }
            let Some(rounded) = a
                .checked_add(paging::PAGE_SIZE - 1)
                .map(|value| value & paging::PAGE_MASK)
            else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if current < USER_HEAP_BASE
                || current > USER_HEAP_LIMIT
                || rounded < USER_HEAP_BASE
                || rounded > USER_HEAP_LIMIT
            {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            if rounded == current {
                LAST_BRK.store(current as u32, Ordering::Relaxed);
                return current as i64;
            }
            let root = task::current_cr3();
            if root == 0 {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            if rounded < current {
                // Shrink: unmap and release every page above the new break.
                let mut page = rounded;
                let mut released = 0u32;
                while page < current {
                    if let Some(physical) = paging::unmap_user_page(root, page) {
                        paging::deallocate_frame(physical);
                        released += 1;
                    }
                    page += paging::PAGE_SIZE;
                }
                task::set_current_brk(rounded);
                LAST_BRK.store(rounded as u32, Ordering::Relaxed);
                HEAP_PAGES_RELEASED.fetch_add(released, Ordering::Relaxed);
                return rounded as i64;
            }
            let mut page = current;
            let mut mapped = 0u32;
            while page < rounded {
                match unsafe { map_new_page(root, page, true, false) } {
                    Ok(_) => {
                        page += paging::PAGE_SIZE;
                        mapped += 1;
                    }
                    Err(_) => {
                        // Roll back newly mapped pages so a failed grow leaves
                        // the break and the frame allocator consistent.
                        let mut rollback = current;
                        while rollback < page {
                            if let Some(physical) =
                                paging::unmap_user_page(root, rollback)
                            {
                                paging::deallocate_frame(physical);
                            }
                            rollback += paging::PAGE_SIZE;
                        }
                        return -1;
                    }
                }
            }
            task::set_current_brk(rounded);
            LAST_BRK.store(rounded as u32, Ordering::Relaxed);
            HEAP_PAGES_MAPPED.fetch_add(mapped, Ordering::Relaxed);
            rounded as i64
        }
        SYS_STORE_FORMAT => {
            // Formatting is privileged kernel/shell policy; ring-3 callers
            // are rejected so a user task cannot wipe persistent snapshots.
            STORE_FORMAT_CALLS.fetch_add(1, Ordering::Relaxed);
            INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
            -1
        }
        SYS_STORE_SAVE => {
            STORE_SAVE_CALLS.fetch_add(1, Ordering::Relaxed);
            let Some(name) = user_name(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            match crate::store::save(name) {
                Ok(saved) => saved.length as i64,
                Err(_) => -1,
            }
        }
        SYS_STORE_LOAD => {
            STORE_LOAD_CALLS.fetch_add(1, Ordering::Relaxed);
            let Some(name) = user_name(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            match crate::store::load(name) {
                Ok(_) => 0,
                Err(_) => -1,
            }
        }
        SYS_STORE_VERIFY => {
            STORE_VERIFY_CALLS.fetch_add(1, Ordering::Relaxed);
            let Some(name) = user_name(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if !user_writable(c, 8) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            match crate::store::verify(name) {
                Ok(verified) => {
                    unsafe {
                        core::ptr::write_unaligned(c as *mut u32, verified.crc);
                        core::ptr::write_unaligned((c + 4) as *mut u32, verified.length as u32);
                    }
                    0
                }
                Err(_) => -1,
            }
        }
        SYS_STORE_DELETE => {
            STORE_DELETE_CALLS.fetch_add(1, Ordering::Relaxed);
            let Some(name) = user_name(a, b) else {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            match crate::store::delete(name) {
                Ok(_) => 0,
                Err(_) => -1,
            }
        }
        SYS_STORE_STATUS => {
            STORE_STATUS_CALLS.fetch_add(1, Ordering::Relaxed);
            if !user_writable(a, STORE_STATUS_RECORD) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let status = crate::store::status();
            let mut record = [0u8; 64];
            record[0] = if status.present { 1 } else { 0 };
            record[1] = if status.formatted { 1 } else { 0 };
            record[2] = if status.recovered { 1 } else { 0 };
            let fields: [u32; 11] = [
                status.generation,
                status.disk_sectors.min(u32::MAX as u64) as u32,
                status.slot_count as u32,
                status.used_slots as u32,
                status.bytes as u32,
                status.formats,
                status.saves,
                status.loads,
                status.verifies,
                status.deletes,
                status.corrupt,
            ];
            let mut index = 0usize;
            while index < fields.len() {
                let offset = 4 + index * 4;
                let raw = fields[index].to_le_bytes();
                record[offset..offset + 4].copy_from_slice(&raw);
                index += 1;
            }
            unsafe {
                core::ptr::copy_nonoverlapping(record.as_ptr(), a as *mut u8, record.len());
            }
            0
        }
        SYS_FORK => {
            let Some(new_cr3) = paging::clone_address_space(task::current_cr3()) else {
                return -1;
            };
            match task::fork_current(new_cr3, frame_address) {
                Some(pid) => {
                    FORK_CALLS.fetch_add(1, Ordering::Relaxed);
                    pid as i64
                }
                None => {
                    paging::destroy_address_space(new_cr3);
                    -1
                }
            }
        }
        SYS_EXEC => {
            let Some((file, extras, extra_count)) = parse_spawnv(a, b) else {
                EXEC_FAILURES.fetch_add(1, Ordering::Relaxed);
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            if tmpfs::path_noexec(file.path) {
                EXEC_FAILURES.fetch_add(1, Ordering::Relaxed);
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let Some(root) = paging::create_address_space() else {
                EXEC_FAILURES.fetch_add(1, Ordering::Relaxed);
                return -1;
            };
            let (entry, startup) =
                match load_elf(root, file.data, file.path, &extras[..extra_count]) {
                    Ok(loaded) => loaded,
                    Err(_) => {
                        paging::destroy_address_space(root);
                        EXEC_FAILURES.fetch_add(1, Ordering::Relaxed);
                        return -1;
                    }
                };
            if !task::exec_current(root, entry, startup, frame_address, file.name, c) {
                paging::destroy_address_space(root);
                EXEC_FAILURES.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            EXEC_CALLS.fetch_add(1, Ordering::Relaxed);
            0
        }
        SYS_PIPE => {
            if a & !(PIPE_CLOEXEC | PIPE_NONBLOCK) != 0 {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let result = pipe_create_impl(
                a & PIPE_CLOEXEC != 0,
                a & PIPE_NONBLOCK != 0,
                b,
            );
            if result == 0 {
                PIPE_CALLS.fetch_add(1, Ordering::Relaxed);
            }
            result
        }
        SYS_PIPE2 => {
            if a & !(PIPE2_CLOEXEC | PIPE2_NONBLOCK) != 0 {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let result = pipe_create_impl(
                a & PIPE2_CLOEXEC != 0,
                a & PIPE2_NONBLOCK != 0,
                b,
            );
            if result == 0 {
                PIPE2_CALLS.fetch_add(1, Ordering::Relaxed);
            }
            result
        }
        SYS_POLL => {
            POLL_CALLS.fetch_add(1, Ordering::Relaxed);
            if b > MAX_POLL_FDS as u64 || (b != 0 && !user_writable(a, b * 8)) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let timeout_ms = c as u32 as i32;
            poll_wait_impl(a, b as usize, timeout_ms as i64)
        }
        SYS_PPOLL => {
            PPOLL_CALLS.fetch_add(1, Ordering::Relaxed);
            if b > MAX_POLL_FDS as u64 || (b != 0 && !user_writable(a, b * 8)) {
                INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
                return -1;
            }
            let timeout_ms = c as u32 as i32;
            poll_wait_impl(a, b as usize, timeout_ms as i64)
        }
        SYS_EPOLL_CREATE1 => epoll_create_impl(a),
        SYS_EPOLL_CTL => epoll_ctl_impl(a, b, c),
        SYS_EPOLL_WAIT => {
            EPOLL_WAIT_CALLS.fetch_add(1, Ordering::Relaxed);
            epoll_wait_impl(a, b)
        }
        SYS_EPOLL_PWAIT => {
            EPOLL_PWAIT_CALLS.fetch_add(1, Ordering::Relaxed);
            epoll_wait_impl(a, b)
        }
        SYS_SELECT => {
            SELECT_CALLS.fetch_add(1, Ordering::Relaxed);
            select_impl(a, b, c)
        }
        SYS_PSELECT => {
            PSELECT_CALLS.fetch_add(1, Ordering::Relaxed);
            select_impl(a, b, c)
        }
        _ => {
            INVALID_CALLS.fetch_add(1, Ordering::Relaxed);
            -1
        }
    }
}

/// Self-test: load the embedded ELF, run it in ring 3, verify its system
/// calls, wait for exit 0 and reap its address space.
pub fn run_selftest() -> bool {
    let before = stats();
    let slot = match spawn_program("user-test") {
        Ok(slot) => slot,
        Err(error) => {
            println!("  [12/27] user mode           : FAIL ({})", error);
            return false;
        }
    };

    let joined = task::join(slot, 500);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let runs = info.map_or(0, |task| task.runs);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);

    let after = stats();
    let writes = after.write_calls.wrapping_sub(before.write_calls);
    let exits = after.exit_calls.wrapping_sub(before.exit_calls);
    let pids = after.getpid_calls.wrapping_sub(before.getpid_calls);
    let yields = after.yield_calls.wrapping_sub(before.yield_calls);
    let sleeps = after.sleep_calls.wrapping_sub(before.sleep_calls);
    let uptimes = after.uptime_calls.wrapping_sub(before.uptime_calls);
    let probes = after.probe_calls.wrapping_sub(before.probe_calls);
    let spawns = after.spawn_calls.wrapping_sub(before.spawn_calls);
    let waits = after.wait_calls.wrapping_sub(before.wait_calls);
    let args = after.arg_calls.wrapping_sub(before.arg_calls);
    let clocks = after.clock_calls.wrapping_sub(before.clock_calls);
    let clocks_ms = after.clock_ms_calls.wrapping_sub(before.clock_ms_calls);
    let wait_statuses = after
        .wait_status_calls
        .wrapping_sub(before.wait_status_calls);
    let last_wait_status = after.last_wait_status as i32;
    let slept = after.sleep_ticks_observed.wrapping_sub(before.sleep_ticks_observed);
    let invalid = after.invalid_calls.wrapping_sub(before.invalid_calls);
    let pid = after.last_pid;
    let child_status = after.last_child_status as i32;
    let last_clock = after.last_clock;
    let last_clock_ms = after.last_clock_ms;
    let opens = after.open_calls.wrapping_sub(before.open_calls);
    let reads = after.read_calls.wrapping_sub(before.read_calls);
    let closes = after.close_calls.wrapping_sub(before.close_calls);
    let named_spawns = after
        .named_spawn_calls
        .wrapping_sub(before.named_spawn_calls);
    let brks = after.brk_calls.wrapping_sub(before.brk_calls);
    let heap_pages = after
        .heap_pages_mapped
        .wrapping_sub(before.heap_pages_mapped);
    let released = after
        .heap_pages_released
        .wrapping_sub(before.heap_pages_released);

    let main_passed = joined
        && finished
        && reclaimed
        && status == 0
        && runs >= 1
        && writes >= 3
        && exits == 4
        && pids >= 2
        && yields >= 1
        && sleeps >= 1
        && uptimes >= 2
        && probes == 1
        && spawns >= 2
        && waits >= 1
        && args >= 2
        && clocks >= 1
        && last_clock > 0
        && clocks_ms >= 1
        && last_clock_ms > 0
        && child_status == 7
        && wait_statuses >= 3
        && last_wait_status == -1
        && slept >= 20
        && invalid >= 10
        && named_spawns >= 1
        && opens >= 1
        && reads >= 2
        && closes >= 1
        && brks >= 5
        && heap_pages >= 4
        && released >= 1
        && pid > 0;

    let orphan = run_orphan_selftest();
    let passed = main_passed && orphan;

    println!(
        "  [12/27] user mode           : {} (ring 3 ELF, int 0x80, exit {}, {} writes, {} syscalls, {} rejected, helper+child wait {}, wait_status {}, slept {} ticks, clock {}, named spawn {}, files {}/{}/{}, heap {} pages/{} released, orphan {})",
        if passed { "PASS" } else { "FAIL" },
        status,
        writes,
        pids + yields + sleeps + uptimes + probes + spawns + waits + args + clocks + clocks_ms + wait_statuses + opens + reads + closes + named_spawns + brks,
        invalid,
        child_status,
        if wait_statuses >= 3 && last_wait_status == -1 { "non-reaping ok" } else { "error" },
        slept,
        if last_clock > 0 && last_clock_ms > 0 { "ok" } else { "error" },
        if named_spawns >= 1 && opens >= 1 && reads >= 2 && closes >= 1 {
            "ok"
        } else {
            "error"
        },
        opens,
        reads,
        closes,
        heap_pages,
        released,
        if orphan { "reaped" } else { "not reaped" }
    );
    passed
}

/// Self-test: an orphaned user process is reparented to the kernel and its
/// zombie slot is reclaimed by the idle task without an explicit join.
fn run_orphan_selftest() -> bool {
    let before = stats();
    let parent_slot = match spawn_program_mode(
        "user-orphan-parent",
        "/bin/nano-user",
        user_elf(),
        &[],
        2,
        false,
        0,
    ) {
        Ok(slot) => slot,
        Err(_) => return false,
    };
    let joined = task::join(parent_slot, 500);
    let parent_status = task::exit_code(parent_slot);
    let parent_reaped = task::reap(parent_slot);
    let parent_stats = stats();
    let child_pid = parent_stats.last_child_pid as u64;
    let spawned = parent_stats
        .spawn_calls
        .wrapping_sub(before.spawn_calls);

    let start = interrupts::ticks();
    while task::pid_valid(child_pid) && interrupts::ticks().wrapping_sub(start) < 300 {
        task::sleep_ticks(1);
    }
    let after = stats();
    let exits = after.exit_calls.wrapping_sub(before.exit_calls);
    let gone = child_pid != 0 && !task::pid_valid(child_pid) && task::slot_for_pid(child_pid).is_none();
    joined
        && parent_status == 9
        && parent_reaped
        && spawned == 1
        && child_pid != 0
        && exits >= 2
        && gone
}

/// Self-test: a ring-3 page fault must terminate only that task with a
/// negative fault status while the kernel keeps running normally.
pub fn run_fault_selftest() -> bool {
    let before = stats();
    let faults_before = task::fault_stats();

    let slot = match spawn_program_mode(
        "user-fault",
        "/bin/nano-user",
        user_elf(),
        &[],
        0,
        true,
        0,
    ) {
        Ok(slot) => slot,
        Err(error) => {
            println!("  [15/27] user fault handling  : FAIL ({})", error);
            return false;
        }
    };

    let joined = task::join(slot, 500);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let runs = info.map_or(0, |task| task.runs);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);

    let after = stats();
    let faults = task::fault_stats();
    let probes = after.probe_calls.wrapping_sub(before.probe_calls);
    let fault_count = faults.faults.wrapping_sub(faults_before.faults);
    let in_window = faults.instruction_pointer >= USER_WINDOW_BASE
        && faults.instruction_pointer < USER_WINDOW_END;
    let user_access = faults.error & 0x04 != 0;
    let expected_address = USER_WINDOW_END;
    let address_ok = faults.address == expected_address;

    let passed = joined
        && finished
        && reclaimed
        && runs >= 1
        && probes >= 1
        && fault_count == 1
        && faults.vector == 14
        && status == -15
        && faults.status == -15
        && in_window
        && user_access
        && address_ok;

    println!(
        "  [15/27] user fault handling  : {} (ring-3 #PF vector {}, error {:#x}, ip {:#x}, addr {:#x}, status {}, {}, {}, {})",
        if passed { "PASS" } else { "FAIL" },
        faults.vector,
        faults.error,
        faults.instruction_pointer,
        faults.address,
        status,
        if user_access { "user access" } else { "unexpected error bits" },
        if address_ok { "address ok" } else { "address mismatch" },
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    passed
}

fn address_in_user_window(address: u64) -> bool {
    address >= USER_WINDOW_BASE && address < USER_WINDOW_END
}

struct ProtectionProbe {
    ok: bool,
    fault: task::FaultStats,
}

/// Spawn the main user program in a fault-probe mode, wait for it, reap its
/// address space and verify that exactly one ring-3 page fault occurred.
fn run_protection_probe(name: &'static str, mode: u64) -> ProtectionProbe {
    let before = task::fault_stats();
    let slot = match spawn_program_mode(
        name,
        "/bin/nano-user",
        user_elf(),
        &[],
        mode,
        false,
        0,
    ) {
        Ok(slot) => slot,
        Err(_) => {
            return ProtectionProbe {
                ok: false,
                fault: before,
            }
        }
    };
    let joined = task::join(slot, 500);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);
    let fault = task::fault_stats();
    let faults = fault.faults.wrapping_sub(before.faults);
    let ok = joined
        && finished
        && reclaimed
        && status == -15
        && faults == 1
        && fault.vector == 14
        && fault.status == -15;
    ProtectionProbe { ok, fault }
}

/// Self-test: user page-table permissions reject a ring-3 write to read-only
/// `.rodata`, a read from the explicit stack guard page, and (when the CPU
/// advertises NX) execution of a non-executable `.data` page.
pub fn run_protection_selftest() -> bool {
    let rodata = run_protection_probe("user-prot-rodata", 3);
    let rodata_ok = rodata.ok
        && (rodata.fault.error & 0x7) == 0x7
        && address_in_user_window(rodata.fault.instruction_pointer)
        && address_in_user_window(rodata.fault.address);

    let guard = run_protection_probe("user-prot-guard", 4);
    let guard_ok = guard.ok
        && guard.fault.address == paging::USER_GUARD_PAGE
        && (guard.fault.error & 0x4) != 0
        && address_in_user_window(guard.fault.instruction_pointer);

    let nx_supported = paging::nx_enabled();
    let nx_ok = if nx_supported {
        let nx = run_protection_probe("user-prot-nx", 5);
        nx.ok && (nx.fault.error & 0x15) == 0x15
            && address_in_user_window(nx.fault.instruction_pointer)
            && address_in_user_window(nx.fault.address)
    } else {
        true
    };

    let passed = rodata_ok && guard_ok && nx_ok;
    println!(
        "  [16/27] user protections    : {} (rodata write {}, guard page {:#x} {}, NX data {})",
        if passed { "PASS" } else { "FAIL" },
        if rodata_ok { "blocked" } else { "error" },
        paging::USER_GUARD_PAGE,
        if guard_ok { "blocked" } else { "error" },
        if !nx_supported {
            "not advertised (skipped)"
        } else if nx_ok {
            "blocked"
        } else {
            "error"
        }
    );
    passed
}

/// Self-test 17: validate the embedded initrd catalog and spawn `/bin/nano-cat`
/// by path.  The program reads `/etc/motd` through open/read/close and grows
/// its heap, exiting with status 5.
pub fn run_filesystem_selftest() -> bool {
    let catalog_ok = ramfs::validate();
    let before = stats();
    let slot = match spawn_path("/bin/nano-cat", 0, false, 0) {
        Ok(slot) => slot,
        Err(error) => {
            println!("  [17/27] initrd ramfs        : FAIL ({})", error);
            return false;
        }
    };
    let joined = task::join(slot, 500);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);

    let after = stats();
    let opens = after.open_calls.wrapping_sub(before.open_calls);
    let reads = after.read_calls.wrapping_sub(before.read_calls);
    let closes = after.close_calls.wrapping_sub(before.close_calls);
    let brks = after.brk_calls.wrapping_sub(before.brk_calls);
    let heap_pages = after
        .heap_pages_mapped
        .wrapping_sub(before.heap_pages_mapped);
    let runtime_ok = joined
        && finished
        && reclaimed
        && status == 5
        && opens >= 1
        && reads >= 2
        && closes >= 1
        && brks >= 4
        && heap_pages >= 3;
    let passed = catalog_ok && runtime_ok;

    println!(
        "  [17/27] initrd ramfs        : {} ({} files, {} executables, lookup {}, named spawn exit {}, file open/read/close {}/{}/{}, heap {} pages, {})",
        if passed { "PASS" } else { "FAIL" },
        ramfs::catalog().len(),
        ramfs::executable_count(),
        if catalog_ok { "ok" } else { "error" },
        status,
        opens,
        reads,
        closes,
        heap_pages,
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    passed
}

/// Self-test 18: validate the heap-backed tmpfs overlay kernel-side (mount
/// policy, metadata, read-only/noexec enforcement, limits, invariants and
/// snapshot/restore/discard), then spawn `/bin/nano-cat` as a ring-3 probe of
/// directories, growth to the 64 KiB cap, rename/atomic replace,
/// append/truncate/seek, open-unlinked descriptors, metadata/permission
/// checks, 64/256-byte limits and snapshots.  A root-owned fixture and a
/// temporary `/bin` ro+noexec mount are installed for the ring-3 probe and
/// cleaned up afterwards.  Then spawn `/bin/nano-helper unlinked`, which
/// unlinks an open file and exits without closing it, to prove task-exit
/// cleanup frees the unlinked inode and its data.  The overlay must be empty
/// and the default mount table restored after both probes.
pub fn run_tmpfs_selftest() -> bool {
    let kernel_ok = tmpfs::run_kernel_selftest();
    let overlay_ok = kernel_ok
        && tmpfs::validate()
        && tmpfs::count() == 0
        && tmpfs::total_bytes() == 0
        && tmpfs::unlinked_count() == 0
        && tmpfs::mount_count() == 3;
    let fixture_ok = match tmpfs::create_file("/root-owned") {
        Some(handle) => {
            tmpfs::write_at(handle, 0, b"root!") == Some(5)
                && tmpfs::chown("/root-owned", 0, 0)
                && tmpfs::chmod("/root-owned", 0o644)
                && tmpfs::stat_path("/root-owned")
                    .map_or(false, |s| s.uid == 0 && s.gid == 0 && s.mode == 0o644)
        }
        None => false,
    };
    let noexec_armed = fixture_ok
        && tmpfs::mount_apply(
            0,
            tmpfs::FSTYPE_INITRD,
            tmpfs::MNT_RDONLY | tmpfs::MNT_NOEXEC,
            0,
            0,
            0o555,
            0o755,
            "/bin",
        )
        && tmpfs::mount_count() == 3
        && tmpfs::path_noexec("/bin/nano-cat");
    let before = stats();
    let slot = match spawn_path("/bin/nano-cat", 0, false, 0) {
        Ok(slot) => slot,
        Err(error) => {
            tmpfs::mount_reset_defaults();
            println!("  [18/27] writable tmpfs     : FAIL ({})", error);
            return false;
        }
    };
    let joined = task::join(slot, 1000);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);
    tmpfs::mount_reset_defaults();
    let mounts_restored = tmpfs::mount_count() == 3
        && !tmpfs::path_noexec("/bin/nano-cat")
        && tmpfs::path_flags("/tmp") == Some(tmpfs::MNT_NOEXEC);

    let after = stats();
    let creates = after.create_calls.wrapping_sub(before.create_calls);
    let mkdirs = after.mkdir_calls.wrapping_sub(before.mkdir_calls);
    let rmdirs = after.rmdir_calls.wrapping_sub(before.rmdir_calls);
    let renames = after.rename_calls.wrapping_sub(before.rename_calls);
    let truncates = after.truncate_calls.wrapping_sub(before.truncate_calls);
    let writes = after.file_write_calls.wrapping_sub(before.file_write_calls);
    let write_bytes = after
        .file_write_bytes
        .wrapping_sub(before.file_write_bytes);
    let seeks = after.seek_calls.wrapping_sub(before.seek_calls);
    let unlinks = after.unlink_calls.wrapping_sub(before.unlink_calls);
    let stats_calls = after.stat_calls.wrapping_sub(before.stat_calls);
    let chmod_calls = after.chmod_calls.wrapping_sub(before.chmod_calls);
    let chown_calls = after.chown_calls.wrapping_sub(before.chown_calls);
    let utimens_calls = after.utimens_calls.wrapping_sub(before.utimens_calls);
    let mount_calls = after.mount_calls.wrapping_sub(before.mount_calls);
    let mount_get_calls = after.mount_get_calls.wrapping_sub(before.mount_get_calls);
    let snap_saves = after
        .snapshot_save_calls
        .wrapping_sub(before.snapshot_save_calls);
    let snap_restores = after
        .snapshot_restore_calls
        .wrapping_sub(before.snapshot_restore_calls);
    let snap_discards = after
        .snapshot_discard_calls
        .wrapping_sub(before.snapshot_discard_calls);
    let released = after
        .heap_pages_released
        .wrapping_sub(before.heap_pages_released);
    let empty = tmpfs::count() == 0
        && tmpfs::total_bytes() == 0
        && tmpfs::unlinked_count() == 0
        && !tmpfs::snapshot_stats().saved
        && tmpfs::validate();
    let runtime_ok = joined
        && finished
        && reclaimed
        && status == 5
        && creates >= 18
        && mkdirs >= 12
        && rmdirs >= 12
        && renames >= 4
        && truncates >= 1
        && writes >= 26
        && write_bytes >= 90
        && seeks >= 27
        && unlinks >= 17
        && stats_calls >= 19
        && chmod_calls >= 11
        && chown_calls == 0
        && utimens_calls >= 3
        && mount_calls == 0
        && mount_get_calls >= 5
        && snap_saves == 1
        && snap_restores == 2
        && snap_discards == 1
        && released >= 9;

    // Task-exit cleanup probe: the helper leaves an unlinked file descriptor
    // open and exits with status 8.
    let cleanup = match spawn_path_args("/bin/nano-helper", &[b"unlinked"], 0, false, 0) {
        Ok(cleanup) => Some(cleanup),
        Err(_) => None,
    };
    let cleanup_ok = match cleanup {
        Some(cleanup_slot) => {
            let cleanup_joined = task::join(cleanup_slot, 1000);
            let cleanup_info = task::info(cleanup_slot);
            let cleanup_finished = cleanup_info
                .map_or(false, |task| task.state == task::State::Finished);
            let cleanup_status = task::exit_code(cleanup_slot);
            let cleanup_reaped = task::reap(cleanup_slot);
            cleanup_joined
                && cleanup_finished
                && cleanup_reaped
                && cleanup_status == 8
                && tmpfs::count() == 0
                && tmpfs::total_bytes() == 0
                && tmpfs::unlinked_count() == 0
        }
        None => false,
    };

    let passed = overlay_ok
        && fixture_ok
        && noexec_armed
        && mounts_restored
        && empty
        && runtime_ok
        && cleanup_ok;

    println!(
        "  [18/27] writable tmpfs     : {} (create {}, mkdir {}, rmdir {}, rename {}, truncate {}, writes {}/{} B, seek {}, unlink {}, stat {}, chmod {}, chown {}, utimens {}, mount {}, mount_get {}, snapshot {}/{}/{}, heap released {} pages, overlay {}, exit cleanup {}, {})",
        if passed { "PASS" } else { "FAIL" },
        creates,
        mkdirs,
        rmdirs,
        renames,
        truncates,
        writes,
        write_bytes,
        seeks,
        unlinks,
        stats_calls,
        chmod_calls,
        chown_calls,
        utimens_calls,
        mount_calls,
        mount_get_calls,
        snap_saves,
        snap_restores,
        snap_discards,
        released,
        if empty { "empty" } else { "not empty" },
        if cleanup_ok { "freed" } else { "leaked" },
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    passed
}

/// Self-test 19: kernel-built argv/env startup stack, the ring-3 `spawnv`
/// syscall and the general user heap allocator.  `/bin/nano-cat` is spawned
/// with two extra arguments; in that mode it validates its startup vectors,
/// spawns `/bin/nano-helper` through `spawnv` with three arguments, runs the
/// allocator (first-fit, coalescing, in-place realloc, stress) and exits 6.
pub fn run_process_selftest() -> bool {
    let extra: [&[u8]; 2] = [b"procs", b"alpha"];
    let before = stats();
    let slot = match spawn_path_args("/bin/nano-cat", &extra, 0, false, 0) {
        Ok(slot) => slot,
        Err(error) => {
            println!("  [19/27] process runtime    : FAIL ({})", error);
            return false;
        }
    };
    let joined = task::join(slot, 1000);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);

    let after = stats();
    let spawnv = after.spawnv_calls.wrapping_sub(before.spawnv_calls);
    let last_argc = after.last_argc;
    let brks = after.brk_calls.wrapping_sub(before.brk_calls);
    let mapped = after
        .heap_pages_mapped
        .wrapping_sub(before.heap_pages_mapped);
    let released = after
        .heap_pages_released
        .wrapping_sub(before.heap_pages_released);
    let invalid = after.invalid_calls.wrapping_sub(before.invalid_calls);
    let passed = joined
        && finished
        && reclaimed
        && status == 6
        && spawnv == 1
        && last_argc == 4
        && brks >= 4
        && mapped >= 2
        && released >= 2
        && invalid >= 6;

    println!(
        "  [19/27] process runtime    : {} (argv/env stack, spawnv {}, last argc {}, allocator brk {}, {} pages mapped/{} released, {} rejected, {})",
        if passed { "PASS" } else { "FAIL" },
        spawnv,
        last_argc,
        brks,
        mapped,
        released,
        invalid,
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    passed
}

/// Self-test 21: shared open-file descriptions and descriptor inheritance.
/// Runs `/bin/nano-cat fds` in ring 3, which exercises `dup`/`dup2`/`fcntl`,
/// shared offsets and tmpfs retains, the eight-descriptor table limit,
/// initrd sharing, `spawnv` inheritance of shared offsets, an inherited
/// descriptor keeping an unlinked inode alive, and close-on-spawn exclusion.
pub fn run_descriptor_selftest() -> bool {
    let before = stats();
    let fds_before = descriptor_state();
    let slot = match spawn_path_args("/bin/nano-cat", &[b"fds"], 0, false, 0) {
        Ok(slot) => slot,
        Err(error) => {
            println!("  [21/27] shared descriptors  : FAIL ({})", error);
            return false;
        }
    };
    let joined = task::join(slot, 2000);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);

    let after = stats();
    let fds_after = descriptor_state();
    let dup_calls = after.dup_calls.wrapping_sub(before.dup_calls);
    let dup2_calls = after.dup2_calls.wrapping_sub(before.dup2_calls);
    let fcntl_calls = after.fcntl_calls.wrapping_sub(before.fcntl_calls);
    let inherited = after
        .inherited_fds
        .wrapping_sub(before.inherited_fds);
    let cloexec_skipped = after
        .cloexec_skipped
        .wrapping_sub(before.cloexec_skipped);
    let tmpfs_clean = crate::tmpfs::count() == 0
        && crate::tmpfs::total_bytes() == 0
        && crate::tmpfs::unlinked_count() == 0
        && crate::tmpfs::validate();
    let peak = if fds_after.peak_descriptions > fds_before.peak_descriptions {
        fds_after.peak_descriptions
    } else {
        fds_before.peak_descriptions
    };
    let passed = joined
        && finished
        && reclaimed
        && status == 9
        && dup_calls == 5
        && dup2_calls == 2
        && fcntl_calls == 16
        && inherited == 3
        && cloexec_skipped == 1
        && fds_after.active_fds == 0
        && fds_after.active_descriptions == 0
        && peak >= 8
        && tmpfs_clean;

    println!(
        "  [21/27] shared descriptors  : {} (ring-3 probe exit {}, fds 3..10, {} dup, {} dup2, {} fcntl, {} inherited, {} close-on-spawn skipped, descriptors {}/{} active, peak {} of {}, tmpfs {}, {})",
        if passed { "PASS" } else { "FAIL" },
        status,
        dup_calls,
        dup2_calls,
        fcntl_calls,
        inherited,
        cloexec_skipped,
        fds_after.active_fds,
        fds_after.active_descriptions,
        peak,
        MAX_DESCRIPTIONS,
        if tmpfs_clean { "empty" } else { "not empty" },
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    passed
}

/// Self-test 22: `fork` deep-copies the user address space and shares open
/// file descriptions (including close-on-exec flags), while `exec` replaces
/// the address space and startup frame, preserves PID/parent, closes
/// close-on-exec descriptors, keeps the rest, and a failed `exec` leaves the
/// caller and its descriptors intact.
pub fn run_fork_exec_selftest() -> bool {
    let before = stats();
    let slot = match spawn_path_args("/bin/nano-cat", &[b"forkexec"], 0, false, 0) {
        Ok(slot) => slot,
        Err(error) => {
            println!("  [22/27] fork and exec        : FAIL ({})", error);
            return false;
        }
    };
    let joined = task::join(slot, 3000);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);

    let after = stats();
    let fds_after = descriptor_state();
    let fork_calls = after.fork_calls.wrapping_sub(before.fork_calls);
    let exec_calls = after.exec_calls.wrapping_sub(before.exec_calls);
    let exec_failures = after.exec_failures.wrapping_sub(before.exec_failures);
    let forked_fds = after.forked_fds.wrapping_sub(before.forked_fds);
    let cloexec_closed = after
        .cloexec_closed
        .wrapping_sub(before.cloexec_closed);
    let tmpfs_clean = crate::tmpfs::count() == 0
        && crate::tmpfs::total_bytes() == 0
        && crate::tmpfs::unlinked_count() == 0
        && crate::tmpfs::validate();
    let passed = joined
        && finished
        && reclaimed
        && status == 10
        && fork_calls == 3
        && exec_calls == 1
        && exec_failures == 2
        && forked_fds == 3
        && cloexec_closed == 1
        && fds_after.active_fds == 0
        && fds_after.active_descriptions == 0
        && tmpfs_clean;

    println!(
        "  [22/27] fork and exec        : {} (ring-3 probe exit {}, {} fork, {} exec, {} failed exec rolled back, {} fds inherited by fork, {} cloexec closed on exec, descriptors {}/{} active, tmpfs {}, {})",
        if passed { "PASS" } else { "FAIL" },
        status,
        fork_calls,
        exec_calls,
        exec_failures,
        forked_fds,
        cloexec_closed,
        fds_after.active_fds,
        fds_after.active_descriptions,
        if tmpfs_clean { "empty" } else { "not empty" },
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    passed
}

/// Self-test 23: anonymous pipes with blocking/nonblocking semantics.  Runs
/// `/bin/nano-cat pipes` in ring 3, which exercises the bounded 1024-byte
/// shared ring, EOF after the last writer closes, broken-pipe failures after
/// the last reader closes, `O_NONBLOCK` creation and `fcntl` `F_SETFL`,
/// descriptor inheritance across `fork`/`spawn`, `PIPE_CLOEXEC` exclusion and
/// wait-queue wake-ups for blocked readers and writers.
pub fn run_pipe_selftest() -> bool {
    let before = stats();
    let fds_before = descriptor_state();
    let slot = match spawn_path_args("/bin/nano-cat", &[b"pipes"], 0, false, 0) {
        Ok(slot) => slot,
        Err(error) => {
            println!("  [23/27] anonymous pipes    : FAIL ({})", error);
            return false;
        }
    };
    let joined = task::join(slot, 3000);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);

    let after = stats();
    let fds_after = descriptor_state();
    let pipe_calls = after.pipe_calls.wrapping_sub(before.pipe_calls);
    let pipe_read_calls = after.pipe_read_calls.wrapping_sub(before.pipe_read_calls);
    let pipe_write_calls = after.pipe_write_calls.wrapping_sub(before.pipe_write_calls);
    let pipe_read_bytes = after.pipe_read_bytes.wrapping_sub(before.pipe_read_bytes);
    let pipe_write_bytes = after.pipe_write_bytes.wrapping_sub(before.pipe_write_bytes);
    let blocked_reads = after
        .pipe_blocked_reads
        .wrapping_sub(before.pipe_blocked_reads);
    let blocked_writes = after
        .pipe_blocked_writes
        .wrapping_sub(before.pipe_blocked_writes);
    let eof_reads = after.pipe_eof_reads.wrapping_sub(before.pipe_eof_reads);
    let broken_writes = after
        .pipe_broken_writes
        .wrapping_sub(before.pipe_broken_writes);
    let would_block = after.pipe_would_block.wrapping_sub(before.pipe_would_block);
    let tmpfs_clean = crate::tmpfs::count() == 0
        && crate::tmpfs::total_bytes() == 0
        && crate::tmpfs::unlinked_count() == 0
        && crate::tmpfs::validate();
    let peak = if fds_after.peak_descriptions > fds_before.peak_descriptions {
        fds_after.peak_descriptions
    } else {
        fds_before.peak_descriptions
    };
    let passed = joined
        && finished
        && reclaimed
        && status == 11
        && pipe_calls == 11
        && pipe_read_calls == 16
        && pipe_write_calls == 17
        && pipe_read_bytes == 3775
        && pipe_write_bytes == 5823
        && blocked_reads >= 1
        && blocked_writes >= 1
        && eof_reads == 3
        && broken_writes == 2
        && would_block == 2
        && active_pipe_count() == 0
        && fds_after.active_fds == 0
        && fds_after.active_descriptions == 0
        && peak >= 8
        && tmpfs_clean;

    println!(
        "  [23/27] anonymous pipes    : {} (ring-3 probe exit {}, {} pipe, {} read/{} write calls, {} B read/{} B written, {} blocked reads, {} blocked writes, {} EOF reads, {} broken writes, {} would-block, pipes 0/{} active, descriptors {}/{} active, peak {} of {}, tmpfs {}, {})",
        if passed { "PASS" } else { "FAIL" },
        status,
        pipe_calls,
        pipe_read_calls,
        pipe_write_calls,
        pipe_read_bytes,
        pipe_write_bytes,
        blocked_reads,
        blocked_writes,
        eof_reads,
        broken_writes,
        would_block,
        MAX_PIPES,
        fds_after.active_fds,
        fds_after.active_descriptions,
        peak,
        MAX_DESCRIPTIONS,
        if tmpfs_clean { "empty" } else { "not empty" },
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    passed
}

/// Self-test 24: descriptor readiness multiplexing with `SYS_POLL`.  Runs
/// `/bin/nano-cat poll` in ring 3, which exercises immediate pipe read/write
/// readiness and full-ring transitions, blocking waits woken by forked writers
/// and readers, timeouts, EOF/HUP and broken-pipe ERR reporting, mixed
/// pipe/file arrays with negative and invalid descriptors, and cleanup.
pub fn run_poll_selftest() -> bool {
    let before = stats();
    let fds_before = descriptor_state();
    let slot = match spawn_path_args("/bin/nano-cat", &[b"poll"], 0, false, 0) {
        Ok(slot) => slot,
        Err(error) => {
            println!("  [24/27] poll readiness      : FAIL ({})", error);
            return false;
        }
    };
    let joined = task::join(slot, 3000);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);

    let after = stats();
    let fds_after = descriptor_state();
    let poll_calls = after.poll_calls.wrapping_sub(before.poll_calls);
    let poll_blocked = after.poll_blocked.wrapping_sub(before.poll_blocked);
    let poll_timeouts = after.poll_timeouts.wrapping_sub(before.poll_timeouts);
    let poll_ready_fds = after.poll_ready_fds.wrapping_sub(before.poll_ready_fds);
    let poll_nval = after.poll_nval.wrapping_sub(before.poll_nval);
    let tmpfs_clean = crate::tmpfs::count() == 0
        && crate::tmpfs::total_bytes() == 0
        && crate::tmpfs::unlinked_count() == 0
        && crate::tmpfs::validate();
    let peak = if fds_after.peak_descriptions > fds_before.peak_descriptions {
        fds_after.peak_descriptions
    } else {
        fds_before.peak_descriptions
    };
    let passed = joined
        && finished
        && reclaimed
        && status == 12
        && poll_calls == 15
        && poll_blocked >= 3
        && poll_timeouts == 1
        && poll_ready_fds == 14
        && poll_nval == 2
        && active_pipe_count() == 0
        && fds_after.active_fds == 0
        && fds_after.active_descriptions == 0
        && peak >= 8
        && tmpfs_clean;

    println!(
        "  [24/27] poll readiness      : {} (ring-3 probe exit {}, {} poll, {} blocked, {} timeout, {} ready fds, {} nval, pipes 0/{} active, descriptors {}/{} active, peak {} of {}, tmpfs {}, {})",
        if passed { "PASS" } else { "FAIL" },
        status,
        poll_calls,
        poll_blocked,
        poll_timeouts,
        poll_ready_fds,
        poll_nval,
        MAX_PIPES,
        fds_after.active_fds,
        fds_after.active_descriptions,
        peak,
        MAX_DESCRIPTIONS,
        if tmpfs_clean { "empty" } else { "not empty" },
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    passed
}

/// Self-test 25: Linux-style epoll readiness objects over the file/pipe model.
/// Runs `/bin/nano-cat epoll` in ring 3, exercising `SYS_EPOLL_CREATE1`
/// flags/CLOEXEC, `SYS_EPOLL_CTL` ADD/MOD/DEL validation and opaque cookies,
/// registration order and `maxevents`, pipe readiness transitions, blocked
/// waits woken by a forked writer, retained targets after closing the original
/// fd, EOF/HUP and broken-pipe ERR reporting, timeouts, regular files, epoll
/// nesting rejection and full cleanup.
pub fn run_epoll_selftest() -> bool {
    let before = stats();
    let fds_before = descriptor_state();
    let slot = match spawn_path_args("/bin/nano-cat", &[b"epoll"], 0, false, 0) {
        Ok(slot) => slot,
        Err(error) => {
            println!("  [25/27] epoll readiness     : FAIL ({})", error);
            return false;
        }
    };
    let joined = task::join(slot, 3000);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);

    let after = stats();
    let fds_after = descriptor_state();
    let create_calls = after
        .epoll_create_calls
        .wrapping_sub(before.epoll_create_calls);
    let ctl_successes = after
        .epoll_ctl_successes
        .wrapping_sub(before.epoll_ctl_successes);
    let ready_events = after
        .epoll_ready_events
        .wrapping_sub(before.epoll_ready_events);
    let epoll_blocked = after.epoll_blocked.wrapping_sub(before.epoll_blocked);
    let epoll_timeouts = after.epoll_timeouts.wrapping_sub(before.epoll_timeouts);
    let tmpfs_clean = crate::tmpfs::count() == 0
        && crate::tmpfs::total_bytes() == 0
        && crate::tmpfs::unlinked_count() == 0
        && crate::tmpfs::validate();
    let peak = if fds_after.peak_descriptions > fds_before.peak_descriptions {
        fds_after.peak_descriptions
    } else {
        fds_before.peak_descriptions
    };
    let passed = joined
        && finished
        && reclaimed
        && status == 13
        && create_calls == 2
        && ctl_successes == 19
        && ready_events == 19
        && epoll_blocked == 2
        && epoll_timeouts == 1
        && active_epoll_count() == 0
        && active_epoll_entries() == 0
        && active_pipe_count() == 0
        && fds_after.active_fds == 0
        && fds_after.active_descriptions == 0
        && peak >= 8
        && tmpfs_clean;

    println!(
        "  [25/27] epoll readiness     : {} (ring-3 probe exit {}, {} create1, {} ctl, {} events, {} blocked, {} timeout, epolls {}/{} active, interests {}/{} active, pipes 0/{} active, descriptors {}/{} active, peak {} of {}, tmpfs {}, {})",
        if passed { "PASS" } else { "FAIL" },
        status,
        create_calls,
        ctl_successes,
        ready_events,
        epoll_blocked,
        epoll_timeouts,
        active_epoll_count(),
        MAX_EPOLLS,
        active_epoll_entries(),
        MAX_EPOLL_INTERESTS,
        MAX_PIPES,
        fds_after.active_fds,
        fds_after.active_descriptions,
        peak,
        MAX_DESCRIPTIONS,
        if tmpfs_clean { "empty" } else { "not empty" },
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    passed
}

/// Self-test 26: `SYS_SELECT` bitmap multiplexing and epoll edge/one-shot
/// modes.  Runs `/bin/nano-cat select` in ring 3, exercising the 24-byte
/// three-bitmap select ABI (nfds masking, validation, read/write/except
/// readiness, EOF/HUP and broken-pipe ERR across sets, timeouts, blocked waits
/// woken by a forked writer, mixed files) plus `EPOLLET` edge transitions and
/// `EPOLLONESHOT` delivery/re-arming through `EPOLL_CTL_MOD`.
pub fn run_select_selftest() -> bool {
    let before = stats();
    let fds_before = descriptor_state();
    let slot = match spawn_path_args("/bin/nano-cat", &[b"select"], 0, false, 0) {
        Ok(slot) => slot,
        Err(error) => {
            println!("  [26/27] select & epoll modes : FAIL ({})", error);
            return false;
        }
    };
    let joined = task::join(slot, 3000);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);

    let after = stats();
    let fds_after = descriptor_state();
    let select_calls = after.select_calls.wrapping_sub(before.select_calls);
    let select_blocked = after.select_blocked.wrapping_sub(before.select_blocked);
    let select_timeouts = after.select_timeouts.wrapping_sub(before.select_timeouts);
    let select_ready_fds = after.select_ready_fds.wrapping_sub(before.select_ready_fds);
    let epoll_create_calls = after
        .epoll_create_calls
        .wrapping_sub(before.epoll_create_calls);
    let epoll_ctl_successes = after
        .epoll_ctl_successes
        .wrapping_sub(before.epoll_ctl_successes);
    let epoll_ready_events = after
        .epoll_ready_events
        .wrapping_sub(before.epoll_ready_events);
    let epoll_blocked = after.epoll_blocked.wrapping_sub(before.epoll_blocked);
    let epoll_timeouts = after.epoll_timeouts.wrapping_sub(before.epoll_timeouts);
    let tmpfs_clean = crate::tmpfs::count() == 0
        && crate::tmpfs::total_bytes() == 0
        && crate::tmpfs::unlinked_count() == 0
        && crate::tmpfs::validate();
    let peak = if fds_after.peak_descriptions > fds_before.peak_descriptions {
        fds_after.peak_descriptions
    } else {
        fds_before.peak_descriptions
    };
    let passed = joined
        && finished
        && reclaimed
        && status == 14
        && select_calls == 19
        && select_blocked == 2
        && select_timeouts == 1
        && select_ready_fds == 17
        && epoll_create_calls == 1
        && epoll_ctl_successes == 4
        && epoll_ready_events == 6
        && epoll_blocked == 0
        && epoll_timeouts == 0
        && active_epoll_count() == 0
        && active_epoll_entries() == 0
        && active_pipe_count() == 0
        && fds_after.active_fds == 0
        && fds_after.active_descriptions == 0
        && peak >= 8
        && tmpfs_clean;

    println!(
        "  [26/27] select & epoll modes : {} (ring-3 probe exit {}, {} select, {} blocked, {} timeout, {} ready bits, {} create1, {} ctl, {} epoll events, epolls {}/{} active, interests {}/{} active, pipes 0/{} active, descriptors {}/{} active, peak {} of {}, tmpfs {}, {})",
        if passed { "PASS" } else { "FAIL" },
        status,
        select_calls,
        select_blocked,
        select_timeouts,
        select_ready_fds,
        epoll_create_calls,
        epoll_ctl_successes,
        epoll_ready_events,
        active_epoll_count(),
        MAX_EPOLLS,
        active_epoll_entries(),
        MAX_EPOLL_INTERESTS,
        MAX_PIPES,
        fds_after.active_fds,
        fds_after.active_descriptions,
        peak,
        MAX_DESCRIPTIONS,
        if tmpfs_clean { "empty" } else { "not empty" },
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    passed
}

/// Self-test 27: Phase 24 I/O expansion.  Runs `/bin/nano-cat io` in ring 3,
/// covering Linux-flag `SYS_PIPE2`, blocking full-buffer writes across ring
/// wraps with a forked reader, nonblocking partial writes, `O_NONBLOCK` open
/// flags, per-pipe 1024..4096-byte ring resizing preserving wrapped content,
/// `POLLRDHUP`/`EPOLLRDHUP` EOF readiness, the shared 128-node epoll interest
/// pool (32 interests per instance), and distinct `pselect`/`ppoll`/
/// `epoll_pwait` entry points.
pub fn run_io_selftest() -> bool {
    let before = stats();
    let fds_before = descriptor_state();
    let slot = match spawn_path_args("/bin/nano-cat", &[b"io"], 0, false, 0) {
        Ok(slot) => slot,
        Err(error) => {
            println!("  [27/27] pipes, pselect aliases: FAIL ({})", error);
            return false;
        }
    };
    let joined = task::join(slot, 3000);
    let info = task::info(slot);
    let finished = info.map_or(false, |task| task.state == task::State::Finished);
    let status = task::exit_code(slot);
    let reclaimed = task::reap(slot);

    let after = stats();
    let fds_after = descriptor_state();
    let pipe_calls = after.pipe_calls.wrapping_sub(before.pipe_calls);
    let pipe2_calls = after.pipe2_calls.wrapping_sub(before.pipe2_calls);
    let pipe_resize_calls = after
        .pipe_resize_calls
        .wrapping_sub(before.pipe_resize_calls);
    let pipe_read_calls = after
        .pipe_read_calls
        .wrapping_sub(before.pipe_read_calls);
    let pipe_write_calls = after
        .pipe_write_calls
        .wrapping_sub(before.pipe_write_calls);
    let pipe_read_bytes = after
        .pipe_read_bytes
        .wrapping_sub(before.pipe_read_bytes);
    let pipe_write_bytes = after
        .pipe_write_bytes
        .wrapping_sub(before.pipe_write_bytes);
    let pipe_blocked_writes = after
        .pipe_blocked_writes
        .wrapping_sub(before.pipe_blocked_writes);
    let pipe_would_block = after
        .pipe_would_block
        .wrapping_sub(before.pipe_would_block);
    let poll_calls = after.poll_calls.wrapping_sub(before.poll_calls);
    let ppoll_calls = after.ppoll_calls.wrapping_sub(before.ppoll_calls);
    let poll_blocked = after.poll_blocked.wrapping_sub(before.poll_blocked);
    let poll_timeouts = after.poll_timeouts.wrapping_sub(before.poll_timeouts);
    let poll_ready_fds = after
        .poll_ready_fds
        .wrapping_sub(before.poll_ready_fds);
    let select_calls = after.select_calls.wrapping_sub(before.select_calls);
    let pselect_calls = after.pselect_calls.wrapping_sub(before.pselect_calls);
    let select_blocked = after.select_blocked.wrapping_sub(before.select_blocked);
    let select_timeouts = after
        .select_timeouts
        .wrapping_sub(before.select_timeouts);
    let select_ready_fds = after
        .select_ready_fds
        .wrapping_sub(before.select_ready_fds);
    let epoll_create_calls = after
        .epoll_create_calls
        .wrapping_sub(before.epoll_create_calls);
    let epoll_ctl_successes = after
        .epoll_ctl_successes
        .wrapping_sub(before.epoll_ctl_successes);
    let epoll_ready_events = after
        .epoll_ready_events
        .wrapping_sub(before.epoll_ready_events);
    let epoll_wait_calls = after
        .epoll_wait_calls
        .wrapping_sub(before.epoll_wait_calls);
    let epoll_pwait_calls = after
        .epoll_pwait_calls
        .wrapping_sub(before.epoll_pwait_calls);
    let epoll_blocked = after.epoll_blocked.wrapping_sub(before.epoll_blocked);
    let epoll_timeouts = after.epoll_timeouts.wrapping_sub(before.epoll_timeouts);
    let tmpfs_clean = crate::tmpfs::count() == 0
        && crate::tmpfs::total_bytes() == 0
        && crate::tmpfs::unlinked_count() == 0
        && crate::tmpfs::validate();
    let peak = if fds_after.peak_descriptions > fds_before.peak_descriptions {
        fds_after.peak_descriptions
    } else {
        fds_before.peak_descriptions
    };
    let passed = joined
        && finished
        && reclaimed
        && status == 15
        && pipe_calls == 3
        && pipe2_calls == 2
        && pipe_resize_calls == 3
        && pipe_read_calls == 10
        && pipe_write_calls == 11
        && pipe_read_bytes == 7354
        && pipe_write_bytes == 7354
        && pipe_blocked_writes == 2
        && pipe_would_block == 1
        && poll_calls == 0
        && ppoll_calls == 5
        && poll_blocked == 1
        && poll_timeouts == 1
        && poll_ready_fds == 4
        && select_calls == 0
        && pselect_calls == 3
        && select_blocked == 1
        && select_timeouts == 1
        && select_ready_fds == 2
        && epoll_create_calls == 6
        && epoll_ctl_successes == 132
        && epoll_ready_events == 19
        && epoll_wait_calls == 2
        && epoll_pwait_calls == 4
        && epoll_blocked == 1
        && epoll_timeouts == 1
        && active_epoll_count() == 0
        && active_epoll_entries() == 0
        && active_pipe_count() == 0
        && fds_after.active_fds == 0
        && fds_after.active_descriptions == 0
        && peak >= 38
        && tmpfs_clean;

    println!(
        "  [27/27] pipes, pselect aliases: {} (ring-3 probe exit {}, {} pipe, {} pipe2, {} resize, {} read ({} B)/{} write ({} B), {} blocked writes, {} would-block, {} ppoll, {} poll timeout, {} pselect, {} select timeout, {} create1, {} ctl, {} epoll events, {} wait/{} pwait, {} epoll timeout, epolls {}/{} active, interests {}/{} active, pipes 0/{} active, descriptors {}/{} active, peak {} of {}, tmpfs {}, {})",
        if passed { "PASS" } else { "FAIL" },
        status,
        pipe_calls,
        pipe2_calls,
        pipe_resize_calls,
        pipe_read_calls,
        pipe_read_bytes,
        pipe_write_calls,
        pipe_write_bytes,
        pipe_blocked_writes,
        pipe_would_block,
        ppoll_calls,
        poll_timeouts,
        pselect_calls,
        select_timeouts,
        epoll_create_calls,
        epoll_ctl_successes,
        epoll_ready_events,
        epoll_wait_calls,
        epoll_pwait_calls,
        epoll_timeouts,
        active_epoll_count(),
        MAX_EPOLLS,
        active_epoll_entries(),
        MAX_EPOLL_INTERESTS,
        MAX_PIPES,
        fds_after.active_fds,
        fds_after.active_descriptions,
        peak,
        MAX_DESCRIPTIONS,
        if tmpfs_clean { "empty" } else { "not empty" },
        if reclaimed { "reaped" } else { "not reclaimed" }
    );
    passed
}

fn store_selftest_file_is(path: &str, expected: &[u8]) -> bool {
    crate::tmpfs::find_file(path)
        .and_then(crate::tmpfs::bytes)
        .map_or(false, |data| data == expected)
}

/// Self-test 20: CRC32 vector, persistent named snapshots on the ATA primary
/// master, payload corruption detection, backup superblock recovery and the
/// ring-3 store syscalls (34-39).  With no disk the kernel operations are
/// skipped but the ring-3 no-disk rejection path and CRC vector still run.
pub fn run_store_selftest() -> bool {
    let crc_vector = crate::crc32::crc32(b"123456789");
    let crc_ok = crc_vector == 0xCBF4_3926;
    let disk_present = crate::ata::present();
    let disk_sectors = crate::ata::info().map_or(0, |info| info.sectors);
    let mut kernel_ok = true;
    let mut snapshot_a = 0usize;
    let mut snapshot_b = 0usize;
    let mut corrupt_rejected = false;

    if disk_present {
        let _ = crate::store::delete("selftest-a");
        let _ = crate::store::delete("selftest-b");
        let _ = crate::tmpfs::unlink("/store-a");
        let _ = crate::tmpfs::unlink("/store-b");
        let initial = crate::store::status();
        let formatted_ok = if initial.formatted {
            true
        } else {
            crate::store::format().is_ok()
        };
        let setup_ok = formatted_ok
            && crate::tmpfs::count() == 0
            && crate::tmpfs::total_bytes() == 0
            && crate::tmpfs::validate();

        let a_handle = crate::tmpfs::create_file("/store-a");
        let a_written = a_handle.map_or(false, |handle| {
            crate::tmpfs::write_at(handle, 0, b"alpha-v1") == Some(8)
        });
        let save_a = crate::store::save("selftest-a").ok();
        let a_updated = a_handle.map_or(false, |handle| {
            crate::tmpfs::write_at(handle, 0, b"alpha-v2") == Some(8)
        });
        let b_handle = crate::tmpfs::create_file("/store-b");
        let b_written = b_handle.map_or(false, |handle| {
            crate::tmpfs::write_at(handle, 0, b"beta") == Some(4)
        });
        let save_b = crate::store::save("selftest-b").ok();
        let b_removed = crate::tmpfs::unlink("/store-b");
        let a_final = a_handle.map_or(false, |handle| {
            crate::tmpfs::write_at(handle, 0, b"alpha-v3") == Some(8)
        });

        let verify_a = crate::store::verify("selftest-a").ok();
        let verify_b = crate::store::verify("selftest-b").ok();
        let verify_ok = verify_a.map_or(false, |verified| {
            save_a.map_or(false, |saved| {
                verified.length == saved.length
                    && verified.crc == saved.crc
                    && verified.length > 16
            })
        }) && verify_b.map_or(false, |verified| {
            save_b.map_or(false, |saved| {
                verified.length == saved.length
                    && verified.crc == saved.crc
                    && verified.length > 16
            })
        }) && verify_a.zip(verify_b).map_or(false, |(a, b)| a.crc != b.crc);
        snapshot_a = verify_a.map_or(0, |verified| verified.length);
        snapshot_b = verify_b.map_or(0, |verified| verified.length);

        let load_a = crate::store::load("selftest-a").is_ok()
            && store_selftest_file_is("/store-a", b"alpha-v1")
            && crate::tmpfs::stat_path("/store-b").is_none();
        let load_b = crate::store::load("selftest-b").is_ok()
            && store_selftest_file_is("/store-a", b"alpha-v2")
            && store_selftest_file_is("/store-b", b"beta");

        // Corrupt one payload byte of selftest-a on disk.  Verify/load must
        // detect the CRC mismatch without disturbing the live tmpfs tree.
        let corrupted = match crate::store::slot_data_sector("selftest-a") {
            Some(sector) => {
                let mut raw = [0u8; 512];
                crate::ata::read_sector(sector, &mut raw)
                    && {
                        raw[0] ^= 0xFF;
                        crate::ata::write_sector(sector, &raw)
                    }
                    && crate::ata::flush()
            }
            None => false,
        };
        if corrupted {
            let verify_bad = matches!(
                crate::store::verify("selftest-a"),
                Err(crate::store::StoreError::Corrupt)
            );
            let load_bad = matches!(
                crate::store::load("selftest-a"),
                Err(crate::store::StoreError::Corrupt)
            );
            corrupt_rejected = verify_bad
                && load_bad
                && store_selftest_file_is("/store-a", b"alpha-v2")
                && store_selftest_file_is("/store-b", b"beta")
                && crate::store::verify("selftest-b").is_ok();
        }
        let delete_a = crate::store::delete("selftest-a").is_ok();
        let delete_b = crate::store::delete("selftest-b").is_ok();
        let deleted_gone = matches!(
            crate::store::verify("selftest-a"),
            Err(crate::store::StoreError::NotFound)
        ) && matches!(
            crate::store::verify("selftest-b"),
            Err(crate::store::StoreError::NotFound)
        );

        // Corrupt the primary superblock and prove reload recovers the store
        // state from the backup at LBA 1 and repairs LBA 0.
        let before_bad_primary = crate::store::status();
        let zero = [0u8; 512];
        let primary_corrupted = crate::ata::write_sector(
            crate::store::absolute(crate::store::PRIMARY_SUPERBLOCK_LBA),
            &zero,
        ) && crate::ata::flush();
        let reloaded = primary_corrupted && crate::store::reload();
        let after_reload = crate::store::status();
        let backup_recovered = reloaded
            && after_reload.formatted
            && after_reload.recovered
            && after_reload.generation == before_bad_primary.generation
            && after_reload.used_slots == before_bad_primary.used_slots
            && after_reload.recoveries >= before_bad_primary.recoveries + 1;

        let cleanup_ok = crate::tmpfs::unlink("/store-a")
            && crate::tmpfs::unlink("/store-b")
            && crate::tmpfs::count() == 0
            && crate::tmpfs::total_bytes() == 0
            && crate::tmpfs::unlinked_count() == 0
            && crate::tmpfs::validate();

        let disk_ops_ok = setup_ok
            && a_written
            && save_a.is_some()
            && a_updated
            && b_written
            && save_b.is_some()
            && b_removed
            && a_final
            && verify_ok
            && load_a
            && load_b
            && corrupt_rejected
            && delete_a
            && delete_b
            && deleted_gone
            && backup_recovered
            && cleanup_ok;
        kernel_ok = disk_ops_ok;
    }

    // Ring-3 probe: /bin/nano-cat in `store` mode exercises syscalls 34-39.
    let before_calls = stats();
    let probe = spawn_path_args("/bin/nano-cat", &[b"store"], 0, false, 0);
    let (probe_status, probe_reaped) = match probe {
        Ok(slot) => {
            let joined = task::join(slot, 2000);
            let info = task::info(slot);
            let finished = info.map_or(false, |task| task.state == task::State::Finished);
            let status = task::exit_code(slot);
            let reaped = task::reap(slot);
            (if joined && finished { status } else { -1 }, reaped)
        }
        Err(_) => (-1, false),
    };
    let after_calls = stats();
    let save_calls = after_calls
        .store_save_calls
        .wrapping_sub(before_calls.store_save_calls);
    let load_calls = after_calls
        .store_load_calls
        .wrapping_sub(before_calls.store_load_calls);
    let verify_calls = after_calls
        .store_verify_calls
        .wrapping_sub(before_calls.store_verify_calls);
    let delete_calls = after_calls
        .store_delete_calls
        .wrapping_sub(before_calls.store_delete_calls);
    let status_calls = after_calls
        .store_status_calls
        .wrapping_sub(before_calls.store_status_calls);
    let format_calls = after_calls
        .store_format_calls
        .wrapping_sub(before_calls.store_format_calls);
    let probe_ok = probe_status == 7
        && probe_reaped
        && status_calls >= 1
        && format_calls == 1;
    let ring3_ok = if disk_present {
        probe_ok
            && save_calls == 6
            && load_calls == 4
            && verify_calls == 5
            && delete_calls == 4
    } else {
        probe_ok
    };
    let overlay_clean = crate::tmpfs::count() == 0
        && crate::tmpfs::total_bytes() == 0
        && crate::tmpfs::unlinked_count() == 0
        && crate::tmpfs::validate();
    let passed = crc_ok && kernel_ok && ring3_ok && overlay_clean;

    if disk_present {
        let store_stats = crate::store::status();
        println!(
            "  [20/27] persistent store     : {} (CRC32 {:#010x}, ATA {} sectors, slots {}, snapshots {}/{} B, verify ok, restore a/b ok, corrupt payload rejected, backup recovered, ring-3 probe exit {}, save {} load {} verify {} delete {} status {}, format denied, store {} save/{} load, tmpfs {})",
            if passed { "PASS" } else { "FAIL" },
            crc_vector,
            disk_sectors,
            store_stats.slot_count,
            snapshot_a,
            snapshot_b,
            probe_status,
            save_calls,
            load_calls,
            verify_calls,
            delete_calls,
            status_calls,
            store_stats.saves,
            store_stats.loads,
            if overlay_clean { "empty" } else { "not empty" }
        );
    } else {
        println!(
            "  [20/27] persistent store     : {} (CRC32 {:#010x}, no ATA disk: kernel ops skipped, ring-3 probe exit {}, save {} load {} verify {} delete {} status {}, format denied, tmpfs {})",
            if passed { "PASS" } else { "FAIL" },
            crc_vector,
            probe_status,
            save_calls,
            load_calls,
            verify_calls,
            delete_calls,
            status_calls,
            if overlay_clean { "empty" } else { "not empty" }
        );
    }
    passed
}
