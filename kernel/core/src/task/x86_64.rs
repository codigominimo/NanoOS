//! x86-64 task stack frame layout.
//!
//! The frame mirrors exactly what `isr_common` pushes: fifteen general
//! registers, the vector and error code, and the `iretq` words.  The trailing
//! `rsp`/`ss` slots are ignored for same-privilege returns but keep the frame
//! valid if the CPU ever decides to pop them, and give the initial `rsp` a
//! well-defined value.

/// Number of 64-bit words in a saved frame.
const FRAME_SLOTS: usize = 22;
const FRAME_BYTES: usize = FRAME_SLOTS * 8;

const KERNEL_CODE: u64 = 0x08;
const KERNEL_DATA: u64 = 0x10;
/// Bit 1 is reserved and always set; bit 9 (IF) enables interrupts on entry.
const INITIAL_RFLAGS: u64 = 0x202;

/// Build an initial interrupt frame at the top of `stack_top` and return the
/// frame address to resume from.
pub unsafe fn prepare_stack(stack_top: usize, entry: usize) -> usize {
    let base = (stack_top - FRAME_BYTES) & !0xF;
    let frame = base as *mut u64;

    for slot in 0..FRAME_SLOTS {
        frame.add(slot).write(0);
    }

    frame.add(17).write(entry as u64); // rip: nano_task_entry_stub
    frame.add(18).write(KERNEL_CODE); // cs
    frame.add(19).write(INITIAL_RFLAGS); // rflags
    frame.add(20).write((base + FRAME_BYTES) as u64); // rsp (if popped)
    frame.add(21).write(KERNEL_DATA); // ss (if popped)

    base
}

const USER_CODE: u64 = 0x2B;
const USER_DATA: u64 = 0x33;

/// Build an initial ring-3 interrupt frame that `iretq` will return to user
/// mode with.  The task's kernel stack top is at `stack_top`, ready for the
/// next TSS `rsp0` switch.
pub unsafe fn prepare_user_stack(stack_top: usize, entry: usize, user_stack: u64) -> usize {
    let base = (stack_top - FRAME_BYTES) & !0xF;
    let frame = base as *mut u64;

    for slot in 0..FRAME_SLOTS {
        frame.add(slot).write(0);
    }

    frame.add(17).write(entry as u64); // rip
    frame.add(18).write(USER_CODE); // cs: ring-3 64-bit code
    frame.add(19).write(INITIAL_RFLAGS); // rflags (IF set)
    frame.add(20).write(user_stack); // rsp: user stack
    frame.add(21).write(USER_DATA); // ss: ring-3 data

    base
}

/// Clone a saved ring-3 interrupt frame from `source_frame` onto the top of a
/// new kernel stack and clear the child's return value (`rax`).
pub unsafe fn clone_user_frame(stack_top: usize, source_frame: usize) -> usize {
    let base = (stack_top - FRAME_BYTES) & !0xF;
    let source = source_frame as *const u64;
    let frame = base as *mut u64;

    for slot in 0..FRAME_SLOTS {
        frame.add(slot).write(source.add(slot).read());
    }

    frame.add(0).write(0); // rax: child returns 0 from fork
    base
}

/// Rewrite an existing saved ring-3 frame in place for a successful `exec`:
/// enter the new ELF at `entry` on a fresh user stack with a clean register
/// set and interrupts enabled on `iretq`.
pub unsafe fn reset_user_frame(frame_address: usize, entry: usize, user_stack: u64) {
    let frame = frame_address as *mut u64;
    for slot in 0..FRAME_SLOTS {
        frame.add(slot).write(0);
    }
    frame.add(17).write(entry as u64); // rip
    frame.add(18).write(USER_CODE); // cs: ring-3 64-bit code
    frame.add(19).write(INITIAL_RFLAGS); // rflags (IF set)
    frame.add(20).write(user_stack); // rsp: user stack
    frame.add(21).write(USER_DATA); // ss: ring-3 data
}
