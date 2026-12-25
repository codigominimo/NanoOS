//! Minimal second ring-3 program embedded alongside `nano-user`.
//!
//! The kernel selects an embedded ELF by program identifier in system call 8
//! (`spawn`): 0 is `nano-user`, 1 is this helper.  The helper checks its
//! startup vectors, read-only `.rodata` and writable `.data` pages from ring
//! 3, prints one line and exits with status 3 so the parent can verify both
//! the program selection and the exit status.  When spawned through `spawnv`
//! with extra arguments (`run one two`) it also validates and echoes its
//! `argv` and environment.  With the single extra argument `unlinked` it
//! creates and unlinks `/exit-open`, writes to it and exits with status 8
//! while the descriptor is still open so the kernel can verify that task-exit
//! descriptor cleanup frees an open-unlinked inode and its data.  The Phase
//! 19 `execprobe` mode (reached via `exec` from a forked `nano-cat`) checks the
//! preserved PID, exec argument, fresh startup vectors, closed close-on-exec
//! descriptor and surviving shared descriptor offset.  Phase 20 `pipeclosed`
//! verifies both `PIPE_CLOEXEC` pipe ends were skipped by `spawn`, while
//! `inherit pipewrite` delays, writes five bytes to an inherited pipe writer
//! and exits so the parent sees data followed by EOF.

#![no_std]
#![no_main]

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

mod runtime;

use runtime::*;

#[used]
static RODATA_MAGIC: u32 = 0x1357_2468;
static mut DATA_WORD: u32 = 0;

fn expected_arch() -> &'static [u8] {
    if cfg!(target_arch = "x86_64") {
        b"x86-64"
    } else {
        b"i686"
    }
}

fn parse_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes.len() > 20 {
        return None;
    }
    let mut value = 0u64;
    for &byte in bytes {
        if !(b'0'..=b'9').contains(&byte) {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((byte - b'0') as u64)?;
    }
    Some(value)
}

#[no_mangle]
pub extern "C" fn user_main(start: *const usize) -> ! {
    let startup = unsafe { Startup::from_stack(start) };
    let env_ok = startup.env_count() == 4
        && startup.env_get(b"OS") == Some(&b"Nano OS"[..])
        && startup.env_get(b"VERSION") == Some(&b"0.26.0"[..])
        && startup.env_get(b"PATH") == Some(&b"/bin"[..])
        && startup.env_get(b"ARCH") == Some(expected_arch())
        && startup.env_get(b"MISSING").is_none();
    if startup.argc() < 1
        || startup.arg(0) != Some(&b"/bin/nano-helper"[..])
        || !env_ok
    {
        write_str("  [helper] startup stack vectors FAILED\r\n");
        syscall3(SYS_EXIT, 4, 0, 0);
        loop {}
    }

    let magic = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(RODATA_MAGIC)) };
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!(DATA_WORD), magic);
    }
    let loaded = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(DATA_WORD)) };
    if magic != 0x1357_2468 || loaded != magic {
        write_str("  [helper] rodata/data access FAILED\r\n");
        syscall3(SYS_EXIT, 4, 0, 0);
        loop {}
    }

    if startup.argc() == 2 && startup.arg(1) == Some(&b"unlinked"[..]) {
        let path = b"/exit-open";
        let fd = open(O_WRONLY | O_CREAT | O_TRUNC, path);
        if fd < 3 {
            write_str("  [helper] unlinked probe create FAILED\r\n");
            syscall3(SYS_EXIT, 4, 0, 0);
            loop {}
        }
        let wrote = write(fd as u64, b"linger");
        let unlinked = unlink(path);
        if wrote != 6 || unlinked != 0 {
            write_str("  [helper] unlinked probe write/unlink FAILED\r\n");
            syscall3(SYS_EXIT, 4, 0, 0);
            loop {}
        }
        // Exit with the descriptor deliberately still open; the kernel task
        // teardown must close it and free the unlinked inode.
        syscall3(SYS_EXIT, 8, 0, 0);
        loop {}
    }

    // Phase 20 `PIPE_CLOEXEC` probe: both inherited pipe ends at fds 3 and 4
    // must have been skipped by the spawn, so all descriptor operations fail.
    if startup.argc() == 2 && startup.arg(1) == Some(&b"pipeclosed"[..]) {
        let mut byte = [0u8; 1];
        let ok = fcntl(3, F_GETFD, 0) == -1
            && fcntl(4, F_GETFD, 0) == -1
            && fcntl(3, F_GETFL, 0) == -1
            && fcntl(4, F_GETFL, 0) == -1
            && read(3, &mut byte) == -1
            && write(4, b"x") == -1;
        if !ok {
            write_str("  [helper] pipe cloexec probe FAILED\r\n");
            syscall3(SYS_EXIT, 4, 0, 0);
            loop {}
        }
        syscall3(SYS_EXIT, 3, 0, 0);
        loop {}
    }

    // Phase 20 `exec` probe: the parent forked, opened and marked a
    // close-on-exec descriptor, then replaced this image with the helper.  The
    // startup frame, argv and environment must be the new ELF's, the task PID
    // must equal the PID the child passed in, the legacy argument word comes
    // from exec's third argument, the close-on-exec descriptor must be gone
    // and the kept descriptor must survive at the shared offset left at 2.
    if startup.argc() >= 2 && startup.arg(1) == Some(&b"execprobe"[..]) {
        let expected_pid = startup.arg(2).and_then(parse_u64);
        let closed_fd = startup.arg(3).and_then(parse_u64);
        let kept_fd = startup.arg(4).and_then(parse_u64);
        let mut denied = [0u8; 1];
        let mut buffer = [0u8; 8];
        let ok = startup.argc() == 5
            && expected_pid.is_some()
            && closed_fd.is_some()
            && kept_fd.is_some()
            && syscall3(SYS_GETPID, 0, 0, 0) == expected_pid.unwrap_or(0) as i64
            && syscall3(SYS_ARG, 0, 0, 0) == 4242
            && fcntl(closed_fd.unwrap_or(0), F_GETFD, 0) == -1
            && fcntl(closed_fd.unwrap_or(0), F_GETFL, 0) == -1
            && read(closed_fd.unwrap_or(0), &mut denied) == -1
            && write(closed_fd.unwrap_or(0), b"X") == -1
            && fcntl(kept_fd.unwrap_or(0), F_GETFD, 0) == 0
            && fcntl(kept_fd.unwrap_or(0), F_GETFL, 0) == O_RDWR as i64
            && read(kept_fd.unwrap_or(0), &mut buffer[..2]) == 2
            && &buffer[..2] == b"cd"
            && seek(kept_fd.unwrap_or(0), 0, SEEK_CUR) == 4;
        if !ok {
            write_str("  [helper] exec probe FAILED\r\n");
            syscall3(SYS_EXIT, 4, 0, 0);
            loop {}
        }
        write_str("  [helper] exec probe: pid, arg, startup vectors, cloexec close and shared kept offset ok\r\n");
        syscall3(SYS_EXIT, 10, 0, 0);
        loop {}
    }

    // Phase 18 inherited-descriptor probes.  The parent spawns this program
    // via spawnv with the descriptor number(s) it opened; the descriptors
    // arrive at the same fd numbers sharing the parent's description.
    if startup.argc() >= 4 && startup.arg(1) == Some(&b"inherit"[..]) {
        let mode = startup.arg(2).unwrap_or(b"");
        let Some(fd) = startup.arg(3).and_then(parse_u64) else {
            write_str("  [helper] inherit: bad fd argument\r\n");
            syscall3(SYS_EXIT, 4, 0, 0);
            loop {}
        };
        let mut buffer = [0u8; 8];
        let ok = if mode == b"shared" && startup.argc() == 4 {
            // The parent left its shared offset at 6 and the file reads
            // "abcdef": seek/read/write move the common offset to 6 again and
            // turn the file into "abcdXY".
            seek(fd, 2, SEEK_SET) == 2
                && read(fd, &mut buffer[..2]) == 2
                && &buffer[..2] == b"cd"
                && write(fd, b"XY") == 2
        } else if mode == b"unlinked" && startup.argc() == 4 {
            // The parent unlinked the path and closed its own descriptor
            // after spawning us: the shared description keeps the inode alive
            // and its offset is still at the end of "ghost".
            read(fd, &mut buffer[..1]) == 0
                && seek(fd, 0, SEEK_SET) == 0
                && read(fd, &mut buffer[..5]) == 5
                && &buffer[..5] == b"ghost"
                && write(fd, b"alive") == 5
        } else if mode == b"pipewrite" && startup.argc() == 4 {
            // Phase 20 spawn-inherited pipe writer: delay so the parent blocks
            // in read, write five bytes to the inherited write end and exit so
            // task-exit descriptor cleanup closes the last writer (EOF).
            syscall3(SYS_SLEEP, 5, 0, 0) == 0 && write(fd, b"spawn") == 5
        } else if mode == b"cloexec" && startup.argc() == 5 {
            let closed_fd = match startup.arg(4).and_then(parse_u64) {
                Some(value) => value,
                None => {
                    write_str("  [helper] inherit: bad second fd\r\n");
                    syscall3(SYS_EXIT, 4, 0, 0);
                    loop {}
                }
            };
            let mut denied = [0u8; 1];
            fcntl(fd, F_GETFD, 0) == 0
                && seek(fd, 0, SEEK_SET) == 0
                && read(fd, &mut buffer[..4]) == 4
                && &buffer[..4] == b"open"
                && fcntl(closed_fd, F_GETFD, 0) == -1
                && read(closed_fd, &mut denied) == -1
        } else {
            false
        };
        if !ok {
            write_str("  [helper] inherited descriptor check FAILED\r\n");
            syscall3(SYS_EXIT, 4, 0, 0);
            loop {}
        }
        syscall3(SYS_EXIT, 3, 0, 0);
        loop {}
    }

    if startup.argc() > 1 {
        let args_ok = startup.argc() == 4
            && startup.arg(1) == Some(&b"run"[..])
            && startup.arg(2) == Some(&b"one"[..])
            && startup.arg(3) == Some(&b"two"[..]);
        write_str("  [helper] argv: argc=");
        write_u64(startup.argc() as u64);
        for index in 0..startup.argc() {
            write_str(" ");
            write_bytes(startup.arg(index).unwrap_or(b"?"));
        }
        write_str("\r\n");
        write_str("  [helper] env: OS=");
        write_bytes(startup.env_get(b"OS").unwrap_or(b"?"));
        write_str(" VERSION=");
        write_bytes(startup.env_get(b"VERSION").unwrap_or(b"?"));
        write_str(" PATH=");
        write_bytes(startup.env_get(b"PATH").unwrap_or(b"?"));
        write_str(" ARCH=");
        write_bytes(startup.env_get(b"ARCH").unwrap_or(b"?"));
        write_str("\r\n");
        if !args_ok {
            write_str("  [helper] argv/env validation FAILED\r\n");
            syscall3(SYS_EXIT, 4, 0, 0);
            loop {}
        }
    }

    write_str("  [helper] ring-3 helper program (id 1), rodata/data ok\r\n");
    syscall3(SYS_EXIT, 3, 0, 0);
    loop {}
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    syscall3(SYS_WRITE, 2, b"helper panic\r\n".as_ptr() as u64, 15);
    syscall3(SYS_EXIT, 1, 0, 0);
    loop {}
}
