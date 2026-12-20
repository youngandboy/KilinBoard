//! Persistent configuration storage with CRC validation, dual-slot atomic
//! updates and recursive priority-inheriting mutex protection.
//!
//! Slot A starts at `STORAGE_BASE`; slot B uses the next 2 KB flash page. Save
//! always writes the slot that is not currently active, verifies the readback
//! and only then updates RAM, so a power loss cannot destroy the last good
//! configuration. Slot `seq` is wrapping and the newer valid CRC wins on boot;
//! legacy single-slot images at slot A decode with seq 0.
//!
//! SAFETY: `CONFIG` is accessed only while `STORAGE_LOCK` is held (or during
//! single-threaded boot init). Flash raw accesses target the two fixed config
//! pages; status bits are polled before/after program/erase.

use core::cell::UnsafeCell;

use kylin_rtos::Mutex;

use crate::config_store::{self, Config, Slot};
use crate::hw::*;

const SLOT_A_BASE: u32 = STORAGE_BASE;
const SLOT_B_BASE: u32 = STORAGE_BASE + config_store::CONFIG_SLOT_SIZE as u32;

struct ConfigCell(UnsafeCell<Config>);
unsafe impl Sync for ConfigCell {}
static CONFIG: ConfigCell = ConfigCell(UnsafeCell::new(Config::defaults()));
static STORAGE_LOCK: Mutex<()> = Mutex::new(());

fn slot_base(slot: Slot) -> u32 {
    match slot {
        Slot::A => SLOT_A_BASE,
        Slot::B => SLOT_B_BASE,
    }
}

pub fn as_str(buf: &[u8]) -> &str {
    let mut n = 0usize;
    while n < buf.len() && buf[n] != 0 {
        n += 1;
    }
    core::str::from_utf8(&buf[..n]).unwrap_or("")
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

fn read_slot(slot: Slot) -> Option<Config> {
    let base = slot_base(slot);
    // SAFETY: both slots are fixed readable flash pages and `decode` validates
    // magic, version, bounds and CRC before returning a copy.
    let bytes =
        unsafe { core::slice::from_raw_parts(base as *const u8, config_store::CONFIG_SIZE) };
    config_store::decode(bytes)
}

fn scan_flash() -> config_store::SlotScan {
    config_store::scan(read_slot(Slot::A), read_slot(Slot::B))
}

fn verify_slot(slot: Slot, expected: &Config) -> bool {
    match read_slot(slot) {
        Some(raw) => config_store::equal(&raw, expected),
        None => false,
    }
}

pub fn init() {
    let _guard = STORAGE_LOCK.lock();
    let loaded = scan_flash().config.unwrap_or_else(Config::defaults);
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
    cfg.magic = config_store::MAGIC;
    cfg.version = config_store::VERSION;
}

pub fn save() -> bool {
    let _guard = STORAGE_LOCK.lock();
    let cfg = get();
    let (target, updated) = config_store::prepare_save(cfg, scan_flash());
    let bytes = config_store::encode(&updated);
    let base = slot_base(target);
    let ok = unsafe { flash_erase_page(base) && flash_program(base, &bytes) }
        && verify_slot(target, &updated);
    if ok {
        unsafe {
            *CONFIG.0.get() = updated;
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
