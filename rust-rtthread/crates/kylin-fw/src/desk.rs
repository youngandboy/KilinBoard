use crate::hw;
use crate::time;

pub const FOCUS_S: u16 = 25 * 60;
pub const BREAK_S: u16 = 5 * 60;
pub const LONG_BREAK_S: u16 = 15 * 60;
pub const SIT_WARN_S: u16 = 30 * 60;
pub const SIT_ALERT_S: u16 = 45 * 60;
pub const MOTION_MG: i32 = 80;

pub const LED_ALL: u8 = 0x0F;
pub const LED_RED: u8 = 1 << 0;
pub const LED_GREEN: u8 = 1 << 1;
pub const LED_YELLOW: u8 = 1 << 2;
pub const LED_BLUE: u8 = 1 << 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DeskMode {
    Environment = 0,
    Pomodoro = 1,
    Sedentary = 2,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PomodoroPhase {
    Idle = 0,
    Focus = 1,
    Paused = 2,
    Break = 3,
    LongBreak = 4,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Comfort {
    Unknown = 0,
    Ok = 1,
    Hot = 2,
    Cold = 3,
    Dry = 4,
    Humid = 5,
}

#[derive(Clone, Copy)]
pub struct DeskStatus {
    pub mode: u8,
    pub phase: u8,
    pub mute: bool,
    pub focus_done: u8,
    pub sit_alert: bool,
    pub remain_s: u16,
    pub sit_s: u16,
    pub comfort: u8,
}

pub struct Desk {
    mode: DeskMode,
    phase: PomodoroPhase,
    resume_phase: PomodoroPhase,
    running: bool,
    mute: bool,
    focus_done: u8,
    remain_s: u16,
    sit_s: u16,
    sit_alert: bool,
    comfort: Comfort,
    focus_s: u16,
    break_s: u16,
    long_s: u16,
    sit_warn_s: u16,
    sit_alert_s: u16,
    phase_end: u32,
    last_motion: u32,
    mode_flash_start: u32,
    mode_flash_until: u32,
    last_x: i16,
    last_y: i16,
    last_z: i16,
    have_accel: bool,
    beep_pattern: &'static [u16],
    beep_index: usize,
    beep_active: bool,
    beep_next: u32,
    raw_beep_active: bool,
    raw_beep_until: u32,
}

const BEEP_SHORT: &[u16] = &[120, 0];
const BEEP_DOUBLE: &[u16] = &[100, 100, 100, 0];
const BEEP_TRIPLE: &[u16] = &[100, 100, 100, 100, 100, 0];
const BEEP_ALERT: &[u16] = &[300, 200, 300, 200, 300, 0];

impl Desk {
    pub fn new() -> Self {
        let now = time::now_ms();
        Desk {
            mode: DeskMode::Environment,
            phase: PomodoroPhase::Idle,
            resume_phase: PomodoroPhase::Idle,
            running: false,
            mute: true,
            focus_done: 0,
            remain_s: FOCUS_S,
            sit_s: 0,
            sit_alert: false,
            comfort: Comfort::Unknown,
            focus_s: FOCUS_S,
            break_s: BREAK_S,
            long_s: LONG_BREAK_S,
            sit_warn_s: SIT_WARN_S,
            sit_alert_s: SIT_ALERT_S,
            phase_end: now,
            last_motion: now,
            mode_flash_start: 0,
            mode_flash_until: 0,
            last_x: 0,
            last_y: 0,
            last_z: 0,
            have_accel: false,
            beep_pattern: BEEP_SHORT,
            beep_index: 0,
            beep_active: false,
            beep_next: 0,
            raw_beep_active: false,
            raw_beep_until: 0,
        }
    }

    pub fn beep_stop(&mut self) {
        unsafe {
            hw::buzzer_off();
        }
        self.beep_active = false;
        self.beep_index = 0;
        self.raw_beep_active = false;
        self.raw_beep_until = 0;
    }

    /* Explicit beep command (web beep button / shell beep), independent of mute. */
    pub fn beep_raw(&mut self, ms: u32) {
        let ms = ms.clamp(1, 5000);
        let now = time::now_ms();
        self.beep_stop();
        self.raw_beep_active = true;
        self.raw_beep_until = now.wrapping_add(ms);
        unsafe {
            hw::buzzer_on();
        }
    }

    fn beep_start(&mut self, pattern: &'static [u16]) {
        if self.mute || self.raw_beep_active {
            return;
        }
        self.beep_pattern = pattern;
        self.beep_index = 0;
        self.beep_active = true;
        self.beep_next = time::now_ms();
    }

    fn beep_tick(&mut self, now: u32) {
        if self.raw_beep_active {
            if (now.wrapping_sub(self.raw_beep_until) as i32) >= 0 {
                unsafe {
                    hw::buzzer_off();
                }
                self.raw_beep_active = false;
            }
            return;
        }
        if !self.beep_active {
            return;
        }
        if (now.wrapping_sub(self.beep_next) as i32) < 0 {
            return;
        }
        if self.beep_index >= self.beep_pattern.len() || self.beep_pattern[self.beep_index] == 0 {
            self.beep_stop();
            return;
        }
        if (self.beep_index & 1) == 0 {
            unsafe {
                hw::buzzer_on();
            }
        } else {
            unsafe {
                hw::buzzer_off();
            }
        }
        self.beep_next = now + self.beep_pattern[self.beep_index] as u32;
        self.beep_index += 1;
    }

    fn set_flash(&mut self, now: u32) {
        self.mode_flash_start = now;
        self.mode_flash_until = now + 600;
    }

    fn reset_pomo(&mut self, now: u32) {
        self.phase = PomodoroPhase::Idle;
        self.resume_phase = PomodoroPhase::Idle;
        self.running = false;
        self.remain_s = self.focus_s;
        self.phase_end = now;
    }

    fn set_phase(&mut self, phase: PomodoroPhase, seconds: u16, now: u32) {
        self.phase = phase;
        self.remain_s = seconds;
        self.running = true;
        self.phase_end = now + seconds as u32 * 1000;
    }

    pub fn start_pomo(&mut self, now: u32) {
        if self.phase == PomodoroPhase::Paused {
            self.phase = self.resume_phase;
            self.running = true;
            self.phase_end = now + self.remain_s as u32 * 1000;
            self.beep_start(BEEP_SHORT);
        } else if self.phase == PomodoroPhase::Idle {
            self.set_phase(PomodoroPhase::Focus, self.focus_s, now);
            self.beep_start(BEEP_SHORT);
        }
    }

    fn pause_pomo(&mut self, now: u32) {
        if !self.running {
            return;
        }
        if matches!(
            self.phase,
            PomodoroPhase::Focus | PomodoroPhase::Break | PomodoroPhase::LongBreak
        ) {
            let remain = self.phase_end.saturating_sub(now).saturating_add(999) / 1000;
            self.remain_s = remain as u16;
            self.resume_phase = self.phase;
            self.phase = PomodoroPhase::Paused;
            self.running = false;
            self.beep_start(BEEP_DOUBLE);
        }
    }

    fn finish_phase(&mut self, now: u32) {
        match self.phase {
            PomodoroPhase::Focus => {
                self.focus_done = self.focus_done.saturating_add(1);
                self.beep_start(BEEP_TRIPLE);
                if self.focus_done.is_multiple_of(4) {
                    self.set_phase(PomodoroPhase::LongBreak, self.long_s, now);
                } else {
                    self.set_phase(PomodoroPhase::Break, self.break_s, now);
                }
            }
            PomodoroPhase::Break | PomodoroPhase::LongBreak => {
                self.beep_start(BEEP_DOUBLE);
                self.reset_pomo(now);
            }
            _ => {}
        }
    }

    fn set_mode(&mut self, mode: DeskMode, now: u32) {
        self.beep_stop();
        self.mode = mode;
        self.set_flash(now);
        match mode {
            DeskMode::Pomodoro => {
                self.focus_done = 0;
                self.reset_pomo(now);
            }
            DeskMode::Sedentary => {
                self.last_motion = now;
                self.sit_s = 0;
                self.sit_alert = false;
                self.have_accel = false;
            }
            DeskMode::Environment => {
                self.running = false;
                self.phase = PomodoroPhase::Idle;
                self.remain_s = self.focus_s;
                self.sit_s = 0;
                self.sit_alert = false;
                self.have_accel = false;
            }
        }
    }

    pub fn on_key(&mut self, id: u8, pressed: bool) {
        if !pressed {
            return;
        }
        let now = time::now_ms();
        match id {
            0 => match self.mode {
                DeskMode::Pomodoro => {
                    if self.running {
                        self.pause_pomo(now);
                    } else {
                        self.start_pomo(now);
                    }
                }
                DeskMode::Sedentary => {
                    self.beep_stop();
                    self.last_motion = now;
                    self.sit_alert = false;
                }
                DeskMode::Environment => {}
            },
            1 => match self.mode {
                DeskMode::Pomodoro => {
                    self.beep_stop();
                    self.reset_pomo(now);
                }
                DeskMode::Sedentary => {
                    self.beep_stop();
                    self.last_motion = now;
                    self.sit_alert = false;
                }
                DeskMode::Environment => {}
            },
            2 => {
                let next = match self.mode {
                    DeskMode::Environment => DeskMode::Pomodoro,
                    DeskMode::Pomodoro => DeskMode::Sedentary,
                    DeskMode::Sedentary => DeskMode::Environment,
                };
                self.set_mode(next, now);
            }
            3 => {
                self.mute = !self.mute;
                if self.mute {
                    self.beep_stop();
                } else {
                    self.beep_start(BEEP_SHORT);
                }
            }
            _ => {}
        }
    }

    pub fn command(&mut self, action: &str, value: i32) -> bool {
        let now = time::now_ms();
        match action {
            "mode" => {
                let mode = match value {
                    0 => DeskMode::Environment,
                    1 => DeskMode::Pomodoro,
                    2 => DeskMode::Sedentary,
                    _ => return false,
                };
                self.set_mode(mode, now);
            }
            "start" => {
                if self.mode != DeskMode::Pomodoro {
                    self.set_mode(DeskMode::Pomodoro, now);
                }
                self.start_pomo(now);
            }
            "pause" => self.pause_pomo(now),
            "reset" => {
                self.beep_stop();
                if self.mode == DeskMode::Pomodoro {
                    self.reset_pomo(now);
                } else if self.mode == DeskMode::Sedentary {
                    self.last_motion = now;
                    self.sit_alert = false;
                }
            }
            "mute" => {
                self.mute = value != 0;
                if self.mute {
                    self.beep_stop();
                }
            }
            "ack" => {
                self.beep_stop();
                self.last_motion = now;
                self.sit_alert = false;
            }
            "beep" => self.beep_start(BEEP_SHORT),
            _ => return false,
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn process_sensor(
        &mut self,
        temp_x10: i16,
        humi_x10: u16,
        ax: i16,
        ay: i16,
        az: i16,
        valid: u8,
        now: u32,
    ) {
        if (valid & 0x03) != 0x03 {
            self.comfort = Comfort::Unknown;
        } else if temp_x10 > 280 {
            self.comfort = Comfort::Hot;
        } else if temp_x10 < 200 {
            self.comfort = Comfort::Cold;
        } else if humi_x10 < 400 {
            self.comfort = Comfort::Dry;
        } else if humi_x10 > 650 {
            self.comfort = Comfort::Humid;
        } else {
            self.comfort = Comfort::Ok;
        }

        if (valid & 0x04) == 0 {
            self.have_accel = false;
            self.last_motion = now;
            self.sit_alert = false;
            return;
        }
        if !self.have_accel {
            self.have_accel = true;
            self.last_x = ax;
            self.last_y = ay;
            self.last_z = az;
            return;
        }
        let dx = (ax as i32 - self.last_x as i32).abs();
        let dy = (ay as i32 - self.last_y as i32).abs();
        let dz = (az as i32 - self.last_z as i32).abs();
        if dx + dy + dz >= MOTION_MG {
            if self.sit_alert {
                self.beep_stop();
            }
            self.last_motion = now;
            self.sit_alert = false;
        }
        self.last_x = ax;
        self.last_y = ay;
        self.last_z = az;
    }

    pub fn tick(&mut self, now: u32) {
        if self.mode == DeskMode::Pomodoro && self.running {
            if (now.wrapping_sub(self.phase_end) as i32) >= 0 {
                self.finish_phase(now);
            } else {
                self.remain_s = ((self.phase_end - now).saturating_add(999) / 1000) as u16;
            }
        }
        if self.mode == DeskMode::Sedentary {
            self.sit_s = ((now.wrapping_sub(self.last_motion)) / 1000) as u16;
            if !self.sit_alert && self.sit_s >= self.sit_alert_s {
                self.sit_alert = true;
                self.beep_start(BEEP_ALERT);
            }
        }
        self.beep_tick(now);
    }

    pub fn led_mask(&self, now: u32) -> u8 {
        if (now.wrapping_sub(self.mode_flash_until) as i32) < 0 {
            return if ((now.wrapping_sub(self.mode_flash_start) / 150) & 1) != 0 {
                LED_ALL
            } else {
                0
            };
        }
        match self.mode {
            DeskMode::Environment => match self.comfort {
                Comfort::Ok => LED_GREEN,
                Comfort::Hot => LED_RED,
                Comfort::Cold => LED_BLUE,
                Comfort::Dry | Comfort::Humid => LED_YELLOW,
                Comfort::Unknown => {
                    if ((now / 500) & 1) != 0 {
                        LED_ALL
                    } else {
                        0
                    }
                }
            },
            DeskMode::Pomodoro => match self.phase {
                PomodoroPhase::Focus => {
                    let used = self.focus_s.saturating_sub(self.remain_s) as u32;
                    let mut lit = 1 + (used * 3) / self.focus_s.max(1) as u32;
                    if lit > 4 {
                        lit = 4;
                    }
                    ((1u32 << lit) - 1) as u8
                }
                PomodoroPhase::Paused => {
                    if ((now / 500) & 1) != 0 {
                        LED_YELLOW
                    } else {
                        0
                    }
                }
                PomodoroPhase::Break => LED_BLUE,
                PomodoroPhase::LongBreak => {
                    if ((now / 500) & 1) != 0 {
                        LED_BLUE
                    } else {
                        0
                    }
                }
                PomodoroPhase::Idle => 0,
            },
            DeskMode::Sedentary => {
                if self.sit_alert {
                    if ((now / 500) & 1) != 0 {
                        LED_RED
                    } else {
                        0
                    }
                } else if self.sit_s >= self.sit_warn_s {
                    LED_YELLOW
                } else {
                    LED_GREEN
                }
            }
        }
    }

    pub fn status(&self) -> DeskStatus {
        DeskStatus {
            mode: self.mode as u8,
            phase: self.phase as u8,
            mute: self.mute,
            focus_done: self.focus_done,
            sit_alert: self.sit_alert,
            remain_s: self.remain_s,
            sit_s: self.sit_s,
            comfort: self.comfort as u8,
        }
    }

    pub fn set_test(&mut self, focus_s: u16, break_s: u16, sit_s: u16) {
        let now = time::now_ms();
        self.focus_s = focus_s.max(2);
        self.break_s = break_s.max(2);
        self.long_s = self.break_s;
        self.sit_warn_s = (sit_s.max(4) * 2) / 3;
        self.sit_alert_s = sit_s.max(4);
        self.focus_done = 0;
        self.beep_stop();
        self.reset_pomo(now);
        self.mode = DeskMode::Pomodoro;
        self.last_motion = now;
        self.sit_s = 0;
        self.sit_alert = false;
        self.have_accel = false;
        self.set_flash(now);
    }
}
