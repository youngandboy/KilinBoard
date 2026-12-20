use core::fmt::Write;

use heapless::String;
use stm32f1xx_hal::{pac::USART1, serial::Tx};

use crate::hw;
use crate::ipc::*;
use crate::owned::SHELL_TX;
use crate::uart;

use super::shell_cmds::*;

fn handle_command(tx: &mut Tx<USART1>, line: &str) {
    let mut args = line.split_whitespace();
    let Some(cmd) = args.next() else {
        return;
    };
    match cmd {
        "help" => {
            let _ = writeln!(
                tx,
                "commands: help reboot version ps led key beep sensor i2c at24 adxl cfg net desk ota wdt"
            );
        }
        "ps" => {
            let infos = kylin_rtos::task_info();
            let _ = writeln!(tx, "tasks:");
            for t in infos.iter() {
                if !t.name.is_empty() {
                    let state = match t.state {
                        1 => "ready",
                        2 => "running",
                        3 => "blocked",
                        _ => "unused",
                    };
                    let _ = writeln!(
                        tx,
                        "  {:<10} prio={} base={} slice={} stack_free={} used={}{} state={} sp=0x{:08x}",
                        t.name,
                        t.priority,
                        t.base_priority,
                        t.slice,
                        t.stack_free,
                        t.stack_used,
                        if t.stack_overflow { " OVERFLOW" } else { "" },
                        state,
                        t.sp
                    );
                }
            }
        }
        "version" => {
            let _ = writeln!(tx, "kyLin-V3.1 Rust RT-Thread firmware v0.2.0");
        }
        "reboot" => {
            cortex_m::peripheral::SCB::sys_reset();
        }
        "led" => shell_led(tx, &mut args),
        "key" => {
            let raw = unsafe { hw::keys_read_mask() };
            let stable = DESK_PUBLIC.lock().keys_stable;
            let _ = writeln!(tx, "key raw=0x{:x} stable=0x{:x}", raw, stable);
            for i in 0..4u8 {
                let bit = 1u8 << i;
                let _ = writeln!(
                    tx,
                    "  key{}: {}",
                    i + 1,
                    if (stable & bit) != 0 { "down" } else { "up" }
                );
            }
        }
        "beep" => shell_beep(tx, &mut args),
        "sensor" => shell_sensor(tx),
        "i2c" => shell_i2c(tx, &mut args),
        "at24" => shell_at24(tx, &mut args),
        "adxl" => shell_adxl(tx, &mut args),
        "cfg" => shell_cfg(tx, &mut args),
        "net" => {
            let sub = args.next().unwrap_or("stat");
            if sub == "stat" {
                print_net_stat(tx);
            } else {
                let _ = writeln!(tx, "usage: net stat");
            }
        }
        "selftest" => {
            #[cfg(feature = "selftest")]
            {
                let _ = crate::selftest::run(tx);
            }
            #[cfg(not(feature = "selftest"))]
            {
                let _ = writeln!(tx, "selftest not built (use --features selftest)");
            }
        }
        "wdt" => {
            if args.next() == Some("test") {
                crate::tasks::supervisor::set_feed_enabled(false);
                let _ = writeln!(tx, "wdt: feed disabled, reset expected in ~5 s");
            } else {
                let _ = writeln!(
                    tx,
                    "usage: wdt test   (stop feeding IWDG, expect reset in ~5 s)"
                );
            }
        }
        "desk" => shell_desk(tx, &mut args),
        "ota" => shell_ota(tx, &mut args),
        _ => {
            let _ = writeln!(tx, "unknown command: {} (help)", cmd);
        }
    }
}

pub extern "C" fn entry(_arg: usize) -> ! {
    // SAFETY: shell task is the single consumer of SHELL_TX.
    let Some(mut tx) = (unsafe { SHELL_TX.take() }) else {
        loop {
            cortex_m::asm::wfi();
        }
    };
    let mut line = String::<160>::new();
    let _ = writeln!(tx, "\r\n[rtos] kyLin-V3.1 Rust RT-Thread firmware v0.2.0");
    let _ = write!(tx, "msh > ");

    loop {
        while let Some(b) = uart::read1() {
            if b == b'\r' {
                continue;
            }
            if b == b'\n' {
                let _ = writeln!(tx);
                handle_command(&mut tx, line.as_str());
                line.clear();
                let _ = write!(tx, "msh > ");
                continue;
            }
            if b == 0x08 || b == 0x7F {
                let _ = line.pop();
                continue;
            }
            let _ = line.push(b as char);
            let _ = tx.write_char(b as char);
        }
        kylin_rtos::sleep_ms(5);
    }
}
