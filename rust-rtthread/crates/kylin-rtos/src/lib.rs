#![no_std]
#![allow(clippy::needless_range_loop)] // fixed task-table scans index parallel arrays
//! Small preemptive RTOS kernel for Cortex-M3.
//!
//! # Invariants
//! * Single core: scheduler/IPC metadata in `UnsafeCell` statics is mutated
//!   only with interrupts masked (`cortex_m::interrupt::free`) or from the
//!   SysTick/PendSV exception handlers themselves.
//! * Task stacks are static, 8-byte aligned, and grow downward on PSP.
//! * SysTick and PendSV share the lowest exception priority so a tick cannot
//!   preempt a context switch in progress.
//! * Task state is only changed by the scheduler, blocking primitives, or the
//!   mutex ownership-transfer path while interrupts are masked.

use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use cortex_m::interrupt;
use cortex_m::peripheral::syst::SystClkSource;
use cortex_m_rt::exception;

mod mutex;
mod sync;

pub use mutex::{Mutex, MutexGuard};
pub use sync::{EventGroup, MessageQueue, Semaphore};

#[cfg(feature = "selftest")]
pub const MAX_TASKS: usize = 15;
#[cfg(not(feature = "selftest"))]
pub const MAX_TASKS: usize = 6;
const STACK_GUARD_BYTES: usize = 32;
const STACK_FILL: u8 = 0xA5;
pub const TIME_SLICE_TICKS: u32 = 10;
const STACK_SIZE: usize = 3072;
const NO_TASK: i32 = -1;
/* Owner identifier used when a mutex is taken before the scheduler starts. */
const PRE_SCHED_OWNER: i32 = -2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TaskState {
    Unused,
    Ready,
    Running,
    Blocked,
}

#[derive(Clone, Copy)]
struct Task {
    name: &'static str,
    sp: u32,
    base_priority: u8,
    priority: u8,
    state: TaskState,
    wait_channel: u32,
    wait_mutex: u32,
    wait_owner: i32,
    wake_tick: u32,
    slice: u32,
    stamp: u32,
}

impl Task {
    const EMPTY: Task = Task {
        name: "",
        sp: 0,
        base_priority: 255,
        priority: 255,
        state: TaskState::Unused,
        wait_channel: 0,
        wait_mutex: 0,
        wait_owner: NO_TASK,
        wake_tick: u32::MAX,
        slice: TIME_SLICE_TICKS,
        stamp: 0,
    };
}

#[derive(Clone, Copy)]
pub struct TaskInfo {
    pub name: &'static str,
    pub priority: u8,
    pub base_priority: u8,
    pub state: u8,
    pub slice: u32,
    pub sp: u32,
    pub stack_used: u32,
    pub stack_free: u32,
    pub stack_overflow: bool,
}

impl TaskInfo {
    const EMPTY: TaskInfo = TaskInfo {
        name: "",
        priority: 255,
        base_priority: 255,
        state: 0,
        slice: 0,
        sp: 0,
        stack_used: 0,
        stack_free: 0,
        stack_overflow: false,
    };
}

#[derive(Clone, Copy)]
#[repr(align(8))]
struct Stack([u8; STACK_SIZE]);

struct TaskTable(UnsafeCell<[Task; MAX_TASKS]>);
unsafe impl Sync for TaskTable {}
static TASKS: TaskTable = TaskTable(UnsafeCell::new([Task::EMPTY; MAX_TASKS]));

struct StackTable(UnsafeCell<[Stack; MAX_TASKS]>);
unsafe impl Sync for StackTable {}
static STACKS: StackTable = StackTable(UnsafeCell::new([Stack([0; STACK_SIZE]); MAX_TASKS]));

#[repr(align(8))]
struct BootStackCell(UnsafeCell<[u8; 128]>);
unsafe impl Sync for BootStackCell {}
static BOOT_STACK: BootStackCell = BootStackCell(UnsafeCell::new([0; 128]));

static TICKS: AtomicU32 = AtomicU32::new(0);
static CURRENT: AtomicI32 = AtomicI32::new(NO_TASK);
static NEXT_TASK: AtomicI32 = AtomicI32::new(NO_TASK);
static NEXT_STAMP: AtomicU32 = AtomicU32::new(1);
/// Return the task table.
///
/// SAFETY: callers must hold a scheduler critical section (interrupts masked)
/// or run in a scheduler exception handler.
fn tasks_mut() -> &'static mut [Task; MAX_TASKS] {
    unsafe { &mut *TASKS.0.get() }
}

fn stack_base(slot: usize) -> *mut u8 {
    unsafe { (*STACKS.0.get())[slot].0.as_mut_ptr() }
}

fn set_pendsv() {
    unsafe {
        ptr::write_volatile(0xE000_ED04 as *mut u32, 1 << 28);
    }
}

/*
 * Pick the highest-priority Ready task. Lower numeric priority is higher
 * priority. The scan starts after the current task so equal-priority tasks are
 * selected round-robin.
 */
fn pick_next(ts: &[Task; MAX_TASKS], _current: i32) -> i32 {
    let mut best = NO_TASK;
    let mut best_prio = u8::MAX;
    let mut best_stamp = u32::MAX;
    for idx in 0..MAX_TASKS {
        let t = &ts[idx];
        if t.state == TaskState::Ready
            && (best < 0
                || t.priority < best_prio
                || (t.priority == best_prio && t.stamp < best_stamp))
        {
            best = idx as i32;
            best_prio = t.priority;
            best_stamp = t.stamp;
        }
    }
    best
}

/*
 * Recompute effective priorities from base priorities and the current mutex
 * wait-for graph. Transitive inheritance (C waits on B, B waits on A) is
 * handled by iterating until priorities stop changing.
 */
fn recompute_priorities(ts: &mut [Task; MAX_TASKS]) {
    for t in ts.iter_mut() {
        if t.state != TaskState::Unused {
            t.priority = t.base_priority;
        }
    }
    loop {
        let mut changed = false;
        for i in 0..MAX_TASKS {
            let waiter = &ts[i];
            if waiter.state == TaskState::Blocked && waiter.wait_mutex != 0 {
                let owner = waiter.wait_owner;
                if owner >= 0 && (owner as usize) < MAX_TASKS {
                    let oi = owner as usize;
                    if ts[oi].state != TaskState::Unused && waiter.priority < ts[oi].priority {
                        ts[oi].priority = waiter.priority;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
}

/*
 * If a Ready task has higher priority than the currently running task, make
 * it the next task and request a PendSV switch. Called after wakeups and
 * mutex operations.
 */
fn preempt_if_needed() {
    if CURRENT.load(Ordering::Relaxed) < 0 {
        return;
    }
    let switched = interrupt::free(|_| {
        let cur = CURRENT.load(Ordering::Relaxed);
        if cur < 0 || cur as usize >= MAX_TASKS {
            return false;
        }
        let ts = tasks_mut();
        let ci = cur as usize;
        if ts[ci].state != TaskState::Running {
            return false;
        }
        let best = pick_next(ts, cur);
        if best >= 0 && ts[best as usize].priority < ts[ci].priority {
            ts[ci].state = TaskState::Ready;
            ts[best as usize].state = TaskState::Running;
            NEXT_TASK.store(best, Ordering::Relaxed);
            set_pendsv();
            true
        } else {
            false
        }
    });
    if switched {
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
}

fn wake_one(channel: u32) {
    if channel == 0 {
        return;
    }
    let woke = interrupt::free(|_| {
        let ts = tasks_mut();
        let mut best = NO_TASK;
        let mut best_prio = u8::MAX;
        for i in 0..MAX_TASKS {
            let t = &mut ts[i];
            if t.state == TaskState::Blocked
                && t.wait_channel == channel
                && t.wait_mutex == 0
                && (best < 0 || t.priority < best_prio)
            {
                best = i as i32;
                best_prio = t.priority;
            }
        }
        if best >= 0 {
            let t = &mut ts[best as usize];
            t.state = TaskState::Ready;
            t.wait_channel = 0;
            t.wake_tick = u32::MAX;
            t.slice = TIME_SLICE_TICKS;
            true
        } else {
            false
        }
    });
    if woke {
        preempt_if_needed();
    }
}

fn wake_all(channel: u32) {
    if channel == 0 {
        return;
    }
    let woke = interrupt::free(|_| {
        let ts = tasks_mut();
        let mut any = false;
        for i in 0..MAX_TASKS {
            let t = &mut ts[i];
            if t.state == TaskState::Blocked && t.wait_channel == channel && t.wait_mutex == 0 {
                t.state = TaskState::Ready;
                t.wait_channel = 0;
                t.wake_tick = u32::MAX;
                t.slice = TIME_SLICE_TICKS;
                any = true;
            }
        }
        any
    });
    if woke {
        preempt_if_needed();
    }
}

fn block_current(channel: u32, timeout_ms: Option<u32>) {
    let deadline = match timeout_ms {
        Some(ms) => now_ms().wrapping_add(ms),
        None => u32::MAX,
    };
    interrupt::free(|_| {
        let cur = CURRENT.load(Ordering::Relaxed);
        if cur < 0 || cur as usize >= MAX_TASKS {
            return;
        }
        let ts = tasks_mut();
        let t = &mut ts[cur as usize];
        t.state = TaskState::Blocked;
        t.wait_channel = channel;
        t.wait_mutex = 0;
        t.wait_owner = NO_TASK;
        t.wake_tick = deadline;
    });
    schedule();
}

fn schedule() {
    if CURRENT.load(Ordering::Relaxed) < 0 {
        return;
    }
    let switched = interrupt::free(|_| {
        let cur = CURRENT.load(Ordering::Relaxed);
        if cur < 0 || cur as usize >= MAX_TASKS {
            return false;
        }
        let ts = tasks_mut();
        let was_running = ts[cur as usize].state == TaskState::Running;
        if was_running {
            ts[cur as usize].state = TaskState::Ready;
            ts[cur as usize].slice = TIME_SLICE_TICKS;
        }
        let next = pick_next(ts, cur);
        if next < 0 {
            if was_running {
                ts[cur as usize].state = TaskState::Running;
            }
            return false;
        }
        if next == cur {
            ts[cur as usize].state = TaskState::Running;
            if was_running {
                ts[cur as usize].slice = TIME_SLICE_TICKS;
            }
            return false;
        }
        ts[next as usize].state = TaskState::Running;
        NEXT_TASK.store(next, Ordering::Relaxed);
        set_pendsv();
        true
    });
    if switched {
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
}

/// Build the initial exception/software frame for a fresh task stack.
///
/// SAFETY: `slot` must be in range and unused; caller must have interrupts
/// masked while publishing the resulting stack pointer into the TCB.
unsafe fn init_stack(slot: usize, entry: extern "C" fn(usize) -> !, arg: usize) -> u32 {
    let base = stack_base(slot) as usize;
    /* Fill the unused stack area with a known pattern so task_info() can
    report high-water stack usage and detect guard-area overflow. */
    ptr::write_bytes(base as *mut u8, STACK_FILL, STACK_SIZE);
    let mut sp = (base + STACK_SIZE) & !7usize;
    sp -= 32; /* hardware exception frame: r0-r3, r12, lr, pc, xpsr */
    let frame = sp as *mut u32;
    frame.add(0).write(arg as u32); /* r0 */
    frame.add(1).write(0); /* r1 */
    frame.add(2).write(0); /* r2 */
    frame.add(3).write(0); /* r3 */
    frame.add(4).write(0); /* r12 */
    frame.add(5).write(task_exit as *const () as usize as u32); /* lr */
    frame.add(6).write(entry as usize as u32); /* pc */
    frame.add(7).write(0x0100_0000); /* xpsr, Thumb state */
    sp -= 32; /* software frame: r4-r11 */
    let sw = sp as *mut u32;
    for i in 0..8 {
        sw.add(i).write(0);
    }
    sp as u32
}

extern "C" fn task_exit() -> ! {
    loop {
        interrupt::free(|_| {
            let cur = CURRENT.load(Ordering::Relaxed);
            if cur >= 0 && (cur as usize) < MAX_TASKS {
                let ts = tasks_mut();
                let t = &mut ts[cur as usize];
                t.state = TaskState::Blocked;
                t.wait_channel = 0;
                t.wait_mutex = 0;
                t.wait_owner = NO_TASK;
                t.wake_tick = u32::MAX;
                recompute_priorities(ts);
            }
        });
        schedule();
    }
}

extern "C" fn idle_entry(_arg: usize) -> ! {
    loop {
        cortex_m::asm::wfi();
        yield_now();
    }
}

pub fn init(syst: &mut cortex_m::peripheral::SYST) {
    unsafe {
        /*
         * SysTick and PendSV share the lowest exception priority. That lets
         * SysTick preempt Thread mode tasks but prevents it from interrupting a
         * PendSV context switch in progress. PendSV has the lower exception
         * number, so a simultaneous PendSV/SysTick request is resolved by
         * finishing the mode switch first.
         */
        ptr::write_volatile(0xE000_ED20 as *mut u32, (0xF0u32 << 16) | (0xF0u32 << 24));
        syst.set_clock_source(SystClkSource::Core);
        syst.set_reload(71_999);
        syst.clear_current();
        syst.enable_interrupt();
        syst.enable_counter();
    }
}

pub fn spawn(
    name: &'static str,
    priority: u8,
    entry: extern "C" fn(usize) -> !,
    arg: usize,
) -> bool {
    let ok = interrupt::free(|_| {
        let ts = tasks_mut();
        for i in 0..MAX_TASKS {
            if ts[i].state == TaskState::Unused {
                let t = &mut ts[i];
                t.name = name;
                t.base_priority = priority;
                t.priority = priority;
                t.state = TaskState::Ready;
                t.wait_channel = 0;
                t.wait_mutex = 0;
                t.wait_owner = NO_TASK;
                t.wake_tick = u32::MAX;
                t.slice = TIME_SLICE_TICKS;
                t.sp = unsafe { init_stack(i, entry, arg) };
                return true;
            }
        }
        false
    });
    if ok {
        preempt_if_needed();
    }
    ok
}

pub fn start() -> ! {
    let _ = spawn("idle", 255, idle_entry, 0);
    let first = interrupt::free(|_| {
        let ts = tasks_mut();
        let next = pick_next(ts, NO_TASK);
        if next >= 0 {
            ts[next as usize].state = TaskState::Running;
            ts[next as usize].slice = TIME_SLICE_TICKS;
            NEXT_TASK.store(next, Ordering::Relaxed);
        }
        next
    });
    if first < 0 {
        loop {
            cortex_m::asm::wfi();
        }
    }
    unsafe {
        let psp = (BOOT_STACK.0.get() as usize + 128 - 64) as u32;
        core::arch::asm!("msr psp, {0}", in(reg) psp, options(nostack, preserves_flags));
        set_pendsv();
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
    loop {
        cortex_m::asm::wfi();
    }
}

#[exception]
fn SysTick() {
    let now = TICKS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let ts = tasks_mut();

    let mut woke_any = false;
    for i in 0..MAX_TASKS {
        let t = &mut ts[i];
        if t.state == TaskState::Blocked
            && t.wake_tick != u32::MAX
            && now.wrapping_sub(t.wake_tick) as i32 >= 0
        {
            t.state = TaskState::Ready;
            t.wait_channel = 0;
            t.wake_tick = u32::MAX;
            t.slice = TIME_SLICE_TICKS;
            woke_any = true;
        }
    }
    if woke_any {
        recompute_priorities(ts);
    }

    let cur = CURRENT.load(Ordering::Relaxed);
    if cur < 0 || cur as usize >= MAX_TASKS {
        return;
    }
    let ci = cur as usize;
    if ts[ci].state != TaskState::Running {
        return;
    }

    /* A higher-priority task became ready (for example via timer wakeup). */
    let best = pick_next(ts, cur);
    if best >= 0 && ts[best as usize].priority < ts[ci].priority {
        ts[ci].state = TaskState::Ready;
        ts[best as usize].state = TaskState::Running;
        NEXT_TASK.store(best, Ordering::Relaxed);
        set_pendsv();
        return;
    }

    if ts[ci].slice > 0 {
        ts[ci].slice -= 1;
    }
    if ts[ci].slice == 0 {
        ts[ci].slice = TIME_SLICE_TICKS;
        ts[ci].state = TaskState::Ready;
        let next = pick_next(ts, cur);
        if next >= 0 && next != cur {
            ts[next as usize].state = TaskState::Running;
            NEXT_TASK.store(next, Ordering::Relaxed);
            set_pendsv();
        } else {
            ts[ci].state = TaskState::Running;
        }
    }
}

global_asm!(
    ".syntax unified",
    ".thumb",
    ".global PendSV",
    ".thumb_func",
    "PendSV:",
    "mrs r0, psp",
    "stmdb r0!, {{r4-r11}}",
    "bl pendsv_switch",
    "ldmia r0!, {{r4-r11}}",
    "msr psp, r0",
    "ldr lr, =0xFFFFFFFD",
    "bx lr",
);

/// PendSV body: save the outgoing PSP and return the incoming task's PSP.
///
/// # Safety
/// Invoked only from the PendSV handler with `old_psp` pointing at the
/// outgoing task's saved r4-r11 frame on PSP.
#[no_mangle]
pub unsafe extern "C" fn pendsv_switch(old_psp: u32) -> u32 {
    let mut result = old_psp;
    interrupt::free(|_| {
        let ts = tasks_mut();
        let prev = CURRENT.load(Ordering::Relaxed);
        if prev >= 0 && (prev as usize) < MAX_TASKS {
            ts[prev as usize].sp = old_psp;
        }
        let mut next = NEXT_TASK.load(Ordering::Relaxed);
        NEXT_TASK.store(NO_TASK, Ordering::Relaxed);
        if next < 0 || next as usize >= MAX_TASKS {
            next = pick_next(ts, prev);
        }
        if next < 0 {
            if prev >= 0 && (prev as usize) < MAX_TASKS {
                ts[prev as usize].state = TaskState::Running;
                result = old_psp;
            }
            return;
        }
        CURRENT.store(next, Ordering::Relaxed);
        let t = &mut ts[next as usize];
        t.state = TaskState::Running;
        if t.slice == 0 {
            t.slice = TIME_SLICE_TICKS;
        }
        t.stamp = NEXT_STAMP.fetch_add(1, Ordering::Relaxed);
        result = t.sp;
    });
    result
}

#[inline]
pub fn now_ms() -> u32 {
    TICKS.load(Ordering::Relaxed)
}

/// Caller must hold a scheduler critical section (interrupts masked).
fn any_stack_overflow_raw() -> bool {
    let ts = tasks_mut();
    for i in 0..MAX_TASKS {
        if ts[i].state != TaskState::Unused {
            let base = stack_base(i) as *const u8;
            for off in 0..STACK_GUARD_BYTES {
                // SAFETY: `base + off` is inside the static task stack.
                if unsafe { *base.add(off) } != STACK_FILL {
                    return true;
                }
            }
        }
    }
    false
}

/// Check whether any active task has touched its 32-byte stack guard area.
/// The supervisor polls this and stops feeding the watchdog on overflow.
pub fn any_stack_overflow() -> bool {
    interrupt::free(|_| any_stack_overflow_raw())
}

/// Test-only helper: briefly corrupt and restore one active task's guard byte
/// to verify overflow detection without leaving a persistent fault flag.
#[cfg(feature = "selftest")]
pub fn selftest_guard_roundtrip() -> bool {
    interrupt::free(|_| {
        let slot = {
            let ts = tasks_mut();
            let mut found = None;
            for i in 0..MAX_TASKS {
                if ts[i].state != TaskState::Unused {
                    found = Some(i);
                    break;
                }
            }
            found
        };
        let Some(slot) = slot else {
            return false;
        };
        let base = stack_base(slot);
        // SAFETY: the guard byte is inside the static stack and interrupts are
        // masked; it is restored before this function returns.
        unsafe {
            let original = *base;
            if original != STACK_FILL {
                return false;
            }
            *base = original ^ 0x5A;
            let detected = any_stack_overflow_raw();
            *base = original;
            let cleared = !any_stack_overflow_raw();
            detected && cleared
        }
    })
}

pub fn task_info() -> [TaskInfo; MAX_TASKS] {
    interrupt::free(|_| {
        let ts = tasks_mut();
        let mut out = [TaskInfo::EMPTY; MAX_TASKS];
        for i in 0..MAX_TASKS {
            let t = &ts[i];
            let state = match t.state {
                TaskState::Unused => 0,
                TaskState::Ready => 1,
                TaskState::Running => 2,
                TaskState::Blocked => 3,
            };
            let (stack_used, stack_free, stack_overflow) = if t.state == TaskState::Unused {
                (0, STACK_SIZE as u32, false)
            } else {
                let base = stack_base(i) as *const u8;
                let mut free = 0usize;
                /* Stacks grow downward: untouched bytes at the low end still
                contain STACK_FILL. The first non-fill byte marks the deepest
                stack use. */
                while free < STACK_SIZE && unsafe { *base.add(free) } == STACK_FILL {
                    free += 1;
                }
                (
                    (STACK_SIZE - free) as u32,
                    free as u32,
                    free < STACK_GUARD_BYTES,
                )
            };
            out[i] = TaskInfo {
                name: t.name,
                priority: t.priority,
                base_priority: t.base_priority,
                state,
                slice: t.slice,
                sp: t.sp,
                stack_used,
                stack_free,
                stack_overflow,
            };
        }
        out
    })
}

#[inline]
pub fn elapsed_ms(start: u32) -> u32 {
    now_ms().wrapping_sub(start)
}

pub fn yield_now() {
    schedule();
}

pub fn sleep_ms(ms: u32) {
    if ms == 0 {
        yield_now();
        return;
    }
    let deadline = now_ms().wrapping_add(ms);
    loop {
        if now_ms().wrapping_sub(deadline) as i32 >= 0 {
            return;
        }
        if CURRENT.load(Ordering::Relaxed) < 0 {
            cortex_m::asm::wfi();
            continue;
        }
        let rem = deadline.wrapping_sub(now_ms());
        if rem == 0 {
            return;
        }
        block_current(0, Some(rem));
    }
}
