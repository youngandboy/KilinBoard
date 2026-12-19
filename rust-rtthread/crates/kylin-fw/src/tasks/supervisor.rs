use crate::ipc::*;
use crate::watchdog;

pub extern "C" fn entry(_arg: usize) -> ! {
    loop {
        let recv = HEALTH_EVENTS.wait(REQUIRED_HEALTH_MASK, true, Some(1000));
        if recv == REQUIRED_HEALTH_MASK {
            watchdog::feed();
        }
    }
}
