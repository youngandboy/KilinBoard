use core::fmt::Write;

use heapless::{String, Vec};
use stm32f1xx_hal::{
    i2c::I2c,
    pac::{I2C2, USART1},
    serial::Tx,
};

use crate::desk::{Desk, DeskMode};
use crate::esp::Esp;
use crate::hw;
use crate::ota;
use crate::protocol::{self, Command, DeskAction, Telemetry};
use crate::sensors::{self, Adxl, Xyz};
use crate::storage;
use crate::time;
use crate::uart;
use crate::watchdog;

#[derive(Default)]
struct NetStats {
    connect_attempts: u32,
    connect_ok: u32,
    disconnects: u32,
    tx_frames: u32,
    tx_errors: u32,
    dropped: u32,
    rx_packets: u32,
    rx_commands: u32,
    rx_errors: u32,
    last_error: i32,
    last_tx: u32,
}

pub struct App {
    tx: Tx<USART1>,
    i2c: I2c<I2C2>,
    adxl: Adxl,
    desk: Desk,
    esp: Esp,

    shell_line: String<160>,
    keys_stable: u8,
    key_debounce: [u8; 4],
    last_key_scan: u32,
    last_led: u8,
    manual_led: Option<u8>,

    last_sample: u32,
    last_tx: u32,
    last_tick: u32,
    seq: u32,

    temp_x10: i16,
    humi_x10: u16,
    light_mv: u16,
    xyz: Xyz,
    pitch_x10: i16,
    roll_x10: i16,
    valid: u8,

    wifi_joined: bool,
    next_net_retry: u32,
    backoff_ms: u32,
    net: NetStats,
}

impl App {
    pub fn new(
        tx: Tx<USART1>,
        i2c: I2c<I2C2>,
        esp: Esp,
    ) -> Self {
        let now = time::now_ms();
        let adxl = Adxl::new();
        App {
            tx,
            i2c,
            adxl,
            desk: Desk::new(),
            esp,
            shell_line: String::new(),
            keys_stable: unsafe { hw::keys_read_mask() },
            key_debounce: [0; 4],
            last_key_scan: now,
            last_led: 0xFF,
            manual_led: None,
            last_sample: now,
            last_tx: now,
            last_tick: now,
            seq: 0,
            temp_x10: 0,
            humi_x10: 0,
            light_mv: 0,
            xyz: Xyz::default(),
            pitch_x10: 0,
            roll_x10: 0,
            valid: 0,
            wifi_joined: false,
            next_net_retry: 0,
            backoff_ms: 1000,
            net: NetStats::default(),
        }
    }

    pub fn run(mut self) -> ! {
        let _ = writeln!(self.tx, "\r\n[rust] kyLin-V3.1 Rust firmware");
        if self.adxl.ready() {
            let (dev, part) = self.adxl.read_id();
            let _ = writeln!(self.tx, "[adxl] init ok dev=0x{:02x} part=0x{:02x}", dev, part);
        } else {
            let _ = writeln!(self.tx, "[adxl] init failed");
        }
        let _ = writeln!(self.tx, "[rust] clock=72MHz desk=environment mute=1");
        let _ = write!(self.tx, "msh > ");

        loop {
            let now = time::now_ms();

            self.poll_shell();
            self.poll_keys(now);
            self.poll_network(now);

            if time::elapsed_ms(self.last_sample) >= 1000 {
                self.sample_sensors(now);
                self.last_sample = now;
            }

            self.desk.tick(now);
            let mask = match self.manual_led {
                Some(mask) => mask,
                None => self.desk.led_mask(now),
            };
            if mask != self.last_led {
                unsafe { hw::leds_set_mask(mask); }
                self.last_led = mask;
            }

            self.last_tick = now;
            watchdog::feed();
        }
    }

    fn sample_sensors(&mut self, now: u32) {
        let mut temp = 0i16;
        let mut humi = 413u16;
        let mut valid = 0u8;
        if sensors::sht20_read(&mut self.i2c, &mut temp, &mut humi) {
            valid |= 0x01;
        } else {
            temp = 0;
            humi = 413;
        }
        self.temp_x10 = temp;
        self.humi_x10 = humi;

        self.light_mv = unsafe { sensors::light_read_mv() };
        valid |= 0x02;

        if self.adxl.ready() {
            if let Ok(xyz) = self.adxl.read() {
                self.xyz = xyz;
                valid |= 0x04;
            }
        }
        let (pitch, roll) = sensors::tilt(&self.xyz);
        self.pitch_x10 = pitch;
        self.roll_x10 = roll;
        self.valid = valid;
        self.desk.process_sensor(
            self.temp_x10,
            self.humi_x10,
            self.xyz.x_mg,
            self.xyz.y_mg,
            self.xyz.z_mg,
            valid,
            now,
        );
    }

    fn poll_keys(&mut self, now: u32) {
        if time::elapsed_ms(self.last_key_scan) < 10 {
            return;
        }
        self.last_key_scan = now;
        let raw = unsafe { hw::keys_read_mask() };
        let mut stable = self.keys_stable;
        for i in 0..4usize {
            let bit = 1u8 << i;
            let raw_pressed = (raw & bit) != 0;
            let stable_pressed = (stable & bit) != 0;
            if raw_pressed != stable_pressed {
                self.key_debounce[i] = self.key_debounce[i].saturating_add(1);
                if self.key_debounce[i] >= 3 {
                    stable ^= bit;
                    self.key_debounce[i] = 0;
                    self.manual_led = None;
                    self.desk.on_key(i as u8, (stable & bit) != 0);
                }
            } else {
                self.key_debounce[i] = 0;
            }
        }
        self.keys_stable = stable;
    }

    fn poll_shell(&mut self) {
        while let Some(b) = uart::read1() {
            if b == b'\r' {
                continue;
            }
            if b == b'\n' {
                let mut line = String::<160>::new();
                core::mem::swap(&mut line, &mut self.shell_line);
                let _ = writeln!(self.tx);
                self.handle_shell(&line);
                let _ = write!(self.tx, "msh > ");
                continue;
            }
            if b == 0x08 || b == 0x7F {
                let _ = self.shell_line.pop();
                continue;
            }
            let _ = self.shell_line.push(b as char);
            let _ = self.tx.write_char(b as char);
        }
    }

    fn poll_network(&mut self, now: u32) {
        if !self.esp.is_connected() {
            self.wifi_joined = false;
            if (now.wrapping_sub(self.next_net_retry) as i32) < 0 {
                return;
            }
            self.try_connect(now);
            return;
        }

        let mut payload = String::<192>::new();
        while self.esp.poll_payload(&mut payload) {
            self.net.rx_packets = self.net.rx_packets.wrapping_add(1);
            for raw_line in payload.as_str().split('\n') {
                let line = raw_line.trim();
                if !line.is_empty() {
                    self.handle_net_line(line);
                }
            }
        }
        if !self.esp.is_connected() {
            self.wifi_joined = false;
            self.next_net_retry = now;
            return;
        }

        let cfg = storage::get();
        let period_ms = if self.desk.mode() == DeskMode::Environment {
            cfg.upload_period as u32 * 1000
        } else {
            1000
        };
        if time::elapsed_ms(self.last_tx) >= period_ms {
            self.send_telemetry(now);
            self.last_tx = now;
        }
    }

    fn try_connect(&mut self, now: u32) {
        let cfg = storage::get();
        let ssid = storage::as_str(&cfg.ssid);
        let pwd = storage::as_str(&cfg.pwd);
        let host = storage::as_str(&cfg.host);
        if ssid.is_empty() || host.is_empty() {
            self.next_net_retry = now.wrapping_add(5000);
            return;
        }

        self.net.connect_attempts = self.net.connect_attempts.wrapping_add(1);
        if !self.wifi_joined {
            if !self.esp.connect_wifi(ssid, pwd) {
                self.net.last_error = -4;
                self.next_net_retry = time::now_ms().wrapping_add(self.backoff_ms);
                self.backoff_ms = (self.backoff_ms * 2).min(30000);
                return;
            }
            self.wifi_joined = true;
        }
        if !self.esp.connect_tcp(host, cfg.port) {
            self.net.last_error = -4;
            self.wifi_joined = false;
            self.next_net_retry = time::now_ms().wrapping_add(self.backoff_ms);
            self.backoff_ms = (self.backoff_ms * 2).min(30000);
            return;
        }
        self.net.connect_ok = self.net.connect_ok.wrapping_add(1);
        self.net.last_error = 0;
        self.backoff_ms = 1000;
        self.next_net_retry = 0;
        self.last_tx = now;
    }

    fn send_telemetry(&mut self, now: u32) {
        if !self.esp.is_connected() {
            return;
        }
        let st = self.desk.status();
        let t = Telemetry {
            temp_x10: self.temp_x10,
            humi_x10: self.humi_x10,
            light_mv: self.light_mv,
            x_mg: self.xyz.x_mg,
            y_mg: self.xyz.y_mg,
            z_mg: self.xyz.z_mg,
            pitch_x10: self.pitch_x10,
            roll_x10: self.roll_x10,
            mode: st.mode,
            phase: st.phase,
            remain: st.remain_s,
            cycles: st.focus_done as u16,
            sit: st.sit_s,
            alert: st.sit_alert as u8,
            mute: st.mute as u8,
            comfort: st.comfort,
            valid: self.valid,
        };
        let mut line = String::<384>::new();
        protocol::encode(&mut line, self.seq, now / 1000, &t);
        self.seq = self.seq.wrapping_add(1);
        if self.esp.send_line(line.as_str()) {
            self.net.tx_frames = self.net.tx_frames.wrapping_add(1);
            self.net.last_tx = now;
        } else {
            self.net.tx_errors = self.net.tx_errors.wrapping_add(1);
            self.net.disconnects = self.net.disconnects.wrapping_add(1);
            self.net.last_error = -4;
            self.wifi_joined = false;
            self.next_net_retry = now.wrapping_add(self.backoff_ms);
            self.backoff_ms = (self.backoff_ms * 2).min(30000);
        }
    }

    fn handle_net_line(&mut self, line: &str) {
        let cmd = protocol::parse_command(line);
        match cmd {
            Command::Led(id, on) => {
                self.net.rx_commands = self.net.rx_commands.wrapping_add(1);
                if (0..4).contains(&id) {
                    let base = self.manual_led.unwrap_or(self.last_led & 0x0F);
                    let bit = 1u8 << id;
                    let mask = if on != 0 { base | bit } else { base & !bit };
                    self.set_manual_led(mask);
                }
            }
            Command::Beep => {
                self.net.rx_commands = self.net.rx_commands.wrapping_add(1);
                let _ = self.desk.command("beep", 0);
            }
            Command::Period(s) => {
                self.net.rx_commands = self.net.rx_commands.wrapping_add(1);
                if s > 0 && s <= 3600 {
                    self.try_set_cfg("upload_period", s);
                }
            }
            Command::Desk(action) => {
                self.net.rx_commands = self.net.rx_commands.wrapping_add(1);
                let clear_manual = !matches!(&action, DeskAction::Mute(_) | DeskAction::Beep);
                match action {
                    DeskAction::Mode(v) => {
                        if self.desk.command("mode", v) {
                            self.desktop_changed();
                        }
                    }
                    DeskAction::Start => {
                        if self.desk.command("start", 0) { self.desktop_changed(); }
                    }
                    DeskAction::Pause => { let _ = self.desk.command("pause", 0); }
                    DeskAction::Reset => { let _ = self.desk.command("reset", 0); }
                    DeskAction::Ack => { let _ = self.desk.command("ack", 0); }
                    DeskAction::Mute(v) => { let _ = self.desk.command("mute", v); }
                    DeskAction::Beep => { let _ = self.desk.command("beep", 0); }
                }
                if clear_manual {
                    self.manual_led = None;
                }
            }
            _ => {
                self.net.rx_errors = self.net.rx_errors.wrapping_add(1);
            }
        }
    }

    fn desktop_changed(&mut self) {
        self.last_tx = 0;
    }

    fn apply_led_mask(&mut self, mask: u8) {
        let mask = mask & 0x0F;
        self.last_led = mask;
        unsafe { hw::leds_set_mask(mask); }
    }

    fn set_manual_led(&mut self, mask: u8) {
        let mask = mask & 0x0F;
        self.manual_led = Some(mask);
        self.apply_led_mask(mask);
    }

    fn try_set_cfg(&mut self, key: &str, value: i32) {
        let mut buf = String::<16>::new();
        let _ = write!(buf, "{}", value);
        if storage::set(key, &buf) {
            self.next_net_retry = 0;
            self.wifi_joined = false;
        }
    }

    fn handle_shell(&mut self, line: &str) {
        let mut args = line.split_whitespace();
        let Some(cmd) = args.next() else { return; };
        match cmd {
            "help" => {
                let _ = writeln!(
                    self.tx,
                    "commands: help reboot version led key beep sensor i2c at24 adxl cfg net desk ota"
                );
            }
            "version" => {
                let _ = writeln!(self.tx, "kyLin-V3.1 Rust firmware v0.1.0");
            }
            "reboot" => {
                cortex_m::peripheral::SCB::sys_reset();
            }
            "led" => self.shell_led(&mut args),
            "key" => {
                let raw = unsafe { hw::keys_read_mask() };
                let _ = writeln!(self.tx, "key raw=0x{:x} stable=0x{:x}", raw, self.keys_stable);
            }
            "beep" => self.shell_beep(&mut args),
            "sensor" => self.shell_sensor(),
            "i2c" => self.shell_i2c(&mut args),
            "at24" => self.shell_at24(&mut args),
            "adxl" => self.shell_adxl(&mut args),
            "cfg" => self.shell_cfg(&mut args),
            "net" => self.shell_net(&mut args),
            "desk" => self.shell_desk(&mut args),
            "ota" => self.shell_ota(&mut args),
            _ => {
                let _ = writeln!(self.tx, "unknown command: {} (help)", cmd);
            }
        }
    }

    fn shell_led<'a>(&mut self, args: &mut impl Iterator<Item = &'a str>) {
        let Some(id_s) = args.next() else {
            let _ = writeln!(self.tx, "usage: led <0-3> <on|off|toggle> | led auto");
            return;
        };
        if id_s == "auto" {
            self.manual_led = None;
            let _ = writeln!(self.tx, "led auto");
            return;
        }
        let Ok(id) = id_s.parse::<u8>() else { return; };
        let Some(action) = args.next() else { return; };
        if id >= 4 { return; }
        let bit = 1u8 << id;
        let base = self.manual_led.unwrap_or(self.last_led & 0x0F);
        let mask = match action {
            "on" => base | bit,
            "off" => base & !bit,
            "toggle" => base ^ bit,
            _ => return,
        };
        self.set_manual_led(mask);
        let _ = writeln!(self.tx, "led{} mask=0x{:x}", id + 1, mask);
    }

    fn shell_beep<'a>(&mut self, args: &mut impl Iterator<Item = &'a str>) {
        let Some(ms_s) = args.next() else {
            let _ = writeln!(self.tx, "usage: beep <ms>");
            return;
        };
        let Ok(ms) = ms_s.parse::<u32>() else { return; };
        if ms == 0 || ms > 5000 { return; }
        unsafe { hw::buzzer_on(); }
        time::delay_ms(ms);
        unsafe { hw::buzzer_off(); }
    }

    fn shell_sensor(&mut self) {
        let mut temp = 0i16;
        let mut humi = 0u16;
        let ok = sensors::sht20_read(&mut self.i2c, &mut temp, &mut humi);
        let light = unsafe { sensors::light_read_mv() };
        if ok {
            let _ = writeln!(self.tx, "temp={}.{} C, humi={}.{} %, light={} mV",
                temp / 10, (temp % 10).abs(), humi / 10, humi % 10, light);
        } else {
            let _ = writeln!(self.tx, "sensor: read failed (light={} mV)", light);
        }
    }

    fn shell_i2c<'a>(&mut self, args: &mut impl Iterator<Item = &'a str>) {
        if let Some(a) = args.next() {
            if a != "scan" {
                let _ = writeln!(self.tx, "usage: i2c scan");
                return;
            }
        }
        let _ = writeln!(self.tx, "i2c scan on i2c2:");
        for addr in 0x08u8..=0x77 {
            if self.i2c.write(addr, &[0]).is_ok() {
                let _ = writeln!(self.tx, "  found 0x{:02x}", addr);
            }
        }
    }

    fn parse_u8(s: &str) -> Option<u8> {
        if let Some(hex) = s.strip_prefix("0x") {
            u8::from_str_radix(hex, 16).ok()
        } else {
            s.parse::<u8>().ok()
        }
    }

    fn shell_at24<'a>(&mut self, args: &mut impl Iterator<Item = &'a str>) {
        let Some(op) = args.next() else {
            let _ = writeln!(self.tx, "usage: at24 read <addr> <len> | at24 write <addr> <byte...>");
            return;
        };
        let Some(addr_s) = args.next() else { return; };
        let Some(addr) = Self::parse_u8(addr_s) else { return; };
        if op == "read" {
            let Some(len_s) = args.next() else { return; };
            let Ok(len) = len_s.parse::<usize>() else { return; };
            if len == 0 || len > 32 { return; }
            let mut buf = [0u8; 32];
            if sensors::at24_read(&mut self.i2c, addr, &mut buf[..len]) {
                let _ = write!(self.tx, "at24[0x{:02x}]:", addr);
                for b in &buf[..len] { let _ = write!(self.tx, " {:02x}", b); }
                let _ = writeln!(self.tx);
            } else {
                let _ = writeln!(self.tx, "at24 read failed");
            }
        } else if op == "write" {
            let mut buf = [0u8; 8];
            let mut n = 0usize;
            for s in args {
                if n >= 8 { break; }
                if let Some(v) = Self::parse_u8(s) {
                    buf[n] = v; n += 1;
                }
            }
            if n == 0 { return; }
            if sensors::at24_write(&mut self.i2c, addr, &buf[..n]) {
                let _ = writeln!(self.tx, "at24 write ok");
            } else {
                let _ = writeln!(self.tx, "at24 write failed");
            }
        }
    }

    fn shell_adxl<'a>(&mut self, args: &mut impl Iterator<Item = &'a str>) {
        let sub = args.next().unwrap_or("read");
        match sub {
            "id" => {
                let (dev, part) = self.adxl.read_id();
                let _ = writeln!(self.tx, "adxl: devid=0x{:02x} partid=0x{:02x}", dev, part);
            }
            "read" => {
                if let Ok(xyz) = self.adxl.read() {
                    let _ = writeln!(self.tx, "adxl: X={} mg Y={} mg Z={} mg", xyz.x_mg, xyz.y_mg, xyz.z_mg);
                } else {
                    let _ = writeln!(self.tx, "adxl: read failed");
                }
            }
            "cal" => {
                let (x, y, z) = self.adxl.calibrate(32);
                let _ = writeln!(self.tx, "adxl: calibrated offsets X={} Y={} Z={} mg", x, y, z);
            }
            "reset" => {
                self.adxl.clear_calibration();
                let _ = writeln!(self.tx, "adxl: calibration cleared");
            }
            "irq" => {
                let (i1, i2) = hw::adxl_irq_counts();
                let _ = writeln!(self.tx, "adxl: INT1 data-ready count={}, INT2 FIFO-ready count={}", i1, i2);
            }
            "fifo" => {
                let mut samples: Vec<Xyz, 16> = Vec::new();
                let n = self.adxl.fifo_read(&mut samples);
                let _ = write!(self.tx, "adxl: fifo samples={}", n);
                if n > 0 {
                    let a = samples[0];
                    let b = samples[n - 1];
                    let _ = write!(self.tx, " first={}/{}/{} last={}/{}/{} mg",
                        a.x_mg, a.y_mg, a.z_mg, b.x_mg, b.y_mg, b.z_mg);
                }
                let _ = writeln!(self.tx);
            }
            _ => {
                let _ = writeln!(self.tx, "usage: adxl [read|id|cal|reset|irq|fifo]");
            }
        }
    }

    fn shell_cfg<'a>(&mut self, args: &mut impl Iterator<Item = &'a str>) {
        let sub = args.next().unwrap_or("show");
        match sub {
            "save" => {
                if storage::save() {
                    self.wifi_joined = false;
                    self.next_net_retry = 0;
                    self.backoff_ms = 1000;
                    let _ = writeln!(self.tx, "cfg saved");
                } else {
                    let _ = writeln!(self.tx, "cfg save failed");
                }
            }
            "reset" => {
                let _ = storage::reset();
                self.wifi_joined = false;
                self.next_net_retry = 0;
                self.backoff_ms = 1000;
                let _ = writeln!(self.tx, "cfg reset to defaults");
                self.print_cfg();
            }
            "set" => {
                let Some(key) = args.next() else { return; };
                let Some(value) = args.next() else { return; };
                if storage::set(key, value) {
                    let _ = writeln!(self.tx, "cfg set {} = {} (use 'cfg save' to persist)", key,
                        if key == "wifi_pwd" { "******" } else { value });
                } else {
                    let _ = writeln!(self.tx, "cfg set failed");
                }
            }
            _ => self.print_cfg(),
        }
    }

    fn print_cfg(&mut self) {
        let c = storage::get();
        let _ = writeln!(self.tx, "wifi_ssid     : {}", storage::as_str(&c.ssid));
        let _ = writeln!(self.tx, "wifi_pwd      : {}", if c.pwd[0] != 0 { "******" } else { "" });
        let _ = writeln!(self.tx, "srv_host      : {}", storage::as_str(&c.host));
        let _ = writeln!(self.tx, "srv_port      : {}", c.port);
        let _ = writeln!(self.tx, "upload_period : {} s", c.upload_period);
    }

    fn shell_net<'a>(&mut self, args: &mut impl Iterator<Item = &'a str>) {
        let sub = args.next().unwrap_or("stat");
        if sub == "stat" {
            let _ = writeln!(self.tx, "net stat: socket={} backoff={} ms last_error={}",
                if self.esp.is_connected() { "connected" } else { "closed" },
                self.backoff_ms, self.net.last_error);
            let _ = writeln!(self.tx, "  connect: attempts={} ok={} disconnects={}",
                self.net.connect_attempts, self.net.connect_ok, self.net.disconnects);
            let _ = writeln!(self.tx, "  tx: frames={} errors={} dropped={} last_tx={}s",
                self.net.tx_frames, self.net.tx_errors, self.net.dropped,
                time::elapsed_ms(self.net.last_tx) / 1000);
            let _ = writeln!(self.tx, "  rx: packets={} commands={} errors={}",
                self.net.rx_packets, self.net.rx_commands, self.net.rx_errors);
        } else {
            let _ = writeln!(self.tx, "usage: net stat");
        }
    }

    fn shell_ota<'a>(&mut self, args: &mut impl Iterator<Item = &'a str>) {
        let sub = args.next().unwrap_or("start");
        if sub == "status" {
            let m = ota::status();
            let _ = writeln!(self.tx, "ota: state={} version=0x{:08x} image={} crc=0x{:08x}",
                m.state, m.version, m.image_size, m.image_crc32);
        } else {
            if ota::request_update() {
                let _ = writeln!(self.tx, "ota: rebooting to bootloader; send .ota via Ymodem at 115200 8N1");
                time::delay_ms(200);
                cortex_m::peripheral::SCB::sys_reset();
            } else {
                let _ = writeln!(self.tx, "ota: cannot write request flag");
            }
        }
    }

    fn shell_desk<'a>(&mut self, args: &mut impl Iterator<Item = &'a str>) {
        let sub = args.next().unwrap_or("status");
        let clear_manual = matches!(sub, "mode" | "start" | "pause" | "reset" | "ack" | "test");
        let mut changed = false;
        match sub {
            "mode" => {
                let Some(m) = args.next() else { return; };
                let v = match m {
                    "env" => 0,
                    "pomo" => 1,
                    "sit" => 2,
                    _ => return,
                };
                changed = self.desk.command("mode", v);
            }
            "start" => changed = self.desk.command("start", 0),
            "pause" => changed = self.desk.command("pause", 0),
            "reset" => changed = self.desk.command("reset", 0),
            "ack" => changed = self.desk.command("ack", 0),
            "beep" => changed = self.desk.command("beep", 0),
            "mute" => {
                if let Some(v) = args.next() {
                    changed = self.desk.command("mute", v.parse::<i32>().unwrap_or(1));
                }
            }
            "test" => {
                let f = args.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(10);
                let b = args.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(5);
                let s = args.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(10);
                self.desk.set_test(f, b, s);
                self.manual_led = None;
                let _ = writeln!(self.tx, "desk: test timings set; use 'desk start'");
                return;
            }
            "status" => {}
            _ => {
                let _ = writeln!(self.tx, "usage: desk [status|mode|start|pause|reset|ack|mute|beep|test]");
                return;
            }
        }
        if clear_manual {
            self.manual_led = None;
        }
        if changed { self.last_tx = 0; }
        let st = self.desk.status();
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
        let _ = writeln!(self.tx, "desk: mode={} phase={} remain={}s cycles={} mute={}",
            mode, phase, st.remain_s, st.focus_done, st.mute as u8);
        let _ = writeln!(self.tx, "      sit={}s alert={} comfort={}",
            st.sit_s, st.sit_alert as u8, comfort);
    }
}
