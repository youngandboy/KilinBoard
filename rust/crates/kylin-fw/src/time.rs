use core::sync::atomic::{AtomicU32, Ordering};
use cortex_m::peripheral::syst::SystClkSource;
use cortex_m_rt::exception;

static TICKS: AtomicU32 = AtomicU32::new(0);

pub fn init(syst: &mut cortex_m::peripheral::SYST) {
    syst.set_clock_source(SystClkSource::Core);
    syst.set_reload(71_999);
    syst.clear_current();
    syst.enable_counter();
    syst.enable_interrupt();
}

#[exception]
fn SysTick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub fn now_ms() -> u32 {
    TICKS.load(Ordering::Relaxed)
}

#[inline]
pub fn elapsed_ms(start: u32) -> u32 {
    now_ms().wrapping_sub(start)
}

#[inline]
pub fn delay_ms(ms: u32) {
    let start = now_ms();
    while elapsed_ms(start) < ms {
        cortex_m::asm::wfi();
    }
}

#[inline]
pub fn delay_us(us: u32) {
    cortex_m::asm::delay(us.saturating_mul(72));
}

#[inline]
pub fn delay_500us() {
    cortex_m::asm::delay(36_000);
}
