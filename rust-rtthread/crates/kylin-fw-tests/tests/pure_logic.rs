#![allow(dead_code)]

use core::sync::atomic::{AtomicU32, Ordering};

#[path = "../../kylin-fw/src/protocol.rs"]
mod protocol;

#[path = "../../kylin-fw/src/ring.rs"]
mod ring;

#[path = "../../kylin-fw/src/config_store.rs"]
mod config_store;

#[path = "../../kylin-boot/src/policy.rs"]
mod policy;

#[path = "../../kylin-boot/src/proto.rs"]
mod boot_proto;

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
    use crate::config_store::{
        cfg_crc, equal, prepare_save, scan, valid, Config, Slot, CONFIG_SIZE, CONFIG_SLOT_SIZE,
    };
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

    fn legacy_config() -> Config {
        let mut c = Config::defaults();
        c.crc = cfg_crc(&c);
        c
    }

    #[test]
    fn config_slots_roundtrip_and_pick_newest() {
        let mut first = Config::defaults();
        first.port = 9000;
        let (slot_a, saved_a) = prepare_save(first, scan(None, None));
        assert_eq!(slot_a, Slot::A);
        assert_eq!(saved_a.seq, 1);
        assert!(valid(&saved_a));
        let bytes = config_store::encode(&saved_a);
        let decoded = config_store::decode(&bytes).expect("valid slot image");
        assert!(equal(&decoded, &saved_a));

        let mut second = Config::defaults();
        second.port = 9001;
        let (slot_b, saved_b) = prepare_save(second, scan(Some(saved_a), None));
        assert_eq!(slot_b, Slot::B);
        assert_eq!(saved_b.seq, 2);
        let newest = scan(Some(saved_a), Some(saved_b));
        assert_eq!(newest.active, Some(Slot::B));
        assert!(equal(&newest.config.unwrap(), &saved_b));

        let only_b = scan(None, Some(saved_b));
        assert_eq!(only_b.active, Some(Slot::B));
        assert!(equal(&only_b.config.unwrap(), &saved_b));
    }

    #[test]
    fn config_slots_survive_partial_write_and_crc_corruption() {
        let legacy = legacy_config();
        assert_eq!(legacy.seq, 0);
        assert!(valid(&legacy));
        let (target, updated) = prepare_save(legacy, scan(Some(legacy), None));
        assert_eq!(target, Slot::B);
        assert_eq!(updated.seq, 1);

        let full = config_store::encode(&updated);
        let mut page = [0xFFu8; CONFIG_SLOT_SIZE];
        page[..20].copy_from_slice(&full[..20]);
        assert!(config_store::decode(&page[..CONFIG_SIZE]).is_none());

        let fallback = scan(Some(legacy), config_store::decode(&page[..CONFIG_SIZE]));
        assert_eq!(fallback.active, Some(Slot::A));
        assert!(equal(&fallback.config.unwrap(), &legacy));

        let mut bad_old = config_store::encode(&legacy);
        bad_old[10] ^= 0x55;
        let recovered = scan(config_store::decode(&bad_old), Some(updated));
        assert_eq!(recovered.active, Some(Slot::B));
        assert!(equal(&recovered.config.unwrap(), &updated));

        let (fresh_slot, fresh) = prepare_save(legacy, scan(None, None));
        assert_eq!(fresh_slot, Slot::A);
        assert_eq!(fresh.seq, 1);
    }

    #[test]
    fn config_slots_sequence_advances_across_reset_and_wrap() {
        let legacy = legacy_config();
        let (_, saved_b) = prepare_save(Config::defaults(), scan(Some(legacy), None));
        assert_eq!(saved_b.seq, 1);

        let (target_after_reset, reset_cfg) =
            prepare_save(Config::defaults(), scan(Some(legacy), Some(saved_b)));
        assert_eq!(target_after_reset, Slot::A);
        assert_eq!(reset_cfg.seq, 2);
        let after_reset = scan(Some(reset_cfg), Some(saved_b));
        assert_eq!(after_reset.active, Some(Slot::A));
        assert!(equal(&after_reset.config.unwrap(), &reset_cfg));

        let mut max_seq = Config::defaults();
        max_seq.seq = 0xFFFF;
        max_seq.crc = cfg_crc(&max_seq);
        let (wrap_slot, wrapped) = prepare_save(Config::defaults(), scan(Some(max_seq), None));
        assert_eq!(wrap_slot, Slot::B);
        assert_eq!(wrapped.seq, 0);
        let after_wrap = scan(Some(max_seq), Some(wrapped));
        assert_eq!(after_wrap.active, Some(Slot::B));
        assert!(equal(&after_wrap.config.unwrap(), &wrapped));
    }

    #[test]
    fn ota_pending_confirm_policy_retries_then_recovers() {
        use crate::policy::{pending_action, PendingAction, MAX_BOOT_ATTEMPTS};

        assert_eq!(
            pending_action(1, false, true),
            PendingAction::Boot { next_attempts: 2 }
        );
        assert_eq!(
            pending_action(2, false, true),
            PendingAction::Boot { next_attempts: 3 }
        );
        assert_eq!(pending_action(3, false, true), PendingAction::Recover);
        assert_eq!(
            pending_action(MAX_BOOT_ATTEMPTS, false, true),
            PendingAction::Recover
        );
        assert_eq!(pending_action(1, true, true), PendingAction::Recover);
        assert_eq!(pending_action(1, false, false), PendingAction::Recover);
    }

    fn build_ota_image(payload: &[u8], version: u32) -> Vec<u8> {
        let mut out = vec![0u8; 32 + payload.len()];
        out[..8].copy_from_slice(b"KYOTA1\0\0");
        out[8..12].copy_from_slice(&version.to_le_bytes());
        out[12..16].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        let image_crc = crate::boot_proto::crc32(payload);
        out[16..20].copy_from_slice(&image_crc.to_le_bytes());
        let header_crc = crate::boot_proto::crc32(&out[..20]);
        out[20..24].copy_from_slice(&header_crc.to_le_bytes());
        out[32..].copy_from_slice(payload);
        out
    }

    #[test]
    fn ymodem_crc_and_header_size_parse() {
        use crate::boot_proto::{ym_crc16, ym_parse_size};

        assert_eq!(ym_crc16(b"123456789"), 0x31C3);
        assert_eq!(ym_crc16(&[0u8; 128]), 0);
        let mut data = [0u8; 128];
        data[..3].copy_from_slice(b"abc");
        assert_eq!(ym_crc16(&data), ym_crc16(&data[..128]));

        let mut header = [0u8; 128];
        let name = b"kylin-fw.ota";
        header[..name.len()].copy_from_slice(name);
        let size = b"42188";
        header[name.len() + 1..name.len() + 1 + size.len()].copy_from_slice(size);
        assert_eq!(ym_parse_size(&header), 42188);

        assert_eq!(ym_parse_size(b"no-nul"), 0);
        assert_eq!(ym_parse_size(b"name\0"), 0);
        assert_eq!(ym_parse_size(b"name\0abc"), 0);
        let mut huge = [0u8; 128];
        huge[..4].copy_from_slice(b"name");
        let digits = b"999999999999999999999999999999";
        huge[5..5 + digits.len()].copy_from_slice(digits);
        assert_eq!(ym_parse_size(&huge), u32::MAX);
    }

    #[test]
    fn ota_image_validation_accepts_valid_and_rejects_corruption() {
        use crate::boot_proto::{validate_image, OtaImage, OTA_HEADER_SIZE};

        let payload = b"firmware payload bytes";
        let image = build_ota_image(payload, 0x12);
        assert_eq!(
            validate_image(&image, 1024),
            Some(OtaImage {
                version: 0x12,
                image_size: payload.len() as u32,
                image_crc: crate::boot_proto::crc32(payload),
            })
        );
        assert_eq!(validate_image(&image, payload.len() as u32 - 1), None);
        assert_eq!(validate_image(&image[..OTA_HEADER_SIZE - 1], 1024), None);
        assert_eq!(validate_image(&image[..OTA_HEADER_SIZE], 1024), None);

        let mut bad_magic = image.clone();
        bad_magic[0] ^= 0x01;
        assert_eq!(validate_image(&bad_magic, 1024), None);

        let mut bad_header_crc = image.clone();
        bad_header_crc[20] ^= 0x01;
        assert_eq!(validate_image(&bad_header_crc, 1024), None);

        let mut bad_payload = image.clone();
        bad_payload[OTA_HEADER_SIZE] ^= 0x01;
        assert_eq!(validate_image(&bad_payload, 1024), None);

        let truncated = &image[..image.len() - 1];
        assert_eq!(validate_image(truncated, 1024), None);

        let mut zero_size = image.clone();
        zero_size[12..16].copy_from_slice(&0u32.to_le_bytes());
        let header_crc = crate::boot_proto::crc32(&zero_size[..20]);
        zero_size[20..24].copy_from_slice(&header_crc.to_le_bytes());
        assert_eq!(validate_image(&zero_size, 1024), None);
    }
}
