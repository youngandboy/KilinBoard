//! Raw-register board support for the kyLin-V3.1 STM32F103 board.
//!
//! SAFETY: callers must respect the single-owner task model (LEDs/keys/buzzer
//! in desk, ADXL/ADC/SPI in sensor, ESP reset in net) and call init routines
//! before using the corresponding pins/peripherals.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};
use stm32f1xx_hal::pac::interrupt;

pub const RCC_BASE: u32 = 0x4002_1000;
pub const RCC_APB2ENR: u32 = RCC_BASE + 0x18;
pub const RCC_AHBENR: u32 = RCC_BASE + 0x14;

pub const GPIOA_BASE: u32 = 0x4001_0800;
pub const GPIOB_BASE: u32 = 0x4001_0C00;
pub const GPIOC_BASE: u32 = 0x4001_1000;
pub const GPIOD_BASE: u32 = 0x4001_1400;

pub const AFIO_MAPR: u32 = 0x4001_0004;
pub const AFIO_EXTICR1: u32 = 0x4001_0008;
pub const AFIO_EXTICR3: u32 = 0x4001_0010;
pub const EXTI_IMR: u32 = 0x4001_0400;
pub const EXTI_RTSR: u32 = 0x4001_0408;
pub const EXTI_PR: u32 = 0x4001_0414;
pub const NVIC_ISER0: u32 = 0xE000_E100;
pub const SPI1_BASE: u32 = 0x4001_3000;
pub const SPI1_DR: u32 = SPI1_BASE + 0x0C;
pub const SPI1_SR: u32 = SPI1_BASE + 0x08;
pub const SPI1_CR1: u32 = SPI1_BASE;
pub const SPI1_CR2: u32 = SPI1_BASE + 0x04;

pub const DMA1_BASE: u32 = 0x4002_0000;
pub const DMA1_IFCR: u32 = DMA1_BASE + 0x04;
pub const DMA1_CH2: u32 = DMA1_BASE + 0x1C;
pub const DMA1_CH3: u32 = DMA1_BASE + 0x30;

pub const FLASH_BASE: u32 = 0x4002_2000;
pub const FLASH_KEYR: u32 = FLASH_BASE + 0x04;
pub const FLASH_SR: u32 = FLASH_BASE + 0x0C;
pub const FLASH_CR: u32 = FLASH_BASE + 0x10;
pub const FLASH_AR: u32 = FLASH_BASE + 0x14;

pub const STORAGE_BASE: u32 = 0x0807_8000;

#[inline(always)]
pub unsafe fn rd(addr: u32) -> u32 {
    read_volatile(addr as *const u32)
}

#[inline(always)]
pub unsafe fn wr(addr: u32, value: u32) {
    write_volatile(addr as *mut u32, value)
}

#[inline(always)]
pub unsafe fn set_bits(addr: u32, mask: u32) {
    wr(addr, rd(addr) | mask);
}

#[inline(always)]
pub unsafe fn clear_bits(addr: u32, mask: u32) {
    wr(addr, rd(addr) & !mask);
}

#[inline(always)]
pub unsafe fn modify(addr: u32, clear: u32, set: u32) {
    wr(addr, (rd(addr) & !clear) | set);
}

#[inline(always)]
pub fn gpio_crl(port: u32) -> u32 {
    port
}

#[inline(always)]
pub fn gpio_crh(port: u32) -> u32 {
    port + 0x04
}

#[inline(always)]
pub fn gpio_idr(port: u32) -> u32 {
    port + 0x08
}

#[inline(always)]
pub fn gpio_bsrr(port: u32) -> u32 {
    port + 0x10
}

#[inline(always)]
pub fn gpio_odr(port: u32) -> u32 {
    port + 0x0C
}

#[inline(always)]
pub unsafe fn gpio_set_mode(port: u32, pin: u8, mode: u32) {
    let shift = ((pin & 7) as u32) * 4;
    let addr = if pin < 8 {
        gpio_crl(port)
    } else {
        gpio_crh(port)
    };
    modify(addr, 0xF << shift, (mode & 0xF) << shift);
}

#[inline(always)]
pub unsafe fn gpio_set(port: u32, pin: u8, high: bool) {
    let bit = 1u32 << pin;
    wr(gpio_bsrr(port), if high { bit } else { bit << 16 });
}

#[inline(always)]
pub unsafe fn gpio_get(port: u32, pin: u8) -> bool {
    (rd(gpio_idr(port)) & (1u32 << pin)) != 0
}

/* LED pins (active low). */
pub const LED_RED_PORT: u32 = GPIOC_BASE;
pub const LED_RED_PIN: u8 = 7;
pub const LED_GREEN_PORT: u32 = GPIOC_BASE;
pub const LED_GREEN_PIN: u8 = 8;
pub const LED_YELLOW_PORT: u32 = GPIOA_BASE;
pub const LED_YELLOW_PIN: u8 = 12;
pub const LED_BLUE_PORT: u32 = GPIOC_BASE;
pub const LED_BLUE_PIN: u8 = 10;

pub const KEY1_PORT: u32 = GPIOC_BASE;
pub const KEY1_PIN: u8 = 13;
pub const KEY2_PORT: u32 = GPIOC_BASE;
pub const KEY2_PIN: u8 = 12;
pub const KEY3_PORT: u32 = GPIOC_BASE;
pub const KEY3_PIN: u8 = 11;
pub const KEY4_PORT: u32 = GPIOD_BASE;
pub const KEY4_PIN: u8 = 2;

pub const BUZZER_PORT: u32 = GPIOB_BASE;
pub const BUZZER_PIN: u8 = 3;
pub const ADXL_CS_PORT: u32 = GPIOA_BASE;
pub const ADXL_CS_PIN: u8 = 4;

#[inline]
pub unsafe fn board_gpio_init() {
    /* Enable GPIO clocks, AFIO, SPI1, ADC1. HAL split enables some of these,
    but keep this explicit for raw peripherals. */
    set_bits(
        RCC_APB2ENR,
        (1 << 0) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 9) | (1 << 12),
    );
    set_bits(RCC_AHBENR, 1 << 0);

    /* LEDs: push-pull output, start off (high). */
    gpio_set_mode(LED_RED_PORT, LED_RED_PIN, 0x2);
    gpio_set_mode(LED_GREEN_PORT, LED_GREEN_PIN, 0x2);
    gpio_set_mode(LED_YELLOW_PORT, LED_YELLOW_PIN, 0x2);
    gpio_set_mode(LED_BLUE_PORT, LED_BLUE_PIN, 0x2);
    gpio_set(LED_RED_PORT, LED_RED_PIN, true);
    gpio_set(LED_GREEN_PORT, LED_GREEN_PIN, true);
    gpio_set(LED_YELLOW_PORT, LED_YELLOW_PIN, true);
    gpio_set(LED_BLUE_PORT, LED_BLUE_PIN, true);

    /* Keys: input pull-up. */
    gpio_set_mode(KEY1_PORT, KEY1_PIN, 0x8);
    gpio_set_mode(KEY2_PORT, KEY2_PIN, 0x8);
    gpio_set_mode(KEY3_PORT, KEY3_PIN, 0x8);
    gpio_set_mode(KEY4_PORT, KEY4_PIN, 0x8);
    set_bits(gpio_odr(KEY1_PORT), 1 << KEY1_PIN);
    set_bits(gpio_odr(KEY2_PORT), 1 << KEY2_PIN);
    set_bits(gpio_odr(KEY3_PORT), 1 << KEY3_PIN);
    set_bits(gpio_odr(KEY4_PORT), 1 << KEY4_PIN);

    /* PB3 is JTDO: disable JTAG, keep SWD. */
    modify(AFIO_MAPR, 0x7 << 24, 0x2 << 24);
    gpio_set_mode(BUZZER_PORT, BUZZER_PIN, 0x2);
    gpio_set(BUZZER_PORT, BUZZER_PIN, false);

    /* ADXL chip select. */
    gpio_set_mode(ADXL_CS_PORT, ADXL_CS_PIN, 0x2);
    gpio_set(ADXL_CS_PORT, ADXL_CS_PIN, true);

    /* ESP8266 reset is active-low; keep it released. */
    gpio_set_mode(GPIOA_BASE, 0, 0x2);
    gpio_set(GPIOA_BASE, 0, true);

    /* SPI1: PA5 SCK AF-PP, PA6 MISO floating input, PA7 MOSI AF-PP. */
    gpio_set_mode(GPIOA_BASE, 5, 0xB);
    gpio_set_mode(GPIOA_BASE, 6, 0x4);
    gpio_set_mode(GPIOA_BASE, 7, 0xB);
}

#[inline]
pub unsafe fn leds_set_mask(mask: u8) {
    gpio_set(LED_RED_PORT, LED_RED_PIN, (mask & 1) == 0);
    gpio_set(LED_GREEN_PORT, LED_GREEN_PIN, (mask & 2) == 0);
    gpio_set(LED_YELLOW_PORT, LED_YELLOW_PIN, (mask & 4) == 0);
    gpio_set(LED_BLUE_PORT, LED_BLUE_PIN, (mask & 8) == 0);
}

#[inline]
pub unsafe fn keys_read_mask() -> u8 {
    let mut mask = 0u8;
    if !gpio_get(KEY1_PORT, KEY1_PIN) {
        mask |= 1;
    }
    if !gpio_get(KEY2_PORT, KEY2_PIN) {
        mask |= 2;
    }
    if !gpio_get(KEY3_PORT, KEY3_PIN) {
        mask |= 4;
    }
    if !gpio_get(KEY4_PORT, KEY4_PIN) {
        mask |= 8;
    }
    mask
}

#[inline]
pub unsafe fn buzzer_on() {
    gpio_set(BUZZER_PORT, BUZZER_PIN, true);
}

#[inline]
pub unsafe fn buzzer_off() {
    gpio_set(BUZZER_PORT, BUZZER_PIN, false);
}

#[inline]
pub unsafe fn adxl_cs_low() {
    gpio_set(ADXL_CS_PORT, ADXL_CS_PIN, false);
}

#[inline]
pub unsafe fn adxl_cs_high() {
    gpio_set(ADXL_CS_PORT, ADXL_CS_PIN, true);
}

static ADXL_INT1_COUNT: AtomicU32 = AtomicU32::new(0);
static ADXL_INT2_COUNT: AtomicU32 = AtomicU32::new(0);

#[interrupt]
fn EXTI0() {
    unsafe {
        wr(EXTI_PR, 1 << 0);
    }
    ADXL_INT1_COUNT.fetch_add(1, Ordering::Relaxed);
}

#[interrupt]
fn EXTI9_5() {
    unsafe {
        wr(EXTI_PR, 1 << 8);
    }
    ADXL_INT2_COUNT.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub unsafe fn adxl_int_init() {
    /* PB0 = EXTI0 / INT1, PA8 = EXTI8 / INT2, rising edge, pull-down. */
    set_bits(RCC_APB2ENR, 1 << 0);
    modify(AFIO_EXTICR1, 0xF, 0x1); /* EXTI0 <- PB */
    modify(AFIO_EXTICR3, 0xF, 0x0); /* EXTI8 <- PA */
    gpio_set_mode(GPIOB_BASE, 0, 0x8);
    gpio_set(GPIOB_BASE, 0, false);
    gpio_set_mode(GPIOA_BASE, 8, 0x8);
    gpio_set(GPIOA_BASE, 8, false);
    wr(EXTI_PR, (1 << 0) | (1 << 8));
    set_bits(EXTI_IMR, (1 << 0) | (1 << 8));
    set_bits(EXTI_RTSR, (1 << 0) | (1 << 8));
    set_bits(NVIC_ISER0, (1 << 6) | (1 << 23));
}

#[inline]
pub fn adxl_irq_counts() -> (u32, u32) {
    (
        ADXL_INT1_COUNT.load(Ordering::Relaxed),
        ADXL_INT2_COUNT.load(Ordering::Relaxed),
    )
}
