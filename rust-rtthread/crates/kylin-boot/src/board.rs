use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

use cortex_m_rt::exception;

// Low-level, single-threaded bootloader board I/O helpers.
// SAFETY: these functions touch raw registers and are only called from the
// single-threaded boot path before the application starts.

const RCC_BASE: u32 = 0x4002_1000;
const RCC_CR: u32 = RCC_BASE;
const RCC_CFGR: u32 = RCC_BASE + 0x04;
const RCC_APB2ENR: u32 = RCC_BASE + 0x18;
const FLASH_ACR: u32 = 0x4002_2000;

const GPIOA_BASE: u32 = 0x4001_0800;
const GPIOB_BASE: u32 = 0x4001_0C00;
const GPIOC_BASE: u32 = 0x4001_1000;
const USART1_BASE: u32 = 0x4001_3800;
const USART1_SR: u32 = USART1_BASE;
const USART1_DR: u32 = USART1_BASE + 0x04;
const USART1_BRR: u32 = USART1_BASE + 0x08;
const USART1_CR1: u32 = USART1_BASE + 0x0C;

static TICKS: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
pub(crate) unsafe fn rd(addr: u32) -> u32 {
    read_volatile(addr as *const u32)
}

#[inline(always)]
pub(crate) unsafe fn wr(addr: u32, value: u32) {
    write_volatile(addr as *mut u32, value)
}

#[inline(always)]
pub(crate) unsafe fn set_bits(addr: u32, mask: u32) {
    wr(addr, rd(addr) | mask);
}

#[inline(always)]
pub(crate) unsafe fn clear_bits(addr: u32, mask: u32) {
    wr(addr, rd(addr) & !mask);
}

#[exception]
fn SysTick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn now() -> u32 {
    TICKS.load(Ordering::Relaxed)
}

pub(crate) fn elapsed(start: u32) -> u32 {
    now().wrapping_sub(start)
}

pub(crate) unsafe fn clock_init() {
    /* HSE 12 MHz -> PLL x6 -> 72 MHz, AHB/APB1/APB2 prescalers. */
    set_bits(RCC_CR, 1 << 16);
    while (rd(RCC_CR) & (1 << 17)) == 0 {}
    wr(FLASH_ACR, (rd(FLASH_ACR) & !0x7) | 0x2);
    clear_bits(
        RCC_CFGR,
        (0xF << 18) | (0x7 << 8) | (0x7 << 11) | (1 << 16) | 0x3,
    );
    set_bits(RCC_CFGR, (0x4 << 18) | (1 << 16) | (0x4 << 8));
    set_bits(RCC_CR, 1 << 24);
    while (rd(RCC_CR) & (1 << 25)) == 0 {}
    set_bits(RCC_CFGR, 0x2);
    while (rd(RCC_CFGR) & (0x3 << 2)) != (0x2 << 2) {}
}

pub(crate) unsafe fn time_init() {
    let syst_csr = 0xE000_E010u32;
    let syst_rvr = 0xE000_E014u32;
    let syst_cvr = 0xE000_E018u32;
    wr(syst_csr, 0);
    wr(syst_rvr, 71_999);
    wr(syst_cvr, 0);
    wr(syst_csr, 0x7);
}

pub(crate) unsafe fn uart_init() {
    set_bits(RCC_APB2ENR, (1 << 2) | (1 << 14));
    /* PA9 AF push-pull 50MHz, PA10 floating input. */
    modify_gpio(GPIOA_BASE + 0x04, 0xF << 4, 0xB << 4);
    modify_gpio(GPIOA_BASE + 0x04, 0xF << 8, 0x4 << 8);
    wr(USART1_CR1, 0);
    wr(USART1_BRR, 625); /* 72 MHz / (16 * 115200) */
    wr(USART1_CR1, (1 << 13) | (1 << 3) | (1 << 2));
}

unsafe fn modify_gpio(addr: u32, clear: u32, set: u32) {
    wr(addr, (rd(addr) & !clear) | set);
}

pub(crate) unsafe fn putc(ch: u8) {
    while (rd(USART1_SR) & (1 << 7)) == 0 {}
    wr(USART1_DR, ch as u32);
}

pub(crate) unsafe fn puts(s: &str) {
    for &b in s.as_bytes() {
        putc(b);
    }
}

pub(crate) unsafe fn getc(timeout_ms: u32) -> Option<u8> {
    let start = now();
    loop {
        if (rd(USART1_SR) & (1 << 5)) != 0 {
            return Some(rd(USART1_DR) as u8);
        }
        if elapsed(start) >= timeout_ms {
            return None;
        }
    }
}

pub(crate) unsafe fn print_hex32(v: u32) {
    let hex = b"0123456789abcdef";
    puts("0x");
    for shift in (0..8).rev() {
        putc(hex[((v >> (shift * 4)) & 0xF) as usize]);
    }
}

pub(crate) unsafe fn delay(count: u32) {
    let mut i = count;
    while i > 0 {
        i -= 1;
        core::hint::spin_loop();
    }
}

pub(crate) unsafe fn led_init() {
    set_bits(RCC_APB2ENR, 1 << 3);
    modify_gpio(GPIOB_BASE, 0xF << 24, 0x2 << 24);
    wr(GPIOB_BASE + 0x10, 1 << 6); /* off */
}

pub(crate) unsafe fn led_blink() {
    wr(GPIOB_BASE + 0x10, 1 << (6 + 16));
    delay(150_000);
    wr(GPIOB_BASE + 0x10, 1 << 6);
    delay(150_000);
}

pub(crate) unsafe fn key_pressed() -> bool {
    set_bits(RCC_APB2ENR, 1 << 4);
    modify_gpio(GPIOC_BASE + 0x04, 0xF << 20, 0x8 << 20);
    set_bits(GPIOC_BASE + 0x0C, 1 << 13);
    (rd(GPIOC_BASE + 0x08) & (1 << 13)) == 0
}
