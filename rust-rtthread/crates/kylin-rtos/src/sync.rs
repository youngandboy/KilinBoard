//! Synchronization primitives backed by critical-section-protected cells.
//!
//! SAFETY: each object protects its interior with PRIMASK critical sections
//! (all public methods run in task context). Wait/wake logic only touches the
//! task table from `block_current`/`wake_*`, which mask interrupts internally.

use core::cell::UnsafeCell;
use core::sync::atomic::Ordering;

use cortex_m::interrupt;

use super::{block_current, now_ms, wake_all, wake_one, CURRENT};

pub struct Semaphore {
    count: UnsafeCell<u32>,
}

unsafe impl Sync for Semaphore {}

impl Semaphore {
    pub const fn new(count: u32) -> Self {
        Semaphore {
            count: UnsafeCell::new(count),
        }
    }

    fn id(&self) -> u32 {
        self as *const _ as u32
    }

    pub fn post(&self) {
        interrupt::free(|_| unsafe {
            let c = &mut *self.count.get();
            *c = c.saturating_add(1);
        });
        wake_one(self.id());
    }

    pub fn take(&self, timeout_ms: Option<u32>) -> bool {
        let deadline = timeout_ms.map(|ms| now_ms().wrapping_add(ms));
        loop {
            let got = interrupt::free(|_| unsafe {
                let c = &mut *self.count.get();
                if *c > 0 {
                    *c -= 1;
                    true
                } else {
                    false
                }
            });
            if got {
                return true;
            }
            let block_ms = match deadline {
                Some(d) => {
                    let now = now_ms();
                    if now.wrapping_sub(d) as i32 >= 0 {
                        return false;
                    }
                    Some(d.wrapping_sub(now))
                }
                None => None,
            };
            if timeout_ms.is_none() && CURRENT.load(Ordering::Relaxed) < 0 {
                return false;
            }
            block_current(self.id(), block_ms);
        }
    }
}

struct QueueState<T: Copy, const N: usize> {
    items: [Option<T>; N],
    head: usize,
    len: usize,
}

pub struct MessageQueue<T: Copy, const N: usize> {
    state: UnsafeCell<QueueState<T, N>>,
}

unsafe impl<T: Copy, const N: usize> Sync for MessageQueue<T, N> {}

impl<T: Copy, const N: usize> MessageQueue<T, N> {
    pub const fn new() -> Self {
        MessageQueue {
            state: UnsafeCell::new(QueueState {
                items: [None; N],
                head: 0,
                len: 0,
            }),
        }
    }

    fn id(&self) -> u32 {
        self as *const _ as u32
    }

    pub fn push(&self, item: T, timeout_ms: Option<u32>) -> bool {
        let deadline = timeout_ms.map(|ms| now_ms().wrapping_add(ms));
        loop {
            let pushed = interrupt::free(|_| unsafe {
                let s = &mut *self.state.get();
                if s.len < N {
                    let idx = (s.head + s.len) % N;
                    s.items[idx] = Some(item);
                    s.len += 1;
                    true
                } else {
                    false
                }
            });
            if pushed {
                wake_one(self.id());
                return true;
            }
            let block_ms = match deadline {
                Some(d) => {
                    let now = now_ms();
                    if now.wrapping_sub(d) as i32 >= 0 {
                        return false;
                    }
                    Some(d.wrapping_sub(now))
                }
                None => None,
            };
            if timeout_ms.is_none() && CURRENT.load(Ordering::Relaxed) < 0 {
                return false;
            }
            block_current(self.id(), block_ms);
        }
    }

    pub fn pop(&self, timeout_ms: Option<u32>) -> Option<T> {
        let deadline = timeout_ms.map(|ms| now_ms().wrapping_add(ms));
        loop {
            let got = interrupt::free(|_| unsafe {
                let s = &mut *self.state.get();
                if s.len > 0 {
                    let idx = s.head;
                    let item = s.items[idx].take();
                    s.head = (s.head + 1) % N;
                    s.len -= 1;
                    item
                } else {
                    None
                }
            });
            if got.is_some() {
                wake_one(self.id());
                return got;
            }
            let block_ms = match deadline {
                Some(d) => {
                    let now = now_ms();
                    if now.wrapping_sub(d) as i32 >= 0 {
                        return None;
                    }
                    Some(d.wrapping_sub(now))
                }
                None => None,
            };
            if timeout_ms.is_none() && CURRENT.load(Ordering::Relaxed) < 0 {
                return None;
            }
            block_current(self.id(), block_ms);
        }
    }
}

impl<T: Copy, const N: usize> Default for MessageQueue<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct EventGroup {
    bits: UnsafeCell<u32>,
}

unsafe impl Sync for EventGroup {}

impl EventGroup {
    pub const fn new() -> Self {
        EventGroup {
            bits: UnsafeCell::new(0),
        }
    }

    fn id(&self) -> u32 {
        self as *const _ as u32
    }

    pub fn set(&self, mask: u32) {
        interrupt::free(|_| unsafe {
            let b = &mut *self.bits.get();
            *b |= mask;
        });
        wake_all(self.id());
    }

    pub fn clear(&self, mask: u32) {
        interrupt::free(|_| unsafe {
            let b = &mut *self.bits.get();
            *b &= !mask;
        });
    }

    pub fn wait(&self, mask: u32, clear: bool, timeout_ms: Option<u32>) -> u32 {
        if mask == 0 {
            return 0;
        }
        let deadline = timeout_ms.map(|ms| now_ms().wrapping_add(ms));
        loop {
            let got = interrupt::free(|_| unsafe {
                let b = &mut *self.bits.get();
                if (*b & mask) == mask {
                    let r = *b & mask;
                    if clear {
                        *b &= !mask;
                    }
                    Some(r)
                } else {
                    None
                }
            });
            if let Some(r) = got {
                return r;
            }
            let block_ms = match deadline {
                Some(d) => {
                    let now = now_ms();
                    if now.wrapping_sub(d) as i32 >= 0 {
                        return 0;
                    }
                    Some(d.wrapping_sub(now))
                }
                None => None,
            };
            if timeout_ms.is_none() && CURRENT.load(Ordering::Relaxed) < 0 {
                return 0;
            }
            block_current(self.id(), block_ms);
        }
    }
}

impl Default for EventGroup {
    fn default() -> Self {
        Self::new()
    }
}
