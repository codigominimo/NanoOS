//! Embedded read-only ramfs / initrd.
//!
//! The kernel embeds three ring-3 executables (`nano-user`, `nano-helper`,
//! `nano-cat`) and two small text files (`/etc/motd`, `/etc/version`) in a
//! fixed read-only catalog.  Paths are flat byte strings with no directory
//! objects or allocation: every entry points straight at a static byte slice.
//!
//! The catalog is shared by:
//!
//! * `SYS_SPAWN` (program ids 0, 1, 2 map to the three `/bin` entries),
//! * `SYS_SPAWN_PATH` (spawn any executable entry by path),
//! * `SYS_OPEN`/`SYS_READ`/`SYS_CLOSE` (read the catalog entries from ring 3),
//! * the `ramfs` shell command and the self-test.
//!
//! Files are immutable; there is no create, write, unlink or mount support.

use crate::println;

/// One immutable initrd file.
#[derive(Clone, Copy)]
pub struct File {
    /// Full absolute path, for example `/bin/nano-cat`.
    pub path: &'static str,
    /// Short task name used when the file is spawned.
    pub name: &'static str,
    /// Static file contents.
    pub data: &'static [u8],
    /// Whether the file is an ELF executable accepted by `spawn`.
    pub executable: bool,
}

static USER_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nano-user.elf"));
static HELPER_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nano-helper.elf"));
static CAT_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nano-cat.elf"));

static MOTD: &[u8] = b"Nano OS 0.30.0 initrd (ramfs): 5 files, 3 executables\n";
static VERSION_FILE: &[u8] = b"0.30.0\n";

static FILES: [File; 5] = [
    File {
        path: "/bin/nano-user",
        name: "nano-user",
        data: USER_ELF,
        executable: true,
    },
    File {
        path: "/bin/nano-helper",
        name: "nano-helper",
        data: HELPER_ELF,
        executable: true,
    },
    File {
        path: "/bin/nano-cat",
        name: "nano-cat",
        data: CAT_ELF,
        executable: true,
    },
    File {
        path: "/etc/motd",
        name: "motd",
        data: MOTD,
        executable: false,
    },
    File {
        path: "/etc/version",
        name: "version",
        data: VERSION_FILE,
        executable: false,
    },
];

/// All initrd entries in catalog order.
pub fn catalog() -> &'static [File] {
    &FILES
}

/// Look up an exact path (case-sensitive, leading slash required).
pub fn lookup(path: &str) -> Option<&'static File> {
    FILES.iter().find(|file| file.path == path)
}

/// Locate a catalog entry by index if it is an executable.
pub fn executable_at(index: u8) -> Option<&'static File> {
    let file = FILES.get(index as usize)?;
    if file.executable {
        Some(file)
    } else {
        None
    }
}

/// Total size of all files in bytes.
pub fn total_bytes() -> usize {
    FILES.iter().map(|file| file.data.len()).sum()
}

/// Count of executable files.
pub fn executable_count() -> usize {
    FILES.iter().filter(|file| file.executable).count()
}

/// Kernel-side catalog sanity check used by the filesystem self-test.
pub fn validate() -> bool {
    if FILES.len() != 5 || executable_count() != 3 {
        return false;
    }
    if lookup("/bin/nano-user").map_or(true, |file| !file.executable || file.data.is_empty())
        || lookup("/bin/nano-helper").map_or(true, |file| !file.executable || file.data.is_empty())
        || lookup("/bin/nano-cat").map_or(true, |file| !file.executable || file.data.is_empty())
        || lookup("/etc/motd")
            .map_or(true, |file| file.executable || !file.data.starts_with(b"Nano OS 0.30.0"))
        || lookup("/etc/version").map_or(true, |file| file.executable || file.data != b"0.30.0\n")
        || lookup("/bin/missing").is_some()
        || lookup("/etc").is_some()
    {
        return false;
    }
    for (index, file) in FILES.iter().enumerate() {
        if file.path.is_empty()
            || !file.path.starts_with('/')
            || file.name.is_empty()
            || file.data.is_empty()
            || FILES
                .iter()
                .enumerate()
                .any(|(other, entry)| other != index && entry.path == file.path)
        {
            return false;
        }
    }
    true
}

/// Print the initrd catalog for the `ramfs` shell command.
pub fn print_status() {
    println!();
    println!("Initrd ramfs (read-only embedded files)");
    println!("------------------------------------------------------------");
    println!("  {:<18}  {:<5}  {:>8}", "Path", "Kind", "Bytes");
    for file in FILES.iter() {
        println!(
            "  {:<18}  {:<5}  {:>8}",
            file.path,
            if file.executable { "exec" } else { "file" },
            file.data.len()
        );
    }
    println!(
        "  Total: {} files, {} executables, {} bytes; immutable, no directories or allocation",
        FILES.len(),
        executable_count(),
        total_bytes()
    );
}
