#![no_std]

use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use cortex_m::interrupt;
use cortex_m::peripheral::syst::SystClkSource;
use cortex_m_rt::exception;

pub const MAX_TASKS: usize = 8;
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
}

impl TaskInfo {
    const EMPTY: TaskInfo = TaskInfo {
        name: "",
        priority: 255,
        base_priority: 255,
        state: 0,
        slice: 0,
        sp: 0,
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
fn pick_next(ts: &[Task; MAX_TASKS], current: i32) -> i32 {
    let start = if current >= 0 {
        ((current as usize) + 1) % MAX_TASKS
    } else {
        0
    };
    let mut best = NO_TASK;
    let mut best_prio = u8::MAX;
    for off in 0..MAX_TASKS {
        let idx = (start + off) % MAX_TASKS;
        let t = &ts[idx];
        if t.state == TaskState::Ready && (best < 0 || t.priority < best_prio) {
            best = idx as i32;
            best_prio = t.priority;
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

unsafe fn init_stack(slot: usize, entry: extern "C" fn(usize) -> !, arg: usize) -> u32 {
    let base = stack_base(slot) as usize;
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

pub fn spawn(name: &'static str, priority: u8, entry: extern "C" fn(usize) -> !, arg: usize) -> bool {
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
        if t.state == TaskState::Blocked && t.wake_tick != u32::MAX {
            if now.wrapping_sub(t.wake_tick) as i32 >= 0 {
                t.state = TaskState::Ready;
                t.wait_channel = 0;
                t.wake_tick = u32::MAX;
                woke_any = true;
            }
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
        t.slice = TIME_SLICE_TICKS;
        result = t.sp;
    });
    result
}

#[inline]
pub fn now_ms() -> u32 {
    TICKS.load(Ordering::Relaxed)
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
            out[i] = TaskInfo {
                name: t.name,
                priority: t.priority,
                base_priority: t.base_priority,
                state,
                slice: t.slice,
                sp: t.sp,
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

pub struct Semaphore {
    count: UnsafeCell<u32>,
}

unsafe impl Sync for Semaphore {}

impl Semaphore {
    pub const fn new(count: u32) -> Self {
        Semaphore {
            count: UnsafeCell::new(count),
        }
    }

    fn id(&self) -> u32 {
        self as *const _ as u32
    }

    pub fn post(&self) {
        interrupt::free(|_| unsafe {
            let c = &mut *self.count.get();
            *c = c.saturating_add(1);
        });
        wake_one(self.id());
    }

    pub fn take(&self, timeout_ms: Option<u32>) -> bool {
        let deadline = timeout_ms.map(|ms| now_ms().wrapping_add(ms));
        loop {
            let got = interrupt::free(|_| unsafe {
                let c = &mut *self.count.get();
                if *c > 0 {
                    *c -= 1;
                    true
                } else {
                    false
                }
            });
            if got {
                return true;
            }
            let block_ms = match deadline {
                Some(d) => {
                    let now = now_ms();
                    if now.wrapping_sub(d) as i32 >= 0 {
                        return false;
                    }
                    Some(d.wrapping_sub(now))
                }
                None => None,
            };
            if timeout_ms.is_none() && CURRENT.load(Ordering::Relaxed) < 0 {
                return false;
            }
            block_current(self.id(), block_ms);
        }
    }
}

struct QueueState<T: Copy, const N: usize> {
    items: [Option<T>; N],
    head: usize,
    len: usize,
}

pub struct MessageQueue<T: Copy, const N: usize> {
    state: UnsafeCell<QueueState<T, N>>,
}

unsafe impl<T: Copy, const N: usize> Sync for MessageQueue<T, N> {}

impl<T: Copy, const N: usize> MessageQueue<T, N> {
    pub const fn new() -> Self {
        MessageQueue {
            state: UnsafeCell::new(QueueState {
                items: [None; N],
                head: 0,
                len: 0,
            }),
        }
    }

    fn id(&self) -> u32 {
        self as *const _ as u32
    }

    pub fn push(&self, item: T, timeout_ms: Option<u32>) -> bool {
        let deadline = timeout_ms.map(|ms| now_ms().wrapping_add(ms));
        loop {
            let pushed = interrupt::free(|_| unsafe {
                let s = &mut *self.state.get();
                if s.len < N {
                    let idx = (s.head + s.len) % N;
                    s.items[idx] = Some(item);
                    s.len += 1;
                    true
                } else {
                    false
                }
            });
            if pushed {
                wake_one(self.id());
                return true;
            }
            let block_ms = match deadline {
                Some(d) => {
                    let now = now_ms();
                    if now.wrapping_sub(d) as i32 >= 0 {
                        return false;
                    }
                    Some(d.wrapping_sub(now))
                }
                None => None,
            };
            if timeout_ms.is_none() && CURRENT.load(Ordering::Relaxed) < 0 {
                return false;
            }
            block_current(self.id(), block_ms);
        }
    }

    pub fn pop(&self, timeout_ms: Option<u32>) -> Option<T> {
        let deadline = timeout_ms.map(|ms| now_ms().wrapping_add(ms));
        loop {
            let got = interrupt::free(|_| unsafe {
                let s = &mut *self.state.get();
                if s.len > 0 {
                    let idx = s.head;
                    let item = s.items[idx].take();
                    s.head = (s.head + 1) % N;
                    s.len -= 1;
                    item
                } else {
                    None
                }
            });
            if got.is_some() {
                wake_one(self.id());
                return got;
            }
            let block_ms = match deadline {
                Some(d) => {
                    let now = now_ms();
                    if now.wrapping_sub(d) as i32 >= 0 {
                        return None;
                    }
                    Some(d.wrapping_sub(now))
                }
                None => None,
            };
            if timeout_ms.is_none() && CURRENT.load(Ordering::Relaxed) < 0 {
                return None;
            }
            block_current(self.id(), block_ms);
        }
    }
}

pub struct EventGroup {
    bits: UnsafeCell<u32>,
}

unsafe impl Sync for EventGroup {}

impl EventGroup {
    pub const fn new() -> Self {
        EventGroup {
            bits: UnsafeCell::new(0),
        }
    }

    fn id(&self) -> u32 {
        self as *const _ as u32
    }

    pub fn set(&self, mask: u32) {
        interrupt::free(|_| unsafe {
            let b = &mut *self.bits.get();
            *b |= mask;
        });
        wake_all(self.id());
    }

    pub fn clear(&self, mask: u32) {
        interrupt::free(|_| unsafe {
            let b = &mut *self.bits.get();
            *b &= !mask;
        });
    }

    pub fn wait(&self, mask: u32, clear: bool, timeout_ms: Option<u32>) -> u32 {
        if mask == 0 {
            return 0;
        }
        let deadline = timeout_ms.map(|ms| now_ms().wrapping_add(ms));
        loop {
            let got = interrupt::free(|_| unsafe {
                let b = &mut *self.bits.get();
                if (*b & mask) == mask {
                    let r = *b & mask;
                    if clear {
                        *b &= !mask;
                    }
                    Some(r)
                } else {
                    None
                }
            });
            if let Some(r) = got {
                return r;
            }
            let block_ms = match deadline {
                Some(d) => {
                    let now = now_ms();
                    if now.wrapping_sub(d) as i32 >= 0 {
                        return 0;
                    }
                    Some(d.wrapping_sub(now))
                }
                None => None,
            };
            if timeout_ms.is_none() && CURRENT.load(Ordering::Relaxed) < 0 {
                return 0;
            }
            block_current(self.id(), block_ms);
        }
    }
}

enum LockStep {
    Acquired,
    Blocked,
    Timeout,
}

pub struct Mutex<T> {
    owner: UnsafeCell<i32>,
    hold: UnsafeCell<u32>,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(data: T) -> Self {
        Mutex {
            owner: UnsafeCell::new(NO_TASK),
            hold: UnsafeCell::new(0),
            data: UnsafeCell::new(data),
        }
    }

    fn id(&self) -> u32 {
        self as *const _ as u32
    }

    pub fn lock(&self) -> MutexGuard<'_, T> {
        match self.lock_internal(None) {
            Some(g) => g,
            None => panic!("mutex lock failed"),
        }
    }

    pub fn lock_timeout(&self, ms: u32) -> Option<MutexGuard<'_, T>> {
        self.lock_internal(Some(ms))
    }

    fn lock_internal(&self, timeout_ms: Option<u32>) -> Option<MutexGuard<'_, T>> {
        let id = self.id();
        let deadline = timeout_ms.map(|ms| now_ms().wrapping_add(ms));
        loop {
            let step = interrupt::free(|_| unsafe {
                let cur = CURRENT.load(Ordering::Relaxed);
                let owner_id = if cur < 0 { PRE_SCHED_OWNER } else { cur };
                let owner = &mut *self.owner.get();
                let hold = &mut *self.hold.get();

                if *hold == 0 {
                    *owner = owner_id;
                    *hold = 1;
                    return LockStep::Acquired;
                }
                if *owner == owner_id {
                    *hold = hold.saturating_add(1);
                    return LockStep::Acquired;
                }
                if cur < 0 || cur as usize >= MAX_TASKS {
                    return LockStep::Timeout;
                }
                if let Some(d) = deadline {
                    if now_ms().wrapping_sub(d) as i32 >= 0 {
                        return LockStep::Timeout;
                    }
                }

                let ts = tasks_mut();
                let t = &mut ts[cur as usize];
                t.state = TaskState::Blocked;
                t.wait_channel = id;
                t.wait_mutex = id;
                t.wait_owner = *owner;
                t.wake_tick = deadline.unwrap_or(u32::MAX);
                recompute_priorities(ts);
                LockStep::Blocked
            });

            match step {
                LockStep::Acquired => return Some(MutexGuard { lock: self }),
                LockStep::Timeout => return None,
                LockStep::Blocked => {
                    schedule();
                    let cur = CURRENT.load(Ordering::Relaxed);
                    let (ours, expired) = interrupt::free(|_| unsafe {
                        let owner = *self.owner.get();
                        let ours = cur >= 0 && owner == cur;
                        let mut expired = false;
                        if !ours {
                            expired = match deadline {
                                Some(d) => now_ms().wrapping_sub(d) as i32 >= 0,
                                None => false,
                            };
                            if expired {
                                let ts = tasks_mut();
                                if cur >= 0 && (cur as usize) < MAX_TASKS {
                                    let t = &mut ts[cur as usize];
                                    if t.wait_mutex == id {
                                        t.wait_mutex = 0;
                                        t.wait_owner = NO_TASK;
                                    }
                                    t.wait_channel = 0;
                                    t.wake_tick = u32::MAX;
                                }
                                recompute_priorities(ts);
                            }
                        }
                        (ours, expired)
                    });
                    if ours {
                        return Some(MutexGuard { lock: self });
                    }
                    if expired {
                        return None;
                    }
                }
            }
        }
    }

    fn unlock(&self) {
        let id = self.id();
        let released = interrupt::free(|_| unsafe {
            let cur = CURRENT.load(Ordering::Relaxed);
            let owner_id = if cur < 0 { PRE_SCHED_OWNER } else { cur };
            let owner = &mut *self.owner.get();
            let hold = &mut *self.hold.get();
            if *owner != owner_id || *hold == 0 {
                return false;
            }
            if *hold > 1 {
                *hold -= 1;
                return false;
            }
            *hold = 0;
            if cur < 0 {
                *owner = NO_TASK;
                return false;
            }

            let ts = tasks_mut();
            let mut best = NO_TASK;
            let mut best_prio = u8::MAX;
            for i in 0..MAX_TASKS {
                let t = &ts[i];
                if t.state == TaskState::Blocked
                    && t.wait_mutex == id
                    && (best < 0 || t.priority < best_prio)
                {
                    best = i as i32;
                    best_prio = t.priority;
                }
            }
            if best >= 0 {
                *owner = best;
                *hold = 1;
                let w = &mut ts[best as usize];
                w.state = TaskState::Ready;
                w.wait_channel = 0;
                w.wait_mutex = 0;
                w.wait_owner = NO_TASK;
                w.wake_tick = u32::MAX;
                for i in 0..MAX_TASKS {
                    if i as i32 != best {
                        let t = &mut ts[i];
                        if t.state == TaskState::Blocked && t.wait_mutex == id {
                            t.wait_owner = best;
                        }
                    }
                }
            } else {
                *owner = NO_TASK;
            }
            recompute_priorities(ts);
            true
        });
        if released {
            preempt_if_needed();
        }
    }
}

pub struct MutexGuard<'a, T> {
    lock: &'a Mutex<T>,
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.unlock();
    }
}
