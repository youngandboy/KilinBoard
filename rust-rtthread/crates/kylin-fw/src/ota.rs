use crate::hw::*;

pub const OTA_META_BASE: u32 = 0x0800_3800;
const OTA_META_MAGIC: u32 = 0x4B59_4D45;

/* Keep these values in sync with kylin-boot/src/policy.rs. */
pub const STATE_IDLE: u32 = 0;
pub const STATE_UPDATE_REQUEST: u32 = 1;
pub const STATE_PENDING_CONFIRM: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OtaMeta {
    pub magic: u32,
    pub state: u32,
    pub image_size: u32,
    pub image_crc32: u32,
    pub version: u32,
    pub reserved: [u32; 3],
}

impl OtaMeta {
    pub const fn empty() -> Self {
        OtaMeta {
            magic: OTA_META_MAGIC,
            state: STATE_IDLE,
            image_size: 0,
            image_crc32: 0,
            version: 0,
            reserved: [0; 3],
        }
    }
}

pub fn status() -> OtaMeta {
    let mut m = unsafe { core::ptr::read_unaligned(OTA_META_BASE as *const OtaMeta) };
    if m.magic != OTA_META_MAGIC {
        m = OtaMeta::empty();
    }
    m
}

unsafe fn flash_wait() {
    while (rd(FLASH_SR) & 1) != 0 {}
}

unsafe fn erase_page(addr: u32) -> bool {
    wr(FLASH_KEYR, 0x4567_0123);
    wr(FLASH_KEYR, 0xCDEF_89AB);
    flash_wait();
    wr(FLASH_SR, 0x34);
    set_bits(FLASH_CR, 1 << 1);
    wr(FLASH_AR, addr);
    set_bits(FLASH_CR, 1 << 6);
    flash_wait();
    clear_bits(FLASH_CR, 1 << 1);
    let ok = (rd(FLASH_SR) & 0x14) == 0;
    wr(FLASH_SR, 0x34);
    set_bits(FLASH_CR, 1 << 7);
    ok
}

unsafe fn program(addr: u32, bytes: &[u8]) -> bool {
    wr(FLASH_KEYR, 0x4567_0123);
    wr(FLASH_KEYR, 0xCDEF_89AB);
    flash_wait();
    wr(FLASH_SR, 0x34);
    set_bits(FLASH_CR, 1 << 0);
    let mut i = 0usize;
    while i < bytes.len() {
        let lo = bytes[i] as u16;
        let hi = if i + 1 < bytes.len() {
            bytes[i + 1] as u16
        } else {
            0xFF
        };
        core::ptr::write_volatile((addr + i as u32) as *mut u16, lo | (hi << 8));
        flash_wait();
        wr(FLASH_SR, 0x34);
        i += 2;
    }
    clear_bits(FLASH_CR, 1 << 0);
    let ok = (rd(FLASH_SR) & 0x14) == 0;
    wr(FLASH_SR, 0x34);
    set_bits(FLASH_CR, 1 << 7);
    ok
}

fn write_meta(m: &OtaMeta) -> bool {
    let bytes = unsafe {
        core::slice::from_raw_parts(
            m as *const OtaMeta as *const u8,
            core::mem::size_of::<OtaMeta>(),
        )
    };
    unsafe { erase_page(OTA_META_BASE) && program(OTA_META_BASE, bytes) }
}

pub fn request_update() -> bool {
    /* Preserve the current image metadata so a rejected/cancelled update
    still reports the last applied version. */
    let mut m = status();
    m.magic = OTA_META_MAGIC;
    m.state = STATE_UPDATE_REQUEST;
    m.reserved = [0; 3];
    write_meta(&m)
}

/// Clear the bootloader's pending-confirmation state after a healthy start.
pub fn confirm_boot() -> bool {
    let mut m = status();
    if m.state != STATE_PENDING_CONFIRM {
        return true;
    }
    m.magic = OTA_META_MAGIC;
    m.state = STATE_IDLE;
    m.reserved = [0; 3];
    write_meta(&m)
}
