use heapless::Vec;

use crate::hw;
use crate::ipc::*;
use crate::owned::{SensorBus, SENSOR_BUS};
use crate::sensors::{self, Adxl, Xyz};

fn take_sample(bus: &mut SensorBus) {
    let mut temp = 0i16;
    let mut humi = 413u16;
    let mut valid = 0u8;
    if sensors::sht20_read(&mut bus.i2c, &mut temp, &mut humi) {
        valid |= 0x01;
    } else {
        temp = 0;
        humi = 413;
    }
    // SAFETY: ADC1 was initialized in main and is only accessed by this task.
    let light = unsafe { sensors::light_read_mv() };
    valid |= 0x02;

    let mut xyz = Xyz::default();
    if let Some(adxl) = bus.adxl.as_mut() {
        if adxl.ready() {
            if let Ok(v) = adxl.read() {
                xyz = v;
                valid |= 0x04;
            }
        }
    }
    let (pitch, roll) = sensors::tilt(&xyz);

    let mut snap = SNAPSHOT.lock();
    snap.seq = snap.seq.wrapping_add(1);
    snap.temp_x10 = temp;
    snap.humi_x10 = humi;
    snap.light_mv = light;
    snap.xyz = xyz;
    snap.pitch_x10 = pitch;
    snap.roll_x10 = roll;
    snap.valid = valid;
}

fn handle_request(bus: &mut SensorBus, req: SensorRequest) -> SensorResponse {
    match req {
        SensorRequest::ReadAll => {
            let mut temp = 0i16;
            let mut humi = 0u16;
            let ok = sensors::sht20_read(&mut bus.i2c, &mut temp, &mut humi);
            // SAFETY: ADC1 was initialized in main and is only accessed by this task.
    let light = unsafe { sensors::light_read_mv() };
            SensorResponse::Reading {
                ok,
                temp_x10: temp,
                humi_x10: humi,
                light_mv: light,
            }
        }
        SensorRequest::AdxlId => match bus.adxl.as_mut() {
            Some(adxl) => {
                let (dev, part) = adxl.read_id();
                SensorResponse::AdxlId(dev, part)
            }
            None => SensorResponse::AdxlId(0, 0),
        },
        SensorRequest::AdxlRead => match bus.adxl.as_mut() {
            Some(adxl) => match adxl.read() {
                Ok(xyz) => SensorResponse::AdxlRead(true, xyz.x_mg, xyz.y_mg, xyz.z_mg),
                Err(()) => SensorResponse::AdxlRead(false, 0, 0, 0),
            },
            None => SensorResponse::AdxlRead(false, 0, 0, 0),
        },
        SensorRequest::AdxlCal => match bus.adxl.as_mut() {
            Some(adxl) => {
                let (x, y, z) = adxl.calibrate(32);
                SensorResponse::AdxlCal(x, y, z)
            }
            None => SensorResponse::AdxlCal(0, 0, 0),
        },
        SensorRequest::AdxlReset => {
            if let Some(adxl) = bus.adxl.as_mut() {
                adxl.clear_calibration();
            }
            SensorResponse::AdxlReset
        }
        SensorRequest::AdxlIrq => {
            let (i1, i2) = hw::adxl_irq_counts();
            SensorResponse::AdxlIrq(i1, i2)
        }
        SensorRequest::AdxlFifo => {
            let mut samples: Vec<Xyz, 16> = Vec::new();
            let n = match bus.adxl.as_mut() {
                Some(adxl) => adxl.fifo_read(&mut samples),
                None => 0,
            };
            let (first, last) = if n > 0 {
                let a = samples[0];
                let b = samples[n - 1];
                ((a.x_mg, a.y_mg, a.z_mg), (b.x_mg, b.y_mg, b.z_mg))
            } else {
                ((0, 0, 0), (0, 0, 0))
            };
            SensorResponse::AdxlFifo {
                n: n as u8,
                first,
                last,
            }
        }
        SensorRequest::I2cScan => {
            let mut addrs = [0u8; 16];
            let mut count = 0u8;
            for addr in 0x08u8..=0x77 {
                if bus.i2c.write(addr, &[0]).is_ok() {
                    if (count as usize) < addrs.len() {
                        addrs[count as usize] = addr;
                        count += 1;
                    }
                }
            }
            SensorResponse::I2cScan { count, addrs }
        }
        SensorRequest::At24Read { addr, len } => {
            let n = (len as usize).min(32);
            let mut data = [0u8; 32];
            let ok = sensors::at24_read(&mut bus.i2c, addr, &mut data[..n]);
            SensorResponse::At24Read {
                ok,
                len: n as u8,
                data,
            }
        }
        SensorRequest::At24Write { addr, len, data } => {
            let n = (len as usize).min(8);
            let ok = sensors::at24_write(&mut bus.i2c, addr, &data[..n]);
            SensorResponse::At24Write(ok)
        }
    }
}

pub extern "C" fn entry(_arg: usize) -> ! {
    // SAFETY: sensor task is the single consumer of SENSOR_BUS.
    let Some(mut bus) = (unsafe { SENSOR_BUS.take() }) else {
        loop {
            cortex_m::asm::wfi();
        }
    };
    bus.adxl = Some(Adxl::new());
    let mut last_sample = kylin_rtos::now_ms().wrapping_sub(1000);

    loop {
        HEALTH_EVENTS.set(EVT_SENSOR_ALIVE);

        if kylin_rtos::elapsed_ms(last_sample) >= 1000 {
            take_sample(&mut bus);
            last_sample = kylin_rtos::now_ms();
        }

        if let Some(req) = SENSOR_REQ.pop(Some(20)) {
            let resp = handle_request(&mut bus, req);
            let _ = SENSOR_RESP.push(resp, Some(1000));
        }
    }
}
