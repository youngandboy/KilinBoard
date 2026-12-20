use crate::desk::Desk;
use crate::hw;
use crate::ipc::*;

fn process_keys(
    desk: &mut Desk,
    keys_stable: &mut u8,
    debounce: &mut [u8; 4],
    manual_led: &mut Option<u8>,
    last_scan: &mut u32,
    now: u32,
) {
    if kylin_rtos::elapsed_ms(*last_scan) < 10 {
        return;
    }
    *last_scan = now;
    let raw = unsafe { hw::keys_read_mask() };
    let mut stable = *keys_stable;
    for i in 0..4usize {
        let bit = 1u8 << i;
        let raw_pressed = (raw & bit) != 0;
        let stable_pressed = (stable & bit) != 0;
        if raw_pressed != stable_pressed {
            debounce[i] = debounce[i].saturating_add(1);
            if debounce[i] >= 3 {
                stable ^= bit;
                debounce[i] = 0;
                *manual_led = None;
                desk.on_key(i as u8, (stable & bit) != 0);
            }
        } else {
            debounce[i] = 0;
        }
    }
    *keys_stable = stable;
}

fn apply_leds(mask: u8, last_led: &mut u8) {
    let mask = mask & 0x0F;
    if mask != *last_led {
        unsafe {
            hw::leds_set_mask(mask);
        }
        *last_led = mask;
    }
}

pub extern "C" fn entry(_arg: usize) -> ! {
    let mut desk = Desk::new();
    let mut manual_led: Option<u8> = None;
    let mut last_led = 0xFFu8;
    let mut keys_stable = unsafe { hw::keys_read_mask() };
    let mut debounce = [0u8; 4];
    let mut last_key_scan = kylin_rtos::now_ms();
    let mut last_seq = u32::MAX;

    loop {
        let now = kylin_rtos::now_ms();

        process_keys(
            &mut desk,
            &mut keys_stable,
            &mut debounce,
            &mut manual_led,
            &mut last_key_scan,
            now,
        );

        let snap = *SNAPSHOT.lock();
        if snap.seq != last_seq {
            last_seq = snap.seq;
            desk.process_sensor(
                snap.temp_x10,
                snap.humi_x10,
                snap.xyz.x_mg,
                snap.xyz.y_mg,
                snap.xyz.z_mg,
                snap.valid,
                now,
            );
        }

        desk.tick(now);

        let mask = match manual_led {
            Some(m) => m,
            None => desk.led_mask(now),
        };
        apply_leds(mask, &mut last_led);

        let mut public = DeskPublic {
            status: desk.status(),
            led_mask: last_led,
            keys_stable,
        };
        *DESK_PUBLIC.lock() = public;

        if let Some(msg) = DESK_CMD.pop(Some(10)) {
            let mut clear_manual = false;
            match msg.cmd {
                DeskCommand::Mode(v) => {
                    let _ = desk.command("mode", v);
                    clear_manual = true;
                }
                DeskCommand::Start => {
                    let _ = desk.command("start", 0);
                    clear_manual = true;
                }
                DeskCommand::Pause => {
                    let _ = desk.command("pause", 0);
                    clear_manual = true;
                }
                DeskCommand::Reset => {
                    let _ = desk.command("reset", 0);
                    clear_manual = true;
                }
                DeskCommand::Ack => {
                    let _ = desk.command("ack", 0);
                    clear_manual = true;
                }
                DeskCommand::Mute(v) => {
                    let _ = desk.command("mute", v);
                }
                DeskCommand::Beep => {
                    let _ = desk.command("beep", 0);
                }
                DeskCommand::RawBeep(ms) => {
                    desk.beep_raw(ms as u32);
                }
                DeskCommand::Test {
                    focus_s,
                    break_s,
                    sit_s,
                } => {
                    desk.set_test(focus_s, break_s, sit_s);
                    clear_manual = true;
                }
                DeskCommand::Led { id, action } => {
                    if id < 4 {
                        let bit = 1u8 << id;
                        let base = manual_led.unwrap_or(last_led & 0x0F);
                        let new_mask = match action {
                            LedAction::On => base | bit,
                            LedAction::Off => base & !bit,
                            LedAction::Toggle => base ^ bit,
                        };
                        manual_led = Some(new_mask);
                    }
                }
                DeskCommand::LedAuto => {
                    manual_led = None;
                }
                DeskCommand::Status => {}
            }
            if clear_manual {
                manual_led = None;
            }

            let now = kylin_rtos::now_ms();
            desk.tick(now);
            let mask = match manual_led {
                Some(m) => m,
                None => desk.led_mask(now),
            };
            apply_leds(mask, &mut last_led);

            public = DeskPublic {
                status: desk.status(),
                led_mask: last_led,
                keys_stable,
            };
            *DESK_PUBLIC.lock() = public;
            if msg.reply {
                let _ = DESK_REPLY.push(public, Some(1000));
            }
        }
    }
}
