use core::fmt::Write;

use heapless::String;

#[derive(Clone, Copy)]
pub struct Telemetry {
    pub temp_x10: i16,
    pub humi_x10: u16,
    pub light_mv: u16,
    pub x_mg: i16,
    pub y_mg: i16,
    pub z_mg: i16,
    pub pitch_x10: i16,
    pub roll_x10: i16,
    pub mode: u8,
    pub phase: u8,
    pub remain: u16,
    pub cycles: u16,
    pub sit: u16,
    pub alert: u8,
    pub mute: u8,
    pub comfort: u8,
    pub valid: u8,
}

fn push_signed_tenths(out: &mut String<384>, value: i16) {
    if value < 0 {
        let _ = out.push('-');
    }
    let abs = value.unsigned_abs();
    let _ = write!(out, "{}.{}", abs / 10, abs % 10);
}

pub fn encode(buf: &mut String<384>, seq: u32, uptime_s: u32, t: &Telemetry) {
    buf.clear();
    let _ = write!(
        buf,
        "{{\"v\":1,\"t\":\"d\",\"seq\":{},\"up\":{},\"temp\":",
        seq, uptime_s
    );
    push_signed_tenths(buf, t.temp_x10);
    let _ = write!(
        buf,
        ",\"humi\":{}.{},\"light\":{},\"ax\":{},\"ay\":{},\"az\":{},\"pitch\":",
        t.humi_x10 / 10,
        t.humi_x10 % 10,
        t.light_mv,
        t.x_mg,
        t.y_mg,
        t.z_mg
    );
    push_signed_tenths(buf, t.pitch_x10);
    let _ = buf.push_str(",\"roll\":");
    push_signed_tenths(buf, t.roll_x10);
    let _ = write!(
        buf,
        ",\"mode\":{},\"phase\":{},\"remain\":{},\"cycles\":{},\"sit\":{},\"alert\":{},\"mute\":{},\"comfort\":{},\"valid\":{}}}\n",
        t.mode,
        t.phase,
        t.remain,
        t.cycles,
        t.sit,
        t.alert,
        t.mute,
        t.comfort,
        t.valid
    );
}

pub enum DeskAction {
    Mode(i32),
    Start,
    Pause,
    Reset,
    Ack,
    Mute(i32),
    Beep,
}

pub enum Command {
    Led(i32, i32),
    Beep(u16),
    Period(i32),
    Desk(DeskAction),
    Unknown,
}

fn find_int(line: &str, key: &str) -> Option<i32> {
    let pos = line.find(key)? + key.len();
    let bytes = line.as_bytes();
    let mut i = pos;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b':') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'"' {
        i += 1;
    }
    let start = i;
    if i < bytes.len() && (bytes[i] == b'-' || bytes[i] == b'+') {
        i += 1;
    }
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return None;
    }
    line[start..i].parse::<i32>().ok()
}

fn find_str<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let pos = line.find(key)? + key.len();
    let bytes = line.as_bytes();
    let mut i = pos;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b':') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'"' {
        i += 1;
    }
    let start = i;
    while i < bytes.len() && bytes[i] != b'"' && bytes[i] != b',' && bytes[i] != b'}' {
        i += 1;
    }
    Some(&line[start..i])
}

pub fn parse_command(line: &str) -> Command {
    if line.contains("\"desk\":") {
        let action = match find_str(line, "\"desk\":") {
            Some(s) => s,
            None => return Command::Unknown,
        };
        let v = find_int(line, "\"v\":").unwrap_or(0);
        return match action {
            "mode" => Command::Desk(DeskAction::Mode(v)),
            "start" => Command::Desk(DeskAction::Start),
            "pause" => Command::Desk(DeskAction::Pause),
            "reset" => Command::Desk(DeskAction::Reset),
            "ack" => Command::Desk(DeskAction::Ack),
            "mute" => Command::Desk(DeskAction::Mute(v)),
            "beep" => Command::Desk(DeskAction::Beep),
            _ => Command::Unknown,
        };
    }
    if line.contains("\"led\":") {
        let id = find_int(line, "\"led\":").unwrap_or(-1);
        let on = find_int(line, "\"on\":").unwrap_or(0);
        return Command::Led(id, on);
    }
    if line.contains("\"beep\":") {
        let ms = find_int(line, "\"beep\":").unwrap_or(120);
        let ms = if ms < 1 { 1 } else if ms > 5000 { 5000 } else { ms };
        return Command::Beep(ms as u16);
    }
    if line.contains("\"period\":") {
        let s = find_int(line, "\"period\":").unwrap_or(0);
        return Command::Period(s);
    }
    Command::Unknown
}
