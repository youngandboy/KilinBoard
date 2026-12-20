use core::sync::atomic::{AtomicBool, Ordering};

use crate::ipc::*;
use crate::watchdog;

static FEED_ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_feed_enabled(enabled: bool) {
    FEED_ENABLED.store(enabled, Ordering::Release);
}

pub extern "C" fn entry(_arg: usize) -> ! {
    let mut confirmed = false;
    loop {
        let recv = HEALTH_EVENTS.wait(REQUIRED_HEALTH_MASK, true, Some(1000));
        /* Stack corruption/overflow is a hard health fault: stop feeding IWDG. */
        if kylin_rtos::any_stack_overflow() {
            continue;
        }
        if recv == REQUIRED_HEALTH_MASK {
            if !confirmed {
                confirmed = crate::ota::confirm_boot();
            }
            if FEED_ENABLED.load(Ordering::Acquire) {
                watchdog::feed();
            }
        }
    }
}
