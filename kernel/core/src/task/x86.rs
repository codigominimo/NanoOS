//! i686 task stack frame layout.
//!
//! The frame mirrors exactly what `isr_common` pushes: `ds`, the eight `pusha`
//! registers, the vector and error code, and the three words `iret` consumes.
//! A switch therefore restores a synthetic first frame and a real preempted
//! frame with the same code.

/// Number of 32-bit words in a saved frame.
const FRAME_SLOTS: usize = 14;
const FRAME_BYTES: usize = FRAME_SLOTS * 4;

const KERNEL_CODE: u32 = 0x08;
const KERNEL_DATA: u32 = 0x10;
/// Bit 1 is reserved and always set; bit 9 (IF) enables interrupts on entry.
const INITIAL_EFLAGS: u32 = 0x202;

/// Build an initial interrupt frame at the top of `stack_top` and return the
/// frame address to resume from.
pub unsafe fn prepare_stack(stack_top: usize, entry: usize) -> usize {
    let base = (stack_top - FRAME_BYTES) & !0xF;
    let frame = base as *mut u32;

    for slot in 0..FRAME_SLOTS {
        frame.add(slot).write(0);
    }

    frame.add(0).write(KERNEL_DATA); // ds, restored before popa
    frame.add(11).write(entry as u32); // eip: nano_task_entry_stub
    frame.add(12).write(KERNEL_CODE); // cs
    frame.add(13).write(INITIAL_EFLAGS); // eflags

    base
}

const USER_CODE: u32 = 0x23;
const USER_DATA: u32 = 0x2B;
/// User frames also carry the `useresp`/`ss` words popped by a privilege-change
/// `iret`, so they use four more slots than a same-privilege frame.
const USER_FRAME_SLOTS: usize = 16;

/// Build an initial ring-3 interrupt frame returned to through `iret`.
pub unsafe fn prepare_user_stack(stack_top: usize, entry: usize, user_stack: u64) -> usize {
    let base = (stack_top - USER_FRAME_SLOTS * 4) & !0xF;
    let frame = base as *mut u32;

    for slot in 0..USER_FRAME_SLOTS {
        frame.add(slot).write(0);
    }

    frame.add(0).write(USER_DATA); // ds
    frame.add(11).write(entry as u32); // eip
    frame.add(12).write(USER_CODE); // cs: ring-3 32-bit code
    frame.add(13).write(INITIAL_EFLAGS); // eflags
    frame.add(14).write(user_stack as u32); // useresp
    frame.add(15).write(USER_DATA); // ss

    base
}

/// Clone a saved ring-3 interrupt frame from `source_frame` onto the top of a
/// new kernel stack and clear the child's 64-bit return value (`edx:eax`).
pub unsafe fn clone_user_frame(stack_top: usize, source_frame: usize) -> usize {
    let base = (stack_top - USER_FRAME_SLOTS * 4) & !0xF;
    let source = source_frame as *const u32;
    let frame = base as *mut u32;

    for slot in 0..USER_FRAME_SLOTS {
        frame.add(slot).write(source.add(slot).read());
    }

    frame.add(8).write(0); // eax: child returns 0 from fork
    frame.add(6).write(0); // edx: high half of the 64-bit return value
    base
}

/// Rewrite an existing saved ring-3 frame in place for a successful `exec`:
/// enter the new ELF at `entry` on a fresh user stack with a clean register
/// set and the interrupt-enable flag restored on `iret`.
pub unsafe fn reset_user_frame(frame_address: usize, entry: usize, user_stack: u64) {
    let frame = frame_address as *mut u32;
    for slot in 0..USER_FRAME_SLOTS {
        frame.add(slot).write(0);
    }
    frame.add(0).write(USER_DATA); // ds
    frame.add(11).write(entry as u32); // eip
    frame.add(12).write(USER_CODE); // cs: ring-3 32-bit code
    frame.add(13).write(INITIAL_EFLAGS); // eflags
    frame.add(14).write(user_stack as u32); // useresp
    frame.add(15).write(USER_DATA); // ss
}
