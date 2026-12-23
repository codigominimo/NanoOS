//! Writable heap-backed RAM filesystem (tmpfs) layered above the read-only
//! initrd.
//!
//! The initrd catalog in [`crate::ramfs`] is immutable and compiled into the
//! kernel.  This module adds a writable overlay whose directory nodes and file
//! data live on the kernel heap instead of a fixed static table.  The overlay
//! supports an arbitrary number of heap-allocated directories and files until
//! the kernel heap is exhausted, nested absolute paths up to [`MAX_PATH`]
//! bytes, components up to [`MAX_NAME`] bytes, file growth up to
//! [`MAX_FILE_BYTES`], removal of empty directories, `rename` (including
//! atomic replacement of an existing file), POSIX-style open-unlinked files,
//! per-node metadata (mode, owner, group and timestamps), a mount policy table
//! with longest-prefix matching, directory invariants and an in-memory
//! snapshot/restore path.
//!
//! Paths are canonical, case-sensitive absolute strings starting with `/`;
//! empty components, `.` and `..`, trailing slashes and NUL bytes are rejected.
//! The root directory is implicit.  Directories that exist only because the
//! read-only initrd has entries below them (`/bin`, `/etc`) are materialised as
//! "lower" directory nodes on demand and automatically pruned again when their
//! last tmpfs child disappears.  A tmpfs entry can never shadow or replace an
//! initrd entry (or an initrd directory), and `SYS_SPAWN_PATH` continues to
//! resolve executables from the read-only initrd only.
//!
//! Mount policy:
//!
//! * `/`         overlay, rw, exec, owner 1000:1000, new file 0644 / dir 0755
//! * `/tmp`      tmpfs, rw, noexec, owner 1000:1000, new file 0666 / dir 0777
//! * `/bin`      initrd, read-only, exec, owner 0:0, file 0555 / dir 0755
//!
//! Entries are matched by longest path prefix at component boundaries.  Root
//! (uid 0) bypasses permission checks; ring-3 tasks run as uid/gid 1000.
//! Mount policy is applied to new nodes (ownership and creation modes) and to
//! mutation entry points (read-only and noexec enforcement).  Initrd entries
//! report immutable metadata (uid/gid 0, mode 0444 or 0555, timestamps 0).
//!
//! All mutating entry points are called from system-call context with
//! interrupts disabled (or by the kernel-side self-test, which disables them);
//! the shell diagnostics snapshot the tree with interrupts disabled before
//! printing.  Heap allocations go through the kernel's first-fit heap, whose
//! own spin lock serialises access.

use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::{heap, interrupts, println, ramfs};

/// Maximum size of one writable file in bytes.
pub const MAX_FILE_BYTES: usize = 64 * 1024;
/// Maximum canonical absolute path length in bytes.
pub const MAX_PATH: usize = 256;
/// Maximum length of one path component in bytes.
pub const MAX_NAME: usize = 64;
/// Permission bits stored in a node's mode.
pub const MODE_MASK: u16 = 0o777;
/// Highest accepted numeric user/group identifier.
pub const MAX_ID: u16 = 65_534;
/// Capacity of the first heap buffer allocated for a file's data.
const INITIAL_FILE_CAPACITY: usize = 64;
/// Maximum serialized snapshot size (header + tree metadata + file data).
pub const SNAPSHOT_MAX_BYTES: usize = 160 * 1024;
const SNAPSHOT_HEADER: usize = 16;
const SNAPSHOT_RECORD: usize = 32;
const SNAPSHOT_MAGIC: &[u8; 8] = b"N16SNAP1";

pub const KIND_FILE: u8 = 1;
pub const KIND_DIR: u8 = 2;

/// Origin tags reported by [`StatInfo::source`].
pub const SOURCE_INITRD: u8 = 1;
pub const SOURCE_TMPFS: u8 = 2;

/// Mount policy flag: mutations below this mount point are rejected.
pub const MNT_RDONLY: u8 = 1;
/// Mount policy flag: executables below this mount point cannot be spawned.
pub const MNT_NOEXEC: u8 = 2;
const MNT_VALID: u8 = MNT_RDONLY | MNT_NOEXEC;

pub const FSTYPE_INITRD: u8 = 1;
pub const FSTYPE_OVERLAY: u8 = 2;
pub const FSTYPE_TMPFS: u8 = 3;

const PERM_EXEC: u8 = 1;
const PERM_WRITE: u8 = 2;
const PERM_READ: u8 = 4;

const MOUNT_MAX: usize = 8;

#[repr(C)]
struct Node {
    /// Next node in the global live-node list (root is not in the list).
    all_next: *mut Node,
    /// Next sibling in the parent directory.
    sibling: *mut Node,
    /// First child when this node is a directory.
    child: *mut Node,
    /// Owning directory, or null for the root and unlinked files.
    parent: *mut Node,
    /// Heap buffer holding file bytes, or null when no buffer is allocated.
    data: *mut u8,
    /// Allocated data buffer capacity in bytes.
    capacity: usize,
    /// Number of valid bytes in the file.
    length: usize,
    /// Open descriptors referring to this file.
    open_refs: u32,
    /// Creation, modification and access timestamps (seconds since 2000).
    created: u32,
    modified: u32,
    accessed: u32,
    /// Permission bits (owner/group/other rwx).
    mode: u16,
    /// Numeric owner and group identifiers.
    uid: u16,
    gid: u16,
    kind: u8,
    /// Whether this node is still reachable through a directory entry.
    linked: bool,
    /// Whether this directory only materialises an initrd directory.
    lower: bool,
    name_len: u8,
    name: [u8; MAX_NAME],
}

impl Node {
    const ROOT: Self = Self {
        all_next: ptr::null_mut(),
        sibling: ptr::null_mut(),
        child: ptr::null_mut(),
        parent: ptr::null_mut(),
        data: ptr::null_mut(),
        capacity: 0,
        length: 0,
        open_refs: 0,
        created: 0,
        modified: 0,
        accessed: 0,
        mode: 0o755,
        uid: 1000,
        gid: 1000,
        kind: KIND_DIR,
        linked: true,
        lower: false,
        name_len: 0,
        name: [0; MAX_NAME],
    };
}

#[derive(Clone, Copy)]
struct NodeMeta {
    mode: u16,
    uid: u16,
    gid: u16,
    created: u32,
    modified: u32,
    accessed: u32,
}

#[derive(Clone, Copy)]
struct MountEntry {
    path: [u8; MAX_PATH],
    path_len: u16,
    fstype: u8,
    flags: u8,
    uid: u16,
    gid: u16,
    file_mode: u16,
    dir_mode: u16,
    active: bool,
}

const MOUNT_EMPTY: MountEntry = MountEntry {
    path: [0; MAX_PATH],
    path_len: 0,
    fstype: 0,
    flags: 0,
    uid: 0,
    gid: 0,
    file_mode: 0,
    dir_mode: 0,
    active: false,
};

const fn make_mount(
    path: &[u8],
    fstype: u8,
    flags: u8,
    uid: u16,
    gid: u16,
    file_mode: u16,
    dir_mode: u16,
) -> MountEntry {
    let mut entry = MOUNT_EMPTY;
    entry.path_len = path.len() as u16;
    entry.fstype = fstype;
    entry.flags = flags;
    entry.uid = uid;
    entry.gid = gid;
    entry.file_mode = file_mode;
    entry.dir_mode = dir_mode;
    entry.active = true;
    let mut index = 0usize;
    while index < path.len() {
        entry.path[index] = path[index];
        index += 1;
    }
    entry
}

const DEFAULT_MOUNTS: [MountEntry; MOUNT_MAX] = [
    make_mount(b"/", FSTYPE_OVERLAY, 0, 1000, 1000, 0o644, 0o755),
    make_mount(b"/tmp", FSTYPE_TMPFS, MNT_NOEXEC, 1000, 1000, 0o666, 0o777),
    make_mount(b"/bin", FSTYPE_INITRD, MNT_RDONLY, 0, 0, 0o555, 0o755),
    MOUNT_EMPTY,
    MOUNT_EMPTY,
    MOUNT_EMPTY,
    MOUNT_EMPTY,
    MOUNT_EMPTY,
];

static mut ROOT: Node = Node::ROOT;
static mut ALL_HEAD: *mut Node = ptr::null_mut();
static mut MOUNTS: [MountEntry; MOUNT_MAX] = DEFAULT_MOUNTS;
static mut SNAPSHOT_DATA: *mut u8 = ptr::null_mut();
static mut SNAPSHOT_LENGTH: usize = 0;

static PEAK_NODES: AtomicU32 = AtomicU32::new(0);
static PEAK_CAPACITY: AtomicU32 = AtomicU32::new(0);
static DATA_GROWS: AtomicU32 = AtomicU32::new(0);
static SNAPSHOT_SAVES: AtomicU32 = AtomicU32::new(0);
static SNAPSHOT_RESTORES: AtomicU32 = AtomicU32::new(0);
static SNAPSHOT_DISCARDS: AtomicU32 = AtomicU32::new(0);

/// Opaque handle to a live tmpfs file.  The kernel stores it in an open
/// descriptor; handles are only ever created by this module.
#[derive(Clone, Copy)]
pub struct Handle {
    node: *mut Node,
}

impl Handle {
    pub const NONE: Self = Self {
        node: ptr::null_mut(),
    };

    pub fn is_none(&self) -> bool {
        self.node.is_null()
    }
}

/// Snapshot of one node's metadata, used by `stat` and diagnostics.
#[derive(Clone, Copy)]
pub struct StatInfo {
    pub kind: u8,
    pub source: u8,
    pub mode: u16,
    pub uid: u16,
    pub gid: u16,
    pub size: u64,
    pub created: u32,
    pub modified: u32,
    pub accessed: u32,
    pub open_refs: u32,
}

/// One mount policy record copied out for user space.
#[derive(Clone, Copy)]
pub struct MountInfo {
    pub path: [u8; MAX_PATH],
    pub path_len: u16,
    pub fstype: u8,
    pub flags: u8,
    pub uid: u16,
    pub gid: u16,
    pub file_mode: u16,
    pub dir_mode: u16,
}

impl MountInfo {
    pub const EMPTY: Self = Self {
        path: [0; MAX_PATH],
        path_len: 0,
        fstype: 0,
        flags: 0,
        uid: 0,
        gid: 0,
        file_mode: 0,
        dir_mode: 0,
    };
}

/// Snapshot bookkeeping exposed by the shell and the self-test.
#[derive(Clone, Copy)]
pub struct SnapshotStats {
    pub saved: bool,
    pub length: usize,
    pub saves: u32,
    pub restores: u32,
    pub discards: u32,
}

fn root() -> *mut Node {
    ptr::addr_of_mut!(ROOT)
}

fn all_head() -> *mut *mut Node {
    ptr::addr_of_mut!(ALL_HEAD)
}

fn mounts() -> &'static mut [MountEntry; MOUNT_MAX] {
    unsafe { &mut *ptr::addr_of_mut!(MOUNTS) }
}

fn guard() -> bool {
    let restore = interrupts::enabled();
    interrupts::disable();
    restore
}

fn unguard(restore: bool) {
    if restore {
        interrupts::enable();
    }
}

fn now_seconds() -> u32 {
    match crate::rtc::correlated_seconds() {
        Some(seconds) if seconds > 0 => seconds.min(u32::MAX as i64) as u32,
        _ => 0,
    }
}

fn mode_allows(node: *mut Node, uid: u16, gid: u16, want: u8) -> bool {
    if uid == 0 {
        return true;
    }
    let bits = unsafe {
        if (*node).uid == uid {
            ((*node).mode >> 6) & 0o7
        } else if (*node).gid == gid {
            ((*node).mode >> 3) & 0o7
        } else {
            (*node).mode & 0o7
        }
    } as u8;
    bits & want == want
}

/// Valid canonical absolute path: leading `/`, no empty components, no `.` or
/// `..`, no NUL, component at most [`MAX_NAME`] bytes, total at most
/// [`MAX_PATH`] bytes.  `/` itself is valid.
pub fn valid_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_PATH
        || bytes[0] != b'/'
        || bytes.contains(&0)
    {
        return false;
    }
    if bytes.len() == 1 {
        return true;
    }
    bytes[1..].split(|&byte| byte == b'/').all(|part| {
        !part.is_empty() && part.len() <= MAX_NAME && part != b"." && part != b".."
    })
}

/// Split a non-root valid path into `(parent, leaf)`.
fn split_parent(path: &str) -> Option<(&str, &str)> {
    if path == "/" || !valid_path(path) {
        return None;
    }
    let slash = path.rfind('/')?;
    let name = &path[slash + 1..];
    let parent = if slash == 0 { "/" } else { &path[..slash] };
    if name.is_empty() || name.len() > MAX_NAME || name == "." || name == ".." {
        return None;
    }
    Some((parent, name))
}

/// Whether the read-only initrd has at least one entry strictly below `path`,
/// making `path` an existing immutable directory.
fn ramfs_is_dir(path: &str) -> bool {
    if path == "/" {
        return true;
    }
    let prefix = path.as_bytes();
    ramfs::catalog().iter().any(|file| {
        let candidate = file.path.as_bytes();
        candidate.len() > prefix.len()
            && candidate.starts_with(prefix)
            && candidate[prefix.len()] == b'/'
    })
}

fn path_matches_mount(path: &[u8], mount_path: &[u8]) -> bool {
    if mount_path == b"/" {
        return true;
    }
    path == mount_path
        || (path.len() > mount_path.len()
            && path.starts_with(mount_path)
            && path[mount_path.len()] == b'/')
}

fn mount_path(entry: &MountEntry) -> &[u8] {
    &entry.path[..entry.path_len as usize]
}

fn mount_entry_unlocked(path: &str) -> Option<usize> {
    let bytes = path.as_bytes();
    let mut best: Option<usize> = None;
    for (index, entry) in mounts().iter().enumerate() {
        if !entry.active {
            continue;
        }
        if path_matches_mount(bytes, mount_path(entry)) {
            let better = best.map_or(true, |current| {
                entry.path_len > mounts()[current].path_len
            });
            if better {
                best = Some(index);
            }
        }
    }
    best
}

fn mount_flags_unlocked(path: &str) -> u8 {
    mount_entry_unlocked(path).map_or(0, |index| mounts()[index].flags)
}

fn create_policy_unlocked(path: &str, kind: u8) -> Option<(u16, u16, u16)> {
    let index = mount_entry_unlocked(path)?;
    let entry = mounts()[index];
    let mode = if kind == KIND_FILE {
        entry.file_mode
    } else {
        entry.dir_mode
    };
    Some((entry.uid, entry.gid, mode))
}

fn count_nodes_unlocked() -> usize {
    let mut count = 0usize;
    let mut cursor = unsafe { *all_head() };
    while !cursor.is_null() {
        count += 1;
        cursor = unsafe { (*cursor).all_next };
    }
    count
}

fn total_capacity_unlocked() -> usize {
    let mut capacity = 0usize;
    let mut cursor = unsafe { *all_head() };
    while !cursor.is_null() {
        unsafe {
            if (*cursor).kind == KIND_FILE {
                capacity += (*cursor).capacity;
            }
            cursor = (*cursor).all_next;
        }
    }
    capacity
}

fn update_peaks_unlocked() {
    let nodes = count_nodes_unlocked() as u32;
    if nodes > PEAK_NODES.load(Ordering::Relaxed) {
        PEAK_NODES.store(nodes, Ordering::Relaxed);
    }
    let capacity = total_capacity_unlocked().min(u32::MAX as usize) as u32;
    if capacity > PEAK_CAPACITY.load(Ordering::Relaxed) {
        PEAK_CAPACITY.store(capacity, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
struct Stats {
    nodes: usize,
    directories: usize,
    files: usize,
    unlinked: usize,
    bytes: usize,
    capacity: usize,
}

fn stats_unlocked() -> Stats {
    let mut stats = Stats {
        nodes: 0,
        directories: 0,
        files: 0,
        unlinked: 0,
        bytes: 0,
        capacity: 0,
    };
    let mut cursor = unsafe { *all_head() };
    while !cursor.is_null() {
        unsafe {
            stats.nodes += 1;
            if (*cursor).kind == KIND_FILE {
                stats.bytes += (*cursor).length;
                stats.capacity += (*cursor).capacity;
                if (*cursor).linked {
                    stats.files += 1;
                } else {
                    stats.unlinked += 1;
                }
            } else if (*cursor).kind == KIND_DIR && (*cursor).linked {
                stats.directories += 1;
            }
            cursor = (*cursor).all_next;
        }
    }
    stats
}

/// Snapshot of live tmpfs state for diagnostics and tests.
#[derive(Clone, Copy)]
pub struct StatsSnapshot {
    pub nodes: usize,
    pub directories: usize,
    pub files: usize,
    pub unlinked: usize,
    pub bytes: usize,
    pub capacity: usize,
    pub peak_nodes: u32,
    pub peak_capacity: u32,
    pub data_grows: u32,
}

pub fn stats() -> StatsSnapshot {
    let restore = guard();
    let stats = stats_unlocked();
    let snapshot = StatsSnapshot {
        nodes: stats.nodes,
        directories: stats.directories,
        files: stats.files,
        unlinked: stats.unlinked,
        bytes: stats.bytes,
        capacity: stats.capacity,
        peak_nodes: PEAK_NODES.load(Ordering::Relaxed),
        peak_capacity: PEAK_CAPACITY.load(Ordering::Relaxed),
        data_grows: DATA_GROWS.load(Ordering::Relaxed),
    };
    unguard(restore);
    snapshot
}

/// Number of live tmpfs nodes (directories, linked files and open-unlinked
/// files), excluding the implicit root.
pub fn count() -> usize {
    stats().nodes
}

/// Total bytes stored in all live tmpfs files, including open-unlinked files.
pub fn total_bytes() -> usize {
    stats().bytes
}

/// Number of open-unlinked files still kept alive by descriptors.
pub fn unlinked_count() -> usize {
    stats().unlinked
}

unsafe fn find_child(parent: *mut Node, name: &[u8]) -> Option<*mut Node> {
    let mut cursor = (*parent).child;
    while !cursor.is_null() {
        if (*cursor).name_len as usize == name.len()
            && &(&(*cursor).name)[..name.len()] == name
        {
            return Some(cursor);
        }
        cursor = (*cursor).sibling;
    }
    None
}

unsafe fn link_child(parent: *mut Node, node: *mut Node) {
    (*node).parent = parent;
    (*node).sibling = (*parent).child;
    (*parent).child = node;
}

/// Detach `node` from its parent's child list.  The node keeps its own name and
/// child list; only the parent link and sibling pointer are cleared.
unsafe fn detach(node: *mut Node) -> bool {
    let parent = (*node).parent;
    if parent.is_null() {
        return false;
    }
    let mut cursor = (*parent).child;
    let mut previous: *mut Node = ptr::null_mut();
    while !cursor.is_null() {
        if cursor == node {
            if previous.is_null() {
                (*parent).child = (*node).sibling;
            } else {
                (*previous).sibling = (*node).sibling;
            }
            (*node).parent = ptr::null_mut();
            (*node).sibling = ptr::null_mut();
            return true;
        }
        previous = cursor;
        cursor = (*cursor).sibling;
    }
    false
}

unsafe fn unlink_from_all(node: *mut Node) {
    let head = all_head();
    let mut cursor = *head;
    let mut previous: *mut Node = ptr::null_mut();
    while !cursor.is_null() {
        if cursor == node {
            if previous.is_null() {
                *head = (*node).all_next;
            } else {
                (*previous).all_next = (*node).all_next;
            }
            (*node).all_next = ptr::null_mut();
            return;
        }
        previous = cursor;
        cursor = (*cursor).all_next;
    }
}

/// Free a node and its data buffer.  The caller must have detached it from its
/// parent (or be resetting the whole tree).
unsafe fn destroy_node(node: *mut Node) {
    if node.is_null() || node == root() {
        return;
    }
    unlink_from_all(node);
    if !(*node).data.is_null() {
        heap::dealloc((*node).data);
        (*node).data = ptr::null_mut();
    }
    (*node).capacity = 0;
    (*node).length = 0;
    (*node).open_refs = 0;
    heap::dealloc(node as *mut u8);
}

unsafe fn alloc_node_meta(
    kind: u8,
    name: &[u8],
    parent: *mut Node,
    lower: bool,
    meta: NodeMeta,
) -> Option<*mut Node> {
    if name.is_empty() || name.len() > MAX_NAME || meta.mode & !MODE_MASK != 0 {
        return None;
    }
    let memory = heap::alloc(size_of::<Node>(), 16) as *mut Node;
    if memory.is_null() {
        return None;
    }
    ptr::write(
        memory,
        Node {
            all_next: *all_head(),
            sibling: ptr::null_mut(),
            child: ptr::null_mut(),
            parent: ptr::null_mut(),
            data: ptr::null_mut(),
            capacity: 0,
            length: 0,
            open_refs: 0,
            created: meta.created,
            modified: meta.modified,
            accessed: meta.accessed,
            mode: meta.mode,
            uid: meta.uid,
            gid: meta.gid,
            kind,
            linked: true,
            lower,
            name_len: name.len() as u8,
            name: [0; MAX_NAME],
        },
    );
    (&mut (*memory).name)[..name.len()].copy_from_slice(name);
    *all_head() = memory;
    link_child(parent, memory);
    update_peaks_unlocked();
    Some(memory)
}

fn node_meta(_kind: u8, uid: u16, gid: u16, mode: u16, now: u32) -> NodeMeta {
    NodeMeta {
        mode,
        uid,
        gid,
        created: now,
        modified: now,
        accessed: now,
    }
}

unsafe fn update_dir_mtime(node: *mut Node) {
    if !node.is_null() && (*node).kind == KIND_DIR {
        (*node).modified = now_seconds();
    }
}

unsafe fn prune_lower_dirs(mut dir: *mut Node) {
    let root = root();
    while !dir.is_null() && dir != root && (*dir).lower && (*dir).child.is_null() {
        let parent = (*dir).parent;
        if !detach(dir) {
            break;
        }
        (*dir).linked = false;
        destroy_node(dir);
        dir = parent;
    }
}

unsafe fn reset_tree_unlocked() {
    let head = all_head();
    let mut cursor = *head;
    while !cursor.is_null() {
        let next = (*cursor).all_next;
        if !(*cursor).data.is_null() {
            heap::dealloc((*cursor).data);
        }
        heap::dealloc(cursor as *mut u8);
        cursor = next;
    }
    *head = ptr::null_mut();
    ptr::write(root(), Node::ROOT);
}

unsafe fn snapshot_discard_unlocked() -> bool {
    if SNAPSHOT_DATA.is_null() {
        return false;
    }
    heap::dealloc(SNAPSHOT_DATA);
    SNAPSHOT_DATA = ptr::null_mut();
    SNAPSHOT_LENGTH = 0;
    SNAPSHOT_DISCARDS.fetch_add(1, Ordering::Relaxed);
    true
}

/// Remove every tmpfs node and reset the root directory.  Used by the
/// kernel-side validation; descriptors must not refer to the overlay.  A saved
/// snapshot is discarded too so heap accounting stays balanced.
unsafe fn reset_unlocked() {
    reset_tree_unlocked();
    snapshot_discard_unlocked();
}

/// Empty the writable tree (used by the kernel-side self-test).
pub fn reset() {
    let restore = guard();
    unsafe { reset_unlocked() };
    unguard(restore);
}

fn live_node(handle: Handle) -> Option<*mut Node> {
    if handle.is_none() {
        return None;
    }
    let mut cursor = unsafe { *all_head() };
    while !cursor.is_null() {
        if cursor == handle.node {
            return Some(cursor);
        }
        cursor = unsafe { (*cursor).all_next };
    }
    None
}

fn live_file(handle: Handle) -> Option<*mut Node> {
    let node = live_node(handle)?;
    unsafe {
        if (*node).kind == KIND_FILE {
            Some(node)
        } else {
            None
        }
    }
}

/// Look up a path without permission checks.  Used by snapshot restore, the
/// invariant checker and by stat after a separate traversal check.
fn lookup_node_raw(path: &str) -> Option<*mut Node> {
    if !valid_path(path) {
        return None;
    }
    let root = root();
    if path == "/" {
        return Some(root);
    }
    let mut current = root;
    for component in path[1..].split('/') {
        unsafe {
            if (*current).kind != KIND_DIR {
                return None;
            }
            current = find_child(current, component.as_bytes())?;
        }
    }
    Some(current)
}

/// Look up a path as the current task, requiring search permission on every
/// directory that is traversed.
fn lookup_node_as(path: &str, uid: u16, gid: u16) -> Option<*mut Node> {
    if !valid_path(path) {
        return None;
    }
    let root = root();
    if path == "/" {
        return Some(root);
    }
    let mut current = root;
    for component in path[1..].split('/') {
        unsafe {
            if (*current).kind != KIND_DIR || !mode_allows(current, uid, gid, PERM_EXEC) {
                return None;
            }
            current = find_child(current, component.as_bytes())?;
        }
    }
    Some(current)
}

fn lookup_node(path: &str) -> Option<*mut Node> {
    lookup_node_as(path, crate::user::current_uid(), crate::user::current_gid())
}

/// Whether every proper directory prefix of `path` can be searched by
/// `uid`/`gid`.  Missing prefixes are allowed only when the immutable initrd
/// provides a directory there (mode 0555, searchable by everyone).
fn traverse_allowed(path: &str, uid: u16, gid: u16) -> bool {
    if !valid_path(path) {
        return false;
    }
    let root = root();
    if !mode_allows(root, uid, gid, PERM_EXEC) {
        return false;
    }
    let bytes = path.as_bytes();
    let mut start = 1usize;
    while start < bytes.len() {
        let Some(offset) = bytes[start..].iter().position(|&byte| byte == b'/') else {
            break;
        };
        let end = start + offset;
        let prefix = &path[..end];
        if prefix != "/" {
            match lookup_node_raw(prefix) {
                Some(node) => unsafe {
                    if (*node).kind != KIND_DIR
                        || !mode_allows(node, uid, gid, PERM_EXEC)
                    {
                        return false;
                    }
                },
                None => {
                    if !ramfs_is_dir(prefix) {
                        return false;
                    }
                }
            }
        }
        start = end + 1;
    }
    true
}

/// Find or materialise the directory `path`.  Missing components that match an
/// initrd directory become lower tmpfs directories; anything else fails and
/// prunes any lower directories materialised during the failed lookup.  The
/// caller's search and (when creating a lower directory) write permissions and
/// the mount read-only policy are enforced here.
fn ensure_dir(path: &str) -> Option<*mut Node> {
    if !valid_path(path) {
        return None;
    }
    let uid = crate::user::current_uid();
    let gid = crate::user::current_gid();
    let root = root();
    if path == "/" {
        return Some(root);
    }
    if !mode_allows(root, uid, gid, PERM_EXEC) {
        return None;
    }
    let bytes = path.as_bytes();
    let mut current = root;
    let mut start = 1usize;
    let mut last_created: *mut Node = ptr::null_mut();
    loop {
        let end = bytes[start..]
            .iter()
            .position(|&byte| byte == b'/')
            .map_or(bytes.len(), |offset| start + offset);
        let component = &path[start..end];
        let next = match unsafe { find_child(current, component.as_bytes()) } {
            Some(child) => {
                if unsafe {
                    (*child).kind != KIND_DIR
                        || !mode_allows(child, uid, gid, PERM_EXEC)
                } {
                    unsafe { prune_lower_dirs(last_created) };
                    return None;
                }
                child
            }
            None => {
                let prefix = &path[..end];
                if ramfs::lookup(prefix).is_some() || !ramfs_is_dir(prefix) {
                    unsafe { prune_lower_dirs(last_created) };
                    return None;
                }
                if mount_flags_unlocked(prefix) & MNT_RDONLY != 0
                    || !mode_allows(current, uid, gid, PERM_WRITE | PERM_EXEC)
                {
                    unsafe { prune_lower_dirs(last_created) };
                    return None;
                }
                let Some((owner, group, mode)) = create_policy_unlocked(prefix, KIND_DIR)
                else {
                    unsafe { prune_lower_dirs(last_created) };
                    return None;
                };
                let meta = node_meta(KIND_DIR, owner, group, mode, now_seconds());
                let Some(node) = (unsafe {
                    alloc_node_meta(KIND_DIR, component.as_bytes(), current, true, meta)
                }) else {
                    unsafe { prune_lower_dirs(last_created) };
                    return None;
                };
                last_created = node;
                node
            }
        };
        current = next;
        if end == bytes.len() {
            return Some(current);
        }
        start = end + 1;
    }
}

/// Mount policy flags for a path (longest matching prefix).
pub fn path_flags(path: &str) -> Option<u8> {
    if !valid_path(path) {
        return None;
    }
    let restore = guard();
    let flags = mount_entry_unlocked(path).map(|index| mounts()[index].flags);
    unguard(restore);
    flags
}

/// Whether mutations below `path` are rejected by the mount policy.
pub fn path_readonly(path: &str) -> bool {
    path_flags(path).map_or(false, |flags| flags & MNT_RDONLY != 0)
}

/// Whether executables below `path` cannot be spawned.
pub fn path_noexec(path: &str) -> bool {
    path_flags(path).map_or(false, |flags| flags & MNT_NOEXEC != 0)
}

/// Number of active mount policy entries.
pub fn mount_count() -> usize {
    let restore = guard();
    let count = mounts().iter().filter(|entry| entry.active).count();
    unguard(restore);
    count
}

/// Copy one active mount policy entry.
pub fn mount_get(index: usize) -> Option<MountInfo> {
    let restore = guard();
    let mut result = None;
    if index < MOUNT_MAX {
        let entry = mounts()[index];
        if entry.active {
            result = Some(MountInfo {
                path: entry.path,
                path_len: entry.path_len,
                fstype: entry.fstype,
                flags: entry.flags,
                uid: entry.uid,
                gid: entry.gid,
                file_mode: entry.file_mode,
                dir_mode: entry.dir_mode,
            });
        }
    }
    unguard(restore);
    result
}

fn valid_fstype(fstype: u8) -> bool {
    matches!(fstype, FSTYPE_INITRD | FSTYPE_OVERLAY | FSTYPE_TMPFS)
}

/// Add, update or remove a mount policy entry (privileged operation).
///
/// `op` 0 adds or replaces an exact path entry, `op` 1 removes one (never `/`).
/// Paths use canonical absolute syntax and longest-prefix matching selects the
/// policy that applies to a node.
pub fn mount_apply(
    op: u8,
    fstype: u8,
    flags: u8,
    uid: u16,
    gid: u16,
    file_mode: u16,
    dir_mode: u16,
    path: &str,
) -> bool {
    if !valid_path(path) || path.len() > MAX_PATH {
        return false;
    }
    let restore = guard();
    let table = mounts();
    let count = table.iter().filter(|entry| entry.active).count();
    let mut result = false;
    match op {
        0 => {
            if !valid_fstype(fstype)
                || flags & !MNT_VALID != 0
                || uid > MAX_ID
                || gid > MAX_ID
                || file_mode & !MODE_MASK != 0
                || dir_mode & !MODE_MASK != 0
            {
                result = false;
            } else {
                let existing = table
                    .iter()
                    .position(|entry| {
                        entry.active
                            && entry.path_len as usize == path.len()
                            && mount_path(entry) == path.as_bytes()
                    });
                let slot = match existing {
                    Some(index) => Some(index),
                    None if count < MOUNT_MAX => Some(count),
                    None => None,
                };
                if let Some(index) = slot {
                    let mut entry = MOUNT_EMPTY;
                    entry.path_len = path.len() as u16;
                    entry.fstype = fstype;
                    entry.flags = flags;
                    entry.uid = uid;
                    entry.gid = gid;
                    entry.file_mode = file_mode;
                    entry.dir_mode = dir_mode;
                    entry.active = true;
                    (&mut entry.path)[..path.len()].copy_from_slice(path.as_bytes());
                    table[index] = entry;
                    result = true;
                }
            }
        }
        1 => {
            if path == "/" {
                result = false;
            } else if let Some(index) = table.iter().position(|entry| {
                entry.active
                    && entry.path_len as usize == path.len()
                    && mount_path(entry) == path.as_bytes()
            }) {
                let mut cursor = index;
                while cursor + 1 < MOUNT_MAX && table[cursor + 1].active {
                    table[cursor] = table[cursor + 1];
                    cursor += 1;
                }
                table[cursor] = MOUNT_EMPTY;
                result = true;
            }
        }
        _ => result = false,
    }
    unguard(restore);
    result
}

/// Restore the built-in mount policy table.
pub fn mount_reset_defaults() {
    let restore = guard();
    unsafe {
        ptr::write(ptr::addr_of_mut!(MOUNTS), DEFAULT_MOUNTS);
    }
    unguard(restore);
}

fn flags_text(flags: u8) -> &'static str {
    match flags & MNT_VALID {
        0 => "rw,exec",
        MNT_RDONLY => "ro,exec",
        MNT_NOEXEC => "rw,noexec",
        _ => "ro,noexec",
    }
}

fn fstype_text(fstype: u8) -> &'static str {
    match fstype {
        FSTYPE_INITRD => "initrd",
        FSTYPE_OVERLAY => "overlay",
        FSTYPE_TMPFS => "tmpfs",
        _ => "?",
    }
}

/// Print the mount policy table for the `mount` shell command.
pub fn print_mounts() {
    let restore = guard();
    let mut entries = [MountInfo::EMPTY; MOUNT_MAX];
    let mut count = 0usize;
    for entry in mounts().iter() {
        if entry.active && count < MOUNT_MAX {
            entries[count] = MountInfo {
                path: entry.path,
                path_len: entry.path_len,
                fstype: entry.fstype,
                flags: entry.flags,
                uid: entry.uid,
                gid: entry.gid,
                file_mode: entry.file_mode,
                dir_mode: entry.dir_mode,
            };
            count += 1;
        }
    }
    unguard(restore);

    println!();
    println!("Mount table (policy above the immutable initrd; longest prefix wins)");
    println!("------------------------------------------------------------");
    println!(
        "  {:<20}  {:<7}  {:<11}  {:<9}  {:>4}  {:>4}",
        "Path", "Type", "Flags", "Owner", "File", "Dir"
    );
    for entry in entries.iter().take(count) {
        let path = core::str::from_utf8(&entry.path[..entry.path_len as usize]).unwrap_or("?");
        println!(
            "  {:<20}  {:<7}  {:<11}  {:04}:{:04}  {:04o}  {:04o}",
            path,
            fstype_text(entry.fstype),
            flags_text(entry.flags),
            entry.uid,
            entry.gid,
            entry.file_mode,
            entry.dir_mode
        );
    }
    println!(
        "  Total: {} mount(s), {} slot(s); new nodes inherit owner/mode from the matching policy",
        count, MOUNT_MAX
    );
}

/// Reconstruct the canonical path of a node into `buffer` (without a trailing
/// NUL).  Returns `None` for a corrupt parent chain or an overlong path.
fn node_path(node: *mut Node, buffer: &mut [u8; MAX_PATH]) -> Option<usize> {
    if node.is_null() {
        return None;
    }
    let root = root();
    if node == root {
        buffer[0] = b'/';
        return Some(1);
    }
    let mut total = 0usize;
    let mut depth = 0usize;
    let mut cursor = node;
    while cursor != root {
        unsafe {
            let len = (*cursor).name_len as usize;
            if len == 0 || len > MAX_NAME {
                return None;
            }
            total = total.checked_add(len + 1)?;
            if total > MAX_PATH {
                return None;
            }
            cursor = (*cursor).parent;
        }
        if cursor.is_null() {
            return None;
        }
        depth += 1;
        if depth > MAX_PATH {
            return None;
        }
    }
    let mut pos = total;
    let mut cursor = node;
    while cursor != root {
        unsafe {
            let len = (*cursor).name_len as usize;
            pos -= len;
            buffer[pos..pos + len].copy_from_slice(&(&(*cursor).name)[..len]);
            pos -= 1;
            buffer[pos] = b'/';
            cursor = (*cursor).parent;
        }
    }
    Some(total)
}

unsafe fn node_flags(node: *mut Node) -> u8 {
    if node.is_null() {
        return MNT_RDONLY | MNT_NOEXEC;
    }
    // An unlinked inode survives only through open descriptors; it no longer
    // has a path, so it keeps the write access granted at open/create time.
    if !(*node).linked {
        return 0;
    }
    let mut buffer = [0u8; MAX_PATH];
    if let Some(len) = node_path(node, &mut buffer) {
        if let Ok(path) = core::str::from_utf8(&buffer[..len]) {
            return mount_flags_unlocked(path);
        }
    }
    MNT_RDONLY | MNT_NOEXEC
}

fn current_ids() -> (u16, u16) {
    (crate::user::current_uid(), crate::user::current_gid())
}

/// Look up a linked tmpfs file for the current task.
pub fn find_file(path: &str) -> Option<Handle> {
    let restore = guard();
    let result = lookup_node(path).and_then(|node| unsafe {
        if (*node).kind == KIND_FILE && (*node).linked {
            Some(Handle { node })
        } else {
            None
        }
    });
    unguard(restore);
    result
}

/// Check access-mode permissions, ownership and the current mount policy for
/// an open tmpfs file.
pub fn file_allows(handle: Handle, read: bool, write: bool) -> bool {
    let restore = guard();
    let result = live_file(handle).map_or(false, |node| unsafe {
        let (uid, gid) = current_ids();
        let mut want = 0u8;
        if read {
            want |= PERM_READ;
        }
        if write {
            want |= PERM_WRITE;
        }
        if want != 0 && !mode_allows(node, uid, gid, want) {
            return false;
        }
        if write && node_flags(node) & MNT_RDONLY != 0 {
            return false;
        }
        true
    });
    unguard(restore);
    result
}

/// Create a new empty tmpfs file under an existing directory, applying the
/// matching mount policy for ownership and permissions.
pub fn create_file(path: &str) -> Option<Handle> {
    if !valid_path(path) || path == "/" {
        return None;
    }
    let restore = guard();
    let result = (|| -> Option<Handle> {
        let (parent_path, name) = split_parent(path)?;
        if ramfs::lookup(path).is_some() || ramfs_is_dir(path) {
            return None;
        }
        if mount_flags_unlocked(path) & MNT_RDONLY != 0 {
            return None;
        }
        let parent = ensure_dir(parent_path)?;
        let (uid, gid) = current_ids();
        unsafe {
            if (*parent).kind != KIND_DIR
                || !mode_allows(parent, uid, gid, PERM_WRITE | PERM_EXEC)
                || find_child(parent, name.as_bytes()).is_some()
            {
                prune_lower_dirs(parent);
                return None;
            }
        }
        let (owner, group, mode) = match create_policy_unlocked(path, KIND_FILE) {
            Some(policy) => policy,
            None => {
                unsafe { prune_lower_dirs(parent) };
                return None;
            }
        };
        let meta = node_meta(KIND_FILE, owner, group, mode, now_seconds());
        let node = unsafe { alloc_node_meta(KIND_FILE, name.as_bytes(), parent, false, meta) };
        match node {
            Some(node) => {
                unsafe { update_dir_mtime(parent) };
                Some(Handle { node })
            }
            None => {
                unsafe { prune_lower_dirs(parent) };
                None
            }
        }
    })();
    unguard(restore);
    result
}

/// Create a new empty tmpfs directory, applying the matching mount policy.
pub fn create_dir(path: &str) -> bool {
    if !valid_path(path) || path == "/" {
        return false;
    }
    let restore = guard();
    let result = (|| -> bool {
        let Some((parent_path, name)) = split_parent(path) else {
            return false;
        };
        if ramfs::lookup(path).is_some() || ramfs_is_dir(path) {
            return false;
        }
        if mount_flags_unlocked(path) & MNT_RDONLY != 0 {
            return false;
        }
        let Some(parent) = ensure_dir(parent_path) else {
            return false;
        };
        let (uid, gid) = current_ids();
        unsafe {
            if (*parent).kind != KIND_DIR
                || !mode_allows(parent, uid, gid, PERM_WRITE | PERM_EXEC)
                || find_child(parent, name.as_bytes()).is_some()
            {
                prune_lower_dirs(parent);
                return false;
            }
        }
        let Some((owner, group, mode)) = create_policy_unlocked(path, KIND_DIR) else {
            unsafe { prune_lower_dirs(parent) };
            return false;
        };
        let meta = node_meta(KIND_DIR, owner, group, mode, now_seconds());
        let node = unsafe { alloc_node_meta(KIND_DIR, name.as_bytes(), parent, false, meta) };
        match node {
            Some(_) => {
                unsafe { update_dir_mtime(parent) };
                true
            }
            None => {
                unsafe { prune_lower_dirs(parent) };
                false
            }
        }
    })();
    unguard(restore);
    result
}

/// Remove an empty tmpfs directory (never root or an initrd directory).
pub fn remove_dir(path: &str) -> bool {
    if !valid_path(path) || path == "/" {
        return false;
    }
    let restore = guard();
    let result = (|| -> bool {
        let Some(node) = lookup_node(path) else {
            return false;
        };
        let (uid, gid) = current_ids();
        unsafe {
            if (*node).kind != KIND_DIR || !(*node).linked || (*node).lower {
                return false;
            }
            if mount_flags_unlocked(path) & MNT_RDONLY != 0 {
                return false;
            }
            let parent = (*node).parent;
            if parent.is_null()
                || !mode_allows(parent, uid, gid, PERM_WRITE | PERM_EXEC)
                || !(*node).child.is_null()
            {
                return false;
            }
            if !detach(node) {
                return false;
            }
            (*node).linked = false;
            destroy_node(node);
            update_dir_mtime(parent);
            prune_lower_dirs(parent);
            true
        }
    })();
    unguard(restore);
    result
}

/// Unlink a tmpfs file.  An open descriptor keeps the inode alive until its
/// last reference is closed.
pub fn unlink(path: &str) -> bool {
    if !valid_path(path) || path == "/" {
        return false;
    }
    let restore = guard();
    let result = (|| -> bool {
        let Some(node) = lookup_node(path) else {
            return false;
        };
        let (uid, gid) = current_ids();
        unsafe {
            if (*node).kind != KIND_FILE || !(*node).linked {
                return false;
            }
            if mount_flags_unlocked(path) & MNT_RDONLY != 0 {
                return false;
            }
            let parent = (*node).parent;
            if parent.is_null() || !mode_allows(parent, uid, gid, PERM_WRITE | PERM_EXEC) {
                return false;
            }
            if !detach(node) {
                return false;
            }
            (*node).linked = false;
            update_dir_mtime(parent);
            if (*node).open_refs == 0 {
                destroy_node(node);
            }
            prune_lower_dirs(parent);
            true
        }
    })();
    unguard(restore);
    result
}

/// Rename or atomically replace a tmpfs file or directory.  Directory moves
/// into their own subtree, initrd paths and type-mismatched replacements are
/// rejected.
pub fn rename(old_path: &str, new_path: &str) -> bool {
    if !valid_path(old_path) || !valid_path(new_path) {
        return false;
    }
    let restore = guard();
    let result = (|| -> bool {
        if old_path == "/" || new_path == "/" {
            return false;
        }
        let Some(old_node) = lookup_node(old_path) else {
            return false;
        };
        let (old_kind, old_parent) = unsafe {
            if !(*old_node).linked || (*old_node).parent.is_null() {
                return false;
            }
            ((*old_node).kind, (*old_node).parent)
        };
        if old_path == new_path {
            return mount_flags_unlocked(old_path) & MNT_RDONLY == 0;
        }
        if ramfs::lookup(new_path).is_some() || ramfs_is_dir(new_path) {
            return false;
        }
        if mount_flags_unlocked(old_path) & MNT_RDONLY != 0
            || mount_flags_unlocked(new_path) & MNT_RDONLY != 0
        {
            return false;
        }
        let Some((_old_parent_path, _old_name)) = split_parent(old_path) else {
            return false;
        };
        let Some((new_parent_path, new_name)) = split_parent(new_path) else {
            return false;
        };
        let (uid, gid) = current_ids();
        if !mode_allows(old_parent, uid, gid, PERM_WRITE | PERM_EXEC) {
            return false;
        }
        if old_kind == KIND_DIR
            && new_path.len() > old_path.len()
            && new_path.starts_with(old_path)
            && new_path.as_bytes()[old_path.len()] == b'/'
        {
            return false;
        }
        let Some(new_parent) = ensure_dir(new_parent_path) else {
            return false;
        };
        if unsafe {
            (*new_parent).kind != KIND_DIR
                || !mode_allows(new_parent, uid, gid, PERM_WRITE | PERM_EXEC)
        } {
            unsafe { prune_lower_dirs(new_parent) };
            return false;
        }
        if let Some(existing) = unsafe { find_child(new_parent, new_name.as_bytes()) } {
            if existing == old_node {
                unsafe { prune_lower_dirs(new_parent) };
                return false;
            }
            let existing_kind = unsafe { (*existing).kind };
            let existing_lower = unsafe { (*existing).lower };
            unsafe {
                match (old_kind, existing_kind) {
                    (KIND_FILE, KIND_FILE) if !existing_lower => {
                        if !detach(existing) {
                            prune_lower_dirs(new_parent);
                            return false;
                        }
                        (*existing).linked = false;
                        if (*existing).open_refs == 0 {
                            destroy_node(existing);
                        }
                    }
                    (KIND_DIR, KIND_DIR) if !existing_lower => {
                        if !(*existing).child.is_null() || !detach(existing) {
                            prune_lower_dirs(new_parent);
                            return false;
                        }
                        (*existing).linked = false;
                        destroy_node(existing);
                    }
                    _ => {
                        prune_lower_dirs(new_parent);
                        return false;
                    }
                }
            }
        }
        if !unsafe { detach(old_node) } {
            return false;
        }
        unsafe {
            (*old_node).name_len = new_name.len() as u8;
            (&mut (*old_node).name)[..new_name.len()].copy_from_slice(new_name.as_bytes());
            for byte in (&mut (*old_node).name)[new_name.len()..].iter_mut() {
                *byte = 0;
            }
            link_child(new_parent, old_node);
            update_dir_mtime(new_parent);
            update_dir_mtime(old_parent);
            prune_lower_dirs(old_parent);
        }
        true
    })();
    unguard(restore);
    result
}

/// Number of valid bytes in a live tmpfs file.
pub fn length(handle: Handle) -> Option<usize> {
    live_file(handle).map(|node| unsafe { (*node).length })
}

/// Current file bytes as a slice.  The slice is valid until the next tree or
/// file mutation.
pub fn bytes(handle: Handle) -> Option<&'static [u8]> {
    let node = live_file(handle)?;
    unsafe {
        let length = (*node).length;
        if length == 0 || (*node).data.is_null() {
            Some(&[])
        } else {
            let capacity = (*node).capacity;
            if length > capacity {
                return None;
            }
            Some(core::slice::from_raw_parts((*node).data, length))
        }
    }
}

/// Truncate a live file to zero bytes.
pub fn truncate(handle: Handle) -> bool {
    let restore = guard();
    let result = live_file(handle).map_or(false, |node| unsafe {
        if node_flags(node) & MNT_RDONLY != 0 {
            return false;
        }
        (*node).length = 0;
        (*node).modified = now_seconds();
        true
    });
    unguard(restore);
    result
}

/// Write at an explicit file offset, growing the heap buffer (up to
/// [`MAX_FILE_BYTES`]) and zero-filling any gap past the previous end.
pub fn write_at(handle: Handle, offset: usize, bytes: &[u8]) -> Option<usize> {
    if offset > MAX_FILE_BYTES {
        return None;
    }
    let restore = guard();
    let result = (|| -> Option<usize> {
        let node = live_file(handle)?;
        unsafe {
            if node_flags(node) & MNT_RDONLY != 0 {
                return None;
            }
            let available = MAX_FILE_BYTES - offset;
            let count = bytes.len().min(available);
            if count == 0 {
                return Some(0);
            }
            let end = offset.checked_add(count)?;
            let old_length = (*node).length;
            if end > (*node).capacity {
                let mut new_capacity = if (*node).capacity == 0 {
                    INITIAL_FILE_CAPACITY
                } else {
                    (*node).capacity
                };
                while new_capacity < end {
                    new_capacity = new_capacity
                        .saturating_mul(2)
                        .max(INITIAL_FILE_CAPACITY)
                        .min(MAX_FILE_BYTES);
                    if new_capacity < end && new_capacity == MAX_FILE_BYTES {
                        break;
                    }
                }
                if new_capacity < end {
                    return None;
                }
                let fresh = heap::alloc(new_capacity, 8);
                if fresh.is_null() {
                    return None;
                }
                if !(*node).data.is_null() && old_length > 0 {
                    ptr::copy_nonoverlapping((*node).data, fresh, old_length);
                }
                if !(*node).data.is_null() {
                    heap::dealloc((*node).data);
                }
                (*node).data = fresh;
                (*node).capacity = new_capacity;
                DATA_GROWS.fetch_add(1, Ordering::Relaxed);
                update_peaks_unlocked();
            }
            if offset > old_length {
                ptr::write_bytes((*node).data.add(old_length), 0, offset - old_length);
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), (*node).data.add(offset), count);
            if end > old_length {
                (*node).length = end;
            }
            let now = now_seconds();
            (*node).modified = now;
            (*node).accessed = now;
            Some(count)
        }
    })();
    unguard(restore);
    result
}

/// Record an access timestamp for a live file.
pub fn touch_access(handle: Handle) {
    let restore = guard();
    if let Some(node) = live_node(handle) {
        unsafe {
            if (*node).kind == KIND_FILE {
                (*node).accessed = now_seconds();
            }
        }
    }
    unguard(restore);
}

/// Increase the descriptor reference count of a live tmpfs file.
pub fn retain(handle: Handle) -> bool {
    let restore = guard();
    let result = live_file(handle).map_or(false, |node| unsafe {
        match (*node).open_refs.checked_add(1) {
            Some(refs) => {
                (*node).open_refs = refs;
                true
            }
            None => false,
        }
    });
    unguard(restore);
    result
}

/// Drop one descriptor reference.  The last reference to an unlinked file
/// frees its data buffer and node.
pub fn release(handle: Handle) -> bool {
    let restore = guard();
    let result = live_node(handle).map_or(false, |node| unsafe {
        if (*node).kind != KIND_FILE || (*node).open_refs == 0 {
            return false;
        }
        (*node).open_refs -= 1;
        if (*node).open_refs == 0 && !(*node).linked {
            destroy_node(node);
        }
        true
    });
    unguard(restore);
    result
}

/// Metadata for a tmpfs node or an immutable initrd entry.  Returns `None`
/// when the path is missing or inaccessible to the current task.
pub fn stat_path(path: &str) -> Option<StatInfo> {
    if !valid_path(path) {
        return None;
    }
    let restore = guard();
    let result = (|| -> Option<StatInfo> {
        if let Some(node) = lookup_node(path) {
            return Some(unsafe {
                let kind = (*node).kind;
                StatInfo {
                    kind,
                    source: SOURCE_TMPFS,
                    mode: (*node).mode,
                    uid: (*node).uid,
                    gid: (*node).gid,
                    size: if kind == KIND_FILE {
                        (*node).length as u64
                    } else {
                        0
                    },
                    created: (*node).created,
                    modified: (*node).modified,
                    accessed: (*node).accessed,
                    open_refs: (*node).open_refs,
                }
            });
        }
        let (uid, gid) = current_ids();
        if !traverse_allowed(path, uid, gid) {
            return None;
        }
        if let Some(file) = ramfs::lookup(path) {
            return Some(StatInfo {
                kind: KIND_FILE,
                source: SOURCE_INITRD,
                mode: if file.executable { 0o555 } else { 0o444 },
                uid: 0,
                gid: 0,
                size: file.data.len() as u64,
                created: 0,
                modified: 0,
                accessed: 0,
                open_refs: 0,
            });
        }
        if ramfs_is_dir(path) {
            return Some(StatInfo {
                kind: KIND_DIR,
                source: SOURCE_INITRD,
                mode: 0o555,
                uid: 0,
                gid: 0,
                size: 0,
                created: 0,
                modified: 0,
                accessed: 0,
                open_refs: 0,
            });
        }
        None
    })();
    unguard(restore);
    result
}

fn mutable_tmpfs_node(path: &str) -> Option<*mut Node> {
    if !valid_path(path) || path == "/" {
        return None;
    }
    let node = lookup_node(path)?;
    unsafe {
        if !(*node).linked || (*node).lower || (*node).parent.is_null() {
            return None;
        }
    }
    if mount_flags_unlocked(path) & MNT_RDONLY != 0 {
        return None;
    }
    Some(node)
}

/// Change permission bits on an owned tmpfs node (never root or initrd).
pub fn chmod(path: &str, mode: u16) -> bool {
    if mode & !MODE_MASK != 0 {
        return false;
    }
    let restore = guard();
    let result = (|| -> bool {
        let Some(node) = mutable_tmpfs_node(path) else {
            return false;
        };
        let (uid, _) = current_ids();
        unsafe {
            if uid != 0 && (*node).uid != uid {
                return false;
            }
            (*node).mode = mode;
            (*node).modified = now_seconds();
            true
        }
    })();
    unguard(restore);
    result
}

/// Change ownership of a tmpfs node; only the kernel/root may call this.
pub fn chown(path: &str, uid: u16, gid: u16) -> bool {
    if uid > MAX_ID || gid > MAX_ID {
        return false;
    }
    let restore = guard();
    let result = (|| -> bool {
        let Some(node) = mutable_tmpfs_node(path) else {
            return false;
        };
        let (caller, _) = current_ids();
        if caller != 0 {
            return false;
        }
        unsafe {
            (*node).uid = uid;
            (*node).gid = gid;
            (*node).modified = now_seconds();
            true
        }
    })();
    unguard(restore);
    result
}

/// Set the access and modification timestamps of an owned tmpfs node.
pub fn utimens(path: &str, seconds: u32) -> bool {
    if seconds == 0 {
        return false;
    }
    let restore = guard();
    let result = (|| -> bool {
        let Some(node) = mutable_tmpfs_node(path) else {
            return false;
        };
        let (uid, _) = current_ids();
        unsafe {
            if uid != 0 && (*node).uid != uid {
                return false;
            }
            (*node).accessed = seconds;
            (*node).modified = seconds;
            true
        }
    })();
    unguard(restore);
    result
}

fn read_le_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice = bytes.get(offset..end)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_le_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    Some(u32::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3],
    ]))
}

fn write_le_u16(bytes: &mut [u8], offset: usize, value: u16) {
    let raw = value.to_le_bytes();
    bytes[offset] = raw[0];
    bytes[offset + 1] = raw[1];
}

fn write_le_u32(bytes: &mut [u8], offset: usize, value: u32) {
    let raw = value.to_le_bytes();
    bytes[offset] = raw[0];
    bytes[offset + 1] = raw[1];
    bytes[offset + 2] = raw[2];
    bytes[offset + 3] = raw[3];
}

unsafe fn has_open_refs_unlocked() -> bool {
    let mut cursor = *all_head();
    while !cursor.is_null() {
        if (*cursor).open_refs != 0 {
            return true;
        }
        cursor = (*cursor).all_next;
    }
    false
}

/// Serialized size of the linked tmpfs tree in bytes, or `None` when it
/// exceeds [`SNAPSHOT_MAX_BYTES`] or the node count limit.
pub fn snapshot_serialized_size() -> Option<usize> {
    let restore = guard();
    let result = unsafe { snapshot_measure_unlocked().map(|(_, total)| total) };
    unguard(restore);
    result
}

/// Serialize the linked tmpfs tree (metadata, names and file data) into the
/// caller-provided buffer.  Returns the number of bytes written.
pub fn snapshot_serialize(buffer: &mut [u8]) -> Option<usize> {
    let restore = guard();
    let result = unsafe { snapshot_encode_unlocked(buffer) };
    unguard(restore);
    result
}

/// Serialize the linked tmpfs tree (metadata, names and file data) into the
/// module's snapshot buffer.  Returns the serialized size in bytes.
pub fn snapshot_save() -> Option<usize> {
    let restore = guard();
    let result = unsafe { snapshot_save_unlocked() };
    unguard(restore);
    result
}

unsafe fn snapshot_measure_unlocked() -> Option<(usize, usize)> {
    let mut count = 0usize;
    let mut total = SNAPSHOT_HEADER;
    let mut cursor = *all_head();
    while !cursor.is_null() {
        if (*cursor).linked {
            count += 1;
            if count > 4096 {
                return None;
            }
            total = total
                .checked_add(SNAPSHOT_RECORD + (*cursor).name_len as usize)?;
            if (*cursor).kind == KIND_FILE {
                total = total.checked_add((*cursor).length)?;
            }
            if total > SNAPSHOT_MAX_BYTES {
                return None;
            }
        }
        cursor = (*cursor).all_next;
    }
    Some((count, total))
}

unsafe fn snapshot_encode_unlocked(out: &mut [u8]) -> Option<usize> {
    let (count, total) = snapshot_measure_unlocked()?;
    if out.len() < total {
        return None;
    }
    let out = &mut out[..total];
    let mut node_ptrs: *mut *mut Node = ptr::null_mut();
    let mut depths: *mut usize = ptr::null_mut();

    let result = (|| -> Option<usize> {
        if count > 0 {
            let bytes = count.checked_mul(size_of::<*mut Node>())?;
            node_ptrs = heap::alloc(bytes, 8) as *mut *mut Node;
            if node_ptrs.is_null() {
                return None;
            }
            depths = heap::alloc(count.checked_mul(size_of::<usize>())?, 8) as *mut usize;
            if depths.is_null() {
                return None;
            }
        }
        let root = root();
        let mut index = 0usize;
        let mut cursor = *all_head();
        while !cursor.is_null() {
            if (*cursor).linked {
                if index >= count {
                    return None;
                }
                *node_ptrs.add(index) = cursor;
                let mut depth = 0usize;
                let mut ancestor = cursor;
                while ancestor != root {
                    ancestor = (*ancestor).parent;
                    if ancestor.is_null() {
                        return None;
                    }
                    depth += 1;
                    if depth > MAX_PATH {
                        return None;
                    }
                }
                *depths.add(index) = depth;
                index += 1;
            }
            cursor = (*cursor).all_next;
        }
        if index != count {
            return None;
        }
        // Insertion sort by depth so every parent precedes its children.
        for i in 1..count {
            let key_node = *node_ptrs.add(i);
            let key_depth = *depths.add(i);
            let mut j = i;
            while j > 0 && *depths.add(j - 1) > key_depth {
                *node_ptrs.add(j) = *node_ptrs.add(j - 1);
                *depths.add(j) = *depths.add(j - 1);
                j -= 1;
            }
            *node_ptrs.add(j) = key_node;
            *depths.add(j) = key_depth;
        }

        out[..8].copy_from_slice(SNAPSHOT_MAGIC);
        write_le_u32(out, 8, count as u32);
        write_le_u32(out, 12, total as u32);
        let mut pos = SNAPSHOT_HEADER;
        for i in 0..count {
            let node = *node_ptrs.add(i);
            let parent = (*node).parent;
            let parent_index = if parent == root {
                0usize
            } else {
                let mut found = None;
                for j in 0..i {
                    if *node_ptrs.add(j) == parent {
                        found = Some(j + 1);
                        break;
                    }
                }
                found?
            };
            let kind = (*node).kind;
            let length = if kind == KIND_FILE {
                (*node).length
            } else {
                0
            };
            write_le_u32(out, pos, parent_index as u32);
            write_le_u32(out, pos + 4, length as u32);
            write_le_u32(out, pos + 8, (*node).created);
            write_le_u32(out, pos + 12, (*node).modified);
            write_le_u32(out, pos + 16, (*node).accessed);
            write_le_u16(out, pos + 20, (*node).mode);
            write_le_u16(out, pos + 22, (*node).uid);
            write_le_u16(out, pos + 24, (*node).gid);
            let name_len = (*node).name_len as usize;
            out[pos + 26] = name_len as u8;
            out[pos + 27] = kind;
            out[pos + 28] = if (*node).lower { 1 } else { 0 };
            out[pos + 29] = 0;
            out[pos + 30] = 0;
            out[pos + 31] = 0;
            pos += SNAPSHOT_RECORD;
            if name_len > 0 {
                out[pos..pos + name_len].copy_from_slice(&(&(*node).name)[..name_len]);
                pos += name_len;
            }
            if length > 0 {
                if (*node).data.is_null() || length > (*node).capacity {
                    return None;
                }
                ptr::copy_nonoverlapping(
                    (*node).data,
                    out.as_mut_ptr().add(pos),
                    length,
                );
                pos += length;
            }
        }
        if pos != total {
            return None;
        }
        Some(total)
    })();

    if !depths.is_null() {
        heap::dealloc(depths as *mut u8);
    }
    if !node_ptrs.is_null() {
        heap::dealloc(node_ptrs as *mut u8);
    }
    result
}

unsafe fn snapshot_save_unlocked() -> Option<usize> {
    let (_, total) = snapshot_measure_unlocked()?;
    let buffer = heap::alloc(total, 8);
    if buffer.is_null() {
        return None;
    }
    let out = core::slice::from_raw_parts_mut(buffer, total);
    let Some(written) = snapshot_encode_unlocked(out) else {
        heap::dealloc(buffer);
        return None;
    };
    if written != total {
        heap::dealloc(buffer);
        return None;
    }
    if !SNAPSHOT_DATA.is_null() {
        heap::dealloc(SNAPSHOT_DATA);
    }
    SNAPSHOT_DATA = buffer;
    SNAPSHOT_LENGTH = total;
    SNAPSHOT_SAVES.fetch_add(1, Ordering::Relaxed);
    Some(total)
}

/// Snapshot bookkeeping for diagnostics.
pub fn snapshot_stats() -> SnapshotStats {
    let restore = guard();
    let stats = SnapshotStats {
        saved: unsafe { !SNAPSHOT_DATA.is_null() },
        length: unsafe { SNAPSHOT_LENGTH },
        saves: SNAPSHOT_SAVES.load(Ordering::Relaxed),
        restores: SNAPSHOT_RESTORES.load(Ordering::Relaxed),
        discards: SNAPSHOT_DISCARDS.load(Ordering::Relaxed),
    };
    unguard(restore);
    stats
}

/// Replace the live tmpfs tree with the saved snapshot.  Refuses to run while
/// any tmpfs descriptor is open or when no valid snapshot exists.
pub fn snapshot_restore() -> bool {
    let restore = guard();
    let result = unsafe { snapshot_restore_unlocked() };
    unguard(restore);
    result
}

/// Check a serialized snapshot buffer structurally without touching the live
/// tmpfs tree.  Used for both in-memory restores and disk payload validation.
pub fn snapshot_validate(buffer: &[u8]) -> bool {
    let restore = guard();
    let result = unsafe { snapshot_validate_unlocked(buffer) };
    unguard(restore);
    result
}

unsafe fn snapshot_restore_unlocked() -> bool {
    let data = SNAPSHOT_DATA;
    let length = SNAPSHOT_LENGTH;
    if data.is_null() || length < SNAPSHOT_HEADER {
        return false;
    }
    let snapshot = core::slice::from_raw_parts(data, length);
    snapshot_restore_slice_unlocked(snapshot)
}

/// Replace the live tmpfs tree with a caller-provided serialized snapshot.
/// The buffer is fully validated before the tree is replaced; the operation
/// is refused while any tmpfs descriptor is open.
pub fn snapshot_restore_data(buffer: &[u8]) -> bool {
    let restore = guard();
    let result = unsafe { snapshot_restore_slice_unlocked(buffer) };
    unguard(restore);
    result
}

unsafe fn snapshot_validate_unlocked(snapshot: &[u8]) -> bool {
    let length = snapshot.len();
    if length < SNAPSHOT_HEADER || &snapshot[0..8] != SNAPSHOT_MAGIC {
        return false;
    }
    let Some(count) = read_le_u32(snapshot, 8).map(|value| value as usize) else {
        return false;
    };
    let Some(total) = read_le_u32(snapshot, 12).map(|value| value as usize) else {
        return false;
    };
    if total != length || count > 4096 {
        return false;
    }

    let mut pos = SNAPSHOT_HEADER;
    for index in 0..count {
        let Some(record_end) = pos.checked_add(SNAPSHOT_RECORD) else {
            return false;
        };
        if record_end > length {
            return false;
        }
        let Some(parent_index) = read_le_u32(snapshot, pos).map(|value| value as usize)
        else {
            return false;
        };
        let Some(data_length) = read_le_u32(snapshot, pos + 4).map(|value| value as usize)
        else {
            return false;
        };
        let Some(mode) = read_le_u16(snapshot, pos + 20) else {
            return false;
        };
        let Some(uid) = read_le_u16(snapshot, pos + 22) else {
            return false;
        };
        let Some(gid) = read_le_u16(snapshot, pos + 24) else {
            return false;
        };
        let name_len = snapshot[record_end - 6] as usize;
        let kind = snapshot[record_end - 5];
        let flags = snapshot[record_end - 4];
        if parent_index > index
            || name_len == 0
            || name_len > MAX_NAME
            || (kind != KIND_FILE && kind != KIND_DIR)
            || flags & !1 != 0
            || mode & !MODE_MASK != 0
            || uid > MAX_ID
            || gid > MAX_ID
            || (kind == KIND_DIR && data_length != 0)
            || data_length > MAX_FILE_BYTES
        {
            return false;
        }
        let name_end = record_end + name_len;
        let end = name_end + data_length;
        if end > length {
            return false;
        }
        let name = &snapshot[record_end..name_end];
        if name.contains(&b'/')
            || name.contains(&0)
            || name == b"."
            || name == b".."
        {
            return false;
        }
        pos = end;
    }
    pos == length
}

unsafe fn snapshot_restore_slice_unlocked(snapshot: &[u8]) -> bool {
    if !snapshot_validate_unlocked(snapshot) {
        return false;
    }
    let count = read_le_u32(snapshot, 8).unwrap_or(0) as usize;
    if has_open_refs_unlocked() {
        return false;
    }

    let node_ptrs = if count > 0 {
        let bytes = count * size_of::<*mut Node>();
        let table = heap::alloc(bytes, 8) as *mut *mut Node;
        if table.is_null() {
            return false;
        }
        table
    } else {
        ptr::null_mut()
    };

    reset_tree_unlocked();
    let mut ok = true;
    let mut pos = SNAPSHOT_HEADER;
    for index in 0..count {
        if !ok {
            break;
        }
        let record_end = pos + SNAPSHOT_RECORD;
        let parent_index = read_le_u32(snapshot, pos).unwrap_or(0) as usize;
        let data_length = read_le_u32(snapshot, pos + 4).unwrap_or(0) as usize;
        let created = read_le_u32(snapshot, pos + 8).unwrap_or(0);
        let modified = read_le_u32(snapshot, pos + 12).unwrap_or(0);
        let accessed = read_le_u32(snapshot, pos + 16).unwrap_or(0);
        let mode = read_le_u16(snapshot, pos + 20).unwrap_or(0);
        let uid = read_le_u16(snapshot, pos + 22).unwrap_or(0);
        let gid = read_le_u16(snapshot, pos + 24).unwrap_or(0);
        let name_len = snapshot[record_end - 6] as usize;
        let kind = snapshot[record_end - 5];
        let flags = snapshot[record_end - 4];
        let name_start = record_end;
        let data_start = name_start + name_len;
        let next = data_start + data_length;
        let name = &snapshot[name_start..data_start];

        let parent = if parent_index == 0 {
            root()
        } else {
            *node_ptrs.add(parent_index - 1)
        };
        if (*parent).kind != KIND_DIR || find_child(parent, name).is_some() {
            ok = false;
            break;
        }
        let mut parent_buffer = [0u8; MAX_PATH];
        let parent_length = match node_path(parent, &mut parent_buffer) {
            Some(value) => value,
            None => {
                ok = false;
                break;
            }
        };
        let extra = if parent_index == 0 { 0 } else { 1 };
        if parent_length + extra + name_len > MAX_PATH {
            ok = false;
            break;
        }
        let meta = NodeMeta {
            mode,
            uid,
            gid,
            created,
            modified,
            accessed,
        };
        let Some(node) = alloc_node_meta(
            kind,
            name,
            parent,
            flags & 1 != 0,
            meta,
        ) else {
            ok = false;
            break;
        };
        if kind == KIND_FILE && data_length > 0 {
            let bytes = heap::alloc(data_length, 8);
            if bytes.is_null() {
                detach(node);
                (*node).linked = false;
                destroy_node(node);
                ok = false;
                break;
            }
            ptr::copy_nonoverlapping(
                snapshot.as_ptr().add(data_start),
                bytes,
                data_length,
            );
            (*node).data = bytes;
            (*node).capacity = data_length;
            (*node).length = data_length;
        }
        *node_ptrs.add(index) = node;
        pos = next;
    }
    if !node_ptrs.is_null() {
        heap::dealloc(node_ptrs as *mut u8);
    }
    if !ok {
        reset_tree_unlocked();
        return false;
    }
    update_peaks_unlocked();
    SNAPSHOT_RESTORES.fetch_add(1, Ordering::Relaxed);
    true
}

/// Discard the saved snapshot buffer and return its heap memory.
pub fn snapshot_discard() -> bool {
    let restore = guard();
    let discarded = unsafe { snapshot_discard_unlocked() };
    unguard(restore);
    discarded
}

/// Validate the directory tree invariants and the mount policy table.  Used
/// by the kernel self-test before and after probing.
pub fn validate() -> bool {
    let restore = guard();
    let result = (|| -> bool {
        unsafe {
            let root = root();
            if (*root).kind != KIND_DIR
                || !(*root).linked
                || (*root).lower
                || !(*root).parent.is_null()
                || !(*root).sibling.is_null()
                || !(*root).all_next.is_null()
                || (*root).name_len != 0
                || (*root).open_refs != 0
                || !(*root).data.is_null()
                || (*root).length != 0
                || (*root).capacity != 0
                || (*root).mode & !MODE_MASK != 0
            {
                return false;
            }

            // Pass 1: node fields and the global live-node list.
            let mut total = 0usize;
            let mut cursor = *all_head();
            while !cursor.is_null() {
                total += 1;
                if total > 65536 || cursor == root {
                    return false;
                }
                if (*cursor).name_len == 0
                    || (*cursor).name_len as usize > MAX_NAME
                    || (*cursor).mode & !MODE_MASK != 0
                    || (*cursor).uid > MAX_ID
                    || (*cursor).gid > MAX_ID
                {
                    return false;
                }
                let name = &(&(*cursor).name)[..(*cursor).name_len as usize];
                if name.contains(&b'/')
                    || name.contains(&0)
                    || name == b"."
                    || name == b".."
                {
                    return false;
                }
                match (*cursor).kind {
                    KIND_FILE => {
                        if (*cursor).length > MAX_FILE_BYTES
                            || (*cursor).capacity > MAX_FILE_BYTES
                            || (*cursor).length > (*cursor).capacity
                            || ((*cursor).capacity == 0) != (*cursor).data.is_null()
                        {
                            return false;
                        }
                        if (*cursor).lower {
                            return false;
                        }
                        if !(*cursor).linked {
                            if !(*cursor).parent.is_null()
                                || !(*cursor).sibling.is_null()
                                || (*cursor).open_refs == 0
                            {
                                return false;
                            }
                        }
                    }
                    KIND_DIR => {
                        if (*cursor).linked {
                            if (*cursor).open_refs != 0
                                || !(*cursor).data.is_null()
                                || (*cursor).length != 0
                                || (*cursor).capacity != 0
                            {
                                return false;
                            }
                        } else {
                            return false;
                        }
                    }
                    _ => return false,
                }
                cursor = (*cursor).all_next;
            }
            let limit = total + 1;

            // Pass 2: linked nodes must hang below the root with canonical
            // paths, lower directories must exist in the read-only initrd, and
            // every linked node must appear exactly once in its parent's list.
            let mut cursor = *all_head();
            while !cursor.is_null() {
                if (*cursor).linked {
                    let parent = (*cursor).parent;
                    if parent.is_null() || (*parent).kind != KIND_DIR {
                        return false;
                    }
                    let mut occurrences = 0usize;
                    let mut steps = 0usize;
                    let mut child = (*parent).child;
                    while !child.is_null() {
                        steps += 1;
                        if steps > limit {
                            return false;
                        }
                        if child == cursor {
                            occurrences += 1;
                        }
                        child = (*child).sibling;
                    }
                    if occurrences != 1 {
                        return false;
                    }
                    let mut buffer = [0u8; MAX_PATH];
                    let Some(length) = node_path(cursor, &mut buffer) else {
                        return false;
                    };
                    let Ok(path) = core::str::from_utf8(&buffer[..length]) else {
                        return false;
                    };
                    if !valid_path(path) {
                        return false;
                    }
                    if (*cursor).lower && !ramfs_is_dir(path) {
                        return false;
                    }
                }
                cursor = (*cursor).all_next;
            }

            // Pass 3: sibling lists of the root and every linked directory
            // are acyclic, contain only linked children of that directory and
            // have no duplicate names.  Empty lower directories are invalid.
            let mut directory = root;
            loop {
                let mut child = (*directory).child;
                let mut steps = 0usize;
                while !child.is_null() {
                    steps += 1;
                    if steps > limit
                        || child == directory
                        || !(*child).linked
                        || (*child).parent != directory
                    {
                        return false;
                    }
                    let child_name = &(&(*child).name)[..(*child).name_len as usize];
                    let mut earlier = (*directory).child;
                    while earlier != child && !earlier.is_null() {
                        let earlier_name =
                            &(&(*earlier).name)[..(*earlier).name_len as usize];
                        if earlier_name == child_name {
                            return false;
                        }
                        earlier = (*earlier).sibling;
                    }
                    if (*child).kind == KIND_DIR
                        && (*child).lower
                        && (*child).child.is_null()
                    {
                        return false;
                    }
                    child = (*child).sibling;
                }
                if directory == root {
                    directory = *all_head();
                } else {
                    directory = (*directory).all_next;
                }
                while !directory.is_null()
                    && !((*directory).linked && (*directory).kind == KIND_DIR)
                {
                    directory = (*directory).all_next;
                }
                if directory.is_null() {
                    break;
                }
            }
            // Pass 4: mount policy table invariants.
            let mut seen_root = false;
            let mut inactive_seen = false;
            let table = mounts();
            for index in 0..MOUNT_MAX {
                let entry = &table[index];
                if !entry.active {
                    inactive_seen = true;
                    continue;
                }
                if inactive_seen {
                    return false;
                }
                let length = entry.path_len as usize;
                if length == 0
                    || length > MAX_PATH
                    || !valid_fstype(entry.fstype)
                    || entry.flags & !MNT_VALID != 0
                    || entry.uid > MAX_ID
                    || entry.gid > MAX_ID
                    || entry.file_mode & !MODE_MASK != 0
                    || entry.dir_mode & !MODE_MASK != 0
                {
                    return false;
                }
                let Ok(path) = core::str::from_utf8(&entry.path[..length]) else {
                    return false;
                };
                if !valid_path(path) {
                    return false;
                }
                if path == "/" {
                    seen_root = true;
                }
                for earlier in 0..index {
                    let other = &table[earlier];
                    if other.active
                        && other.path_len == entry.path_len
                        && mount_path(other) == mount_path(entry)
                    {
                        return false;
                    }
                }
            }
            if !seen_root {
                return false;
            }
            true
        }
    })();
    unguard(restore);
    result
}

fn compose_path(parts: &[&[u8]], buffer: &mut [u8; 320]) -> Option<usize> {
    let mut length = 0usize;
    for part in parts {
        if part.is_empty() {
            return None;
        }
        let end = length.checked_add(1 + part.len())?;
        if end > buffer.len() {
            return None;
        }
        buffer[length] = b'/';
        length += 1;
        buffer[length..end].copy_from_slice(part);
        length = end;
    }
    Some(length)
}

/// Kernel-side Phase 16 checks run as root before the ring-3 probe: metadata
/// and timestamps, permission/mount policy (read-only and noexec), expanded
/// path/name limits, directory invariants and snapshot/restore/discard.  Leaves
/// the overlay empty and the default mount table restored on success.
pub fn run_kernel_selftest() -> bool {
    macro_rules! require {
        ($condition:expr) => {
            if !($condition) {
                return false;
            }
        };
    }
    const LONG64: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    reset();
    mount_reset_defaults();
    require!(validate());
    require!(mount_count() == 3);
    require!(count() == 0 && total_bytes() == 0 && unlinked_count() == 0);
    require!(!snapshot_stats().saved);

    // Default mount policy entries.
    let Some(m0) = mount_get(0) else { return false };
    require!(m0.path_len == 1 && &m0.path[..1] == b"/");
    require!(m0.fstype == FSTYPE_OVERLAY && m0.flags == 0);
    require!(m0.uid == 1000 && m0.gid == 1000 && m0.file_mode == 0o644 && m0.dir_mode == 0o755);
    let Some(m1) = mount_get(1) else { return false };
    require!(m1.path_len == 4 && &m1.path[..4] == b"/tmp");
    require!(m1.fstype == FSTYPE_TMPFS && m1.flags == MNT_NOEXEC);
    require!(m1.uid == 1000 && m1.gid == 1000 && m1.file_mode == 0o666 && m1.dir_mode == 0o777);
    let Some(m2) = mount_get(2) else { return false };
    require!(m2.path_len == 4 && &m2.path[..4] == b"/bin");
    require!(m2.fstype == FSTYPE_INITRD && m2.flags == MNT_RDONLY);
    require!(m2.uid == 0 && m2.gid == 0 && m2.file_mode == 0o555 && m2.dir_mode == 0o755);
    require!(mount_get(3).is_none());

    // Immutable initrd metadata and the implicit root.
    let Some(motd) = stat_path("/etc/motd") else { return false };
    require!(motd.kind == KIND_FILE && motd.source == SOURCE_INITRD);
    require!(motd.mode == 0o444 && motd.uid == 0 && motd.gid == 0 && motd.size > 0);
    require!(motd.created == 0 && motd.modified == 0 && motd.accessed == 0 && motd.open_refs == 0);
    let Some(cat_stat) = stat_path("/bin/nano-cat") else { return false };
    require!(cat_stat.source == SOURCE_INITRD && cat_stat.mode == 0o555 && cat_stat.kind == KIND_FILE);
    let Some(etc_stat) = stat_path("/etc") else { return false };
    require!(etc_stat.source == SOURCE_INITRD && etc_stat.mode == 0o555 && etc_stat.kind == KIND_DIR);
    let Some(root_stat) = stat_path("/") else { return false };
    require!(root_stat.source == SOURCE_TMPFS && root_stat.kind == KIND_DIR);
    require!(root_stat.mode == 0o755 && root_stat.uid == 1000 && root_stat.gid == 1000);
    require!(stat_path("/missing").is_none());
    require!(stat_path("/a/../b").is_none());
    require!(stat_path("relative").is_none());

    // Policy-derived ownership/modes, metadata mutations and timestamps.
    require!(create_dir("/tmp"));
    let Some(meta_handle) = create_file("/tmp/meta") else { return false };
    require!(write_at(meta_handle, 0, b"hello") == Some(5));
    require!(length(meta_handle) == Some(5));
    let Some(meta) = stat_path("/tmp/meta") else { return false };
    require!(meta.kind == KIND_FILE && meta.source == SOURCE_TMPFS);
    require!(meta.mode == 0o666 && meta.uid == 1000 && meta.gid == 1000);
    require!(meta.size == 5 && meta.open_refs == 0);
    let created = meta.created;
    let Some(tmp_stat) = stat_path("/tmp") else { return false };
    require!(tmp_stat.kind == KIND_DIR && tmp_stat.mode == 0o777 && tmp_stat.uid == 1000 && tmp_stat.gid == 1000);
    require!(chmod("/tmp/meta", 0o600));
    let Some(chmod_stat) = stat_path("/tmp/meta") else { return false };
    require!(chmod_stat.mode == 0o600);
    require!(chown("/tmp/meta", 42, 77));
    let Some(chown_stat) = stat_path("/tmp/meta") else { return false };
    require!(chown_stat.uid == 42 && chown_stat.gid == 77 && chown_stat.mode == 0o600);
    require!(utimens("/tmp/meta", 1_700_000_000));
    let Some(time_stat) = stat_path("/tmp/meta") else { return false };
    require!(time_stat.accessed == 1_700_000_000 && time_stat.modified == 1_700_000_000);
    require!(time_stat.created == created);
    require!(!chmod("/tmp/meta", 0o1000));
    require!(stat_path("/tmp/meta").map_or(false, |s| s.mode == 0o600));
    require!(!chmod("/etc/motd", 0o666));
    require!(!chown("/etc/motd", 0, 0));
    require!(!utimens("/etc/motd", 1));
    require!(!chmod("/", 0o700));
    require!(validate());

    // Root policy applies to entries directly under `/`.
    let Some(root_file) = create_file("/root-file") else { return false };
    let Some(root_file_stat) = stat_path("/root-file") else { return false };
    require!(root_file_stat.mode == 0o644 && root_file_stat.uid == 1000 && root_file_stat.gid == 1000);
    require!(unlink("/root-file"));
    require!(stat_path("/root-file").is_none());
    let _ = root_file;

    // Expanded limits: 64-byte components and paths longer than 128 bytes.
    {
        let mut b1 = [0u8; 320];
        let mut b2 = [0u8; 320];
        let mut b3 = [0u8; 320];
        let Some(len) = compose_path(&[b"tmp", LONG64.as_bytes()], &mut b1) else { return false };
        let long_dir = match core::str::from_utf8(&b1[..len]) { Ok(path) => path, Err(_) => return false };
        require!(long_dir.len() == 69);
        require!(create_dir(long_dir));
        let Some(len) = compose_path(&[b"tmp", LONG64.as_bytes(), LONG64.as_bytes()], &mut b2) else { return false };
        let inner_dir = match core::str::from_utf8(&b2[..len]) { Ok(path) => path, Err(_) => return false };
        require!(inner_dir.len() == 134);
        require!(create_dir(inner_dir));
        let Some(len) = compose_path(&[b"tmp", LONG64.as_bytes(), LONG64.as_bytes(), b"file"], &mut b3) else { return false };
        let long_file = match core::str::from_utf8(&b3[..len]) { Ok(path) => path, Err(_) => return false };
        require!(long_file.len() == 139);
        let Some(long_handle) = create_file(long_file) else { return false };
        require!(write_at(long_handle, 0, b"long") == Some(4));
        require!(stat_path(long_file).map_or(false, |s| s.size == 4 && s.mode == 0o666));
        require!(unlink(long_file));
        require!(remove_dir(inner_dir));
        require!(remove_dir(long_dir));
    }

    // A 65-byte component is rejected; a 256-byte path is valid and 257 is not.
    let name65 = [b'b'; 65];
    {
        let mut path_buffer = [0u8; 320];
        let Some(len) = compose_path(&[b"tmp", &name65], &mut path_buffer) else { return false };
        let long_name_path = match core::str::from_utf8(&path_buffer[..len]) { Ok(path) => path, Err(_) => return false };
        require!(long_name_path.len() == 70);
        require!(!create_dir(long_name_path));
        require!(!valid_path(long_name_path));
    }
    let c63 = &LONG64.as_bytes()[..63];
    let c64 = LONG64.as_bytes();
    {
        let mut path_buffer = [0u8; 320];
        let Some(len) = compose_path(&[c63, c63, c63, c63], &mut path_buffer) else { return false };
        require!(len == 256);
        let max_path = match core::str::from_utf8(&path_buffer[..len]) { Ok(path) => path, Err(_) => return false };
        require!(valid_path(max_path));
        let Some(len) = compose_path(&[c63, c63, c63, c64], &mut path_buffer) else { return false };
        require!(len == 257);
        let over_path = match core::str::from_utf8(&path_buffer[..len]) { Ok(path) => path, Err(_) => return false };
        require!(!valid_path(over_path));
        require!(!create_dir(over_path));
    }

    // Custom mount policy entry applies when the directory and file are made.
    require!(mount_apply(0, FSTYPE_TMPFS, 0, 1000, 1000, 0o640, 0o750, "/data"));
    require!(validate());
    require!(mount_count() == 4);
    require!(create_dir("/data"));
    let Some(data_dir) = stat_path("/data") else { return false };
    require!(data_dir.mode == 0o750 && data_dir.uid == 1000 && data_dir.gid == 1000);
    let Some(_data_file) = create_file("/data/f") else { return false };
    let Some(data_file) = stat_path("/data/f") else { return false };
    require!(data_file.mode == 0o640 && data_file.uid == 1000 && data_file.gid == 1000);
    require!(unlink("/data/f"));
    require!(remove_dir("/data"));
    require!(mount_apply(1, FSTYPE_TMPFS, 0, 0, 0, 0, 0, "/data"));
    require!(validate());
    require!(mount_count() == 3);

    // Read-only policy blocks creation, writes, truncate, chmod, utimens and
    // rename while reads remain available.
    require!(create_dir("/ro"));
    let Some(keep) = create_file("/ro/keep") else { return false };
    require!(write_at(keep, 0, b"keep") == Some(4));
    require!(mount_apply(0, FSTYPE_TMPFS, MNT_RDONLY, 1000, 1000, 0o444, 0o555, "/ro"));
    require!(path_readonly("/ro") && path_readonly("/ro/keep"));
    require!(path_flags("/ro/keep") == Some(MNT_RDONLY));
    require!(create_file("/ro/new").is_none());
    require!(!create_dir("/ro/sub"));
    require!(!unlink("/ro/keep"));
    require!(write_at(keep, 0, b"x").is_none());
    require!(!truncate(keep));
    require!(!chmod("/ro/keep", 0o600));
    require!(!utimens("/ro/keep", 123));
    require!(stat_path("/ro/keep").map_or(false, |s| s.size == 4 && s.mode == 0o644));
    require!(!rename("/ro/keep", "/tmp/ro-moved"));
    require!(mount_apply(1, FSTYPE_TMPFS, 0, 0, 0, 0, 0, "/ro"));
    require!(unlink("/ro/keep"));
    require!(remove_dir("/ro"));

    // noexec policy is visible through path flags and can be toggled on /bin.
    require!(path_noexec("/tmp/x"));
    require!(path_flags("/tmp/x") == Some(MNT_NOEXEC));
    require!(!path_noexec("/bin/nano-cat"));
    require!(mount_apply(0, FSTYPE_INITRD, MNT_RDONLY | MNT_NOEXEC, 0, 0, 0o555, 0o755, "/bin"));
    require!(path_noexec("/bin/nano-cat") && path_noexec("/bin"));
    require!(mount_count() == 3);
    mount_reset_defaults();
    require!(!path_noexec("/bin/nano-cat"));
    require!(validate());

    // Invalid mount requests are rejected without changing the table.
    require!(!mount_apply(0, 9, 0, 0, 0, 0o644, 0o755, "/bad"));
    require!(!mount_apply(0, FSTYPE_TMPFS, 0x80, 0, 0, 0o644, 0o755, "/bad"));
    require!(!mount_apply(0, FSTYPE_TMPFS, 0, MAX_ID + 1, 0, 0o644, 0o755, "/bad"));
    require!(!mount_apply(0, FSTYPE_TMPFS, 0, 0, 0, 0o1000, 0o755, "/bad"));
    require!(!mount_apply(0, FSTYPE_TMPFS, 0, 0, 0, 0o644, 0o755, "relative"));
    require!(!mount_apply(0, FSTYPE_TMPFS, 0, 0, 0, 0o644, 0o755, "/a/../b"));
    require!(!mount_apply(2, FSTYPE_TMPFS, 0, 0, 0, 0o644, 0o755, "/bad"));
    require!(!mount_apply(1, 0, 0, 0, 0, 0, 0, "/"));
    require!(!mount_apply(1, 0, 0, 0, 0, 0, 0, "/missing"));
    require!(mount_count() == 3 && validate());

    // Snapshot/restore preserves names, data, metadata, timestamps and modes.
    let Some(saved) = snapshot_save() else { return false };
    let snap = snapshot_stats();
    require!(snap.saved && snap.length == saved && saved > SNAPSHOT_HEADER);
    require!(validate());
    let Some(after) = create_file("/tmp/after") else { return false };
    require!(write_at(after, 0, b"new") == Some(3));
    require!(unlink("/tmp/meta"));
    require!(create_dir("/tmp/extra"));
    let Some(_top) = create_file("/top") else { return false };
    require!(chmod("/tmp", 0o700));
    require!(snapshot_restore());
    require!(validate());
    require!(stat_path("/tmp/after").is_none());
    require!(stat_path("/tmp/extra").is_none());
    require!(stat_path("/top").is_none());
    let Some(restored) = stat_path("/tmp/meta") else { return false };
    require!(restored.kind == KIND_FILE && restored.mode == 0o600 && restored.uid == 42 && restored.gid == 77);
    require!(restored.size == 5 && restored.accessed == 1_700_000_000 && restored.modified == 1_700_000_000);
    let Some(restored_tmp) = stat_path("/tmp") else { return false };
    require!(restored_tmp.mode == 0o777 && restored_tmp.uid == 1000);
    let Some(restored_handle) = find_file("/tmp/meta") else { return false };
    require!(bytes(restored_handle) == Some(&b"hello"[..]));
    let restores_before = snapshot_stats().restores;

    // An open descriptor blocks restore; closing it makes restore possible
    // again and the snapshot remains reusable.
    require!(retain(restored_handle));
    require!(stat_path("/tmp/meta").map_or(false, |s| s.open_refs == 1));
    require!(!snapshot_restore());
    require!(release(restored_handle));
    require!(snapshot_restore());
    require!(validate());
    require!(snapshot_stats().restores == restores_before + 1);

    // Discard frees the snapshot buffer; restore/discard then fail cleanly.
    require!(snapshot_discard());
    let discarded = snapshot_stats();
    require!(!discarded.saved && discarded.length == 0);
    require!(!snapshot_restore());
    require!(!snapshot_discard());

    // Clean up and leave default policy plus an empty, valid overlay.
    require!(unlink("/tmp/meta"));
    require!(remove_dir("/tmp"));
    require!(validate());
    require!(count() == 0 && total_bytes() == 0 && unlinked_count() == 0);
    require!(mount_count() == 3);
    require!(!snapshot_stats().saved);
    true
}

/// Print heap-backed overlay totals, mount policy and snapshot bookkeeping for
/// the `tmpfs` shell command.
pub fn print_status() {
    let restore = guard();
    let stats = stats_unlocked();
    let peaks_nodes = PEAK_NODES.load(Ordering::Relaxed);
    let peaks_capacity = PEAK_CAPACITY.load(Ordering::Relaxed);
    let grows = DATA_GROWS.load(Ordering::Relaxed);
    let mounts_count = mounts().iter().filter(|entry| entry.active).count();
    let snapshot_saved = !unsafe { SNAPSHOT_DATA.is_null() };
    let snapshot_length = unsafe { SNAPSHOT_LENGTH };
    let saves = SNAPSHOT_SAVES.load(Ordering::Relaxed);
    let restores = SNAPSHOT_RESTORES.load(Ordering::Relaxed);
    let discards = SNAPSHOT_DISCARDS.load(Ordering::Relaxed);
    unguard(restore);

    let entries = stats.directories + stats.files + stats.unlinked;
    println!();
    println!("Writable tmpfs (heap-backed overlay; read-only initrd stays immutable)");
    println!("------------------------------------------------------------");
    println!(
        "  Total: {} entries ({} dirs, {} files, {} unlinked-open), {} bytes; heap {} nodes, {} B capacity",
        entries,
        stats.directories,
        stats.files,
        stats.unlinked,
        stats.bytes,
        stats.nodes,
        stats.capacity
    );
    println!(
        "  Limits      : path <= {} B, component <= {} B, file <= {} B, mode mask 0777, ids <= {}",
        MAX_PATH, MAX_NAME, MAX_FILE_BYTES, MAX_ID
    );
    println!(
        "  Mounts      : {} active policy entries, longest-prefix matching (run 'mounts')",
        mounts_count
    );
    println!(
        "  Peaks       : {} nodes, {} B capacity; {} data growths",
        peaks_nodes, peaks_capacity, grows
    );
    println!(
        "  Snapshot    : {} ({} bytes), {} saved, {} restored, {} discarded",
        if snapshot_saved { "present" } else { "none" },
        snapshot_length,
        saves,
        restores,
        discards
    );
}

// __APPEND__
