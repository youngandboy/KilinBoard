use core::fmt::Write;

use heapless::String;
use stm32f1xx_hal::{
    pac::USART2,
    serial::{Rx, Tx},
};

use crate::hw;
use crate::time;
use crate::watchdog;

pub struct Esp {
    tx: Tx<USART2>,
    rx: Rx<USART2>,
    tcp_connected: bool,
    rxbuf: [u8; 512],
    rxlen: usize,
}

impl Esp {
    pub fn new(tx: Tx<USART2>, rx: Rx<USART2>) -> Self {
        Esp {
            tx,
            rx,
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
        match self.rx.read() {
            Ok(b) => Some(b),
            Err(nb::Error::WouldBlock) => None,
            Err(_) => None,
        }
    }

    fn drain(&mut self) {
        while self.read_byte().is_some() {}
    }

    fn wait_result(&mut self, timeout_ms: u32, ok: &[u8], connected: bool) -> bool {
        let mut resp = String::<256>::new();
        let start = time::now_ms();
        while time::elapsed_ms(start) < timeout_ms {
            watchdog::feed();
            if let Some(b) = self.read_byte() {
                let _ = resp.push(b as char);
                if resp.find("ERROR").is_some() || resp.find("FAIL").is_some() {
                    return false;
                }
                if resp.find("CLOSED").is_some() {
                    self.tcp_connected = false;
                }
                if resp.find("ALREADY CONNECTED").is_some() ||
                   resp.find("CONNECT").is_some() {
                    if connected {
                        self.tcp_connected = true;
                        return true;
                    }
                }
                if let Ok(s) = core::str::from_utf8(resp.as_bytes()) {
                    if let Ok(marker) = core::str::from_utf8(ok) {
                        if s.contains(marker) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    pub fn command(&mut self, cmd: &str, timeout_ms: u32) -> bool {
        self.drain();
        self.send_bytes(cmd.as_bytes());
        self.send_bytes(b"\r\n");
        self.wait_result(timeout_ms, b"OK", false)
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
        let mut cmd = String::<96>::new();
        let _ = write!(cmd, "AT+CIPSTART=\"TCP\",\"{}\",{}", host, port);
        self.drain();
        self.send_bytes(cmd.as_bytes());
        self.send_bytes(b"\r\n");
        if self.wait_result(10000, b"OK", true) {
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
        if !self.wait_result(2000, b">", false) {
            self.tcp_connected = false;
            return false;
        }
        self.send_bytes(payload.as_bytes());
        let ok = self.wait_result(3000, b"SEND OK", false);
        if !ok {
            self.tcp_connected = false;
        }
        ok
    }

    fn consume_ipd(&mut self, out: &mut String<192>) -> bool {
        let mut start = None;
        for i in 0..self.rxlen.saturating_sub(5) {
            if &self.rxbuf[i..i + 5] == b"+IPD," {
                start = Some(i);
                break;
            }
        }
        let Some(start) = start else { return false; };
        let mut colon = None;
        for i in (start + 5)..self.rxlen {
            if self.rxbuf[i] == b':' {
                colon = Some(i);
                break;
            }
        }
        let Some(colon) = colon else { return false; };
        let mut len = 0usize;
        for &b in &self.rxbuf[start + 5..colon] {
            if b.is_ascii_digit() {
                len = len * 10 + (b - b'0') as usize;
            }
        }
        let data_start = colon + 1;
        if self.rxlen < data_start + len {
            return false;
        }
        out.clear();
        for &b in &self.rxbuf[data_start..data_start + len] {
            let _ = out.push(b as char);
        }
        let remain = self.rxlen - (data_start + len);
        if remain > 0 {
            self.rxbuf.copy_within(data_start + len..self.rxlen, 0);
        }
        self.rxlen = remain;
        true
    }

    pub fn poll_payload(&mut self, out: &mut String<192>) -> bool {
        while let Some(b) = self.read_byte() {
            if self.rxlen < self.rxbuf.len() {
                self.rxbuf[self.rxlen] = b;
                self.rxlen += 1;
            } else {
                self.rxlen = 0;
            }
            if b == b'\n' {
                let line = &self.rxbuf[..self.rxlen];
                if line.windows(6).any(|w| w == b"CLOSED") {
                    self.tcp_connected = false;
                }
            }
        }
        self.consume_ipd(out)
    }
}
