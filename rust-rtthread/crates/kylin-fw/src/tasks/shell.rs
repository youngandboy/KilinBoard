use core::fmt::Write;

use heapless::String;
use stm32f1xx_hal::{
    pac::USART1,
    serial::Tx,
};

use crate::hw;
use crate::ipc::*;
use crate::ota;
use crate::owned::SHELL_TX;
use crate::storage;
use crate::time;
use crate::uart;

fn sensor_request(tx: &mut Tx<USART1>, req: SensorRequest) -> Option<SensorResponse> {
    while SENSOR_RESP.pop(Some(0)).is_some() {}
    if !SENSOR_REQ.push(req, Some(1000)) {
        let _ = writeln!(tx, "sensor service busy");
        return None;
    }
    let resp = SENSOR_RESP.pop(Some(3000));
    if resp.is_none() {
        let _ = writeln!(tx, "sensor service timeout");
    }
    resp
}

fn desk_request(tx: &mut Tx<USART1>, cmd: DeskCommand) -> Option<DeskPublic> {
    while DESK_REPLY.pop(Some(0)).is_some() {}
    if !DESK_CMD.push(
        DeskMsg {
            cmd,
            reply: true,
        },
        Some(1000),
    ) {
        let _ = writeln!(tx, "desk service busy");
        return None;
    }
    let resp = DESK_REPLY.pop(Some(1000));
    if resp.is_none() {
        let _ = writeln!(tx, "desk service timeout");
    }
    resp
}

fn print_cfg(tx: &mut Tx<USART1>) {
    let c = storage::get();
    let _ = writeln!(tx, "wifi_ssid     : {}", storage::as_str(&c.ssid));
    let _ = writeln!(
        tx,
        "wifi_pwd      : {}",
        if c.pwd[0] != 0 { "******" } else { "" }
    );
    let _ = writeln!(tx, "srv_host      : {}", storage::as_str(&c.host));
    let _ = writeln!(tx, "srv_port      : {}", c.port);
    let _ = writeln!(tx, "upload_period : {} s", c.upload_period);
}

fn print_desk(tx: &mut Tx<USART1>, public: &DeskPublic) {
    let st = public.status;
    let mode = match st.mode {
        0 => "environment",
        1 => "pomodoro",
        _ => "sedentary",
    };
    let phase = match st.phase {
        1 => "focus",
        2 => "paused",
        3 => "break",
        4 => "long-break",
        _ => "idle",
    };
    let comfort = match st.comfort {
        1 => "comfortable",
        2 => "hot",
        3 => "cold",
        4 => "dry",
        5 => "humid",
        _ => "unknown",
    };
    let _ = writeln!(
        tx,
        "desk: mode={} phase={} remain={}s cycles={} mute={}",
        mode, phase, st.remain_s, st.focus_done, st.mute as u8
    );
    let _ = writeln!(
        tx,
        "      sit={}s alert={} comfort={}",
        st.sit_s, st.sit_alert as u8, comfort
    );
}

fn print_net_stat(tx: &mut Tx<USART1>) {
    let n = *NET_PUBLIC.lock();
    let _ = writeln!(
        tx,
        "net stat: link={} socket={} backoff={} ms last_error={}",
        if n.link_up { "up" } else { "down" },
        if n.connected { "connected" } else { "closed" },
        n.backoff_ms,
        n.last_error
    );
    let _ = writeln!(
        tx,
        "  connect: attempts={} ok={} disconnects={}",
        n.connect_attempts, n.connect_ok, n.disconnects
    );
    let _ = writeln!(
        tx,
        "  tx: frames={} errors={} dropped={} last_tx={}s",
        n.tx_frames,
        n.tx_errors,
        n.dropped,
        kylin_rtos::elapsed_ms(n.last_tx) / 1000
    );
    let _ = writeln!(
        tx,
        "  rx: packets={} commands={} errors={}",
        n.rx_packets, n.rx_commands, n.rx_errors
    );
}

fn parse_u8(s: &str) -> Option<u8> {
    if let Some(hex) = s.strip_prefix("0x") {
        u8::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u8>().ok()
    }
}

fn shell_led<'a>(tx: &mut Tx<USART1>, args: &mut impl Iterator<Item = &'a str>) {
    let Some(id_s) = args.next() else {
        let _ = writeln!(tx, "usage: led <0-3> <on|off|toggle> | led auto");
        return;
    };
    if id_s == "auto" {
        let _ = desk_request(tx, DeskCommand::LedAuto);
        let _ = writeln!(tx, "led auto");
        return;
    }
    let Some(id) = id_s.parse::<u8>().ok() else {
        return;
    };
    let Some(action_s) = args.next() else {
        return;
    };
    if id >= 4 {
        return;
    }
    let action = match action_s {
        "on" => LedAction::On,
        "off" => LedAction::Off,
        "toggle" => LedAction::Toggle,
        _ => return,
    };
    if let Some(public) = desk_request(tx, DeskCommand::Led { id, action }) {
        let _ = writeln!(tx, "led{} mask=0x{:x}", id + 1, public.led_mask);
    }
}

fn shell_beep<'a>(tx: &mut Tx<USART1>, args: &mut impl Iterator<Item = &'a str>) {
    let Some(ms_s) = args.next() else {
        let _ = writeln!(tx, "usage: beep <ms>");
        return;
    };
    let Ok(ms) = ms_s.parse::<u32>() else {
        return;
    };
    if ms == 0 || ms > 5000 {
        return;
    }
    if !DESK_CMD.push(
        DeskMsg {
            cmd: DeskCommand::RawBeep(ms as u16),
            reply: false,
        },
        Some(100),
    ) {
        let _ = writeln!(tx, "desk service busy");
    }
}

fn shell_sensor(tx: &mut Tx<USART1>) {
    match sensor_request(tx, SensorRequest::ReadAll) {
        Some(SensorResponse::Reading {
            ok,
            temp_x10,
            humi_x10,
            light_mv,
        }) => {
            if ok {
                let _ = writeln!(
                    tx,
                    "temp={}.{} C, humi={}.{} %, light={} mV",
                    temp_x10 / 10,
                    (temp_x10 % 10).abs(),
                    humi_x10 / 10,
                    humi_x10 % 10,
                    light_mv
                );
            } else {
                let _ = writeln!(tx, "sensor: read failed (light={} mV)", light_mv);
            }
        }
        _ => {}
    }
}

fn shell_i2c<'a>(tx: &mut Tx<USART1>, args: &mut impl Iterator<Item = &'a str>) {
    if let Some(a) = args.next() {
        if a != "scan" {
            let _ = writeln!(tx, "usage: i2c scan");
            return;
        }
    }
    if let Some(SensorResponse::I2cScan { count, addrs }) =
        sensor_request(tx, SensorRequest::I2cScan)
    {
        let _ = writeln!(tx, "i2c scan on i2c2:");
        for i in 0..count as usize {
            if i < addrs.len() {
                let _ = writeln!(tx, "  found 0x{:02x}", addrs[i]);
            }
        }
        if count == 0 {
            let _ = writeln!(tx, "  no device");
        }
    }
}

fn shell_at24<'a>(tx: &mut Tx<USART1>, args: &mut impl Iterator<Item = &'a str>) {
    let Some(op) = args.next() else {
        let _ = writeln!(tx, "usage: at24 read <addr> <len> | at24 write <addr> <byte...>");
        return;
    };
    let Some(addr_s) = args.next() else { return; };
    let Some(addr) = parse_u8(addr_s) else { return; };
    if op == "read" {
        let Some(len_s) = args.next() else { return; };
        let Ok(len) = len_s.parse::<usize>() else { return; };
        if len == 0 || len > 32 {
            return;
        }
        if let Some(SensorResponse::At24Read { ok, len, data }) =
            sensor_request(tx, SensorRequest::At24Read { addr, len: len as u8 })
        {
            if ok {
                let _ = write!(tx, "at24[0x{:02x}]:", addr);
                for b in &data[..len as usize] {
                    let _ = write!(tx, " {:02x}", b);
                }
                let _ = writeln!(tx);
            } else {
                let _ = writeln!(tx, "at24 read failed");
            }
        }
    } else if op == "write" {
        let mut data = [0u8; 8];
        let mut n = 0usize;
        for s in args {
            if n >= 8 {
                break;
            }
            if let Some(v) = parse_u8(s) {
                data[n] = v;
                n += 1;
            }
        }
        if n == 0 {
            return;
        }
        if let Some(SensorResponse::At24Write(ok)) = sensor_request(
            tx,
            SensorRequest::At24Write {
                addr,
                len: n as u8,
                data,
            },
        ) {
            if ok {
                let _ = writeln!(tx, "at24 write ok");
            } else {
                let _ = writeln!(tx, "at24 write failed");
            }
        }
    }
}

fn shell_adxl<'a>(tx: &mut Tx<USART1>, args: &mut impl Iterator<Item = &'a str>) {
    let sub = args.next().unwrap_or("read");
    match sub {
        "id" => {
            if let Some(SensorResponse::AdxlId(dev, part)) =
                sensor_request(tx, SensorRequest::AdxlId)
            {
                let _ = writeln!(tx, "adxl: devid=0x{:02x} partid=0x{:02x}", dev, part);
            }
        }
        "read" => {
            if let Some(SensorResponse::AdxlRead(ok, x, y, z)) =
                sensor_request(tx, SensorRequest::AdxlRead)
            {
                if ok {
                    let _ = writeln!(tx, "adxl: X={} mg Y={} mg Z={} mg", x, y, z);
                } else {
                    let _ = writeln!(tx, "adxl: read failed");
                }
            }
        }
        "cal" => {
            if let Some(SensorResponse::AdxlCal(x, y, z)) =
                sensor_request(tx, SensorRequest::AdxlCal)
            {
                let _ = writeln!(tx, "adxl: calibrated offsets X={} Y={} Z={} mg", x, y, z);
            }
        }
        "reset" => {
            if let Some(SensorResponse::AdxlReset) =
                sensor_request(tx, SensorRequest::AdxlReset)
            {
                let _ = writeln!(tx, "adxl: calibration cleared");
            }
        }
        "irq" => {
            if let Some(SensorResponse::AdxlIrq(i1, i2)) =
                sensor_request(tx, SensorRequest::AdxlIrq)
            {
                let _ = writeln!(
                    tx,
                    "adxl: INT1 data-ready count={}, INT2 FIFO-ready count={}",
                    i1, i2
                );
            }
        }
        "fifo" => {
            if let Some(SensorResponse::AdxlFifo { n, first, last }) =
                sensor_request(tx, SensorRequest::AdxlFifo)
            {
                let _ = write!(tx, "adxl: fifo samples={}", n);
                if n > 0 {
                    let _ = write!(
                        tx,
                        " first={}/{}/{} last={}/{}/{} mg",
                        first.0, first.1, first.2, last.0, last.1, last.2
                    );
                }
                let _ = writeln!(tx);
            }
        }
        _ => {
            let _ = writeln!(tx, "usage: adxl [read|id|cal|reset|irq|fifo]");
        }
    }
}

fn shell_cfg<'a>(tx: &mut Tx<USART1>, args: &mut impl Iterator<Item = &'a str>) {
    let sub = args.next().unwrap_or("show");
    match sub {
        "save" => {
            if storage::save() {
                NET_RECFG.post();
                let _ = writeln!(tx, "cfg saved");
            } else {
                let _ = writeln!(tx, "cfg save failed");
            }
        }
        "reset" => {
            let _ = storage::reset();
            NET_RECFG.post();
            let _ = writeln!(tx, "cfg reset to defaults");
            print_cfg(tx);
        }
        "set" => {
            let Some(key) = args.next() else { return; };
            let Some(value) = args.next() else { return; };
            if storage::set(key, value) {
                let _ = writeln!(
                    tx,
                    "cfg set {} = {} (use 'cfg save' to persist)",
                    key,
                    if key == "wifi_pwd" { "******" } else { value }
                );
            } else {
                let _ = writeln!(tx, "cfg set failed");
            }
        }
        _ => print_cfg(tx),
    }
}

fn shell_desk<'a>(tx: &mut Tx<USART1>, args: &mut impl Iterator<Item = &'a str>) {
    let sub = args.next().unwrap_or("status");
    let cmd = match sub {
        "mode" => {
            let Some(m) = args.next() else { return; };
            let v = match m {
                "env" => 0,
                "pomo" => 1,
                "sit" => 2,
                _ => return,
            };
            DeskCommand::Mode(v)
        }
        "start" => DeskCommand::Start,
        "pause" => DeskCommand::Pause,
        "reset" => DeskCommand::Reset,
        "ack" => DeskCommand::Ack,
        "beep" => DeskCommand::Beep,
        "mute" => {
            let v = args
                .next()
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(1);
            DeskCommand::Mute(v)
        }
        "test" => {
            let f = args.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(10);
            let b = args.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(5);
            let s = args.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(10);
            if desk_request(
                tx,
                DeskCommand::Test {
                    focus_s: f,
                    break_s: b,
                    sit_s: s,
                },
            )
            .is_some()
            {
                let _ = writeln!(tx, "desk: test timings set; use 'desk start'");
            }
            return;
        }
        "status" => DeskCommand::Status,
        _ => {
            let _ = writeln!(tx, "usage: desk [status|mode|start|pause|reset|ack|mute|beep|test]");
            return;
        }
    };
    if let Some(public) = desk_request(tx, cmd) {
        print_desk(tx, &public);
    }
}

fn shell_ota<'a>(tx: &mut Tx<USART1>, args: &mut impl Iterator<Item = &'a str>) {
    let sub = args.next().unwrap_or("start");
    if sub == "status" {
        let m = ota::status();
        let _ = writeln!(
            tx,
            "ota: state={} version=0x{:08x} image={} crc=0x{:08x}",
            m.state, m.version, m.image_size, m.image_crc32
        );
    } else if ota::request_update() {
        let _ = writeln!(
            tx,
            "ota: rebooting to bootloader; send .ota via Ymodem at 115200 8N1"
        );
        time::delay_ms(200);
        cortex_m::peripheral::SCB::sys_reset();
    } else {
        let _ = writeln!(tx, "ota: cannot write request flag");
    }
}

fn handle_command(tx: &mut Tx<USART1>, line: &str) {
    let mut args = line.split_whitespace();
    let Some(cmd) = args.next() else { return; };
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
        "wdt" => {
            if args.next() == Some("test") {
                crate::tasks::supervisor::set_feed_enabled(false);
                let _ = writeln!(tx, "wdt: feed disabled, reset expected in ~5 s");
            } else {
                let _ = writeln!(tx, "usage: wdt test   (stop feeding IWDG, expect reset in ~5 s)");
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
