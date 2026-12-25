//! Nano OS self-test: timer, IDT, frames, paging, heap, context switching,
//! sleeping, wait queues (FIFO, timeouts, sleeping mutex), tagged PIDs and
//! orphan reparenting, typed keyboard input, windows, pointer and edited key
//! routing, user mode with embedded initrd ELFs and spawn/wait/wait_status/clock,
//! file syscalls, growable/shrinkable heap and the shared user runtime, mouse
//! input, the resynced RTC clock, interrupt-driven serial TX, ring-3 fault
//! isolation, user page permissions (RO data, stack guard, NX), the read-only
//! initrd ramfs, the heap-backed tmpfs overlay (directories, rename/atomic
//! replacement, open-unlinked descriptors and task-exit cleanup), the process
//! runtime (argv/env startup stack, `spawnv` syscall and the general user heap
//! allocator), the persistent named snapshot store, shared open-file
//! descriptions with `dup`/`dup2`/`fcntl`, close-on-spawn and descriptor
//! inheritance across `spawn`, `fork`/`exec` with deep-copied address spaces,
//! descriptor flags and close-on-exec, anonymous pipes with bounded rings,
//! blocking/nonblocking I/O, EOF, broken-pipe failures and descriptor sharing,
//! and descriptor readiness multiplexing with `SYS_POLL`, Linux-style
//! `SYS_EPOLL_CREATE1`/`SYS_EPOLL_CTL`/`SYS_EPOLL_WAIT` readiness objects,
//! `SYS_SELECT` fd-set bitmaps and epoll edge-triggered/one-shot modes, plus
//! Linux-flag `SYS_PIPE2`, resizable pipe rings, blocking full-buffer writes,
//! dynamically pooled epoll interests and `pselect`/`ppoll`/`epoll_pwait`
//! readiness aliases.

use crate::interrupts;
use crate::console;
use crate::{heap, println, task};

pub fn run(frame_selftest: fn() -> bool, paging_selftest: fn() -> bool) -> bool {
    println!();
    println!("Nano OS self-test");
    println!("------------------------------------------------------------");

    let timer = interrupts::wait_ticks(5);
    println!(
        "  [1/27] {:<20}: {}",
        interrupts::timer_name(),
        if timer {
            "PASS (5 ticks observed)"
        } else {
            "FAIL (ticks did not advance)"
        }
    );

    let breakpoint = interrupts::test_breakpoint();
    println!(
        "  [2/27] IDT breakpoint      : {}",
        if breakpoint {
            "PASS (int3 returned)"
        } else {
            "FAIL (int3 was not handled)"
        }
    );

    let frames = frame_selftest();
    let paging = paging_selftest();
    let heap = heap::run_selftest();
    let tasks = task::run_selftest();
    let sleep = task::run_sleep_selftest();
    let wait = task::run_wait_selftest();
    let keyboard = crate::keyboard::run_selftest();
    let display = console::run_display_selftest();

    let serial = console::run_serial_selftest();
    let user = crate::user::run_selftest();
    let mouse = crate::mouse::run_selftest();
    let rtc = crate::rtc::run_selftest();
    let fault = crate::user::run_fault_selftest();
    let protections = crate::user::run_protection_selftest();
    let filesystem = crate::user::run_filesystem_selftest();
    let writable_tmpfs = crate::user::run_tmpfs_selftest();
    let process = crate::user::run_process_selftest();
    let persistent = crate::user::run_store_selftest();
    let descriptors = crate::user::run_descriptor_selftest();
    let fork_exec = crate::user::run_fork_exec_selftest();
    let pipes = crate::user::run_pipe_selftest();
    let poll = crate::user::run_poll_selftest();
    let epoll = crate::user::run_epoll_selftest();
    let select = crate::user::run_select_selftest();
    let io = crate::user::run_io_selftest();

    timer
        && breakpoint
        && frames
        && paging
        && heap
        && tasks
        && sleep
        && wait
        && keyboard
        && display
        && serial
        && user
        && mouse
        && rtc
        && fault
        && protections
        && filesystem
        && writable_tmpfs
        && process
        && persistent
        && descriptors
        && fork_exec
        && pipes
        && poll
        && epoll
        && select
        && io
}
