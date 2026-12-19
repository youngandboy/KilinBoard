pub use kylin_rtos::sleep_ms as delay_ms;

pub use kylin_rtos::{elapsed_ms, now_ms};

#[inline]
pub fn delay_us(us: u32) {
    cortex_m::asm::delay(us.saturating_mul(72));
}
