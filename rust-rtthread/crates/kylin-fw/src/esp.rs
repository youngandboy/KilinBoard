use core::fmt::Write;

use heapless::String;
use stm32f1xx_hal::{pac::USART2, serial::Tx};

use crate::hw;
use crate::time;
use crate::uart;

const RX_CAP: usize = 1024;
const MAX_IPD_LEN: usize = 4096;
const CTRL_LINE_CAP: usize = 32;
const IPD_MARKER: &[u8] = b"+IPD,";

pub struct Esp {
    tx: Tx<USART2>,
    tcp_connected: bool,
    async_error: bool,
    rxbuf: [u8; RX_CAP],
    rxlen: usize,
    ipd_remaining: usize,
    ctrl_line: [u8; CTRL_LINE_CAP],
    ctrl_len: usize,
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if haystack.len() < needle.len() {
        return None;
    }
    for i in 0..=haystack.len() - needle.len() {
        if &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
    }
    None
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    find_subslice(haystack, needle).is_some()
}

fn feed_control_bytes(
    data: &[u8],
    ctrl_line: &mut [u8; CTRL_LINE_CAP],
    ctrl_len: &mut usize,
    closed: &mut bool,
    error: &mut bool,
) {
    for &b in data {
        if b == b'\n' {
            let line = &ctrl_line[..*ctrl_len];
            if contains_bytes(line, b"CLOSED") || contains_bytes(line, b"WIFI DISCONNECT") {
                *closed = true;
            }
            if contains_bytes(line, b"ERROR")
                || contains_bytes(line, b"busy")
                || contains_bytes(line, b"FAIL")
            {
                *error = true;
            }
            *ctrl_len = 0;
        } else if b == b'\r' {
            continue;
        } else if (0x20..=0x7e).contains(&b) {
            if *ctrl_len < ctrl_line.len() {
                ctrl_line[*ctrl_len] = b;
                *ctrl_len += 1;
            } else {
                /* Drop an oversized unsolicited line rather than wedging the parser. */
                *ctrl_len = 0;
            }
        }
    }
}

impl Esp {
    pub fn new(tx: Tx<USART2>) -> Self {
        Esp {
            tx,
            tcp_connected: false,
            async_error: false,
            rxbuf: [0; RX_CAP],
            rxlen: 0,
            ipd_remaining: 0,
            ctrl_line: [0; CTRL_LINE_CAP],
            ctrl_len: 0,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.tcp_connected
    }

    pub fn take_async_error(&mut self) -> bool {
        let e = self.async_error;
        self.async_error = false;
        e
    }

    fn send_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            let _ = nb::block!(self.tx.write_u8(b));
        }
    }

    fn read_byte(&mut self) -> Option<u8> {
        uart::read2()
    }

    fn push_rx(&mut self, b: u8) {
        if self.rxlen < self.rxbuf.len() {
            self.rxbuf[self.rxlen] = b;
            self.rxlen += 1;
        } else {
            let half = self.rxbuf.len() / 2;
            self.rxbuf.copy_within(half.., 0);
            self.rxlen = self.rxbuf.len() - half;
            self.rxbuf[self.rxlen] = b;
            self.rxlen += 1;
        }
    }

    fn read_into_rx(&mut self) {
        while let Some(b) = self.read_byte() {
            self.push_rx(b);
        }
    }

    fn discard_uart(&mut self) {
        while self.read_byte().is_some() {}
    }

    fn reset_rx_state(&mut self) {
        self.discard_uart();
        self.rxlen = 0;
        self.ipd_remaining = 0;
        self.ctrl_len = 0;
        self.async_error = false;
    }

    fn wait_result(&mut self, timeout_ms: u32, ok: &[u8]) -> bool {
        let mut resp = String::<256>::new();
        let start = time::now_ms();
        while time::elapsed_ms(start) < timeout_ms {
            if let Some(b) = self.read_byte() {
                self.push_rx(b);
                let _ = resp.push(b as char);
                if resp.find("ERROR").is_some()
                    || resp.find("FAIL").is_some()
                    || resp.find("busy").is_some()
                    || resp.find("CLOSED").is_some()
                {
                    return false;
                }
                if let Ok(s) = core::str::from_utf8(resp.as_bytes()) {
                    if let Ok(marker) = core::str::from_utf8(ok) {
                        if s.contains(marker) {
                            return true;
                        }
                    }
                }
            } else {
                kylin_rtos::sleep_ms(1);
            }
        }
        false
    }

    pub fn close(&mut self) {
        let _ = self.command("AT+CIPCLOSE", 800);
        self.tcp_connected = false;
        self.reset_rx_state();
    }

    pub fn reset_module(&mut self) {
        unsafe {
            hw::gpio_set(hw::GPIOA_BASE, 0, false);
        }
        time::delay_ms(100);
        unsafe {
            hw::gpio_set(hw::GPIOA_BASE, 0, true);
        }
        time::delay_ms(2500);
        self.tcp_connected = false;
        self.reset_rx_state();
    }

    pub fn command(&mut self, cmd: &str, timeout_ms: u32) -> bool {
        self.discard_uart();
        self.send_bytes(cmd.as_bytes());
        self.send_bytes(b"\r\n");
        self.wait_result(timeout_ms, b"OK")
    }

    pub fn connect_wifi(&mut self, ssid: &str, pwd: &str) -> bool {
        if !self.command("AT", 1000) {
            /* Pulse the module reset if it is not answering. */
            unsafe {
                hw::gpio_set(hw::GPIOA_BASE, 0, false);
            }
            time::delay_ms(100);
            unsafe {
                hw::gpio_set(hw::GPIOA_BASE, 0, true);
            }
            time::delay_ms(2500);
            self.reset_rx_state();
            if !self.command("AT", 1000) {
                return false;
            }
        }
        let _ = self.command("ATE0", 500);
        if !self.command("AT+CWMODE=1", 1000) {
            return false;
        }
        let mut join = String::<96>::new();
        let _ = write!(join, "AT+CWJAP=\"{}\",\"{}\"", ssid, pwd);
        if !self.command(&join, 15000) {
            return false;
        }
        let _ = self.command("AT+CIPMUX=0", 1000);
        true
    }

    pub fn connect_tcp(&mut self, host: &str, port: u16) -> bool {
        /* Close any stale connection left open across an MCU reset. */
        let _ = self.command("AT+CIPCLOSE", 800);
        self.tcp_connected = false;
        self.reset_rx_state();

        let mut cmd = String::<96>::new();
        let _ = write!(cmd, "AT+CIPSTART=\"TCP\",\"{}\",{}", host, port);
        self.send_bytes(cmd.as_bytes());
        self.send_bytes(b"\r\n");
        if self.wait_result(10000, b"OK") {
            self.tcp_connected = true;
            self.reset_rx_state();
            true
        } else {
            self.tcp_connected = false;
            self.reset_rx_state();
            false
        }
    }

    pub fn send_line(&mut self, payload: &str) -> bool {
        if !self.tcp_connected {
            return false;
        }
        let mut cmd = String::<32>::new();
        let _ = write!(cmd, "AT+CIPSEND={}", payload.len());
        self.read_into_rx();
        self.send_bytes(cmd.as_bytes());
        self.send_bytes(b"\r\n");
        if !self.wait_result(2000, b">") {
            self.tcp_connected = false;
            return false;
        }
        self.send_bytes(payload.as_bytes());
        let ok = self.wait_result(3000, b"SEND OK");
        if !ok {
            self.tcp_connected = false;
        }
        ok
    }

    /// Consume available ESP UART bytes and stream any `+IPD` payload bytes
    /// to `on_data`. Returns the number of complete `+IPD` messages decoded.
    ///
    /// Handles arbitrary payload lengths across polls, split markers/headers,
    /// and unsolicited `CLOSED`/`ERROR`/`busy` lines outside IPD payloads.
    pub fn poll_payload<F: FnMut(&[u8])>(&mut self, on_data: &mut F) -> u32 {
        self.read_into_rx();
        let mut packets = 0u32;

        loop {
            if self.ipd_remaining > 0 {
                if self.rxlen == 0 {
                    break;
                }
                let take = core::cmp::min(self.ipd_remaining, self.rxlen);
                on_data(&self.rxbuf[..take]);
                if take < self.rxlen {
                    self.rxbuf.copy_within(take..self.rxlen, 0);
                }
                self.rxlen -= take;
                self.ipd_remaining -= take;
                if self.ipd_remaining == 0 {
                    packets = packets.wrapping_add(1);
                    self.ctrl_len = 0;
                }
                if self.rxlen == 0 {
                    break;
                }
                continue;
            }

            if let Some(pos) = find_subslice(&self.rxbuf[..self.rxlen], IPD_MARKER) {
                if pos > 0 {
                    let mut ctrl_line = self.ctrl_line;
                    let mut ctrl_len = self.ctrl_len;
                    let mut closed = false;
                    let mut error = false;
                    feed_control_bytes(
                        &self.rxbuf[..pos],
                        &mut ctrl_line,
                        &mut ctrl_len,
                        &mut closed,
                        &mut error,
                    );
                    self.ctrl_line = ctrl_line;
                    self.ctrl_len = ctrl_len;
                    if closed {
                        self.tcp_connected = false;
                    }
                    if error {
                        self.tcp_connected = false;
                        self.async_error = true;
                    }
                }
                self.ctrl_len = 0;

                let after = pos + IPD_MARKER.len();
                let mut colon = None;
                let mut i = after;
                while i < self.rxlen {
                    if self.rxbuf[i] == b':' {
                        colon = Some(i);
                        break;
                    }
                    i += 1;
                }
                let Some(colon) = colon else {
                    if self.rxlen - pos > 16 {
                        let drop = after;
                        self.rxbuf.copy_within(drop..self.rxlen, 0);
                        self.rxlen -= drop;
                        self.tcp_connected = false;
                        self.async_error = true;
                        continue;
                    }
                    self.rxbuf.copy_within(pos..self.rxlen, 0);
                    self.rxlen -= pos;
                    break;
                };

                let mut len = 0usize;
                let mut valid = true;
                let mut saw_digit = false;
                for &b in &self.rxbuf[after..colon] {
                    if b.is_ascii_digit() {
                        saw_digit = true;
                        len = len.saturating_mul(10).saturating_add((b - b'0') as usize);
                    } else if b != b',' {
                        valid = false;
                        break;
                    }
                }
                if !valid || !saw_digit || len > MAX_IPD_LEN {
                    let drop = colon + 1;
                    self.rxbuf.copy_within(drop..self.rxlen, 0);
                    self.rxlen -= drop;
                    self.tcp_connected = false;
                    self.async_error = true;
                    continue;
                }

                let consumed = colon + 1;
                self.rxbuf.copy_within(consumed..self.rxlen, 0);
                self.rxlen -= consumed;
                self.ipd_remaining = len;
                if len == 0 {
                    packets = packets.wrapping_add(1);
                    self.ctrl_len = 0;
                }
                continue;
            }

            /* No complete marker: preserve a possible split "+IPD," suffix. */
            let mut keep = 0usize;
            let max_keep = core::cmp::min(IPD_MARKER.len() - 1, self.rxlen);
            for k in 1..=max_keep {
                if self.rxbuf[self.rxlen - k..self.rxlen] == IPD_MARKER[..k] {
                    keep = k;
                }
            }
            let process_end = self.rxlen - keep;
            if process_end > 0 {
                let mut ctrl_line = self.ctrl_line;
                let mut ctrl_len = self.ctrl_len;
                let mut closed = false;
                let mut error = false;
                feed_control_bytes(
                    &self.rxbuf[..process_end],
                    &mut ctrl_line,
                    &mut ctrl_len,
                    &mut closed,
                    &mut error,
                );
                self.ctrl_line = ctrl_line;
                self.ctrl_len = ctrl_len;
                if closed {
                    self.tcp_connected = false;
                }
                if error {
                    self.tcp_connected = false;
                    self.async_error = true;
                }
                if keep > 0 {
                    self.rxbuf.copy_within(process_end..self.rxlen, 0);
                }
                self.rxlen = keep;
            }
            break;
        }
        packets
    }
}
