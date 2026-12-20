#![no_std]
#![no_main]
#![allow(clippy::needless_range_loop)] // fixed-size driver buffers use explicit indices

mod config_store;
mod desk;
mod esp;
mod hw;
mod ipc;
mod ota;
mod owned;
mod protocol;
mod ring;
#[cfg(feature = "selftest")]
mod selftest;
mod sensors;
mod storage;
mod tasks;
mod time;
mod uart;
mod watchdog;

use panic_halt as _;

use cortex_m_rt::entry;
use stm32f1xx_hal::{
    i2c::{I2c, Mode as I2cMode},
    pac,
    prelude::*,
    rcc,
    serial::{Config, Serial},
};

use esp::Esp;
use owned::{SensorBus, ESP_DEV, SENSOR_BUS, SHELL_TX};

#[entry]
fn main() -> ! {
    let Some(dp) = pac::Peripherals::take() else {
        loop {
            cortex_m::asm::wfi();
        }
    };
    let Some(mut cp) = cortex_m::Peripherals::take() else {
        loop {
            cortex_m::asm::wfi();
        }
    };

    let mut flash = dp.FLASH.constrain();
    let mut rcc = dp.RCC.freeze(
        rcc::Config::hse(12.MHz())
            .sysclk(72.MHz())
            .pclk1(36.MHz())
            .pclk2(72.MHz())
            .adcclk(12.MHz()),
        &mut flash.acr,
    );

    /* The recovery bootloader jumps with PRIMASK set. */
    // SAFETY: clearing PRIMASK only enables interrupts; all handlers are
    // initialized immediately below before peripherals can raise them.
    unsafe {
        cortex_m::interrupt::enable();
    }

    kylin_rtos::init(&mut cp.SYST);

    let mut gpioa = dp.GPIOA.split(&mut rcc);
    let gpiob = dp.GPIOB.split(&mut rcc);

    let tx1 = gpioa.pa9.into_alternate_push_pull(&mut gpioa.crh);
    let rx1 = gpioa.pa10;
    let (tx1, _rx1) = Serial::new(
        dp.USART1,
        (tx1, rx1),
        Config::default().baudrate(115200.bps()),
        &mut rcc,
    )
    .split();

    let tx2 = gpioa.pa2.into_alternate_push_pull(&mut gpioa.crl);
    let rx2 = gpioa.pa3;
    let (tx2, _rx2) = Serial::new(
        dp.USART2,
        (tx2, rx2),
        Config::default().baudrate(115200.bps()),
        &mut rcc,
    )
    .split();

    uart::init();

    // SAFETY: called once from boot before tasks start; configures board GPIO,
    // EXTI lines and ADC before ownership is moved into tasks.
    unsafe {
        hw::board_gpio_init();
        hw::adxl_int_init();
        sensors::light_init();
    }

    let i2c = I2c::new(
        dp.I2C2,
        (gpiob.pb10, gpiob.pb11),
        I2cMode::standard(100.kHz()),
        &mut rcc,
    );

    storage::init();
    watchdog::init();

    // SAFETY: these `Owned<T>` slots are written once before `start()` spawns
    // the tasks that consume them; each task takes its slot exactly once.
    unsafe {
        SENSOR_BUS.put(SensorBus { i2c, adxl: None });
        SHELL_TX.put(tx1);
        ESP_DEV.put(Esp::new(tx2));
        watchdog::feed();
    }

    let spawned = kylin_rtos::spawn("supervisor", 2, tasks::supervisor::entry, 0)
        && kylin_rtos::spawn("sensor", 3, tasks::sensor::entry, 0)
        && kylin_rtos::spawn("desk", 3, tasks::desk_task::entry, 0)
        && kylin_rtos::spawn("net", 4, tasks::net::entry, 0)
        && kylin_rtos::spawn("shell", 4, tasks::shell::entry, 0);
    #[cfg(feature = "selftest")]
    let spawned = spawned && selftest::spawn_tasks();
    if !spawned {
        loop {
            cortex_m::asm::wfi();
        }
    }

    kylin_rtos::start()
}
