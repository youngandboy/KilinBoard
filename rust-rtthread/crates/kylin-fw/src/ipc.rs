use kylin_rtos::{EventGroup, MessageQueue, Mutex, Semaphore};

use crate::desk::DeskStatus;
use crate::sensors::Xyz;

#[derive(Clone, Copy)]
pub struct Snapshot {
    pub seq: u32,
    pub temp_x10: i16,
    pub humi_x10: u16,
    pub light_mv: u16,
    pub xyz: Xyz,
    pub pitch_x10: i16,
    pub roll_x10: i16,
    pub valid: u8,
}

impl Snapshot {
    pub const EMPTY: Snapshot = Snapshot {
        seq: 0,
        temp_x10: 0,
        humi_x10: 0,
        light_mv: 0,
        xyz: Xyz {
            x_mg: 0,
            y_mg: 0,
            z_mg: 0,
        },
        pitch_x10: 0,
        roll_x10: 0,
        valid: 0,
    };
}

#[derive(Clone, Copy)]
pub struct DeskPublic {
    pub status: DeskStatus,
    pub led_mask: u8,
    pub keys_stable: u8,
}

impl DeskPublic {
    pub const EMPTY: DeskPublic = DeskPublic {
        status: DeskStatus {
            mode: 0,
            phase: 0,
            mute: true,
            focus_done: 0,
            sit_alert: false,
            remain_s: 1500,
            sit_s: 0,
            comfort: 0,
        },
        led_mask: 0,
        keys_stable: 0,
    };
}

#[derive(Clone, Copy)]
pub enum LedAction {
    On,
    Off,
    Toggle,
}

#[derive(Clone, Copy)]
pub enum DeskCommand {
    Mode(i32),
    Start,
    Pause,
    Reset,
    Ack,
    Mute(i32),
    Beep,
    RawBeep(u16),
    Test {
        focus_s: u16,
        break_s: u16,
        sit_s: u16,
    },
    Led {
        id: u8,
        action: LedAction,
    },
    LedAuto,
    Status,
}

#[derive(Clone, Copy)]
pub struct DeskMsg {
    pub cmd: DeskCommand,
    pub reply: bool,
}

#[derive(Clone, Copy)]
pub enum SensorRequest {
    ReadAll,
    AdxlId,
    AdxlRead,
    AdxlCal,
    AdxlReset,
    AdxlIrq,
    AdxlFifo,
    I2cScan,
    At24Read { addr: u8, len: u8 },
    At24Write { addr: u8, len: u8, data: [u8; 8] },
}

#[derive(Clone, Copy)]
pub enum SensorResponse {
    Reading {
        ok: bool,
        temp_x10: i16,
        humi_x10: u16,
        light_mv: u16,
    },
    AdxlId(u8, u8),
    AdxlRead(bool, i16, i16, i16),
    AdxlCal(i16, i16, i16),
    AdxlReset,
    AdxlIrq(u32, u32),
    AdxlFifo {
        n: u8,
        first: (i16, i16, i16),
        last: (i16, i16, i16),
    },
    I2cScan {
        count: u8,
        addrs: [u8; 16],
    },
    At24Read {
        ok: bool,
        len: u8,
        data: [u8; 32],
    },
    At24Write(bool),
}

#[derive(Clone, Copy)]
pub struct NetPublic {
    pub connected: bool,
    pub link_up: bool,
    pub backoff_ms: u32,
    pub last_error: i32,
    pub connect_attempts: u32,
    pub connect_ok: u32,
    pub disconnects: u32,
    pub tx_frames: u32,
    pub tx_errors: u32,
    pub dropped: u32,
    pub last_tx: u32,
    pub rx_packets: u32,
    pub rx_commands: u32,
    pub rx_errors: u32,
}

impl NetPublic {
    pub const EMPTY: NetPublic = NetPublic {
        connected: false,
        link_up: false,
        backoff_ms: 1000,
        last_error: 0,
        connect_attempts: 0,
        connect_ok: 0,
        disconnects: 0,
        tx_frames: 0,
        tx_errors: 0,
        dropped: 0,
        last_tx: 0,
        rx_packets: 0,
        rx_commands: 0,
        rx_errors: 0,
    };
}

pub const NET_TCP_HOST_MAX: usize = 64;
pub const NET_TCP_DATA_MAX: usize = 192;

#[derive(Clone, Copy)]
pub struct NetTcpRequest {
    pub host: [u8; NET_TCP_HOST_MAX],
    pub host_len: u8,
    pub port: u16,
}

impl NetTcpRequest {
    pub const EMPTY: NetTcpRequest = NetTcpRequest {
        host: [0; NET_TCP_HOST_MAX],
        host_len: 0,
        port: 0,
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NetTcpOutcome {
    Ok,
    LinkDown,
    ConnectFailed,
    SendFailed,
}

#[derive(Clone, Copy)]
pub struct NetTcpReply {
    pub outcome: NetTcpOutcome,
    pub sent: u16,
    pub recv_len: u16,
    pub data: [u8; NET_TCP_DATA_MAX],
}

impl NetTcpReply {
    pub const EMPTY: NetTcpReply = NetTcpReply {
        outcome: NetTcpOutcome::LinkDown,
        sent: 0,
        recv_len: 0,
        data: [0; NET_TCP_DATA_MAX],
    };
}

pub static SNAPSHOT: Mutex<Snapshot> = Mutex::new(Snapshot::EMPTY);
pub static DESK_PUBLIC: Mutex<DeskPublic> = Mutex::new(DeskPublic::EMPTY);
pub static NET_PUBLIC: Mutex<NetPublic> = Mutex::new(NetPublic::EMPTY);

pub static SENSOR_REQ: MessageQueue<SensorRequest, 4> = MessageQueue::new();
pub static SENSOR_RESP: MessageQueue<SensorResponse, 1> = MessageQueue::new();

pub static DESK_CMD: MessageQueue<DeskMsg, 8> = MessageQueue::new();
pub static DESK_REPLY: MessageQueue<DeskPublic, 1> = MessageQueue::new();

pub static NET_TCP_REQ: MessageQueue<NetTcpRequest, 1> = MessageQueue::new();
pub static NET_TCP_RESP: MessageQueue<NetTcpReply, 1> = MessageQueue::new();

pub static HEALTH_EVENTS: EventGroup = EventGroup::new();
pub static NET_RECFG: Semaphore = Semaphore::new(0);

pub const EVT_SENSOR_ALIVE: u32 = 1 << 0;
pub const EVT_NET_ALIVE: u32 = 1 << 1;
pub const REQUIRED_HEALTH_MASK: u32 = EVT_SENSOR_ALIVE;
