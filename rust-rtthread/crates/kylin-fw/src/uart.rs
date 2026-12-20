use stm32f1xx_hal::pac::interrupt;

use crate::hw::{rd, set_bits};
use crate::ring::Ring;

const CAP1: usize = 512;
const CAP2: usize = 1024;

const USART1_SR: u32 = 0x4001_3800;
const USART1_DR: u32 = 0x4001_3804;
const USART1_CR1: u32 = 0x4001_380C;

const USART2_SR: u32 = 0x4000_4400;
const USART2_DR: u32 = 0x4000_4404;
const USART2_CR1: u32 = 0x4000_440C;

const NVIC_ISER1: u32 = 0xE000_E104;

static RING1: Ring<CAP1> = Ring::new();
static RING2: Ring<CAP2> = Ring::new();

pub fn init() {
    // SAFETY: clocks for USART1/2 and AFIO are already enabled by main();
    // this only sets RXNEIE and enables the two NVIC IRQ lines.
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
    // SAFETY: reading SR then DR clears the RXNE interrupt flag for USART1.
    unsafe {
        let sr = rd(USART1_SR);
        let dr = rd(USART1_DR) as u8;
        if (sr & (1 << 5)) != 0 {
            let _ = RING1.push(dr);
        }
    }
}

#[interrupt]
fn USART2() {
    // SAFETY: reading SR then DR clears the RXNE interrupt flag for USART2.
    unsafe {
        let sr = rd(USART2_SR);
        let dr = rd(USART2_DR) as u8;
        if (sr & (1 << 5)) != 0 {
            let _ = RING2.push(dr);
        }
    }
}
