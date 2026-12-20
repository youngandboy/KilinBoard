use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

/// Single-producer / single-consumer byte ring buffer.
///
/// `push` is intended to run from the UART RX interrupt and `pop` from the
/// owning consumer task. Head/tail use release/acquire ordering so the buffer
/// payload is visible across the interrupt/task boundary.
pub struct Ring<const N: usize> {
    buf: UnsafeCell<[u8; N]>,
    head: AtomicUsize,
    tail: AtomicUsize,
}

// SAFETY: only one producer writes at `head` and only one consumer reads at
// `tail`; indices are published with Release/Acquire atomics.
unsafe impl<const N: usize> Sync for Ring<N> {}

impl<const N: usize> Ring<N> {
    pub const fn new() -> Self {
        Ring {
            buf: UnsafeCell::new([0; N]),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    /// Push one byte. Returns false when the ring is full.
    pub fn push(&self, b: u8) -> bool {
        let head = self.head.load(Ordering::Relaxed);
        let next = (head + 1) % N;
        if next == self.tail.load(Ordering::Acquire) {
            return false;
        }
        // SAFETY: producer owns `head`; consumer never reads this slot until
        // `head` is published below with Release ordering.
        unsafe {
            (*self.buf.get())[head] = b;
        }
        self.head.store(next, Ordering::Release);
        true
    }

    /// Pop one byte, or None when empty.
    pub fn pop(&self) -> Option<u8> {
        let tail = self.tail.load(Ordering::Relaxed);
        if tail == self.head.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: consumer owns `tail`; producer never overwrites this slot
        // until `tail` is published below with Release ordering.
        let b = unsafe { (*self.buf.get())[tail] };
        self.tail.store((tail + 1) % N, Ordering::Release);
        Some(b)
    }
}
