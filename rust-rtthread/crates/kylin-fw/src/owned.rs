use core::cell::UnsafeCell;

use stm32f1xx_hal::{
    i2c::I2c,
    pac::{I2C2, USART1},
    serial::Tx,
};

use crate::esp::Esp;
use crate::sensors::Adxl;

pub struct SensorBus {
    pub i2c: I2c<I2C2>,
    pub adxl: Option<Adxl>,
}

pub struct Owned<T>(UnsafeCell<Option<T>>);

unsafe impl<T> Sync for Owned<T> {}

impl<T> Owned<T> {
    pub const fn none() -> Self {
        Owned(UnsafeCell::new(None))
    }

    pub unsafe fn put(&self, value: T) {
        *self.0.get() = Some(value);
    }

    pub unsafe fn take(&self) -> T {
        (*self.0.get()).take().expect("owned peripheral already taken")
    }
}

pub static SENSOR_BUS: Owned<SensorBus> = Owned::none();
pub static SHELL_TX: Owned<Tx<USART1>> = Owned::none();
pub static ESP_DEV: Owned<Esp> = Owned::none();
