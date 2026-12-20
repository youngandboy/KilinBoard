use core::fmt::Write;

use heapless::String;
use stm32f1xx_hal::{pac::USART2, serial::Tx};

use crate::hw;
use crate::time;
use crate::uart;

pub struct Esp {
    tx: Tx<USART2>,
    tcp_connected: bool,
    rxbuf: [u8; 512],
    rxlen: usize,
}

impl Esp {
    pub fn new(tx: Tx<USART2>) -> Self {
        Esp {
            tx,
            tcp_connected: false,
            rxbuf: [0; 512],
            rxlen: 0,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.tcp_connected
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

    fn drain(&mut self) {
        while let Some(b) = self.read_byte() {
            self.push_rx(b);
        }
    }

    fn wait_result(&mut self, timeout_ms: u32, ok: &[u8]) -> bool {
        let mut resp = String::<256>::new();
        let start = time::now_ms();
        while time::elapsed_ms(start) < timeout_ms {
            if let Some(b) = self.read_byte() {
                self.push_rx(b);
                let _ = resp.push(b as char);
                if resp.find("ERROR").is_some() || resp.find("FAIL").is_some() {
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
        self.drain();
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
        self.drain();
        self.tcp_connected = false;
    }

    pub fn command(&mut self, cmd: &str, timeout_ms: u32) -> bool {
        self.drain();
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
            self.drain();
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
        self.drain();
        let mut cmd = String::<96>::new();
        let _ = write!(cmd, "AT+CIPSTART=\"TCP\",\"{}\",{}", host, port);
        self.drain();
        self.send_bytes(cmd.as_bytes());
        self.send_bytes(b"\r\n");
        if self.wait_result(10000, b"OK") {
            self.tcp_connected = true;
            self.drain();
            true
        } else {
            self.tcp_connected = false;
            false
        }
    }

    pub fn send_line(&mut self, payload: &str) -> bool {
        if !self.tcp_connected {
            return false;
        }
        let mut cmd = String::<32>::new();
        let _ = write!(cmd, "AT+CIPSEND={}", payload.len());
        self.drain();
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

    fn consume_ipd(&mut self, out: &mut String<192>) -> bool {
        let marker = b"+IPD,";
        let mut start = None;
        if self.rxlen >= marker.len() {
            for i in 0..=self.rxlen - marker.len() {
                if &self.rxbuf[i..i + marker.len()] == marker {
                    start = Some(i);
                    break;
                }
            }
        }
        let Some(start) = start else {
            /* Keep only a suffix that could be the start of a split marker. */
            let mut keep = 0usize;
            let max_keep = (marker.len() - 1).min(self.rxlen);
            for k in 1..=max_keep {
                if self.rxbuf[self.rxlen - k..self.rxlen] == marker[..k] {
                    keep = k;
                }
            }
            if keep > 0 {
                self.rxbuf.copy_within(self.rxlen - keep..self.rxlen, 0);
            }
            self.rxlen = keep;
            return false;
        };
        if start > 0 {
            self.rxbuf.copy_within(start..self.rxlen, 0);
            self.rxlen -= start;
        }
        let mut colon = None;
        for i in marker.len()..self.rxlen {
            if self.rxbuf[i] == b':' {
                colon = Some(i);
                break;
            }
        }
        let Some(colon) = colon else {
            return false;
        };
        let mut len = 0usize;
        for &b in &self.rxbuf[marker.len()..colon] {
            if b.is_ascii_digit() {
                len = len * 10 + (b - b'0') as usize;
            }
        }
        let data_start = colon + 1;
        if self.rxlen < data_start.saturating_add(len) {
            return false;
        }
        let data_end = data_start + len;
        out.clear();
        for &b in &self.rxbuf[data_start..data_end] {
            let _ = out.push(b as char);
        }
        let remain = self.rxlen - data_end;
        if remain > 0 {
            self.rxbuf.copy_within(data_end..self.rxlen, 0);
        }
        self.rxlen = remain;
        true
    }

    pub fn poll_payload(&mut self, out: &mut String<192>) -> bool {
        while let Some(b) = self.read_byte() {
            self.push_rx(b);
        }
        self.consume_ipd(out)
    }
}
