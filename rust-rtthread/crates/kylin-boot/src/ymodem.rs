//! Ymodem-1K receiver used by the bootloader.

use crate::board::{elapsed, getc, now, putc};
use crate::flash::{flash_write_range, page_flush, state, DOWNLOAD_BASE, DOWNLOAD_SIZE};

const YM_SOH: u8 = 0x01;
const YM_STX: u8 = 0x02;
const YM_EOT: u8 = 0x04;
const YM_ACK: u8 = 0x06;
const YM_NAK: u8 = 0x15;
const YM_CAN: u8 = 0x18;
const YM_C: u8 = 0x43;

/* ---------- Ymodem ---------- */
fn ym_crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

unsafe fn ym_parse_size(packet: &[u8]) -> u32 {
    let mut name_len = 0usize;
    while name_len < packet.len() && packet[name_len] != 0 {
        name_len += 1;
    }
    if name_len + 1 >= packet.len() {
        return 0;
    }
    let mut value = 0u32;
    for &b in &packet[name_len + 1..] {
        if b.is_ascii_digit() {
            value = value * 10 + (b - b'0') as u32;
        } else {
            break;
        }
    }
    value
}

enum YmPacket {
    Packet(usize, u8),
    Eot,
    Cancel,
    Timeout,
}

unsafe fn ym_read_packet(buf: &mut [u8; 1024]) -> YmPacket {
    let Some(ch) = getc(200) else {
        return YmPacket::Timeout;
    };
    if ch == YM_EOT {
        return YmPacket::Eot;
    }
    if ch == YM_CAN {
        return YmPacket::Cancel;
    }
    if ch != YM_SOH && ch != YM_STX {
        return YmPacket::Timeout;
    }
    let size = if ch == YM_STX { 1024 } else { 128 };
    let Some(seq) = getc(1000) else {
        return YmPacket::Timeout;
    };
    let Some(nseq) = getc(1000) else {
        return YmPacket::Timeout;
    };
    if nseq != !seq {
        putc(YM_NAK);
        return YmPacket::Timeout;
    }
    for i in 0..size {
        let Some(b) = getc(1000) else {
            putc(YM_NAK);
            return YmPacket::Timeout;
        };
        buf[i] = b;
    }
    let Some(c1) = getc(1000) else {
        putc(YM_NAK);
        return YmPacket::Timeout;
    };
    let Some(c2) = getc(1000) else {
        putc(YM_NAK);
        return YmPacket::Timeout;
    };
    let got = ((c1 as u16) << 8) | c2 as u16;
    if got != ym_crc16(&buf[..size]) {
        putc(YM_NAK);
        return YmPacket::Timeout;
    }
    YmPacket::Packet(size, seq)
}

pub(crate) unsafe fn ym_receive(file_size: &mut u32) -> bool {
    let mut packet = [0u8; 1024];
    let start = now();
    let mut last_c = 0u32;
    let mut last_rx = 0u32;
    let mut started = false;
    let mut finishing = false;
    let mut expected_seq = 0u32;
    let mut expected_size = 0u32;
    let mut total = 0u32;

    loop {
        match ym_read_packet(&mut packet) {
            YmPacket::Eot => {
                putc(YM_ACK);
                putc(YM_C);
                finishing = true;
                expected_seq = 0;
                continue;
            }
            YmPacket::Cancel => return false,
            YmPacket::Timeout => {
                if !started {
                    if elapsed(start) >= 60_000 {
                        return false;
                    }
                    if elapsed(last_c) >= 1000 {
                        putc(YM_C);
                        last_c = now();
                    }
                } else if elapsed(last_rx) >= 30_000 {
                    return false;
                }
                continue;
            }
            YmPacket::Packet(size, seq) => {
                last_rx = now();
                if finishing {
                    putc(YM_ACK);
                    if !page_flush() {
                        return false;
                    }
                    *file_size = total;
                    state().download_total = total;
                    return true;
                }
                if !started {
                    if packet[0] == 0 {
                        putc(YM_ACK);
                        putc(YM_C);
                        continue;
                    }
                    expected_size = ym_parse_size(&packet[..size]);
                    if expected_size == 0 || expected_size > DOWNLOAD_SIZE {
                        putc(YM_CAN);
                        return false;
                    }
                    started = true;
                    expected_seq = 1;
                    total = 0;
                    putc(YM_ACK);
                    putc(YM_C);
                    last_c = now();
                    continue;
                }
                if expected_seq != seq as u32 {
                    if seq as u32 == expected_seq.wrapping_sub(1) {
                        putc(YM_ACK);
                        continue;
                    }
                    putc(YM_NAK);
                    continue;
                }
                let remaining = expected_size - total;
                let chunk = (size as u32).min(remaining);
                if chunk > 0 {
                    if !flash_write_range(DOWNLOAD_BASE, total, &packet[..chunk as usize]) {
                        putc(YM_CAN);
                        return false;
                    }
                    total += chunk;
                }
                expected_seq += 1;
                putc(YM_ACK);
            }
        }
    }
}
