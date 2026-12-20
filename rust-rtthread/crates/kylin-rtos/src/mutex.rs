//! Recursive mutex with priority inheritance.
//!
//! SAFETY: owner/hold/waiter metadata is mutated only under PRIMASK critical
//! sections. The guarded payload is accessed only through a `MutexGuard`.
//! A blocked waiter links itself to its owner via `wait_mutex`/`wait_owner`;
//! ownership transfer and timeout cleanup update the graph and recompute
//! effective priorities immediately.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::Ordering;

use cortex_m::interrupt;

use super::{
    now_ms, preempt_if_needed, recompute_priorities, schedule, tasks_mut, TaskState, CURRENT,
    MAX_TASKS, NO_TASK, PRE_SCHED_OWNER,
};

enum LockStep {
    Acquired,
    Blocked,
    Timeout,
}

pub struct Mutex<T> {
    owner: UnsafeCell<i32>,
    hold: UnsafeCell<u32>,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(data: T) -> Self {
        Mutex {
            owner: UnsafeCell::new(NO_TASK),
            hold: UnsafeCell::new(0),
            data: UnsafeCell::new(data),
        }
    }

    fn id(&self) -> u32 {
        self as *const _ as u32
    }

    pub fn lock(&self) -> MutexGuard<'_, T> {
        loop {
            if let Some(g) = self.lock_internal(None) {
                return g;
            }
        }
    }

    pub fn lock_timeout(&self, ms: u32) -> Option<MutexGuard<'_, T>> {
        self.lock_internal(Some(ms))
    }

    fn lock_internal(&self, timeout_ms: Option<u32>) -> Option<MutexGuard<'_, T>> {
        let id = self.id();
        let deadline = timeout_ms.map(|ms| now_ms().wrapping_add(ms));
        loop {
            let step = interrupt::free(|_| unsafe {
                let cur = CURRENT.load(Ordering::Relaxed);
                let owner_id = if cur < 0 { PRE_SCHED_OWNER } else { cur };
                let owner = &mut *self.owner.get();
                let hold = &mut *self.hold.get();

                if *hold == 0 {
                    *owner = owner_id;
                    *hold = 1;
                    return LockStep::Acquired;
                }
                if *owner == owner_id {
                    *hold = hold.saturating_add(1);
                    return LockStep::Acquired;
                }
                if cur < 0 || cur as usize >= MAX_TASKS {
                    return LockStep::Timeout;
                }
                if let Some(d) = deadline {
                    if now_ms().wrapping_sub(d) as i32 >= 0 {
                        return LockStep::Timeout;
                    }
                }

                let ts = tasks_mut();
                let t = &mut ts[cur as usize];
                t.state = TaskState::Blocked;
                t.wait_channel = id;
                t.wait_mutex = id;
                t.wait_owner = *owner;
                t.wake_tick = deadline.unwrap_or(u32::MAX);
                recompute_priorities(ts);
                LockStep::Blocked
            });

            match step {
                LockStep::Acquired => return Some(MutexGuard { lock: self }),
                LockStep::Timeout => return None,
                LockStep::Blocked => {
                    schedule();
                    let cur = CURRENT.load(Ordering::Relaxed);
                    let (ours, expired) = interrupt::free(|_| unsafe {
                        let owner = *self.owner.get();
                        let ours = cur >= 0 && owner == cur;
                        let mut expired = false;
                        if !ours {
                            expired = match deadline {
                                Some(d) => now_ms().wrapping_sub(d) as i32 >= 0,
                                None => false,
                            };
                            if expired {
                                let ts = tasks_mut();
                                if cur >= 0 && (cur as usize) < MAX_TASKS {
                                    let t = &mut ts[cur as usize];
                                    if t.wait_mutex == id {
                                        t.wait_mutex = 0;
                                        t.wait_owner = NO_TASK;
                                    }
                                    t.wait_channel = 0;
                                    t.wake_tick = u32::MAX;
                                }
                                recompute_priorities(ts);
                            }
                        }
                        (ours, expired)
                    });
                    if ours {
                        return Some(MutexGuard { lock: self });
                    }
                    if expired {
                        return None;
                    }
                }
            }
        }
    }

    fn unlock(&self) {
        let id = self.id();
        let released = interrupt::free(|_| unsafe {
            let cur = CURRENT.load(Ordering::Relaxed);
            let owner_id = if cur < 0 { PRE_SCHED_OWNER } else { cur };
            let owner = &mut *self.owner.get();
            let hold = &mut *self.hold.get();
            if *owner != owner_id || *hold == 0 {
                return false;
            }
            if *hold > 1 {
                *hold -= 1;
                return false;
            }
            *hold = 0;
            if cur < 0 {
                *owner = NO_TASK;
                return false;
            }

            let ts = tasks_mut();
            let mut best = NO_TASK;
            let mut best_prio = u8::MAX;
            for i in 0..MAX_TASKS {
                let t = &ts[i];
                if t.state == TaskState::Blocked
                    && t.wait_mutex == id
                    && (best < 0 || t.priority < best_prio)
                {
                    best = i as i32;
                    best_prio = t.priority;
                }
            }
            if best >= 0 {
                *owner = best;
                *hold = 1;
                let w = &mut ts[best as usize];
                w.state = TaskState::Ready;
                w.wait_channel = 0;
                w.wait_mutex = 0;
                w.wait_owner = NO_TASK;
                w.wake_tick = u32::MAX;
                w.slice = super::TIME_SLICE_TICKS;
                for i in 0..MAX_TASKS {
                    if i as i32 != best {
                        let t = &mut ts[i];
                        if t.state == TaskState::Blocked && t.wait_mutex == id {
                            t.wait_owner = best;
                        }
                    }
                }
            } else {
                *owner = NO_TASK;
            }
            recompute_priorities(ts);
            true
        });
        if released {
            preempt_if_needed();
        }
    }
}

pub struct MutexGuard<'a, T> {
    lock: &'a Mutex<T>,
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.unlock();
    }
}
