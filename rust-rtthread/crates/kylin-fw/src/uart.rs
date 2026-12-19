use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use stm32f1xx_hal::pac::interrupt;

use crate::hw::{rd, set_bits};

const CAP: usize = 512;

const USART1_SR: u32 = 0x4001_3800;
const USART1_DR: u32 = 0x4001_3804;
const USART1_CR1: u32 = 0x4001_380C;

const USART2_SR: u32 = 0x4000_4400;
const USART2_DR: u32 = 0x4000_4404;
const USART2_CR1: u32 = 0x4000_440C;

const NVIC_ISER1: u32 = 0xE000_E104;

struct Ring {
    buf: UnsafeCell<[u8; CAP]>,
    head: AtomicUsize,
    tail: AtomicUsize,
}

/* Single-producer (UART interrupt) / single-consumer (main loop) ring. */
unsafe impl Sync for Ring {}

impl Ring {
    const fn new() -> Self {
        Ring {
            buf: UnsafeCell::new([0; CAP]),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    fn push(&self, b: u8) {
        let head = self.head.load(Ordering::Relaxed);
        let next = (head + 1) % CAP;
        if next == self.tail.load(Ordering::Acquire) {
            return;
        }
        unsafe {
            (*self.buf.get())[head] = b;
        }
        self.head.store(next, Ordering::Release);
    }

    fn pop(&self) -> Option<u8> {
        let tail = self.tail.load(Ordering::Relaxed);
        if tail == self.head.load(Ordering::Acquire) {
            return None;
        }
        let b = unsafe { (*self.buf.get())[tail] };
        self.tail.store((tail + 1) % CAP, Ordering::Release);
        Some(b)
    }
}

static RING1: Ring = Ring::new();
static RING2: Ring = Ring::new();

pub fn init() {
    unsafe {
        /* RXNEIE on both USARTs, then NVIC ISER1 bits for IRQ 37/38. */
        set_bits(USART1_CR1, 1 << 5);
        set_bits(USART2_CR1, 1 << 5);
        set_bits(NVIC_ISER1, (1 << 5) | (1 << 6));
    }
}

pub fn read1() -> Option<u8> {
    RING1.pop()
}

pub fn read2() -> Option<u8> {
    RING2.pop()
}

#[interrupt]
fn USART1() {
    unsafe {
        let sr = rd(USART1_SR);
        let dr = rd(USART1_DR) as u8;
        if (sr & (1 << 5)) != 0 {
            RING1.push(dr);
        }
    }
}

#[interrupt]
fn USART2() {
    unsafe {
        let sr = rd(USART2_SR);
        let dr = rd(USART2_DR) as u8;
        if (sr & (1 << 5)) != 0 {
            RING2.push(dr);
        }
    }
}
