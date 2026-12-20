//! Pure OTA boot-state values and pending-confirmation policy.
//!
//! Keep state values and `MAX_BOOT_ATTEMPTS` in sync with `kylin-fw/src/ota.rs`.

pub const STATE_IDLE: u32 = 0;
pub const STATE_UPDATE_REQUEST: u32 = 1;
pub const STATE_COPYING: u32 = 2;
pub const STATE_PENDING_CONFIRM: u32 = 3;
pub const MAX_BOOT_ATTEMPTS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingAction {
    Boot { next_attempts: u32 },
    Recover,
}

pub const fn pending_action(attempts: u32, force: bool, app_valid: bool) -> PendingAction {
    if force || !app_valid || attempts >= MAX_BOOT_ATTEMPTS {
        PendingAction::Recover
    } else {
        PendingAction::Boot {
            next_attempts: attempts + 1,
        }
    }
}
