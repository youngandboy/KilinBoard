//! Flash pager, OTA metadata, app validation/copy/jump and download apply.
//!
//! SAFETY: all raw flash/vector-table accesses run in the single-threaded
//! bootloader; callers must not hold stale references to the pager state.

use core::cell::UnsafeCell;
use core::ptr::{read_unaligned, read_volatile, write_volatile};

use crate::board::{clear_bits, print_hex32, puts, rd, set_bits, wr};
use crate::policy;

const FLASH_KEYR: u32 = 0x4002_2004;
const FLASH_SR: u32 = 0x4002_200C;
const FLASH_CR: u32 = 0x4002_2010;
const FLASH_AR: u32 = 0x4002_2014;

const META_BASE: u32 = 0x0800_3800;
const APP_BASE: u32 = 0x0800_4000;
pub(crate) const APP_SIZE: u32 = 232 * 1024;
pub(crate) const DOWNLOAD_BASE: u32 = 0x0803_E000;
pub(crate) const DOWNLOAD_SIZE: u32 = 232 * 1024;
const PAGE_SIZE: usize = 2048;
const META_MAGIC: u32 = 0x4B59_4D45;
const OTA_HEADER_MAGIC: &[u8; 8] = b"KYOTA1\0\0";

/* ---------- Flash ---------- */
unsafe fn flash_wait() {
    while (rd(FLASH_SR) & 1) != 0 {}
}

unsafe fn flash_clear() {
    wr(FLASH_SR, 0x34);
}

unsafe fn flash_unlock() {
    wr(FLASH_KEYR, 0x4567_0123);
    wr(FLASH_KEYR, 0xCDEF_89AB);
}

unsafe fn flash_lock() {
    set_bits(FLASH_CR, 1 << 7);
}

unsafe fn flash_erase_page(addr: u32) -> bool {
    flash_unlock();
    flash_wait();
    flash_clear();
    set_bits(FLASH_CR, 1 << 1);
    wr(FLASH_AR, addr);
    set_bits(FLASH_CR, 1 << 6);
    flash_wait();
    clear_bits(FLASH_CR, 1 << 1);
    let ok = (rd(FLASH_SR) & 0x14) == 0;
    flash_clear();
    flash_lock();
    ok
}

unsafe fn flash_program_bytes(addr: u32, bytes: &[u8]) -> bool {
    flash_unlock();
    flash_wait();
    flash_clear();
    set_bits(FLASH_CR, 1 << 0);
    let mut i = 0usize;
    while i < bytes.len() {
        let lo = bytes[i] as u16;
        let hi = if i + 1 < bytes.len() {
            bytes[i + 1] as u16
        } else {
            0xFF
        };
        write_volatile((addr + i as u32) as *mut u16, lo | (hi << 8));
        flash_wait();
        flash_clear();
        i += 2;
    }
    clear_bits(FLASH_CR, 1 << 0);
    let ok = (rd(FLASH_SR) & 0x14) == 0;
    flash_clear();
    flash_lock();
    ok
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Meta {
    pub(crate) magic: u32,
    pub(crate) state: u32,
    pub(crate) image_size: u32,
    pub(crate) image_crc: u32,
    pub(crate) version: u32,
    pub(crate) reserved: [u32; 3],
}

impl Meta {
    const fn empty() -> Self {
        Meta {
            magic: META_MAGIC,
            state: 0,
            image_size: 0,
            image_crc: 0,
            version: 0,
            reserved: [0; 3],
        }
    }
}

pub(crate) unsafe fn meta_read() -> Meta {
    let mut m = read_unaligned(META_BASE as *const Meta);
    if m.magic != META_MAGIC {
        m = Meta::empty();
    }
    m
}

pub(crate) unsafe fn meta_write(m: &Meta) -> bool {
    let bytes =
        core::slice::from_raw_parts(m as *const Meta as *const u8, core::mem::size_of::<Meta>());
    flash_erase_page(META_BASE) && flash_program_bytes(META_BASE, bytes)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

pub(crate) struct BootState {
    pub(crate) page_buf: [u8; PAGE_SIZE],
    pub(crate) page_addr: u32,
    pub(crate) page_used: usize,
    pub(crate) page_valid: bool,
    pub(crate) download_total: u32,
}

struct BootStateCell(UnsafeCell<BootState>);
// SAFETY: bootloader is single-threaded and no interrupt accesses BootState.
unsafe impl Sync for BootStateCell {}

static BOOT_STATE: BootStateCell = BootStateCell(UnsafeCell::new(BootState {
    page_buf: [0xFF; PAGE_SIZE],
    page_addr: 0,
    page_used: 0,
    page_valid: false,
    download_total: 0,
}));

/// SAFETY: bootloader runs single-threaded before jumping to the app; callers
/// must not hold another reference across a call that also uses `BOOT_STATE`.
pub(crate) unsafe fn state() -> &'static mut BootState {
    &mut *BOOT_STATE.0.get()
}

pub(crate) unsafe fn page_flush() -> bool {
    let st = state();
    if !st.page_valid {
        return true;
    }
    let ok = flash_erase_page(st.page_addr) && flash_program_bytes(st.page_addr, &st.page_buf);
    let st = state();
    st.page_valid = false;
    st.page_used = 0;
    ok
}

pub(crate) unsafe fn flash_write_range(base: u32, offset: u32, data: &[u8]) -> bool {
    if base != DOWNLOAD_BASE || offset as usize + data.len() > DOWNLOAD_SIZE as usize {
        return false;
    }
    let mut index = 0usize;
    while index < data.len() {
        let absolute = base + offset + index as u32;
        let current_page = absolute & !((PAGE_SIZE as u32) - 1);
        let in_page = (absolute - current_page) as usize;
        if !state().page_valid || state().page_addr != current_page {
            if !page_flush() {
                return false;
            }
            let st = state();
            st.page_addr = current_page;
            st.page_used = in_page;
            st.page_valid = true;
            for b in st.page_buf.iter_mut() {
                *b = 0xFF;
            }
        }
        let used = state().page_used;
        let mut n = 0usize;
        {
            let st = state();
            while index + n < data.len() && used + n < PAGE_SIZE {
                st.page_buf[used + n] = data[index + n];
                n += 1;
            }
            st.page_used = used + n;
        }
        index += n;
        if state().page_used >= PAGE_SIZE && !page_flush() {
            return false;
        }
    }
    true
}

unsafe fn copy_download_to_app(image_size: u32) -> bool {
    if image_size > APP_SIZE || !page_flush() {
        return false;
    }
    let mut offset = 0u32;
    while offset < image_size {
        let mut page = [0xFFu8; PAGE_SIZE];
        let remaining = (image_size - offset) as usize;
        let n = remaining.min(PAGE_SIZE);
        for i in 0..n {
            page[i] = read_volatile((DOWNLOAD_BASE + 32 + offset + i as u32) as *const u8);
        }
        if !flash_erase_page(APP_BASE + offset) || !flash_program_bytes(APP_BASE + offset, &page) {
            return false;
        }
        offset += PAGE_SIZE as u32;
    }
    true
}

pub(crate) unsafe fn app_valid() -> Option<(u32, u32)> {
    let sp = read_volatile(APP_BASE as *const u32);
    let pc = read_volatile((APP_BASE + 4) as *const u32);
    if !(0x2000_0000..=0x2001_0000).contains(&sp) {
        return None;
    }
    if !(APP_BASE..APP_BASE + APP_SIZE).contains(&pc) {
        return None;
    }
    Some((sp, pc))
}

pub(crate) unsafe fn jump_app(sp: u32, pc: u32) -> ! {
    cortex_m::interrupt::disable();
    let syst_csr = 0xE000_E010u32;
    wr(syst_csr, 0);
    wr(0xE000_ED08, APP_BASE);
    core::arch::asm!(
        "msr msp, {sp}",
        "bx {pc}",
        sp = in(reg) sp,
        pc = in(reg) pc,
        options(noreturn)
    );
}

pub(crate) unsafe fn validate_download(file_size: u32) -> Option<(u32, u32, u32)> {
    if file_size < 32 {
        return None;
    }
    let magic = DOWNLOAD_BASE as *const u8;
    for i in 0..8 {
        if read_volatile(magic.add(i)) != OTA_HEADER_MAGIC[i] {
            return None;
        }
    }
    let version = read_volatile((DOWNLOAD_BASE + 8) as *const u32);
    let image_size = read_volatile((DOWNLOAD_BASE + 12) as *const u32);
    let image_crc = read_volatile((DOWNLOAD_BASE + 16) as *const u32);
    let header_crc = read_volatile((DOWNLOAD_BASE + 20) as *const u32);
    if image_size == 0 || image_size > APP_SIZE || file_size < 32 + image_size {
        return None;
    }
    let header = core::slice::from_raw_parts(DOWNLOAD_BASE as *const u8, 20);
    if crc32(header) != header_crc {
        return None;
    }
    let payload =
        core::slice::from_raw_parts((DOWNLOAD_BASE + 32) as *const u8, image_size as usize);
    if crc32(payload) != image_crc {
        return None;
    }
    Some((image_size, image_crc, version))
}

pub(crate) unsafe fn apply_download(image_size: u32, image_crc: u32, version: u32) -> bool {
    let mut meta = meta_read();
    meta.magic = META_MAGIC;
    meta.state = policy::STATE_COPYING;
    meta.image_size = image_size;
    meta.image_crc = image_crc;
    meta.version = version;
    meta.reserved = [0; 3];
    if !meta_write(&meta) {
        return false;
    }
    puts("[boot] copying to app...\r\n");
    if !copy_download_to_app(image_size) {
        return false;
    }
    let app = core::slice::from_raw_parts(APP_BASE as *const u8, image_size as usize);
    if crc32(app) != image_crc {
        return false;
    }
    /* Count the first fresh boot; the app must confirm to clear this state. */
    meta.state = policy::STATE_PENDING_CONFIRM;
    meta.reserved = [1, 0, 0];
    if !meta_write(&meta) {
        return false;
    }
    puts("[boot] update OK, version=");
    print_hex32(version);
    puts("\r\n");
    true
}
