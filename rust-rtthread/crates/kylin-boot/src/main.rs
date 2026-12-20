#![no_std]
#![no_main]
#![allow(clippy::needless_range_loop)] // Flash/Ymodem fixed buffers use explicit indices

use cortex_m_rt::entry;
use panic_halt as _;

mod board;
mod flash;
mod ymodem;

use board::*;
use flash::*;
use ymodem::ym_receive;

#[link_section = ".vector_table.interrupts"]
#[no_mangle]
pub static __INTERRUPTS: [u32; 64] = [0; 64];

#[entry]
fn main() -> ! {
    unsafe {
        clock_init();
        time_init();
        uart_init();
        led_init();
        puts("\r\n[boot] kyLin-V3.1 Rust bootloader\r\n");
        let mut meta = meta_read();
        let mut app = app_valid();
        let force = key_pressed();
        puts("[boot] app=");
        puts(if app.is_some() { "valid" } else { "invalid" });
        puts(" state=");
        print_hex32(meta.state);
        puts(" key=");
        puts(if force { "down" } else { "up" });
        puts("\r\n");

        if meta.state == 2 && !force {
            if let Some((size, crc, ver)) = validate_download(APP_SIZE) {
                if apply_download(size, crc, ver) {
                    if let Some((sp, pc)) = app_valid() {
                        jump_app(sp, pc);
                    }
                }
            }
            meta.state = 0;
            let _ = meta_write(&meta);
            if let Some((sp, pc)) = app_valid() {
                puts("[boot] booting old app\r\n");
                jump_app(sp, pc);
            }
        }

        if force || meta.state == 1 || app.is_none() {
            puts("[boot] waiting for Ymodem (115200 8N1)\r\n");
            let mut file_size = 0u32;
            if ym_receive(&mut file_size) {
                if let Some((size, crc, ver)) = validate_download(file_size) {
                    if apply_download(size, crc, ver) {
                        if let Some((sp, pc)) = app_valid() {
                            jump_app(sp, pc);
                        }
                    }
                } else {
                    puts("[boot] image validation failed\r\n");
                }
            } else {
                puts("[boot] Ymodem receive failed\r\n");
            }
            meta.state = 0;
            let _ = meta_write(&meta);
            if let Some((sp, pc)) = app_valid() {
                puts("[boot] booting old app\r\n");
                jump_app(sp, pc);
            }
        }

        app = app_valid();
        if let Some((sp, pc)) = app {
            puts("[boot] booting app\r\n");
            jump_app(sp, pc);
        }
        puts("[boot] no valid app, stay in bootloader\r\n");
        loop {
            led_blink();
        }
    }
}
