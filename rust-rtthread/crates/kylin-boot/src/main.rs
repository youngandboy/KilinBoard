#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use core::ptr::{read_unaligned, read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

use cortex_m_rt::{entry, exception};
use panic_halt as _;

const RCC_BASE: u32 = 0x4002_1000;
const RCC_CR: u32 = RCC_BASE + 0x00;
const RCC_CFGR: u32 = RCC_BASE + 0x04;
const RCC_APB2ENR: u32 = RCC_BASE + 0x18;
const FLASH_ACR: u32 = 0x4002_2000;

const GPIOA_BASE: u32 = 0x4001_0800;
const GPIOB_BASE: u32 = 0x4001_0C00;
const GPIOC_BASE: u32 = 0x4001_1000;
const USART1_BASE: u32 = 0x4001_3800;
const USART1_SR: u32 = USART1_BASE + 0x00;
const USART1_DR: u32 = USART1_BASE + 0x04;
const USART1_BRR: u32 = USART1_BASE + 0x08;
const USART1_CR1: u32 = USART1_BASE + 0x0C;

const FLASH_KEYR: u32 = 0x4002_2004;
const FLASH_SR: u32 = 0x4002_200C;
const FLASH_CR: u32 = 0x4002_2010;
const FLASH_AR: u32 = 0x4002_2014;

const META_BASE: u32 = 0x0800_3800;
const APP_BASE: u32 = 0x0800_4000;
const APP_SIZE: u32 = 232 * 1024;
const DOWNLOAD_BASE: u32 = 0x0803_E000;
const DOWNLOAD_SIZE: u32 = 232 * 1024;
const PAGE_SIZE: usize = 2048;
const META_MAGIC: u32 = 0x4B59_4D45;
const OTA_HEADER_MAGIC: &[u8; 8] = b"KYOTA1\0\0";

const YM_SOH: u8 = 0x01;
const YM_STX: u8 = 0x02;
const YM_EOT: u8 = 0x04;
const YM_ACK: u8 = 0x06;
const YM_NAK: u8 = 0x15;
const YM_CAN: u8 = 0x18;
const YM_C: u8 = 0x43;

static TICKS: AtomicU32 = AtomicU32::new(0);

#[link_section = ".vector_table.interrupts"]
#[no_mangle]
pub static __INTERRUPTS: [u32; 64] = [0; 64];

#[inline(always)]
unsafe fn rd(addr: u32) -> u32 {
    read_volatile(addr as *const u32)
}

#[inline(always)]
unsafe fn wr(addr: u32, value: u32) {
    write_volatile(addr as *mut u32, value)
}

#[inline(always)]
unsafe fn set_bits(addr: u32, mask: u32) {
    wr(addr, rd(addr) | mask);
}

#[inline(always)]
unsafe fn clear_bits(addr: u32, mask: u32) {
    wr(addr, rd(addr) & !mask);
}

#[exception]
fn SysTick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

fn now() -> u32 {
    TICKS.load(Ordering::Relaxed)
}

fn elapsed(start: u32) -> u32 {
    now().wrapping_sub(start)
}

unsafe fn clock_init() {
    /* HSE 12 MHz -> PLL x6 -> 72 MHz, AHB/APB1/APB2 prescalers. */
    set_bits(RCC_CR, 1 << 16);
    while (rd(RCC_CR) & (1 << 17)) == 0 {}
    wr(FLASH_ACR, (rd(FLASH_ACR) & !0x7) | 0x2);
    clear_bits(RCC_CFGR, (0xF << 18) | (0x7 << 8) | (0x7 << 11) | (1 << 16) | 0x3);
    set_bits(RCC_CFGR, (0x4 << 18) | (1 << 16) | (0x4 << 8));
    set_bits(RCC_CR, 1 << 24);
    while (rd(RCC_CR) & (1 << 25)) == 0 {}
    set_bits(RCC_CFGR, 0x2);
    while (rd(RCC_CFGR) & (0x3 << 2)) != (0x2 << 2) {}
}

unsafe fn time_init() {
    let syst_csr = 0xE000_E010u32;
    let syst_rvr = 0xE000_E014u32;
    let syst_cvr = 0xE000_E018u32;
    wr(syst_csr, 0);
    wr(syst_rvr, 71_999);
    wr(syst_cvr, 0);
    wr(syst_csr, 0x7);
}

unsafe fn uart_init() {
    set_bits(RCC_APB2ENR, (1 << 2) | (1 << 14));
    /* PA9 AF push-pull 50MHz, PA10 floating input. */
    modify_gpio(GPIOA_BASE + 0x04, 0xF << 4, 0xB << 4);
    modify_gpio(GPIOA_BASE + 0x04, 0xF << 8, 0x4 << 8);
    wr(USART1_CR1, 0);
    wr(USART1_BRR, 625); /* 72 MHz / (16 * 115200) */
    wr(USART1_CR1, (1 << 13) | (1 << 3) | (1 << 2));
}

unsafe fn modify_gpio(addr: u32, clear: u32, set: u32) {
    wr(addr, (rd(addr) & !clear) | set);
}

unsafe fn putc(ch: u8) {
    while (rd(USART1_SR) & (1 << 7)) == 0 {}
    wr(USART1_DR, ch as u32);
}

unsafe fn puts(s: &str) {
    for &b in s.as_bytes() {
        putc(b);
    }
}

unsafe fn getc(timeout_ms: u32) -> Option<u8> {
    let start = now();
    loop {
        if (rd(USART1_SR) & (1 << 5)) != 0 {
            return Some(rd(USART1_DR) as u8);
        }
        if elapsed(start) >= timeout_ms {
            return None;
        }
    }
}

unsafe fn print_hex32(v: u32) {
    let hex = b"0123456789abcdef";
    puts("0x");
    for shift in (0..8).rev() {
        putc(hex[((v >> (shift * 4)) & 0xF) as usize]);
    }
}

unsafe fn delay(count: u32) {
    let mut i = count;
    while i > 0 {
        i -= 1;
        core::hint::spin_loop();
    }
}

unsafe fn led_init() {
    set_bits(RCC_APB2ENR, 1 << 3);
    modify_gpio(GPIOB_BASE + 0x00, 0xF << 24, 0x2 << 24);
    wr(GPIOB_BASE + 0x10, 1 << 6); /* off */
}

unsafe fn led_blink() {
    wr(GPIOB_BASE + 0x10, 1 << (6 + 16));
    delay(150_000);
    wr(GPIOB_BASE + 0x10, 1 << 6);
    delay(150_000);
}

unsafe fn key_pressed() -> bool {
    set_bits(RCC_APB2ENR, 1 << 4);
    modify_gpio(GPIOC_BASE + 0x04, 0xF << 20, 0x8 << 20);
    set_bits(GPIOC_BASE + 0x0C, 1 << 13);
    (rd(GPIOC_BASE + 0x08) & (1 << 13)) == 0
}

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
        let hi = if i + 1 < bytes.len() { bytes[i + 1] as u16 } else { 0xFF };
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
struct Meta {
    magic: u32,
    state: u32,
    image_size: u32,
    image_crc: u32,
    version: u32,
    reserved: [u32; 3],
}

impl Meta {
    const fn empty() -> Self {
        Meta { magic: META_MAGIC, state: 0, image_size: 0, image_crc: 0, version: 0, reserved: [0; 3] }
    }
}

unsafe fn meta_read() -> Meta {
    let mut m = read_unaligned(META_BASE as *const Meta);
    if m.magic != META_MAGIC {
        m = Meta::empty();
    }
    m
}

unsafe fn meta_write(m: &Meta) -> bool {
    let bytes = core::slice::from_raw_parts(m as *const Meta as *const u8, core::mem::size_of::<Meta>());
    flash_erase_page(META_BASE) && flash_program_bytes(META_BASE, bytes)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

struct BootState {
    page_buf: [u8; PAGE_SIZE],
    page_addr: u32,
    page_used: usize,
    page_valid: bool,
    download_total: u32,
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
unsafe fn state() -> &'static mut BootState {
    &mut *BOOT_STATE.0.get()
}

unsafe fn page_flush() -> bool {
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

unsafe fn flash_write_range(base: u32, offset: u32, data: &[u8]) -> bool {
    if base != DOWNLOAD_BASE || offset as usize + data.len() > DOWNLOAD_SIZE as usize {
        return false;
    }
    let mut index = 0usize;
    while index < data.len() {
        let absolute = base + offset + index as u32;
        let current_page = absolute & !((PAGE_SIZE as u32) - 1);
        let in_page = (absolute - current_page) as usize;
        if !state().page_valid || state().page_addr != current_page {
            if !page_flush() { return false; }
            let st = state();
            st.page_addr = current_page;
            st.page_used = in_page;
            st.page_valid = true;
            for b in st.page_buf.iter_mut() { *b = 0xFF; }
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
        if state().page_used >= PAGE_SIZE {
            if !page_flush() { return false; }
        }
    }
    true
}

unsafe fn copy_download_to_app(image_size: u32) -> bool {
    if image_size > APP_SIZE || !page_flush() { return false; }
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

unsafe fn app_valid() -> Option<(u32, u32)> {
    let sp = read_volatile(APP_BASE as *const u32);
    let pc = read_volatile((APP_BASE + 4) as *const u32);
    if sp < 0x2000_0000 || sp > 0x2001_0000 { return None; }
    if pc < APP_BASE || pc >= APP_BASE + APP_SIZE { return None; }
    Some((sp, pc))
}

unsafe fn jump_app(sp: u32, pc: u32) -> ! {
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

/* ---------- Ymodem ---------- */
fn ym_crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

unsafe fn ym_parse_size(packet: &[u8]) -> u32 {
    let mut name_len = 0usize;
    while name_len < packet.len() && packet[name_len] != 0 { name_len += 1; }
    if name_len + 1 >= packet.len() { return 0; }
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

enum YmPacket { Packet(usize, u8), Eot, Cancel, Timeout }

unsafe fn ym_read_packet(buf: &mut [u8; 1024]) -> YmPacket {
    let Some(ch) = getc(200) else { return YmPacket::Timeout; };
    if ch == YM_EOT { return YmPacket::Eot; }
    if ch == YM_CAN { return YmPacket::Cancel; }
    if ch != YM_SOH && ch != YM_STX { return YmPacket::Timeout; }
    let size = if ch == YM_STX { 1024 } else { 128 };
    let Some(seq) = getc(1000) else { return YmPacket::Timeout; };
    let Some(nseq) = getc(1000) else { return YmPacket::Timeout; };
    if nseq != !seq { putc(YM_NAK); return YmPacket::Timeout; }
    for i in 0..size {
        let Some(b) = getc(1000) else { putc(YM_NAK); return YmPacket::Timeout; };
        buf[i] = b;
    }
    let Some(c1) = getc(1000) else { putc(YM_NAK); return YmPacket::Timeout; };
    let Some(c2) = getc(1000) else { putc(YM_NAK); return YmPacket::Timeout; };
    let got = ((c1 as u16) << 8) | c2 as u16;
    if got != ym_crc16(&buf[..size]) { putc(YM_NAK); return YmPacket::Timeout; }
    YmPacket::Packet(size, seq)
}

unsafe fn ym_receive(file_size: &mut u32) -> bool {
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
                    if elapsed(start) >= 60_000 { return false; }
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
                    if !page_flush() { return false; }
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

unsafe fn validate_download(file_size: u32) -> Option<(u32, u32, u32)> {
    if file_size < 32 { return None; }
    let magic = DOWNLOAD_BASE as *const u8;
    for i in 0..8 {
        if read_volatile(magic.add(i)) != OTA_HEADER_MAGIC[i] { return None; }
    }
    let version = read_volatile((DOWNLOAD_BASE + 8) as *const u32);
    let image_size = read_volatile((DOWNLOAD_BASE + 12) as *const u32);
    let image_crc = read_volatile((DOWNLOAD_BASE + 16) as *const u32);
    let header_crc = read_volatile((DOWNLOAD_BASE + 20) as *const u32);
    if image_size == 0 || image_size > APP_SIZE || file_size < 32 + image_size { return None; }
    let header = core::slice::from_raw_parts(DOWNLOAD_BASE as *const u8, 20);
    if crc32(header) != header_crc { return None; }
    let payload = core::slice::from_raw_parts((DOWNLOAD_BASE + 32) as *const u8, image_size as usize);
    if crc32(payload) != image_crc { return None; }
    Some((image_size, image_crc, version))
}

unsafe fn apply_download(image_size: u32, image_crc: u32, version: u32) -> bool {
    let mut meta = meta_read();
    meta.magic = META_MAGIC;
    meta.state = 2;
    meta.image_size = image_size;
    meta.image_crc = image_crc;
    meta.version = version;
    if !meta_write(&meta) { return false; }
    puts("[boot] copying to app...\r\n");
    if !copy_download_to_app(image_size) { return false; }
    let app = core::slice::from_raw_parts(APP_BASE as *const u8, image_size as usize);
    if crc32(app) != image_crc { return false; }
    meta.state = 0;
    if !meta_write(&meta) { return false; }
    puts("[boot] update OK, version=");
    print_hex32(version);
    puts("\r\n");
    true
}

#[entry]
fn main() -> ! {
    unsafe {
        clock_init();
        time_init();
        uart_init();
        led_init();
        puts("\r\n[boot] kyLin-V3.1 Rust bootloader\r\n");
        let mut meta = meta_read();
        let mut app = app_valid();
        let force = key_pressed();
        puts("[boot] app=");
        puts(if app.is_some() { "valid" } else { "invalid" });
        puts(" state=");
        print_hex32(meta.state);
        puts(" key=");
        puts(if force { "down" } else { "up" });
        puts("\r\n");

        if meta.state == 2 && !force {
            if let Some((size, crc, ver)) = validate_download(APP_SIZE) {
                if apply_download(size, crc, ver) {
                    if let Some((sp, pc)) = app_valid() { jump_app(sp, pc); }
                }
            }
            meta.state = 0;
            let _ = meta_write(&meta);
            if let Some((sp, pc)) = app_valid() {
                puts("[boot] booting old app\r\n");
                jump_app(sp, pc);
            }
        }

        if force || meta.state == 1 || app.is_none() {
            puts("[boot] waiting for Ymodem (115200 8N1)\r\n");
            let mut file_size = 0u32;
            if ym_receive(&mut file_size) {
                if let Some((size, crc, ver)) = validate_download(file_size) {
                    if apply_download(size, crc, ver) {
                        if let Some((sp, pc)) = app_valid() { jump_app(sp, pc); }
                    }
                } else {
                    puts("[boot] image validation failed\r\n");
                }
            } else {
                puts("[boot] Ymodem receive failed\r\n");
            }
            meta.state = 0;
            let _ = meta_write(&meta);
            if let Some((sp, pc)) = app_valid() {
                puts("[boot] booting old app\r\n");
                jump_app(sp, pc);
            }
        }

        app = app_valid();
        if let Some((sp, pc)) = app {
            puts("[boot] booting app\r\n");
            jump_app(sp, pc);
        }
        puts("[boot] no valid app, stay in bootloader\r\n");
        loop { led_blink(); }
    }
}
