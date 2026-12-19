use crate::hw::{rd, wr};

const IWDG_BASE: u32 = 0x4000_3000;
const KR: u32 = IWDG_BASE + 0x00;
const PR: u32 = IWDG_BASE + 0x04;
const RLR: u32 = IWDG_BASE + 0x08;
const SR: u32 = IWDG_BASE + 0x0C;

pub fn init() {
    unsafe {
        wr(KR, 0x5555);
        wr(PR, 0x04); // LSI / 64
        wr(RLR, 3124); // about 5 s at 40 kHz LSI
        while (rd(SR) & 0x03) != 0 {}
        wr(KR, 0xAAAA);
        wr(KR, 0xCCCC);
    }
}

#[inline]
pub fn feed() {
    unsafe {
        wr(KR, 0xAAAA);
    }
}
