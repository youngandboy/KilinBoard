//! Optional kernel/IPC stress self-test (enabled with `--features selftest`).
//!
//! It adds five helper tasks and a `selftest` shell command. The default
//! firmware does not compile this module and stays at six task slots.

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};

use kylin_rtos::{elapsed_ms, now_ms, sleep_ms, spawn, EventGroup, MessageQueue, Mutex, Semaphore};
use stm32f1xx_hal::{pac::USART1, serial::Tx};

static PI_LOCK: Mutex<u32> = Mutex::new(0);
static PI_GO_L: Semaphore = Semaphore::new(0);
static PI_GO_H: Semaphore = Semaphore::new(0);
static PI_LOCKED: AtomicU32 = AtomicU32::new(0);
static PI_H_DONE: AtomicU32 = AtomicU32::new(0);
static PI_H_TIME: AtomicU32 = AtomicU32::new(0);

static RR_GO_A: Semaphore = Semaphore::new(0);
static RR_GO_B: Semaphore = Semaphore::new(0);
static RR_RUN: AtomicU32 = AtomicU32::new(0);
static RR_A: AtomicU32 = AtomicU32::new(0);
static RR_B: AtomicU32 = AtomicU32::new(0);

static IPC_MQ: MessageQueue<u32, 4> = MessageQueue::new();
static IPC_COUNT: AtomicU32 = AtomicU32::new(0);
static IPC_LAST: AtomicU32 = AtomicU32::new(u32::MAX);

extern "C" fn pi_low(_arg: usize) -> ! {
    loop {
        PI_GO_L.take(None);
        {
            let _guard = PI_LOCK.lock();
            PI_LOCKED.store(1, Ordering::Release);
            sleep_ms(120);
            PI_LOCKED.store(2, Ordering::Release);
        }
    }
}

extern "C" fn pi_high(_arg: usize) -> ! {
    loop {
        PI_GO_H.take(None);
        {
            let _guard = PI_LOCK.lock();
            PI_H_TIME.store(now_ms(), Ordering::Release);
            PI_H_DONE.store(1, Ordering::Release);
        }
    }
}

extern "C" fn rr_a(_arg: usize) -> ! {
    loop {
        RR_GO_A.take(None);
        while RR_RUN.load(Ordering::Acquire) != 0 {
            RR_A.fetch_add(1, Ordering::Relaxed);
        }
    }
}

extern "C" fn rr_b(_arg: usize) -> ! {
    loop {
        RR_GO_B.take(None);
        while RR_RUN.load(Ordering::Acquire) != 0 {
            RR_B.fetch_add(1, Ordering::Relaxed);
        }
    }
}

extern "C" fn ipc_worker(_arg: usize) -> ! {
    loop {
        if let Some(v) = IPC_MQ.pop(None) {
            IPC_LAST.store(v, Ordering::Release);
            IPC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub fn spawn_tasks() -> bool {
    spawn("st_pi_low", 6, pi_low, 0)
        && spawn("st_pi_high", 2, pi_high, 0)
        && spawn("st_rr_a", 5, rr_a, 0)
        && spawn("st_rr_b", 5, rr_b, 0)
        && spawn("st_ipc", 5, ipc_worker, 0)
}

fn primitives_ok() -> bool {
    let sem = Semaphore::new(0);
    if sem.take(Some(0)) {
        return false;
    }
    sem.post();
    if !sem.take(Some(0)) || sem.take(Some(0)) {
        return false;
    }

    let mq = MessageQueue::<u32, 4>::new();
    for i in 0..4u32 {
        if !mq.push(i, Some(0)) {
            return false;
        }
    }
    if mq.push(99, Some(0)) {
        return false;
    }
    for i in 0..4u32 {
        if !matches!(mq.pop(Some(0)), Some(v) if v == i) {
            return false;
        }
    }
    if mq.pop(Some(0)).is_some() {
        return false;
    }
    if !mq.push(10, Some(0)) || !mq.push(11, Some(0)) {
        return false;
    }
    if !matches!(mq.pop(Some(0)), Some(10)) || !matches!(mq.pop(Some(0)), Some(11)) {
        return false;
    }

    let ev = EventGroup::new();
    if ev.wait(0b11, true, Some(0)) != 0 {
        return false;
    }
    ev.set(0b01);
    if ev.wait(0b11, false, Some(0)) != 0 {
        return false;
    }
    ev.set(0b10);
    if ev.wait(0b11, false, Some(0)) != 0b11 {
        return false;
    }
    if ev.wait(0b11, true, Some(0)) != 0b11 {
        return false;
    }
    if ev.wait(0b01, false, Some(0)) != 0 {
        return false;
    }

    let m = Mutex::new(7u32);
    {
        let Some(g1) = m.lock_timeout(0) else {
            return false;
        };
        if *g1 != 7 {
            return false;
        }
        let Some(g2) = m.lock_timeout(0) else {
            return false;
        };
        if *g2 != 7 {
            return false;
        }
    }
    true
}

fn ipc_ok() -> bool {
    while IPC_MQ.pop(Some(0)).is_some() {}
    IPC_COUNT.store(0, Ordering::Release);
    IPC_LAST.store(u32::MAX, Ordering::Release);

    let start = now_ms();
    for i in 0..100u32 {
        if !IPC_MQ.push(i, Some(1000)) {
            return false;
        }
    }
    while IPC_COUNT.load(Ordering::Acquire) < 100 && elapsed_ms(start) < 1500 {
        sleep_ms(1);
    }
    IPC_COUNT.load(Ordering::Acquire) == 100 && IPC_LAST.load(Ordering::Acquire) == 99
}

fn pi_ok() -> bool {
    PI_LOCKED.store(0, Ordering::Release);
    PI_H_DONE.store(0, Ordering::Release);
    PI_H_TIME.store(0, Ordering::Release);
    PI_GO_L.post();

    let wait_start = now_ms();
    while PI_LOCKED.load(Ordering::Acquire) == 0 && elapsed_ms(wait_start) < 1000 {
        sleep_ms(1);
    }
    if PI_LOCKED.load(Ordering::Acquire) == 0 {
        return false;
    }

    let t0 = now_ms();
    PI_GO_H.post();
    while elapsed_ms(t0) < 400 {
        core::hint::spin_loop();
    }
    let done = PI_H_DONE.load(Ordering::Acquire);
    let htime = PI_H_TIME.load(Ordering::Acquire);
    let after = htime.wrapping_sub(t0);
    /* Give both helper tasks time to settle even if the test failed. */
    sleep_ms(250);
    done == 1 && after > 0 && after < 350
}

fn rr_ok() -> (bool, u32, u32) {
    RR_A.store(0, Ordering::Release);
    RR_B.store(0, Ordering::Release);
    RR_RUN.store(1, Ordering::Release);
    RR_GO_A.post();
    RR_GO_B.post();
    sleep_ms(150);
    RR_RUN.store(0, Ordering::Release);
    sleep_ms(30);

    let a = RR_A.load(Ordering::Acquire);
    let b = RR_B.load(Ordering::Acquire);
    let lo = a.min(b);
    let hi = a.max(b);
    (lo >= 500 && hi <= lo.saturating_mul(4), a, b)
}

pub fn run(tx: &mut Tx<USART1>) -> bool {
    let prims = primitives_ok();
    let ipc = ipc_ok();
    let pi = pi_ok();
    let (rr, rr_a, rr_b) = rr_ok();
    let ok = prims && ipc && pi && rr;
    let _ = writeln!(
        tx,
        "selftest: {} (primitives={} ipc={} priority_inherit={} time_slice={} rr_a={} rr_b={})",
        if ok { "PASS" } else { "FAIL" },
        prims as u8,
        ipc as u8,
        pi as u8,
        rr as u8,
        rr_a,
        rr_b
    );
    ok
}
