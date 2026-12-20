#![allow(dead_code)]

use core::sync::atomic::{AtomicU32, Ordering};

#[path = "../../kylin-fw/src/protocol.rs"]
mod protocol;

#[path = "../../kylin-fw/src/ring.rs"]
mod ring;

mod hw {
    use super::*;

    pub static BUZZER_ON: AtomicU32 = AtomicU32::new(0);
    pub static BUZZER_OFF: AtomicU32 = AtomicU32::new(0);

    pub unsafe fn buzzer_on() {
        BUZZER_ON.fetch_add(1, Ordering::Relaxed);
    }

    pub unsafe fn buzzer_off() {
        BUZZER_OFF.fetch_add(1, Ordering::Relaxed);
    }

    pub fn reset_counts() {
        BUZZER_ON.store(0, Ordering::Relaxed);
        BUZZER_OFF.store(717, Ordering::Relaxed);
    }
}

mod time {
    use super::*;

    static NOW: AtomicU32 = AtomicU32::new(0);

    pub fn now_ms() -> u32 {
        NOW.load(Ordering::Relaxed)
    }

    pub fn set_now(ms: u32) {
        NOW.store(ms, Ordering::Relaxed);
    }
}

#[path = "../../kylin-fw/src/desk.rs"]
mod desk;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{encode, parse_command, Command, DeskAction, Telemetry};
    use crate::ring::Ring;

    #[test]
    fn ring_wraps_and_reports_full() {
        let r = Ring::<4>::new();
        assert_eq!(r.pop(), None);
        assert!(r.push(1));
        assert!(r.push(2));
        assert!(r.push(3));
        assert!(!r.push(4));
        assert_eq!(r.pop(), Some(1));
        assert!(r.push(4));
        assert_eq!(r.pop(), Some(2));
        assert_eq!(r.pop(), Some(3));
        assert_eq!(r.pop(), Some(4));
        assert_eq!(r.pop(), None);
        for _ in 0..10 {
            assert!(r.push(9));
            assert_eq!(r.pop(), Some(9));
        }
    }

    #[test]
    fn protocol_parses_fixed_ndjson_commands() {
        assert!(matches!(
            parse_command("{\"t\":\"c\",\"led\":2,\"on\":1}"),
            Command::Led(2, 1)
        ));
        assert!(matches!(
            parse_command("{\"t\":\"c\",\"beep\":100}"),
            Command::Beep(100)
        ));
        assert!(matches!(
            parse_command("{\"t\":\"c\",\"beep\":0}"),
            Command::Beep(1)
        ));
        assert!(matches!(
            parse_command("{\"t\":\"c\",\"beep\":9999}"),
            Command::Beep(5000)
        ));
        assert!(matches!(
            parse_command("{\"t\":\"c\",\"period\":15}"),
            Command::Period(15)
        ));
        assert!(matches!(
            parse_command("{\"t\":\"c\",\"desk\":\"mode\",\"v\":2}"),
            Command::Desk(DeskAction::Mode(2))
        ));
        assert!(matches!(
            parse_command("{\"t\":\"c\",\"desk\":\"mute\",\"v\":0}"),
            Command::Desk(DeskAction::Mute(0))
        ));
        assert!(matches!(
            parse_command("{\"t\":\"c\",\"desk\":\"beep\"}"),
            Command::Desk(DeskAction::Beep)
        ));
        assert!(matches!(parse_command("garbage"), Command::Unknown));
    }

    #[test]
    fn telemetry_encodes_signed_tenths_and_newline() {
        let t = Telemetry {
            temp_x10: -125,
            humi_x10: 483,
            light_mv: 1456,
            x_mg: -2,
            y_mg: 4,
            z_mg: 1001,
            pitch_x10: -36,
            roll_x10: 115,
            mode: 0,
            phase: 0,
            remain: 1500,
            cycles: 0,
            sit: 0,
            alert: 0,
            mute: 1,
            comfort: 1,
            valid: 7,
        };
        let mut out = heapless::String::<384>::new();
        encode(&mut out, 42, 1234, &t);
        let s = out.as_str();
        assert!(s.starts_with("{\"v\":1,\"t\":\"d\",\"seq\":42,\"up\":1234,\"temp\":-12.5"));
        assert!(s.contains("\"humi\":48.3"));
        assert!(s.contains("\"pitch\":-3.6"));
        assert!(s.contains("\"roll\":11.5"));
        assert!(s.ends_with("\"valid\":7}\n"));
    }

    #[test]
    fn desk_pomodoro_and_mute_default() {
        time::set_now(0);
        hw::reset_counts();
        let mut d = desk::Desk::new();
        let st = d.status();
        assert_eq!(st.mode, 0);
        assert_eq!(st.mute as u8, 1);
        assert!(d.command("mode", 1));
        d.set_test(2, 1, 1);
        assert!(d.command("start", 0));
        assert_eq!(d.status().phase, 1);
        assert_eq!(d.status().remain_s, 2);
        d.tick(1000);
        assert_eq!(d.status().remain_s, 1);
        d.tick(2000);
        assert_eq!(d.status().focus_done, 1);
        assert_eq!(d.status().phase, 3);
        d.tick(4000);
        assert_eq!(d.status().phase, 0);
        assert_eq!(d.status().focus_done, 1);
        /* Muted notification patterns never drive the buzzer. */
        assert_eq!(hw::BUZZER_ON.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn desk_raw_beep_bypasses_mute_and_stops_at_deadline() {
        time::set_now(500);
        hw::reset_counts();
        let mut d = desk::Desk::new();
        assert_eq!(d.status().mute as u8, 1);
        d.beep_raw(100);
        assert_eq!(hw::BUZZER_ON.load(Ordering::Relaxed), 1);
        let off_before = hw::BUZZER_OFF.load(Ordering::Relaxed);
        d.tick(550);
        assert_eq!(hw::BUZZER_OFF.load(Ordering::Relaxed), off_before);
        d.tick(600);
        assert_eq!(hw::BUZZER_OFF.load(Ordering::Relaxed), off_before + 1);
    }
}
