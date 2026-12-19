use crate::hw::{rd, set_bits, wr};

const IWDG_BASE: u32 = 0x4000_3000;
const KR: u32 = IWDG_BASE + 0x00;
const PR: u32 = IWDG_BASE + 0x04;
const RLR: u32 = IWDG_BASE + 0x08;
const SR: u32 = IWDG_BASE + 0x0C;

pub fn init() {
    unsafe {
        let rcc_csr = 0x4002_1024u32;
        set_bits(rcc_csr, 1 << 0); // LSI on
        let mut guard = 0u32;
        while (rd(rcc_csr) & (1 << 1)) == 0 && guard < 1_000_000 {
            guard += 1;
        }
        wr(KR, 0x5555);
        wr(PR, 0x04); // LSI / 64
        wr(RLR, 3124); // about 5 s at 40 kHz LSI
        guard = 0;
        while (rd(SR) & 0x03) != 0 && guard < 1_000_000 {
            guard += 1;
        }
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
