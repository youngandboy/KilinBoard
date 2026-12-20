//! Pure fixed-size configuration image and dual-slot selection logic.
//!
//! The on-flash layout keeps the original crate-compatible `Config` layout.
//! `seq` reuses the old reserved 16-bit field (legacy images decode as seq 0)
//! so existing flashed configurations remain readable.

use core::mem::size_of;

pub const MAGIC: u32 = 0x4B59_4C46; // "KYLF"
pub const VERSION: u32 = 1;
pub const CONFIG_SIZE: usize = size_of::<Config>();
pub const CONFIG_SLOT_SIZE: usize = 2048;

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
    pub seq: u16,
    pub crc: u32,
}

const _: () = assert!(CONFIG_SIZE == 184);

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
            seq: 0,
            crc: 0,
        }
    }
}

fn raw_bytes(cfg: &Config) -> &[u8] {
    // SAFETY: `Config` is `repr(C)` with plain integer/byte-array fields, and
    // the slice covers exactly one initialized `Config` value.
    unsafe { core::slice::from_raw_parts(cfg as *const Config as *const u8, CONFIG_SIZE) }
}

pub fn crc32(bytes: &[u8]) -> u32 {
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

pub fn cfg_crc(cfg: &Config) -> u32 {
    crc32(&raw_bytes(cfg)[..CONFIG_SIZE - 4])
}

pub fn valid(cfg: &Config) -> bool {
    cfg.magic == MAGIC
        && cfg.version == VERSION
        && cfg.port != 0
        && cfg.upload_period != 0
        && cfg.crc == cfg_crc(cfg)
}

pub fn encode(cfg: &Config) -> [u8; CONFIG_SIZE] {
    let mut out = [0u8; CONFIG_SIZE];
    out.copy_from_slice(raw_bytes(cfg));
    out
}

pub fn decode(raw: &[u8]) -> Option<Config> {
    if raw.len() < CONFIG_SIZE {
        return None;
    }
    // SAFETY: checked that at least `CONFIG_SIZE` bytes are available; the
    // unaligned read produces an owned copy of the plain-data struct.
    let cfg = unsafe { core::ptr::read_unaligned(raw.as_ptr() as *const Config) };
    if valid(&cfg) {
        Some(cfg)
    } else {
        None
    }
}

pub fn equal(a: &Config, b: &Config) -> bool {
    raw_bytes(a) == raw_bytes(b)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub const fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }
}

#[derive(Clone, Copy)]
pub struct SlotScan {
    pub active: Option<Slot>,
    pub config: Option<Config>,
}

fn seq_newer(a: u16, b: u16) -> bool {
    a != b && a.wrapping_sub(b) < 0x8000
}

pub fn scan(a: Option<Config>, b: Option<Config>) -> SlotScan {
    match (a, b) {
        (Some(ca), Some(cb)) => {
            if seq_newer(cb.seq, ca.seq) {
                SlotScan {
                    active: Some(Slot::B),
                    config: Some(cb),
                }
            } else {
                SlotScan {
                    active: Some(Slot::A),
                    config: Some(ca),
                }
            }
        }
        (Some(ca), None) => SlotScan {
            active: Some(Slot::A),
            config: Some(ca),
        },
        (None, Some(cb)) => SlotScan {
            active: Some(Slot::B),
            config: Some(cb),
        },
        (None, None) => SlotScan {
            active: None,
            config: None,
        },
    }
}

pub fn prepare_save(mut cfg: Config, scan: SlotScan) -> (Slot, Config) {
    let (target, next_seq) = match (scan.active, scan.config) {
        (Some(active), Some(current)) => (active.other(), current.seq.wrapping_add(1)),
        _ => (Slot::A, 1),
    };
    cfg.magic = MAGIC;
    cfg.version = VERSION;
    cfg.seq = next_seq;
    cfg.crc = cfg_crc(&cfg);
    (target, cfg)
}
