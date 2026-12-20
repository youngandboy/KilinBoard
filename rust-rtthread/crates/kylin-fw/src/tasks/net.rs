use core::cell::UnsafeCell;
use core::fmt::Write;

use heapless::String;

use crate::esp::Esp;
use crate::ipc::*;
use crate::owned::ESP_DEV;
use crate::protocol::{self, Command, DeskAction, Telemetry};
use crate::storage;

const NET_LINE_CAP: usize = 512;

struct NetLineCell(UnsafeCell<String<NET_LINE_CAP>>);
// SAFETY: only the net task accesses NET_RX_LINE.
unsafe impl Sync for NetLineCell {}
static NET_RX_LINE: NetLineCell = NetLineCell(UnsafeCell::new(String::new()));

fn publish(net: &NetPublic) {
    *NET_PUBLIC.lock() = *net;
}

fn handle_line(line: &str, net: &mut NetPublic) {
    match protocol::parse_command(line) {
        Command::Led(id, on) => {
            net.rx_commands = net.rx_commands.wrapping_add(1);
            if (0..4).contains(&id) {
                let action = if on != 0 {
                    LedAction::On
                } else {
                    LedAction::Off
                };
                let msg = DeskMsg {
                    cmd: DeskCommand::Led {
                        id: id as u8,
                        action,
                    },
                    reply: false,
                };
                if !DESK_CMD.push(msg, Some(100)) {
                    net.dropped = net.dropped.wrapping_add(1);
                }
            }
        }
        Command::Beep(ms) => {
            net.rx_commands = net.rx_commands.wrapping_add(1);
            if !DESK_CMD.push(
                DeskMsg {
                    cmd: DeskCommand::RawBeep(ms),
                    reply: false,
                },
                Some(100),
            ) {
                net.dropped = net.dropped.wrapping_add(1);
            }
        }
        Command::Period(s) => {
            net.rx_commands = net.rx_commands.wrapping_add(1);
            if s > 0 && s <= 3600 {
                let mut buf = String::<16>::new();
                let _ = write!(buf, "{}", s);
                storage::set("upload_period", &buf);
            }
        }
        Command::Desk(action) => {
            net.rx_commands = net.rx_commands.wrapping_add(1);
            let cmd = match action {
                DeskAction::Mode(v) => DeskCommand::Mode(v),
                DeskAction::Start => DeskCommand::Start,
                DeskAction::Pause => DeskCommand::Pause,
                DeskAction::Reset => DeskCommand::Reset,
                DeskAction::Ack => DeskCommand::Ack,
                DeskAction::Mute(v) => DeskCommand::Mute(v),
                DeskAction::Beep => DeskCommand::Beep,
            };
            if !DESK_CMD.push(DeskMsg { cmd, reply: false }, Some(100)) {
                net.dropped = net.dropped.wrapping_add(1);
            }
        }
        Command::Unknown => {
            net.rx_errors = net.rx_errors.wrapping_add(1);
        }
    }
}

fn feed_rx_line_bytes(
    data: &[u8],
    net: &mut NetPublic,
    line: &mut String<NET_LINE_CAP>,
    discarding: &mut bool,
) {
    for &b in data {
        if b == b'\n' {
            let text = line.as_str().trim();
            if !*discarding && !text.is_empty() {
                handle_line(text, net);
            }
            line.clear();
            *discarding = false;
        } else if b != b'\r' {
            if *discarding {
                continue;
            }
            let printable = (0x20..0x7f).contains(&b) || b == b'\t';
            if !printable || line.push(b as char).is_err() {
                net.rx_errors = net.rx_errors.wrapping_add(1);
                *discarding = true;
                line.clear();
            }
        }
    }
}

const TCP_TEST_GREETING: &str = "hello from kylin\r\n";

fn collect_tcp_reply(esp: &mut Esp, reply: &mut NetTcpReply) {
    let start = kylin_rtos::now_ms();
    let mut last_rx = start;
    loop {
        let mut got_any = false;
        let mut drained = false;
        let _ = esp.poll_payload(&mut |chunk| {
            if !chunk.is_empty() {
                drained = true;
                got_any = true;
            }
            for &b in chunk {
                let idx = reply.recv_len as usize;
                if idx >= NET_TCP_DATA_MAX {
                    break;
                }
                reply.data[idx] = b;
                reply.recv_len += 1;
            }
        });
        let now = kylin_rtos::now_ms();
        if drained {
            last_rx = now;
        }
        if reply.recv_len as usize >= NET_TCP_DATA_MAX {
            break;
        }
        if got_any {
            if now.wrapping_sub(last_rx) >= 50 {
                break;
            }
        } else if now.wrapping_sub(start) >= 2000 {
            break;
        }
        kylin_rtos::sleep_ms(5);
    }
}

fn tcp_test(esp: &mut Esp, req: &NetTcpRequest, wifi_joined: bool) -> NetTcpReply {
    let mut reply = NetTcpReply::EMPTY;
    if !wifi_joined {
        reply.outcome = NetTcpOutcome::LinkDown;
        return reply;
    }
    let host_len = core::cmp::min(req.host_len as usize, NET_TCP_HOST_MAX);
    let Ok(host) = core::str::from_utf8(&req.host[..host_len]) else {
        reply.outcome = NetTcpOutcome::ConnectFailed;
        return reply;
    };
    if host.is_empty() || req.port == 0 {
        reply.outcome = NetTcpOutcome::ConnectFailed;
        return reply;
    }
    esp.close();
    if !esp.connect_tcp(host, req.port) {
        reply.outcome = NetTcpOutcome::ConnectFailed;
        return reply;
    }
    if esp.send_line(TCP_TEST_GREETING) {
        reply.sent = TCP_TEST_GREETING.len() as u16;
        reply.outcome = NetTcpOutcome::Ok;
        collect_tcp_reply(esp, &mut reply);
    } else {
        reply.outcome = NetTcpOutcome::SendFailed;
    }
    if esp.is_connected() {
        esp.close();
    }
    reply
}

fn attempt_connect(
    esp: &mut Esp,
    net: &mut NetPublic,
    wifi_joined: &mut bool,
    backoff: &mut u32,
    next_retry: &mut u32,
    now: u32,
) {
    let cfg = storage::get();
    let ssid = storage::as_str(&cfg.ssid);
    let pwd = storage::as_str(&cfg.pwd);
    let host = storage::as_str(&cfg.host);
    if ssid.is_empty() || host.is_empty() {
        *next_retry = now.wrapping_add(5000);
        return;
    }

    net.connect_attempts = net.connect_attempts.wrapping_add(1);
    if !*wifi_joined {
        if !esp.connect_wifi(ssid, pwd) {
            net.last_error = -4;
            *next_retry = now.wrapping_add(*backoff);
            *backoff = (*backoff * 2).min(30000);
            net.backoff_ms = *backoff;
            return;
        }
        *wifi_joined = true;
    }
    if !esp.connect_tcp(host, cfg.port) {
        net.last_error = -4;
        *wifi_joined = false;
        *next_retry = now.wrapping_add(*backoff);
        *backoff = (*backoff * 2).min(30000);
        net.backoff_ms = *backoff;
        return;
    }
    net.connect_ok = net.connect_ok.wrapping_add(1);
    net.last_error = 0;
    *backoff = 1000;
    net.backoff_ms = 1000;
    *next_retry = 0;
    net.last_tx = now;
}

pub extern "C" fn entry(_arg: usize) -> ! {
    // SAFETY: net task is the single long-lived consumer of ESP_DEV.
    let Some(esp_ptr) = (unsafe { ESP_DEV.as_mut_ptr() }) else {
        loop {
            cortex_m::asm::wfi();
        }
    };
    let esp = unsafe { &mut *esp_ptr };
    // SAFETY: net task is the single owner of NET_RX_LINE.
    let rx_line = unsafe { &mut *NET_RX_LINE.0.get() };
    rx_line.clear();
    let mut rx_discarding = false;
    let mut net = NetPublic::EMPTY;
    let mut wifi_joined = false;
    let mut next_retry = 0u32;
    let mut backoff = 1000u32;
    let mut seq = 0u32;
    let start = kylin_rtos::now_ms();
    net.last_tx = start;

    loop {
        HEALTH_EVENTS.set(EVT_NET_ALIVE);
        let now = kylin_rtos::now_ms();

        if NET_RECFG.take(Some(0)) {
            esp.close();
            esp.reset_module();
            wifi_joined = false;
            next_retry = 0;
            backoff = 1000;
            net.backoff_ms = 1000;
            net.connected = false;
            net.link_up = false;
            net.last_error = 0;
        }

        if let Some(req) = NET_TCP_REQ.pop(Some(0)) {
            let reply = tcp_test(esp, &req, wifi_joined);
            if reply.outcome != NetTcpOutcome::LinkDown {
                wifi_joined = true;
                next_retry = 0;
                backoff = 1000;
                net.backoff_ms = 1000;
                net.connected = false;
                net.link_up = true;
                net.last_error = 0;
                publish(&net);
            }
            let _ = NET_TCP_RESP.push(reply, Some(100));
            continue;
        }

        if !esp.is_connected() {
            net.connected = false;
            rx_line.clear();
            rx_discarding = false;
            if (now.wrapping_sub(next_retry) as i32) >= 0 {
                attempt_connect(
                    esp,
                    &mut net,
                    &mut wifi_joined,
                    &mut backoff,
                    &mut next_retry,
                    now,
                );
                if esp.is_connected() {
                    net.connected = true;
                }
            }
            net.link_up = wifi_joined;
            publish(&net);
            kylin_rtos::sleep_ms(5);
            continue;
        }

        net.connected = true;
        net.link_up = true;

        let mut any_rx = false;
        let packets = esp.poll_payload(&mut |chunk| {
            if !chunk.is_empty() {
                any_rx = true;
                feed_rx_line_bytes(chunk, &mut net, rx_line, &mut rx_discarding);
            }
        });
        net.rx_packets = net.rx_packets.wrapping_add(packets);
        let async_err = esp.take_async_error();
        if async_err {
            net.rx_errors = net.rx_errors.wrapping_add(1);
            net.last_error = -5;
        }

        if !esp.is_connected() {
            net.connected = false;
            wifi_joined = false;
            next_retry = kylin_rtos::now_ms();
            net.last_error = if async_err { -5 } else { -4 };
            net.disconnects = net.disconnects.wrapping_add(1);
            net.link_up = false;
            rx_line.clear();
            rx_discarding = false;
            publish(&net);
            kylin_rtos::sleep_ms(5);
            continue;
        }

        let desk_public = *DESK_PUBLIC.lock();
        let cfg = storage::get();
        let period_ms = if desk_public.status.mode == 0 {
            (cfg.upload_period as u32).saturating_mul(1000)
        } else {
            1000
        };
        if kylin_rtos::elapsed_ms(net.last_tx) >= period_ms {
            let snap = *SNAPSHOT.lock();
            let st = desk_public.status;
            let t = Telemetry {
                temp_x10: snap.temp_x10,
                humi_x10: snap.humi_x10,
                light_mv: snap.light_mv,
                x_mg: snap.xyz.x_mg,
                y_mg: snap.xyz.y_mg,
                z_mg: snap.xyz.z_mg,
                pitch_x10: snap.pitch_x10,
                roll_x10: snap.roll_x10,
                mode: st.mode,
                phase: st.phase,
                remain: st.remain_s,
                cycles: st.focus_done as u16,
                sit: st.sit_s,
                alert: st.sit_alert as u8,
                mute: st.mute as u8,
                comfort: st.comfort,
                valid: snap.valid,
            };
            let mut line = String::<384>::new();
            protocol::encode(&mut line, seq, now / 1000, &t);
            seq = seq.wrapping_add(1);
            if esp.send_line(line.as_str()) {
                net.tx_frames = net.tx_frames.wrapping_add(1);
            } else {
                net.tx_errors = net.tx_errors.wrapping_add(1);
                net.disconnects = net.disconnects.wrapping_add(1);
                net.last_error = -4;
                wifi_joined = false;
                next_retry = now.wrapping_add(backoff);
                backoff = (backoff * 2).min(30000);
                net.backoff_ms = backoff;
                net.connected = false;
                net.link_up = false;
            }
            net.last_tx = now;
        }

        net.link_up = wifi_joined;
        publish(&net);
        if any_rx {
            continue;
        }
        kylin_rtos::sleep_ms(2);
    }
}
