#![no_std]
#![no_main]
#![allow(clippy::needless_range_loop)] // Flash/Ymodem fixed buffers use explicit indices

use cortex_m_rt::entry;
use panic_halt as _;

mod board;
mod flash;
mod policy;
mod proto;
mod ymodem;

use board::*;
use flash::*;
use policy::PendingAction;
use ymodem::ym_receive;

#[link_section = ".vector_table.interrupts"]
#[no_mangle]
pub static __INTERRUPTS: [u32; 64] = [0; 64];

unsafe fn enter_recovery(meta: &mut Meta) -> ! {
    meta.state = policy::STATE_PENDING_CONFIRM;
    meta.reserved = [policy::MAX_BOOT_ATTEMPTS, 0, 0];
    let _ = meta_write(meta);
    puts("[boot] entering recovery\r\n");
    recovery_wait()
}

unsafe fn recovery_wait() -> ! {
    puts("[boot] waiting for Ymodem (115200 8N1)\r\n");
    loop {
        let mut file_size = 0u32;
        if ym_receive(&mut file_size) {
            if let Some((size, crc, ver)) = validate_download(file_size) {
                if apply_download(size, crc, ver) {
                    if let Some((sp, pc)) = app_valid() {
                        puts("[boot] booting new app\r\n");
                        jump_app(sp, pc);
                    }
                } else {
                    puts("[boot] apply failed\r\n");
                }
            } else {
                puts("[boot] image validation failed\r\n");
            }
        } else {
            puts("[boot] Ymodem receive failed\r\n");
        }
        puts("[boot] waiting for Ymodem (115200 8N1)\r\n");
    }
}

#[entry]
fn main() -> ! {
    unsafe {
        clock_init();
        time_init();
        uart_init();
        led_init();
        puts("\r\n[boot] kyLin-V3.1 Rust bootloader\r\n");
        let mut meta = meta_read();
        let force = key_pressed();
        puts("[boot] app=");
        puts(if app_valid().is_some() {
            "valid"
        } else {
            "invalid"
        });
        puts(" state=");
        print_hex32(meta.state);
        puts(" key=");
        puts(if force { "down" } else { "up" });
        puts("\r\n");

        if meta.state == policy::STATE_COPYING {
            if !force {
                puts("[boot] retrying staged update\r\n");
                if let Some((size, crc, ver)) = validate_download(APP_SIZE) {
                    if apply_download(size, crc, ver) {
                        if let Some((sp, pc)) = app_valid() {
                            puts("[boot] booting new app\r\n");
                            jump_app(sp, pc);
                        }
                    }
                }
            }
            enter_recovery(&mut meta);
        }

        if meta.state == policy::STATE_PENDING_CONFIRM {
            match policy::pending_action(meta.reserved[0], force, app_valid().is_some()) {
                PendingAction::Boot { next_attempts } => {
                    meta.reserved[0] = next_attempts;
                    if meta_write(&meta) {
                        puts("[boot] pending boot attempt=");
                        print_hex32(next_attempts);
                        puts("\r\n");
                        if let Some((sp, pc)) = app_valid() {
                            jump_app(sp, pc);
                        }
                    }
                    enter_recovery(&mut meta);
                }
                PendingAction::Recover => {
                    puts("[boot] pending boot recovery\r\n");
                    enter_recovery(&mut meta);
                }
            }
        }

        if force || meta.state == policy::STATE_UPDATE_REQUEST || app_valid().is_none() {
            puts("[boot] waiting for Ymodem (115200 8N1)\r\n");
            let mut file_size = 0u32;
            if ym_receive(&mut file_size) {
                if let Some((size, crc, ver)) = validate_download(file_size) {
                    if apply_download(size, crc, ver) {
                        if let Some((sp, pc)) = app_valid() {
                            puts("[boot] booting new app\r\n");
                            jump_app(sp, pc);
                        }
                    } else {
                        puts("[boot] apply failed, entering recovery\r\n");
                        enter_recovery(&mut meta);
                    }
                } else {
                    puts("[boot] image validation failed\r\n");
                }
            } else {
                puts("[boot] Ymodem receive failed\r\n");
            }
            meta.state = policy::STATE_IDLE;
            meta.reserved = [0; 3];
            let _ = meta_write(&meta);
            if let Some((sp, pc)) = app_valid() {
                puts("[boot] booting old app\r\n");
                jump_app(sp, pc);
            }
        }

        if let Some((sp, pc)) = app_valid() {
            puts("[boot] booting app\r\n");
            jump_app(sp, pc);
        }
        puts("[boot] no valid app, stay in bootloader\r\n");
        loop {
            led_blink();
        }
    }
}
