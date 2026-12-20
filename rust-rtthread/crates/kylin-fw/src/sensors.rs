use core::cell::UnsafeCell;

use heapless::Vec;

use stm32f1xx_hal::{i2c::I2c, pac::I2C2};

use crate::hw::*;
use crate::storage;
use crate::time;

pub const SHT20_ADDR: u8 = 0x40;
pub const AT24_ADDR: u8 = 0x50;

const ADC1_BASE: u32 = 0x4001_2400;

pub unsafe fn light_init() {
    let cr2 = ADC1_BASE + 0x08;
    let cr1 = ADC1_BASE + 0x04;
    let sr = ADC1_BASE;
    let dr = ADC1_BASE + 0x4C;
    set_bits(RCC_APB2ENR, 1 << 9);
    gpio_set_mode(GPIOC_BASE, 3, 0x0); // PC3 analog input
    wr(cr2, 0);
    time::delay_us(10);
    set_bits(cr2, 1 << 0); // ADON
    time::delay_us(10);
    set_bits(cr2, 1 << 3); // reset calibration
    while (rd(cr2) & (1 << 3)) != 0 {}
    clear_bits(cr2, 1 << 3);
    set_bits(cr2, 1 << 2); // calibrate
    while (rd(cr2) & (1 << 2)) != 0 {}
    clear_bits(cr2, 1 << 2);
    wr(cr1, 1 << 11); // discontinuous mode, one channel
    wr(ADC1_BASE + 0x2C, 0); // SQR1 length 1
    modify(ADC1_BASE + 0x0C, 0x7 << 9, 0x5 << 9); // SMPR1 channel 13 = 55.5 cycles
    wr(ADC1_BASE + 0x34, 13); // SQR3 SQ1 = channel 13
    wr(cr2, (7 << 17) | (1 << 20) | 1); // SWSTART trigger + ADON
    time::delay_us(10);
    let _ = rd(sr);
    let _ = rd(dr);
}

pub unsafe fn light_read_mv() -> u16 {
    let cr2 = ADC1_BASE + 0x08;
    let sr = ADC1_BASE;
    let dr = ADC1_BASE + 0x4C;
    set_bits(cr2, 1 << 22); // SWSTART
    while (rd(cr2) & (1 << 22)) != 0 {}
    while (rd(sr) & (1 << 1)) == 0 {} // EOC
    let raw = rd(dr) & 0x0FFF;
    ((raw * 3300) / 4095) as u16
}

pub fn sht20_read(i2c: &mut I2c<I2C2>, temp_x10: &mut i16, humi_x10: &mut u16) -> bool {
    let mut temp_raw = [0u8; 2];
    let mut humi_raw = [0u8; 2];

    if i2c.write(SHT20_ADDR, &[0xF3]).is_err() {
        return false;
    }
    time::delay_ms(100);
    if i2c.read(SHT20_ADDR, &mut temp_raw).is_err() {
        return false;
    }

    if i2c.write(SHT20_ADDR, &[0xF5]).is_err() {
        return false;
    }
    time::delay_ms(50);
    if i2c.read(SHT20_ADDR, &mut humi_raw).is_err() {
        return false;
    }

    let raw_t = ((temp_raw[0] as u32) << 8) | temp_raw[1] as u32;
    let raw_h = ((humi_raw[0] as u32) << 8) | humi_raw[1] as u32;
    let temp_x100 = -4685i32 + ((17572u32 * raw_t) / 65536) as i32;
    let humi_x100 = -600i32 + ((12500u32 * raw_h) / 65536) as i32;

    if !(-4000..=12500).contains(&temp_x100) || !(0..=10000).contains(&humi_x100) {
        return false;
    }
    *temp_x10 = (temp_x100 / 10) as i16;
    *humi_x10 = (humi_x100 / 10) as u16;
    true
}

pub fn at24_read(i2c: &mut I2c<I2C2>, mem: u8, buf: &mut [u8]) -> bool {
    if i2c.write(AT24_ADDR, &[mem]).is_err() {
        return false;
    }
    i2c.read(AT24_ADDR, buf).is_ok()
}

pub fn at24_write(i2c: &mut I2c<I2C2>, mem: u8, buf: &[u8]) -> bool {
    let mut offset = 0usize;
    while offset < buf.len() {
        let page_off = ((mem as usize) + offset) % 8;
        let mut chunk = 8 - page_off;
        if chunk > buf.len() - offset {
            chunk = buf.len() - offset;
        }
        let mut frame = [0u8; 9];
        frame[0] = mem.wrapping_add(offset as u8);
        frame[1..1 + chunk].copy_from_slice(&buf[offset..offset + chunk]);
        if i2c.write(AT24_ADDR, &frame[..1 + chunk]).is_err() {
            return false;
        }
        time::delay_ms(5);
        offset += chunk;
    }
    true
}

#[derive(Clone, Copy, Default)]
pub struct Xyz {
    pub x_mg: i16,
    pub y_mg: i16,
    pub z_mg: i16,
}

pub struct Adxl {
    off_x: i16,
    off_y: i16,
    off_z: i16,
    ready: bool,
}

const ADXL_WRITE_REG: u8 = 0x0A;
const ADXL_READ_REG: u8 = 0x0B;
const ADXL_READ_FIFO: u8 = 0x0D;
const ADXL_REG_DEVID_AD: u8 = 0x00;
const ADXL_REG_PARTID: u8 = 0x02;
const ADXL_REG_XDATA_L: u8 = 0x0E;
const ADXL_REG_SOFT_RESET: u8 = 0x1F;
const ADXL_REG_FIFO_CTL: u8 = 0x28;
const ADXL_REG_FIFO_SAMPLES: u8 = 0x29;
const ADXL_REG_INTMAP1: u8 = 0x2A;
const ADXL_REG_INTMAP2: u8 = 0x2B;
const ADXL_REG_FILTER_CTL: u8 = 0x2C;
const ADXL_REG_POWER_CTL: u8 = 0x2D;
const ADXL_REG_FIFO_L: u8 = 0x0C;

const ADXL_FILTER_2G_100HZ: u8 = 0x03;
const ADXL_POWER_MEASURE: u8 = 0x02;

struct DmaZeroCell(UnsafeCell<[u8; 192]>);
unsafe impl Sync for DmaZeroCell {}
static DMA_ZERO: DmaZeroCell = DmaZeroCell(UnsafeCell::new([0; 192]));

unsafe fn spi_xfer(value: u8) -> u8 {
    while (rd(SPI1_SR) & 0x02) == 0 {}
    wr(SPI1_DR, value as u32);
    while (rd(SPI1_SR) & 0x01) == 0 {}
    rd(SPI1_DR) as u8
}

unsafe fn spi_init() {
    set_bits(RCC_APB2ENR, 1 << 12);
    set_bits(RCC_AHBENR, 1 << 0);
    adxl_cs_high();
    wr(SPI1_CR1, 0);
    /* Master, software NSS, mode 3, 8-bit, PCLK2/16 = 4.5 MHz. */
    wr(
        SPI1_CR1,
        (1 << 2) | (1 << 9) | (1 << 8) | (1 << 1) | (1 << 0) | (0x3 << 3) | (1 << 6),
    );
}

impl Adxl {
    pub fn new() -> Self {
        let (ox, oy, oz) = storage::offsets();
        let mut a = Adxl {
            off_x: ox,
            off_y: oy,
            off_z: oz,
            ready: false,
        };
        unsafe {
            spi_init();
        }
        a.ready = a.init_device();
        a
    }

    pub fn ready(&self) -> bool {
        self.ready
    }

    fn init_device(&mut self) -> bool {
        self.write_reg(ADXL_REG_SOFT_RESET, 0x52);
        time::delay_ms(10);
        let dev = self.read_reg(ADXL_REG_DEVID_AD);
        let part = self.read_reg(ADXL_REG_PARTID);
        if dev != 0xAD || part != 0xF2 {
            return false;
        }
        self.write_reg(ADXL_REG_INTMAP1, 0x01);
        self.write_reg(ADXL_REG_INTMAP2, 0x02);
        self.write_reg(ADXL_REG_FILTER_CTL, ADXL_FILTER_2G_100HZ);
        for _ in 0..5 {
            self.write_reg(ADXL_REG_POWER_CTL, ADXL_POWER_MEASURE);
            time::delay_ms(5);
            if self.read_reg(ADXL_REG_POWER_CTL) == ADXL_POWER_MEASURE {
                break;
            }
        }
        time::delay_ms(20);
        true
    }

    pub fn read_id(&mut self) -> (u8, u8) {
        (
            self.read_reg(ADXL_REG_DEVID_AD),
            self.read_reg(ADXL_REG_PARTID),
        )
    }

    fn read_reg(&mut self, reg: u8) -> u8 {
        unsafe {
            adxl_cs_low();
            spi_xfer(ADXL_READ_REG);
            spi_xfer(reg);
            let value = spi_xfer(0);
            adxl_cs_high();
            cortex_m::asm::delay(100);
            value
        }
    }

    fn write_reg(&mut self, reg: u8, value: u8) {
        unsafe {
            adxl_cs_low();
            spi_xfer(ADXL_WRITE_REG);
            spi_xfer(reg);
            spi_xfer(value);
            adxl_cs_high();
            cortex_m::asm::delay(100);
        }
    }

    fn read_raw(&mut self) -> Xyz {
        let mut raw = [0u8; 6];
        unsafe {
            adxl_cs_low();
            spi_xfer(ADXL_READ_REG);
            spi_xfer(ADXL_REG_XDATA_L);
            for b in raw.iter_mut() {
                *b = spi_xfer(0);
            }
            adxl_cs_high();
        }
        Xyz {
            x_mg: i16::from_le_bytes([raw[0], raw[1]]) - self.off_x,
            y_mg: i16::from_le_bytes([raw[2], raw[3]]) - self.off_y,
            z_mg: i16::from_le_bytes([raw[4], raw[5]]) - self.off_z,
        }
    }

    pub fn read(&mut self) -> Result<Xyz, ()> {
        if !self.ready {
            return Err(());
        }
        Ok(self.read_raw())
    }

    pub fn calibrate(&mut self, samples: u16) -> (i16, i16, i16) {
        let n = if samples == 0 { 32 } else { samples };
        let mut sx = 0i32;
        let mut sy = 0i32;
        let mut sz = 0i32;
        for _ in 0..n {
            let raw = self.read_raw();
            /* read_raw already subtracts the active offsets; add them back so
            recalibration uses the sensor's raw values. */
            sx += raw.x_mg as i32 + self.off_x as i32;
            sy += raw.y_mg as i32 + self.off_y as i32;
            sz += raw.z_mg as i32 + self.off_z as i32;
            time::delay_ms(5);
        }
        self.off_x = (sx / n as i32) as i16;
        self.off_y = (sy / n as i32) as i16;
        self.off_z = ((sz / n as i32) - 1000) as i16;
        storage::set_offsets(self.off_x, self.off_y, self.off_z);
        storage::save();
        (self.off_x, self.off_y, self.off_z)
    }

    pub fn clear_calibration(&mut self) {
        self.off_x = 0;
        self.off_y = 0;
        self.off_z = 0;
        storage::set_offsets(0, 0, 0);
        storage::save();
    }

    pub fn fifo_read(&mut self, out: &mut Vec<Xyz, 16>) -> usize {
        out.clear();
        if !self.ready {
            return 0;
        }
        self.write_reg(ADXL_REG_FIFO_CTL, 0x02);
        self.write_reg(ADXL_REG_FIFO_SAMPLES, 16);
        time::delay_ms(250);
        let lo = self.read_reg(ADXL_REG_FIFO_L);
        let hi = self.read_reg(ADXL_REG_FIFO_L + 1);
        let mut count = (lo as usize) | (((hi & 0x03) as usize) << 8);
        if count > 16 {
            count = 16;
        }

        let mut raw = [0u8; 96];
        if count > 0 {
            let len = count * 6;
            unsafe {
                adxl_cs_low();
                spi_xfer(ADXL_READ_FIFO);
                if !self.fifo_dma_read(&mut raw[..len]) {
                    for b in raw[..len].iter_mut() {
                        *b = spi_xfer(0);
                    }
                }
                adxl_cs_high();
            }
            for i in 0..count {
                let mut x = 0i16;
                let mut y = 0i16;
                let mut z = 0i16;
                for axis in 0..3usize {
                    let p = (i * 3 + axis) * 2;
                    let entry = u16::from_le_bytes([raw[p], raw[p + 1]]);
                    let value = entry & 0x0FFF;
                    let sv = if (value & 0x0800) != 0 {
                        (value | 0xF000) as i16
                    } else {
                        value as i16
                    };
                    match entry >> 14 {
                        1 => y = sv,
                        2 => z = sv,
                        _ => x = sv,
                    }
                }
                let _ = out.push(Xyz {
                    x_mg: x - self.off_x,
                    y_mg: y - self.off_y,
                    z_mg: z - self.off_z,
                });
            }
        }
        self.write_reg(ADXL_REG_FIFO_CTL, 0);
        self.write_reg(ADXL_REG_FIFO_SAMPLES, 0);
        out.len()
    }

    unsafe fn fifo_dma_read(&mut self, dst: &mut [u8]) -> bool {
        let len = dst.len();
        if len == 0 || len > 192 {
            return false;
        }
        let zero = DMA_ZERO.0.get() as u32;
        let dma_ifcr = DMA1_IFCR;
        let ch2 = DMA1_CH2;
        let ch3 = DMA1_CH3;
        wr(ch2, 0);
        wr(ch3, 0);
        wr(dma_ifcr, (1 << 4) | (1 << 8));
        wr(ch2 + 0x08, SPI1_DR);
        wr(ch2 + 0x0C, dst.as_mut_ptr() as u32);
        wr(ch2 + 0x04, len as u32);
        wr(ch2, 0x80); // MINC, 8-bit
        wr(ch3 + 0x08, SPI1_DR);
        wr(ch3 + 0x0C, zero);
        wr(ch3 + 0x04, len as u32);
        wr(ch3, 0x90); // DIR | MINC, 8-bit
        set_bits(SPI1_CR2, 0x03);
        set_bits(ch2, 0x01);
        set_bits(ch3, 0x01);
        let start = time::now_ms();
        while (rd(ch2 + 0x04) != 0) && time::elapsed_ms(start) < 10 {}
        while (rd(SPI1_SR) & 0x80) != 0 {}
        clear_bits(ch2, 0x01);
        clear_bits(ch3, 0x01);
        clear_bits(SPI1_CR2, 0x03);
        wr(dma_ifcr, (1 << 4) | (1 << 8));
        rd(ch2 + 0x04) == 0
    }
}

/* atan(i/64) in tenths of a degree, i = 0..64. */
const ATAN_TAB: [i16; 65] = [
    0, 9, 18, 27, 36, 45, 54, 62, 71, 80, 89, 98, 106, 115, 123, 132, 140, 149, 157, 165, 174, 182,
    190, 198, 206, 213, 221, 229, 236, 244, 251, 258, 266, 273, 280, 287, 294, 300, 307, 314, 320,
    326, 333, 339, 345, 351, 357, 363, 369, 374, 380, 386, 391, 396, 402, 407, 412, 417, 422, 427,
    432, 436, 441, 445, 450,
];

fn isqrt(v: u32) -> u32 {
    let mut result = 0u32;
    let mut bit = 1u32 << 30;
    let mut value = v;
    while bit > value {
        bit >>= 2;
    }
    while bit != 0 {
        if value >= result + bit {
            value -= result + bit;
            result = (result >> 1) + bit;
        } else {
            result >>= 1;
        }
        bit >>= 2;
    }
    result
}

pub fn atan2_x10(y: i32, x: i32) -> i16 {
    let ax = x.unsigned_abs();
    let ay = y.unsigned_abs();
    if ax == 0 && ay == 0 {
        return 0;
    }
    let mut angle: i32;
    if ax >= ay {
        angle = ATAN_TAB[((ay * 64) / ax) as usize] as i32;
    } else {
        angle = 900 - ATAN_TAB[((ax * 64) / ay) as usize] as i32;
    }
    if x < 0 {
        angle = 1800 - angle;
    }
    if y < 0 {
        angle = -angle;
    }
    angle as i16
}

pub fn tilt(xyz: &Xyz) -> (i16, i16) {
    let ax = xyz.x_mg as i32;
    let ay = xyz.y_mg as i32;
    let az = xyz.z_mg as i32;
    let pitch = atan2_x10(ay, isqrt((ax * ax + az * az) as u32) as i32);
    let roll = atan2_x10(ax, isqrt((ay * ay + az * az) as u32) as i32);
    (pitch, roll)
}
