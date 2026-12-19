#![no_std]
#![no_main]

mod app;
mod desk;
mod esp;
mod hw;
mod ota;
mod protocol;
mod sensors;
mod storage;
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

use app::App;
use esp::Esp;

#[entry]
fn main() -> ! {
    let dp = pac::Peripherals::take().unwrap();
    let mut cp = cortex_m::Peripherals::take().unwrap();

    let mut flash = dp.FLASH.constrain();
    let mut rcc = dp.RCC.freeze(
        rcc::Config::hse(12.MHz())
            .sysclk(72.MHz())
            .pclk1(36.MHz())
            .pclk2(72.MHz())
            .adcclk(12.MHz()),
        &mut flash.acr,
    );

    /* The recovery bootloader jumps with PRIMASK set; enable interrupts for
       SysTick, EXTI and the UART/network timeouts. */
    unsafe {
        cortex_m::interrupt::enable();
    }
    time::init(&mut cp.SYST);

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
    let esp = Esp::new(tx2);
    App::new(tx1, i2c, esp).run()
}
