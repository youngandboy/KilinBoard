//! Persistent configuration storage with CRC validation and mutex protection.
//!
//! SAFETY: `CONFIG` is accessed only while `STORAGE_LOCK` is held (or during
//! single-threaded boot init). Flash raw accesses target the fixed config page
//! at `STORAGE_BASE`; status bits are polled before/after program/erase.

use core::cell::UnsafeCell;
use core::mem::size_of;
use core::slice;

use kylin_rtos::Mutex;

use crate::hw::*;

const MAGIC: u32 = 0x4B59_4C46; // "KYLF"
const VERSION: u32 = 1;
const CFG_SIZE: usize = size_of::<Config>();

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Config {
    pub magic: u32,
    pub version: u32,
    pub ssid: [u8; 32],
    pub pwd: [u8; 64],
    pub host: [u8; 64],
    pub port: u16,
    pub upload_period: u16,
    pub off_x: i16,
    pub off_y: i16,
    pub off_z: i16,
    pub reserved: u16,
    pub crc: u32,
}

struct ConfigCell(UnsafeCell<Config>);
unsafe impl Sync for ConfigCell {}
static CONFIG: ConfigCell = ConfigCell(UnsafeCell::new(Config::defaults()));
static STORAGE_LOCK: Mutex<()> = Mutex::new(());

impl Config {
    pub const fn defaults() -> Self {
        let mut ssid = [0u8; 32];
        let mut pwd = [0u8; 64];
        let mut host = [0u8; 64];
        ssid[0] = 0;
        pwd[0] = 0;
        let default_host = b"192.168.1.100";
        let mut i = 0;
        while i < default_host.len() {
            host[i] = default_host[i];
            i += 1;
        }
        Config {
            magic: MAGIC,
            version: VERSION,
            ssid,
            pwd,
            host,
            port: 8080,
            upload_period: 5,
            off_x: 0,
            off_y: 0,
            off_z: 0,
            reserved: 0,
            crc: 0,
        }
    }
}

pub fn as_str(buf: &[u8]) -> &str {
    let mut n = 0usize;
    while n < buf.len() && buf[n] != 0 {
        n += 1;
    }
    core::str::from_utf8(&buf[..n]).unwrap_or("")
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn cfg_crc(cfg: &Config) -> u32 {
    let bytes = unsafe { slice::from_raw_parts(cfg as *const Config as *const u8, CFG_SIZE - 4) };
    crc32(bytes)
}

unsafe fn flash_wait() {
    while (rd(FLASH_SR) & 1) != 0 {}
}

unsafe fn flash_unlock() {
    wr(FLASH_KEYR, 0x4567_0123);
    wr(FLASH_KEYR, 0xCDEF_89AB);
}

unsafe fn flash_lock() {
    set_bits(FLASH_CR, 1 << 7);
}

unsafe fn flash_clear_status() {
    wr(FLASH_SR, 0x34);
}

unsafe fn flash_erase_page(addr: u32) -> bool {
    flash_unlock();
    flash_wait();
    flash_clear_status();
    set_bits(FLASH_CR, 1 << 1);
    wr(FLASH_AR, addr);
    set_bits(FLASH_CR, 1 << 6);
    flash_wait();
    clear_bits(FLASH_CR, 1 << 1);
    let ok = (rd(FLASH_SR) & 0x14) == 0;
    flash_clear_status();
    flash_lock();
    ok
}

unsafe fn flash_program(addr: u32, data: &[u8]) -> bool {
    flash_unlock();
    flash_wait();
    flash_clear_status();
    set_bits(FLASH_CR, 1 << 0);
    let mut i = 0usize;
    while i < data.len() {
        let lo = data[i] as u16;
        let hi = if i + 1 < data.len() {
            data[i + 1] as u16
        } else {
            0xFF
        };
        let half = lo | (hi << 8);
        core::ptr::write_volatile((addr + i as u32) as *mut u16, half);
        flash_wait();
        flash_clear_status();
        i += 2;
    }
    clear_bits(FLASH_CR, 1 << 0);
    let ok = (rd(FLASH_SR) & 0x14) == 0;
    flash_clear_status();
    flash_lock();
    ok
}

fn load_from_flash() -> Option<Config> {
    let raw = unsafe { core::ptr::read_unaligned(STORAGE_BASE as *const Config) };
    if raw.magic != MAGIC || raw.version != VERSION || raw.port == 0 || raw.upload_period == 0 {
        return None;
    }
    if raw.crc != cfg_crc(&raw) {
        return None;
    }
    Some(raw)
}

pub fn init() {
    let _guard = STORAGE_LOCK.lock();
    let loaded = load_from_flash().unwrap_or_else(Config::defaults);
    unsafe {
        *CONFIG.0.get() = loaded;
    }
}

pub fn get() -> Config {
    let _guard = STORAGE_LOCK.lock();
    unsafe { *CONFIG.0.get() }
}

pub fn offsets() -> (i16, i16, i16) {
    let c = get();
    (c.off_x, c.off_y, c.off_z)
}

fn update<F: FnOnce(&mut Config)>(f: F) {
    let cfg = unsafe { &mut *CONFIG.0.get() };
    f(cfg);
    cfg.magic = MAGIC;
    cfg.version = VERSION;
}

pub fn save() -> bool {
    let _guard = STORAGE_LOCK.lock();
    let mut cfg = get();
    cfg.magic = MAGIC;
    cfg.version = VERSION;
    cfg.crc = cfg_crc(&cfg);
    let bytes = unsafe { slice::from_raw_parts(&cfg as *const Config as *const u8, CFG_SIZE) };
    let ok = unsafe { flash_erase_page(STORAGE_BASE) && flash_program(STORAGE_BASE, bytes) };
    if ok {
        unsafe {
            *CONFIG.0.get() = cfg;
        }
    }
    ok
}

pub fn reset() -> bool {
    let _guard = STORAGE_LOCK.lock();
    let d = Config::defaults();
    unsafe {
        *CONFIG.0.get() = d;
    }
    save()
}

fn set_fixed(dst: &mut [u8], value: &str) {
    for b in dst.iter_mut() {
        *b = 0;
    }
    let bytes = value.as_bytes();
    let n = core::cmp::min(bytes.len(), dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&bytes[..n]);
}

pub fn set(key: &str, value: &str) -> bool {
    let _guard = STORAGE_LOCK.lock();
    let mut ok = true;
    update(|c| match key {
        "wifi_ssid" => set_fixed(&mut c.ssid, value),
        "wifi_pwd" => set_fixed(&mut c.pwd, value),
        "srv_host" => set_fixed(&mut c.host, value),
        "srv_port" => {
            if let Ok(v) = value.parse::<u16>() {
                if v > 0 {
                    c.port = v;
                } else {
                    ok = false;
                }
            } else {
                ok = false;
            }
        }
        "upload_period" => {
            if let Ok(v) = value.parse::<u16>() {
                if v > 0 && v <= 3600 {
                    c.upload_period = v;
                } else {
                    ok = false;
                }
            } else {
                ok = false;
            }
        }
        _ => ok = false,
    });
    ok
}

pub fn set_offsets(x: i16, y: i16, z: i16) {
    let _guard = STORAGE_LOCK.lock();
    update(|c| {
        c.off_x = x;
        c.off_y = y;
        c.off_z = z;
    });
}
