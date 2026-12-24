//! Kernel tasks and the timer-driven round-robin scheduler.
//!
//! Nano OS tasks are kernel threads: they share one address space and only the
//! CPU context differs.  Every task owns a 16 KiB heap-allocated stack.
//!
//! A switch happens from the timer interrupt.  The architecture stub passes the
//! address of the saved register frame to [`on_timer`]; when the scheduler picks
//! another task it stores that address in the outgoing task and publishes the
//! incoming task's saved frame in [`NANO_NEXT_STACK`].  The stub then loads that
//! frame and `iret`s into it, so the first entry of a new task uses exactly the
//! same restore path as a resumed one.
//!
//! Phase 4 adds blocking primitives on top of the timer:
//!
//! * [`yield_now`] asks the scheduler for an immediate switch.
//! * [`sleep_ticks`] parks the calling task until a tick deadline.
//! * [`join`] blocks until another task finishes.
//! * [`reap`] releases a finished task's slot and stack.
//! * an always-ready *idle* task runs only when no other task can run.
//!
//! Phase 5 adds a real blocked state: [`wait_on`] registers the calling task in
//! a [`WaitQueue`] and parks it until a producer wakes it.  `join` uses that
//! mechanism instead of polling.
//!
//! There is still no user mode, no per-task address space and no priority.

use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::interrupts;
use crate::sync::WaitQueue;

pub const MAX_TASKS: usize = 8;
pub const STACK_SIZE: usize = 16 * 1024;
/// Time slice in timer ticks.  The PIT runs at 100 Hz, so one tick is 10 ms.
const QUANTUM_TICKS: u32 = 1;
const NO_TASK: usize = usize::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Empty,
    Ready,
    Running,
    Sleeping,
    /// Waiting on a [`crate::sync::WaitQueue`] without a tick deadline.
    Blocked,
    Finished,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Sleeping => "sleeping",
            Self::Blocked => "blocked",
            Self::Finished => "finished",
        }
    }
}

#[derive(Clone, Copy)]
struct Task {
    name: &'static str,
    entry: fn(),
    saved_rsp: usize,
    stack: *mut u8,
    state: State,
    runs: u32,
    /// Tick deadline for [`State::Sleeping`].
    wake_tick: u32,
    /// The idle task only runs when nothing else is ready.
    idle: bool,
    /// Address space root for a ring-3 task; 0 for kernel tasks.
    cr3: u64,
    /// Exit status reported by a ring-3 task.
    exit_code: i32,
    /// Set for a task spawned to exercise ring-3 fault termination.
    fault_test: bool,
    /// Per-task startup argument returned by the `arg` system call.
    arg: u64,
    /// Generation-tagged process identifier (0 for free slots).
    pid: u64,
    /// Tagged PID of the parent that spawned this task, or 0 for kernel/adopted roots.
    parent_pid: u64,
    /// Set when an exiting parent reparents this task to the kernel reaper.
    orphan: bool,
    /// Current user heap break (0 for kernel tasks).
    brk: u64,
}

fn placeholder() {}

impl Task {
    const EMPTY: Task = Task {
        name: "-",
        entry: placeholder,
        saved_rsp: 0,
        stack: core::ptr::null_mut(),
        state: State::Empty,
        runs: 0,
        wake_tick: 0,
        idle: false,
        cr3: 0,
        exit_code: 0,
        fault_test: false,
        arg: 0,
        pid: 0,
        parent_pid: 0,
        orphan: false,
        brk: 0,
    };

    fn stack_top(&self) -> usize {
        self.stack as usize + STACK_SIZE
    }
}

static mut TASKS: [Task; MAX_TASKS] = [Task::EMPTY; MAX_TASKS];
/// Per-slot PID generation, incremented every time a slot is assigned.
static mut SLOT_GENERATIONS: [u32; MAX_TASKS] = [0; MAX_TASKS];
static mut CURRENT: usize = NO_TASK;
const PID_SLOT_MASK: u64 = 0xFF;
const PID_GENERATION_SHIFT: u32 = 8;
const PID_GENERATION_MASK: u32 = 0x00FF_FFFF;

/// Build a tagged PID from a slot index and generation.
fn encode_pid(slot: usize, generation: u32) -> u64 {
    (((generation & PID_GENERATION_MASK) as u64) << PID_GENERATION_SHIFT)
        | (((slot as u64) + 1) & PID_SLOT_MASK)
}

/// Allocate the next generation-tagged PID for `slot`.
fn allocate_pid(slot: usize) -> u64 {
    unsafe {
        let generations = &mut *ptr::addr_of_mut!(SLOT_GENERATIONS);
        let next = (generations[slot].wrapping_add(1)) & PID_GENERATION_MASK;
        let generation = if next == 0 { 1 } else { next };
        generations[slot] = generation;
        encode_pid(slot, generation)
    }
}

/// Resolve a tagged PID to a live task slot.  Stale PIDs from a reused slot
/// fail because the stored generation no longer matches.
fn decode_pid(pid: u64) -> Option<usize> {
    if pid == 0 {
        return None;
    }
    let low = (pid & PID_SLOT_MASK) as usize;
    if low == 0 {
        return None;
    }
    let slot = low - 1;
    if slot >= MAX_TASKS {
        return None;
    }
    let task = &tasks()[slot];
    if task.state == State::Empty || task.pid != pid {
        return None;
    }
    Some(slot)
}
static mut START_PENDING: bool = false;
static mut SCHEDULING: bool = false;
/// Set by [`yield_now`] so the next timer tick reschedules even before the
/// quantum expires.
static FORCE_RESCHED: AtomicBool = AtomicBool::new(false);
/// Incremented on every published context switch, so a yielding task can tell
/// that it was descheduled even when it is now current again.
static GENERATION: AtomicU32 = AtomicU32::new(0);
/// Diagnostic counters: timer dispatches and actual task switches.
static TIMER_CALLS: AtomicU32 = AtomicU32::new(0);
static SWITCHES: AtomicU32 = AtomicU32::new(0);
/// Deadline value that means "no deadline" for a waiting task.
const NO_DEADLINE: u32 = u32::MAX;
/// One exit wait queue per task slot.  `join` sleeps on the queue of the task
/// it waits for and a finishing task wakes only its own queue.
static EXIT_QUEUES: [WaitQueue; MAX_TASKS] = [const { WaitQueue::new() }; MAX_TASKS];
/// Ring-3 fault diagnostics for the `user` command and the self-test.
static USER_FAULTS: AtomicU32 = AtomicU32::new(0);
static LAST_FAULT_VECTOR: AtomicU32 = AtomicU32::new(0);
static LAST_FAULT_ERROR: AtomicU32 = AtomicU32::new(0);
static LAST_FAULT_IP: AtomicU32 = AtomicU32::new(0);
static LAST_FAULT_IP_HIGH: AtomicU32 = AtomicU32::new(0);
static LAST_FAULT_STATUS: AtomicU32 = AtomicU32::new(0);
static LAST_FAULT_ADDRESS: AtomicU32 = AtomicU32::new(0);
static LAST_FAULT_ADDRESS_HIGH: AtomicU32 = AtomicU32::new(0);

/// Ring-3 fault counters exposed by the `user` command and the self-test.
#[derive(Clone, Copy)]
pub struct FaultStats {
    pub faults: u32,
    pub vector: u32,
    pub error: u32,
    pub instruction_pointer: u64,
    pub status: i32,
    /// CR2 at a page fault (0 for other exception vectors).
    pub address: u64,
}

pub fn fault_stats() -> FaultStats {
    FaultStats {
        faults: USER_FAULTS.load(Ordering::Relaxed),
        vector: LAST_FAULT_VECTOR.load(Ordering::Relaxed),
        error: LAST_FAULT_ERROR.load(Ordering::Relaxed),
        instruction_pointer: LAST_FAULT_IP.load(Ordering::Relaxed) as u64
            | ((LAST_FAULT_IP_HIGH.load(Ordering::Relaxed) as u64) << 32),
        status: LAST_FAULT_STATUS.load(Ordering::Relaxed) as i32,
        address: LAST_FAULT_ADDRESS.load(Ordering::Relaxed) as u64
            | ((LAST_FAULT_ADDRESS_HIGH.load(Ordering::Relaxed) as u64) << 32),
    }
}

/// Whether the running ring-3 task was spawned to exercise a user fault.
pub fn current_fault_test() -> bool {
    let index = current();
    index != NO_TASK && tasks()[index].fault_test
}

/// Startup argument passed to the running user task (0 for kernel tasks).
pub fn current_arg() -> u64 {
    let index = current();
    if index == NO_TASK {
        0
    } else {
        tasks()[index].arg
    }
}

/// Address-space root of the running task (0 for kernel tasks or before
/// scheduling starts).
pub fn current_cr3() -> u64 {
    let index = current();
    if index == NO_TASK {
        0
    } else {
        tasks()[index].cr3
    }
}

/// Current user heap break of the running task (0 outside ring 3).
pub fn current_brk() -> u64 {
    let index = current();
    if index == NO_TASK {
        0
    } else {
        tasks()[index].brk
    }
}

/// Update the running ring-3 task's heap break.
pub fn set_current_brk(value: u64) {
    let index = current();
    if index != NO_TASK {
        tasks()[index].brk = value;
    }
}

/// Frame pointer the interrupt stub must resume from.  Written by the
/// scheduler with interrupts disabled and cleared by the interrupt stub once
/// consumed.
#[no_mangle]
pub static mut NANO_NEXT_STACK: usize = 0;

#[cfg(target_arch = "x86")]
mod x86;
#[cfg(target_arch = "x86_64")]
mod x86_64;

#[cfg(target_arch = "x86")]
use x86 as arch;
#[cfg(target_arch = "x86_64")]
use x86_64 as arch;

unsafe extern "C" {
    /// Assembled entry point used as the initial `eip`/`rip` of every task.
    fn nano_task_entry_stub();
}

fn tasks() -> &'static mut [Task; MAX_TASKS] {
    unsafe { &mut *ptr::addr_of_mut!(TASKS) }
}

fn current() -> usize {
    unsafe { *ptr::addr_of!(CURRENT) }
}

fn set_current(index: usize) {
    unsafe {
        *ptr::addr_of_mut!(CURRENT) = index;
    }
}

fn set_next_stack(value: usize) {
    unsafe {
        *ptr::addr_of_mut!(NANO_NEXT_STACK) = value;
    }
}

/// Free the resources held by a task slot and return it to `Empty`.
fn release_slot(index: usize) {
    let tasks = tasks();
    let task = &mut tasks[index];
    if task.cr3 != 0 {
        crate::paging::destroy_address_space(task.cr3);
        task.cr3 = 0;
    }
    if !task.stack.is_null() {
        crate::heap::dealloc(task.stack);
        task.stack = core::ptr::null_mut();
    }
    *task = Task::EMPTY;
}

/// Create a ring-3 task around an already-loaded address space.
///
/// `cr3` is the address-space root returned by
/// [`crate::paging::create_address_space`].  Ownership of `cr3` transfers to
/// the task on success; on failure the caller still owns it and should destroy
/// it with [`crate::paging::destroy_address_space`].
pub fn spawn_user(
    name: &'static str,
    entry: u64,
    cr3: u64,
    user_stack_top: u64,
    arg: u64,
    fault_test: bool,
    parent_pid: u64,
) -> Option<usize> {
    if cr3 == 0 {
        return None;
    }
    interrupts::disable();

    let slot = tasks()
        .iter()
        .position(|task| matches!(task.state, State::Empty | State::Finished));
    let Some(index) = slot else {
        interrupts::enable();
        return None;
    };

    if tasks()[index].state == State::Finished {
        release_slot(index);
    }

    let stack = crate::heap::alloc(STACK_SIZE, 16);
    if stack.is_null() {
        interrupts::enable();
        return None;
    }
    let top = stack as usize + STACK_SIZE;
    let saved_rsp = unsafe { arch::prepare_user_stack(top, entry as usize, user_stack_top) };
    let pid = allocate_pid(index);

    tasks()[index] = Task {
        name,
        entry: placeholder,
        saved_rsp,
        stack,
        state: State::Ready,
        runs: 0,
        wake_tick: NO_DEADLINE,
        idle: false,
        cr3,
        exit_code: 0,
        fault_test,
        arg,
        pid,
        parent_pid,
        orphan: false,
        brk: crate::paging::USER_HEAP_BASE,
    };

    // Share the spawning task's descriptors with the new child while the child
    // is still unpublished to the timer (interrupts stay disabled here).  A
    // kernel-context spawn passes parent_pid 0 and inherits nothing.
    let parent = current();
    if parent_pid != 0
        && parent != NO_TASK
        && parent != index
        && tasks()[parent].pid == parent_pid
    {
        crate::user::inherit_open_files(parent, index, parent_pid, pid);
    }

    interrupts::enable();
    Some(index)
}

/// Fork the running ring-3 task into a fresh address space.  `new_cr3` is a
/// deep copy of the caller's address space.  On success the child is ready
/// with a cloned interrupt frame whose return value is 0, the same startup
/// argument/heap break, and every open descriptor (including close-on-exec
/// entries) shared with the parent.  Ownership of `new_cr3` transfers only on
/// success; on failure the caller still owns and must destroy it.
pub fn fork_current(new_cr3: u64, frame_address: usize) -> Option<u64> {
    if new_cr3 == 0 {
        return None;
    }
    let restore = interrupts::enabled();
    interrupts::disable();

    let parent_index = current();
    if parent_index == NO_TASK
        || parent_index >= MAX_TASKS
        || tasks()[parent_index].cr3 == 0
    {
        if restore {
            interrupts::enable();
        }
        return None;
    }
    let parent_pid = tasks()[parent_index].pid;
    let parent_arg = tasks()[parent_index].arg;
    let parent_brk = tasks()[parent_index].brk;
    let parent_fault_test = tasks()[parent_index].fault_test;

    let slot = tasks()
        .iter()
        .position(|task| matches!(task.state, State::Empty | State::Finished));
    let Some(index) = slot else {
        if restore {
            interrupts::enable();
        }
        return None;
    };
    if index == parent_index {
        if restore {
            interrupts::enable();
        }
        return None;
    }
    if tasks()[index].state == State::Finished {
        release_slot(index);
    }

    let stack = crate::heap::alloc(STACK_SIZE, 16);
    if stack.is_null() {
        if restore {
            interrupts::enable();
        }
        return None;
    }
    let top = stack as usize + STACK_SIZE;
    let saved_rsp = unsafe { arch::clone_user_frame(top, frame_address) };
    let pid = allocate_pid(index);

    if !crate::user::fork_open_files(parent_index, index, parent_pid, pid) {
        crate::heap::dealloc(stack);
        tasks()[index] = Task::EMPTY;
        if restore {
            interrupts::enable();
        }
        return None;
    }

    tasks()[index] = Task {
        name: "user-fork",
        entry: placeholder,
        saved_rsp,
        stack,
        state: State::Ready,
        runs: 0,
        wake_tick: NO_DEADLINE,
        idle: false,
        cr3: new_cr3,
        exit_code: 0,
        fault_test: parent_fault_test,
        arg: parent_arg,
        pid,
        parent_pid,
        orphan: false,
        brk: parent_brk,
    };

    if restore {
        interrupts::enable();
    }
    Some(pid)
}

/// Replace the running ring-3 task's address space and startup frame in place
/// for a successful `exec`.  The replacement address space `new_cr3` must
/// already be fully loaded.  The task keeps its slot, PID and parent PID;
/// close-on-exec descriptors are closed, the rest survive, and the old address
/// space is destroyed only after switching to the replacement.  On failure
/// nothing is mutated and the caller still owns `new_cr3`.
pub fn exec_current(
    new_cr3: u64,
    entry: u64,
    user_stack_top: u64,
    frame_address: usize,
    name: &'static str,
    arg: u64,
) -> bool {
    if new_cr3 == 0 {
        return false;
    }
    let restore = interrupts::enabled();
    interrupts::disable();

    let index = current();
    if index == NO_TASK || index >= MAX_TASKS || tasks()[index].cr3 == 0 {
        if restore {
            interrupts::enable();
        }
        return false;
    }
    let old_cr3 = tasks()[index].cr3;
    if old_cr3 == new_cr3 {
        if restore {
            interrupts::enable();
        }
        return false;
    }

    crate::paging::switch_to(new_cr3);
    tasks()[index].cr3 = new_cr3;
    tasks()[index].name = name;
    tasks()[index].arg = arg;
    tasks()[index].fault_test = false;
    tasks()[index].brk = crate::paging::USER_HEAP_BASE;
    crate::user::close_exec_open_files(index);
    unsafe {
        arch::reset_user_frame(frame_address, entry as usize, user_stack_top);
    }
    crate::paging::destroy_address_space(old_cr3);

    if restore {
        interrupts::enable();
    }
    true
}

/// Create a task and its initial register frame.  Returns the task slot.
///
/// Interrupts are masked while the slot is rewritten so the timer cannot see a
/// half-initialised task.
pub fn spawn(name: &'static str, entry: fn()) -> Option<usize> {
    spawn_with_parent(name, entry, 0)
}

/// Create a kernel task with an explicit tagged parent PID.
fn spawn_with_parent(name: &'static str, entry: fn(), parent_pid: u64) -> Option<usize> {
    interrupts::disable();

    let tasks = tasks();
    let slot = tasks
        .iter()
        .position(|task| matches!(task.state, State::Empty | State::Finished));

    let Some(index) = slot else {
        interrupts::enable();
        return None;
    };

    // A finished task no longer runs, so its stack and address space can be
    // recycled before the new task frame is built.
    if tasks[index].state == State::Finished {
        release_slot(index);
    }

    let stack = crate::heap::alloc(STACK_SIZE, 16);
    if stack.is_null() {
        interrupts::enable();
        return None;
    }
    let top = stack as usize + STACK_SIZE;
    let stub = nano_task_entry_stub as *const () as usize;
    let saved_rsp = unsafe { arch::prepare_stack(top, stub) };
    let pid = allocate_pid(index);

    tasks[index] = Task {
        name,
        entry,
        saved_rsp,
        stack,
        state: State::Ready,
        runs: 0,
        wake_tick: NO_DEADLINE,
        idle: false,
        cr3: 0,
        exit_code: 0,
        fault_test: false,
        arg: 0,
        pid,
        parent_pid,
        orphan: false,
        brk: 0,
    };

    interrupts::enable();
    Some(index)
}

/// Create the idle task.  It is selected only when no ordinary task is ready,
/// so it never competes with the shell or a worker for CPU time.
pub fn spawn_idle(name: &'static str, entry: fn()) -> Option<usize> {
    let index = spawn(name, entry)?;
    tasks()[index].idle = true;
    Some(index)
}

/// Halt until the next interrupt.
///
/// The assembler block deliberately omits `nomem`: an interrupt can change
/// kernel state, so the compiler must not keep memory reads (task states,
/// tick counters, flags) in registers across the `hlt`.
fn halt_once() {
    unsafe {
        core::arch::asm!("hlt", options(nostack, preserves_flags));
    }
}

/// Entry point for the idle task: halt until the next interrupt and reclaim
/// finished orphan processes adopted by the kernel.  The timer
/// still preempts it if a task becomes runnable.
pub fn idle_loop() {
    loop {
        reap_orphans();
        halt_once();
    }
}

/// Give up the CPU until the scheduler runs this task again.
///
/// The next timer tick performs the switch, so this is a cooperative yield with
/// at most one tick of latency.  It is safe to call with interrupts enabled or
/// disabled; the function enables them before halting.
pub fn yield_now() -> bool {
    let start = current();
    if start == NO_TASK {
        interrupts::enable();
        return true;
    }

    let generation = GENERATION.load(Ordering::Acquire);
    FORCE_RESCHED.store(true, Ordering::Release);
    interrupts::enable();
    let start_tick = interrupts::ticks();
    loop {
        if GENERATION.load(Ordering::Acquire) != generation {
            return true;
        }
        if interrupts::ticks().wrapping_sub(start_tick) > 200 {
            return false;
        }
        halt_once();
    }
}

/// Number of published context switches since boot.  Used by diagnostics and
/// by the `yield` command to prove that a switch really happened.
pub fn switch_count() -> u32 {
    GENERATION.load(Ordering::Acquire)
}

/// Diagnostic counters: (timer dispatches, task switches).
pub fn diagnostic_counts() -> (u32, u32) {
    (
        TIMER_CALLS.load(Ordering::Relaxed),
        SWITCHES.load(Ordering::Relaxed),
    )
}

/// Block the calling task for at least `count` timer ticks.
///
/// Returns false if the task is not running under the scheduler.  The wake-up is
/// performed by the timer interrupt; a sleeping task is never selected, so the
/// idle task runs meanwhile.
pub fn sleep_ticks(count: u32) -> bool {
    if count == 0 {
        return true;
    }
    if current() == NO_TASK {
        let start = interrupts::ticks();
        return interrupts::wait_ticks(count)
            && interrupts::ticks().wrapping_sub(start) >= count;
    }

    interrupts::disable();
    let index = current();
    let deadline = interrupts::ticks().wrapping_add(count);
    tasks()[index].wake_tick = deadline;
    tasks()[index].state = State::Sleeping;
    FORCE_RESCHED.store(true, Ordering::Release);
    interrupts::enable();

    // Bound the wait so a broken wake-up path fails instead of hanging.
    let limit = count.saturating_mul(20).saturating_add(200);
    let start = interrupts::ticks();
    loop {
        // Read through a volatile pointer: the timer interrupt writes this
        // field and an ordinary load could be cached in a register.
        let state = unsafe { ptr::read_volatile(ptr::addr_of!(tasks()[index].state)) };
        if state != State::Sleeping {
            return true;
        }
        if interrupts::ticks().wrapping_sub(start) > limit {
            return false;
        }
        halt_once();
    }
}

/// Park the calling task on `queue` until it is woken or (when `deadline` is
/// not [`NO_DEADLINE`]) until that tick is reached.
///
/// `condition` is re-evaluated with interrupts disabled after registration, so
/// a producer that raised the condition between the caller's check and this
/// call cannot be missed.  Returns false when the caller is not a scheduled
/// task, in which case nothing is blocked.
pub(crate) fn wait_on(
    queue: &WaitQueue,
    deadline: u32,
    condition: impl Fn() -> bool,
) -> bool {
    interrupts::disable();
    let index = current();
    if index == NO_TASK {
        interrupts::enable();
        return false;
    }

    queue.register(index);
    tasks()[index].wake_tick = deadline;
    if condition() {
        queue.unregister(index);
        tasks()[index].wake_tick = NO_DEADLINE;
        interrupts::enable();
        return false;
    }

    tasks()[index].state = State::Blocked;
    FORCE_RESCHED.store(true, Ordering::Release);
    interrupts::enable();

    // The scheduler resumes this task by changing the state; a bounded spin
    // without interrupts would mean the wake-up path is broken, so the loop
    // only halts.
    loop {
        let state = unsafe { ptr::read_volatile(ptr::addr_of!(tasks()[index].state)) };
        if state != State::Blocked {
            break;
        }
        halt_once();
    }

    queue.unregister(index);
    tasks()[index].wake_tick = NO_DEADLINE;
    true
}

/// Mark a blocked task ready.  Called by [`WaitQueue`] wake-ups and by the
/// timer when a blocked task's deadline expires; safe from interrupt context.
/// Returns true only when the task actually changed from `Blocked` to `Ready`.
pub(crate) fn wake(index: usize) -> bool {
    if index >= MAX_TASKS {
        return false;
    }
    let restore = interrupts::enabled();
    interrupts::disable();
    let task = &mut tasks()[index];
    let woken = task.state == State::Blocked;
    if woken {
        task.state = State::Ready;
        task.wake_tick = NO_DEADLINE;
    }
    if restore {
        interrupts::enable();
    }
    woken
}

/// Wait until `index` finishes, or until `timeout` ticks have elapsed.
///
/// The caller sleeps on the target task's own exit queue, so a waiting task
/// consumes no CPU and another task finishing cannot wake it spuriously.  The
/// completion condition is rechecked with interrupts disabled after
/// registration, closing the window between the state check and the sleep.
pub fn join(index: usize, timeout: u32) -> bool {
    if index >= MAX_TASKS {
        return false;
    }
    let start = interrupts::ticks();
    loop {
        interrupts::disable();
        let done = matches!(tasks()[index].state, State::Empty | State::Finished);
        if done {
            interrupts::enable();
            return true;
        }
        let elapsed = interrupts::ticks().wrapping_sub(start);
        if elapsed >= timeout {
            interrupts::enable();
            return false;
        }
        let deadline = interrupts::ticks().wrapping_add(timeout - elapsed);
        interrupts::enable();
        wait_on(&EXIT_QUEUES[index], deadline, || {
            matches!(tasks()[index].state, State::Empty | State::Finished)
        });
    }
}

/// (blocks, wake-ups) recorded on task slot `index`'s exit queue.
pub fn exit_queue_stats(index: usize) -> Option<(u32, u32)> {
    if index >= MAX_TASKS {
        return None;
    }
    let queue = &EXIT_QUEUES[index];
    Some((queue.blocks(), queue.wakeups()))
}

/// Release a finished task's stack and slot.  Returns false when the slot is
/// still runnable or belongs to the caller.
pub fn reap(index: usize) -> bool {
    interrupts::disable();
    let current = current();
    let tasks = tasks();
    let ok = index < MAX_TASKS
        && index != current
        && tasks[index].state == State::Finished
        && !tasks[index].stack.is_null();
    if ok {
        release_slot(index);
    }
    interrupts::enable();
    ok
}

/// Wait for a child task by PID, collect its exit status and reap its slot.
///
/// Only the parent recorded when the child was spawned may wait for it, and a
/// child can only be reaped once (after that its PID is invalid).  Returns
/// `None` on timeout, a wrong parent/PID or a task that is not a user child.
pub fn wait_child(pid: u64, timeout: u32) -> Option<i32> {
    let slot = decode_pid(pid)?;
    let caller = current();
    if caller == NO_TASK || slot == caller {
        return None;
    }
    let parent_pid = current_pid();
    {
        let task = &tasks()[slot];
        if task.cr3 == 0 || task.parent_pid != parent_pid {
            return None;
        }
    }
    if !join(slot, timeout) {
        return None;
    }
    interrupts::disable();
    let task = &tasks()[slot];
    let valid = task.state == State::Finished
        && task.cr3 != 0
        && task.pid == pid
        && task.parent_pid == parent_pid;
    let status = task.exit_code;
    if valid {
        release_slot(slot);
    }
    interrupts::enable();
    if valid {
        Some(status)
    } else {
        None
    }
}

/// Non-reaping status query for a child process.
///
/// Returns the stored exit code when `pid` names a finished zombie child of
/// the caller, without releasing its slot or address space.  A subsequent
/// [`wait_child`] can still collect and reap it.
pub fn peek_child_status(pid: u64) -> Option<i32> {
    let slot = decode_pid(pid)?;
    let caller = current();
    if caller == NO_TASK {
        return None;
    }
    let task = &tasks()[slot];
    if task.cr3 == 0 || task.parent_pid != current_pid() || task.state != State::Finished {
        return None;
    }
    Some(task.exit_code)
}

/// Mark `index` finished, store its exit status, reparent its children to the
/// kernel orphan reaper and wake its joiners only.
fn finish_slot(index: usize, status: Option<i32>) {
    if index == NO_TASK || index >= MAX_TASKS {
        return;
    }
    let tasks = tasks();
    let task = &mut tasks[index];
    task.state = State::Finished;
    if let Some(code) = status {
        task.exit_code = code;
    }
    let finishing_pid = task.pid;
    // Drop every descriptor owned by the exiting task.  Closing a descriptor
    // here is what frees files that were unlinked while still open; stale
    // entries must never outlive the slot and pin tmpfs inodes or heap data.
    crate::user::release_task_open_files(index);
    // Orphans are adopted by the kernel (parent PID 0); user orphan zombies
    // are reclaimed by the idle task through `reap_orphans`.
    for other in tasks.iter_mut() {
        if other.parent_pid == finishing_pid && other.pid != finishing_pid {
            other.parent_pid = 0;
            other.orphan = true;
        }
    }
    EXIT_QUEUES[index].wake_all();
}

/// Reclaim finished user tasks adopted by the kernel (parent PID 0).
///
/// Called from the idle task so an orphan that exits after its parent is
/// automatically released without leaving a zombie slot behind.
pub fn reap_orphans() -> u32 {
    let restore = interrupts::enabled();
    interrupts::disable();
    let current = current();
    let tasks = tasks();
    let mut reclaimed = 0;
    for index in 0..MAX_TASKS {
        if index == current {
            continue;
        }
        let task = &tasks[index];
        if task.state == State::Finished && task.orphan && task.parent_pid == 0 && task.cr3 != 0
        {
            release_slot(index);
            reclaimed += 1;
        }
    }
    if restore {
        interrupts::enable();
    }
    reclaimed
}

/// Mark the current task finished and release anyone waiting in `join`.
fn finish_current() {
    interrupts::disable();
    finish_slot(current(), None);
    interrupts::enable();
}

/// First C code executed by every task, entered through the assembled stub.
#[no_mangle]
pub extern "C" fn nano_task_bootstrap() -> ! {
    let index = current();
    let entry = tasks()[index].entry;
    entry();
    finish_current();

    // A finished task stops consuming work but keeps its slot and stack.  The
    // timer interrupt still fires here and the scheduler switches away.
    loop {
        halt_once();
    }
}

/// Start scheduling.  The calling (boot) context is abandoned on the first
/// timer tick, which switches into the first ready task.
pub fn start() -> ! {
    let ready = tasks().iter().any(|task| task.state == State::Ready);
    if !ready {
        crate::println!("[TASK] no ready task to start");
        crate::halt();
    }

    unsafe {
        *ptr::addr_of_mut!(START_PENDING) = true;
        *ptr::addr_of_mut!(SCHEDULING) = true;
    }

    loop {
        halt_once();
    }
}

/// Called from the timer dispatcher.  `frame` is the address of the saved
/// register frame of the task that was interrupted.
pub(crate) fn on_timer(frame: usize) {
    TIMER_CALLS.fetch_add(1, Ordering::Relaxed);
    if !unsafe { *ptr::addr_of!(SCHEDULING) } {
        return;
    }

    wake_expired();

    if unsafe { *ptr::addr_of!(START_PENDING) } {
        unsafe {
            *ptr::addr_of_mut!(START_PENDING) = false;
        }
        if let Some(index) = select_first() {
            let tasks = tasks();
            tasks[index].state = State::Running;
            tasks[index].runs += 1;
            set_current(index);
            interrupts::set_kernel_stack(tasks[index].stack_top() as u64);
            crate::paging::switch_to(tasks[index].cr3);
            set_next_stack(tasks[index].saved_rsp);
            GENERATION.fetch_add(1, Ordering::AcqRel);
        }
        return;
    }

    let index = current();
    if index == NO_TASK {
        return;
    }

    let force = FORCE_RESCHED.swap(false, Ordering::AcqRel);
    let tasks = tasks();
    let state = tasks[index].state;
    let must_switch = force
        || matches!(
            state,
            State::Finished | State::Sleeping | State::Blocked
        );
    if !must_switch && interrupts::ticks() % QUANTUM_TICKS != 0 {
        return;
    }

    let Some(next) = select_next(index) else {
        return;
    };
    if next == index {
        // Nothing else can run.  A woken task may still be marked ready while
        // it owns the CPU, so normalise the state.
        if tasks[index].state == State::Ready {
            tasks[index].state = State::Running;
        }
        return;
    }

    // Preserve the outgoing frame; the stub resumes it the next time this task
    // is scheduled.
    tasks[index].saved_rsp = frame;
    if tasks[index].state == State::Running {
        tasks[index].state = State::Ready;
    }
    tasks[next].state = State::Running;
    tasks[next].runs += 1;
    set_current(next);
    interrupts::set_kernel_stack(tasks[next].stack_top() as u64);
    crate::paging::switch_to(tasks[next].cr3);
    set_next_stack(tasks[next].saved_rsp);
    GENERATION.fetch_add(1, Ordering::AcqRel);
    SWITCHES.fetch_add(1, Ordering::Relaxed);
}

/// Promote every sleeping or blocked task whose deadline is due.
///
/// A blocked task with no deadline is left alone until a producer wakes it.
fn wake_expired() {
    let now = interrupts::ticks();
    for task in tasks().iter_mut() {
        if task.wake_tick == NO_DEADLINE {
            continue;
        }
        let waiting = matches!(task.state, State::Sleeping | State::Blocked);
        if waiting && now.wrapping_sub(task.wake_tick) < 0x8000_0000 {
            task.state = State::Ready;
            task.wake_tick = NO_DEADLINE;
        }
    }
}

fn select_first() -> Option<usize> {
    let tasks = tasks();
    tasks
        .iter()
        .position(|task| !task.idle && matches!(task.state, State::Ready | State::Running))
        .or_else(|| {
            tasks
                .iter()
                .position(|task| task.idle && matches!(task.state, State::Ready | State::Running))
        })
}

fn has_orphan_zombies(tasks: &[Task; MAX_TASKS]) -> bool {
    tasks
        .iter()
        .any(|task| task.state == State::Finished && task.orphan && task.cr3 != 0)
}

/// Pick the next runnable task, skipping the idle task while any ordinary task
/// is ready.  When a finished orphan user task is waiting for the kernel
/// reaper, the idle task runs next so it can release the zombie slot.
fn select_next(from: usize) -> Option<usize> {
    let tasks = tasks();
    // `1..MAX_TASKS` keeps the scan to the other slots: offset MAX_TASKS would
    // wrap back to `from` and make the caller pick itself instead of the idle
    // task.
    if has_orphan_zombies(tasks) {
        for offset in 1..MAX_TASKS {
            let index = (from + offset) % MAX_TASKS;
            if matches!(tasks[index].state, State::Ready | State::Running) && tasks[index].idle {
                return Some(index);
            }
        }
    }
    for offset in 1..MAX_TASKS {
        let index = (from + offset) % MAX_TASKS;
        if matches!(tasks[index].state, State::Ready | State::Running) && !tasks[index].idle {
            return Some(index);
        }
    }
    for offset in 1..MAX_TASKS {
        let index = (from + offset) % MAX_TASKS;
        if matches!(tasks[index].state, State::Ready | State::Running) && tasks[index].idle {
            return Some(index);
        }
    }
    None
}

/// Print the task table.  Used by the `tasks` shell command.
pub fn print_tasks() {
    let tasks = tasks();
    let current = current();
    crate::println!();
    crate::println!("Kernel tasks");
    crate::println!("------------------------------------------------------------");
    crate::println!("  Idx  Name        State      Runs        PID  Parent");
    for (index, task) in tasks.iter().enumerate() {
        if task.state == State::Empty {
            continue;
        }
        let marker = if index == current { '*' } else { ' ' };
        crate::println!(
            "  {}{:>2}  {:<10}  {:<8}  {:>5}  {:>10}  {:>10}",
            marker,
            index,
            task.name,
            task.state.name(),
            task.runs,
            task.pid,
            task.parent_pid
        );
    }
    let (timers, switches) = diagnostic_counts();
    crate::println!(
        "  Dispatch    : {} timer entries, {} context switches",
        timers,
        switches
    );
}

/// Slot index of the running task, or `None` before scheduling starts.
pub fn current_index() -> Option<usize> {
    let index = current();
    if index == NO_TASK {
        None
    } else {
        Some(index)
    }
}

/// Stable generation-tagged process identifier of the running task, or 0
/// before scheduling starts.
pub fn current_pid() -> u64 {
    let index = current();
    if index == NO_TASK {
        0
    } else {
        tasks()[index].pid
    }
}

/// Resolve a live tagged PID to its task slot.
pub fn slot_for_pid(pid: u64) -> Option<usize> {
    decode_pid(pid)
}

/// Whether `pid` names a live (including zombie) task with the exact
/// generation encoded in the PID.
pub fn pid_valid(pid: u64) -> bool {
    decode_pid(pid).is_some()
}

/// Current tagged PID of task slot `index`, or `None` when the slot is empty.
pub fn pid_of(index: usize) -> Option<u64> {
    if index >= MAX_TASKS || tasks()[index].state == State::Empty {
        return None;
    }
    Some(tasks()[index].pid)
}

/// Parent PID recorded for task slot `index` (0 means kernel/adopted).
pub fn parent_pid_of(index: usize) -> Option<u64> {
    if index >= MAX_TASKS || tasks()[index].state == State::Empty {
        return None;
    }
    Some(tasks()[index].parent_pid)
}

/// Whether the running task executes in a ring-3 address space.
pub fn current_is_user() -> bool {
    let index = current();
    index != NO_TASK && tasks()[index].cr3 != 0
}

/// Exit status of task slot `index` (0 for kernel tasks or empty slots).
pub fn exit_code(index: usize) -> i32 {
    if index >= MAX_TASKS {
        return 0;
    }
    tasks()[index].exit_code
}

/// Terminate the running ring-3 task after a CPU exception.
///
/// Called only for exceptions raised while executing ring-3 code.  The kernel
/// root is restored first, then the task is marked finished with a negative
/// exit status `-(vector + 1)` so user faults are distinguishable from a normal
/// `exit(1)`.  Joiners are woken and this context parks until the next timer
/// interrupt schedules another task; it never returns to ring 3.
pub fn terminate_user_fault(
    vector: u32,
    error: u32,
    instruction_pointer: u64,
    fault_address: u64,
) -> ! {
    interrupts::disable();
    crate::paging::switch_to(0);

    let index = current();
    let status = -((vector as i32) + 1);
    let name = if index != NO_TASK && index < MAX_TASKS {
        tasks()[index].name
    } else {
        "none"
    };
    if index != NO_TASK && index < MAX_TASKS {
        finish_slot(index, Some(status));
    }

    USER_FAULTS.fetch_add(1, Ordering::Relaxed);
    LAST_FAULT_VECTOR.store(vector, Ordering::Relaxed);
    LAST_FAULT_ERROR.store(error, Ordering::Relaxed);
    LAST_FAULT_IP.store(instruction_pointer as u32, Ordering::Relaxed);
    LAST_FAULT_IP_HIGH.store((instruction_pointer >> 32) as u32, Ordering::Relaxed);
    LAST_FAULT_STATUS.store(status as u32, Ordering::Relaxed);
    LAST_FAULT_ADDRESS.store(fault_address as u32, Ordering::Relaxed);
    LAST_FAULT_ADDRESS_HIGH.store((fault_address >> 32) as u32, Ordering::Relaxed);

    crate::println!(
        "\r\n  [FAULT] ring-3 task '{}' terminated: vector {} error {:#x} ip {:#x} addr {:#x}, exit status {}",
        name,
        vector,
        error,
        instruction_pointer,
        fault_address,
        status
    );

    loop {
        unsafe {
            core::arch::asm!("sti; hlt", options(nomem, nostack, preserves_flags));
        }
        interrupts::disable();
    }
}

/// Finish the running ring-3 task from a system call.
///
/// The user address space is left behind before the task is parked, so the
/// scheduler may switch to any task and `reap` can release the old root later.
/// This function never returns to ring 3.
pub fn finish_user(status: i32) -> ! {
    interrupts::disable();
    crate::paging::switch_to(0);
    let index = current();
    finish_slot(index, Some(status));
    loop {
        unsafe {
            core::arch::asm!("sti; hlt", options(nomem, nostack, preserves_flags));
        }
        interrupts::disable();
    }
}

/// Name of the running task, or `"none"` before the scheduler starts.
pub fn current_name() -> &'static str {
    let index = current();
    if index == NO_TASK {
        "none"
    } else {
        tasks()[index].name
    }
}

/// Number of task slots.
pub fn max_tasks() -> usize {
    MAX_TASKS
}

/// Number of tasks that currently occupy a slot (including the idle task).
pub fn count() -> usize {
    tasks()
        .iter()
        .filter(|task| task.state != State::Empty)
        .count()
}

/// Read-only snapshot of one task slot, for the `tasks` window.
#[derive(Clone, Copy)]
pub struct TaskInfo {
    pub name: &'static str,
    pub state: State,
    pub runs: u32,
}

/// Snapshot of slot `index`, or `None` when the slot is empty.
pub fn info(index: usize) -> Option<TaskInfo> {
    if index >= MAX_TASKS {
        return None;
    }
    let task = &tasks()[index];
    if task.state == State::Empty {
        return None;
    }
    Some(TaskInfo {
        name: task.name,
        state: task.state,
        runs: task.runs,
    })
}

// ---------------------------------------------------------------------------
// Scheduler self-test
// ---------------------------------------------------------------------------

const TEST_ITERATIONS: u32 = 4;
static TEST_COUNTS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
static TEST_DONE: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

fn test_task_a() {
    test_body(0);
}

fn test_task_b() {
    test_body(1);
}

fn test_body(index: usize) {
    for _ in 0..TEST_ITERATIONS {
        TEST_COUNTS[index].fetch_add(1, Ordering::Relaxed);
        // Give the timer a chance to preempt this task.
        interrupts::wait_ticks(1);
    }
    TEST_DONE[index].store(true, Ordering::Relaxed);
}

/// Spawn two counter tasks and verify that both ran and were preempted at
/// least once.  Bounded so a broken scheduler fails instead of hanging.
pub fn run_selftest() -> bool {
    TEST_COUNTS[0].store(0, Ordering::Relaxed);
    TEST_COUNTS[1].store(0, Ordering::Relaxed);
    TEST_DONE[0].store(false, Ordering::Relaxed);
    TEST_DONE[1].store(false, Ordering::Relaxed);

    let Some(slot_a) = spawn("test-a", test_task_a) else {
        crate::println!("  [6/25] context switch      : FAIL (no free task slot)");
        return false;
    };
    let Some(slot_b) = spawn("test-b", test_task_b) else {
        crate::println!("  [6/25] context switch      : FAIL (no free task slot)");
        return false;
    };

    let mut waited = 0u32;
    let mut done_a;
    let mut done_b;
    loop {
        done_a = TEST_DONE[0].load(Ordering::Relaxed);
        done_b = TEST_DONE[1].load(Ordering::Relaxed);
        if (done_a && done_b) || waited >= 100 {
            break;
        }
        interrupts::wait_ticks(1);
        waited += 1;
    }

    let tasks = tasks();
    let runs_a = tasks[slot_a].runs;
    let runs_b = tasks[slot_b].runs;
    let count_a = TEST_COUNTS[0].load(Ordering::Relaxed);
    let count_b = TEST_COUNTS[1].load(Ordering::Relaxed);

    let joined = join(slot_a, 50) && join(slot_b, 50);
    let reclaimed = reap(slot_a) && reap(slot_b);

    let passed = done_a
        && done_b
        && count_a == TEST_ITERATIONS
        && count_b == TEST_ITERATIONS
        && runs_a >= 2
        && runs_b >= 2
        && joined
        && reclaimed;

    crate::println!(
        "  [6/25] context switch      : {} (A: {} runs/{} loops, B: {} runs/{} loops, {})",
        if passed { "PASS" } else { "FAIL" },
        runs_a,
        count_a,
        runs_b,
        count_b,
        if reclaimed { "reclaimed" } else { "not reclaimed" }
    );
    passed
}

// ---------------------------------------------------------------------------
// Sleep/wakeup self-test
// ---------------------------------------------------------------------------

const SLEEP_TICKS: u32 = 5;
static SLEEP_START: AtomicU32 = AtomicU32::new(0);
static SLEEP_END: AtomicU32 = AtomicU32::new(0);
static SLEEP_OK: AtomicBool = AtomicBool::new(false);

fn sleep_task() {
    SLEEP_START.store(interrupts::ticks(), Ordering::Relaxed);
    let woke = sleep_ticks(SLEEP_TICKS);
    SLEEP_END.store(interrupts::ticks(), Ordering::Relaxed);
    SLEEP_OK.store(woke, Ordering::Relaxed);
}

/// Spawn a task that sleeps, verify that it was not scheduled while blocked and
/// that it resumed after its deadline.
pub fn run_sleep_selftest() -> bool {
    SLEEP_START.store(0, Ordering::Relaxed);
    SLEEP_END.store(0, Ordering::Relaxed);
    SLEEP_OK.store(false, Ordering::Relaxed);

    let Some(slot) = spawn("sleeper", sleep_task) else {
        crate::println!("  [7/25] sleep/wakeup        : FAIL (no free task slot)");
        return false;
    };

    let start = interrupts::ticks();
    while !SLEEP_OK.load(Ordering::Relaxed)
        && interrupts::ticks().wrapping_sub(start) < 200
        && tasks()[slot].state != State::Finished
    {
        sleep_ticks(1);
    }

    let runs = tasks()[slot].runs;
    let start_tick = SLEEP_START.load(Ordering::Relaxed);
    let end_tick = SLEEP_END.load(Ordering::Relaxed);
    let elapsed = end_tick.wrapping_sub(start_tick);
    let woke = SLEEP_OK.load(Ordering::Relaxed);
    let joined = join(slot, 50);
    let reclaimed = reap(slot);

    // A blocked task is scheduled once to enter sleep and once after waking.
    let passed = woke && elapsed >= SLEEP_TICKS && runs == 2 && joined && reclaimed;

    crate::println!(
        "  [7/25] sleep/wakeup        : {} (slept {} ticks, {} schedules, {})",
        if passed { "PASS" } else { "FAIL" },
        elapsed,
        runs,
        if reclaimed { "reclaimed" } else { "not reclaimed" }
    );
    passed
}

// ---------------------------------------------------------------------------
// Wait-queue self-test
// ---------------------------------------------------------------------------

static WAIT_TEST: WaitQueue = WaitQueue::new();
static WAIT_START: AtomicU32 = AtomicU32::new(0);
static WAIT_END: AtomicU32 = AtomicU32::new(0);
static WAIT_BLOCKED: AtomicBool = AtomicBool::new(false);
static WAIT_DONE: AtomicBool = AtomicBool::new(false);

static SLEEP_MUTEX: crate::sync::SleepMutex<u32> = crate::sync::SleepMutex::new(0);
static MUTEX_DONE: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static FIFO_QUEUE: WaitQueue = WaitQueue::new();
static FIFO_DONE: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static TIMEOUT_QUEUE: WaitQueue = WaitQueue::new();
static TIMEOUT_START: AtomicU32 = AtomicU32::new(0);
static TIMEOUT_END: AtomicU32 = AtomicU32::new(0);
static TIMEOUT_BLOCKED: AtomicBool = AtomicBool::new(false);
static TIMEOUT_DONE: AtomicBool = AtomicBool::new(false);
static TIMEOUT_MUTEX: crate::sync::SleepMutex<u32> = crate::sync::SleepMutex::new(0);
static ORPHAN_CHILD_SLOT: AtomicU32 = AtomicU32::new(u32::MAX);

fn mutex_task(index: usize) {
    {
        let mut value = SLEEP_MUTEX.lock();
        *value = value.wrapping_add(1);
        // Hold the lock across a sleep so the other task must block on it
        // instead of spinning or stealing it.
        sleep_ticks(3);
    }
    MUTEX_DONE[index].store(true, Ordering::Relaxed);
}

fn wait_task() {
    WAIT_START.store(interrupts::ticks(), Ordering::Relaxed);
    let blocked = WAIT_TEST.wait();
    WAIT_BLOCKED.store(blocked, Ordering::Relaxed);
    WAIT_END.store(interrupts::ticks(), Ordering::Relaxed);
    WAIT_DONE.store(true, Ordering::Relaxed);
}

fn fifo_waiter(index: usize) {
    FIFO_QUEUE.wait();
    FIFO_DONE[index].store(true, Ordering::Relaxed);
}

fn timeout_waiter() {
    TIMEOUT_START.store(interrupts::ticks(), Ordering::Relaxed);
    let blocked = TIMEOUT_QUEUE.wait_timeout(3);
    TIMEOUT_END.store(interrupts::ticks(), Ordering::Relaxed);
    TIMEOUT_BLOCKED.store(blocked, Ordering::Relaxed);
    TIMEOUT_DONE.store(true, Ordering::Relaxed);
}

fn gen_check_task() {}

fn orphan_parent_task() {
    let parent = current_pid();
    if let Some(slot) = spawn_with_parent("orphan-child", orphan_child_task, parent) {
        ORPHAN_CHILD_SLOT.store(slot as u32, Ordering::Relaxed);
    }
}

fn orphan_child_task() {
    sleep_ticks(1);
}

/// Spawn tasks that exercise the wait queues and process model: targeted
/// joins, FIFO wake order, wait deadlines, timed mutex acquisition,
/// generation-tagged PID reuse and orphan reparenting.
pub fn run_wait_selftest() -> bool {
    WAIT_START.store(0, Ordering::Relaxed);
    WAIT_END.store(0, Ordering::Relaxed);
    WAIT_BLOCKED.store(false, Ordering::Relaxed);
    WAIT_DONE.store(false, Ordering::Relaxed);

    let Some(slot) = spawn("waiter", wait_task) else {
        crate::println!("  [8/25] wait queue          : FAIL (no free task slot)");
        return false;
    };

    // Two ticks is enough for the waiter to be scheduled, register and block.
    sleep_ticks(2);
    let registered = WAIT_TEST.waiters() != 0;
    let woken = WAIT_TEST.wake_one();

    let wait_pid = pid_of(slot).unwrap_or(0);
    let joined = join(slot, 100);
    let exit_stats = exit_queue_stats(slot);
    let runs = tasks()[slot].runs;
    let elapsed = WAIT_END
        .load(Ordering::Relaxed)
        .wrapping_sub(WAIT_START.load(Ordering::Relaxed));
    let was_blocked = WAIT_BLOCKED.load(Ordering::Relaxed);
    let done = WAIT_DONE.load(Ordering::Relaxed);
    let reclaimed = reap(slot);

    // The joiner must have slept on this task's own exit queue and the
    // finishing task must have woken that queue.
    let join_ok = joined
        && exit_stats.map_or(false, |(blocks, wakeups)| blocks >= 1 && wakeups >= 1);

    // Reusing the just-freed slot must allocate a fresh PID generation and
    // invalidate the old tagged PID.
    let generation_ok = match spawn("gen-check", gen_check_task) {
        Some(new_slot) => {
            let new_pid = pid_of(new_slot).unwrap_or(0);
            let joined_new = join(new_slot, 100);
            let fresh_ok = wait_pid != 0
                && new_pid != 0
                && new_slot == slot
                && new_pid != wait_pid
                && pid_valid(new_pid)
                && !pid_valid(wait_pid)
                && slot_for_pid(new_pid) == Some(new_slot)
                && slot_for_pid(wait_pid).is_none();
            let reaped_new = reap(new_slot);
            joined_new && reaped_new && fresh_ok
        }
        None => false,
    };

    // FIFO wait queue: register two tasks in order, wake one and require the
    // first registered task (not the lowest slot or latest arrival) to resume.
    FIFO_DONE[0].store(false, Ordering::Relaxed);
    FIFO_DONE[1].store(false, Ordering::Relaxed);
    let fifo_ok = if let Some(slot_a) = spawn("fifo-a", || fifo_waiter(0)) {
        let start = interrupts::ticks();
        while FIFO_QUEUE.waiters().count_ones() != 1
            && interrupts::ticks().wrapping_sub(start) < 100
        {
            sleep_ticks(1);
        }
        if FIFO_QUEUE.waiters().count_ones() == 1 {
            if let Some(slot_b) = spawn("fifo-b", || fifo_waiter(1)) {
                let start = interrupts::ticks();
                while FIFO_QUEUE.waiters().count_ones() != 2
                    && interrupts::ticks().wrapping_sub(start) < 100
                {
                    sleep_ticks(1);
                }
                let both = FIFO_QUEUE.waiters().count_ones() == 2;
                let first = FIFO_QUEUE.wake_one();
                sleep_ticks(1);
                let first_only = FIFO_DONE[0].load(Ordering::Relaxed)
                    && !FIFO_DONE[1].load(Ordering::Relaxed)
                    && FIFO_QUEUE.waiters().count_ones() == 1;
                let second = FIFO_QUEUE.wake_one();
                let joined_a = join(slot_a, 100);
                let joined_b = join(slot_b, 100);
                let reaped_a = reap(slot_a);
                let reaped_b = reap(slot_b);
                both
                    && first
                    && first_only
                    && second
                    && joined_a
                    && joined_b
                    && reaped_a
                    && reaped_b
                    && FIFO_DONE[0].load(Ordering::Relaxed)
                    && FIFO_DONE[1].load(Ordering::Relaxed)
            } else {
                FIFO_QUEUE.wake_one();
                join(slot_a, 100);
                reap(slot_a);
                false
            }
        } else {
            false
        }
    } else {
        false
    };

    // A wait with a timeout must wake at its tick deadline even though nobody
    // calls wake_one, and must unregister itself from the queue.
    TIMEOUT_START.store(0, Ordering::Relaxed);
    TIMEOUT_END.store(0, Ordering::Relaxed);
    TIMEOUT_BLOCKED.store(false, Ordering::Relaxed);
    TIMEOUT_DONE.store(false, Ordering::Relaxed);
    let timeout_ok = if let Some(timeout_slot) = spawn("timeout", timeout_waiter) {
        let start = interrupts::ticks();
        while !TIMEOUT_DONE.load(Ordering::Relaxed)
            && interrupts::ticks().wrapping_sub(start) < 100
        {
            sleep_ticks(1);
        }
        let joined_timeout = join(timeout_slot, 100);
        let reaped_timeout = reap(timeout_slot);
        let timeout_elapsed = TIMEOUT_END
            .load(Ordering::Relaxed)
            .wrapping_sub(TIMEOUT_START.load(Ordering::Relaxed));
        joined_timeout
            && reaped_timeout
            && TIMEOUT_DONE.load(Ordering::Relaxed)
            && TIMEOUT_BLOCKED.load(Ordering::Relaxed)
            && timeout_elapsed >= 3
            && TIMEOUT_QUEUE.waiters() == 0
            && TIMEOUT_QUEUE.blocks() >= 1
            && TIMEOUT_QUEUE.wakeups() == 0
    } else {
        false
    };

    // Timed mutex acquisition: re-locking a mutex held by this task times out
    // and unregisters, so dropping the guard does not wake a stale waiter;
    // afterwards a timed lock succeeds.
    let lock_timeout_ok = {
        let guard = TIMEOUT_MUTEX.lock();
        let start = interrupts::ticks();
        let timed_out = TIMEOUT_MUTEX.lock_timeout(2).is_none();
        let lock_elapsed = interrupts::ticks().wrapping_sub(start);
        drop(guard);
        let acquired = TIMEOUT_MUTEX.lock_timeout(5).is_some();
        let (locks, blocks, wakeups) = TIMEOUT_MUTEX.stats();
        timed_out && lock_elapsed >= 2 && acquired && locks == 2 && blocks >= 1 && wakeups == 0
    };

    // A sleeping mutex must serialise two tasks: the second blocks while the
    // holder sleeps and is woken when the guard drops.
    MUTEX_DONE[0].store(false, Ordering::Relaxed);
    MUTEX_DONE[1].store(false, Ordering::Relaxed);
    let value_before = *SLEEP_MUTEX.lock();
    let (mutex_locks_before, _, _) = SLEEP_MUTEX.stats();
    let mutex_ok = match (
        spawn("mutex-a", || mutex_task(0)),
        spawn("mutex-b", || mutex_task(1)),
    ) {
        (Some(slot_a), Some(slot_b)) => {
            let joined_a = join(slot_a, 100);
            let joined_b = join(slot_b, 100);
            let ra = reap(slot_a);
            let rb = reap(slot_b);
            let (locks, blocks, wakeups) = SLEEP_MUTEX.stats();
            let value = *SLEEP_MUTEX.lock();
            let done_ok =
                MUTEX_DONE[0].load(Ordering::Relaxed) && MUTEX_DONE[1].load(Ordering::Relaxed);
            joined_a
                && joined_b
                && ra
                && rb
                && done_ok
                && value.wrapping_sub(value_before) == 2
                && locks.wrapping_sub(mutex_locks_before) == 2
                && blocks >= 1
                && wakeups >= 1
        }
        _ => false,
    };

    // Orphan reparenting: a parent spawns a kernel child and exits first; the
    // child must be adopted by the kernel (parent PID 0) and remain joinable.
    ORPHAN_CHILD_SLOT.store(u32::MAX, Ordering::Relaxed);
    let reparent_ok = match spawn("orphan-parent", orphan_parent_task) {
        Some(parent_slot) => {
            let joined_parent = join(parent_slot, 100);
            let reaped_parent = reap(parent_slot);
            let child_index = ORPHAN_CHILD_SLOT.load(Ordering::Relaxed);
            if child_index < MAX_TASKS as u32 {
                let child_slot = child_index as usize;
                let joined_child = join(child_slot, 200);
                let adopted = parent_pid_of(child_slot) == Some(0);
                let reaped_child = reap(child_slot);
                joined_parent && reaped_parent && joined_child && adopted && reaped_child
            } else {
                joined_parent && reaped_parent && false
            }
        }
        None => false,
    };

    // A blocking task is scheduled once to enter the wait and once to resume.
    let passed = registered
        && woken
        && joined
        && was_blocked
        && done
        && elapsed >= 2
        && runs == 2
        && reclaimed
        && join_ok
        && generation_ok
        && fifo_ok
        && timeout_ok
        && lock_timeout_ok
        && mutex_ok
        && reparent_ok;

    crate::println!(
        "  [8/25] wait queue          : {} (blocked {} ticks, {} wakeup, {}, {}, {}, {}, {}, {}, {}, {})",
        if passed { "PASS" } else { "FAIL" },
        elapsed,
        if woken { 1 } else { 0 },
        if join_ok { "per-task join" } else { "join queue error" },
        if mutex_ok { "sleeping mutex ok" } else { "sleeping mutex error" },
        if fifo_ok { "FIFO ok" } else { "FIFO error" },
        if timeout_ok { "timeout ok" } else { "timeout error" },
        if lock_timeout_ok { "lock timeout ok" } else { "lock timeout error" },
        if generation_ok { "generation ok" } else { "generation error" },
        if reparent_ok { "reparent ok" } else { "reparent error" },
        if reclaimed { "reclaimed" } else { "not reclaimed" }
    );
    passed
}
