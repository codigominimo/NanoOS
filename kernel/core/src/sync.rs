//! Synchronisation primitives: an interrupt-safe spinlock and wait queues.
//!
//! Nano OS is single-CPU and preemptive, so a lock only has to keep the timer
//! interrupt (and therefore another task) out of a critical section.  Both
//! primitives save the previous interrupt state and restore it on release, so
//! they can be used from task context, from an interrupt handler, or nested.
//!
//! A [`WaitQueue`] holds one bit per task slot plus a FIFO order list: a
//! blocked task registers before it gives up the CPU, and a waker releases the
//! oldest registered task and marks it ready.  Registration and blocking happen
//! with interrupts disabled, which closes the lost-wakeup window between "the
//! queue is empty" and "this task is asleep".

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::interrupts;

/// A mutual-exclusion lock that disables interrupts while it is held.
///
/// The critical section therefore cannot be interrupted, which is what makes a
/// non-atomic data structure safe on a single CPU.  Spinning only happens if an
/// interrupt handler tries to take a lock that task context already holds; the
/// locking rules in this crate forbid that nesting.
pub struct SpinLock<T> {
    locked: AtomicBool,
    data: UnsafeCell<T>,
}

// The lock serialises all access, so sharing across tasks is sound as long as
// the payload itself could be sent between threads.
unsafe impl<T: Send> Sync for SpinLock<T> {}
unsafe impl<T: Send> Send for SpinLock<T> {}

/// RAII guard returned by [`SpinLock::lock`].
pub struct SpinLockGuard<'a, T> {
    lock: &'a SpinLock<T>,
    restore: bool,
}

impl<T> SpinLock<T> {
    pub const fn new(data: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            data: UnsafeCell::new(data),
        }
    }

    /// Acquire the lock, disabling interrupts for the duration.
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        let restore = interrupts::enabled();
        interrupts::disable();
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        SpinLockGuard { lock: self, restore }
    }

    /// Acquire the lock without spinning.  Returns `None` when it is held.
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        let restore = interrupts::enabled();
        interrupts::disable();
        if self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            if restore {
                interrupts::enable();
            }
            return None;
        }
        Some(SpinLockGuard { lock: self, restore })
    }
}

impl<T> Deref for SpinLockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for SpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for SpinLockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.restore {
            interrupts::enable();
        }
    }
}

const MAX_WAITERS: usize = 8;

/// Blocked-task bitmask plus the order in which tasks registered.
struct WaitOrder {
    mask: u32,
    order: [u8; MAX_WAITERS],
    head: u8,
    len: u8,
}

impl WaitOrder {
    const fn new() -> Self {
        Self {
            mask: 0,
            order: [0; MAX_WAITERS],
            head: 0,
            len: 0,
        }
    }

    fn push(&mut self, index: usize) {
        if index >= MAX_WAITERS {
            return;
        }
        let bit = 1u32 << index;
        if self.mask & bit != 0 || self.len as usize >= MAX_WAITERS {
            return;
        }
        let tail = (self.head as usize + self.len as usize) % MAX_WAITERS;
        self.order[tail] = index as u8;
        self.len += 1;
        self.mask |= bit;
    }

    fn remove(&mut self, index: usize) {
        if index >= MAX_WAITERS {
            return;
        }
        let bit = 1u32 << index;
        if self.mask & bit == 0 {
            return;
        }
        self.mask &= !bit;
        let len = self.len as usize;
        let mut position = None;
        for offset in 0..len {
            let slot = (self.head as usize + offset) % MAX_WAITERS;
            if self.order[slot] as usize == index {
                position = Some(offset);
                break;
            }
        }
        if let Some(position) = position {
            for offset in position..len.saturating_sub(1) {
                let from = (self.head as usize + offset + 1) % MAX_WAITERS;
                let to = (self.head as usize + offset) % MAX_WAITERS;
                self.order[to] = self.order[from];
            }
            self.len -= 1;
        }
    }

    fn pop_front(&mut self) -> Option<usize> {
        while self.len > 0 {
            let index = self.order[self.head as usize] as usize;
            self.head = ((self.head as usize + 1) % MAX_WAITERS) as u8;
            self.len -= 1;
            if index < MAX_WAITERS {
                let bit = 1u32 << index;
                if self.mask & bit != 0 {
                    self.mask &= !bit;
                    return Some(index);
                }
            }
        }
        self.mask = 0;
        None
    }
}

/// A FIFO set of sleeping tasks plus the counters used by diagnostics.
pub struct WaitQueue {
    /// Bitmask and FIFO order of blocked task slots (guarded by a spin lock).
    state: SpinLock<WaitOrder>,
    /// Number of wake-ups that found at least one waiter.
    wakeups: AtomicU32,
    /// Number of calls that had to block.
    blocks: AtomicU32,
}

impl WaitQueue {
    pub const fn new() -> Self {
        Self {
            state: SpinLock::new(WaitOrder::new()),
            wakeups: AtomicU32::new(0),
            blocks: AtomicU32::new(0),
        }
    }

    /// Mask of blocked task slots.
    pub fn waiters(&self) -> u32 {
        self.state.lock().mask
    }
    /// How many wake-ups actually released a task.
    pub fn wakeups(&self) -> u32 {
        self.wakeups.load(Ordering::Relaxed)
    }

    /// How many callers had to block on this queue.
    pub fn blocks(&self) -> u32 {
        self.blocks.load(Ordering::Relaxed)
    }

    /// Block until [`wake_one`](Self::wake_one) or [`wake_all`](Self::wake_all)
    /// selects this task.  Returns false when called before the scheduler runs.
    pub fn wait(&self) -> bool {
        self.wait_until(|| false)
    }

    /// Block until a wake-up or until `ticks` timer ticks have elapsed.
    pub fn wait_timeout(&self, ticks: u32) -> bool {
        if ticks == 0 {
            return false;
        }
        let deadline = interrupts::ticks().wrapping_add(ticks);
        crate::task::wait_on(self, deadline, || false)
    }

    /// Block until `condition` is true or a wake-up arrives.
    ///
    /// The condition is evaluated with interrupts disabled after this task has
    /// registered itself, so a producer that runs in an interrupt handler
    /// cannot slip between the check and the block.
    pub fn wait_until(&self, condition: impl Fn() -> bool) -> bool {
        crate::task::wait_on(self, u32::MAX, condition)
    }

    /// Block until `condition` is true, a wake-up arrives, or `ticks` ticks
    /// have elapsed since the call.
    pub fn wait_until_timeout(&self, ticks: u32, condition: impl Fn() -> bool) -> bool {
        if ticks == 0 {
            return false;
        }
        let deadline = interrupts::ticks().wrapping_add(ticks);
        crate::task::wait_on(self, deadline, condition)
    }

    pub(crate) fn register(&self, index: usize) {
        self.state.lock().push(index);
        self.blocks.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn unregister(&self, index: usize) {
        self.state.lock().remove(index);
    }

    /// Wake one waiter, if any.  Safe to call from interrupt context.
    /// Waiters already released by a deadline are skipped.
    pub fn wake_one(&self) -> bool {
        while let Some(index) = self.take_one() {
            if crate::task::wake(index) {
                self.wakeups.fetch_add(1, Ordering::Relaxed);
                return true;
            }
        }
        false
    }

    /// Wake every waiter.  Returns how many tasks were released.
    pub fn wake_all(&self) -> u32 {
        let mut woken = 0;
        while let Some(index) = self.take_one() {
            if crate::task::wake(index) {
                woken += 1;
            }
        }
        if woken > 0 {
            self.wakeups.fetch_add(1, Ordering::Relaxed);
        }
        woken
    }

    fn take_one(&self) -> Option<usize> {
        self.state.lock().pop_front()
    }
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// A mutual-exclusion lock whose waiters sleep on a [`WaitQueue`].
///
/// Unlike [`SpinLock`], the holder keeps interrupts enabled and may be
/// preempted (or block) while holding the lock; a second task that tries to
/// lock blocks instead of spinning and is woken when the holder releases it.
/// The lock must be taken from task context with interrupts enabled; if it is
/// contended with interrupts disabled there is no way to sleep, so the caller
/// spins (and would deadlock if the holder cannot run, matching the usual
/// single-CPU rule that interrupt-disabled code must not block).
pub struct SleepMutex<T> {
    locked: AtomicBool,
    waiters: WaitQueue,
    locks: AtomicU32,
    blocks: AtomicU32,
    data: UnsafeCell<T>,
}

// The lock serialises all access, so sharing across tasks is sound as long as
// the payload itself could be sent between threads.
unsafe impl<T: Send> Sync for SleepMutex<T> {}
unsafe impl<T: Send> Send for SleepMutex<T> {}

/// RAII guard returned by [`SleepMutex::lock`].
pub struct SleepMutexGuard<'a, T> {
    mutex: &'a SleepMutex<T>,
}

impl<T> SleepMutex<T> {
    pub const fn new(data: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            waiters: WaitQueue::new(),
            locks: AtomicU32::new(0),
            blocks: AtomicU32::new(0),
            data: UnsafeCell::new(data),
        }
    }

    fn try_acquire(&self) -> bool {
        self.locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    /// Acquire the lock, sleeping on the wait queue while another task holds
    /// it.  Interrupts are restored to their previous state before returning.
    pub fn lock(&self) -> SleepMutexGuard<'_, T> {
        let restore = interrupts::enabled();
        loop {
            interrupts::disable();
            if self.try_acquire() {
                self.locks.fetch_add(1, Ordering::Relaxed);
                if restore {
                    interrupts::enable();
                }
                return SleepMutexGuard { mutex: self };
            }
            if restore {
                self.blocks.fetch_add(1, Ordering::Relaxed);
                interrupts::enable();
                self.waiters
                    .wait_until(|| !self.locked.load(Ordering::Acquire));
            } else {
                // Cannot sleep with interrupts masked; keep interrupts in
                // their disabled state and retry with a spin hint.
                core::hint::spin_loop();
            }
        }
    }

    /// Try to acquire the lock, giving up after `ticks` timer ticks if another
    /// task keeps it.  Restores the caller's interrupt state before returning;
    /// `None` means the lock was still held when the timeout expired.
    pub fn lock_timeout(&self, ticks: u32) -> Option<SleepMutexGuard<'_, T>> {
        let restore = interrupts::enabled();
        let start = interrupts::ticks();
        let deadline = start.wrapping_add(ticks);
        loop {
            interrupts::disable();
            if self.try_acquire() {
                self.locks.fetch_add(1, Ordering::Relaxed);
                if restore {
                    interrupts::enable();
                }
                return Some(SleepMutexGuard { mutex: self });
            }
            if !restore {
                let elapsed = interrupts::ticks().wrapping_sub(start);
                if ticks == 0 || elapsed >= ticks {
                    return None;
                }
                core::hint::spin_loop();
                continue;
            }
            self.blocks.fetch_add(1, Ordering::Relaxed);
            interrupts::enable();
            let now = interrupts::ticks();
            let remaining = deadline.wrapping_sub(now);
            if ticks == 0 || remaining == 0 || remaining >= 0x8000_0000 {
                interrupts::enable();
                return None;
            }
            self.waiters
                .wait_until_timeout(remaining, || !self.locked.load(Ordering::Acquire));
        }
    }

    /// (successful acquisitions, contended waits, wake-ups) counters.
    pub fn stats(&self) -> (u32, u32, u32) {
        (
            self.locks.load(Ordering::Relaxed),
            self.blocks.load(Ordering::Relaxed),
            self.waiters.wakeups(),
        )
    }
}

impl<T> Deref for SleepMutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T> DerefMut for SleepMutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<T> Drop for SleepMutexGuard<'_, T> {
    fn drop(&mut self) {
        // Publish the unlock and wake a waiter as one interrupt-safe step so a
        // timer tick cannot split the two operations.
        let restore = interrupts::enabled();
        interrupts::disable();
        self.mutex.locked.store(false, Ordering::Release);
        self.mutex.waiters.wake_one();
        if restore {
            interrupts::enable();
        }
    }
}
