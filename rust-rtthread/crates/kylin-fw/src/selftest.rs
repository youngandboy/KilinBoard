//! Optional kernel/IPC stress self-test (enabled with `--features selftest`).
//!
//! It adds eight helper tasks and a `selftest` shell command. The default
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

static CHAIN_L1: Mutex<u32> = Mutex::new(0);
static CHAIN_L2: Mutex<u32> = Mutex::new(0);
static CHAIN_GO_A: Semaphore = Semaphore::new(0);
static CHAIN_GO_B: Semaphore = Semaphore::new(0);
static CHAIN_GO_C: Semaphore = Semaphore::new(0);
static CHAIN_STAGE: AtomicU32 = AtomicU32::new(0);
static CHAIN_C_DONE: AtomicU32 = AtomicU32::new(0);
static CHAIN_C_TIME: AtomicU32 = AtomicU32::new(0);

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

extern "C" fn chain_a(_arg: usize) -> ! {
    loop {
        CHAIN_GO_A.take(None);
        {
            let _guard = CHAIN_L1.lock();
            CHAIN_STAGE.store(1, Ordering::Release);
            sleep_ms(150);
        }
    }
}

extern "C" fn chain_b(_arg: usize) -> ! {
    loop {
        CHAIN_GO_B.take(None);
        {
            let _l2 = CHAIN_L2.lock();
            CHAIN_STAGE.store(2, Ordering::Release);
            let _l1 = CHAIN_L1.lock();
        }
    }
}

extern "C" fn chain_c(_arg: usize) -> ! {
    loop {
        CHAIN_GO_C.take(None);
        {
            let _l2 = CHAIN_L2.lock();
            CHAIN_C_TIME.store(now_ms(), Ordering::Release);
            CHAIN_C_DONE.store(1, Ordering::Release);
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
        && spawn("st_chain_a", 6, chain_a, 0)
        && spawn("st_chain_b", 5, chain_b, 0)
        && spawn("st_chain_c", 2, chain_c, 0)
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
    if ev.wait(0b11, true, Some(11)) != 0 {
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
    let can_relock = if let Some(g) = m.lock_timeout(0) {
        *g == 7
    } else {
        false
    };
    can_relock
}

fn timeouts_ok() -> bool {
    let sem = Semaphore::new(0);
    let t = now_ms();
    let got = sem.take(Some(15));
    let dt = elapsed_ms(t);
    if got || !(10..=300).contains(&dt) {
        return false;
    }

    let ev = EventGroup::new();
    let t = now_ms();
    let bits = ev.wait(0b1, true, Some(15));
    let dt = elapsed_ms(t);
    if bits != 0 || !(10..=300).contains(&dt) {
        return false;
    }

    let q = MessageQueue::<u32, 1>::new();
    let t = now_ms();
    let popped = q.pop(Some(15));
    let dt = elapsed_ms(t);
    if popped.is_some() || !(10..=300).contains(&dt) {
        return false;
    }
    if !q.push(7, Some(0)) {
        return false;
    }
    let t = now_ms();
    let pushed = q.push(8, Some(15));
    let dt = elapsed_ms(t);
    if pushed || !(10..=300).contains(&dt) {
        return false;
    }
    matches!(q.pop(Some(0)), Some(7))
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

fn mutex_timeout_ok() -> bool {
    PI_LOCKED.store(0, Ordering::Release);
    PI_GO_L.post();

    let wait_start = now_ms();
    while PI_LOCKED.load(Ordering::Acquire) == 0 && elapsed_ms(wait_start) < 1000 {
        sleep_ms(1);
    }
    if PI_LOCKED.load(Ordering::Acquire) == 0 {
        return false;
    }

    let t0 = now_ms();
    let timed_out = PI_LOCK.lock_timeout(10).is_none();
    let waited = elapsed_ms(t0);
    let still_held = PI_LOCKED.load(Ordering::Acquire) == 1;

    let infos = kylin_rtos::task_info();
    let mut restored = false;
    for info in infos.iter() {
        if info.name == "st_pi_low" {
            restored = info.priority == info.base_priority;
        }
    }

    let rel_start = now_ms();
    while PI_LOCKED.load(Ordering::Acquire) != 2 && elapsed_ms(rel_start) < 500 {
        sleep_ms(1);
    }
    sleep_ms(20);
    let can_take = if let Some(g) = PI_LOCK.lock_timeout(2) {
        *g == 0
    } else {
        false
    };
    sleep_ms(30);
    timed_out && (8..300).contains(&waited) && still_held && restored && can_take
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

fn pi_chain_ok() -> bool {
    CHAIN_STAGE.store(0, Ordering::Release);
    CHAIN_C_DONE.store(0, Ordering::Release);
    CHAIN_C_TIME.store(0, Ordering::Release);

    CHAIN_GO_A.post();
    let wait_a = now_ms();
    while CHAIN_STAGE.load(Ordering::Acquire) < 1 && elapsed_ms(wait_a) < 1000 {
        sleep_ms(1);
    }
    if CHAIN_STAGE.load(Ordering::Acquire) < 1 {
        return false;
    }

    CHAIN_GO_B.post();
    let wait_b = now_ms();
    while CHAIN_STAGE.load(Ordering::Acquire) < 2 && elapsed_ms(wait_b) < 1000 {
        sleep_ms(1);
    }
    if CHAIN_STAGE.load(Ordering::Acquire) < 2 {
        return false;
    }

    let t0 = now_ms();
    CHAIN_GO_C.post();
    while elapsed_ms(t0) < 500 {
        core::hint::spin_loop();
    }
    let done = CHAIN_C_DONE.load(Ordering::Acquire);
    let after = CHAIN_C_TIME.load(Ordering::Acquire).wrapping_sub(t0);
    sleep_ms(250);
    done == 1 && after > 0 && after < 450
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

fn guard_ok() -> bool {
    !kylin_rtos::any_stack_overflow()
        && kylin_rtos::selftest_guard_roundtrip()
        && !kylin_rtos::any_stack_overflow()
}

pub fn run(tx: &mut Tx<USART1>) -> bool {
    let prims = primitives_ok();
    let ipc = ipc_ok();
    let pi = pi_ok();
    let (rr, rr_a, rr_b) = rr_ok();
    let timeouts = timeouts_ok();
    let mtx_timeout = mutex_timeout_ok();
    let pi_chain = pi_chain_ok();
    let guard = guard_ok();
    let ok = prims && ipc && pi && rr && timeouts && mtx_timeout && pi_chain && guard;
    let _ = writeln!(
        tx,
        "selftest: {} (primitives={} ipc={} priority_inherit={} time_slice={} timeouts={} mutex_timeout={} pi_chain={} guard={} rr_a={} rr_b={})",
        if ok { "PASS" } else { "FAIL" },
        prims as u8,
        ipc as u8,
        pi as u8,
        rr as u8,
        timeouts as u8,
        mtx_timeout as u8,
        pi_chain as u8,
        guard as u8,
        rr_a,
        rr_b
    );
    ok
}
