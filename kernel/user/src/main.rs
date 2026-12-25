//! Minimal Nano OS ring-3 program, loaded from the kernel's embedded initrd.
//!
//! It runs with CPL 3 and reaches the kernel only through `int 0x80`.  The
//! program prints a short banner and a few values obtained from syscalls, then
//! exits with status 0.  The kernel's self-test checks the exit status and the
//! syscall counters.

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

/// Read-only probe word: lives in the R-only `.rodata` PT_LOAD segment.
#[used]
static PROTECTED_RODATA: u64 = 0x1122_3344_5566_7788;

/// NX probe target: lives in the RW `.data` PT_LOAD segment.  On CPUs with NX
/// enabled this page is mapped without execute permission.
static mut NX_DATA_TARGET: [u8; 16] = [0xC3; 16];

/// Explicit unmapped guard page immediately below the four-page user stack.
const STACK_GUARD_PAGE: usize = 0x201f_a000;

fn write_usize(value: usize) {
    write_u64(value as u64);
}

fn expected_arch() -> &'static [u8] {
    if cfg!(target_arch = "x86_64") {
        b"x86-64"
    } else {
        b"i686"
    }
}

#[no_mangle]
pub extern "C" fn user_main(start: *const usize) -> ! {
    let startup = unsafe { Startup::from_stack(start) };
    if startup.argc() != 1
        || startup.arg(0) != Some(&b"/bin/nano-user"[..])
        || startup.env_count() != 4
        || startup.env_get(b"OS") != Some(&b"Nano OS"[..])
        || startup.env_get(b"VERSION") != Some(&b"0.23.0"[..])
        || startup.env_get(b"PATH") != Some(&b"/bin"[..])
        || startup.env_get(b"ARCH") != Some(expected_arch())
        || startup.env_get(b"MISSING").is_some()
    {
        write_str("  [user] startup stack vectors mismatch\r\n");
        exit(1);
    }

    // Protection probes: each mode attempts one operation the user page-table
    // permissions must reject.  The kernel's protection self-test spawns these
    // tasks and verifies the resulting ring-3 page fault.
    let mode = syscall3(SYS_ARG, 0, 0, 0);
    if mode == 3 {
        write_str("  [user] protect: writing read-only rodata\r\n");
        unsafe {
            core::ptr::write_volatile(core::ptr::addr_of!(PROTECTED_RODATA) as *mut u64, 0);
        }
        write_str("  [user] protect: rodata write was not blocked\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
        loop {}
    }
    if mode == 4 {
        write_str("  [user] protect: reading stack guard page\r\n");
        let byte = unsafe { core::ptr::read_volatile(STACK_GUARD_PAGE as *const u8) };
        let _ = byte;
        write_str("  [user] protect: guard page read was not blocked\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
        loop {}
    }
    if mode == 5 {
        write_str("  [user] protect: executing NX data page\r\n");
        let target = core::ptr::addr_of!(NX_DATA_TARGET) as *const u8;
        let function: extern "C" fn() = unsafe { core::mem::transmute(target) };
        function();
        write_str("  [user] protect: NX data execution was not blocked\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
        loop {}
    }

    // Orphan-parent mode: spawn a child and exit immediately without waiting,
    // so the kernel reparents and later reaps the child as an orphan zombie.
    if mode == 2 {
        write_str("  [user] orphan parent: spawning child and exiting without wait\r\n");
        let child = syscall3(SYS_SPAWN, 0, 0, 0);
        if child <= 0 {
            write_str("  [user] orphan parent: spawn failed\r\n");
            syscall3(SYS_EXIT, 1, 0, 0);
        }
        write_str("  [user] orphan parent: child pid=");
        write_i64(child);
        write_str(" exiting with code 9\r\n");
        syscall3(SYS_EXIT, 9, 0, 0);
        loop {}
    }

    // A child spawned by system call 8 receives arg = 1 and exits with a
    // distinct status so the parent can prove wait/reap returned it.
    if syscall3(SYS_ARG, 0, 0, 0) == 1 {
        write_str("  [user] child entered: arg=1\r\n");
        let child_pid = syscall3(SYS_GETPID, 0, 0, 0);
        write_str("  [user] child pid=");
        write_i64(child_pid);
        write_str(", exiting with code 7\r\n");
        syscall3(SYS_EXIT, 7, 0, 0);
        loop {}
    }

    write_str("  [user] ring-3 program entered via ELF initrd\r\n");
    let pid = syscall3(SYS_GETPID, 0, 0, 0);
    write_str("  [user] pid=");
    write_usize(pid.max(0) as usize);
    write_str(" syscall ABI int 0x80\r\n");

    let before = syscall3(SYS_UPTIME, 0, 0, 0);
    syscall3(SYS_YIELD, 0, 0, 0);
    syscall3(SYS_SLEEP, 20, 0, 0);
    let after = syscall3(SYS_UPTIME, 0, 0, 0);
    write_str("  [user] slept ");
    write_usize(after.saturating_sub(before) as usize);
    write_str(" ticks\r\n");

    // Negative checks: the kernel must reject a kernel-space pointer, a buffer
    // outside the user window and an unknown service number.
    let kernel_pointer = syscall3(SYS_WRITE, 1, 0x0010_0000, 16);
    let outside_window = syscall3(SYS_WRITE, 1, 0x2020_0000, 4);
    let bad_program = syscall3(SYS_SPAWN, 99, 0, 0);
    let unknown_call = syscall3(99, 0, 0, 0);
    let rejected = kernel_pointer == -1
        && outside_window == -1
        && bad_program == -1
        && unknown_call == -1;
    write_str("  [user] invalid pointers/syscall rejected: ");
    if rejected {
        write_str("yes, exiting with code 0\r\n");
    } else {
        write_str("NO, exiting with code 1\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }

    // The kernel spawns a dedicated fault-test task for this program.  For a
    // normal run the probe returns 0 and the program exits cleanly; for the
    // fault-test task it reads unmapped address 0x20200000, raising #PF in
    // ring 3 with CR2 equal to that address.
    if syscall3(SYS_FAULT_PROBE, 0, 0, 0) == 1 {
        write_str("  [user] fault test: dereferencing address 0x20200000 in ring 3\r\n");
        unsafe {
            let byte = core::ptr::read_volatile(0x2020_0000usize as *const u8);
            let _ = byte;
        }
        write_str("  [user] fault test: no fault raised\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }

    // Wall-clock service: correlated RTC time as seconds since 2000-01-01.
    let seconds = syscall3(SYS_CLOCK, 0, 0, 0);
    write_str("  [user] clock service: seconds since 2000 = ");
    write_i64(seconds);
    write_str("\r\n");
    if seconds < 0 {
        syscall3(SYS_EXIT, 1, 0, 0);
    }

    let millis = syscall3(SYS_CLOCK_MS, 0, 0, 0);
    write_str("  [user] clock_ms service: milliseconds since 2000 = ");
    write_i64(millis);
    write_str("\r\n");
    if millis < 0 {
        syscall3(SYS_EXIT, 1, 0, 0);
    }

    // Read an initrd text file through open/read/close and check EOF.
    let motd_path = b"/etc/motd";
    let fd = syscall3(
        SYS_OPEN,
        0,
        motd_path.as_ptr() as u64,
        motd_path.len() as u64,
    );
    if fd < 3 {
        write_str("  [user] open /etc/motd failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let mut file_buffer = [0u8; 160];
    let count = syscall3(
        SYS_READ,
        fd as u64,
        file_buffer.as_mut_ptr() as u64,
        file_buffer.len() as u64,
    );
    if count <= 0 || count as usize >= file_buffer.len() {
        write_str("  [user] read /etc/motd failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let file_length = count as usize;
    let prefix = b"Nano OS 0.23.0 initrd";
    if file_length < prefix.len() || !file_buffer[..file_length].starts_with(prefix) {
        write_str("  [user] unexpected /etc/motd contents\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let eof = syscall3(SYS_READ, fd as u64, file_buffer.as_mut_ptr() as u64, 8);
    let closed = syscall3(SYS_CLOSE, fd as u64, 0, 0);
    if eof != 0 || closed != 0 {
        write_str("  [user] read EOF or close failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    write_str("  [user] /etc/motd: ");
    write_bytes(&file_buffer[..file_length]);

    // Negative file and named-spawn checks.
    let missing_path = b"/bin/missing";
    let open_missing = syscall3(
        SYS_OPEN,
        0,
        missing_path.as_ptr() as u64,
        missing_path.len() as u64,
    );
    let bad_flags = syscall3(
        SYS_OPEN,
        1,
        motd_path.as_ptr() as u64,
        motd_path.len() as u64,
    );
    let bad_read = syscall3(SYS_READ, 99, 0, 0);
    let bad_close = syscall3(SYS_CLOSE, 99, 0, 0);
    let bad_seek = syscall3(SYS_SEEK, fd as u64, 0, 0);
    let unlink_initrd = syscall3(
        SYS_UNLINK,
        motd_path.as_ptr() as u64,
        motd_path.len() as u64,
        0,
    );
    let open_missing_tmp = syscall3(
        SYS_OPEN,
        0,
        missing_path.as_ptr() as u64,
        missing_path.len() as u64,
    );
    let bad_spawn_path = syscall3(
        SYS_SPAWN_PATH,
        missing_path.as_ptr() as u64,
        missing_path.len() as u64,
        0,
    );
    if open_missing != -1
        || bad_flags != -1
        || bad_read != -1
        || bad_close != -1
        || bad_seek != -1
        || unlink_initrd != -1
        || open_missing_tmp != -1
        || bad_spawn_path != -1
    {
        write_str("  [user] invalid file or spawn_path operation was accepted\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }

    // Grow the private user heap by three pages, verify zero fill, write a
    // cross-page pattern, reject an out-of-range growth, then shrink the heap
    // and regrow a page to prove frames are released and re-zeroed.
    let heap_base = syscall3(SYS_BRK, 0, 0, 0);
    if heap_base <= 0 || (heap_base as u64 & 0xfff) != 0 {
        write_str("  [user] brk query failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let heap_target = heap_base as u64 + 3 * 4096;
    let grown = syscall3(SYS_BRK, heap_target, 0, 0);
    if grown != heap_target as i64 {
        write_str("  [user] brk grow failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let base_address = heap_base as usize;
    let offsets = [0usize, 4096, 8192];
    let patterns = [0xA5u8, 0x5Au8, 0xC3u8];
    for index in 0..3 {
        let pointer = (base_address + offsets[index]) as *const u8;
        if unsafe { core::ptr::read_volatile(pointer) } != 0 {
            write_str("  [user] new heap page was not zeroed\r\n");
            syscall3(SYS_EXIT, 1, 0, 0);
        }
    }
    for index in 0..3 {
        let pointer = (base_address + offsets[index]) as *mut u8;
        unsafe {
            core::ptr::write_volatile(pointer, patterns[index]);
        }
    }
    let last_byte = (heap_target - 1) as *mut u8;
    unsafe {
        core::ptr::write_volatile(last_byte, 0x3C);
    }
    for index in 0..3 {
        let pointer = (base_address + offsets[index]) as *const u8;
        if unsafe { core::ptr::read_volatile(pointer) } != patterns[index] {
            write_str("  [user] heap pattern mismatch\r\n");
            syscall3(SYS_EXIT, 1, 0, 0);
        }
    }
    if unsafe { core::ptr::read_volatile(last_byte) } != 0x3C {
        write_str("  [user] heap last byte mismatch\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let too_far = syscall3(SYS_BRK, heap_base as u64 + 4 * 1024 * 1024, 0, 0);
    let shrink = syscall3(SYS_BRK, heap_base as u64, 0, 0);
    if too_far != -1 || shrink != heap_base {
        write_str("  [user] out-of-range brk accepted or shrink failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let regrow = syscall3(SYS_BRK, heap_base as u64 + 4096, 0, 0);
    let regrown = unsafe { core::ptr::read_volatile(base_address as *const u8) };
    if regrow != heap_base + 4096 || regrown != 0 {
        write_str("  [user] brk regrow after shrink failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    if syscall3(SYS_BRK, heap_base as u64, 0, 0) != heap_base {
        write_str("  [user] second brk shrink failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }

    // Shared runtime allocator: first-fit with splitting, move-on-grow and
    // in-place shrink realloc, coalescing free and full page release.
    let mut allocator = match Heap::new() {
        Some(heap) => heap,
        None => {
            write_str("  [user] heap allocator init failed\r\n");
            exit(1);
        }
    };
    let block = match allocator.alloc(128, 16) {
        Some(pointer) => pointer,
        None => {
            write_str("  [user] heap allocator alloc failed\r\n");
            exit(1);
        }
    };
    let tail_block = match allocator.alloc(2048, 8) {
        Some(pointer) => pointer,
        None => {
            write_str("  [user] heap allocator second alloc failed\r\n");
            exit(1);
        }
    };
    unsafe {
        core::ptr::write_volatile(block, 0x5A);
        core::ptr::write_volatile(block.add(127), 0x3C);
        core::ptr::write_volatile(tail_block.add(2047), 0xA5);
    }
    let grown = match allocator.realloc(block, 300) {
        Some(pointer) => pointer,
        None => {
            write_str("  [user] heap allocator realloc grow failed\r\n");
            exit(1);
        }
    };
    let grown_ok = (grown as usize & 15) == 0
        && unsafe { core::ptr::read_volatile(grown) } == 0x5A
        && unsafe { core::ptr::read_volatile(grown.add(127)) } == 0x3C;
    let shrunk = match allocator.realloc(grown, 64) {
        Some(pointer) => pointer,
        None => {
            write_str("  [user] heap allocator realloc shrink failed\r\n");
            exit(1);
        }
    };
    unsafe {
        core::ptr::write_volatile(shrunk, 0x7E);
    }
    let allocator_ok = grown_ok
        && shrunk == grown
        && unsafe { core::ptr::read_volatile(shrunk) } == 0x7E
        && unsafe { core::ptr::read_volatile(tail_block.add(2047)) } == 0xA5
        && allocator.free(tail_block)
        && allocator.free(shrunk)
        && !allocator.free(shrunk)
        && allocator.live_blocks() == 0
        && allocator.bytes_in_use() == 0
        && allocator.brk_end() == heap_base as u64
        && syscall3(SYS_BRK, 0, 0, 0) == heap_base;
    if !allocator_ok {
        write_str("  [user] heap allocator split/coalesce/realloc failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    write_str("  [user] heap: grew 3 pages at ");
    write_u64(heap_base as u64);
    write_str(", zeroed and pattern ok; shrink/regrow and allocator ok\r\n");

    // Named launch from the initrd: spawn /bin/nano-helper by path, wait for
    // exit status 3 and reap it before the later child-status checks.
    let helper_path = b"/bin/nano-helper";
    let named_helper = syscall3(
        SYS_SPAWN_PATH,
        helper_path.as_ptr() as u64,
        helper_path.len() as u64,
        0,
    );
    if named_helper <= 0 {
        write_str("  [user] spawn_path /bin/nano-helper failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let mut named_status = -1;
    for _ in 0..100 {
        named_status = syscall3(SYS_WAIT_STATUS, named_helper as u64, 0, 0);
        if named_status != -1 {
            break;
        }
        syscall3(SYS_YIELD, 0, 0, 0);
    }
    let named_reaped = syscall3(SYS_WAIT, named_helper as u64, 0, 0);
    if named_status != 3 || named_reaped != 3 {
        write_str("  [user] spawn_path helper did not exit 3\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    write_str("  [user] spawn_path /bin/nano-helper: status=3 reaped\r\n");

    // Program selection: spawn program id 1 (the embedded helper ELF), wait
    // for its zombie status (3), peek twice and reap it.
    let helper = syscall3(SYS_SPAWN, 1, 0, 0);
    if helper <= 0 {
        write_str("  [user] helper spawn failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let mut helper_status = -1;
    for _ in 0..100 {
        helper_status = syscall3(SYS_WAIT_STATUS, helper as u64, 0, 0);
        if helper_status != -1 {
            break;
        }
        syscall3(SYS_YIELD, 0, 0, 0);
    }
    write_str("  [user] helper pid=");
    write_i64(helper);
    write_str(" status=");
    write_i64(helper_status);
    write_str("\r\n");
    if helper_status != 3 {
        write_str("  [user] helper returned unexpected status\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let helper_reaped = syscall3(SYS_WAIT, helper as u64, 0, 0);
    if helper_reaped != 3 {
        write_str("  [user] helper wait did not reap status 3\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }

    // Task lifecycle: spawn a child instance of this ELF (program id 0), poll
    // its zombie status without reaping, confirm a second peek still sees it,
    // then reap with wait and verify the stale tagged PID is rejected.
    let child = syscall3(SYS_SPAWN, 0, 0, 0);
    if child <= 0 {
        write_str("  [user] spawn failed\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let mut zombie_status = -1;
    for _ in 0..100 {
        zombie_status = syscall3(SYS_WAIT_STATUS, child as u64, 0, 0);
        if zombie_status != -1 {
            break;
        }
        syscall3(SYS_YIELD, 0, 0, 0);
    }
    write_str("  [user] wait_status before reap=");
    write_i64(zombie_status);
    write_str("\r\n");
    if zombie_status != 7 {
        write_str("  [user] wait_status did not see the zombie child\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let peek_again = syscall3(SYS_WAIT_STATUS, child as u64, 0, 0);
    if peek_again != 7 {
        write_str("  [user] wait_status consumed the zombie status\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let status = syscall3(SYS_WAIT, child as u64, 0, 0);
    write_str("  [user] child pid=");
    write_i64(child);
    write_str(" wait status=");
    write_i64(status);
    write_str("\r\n");
    if status != 7 {
        write_str("  [user] wait returned unexpected status\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let after_reap = syscall3(SYS_WAIT_STATUS, child as u64, 0, 0);
    write_str("  [user] wait_status after reap=");
    write_i64(after_reap);
    write_str("\r\n");
    if after_reap != -1 {
        write_str("  [user] wait_status still resolved a reaped pid\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }
    let second_wait = syscall3(SYS_WAIT, child as u64, 0, 0);
    if second_wait != -1 {
        write_str("  [user] second wait accepted a stale pid\r\n");
        syscall3(SYS_EXIT, 1, 0, 0);
    }

    syscall3(SYS_EXIT, 0, 0, 0);
    loop {}
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    syscall3(SYS_WRITE, 2, b"user panic\r\n".as_ptr() as u64, 13);
    syscall3(SYS_EXIT, 1, 0, 0);
    loop {}
}
