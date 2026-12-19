# kyLin-V3.1 Rust rewrite

This is the standalone Rust rewrite of the kyLin-V3.1 project. The original
C/RT-Thread implementation stays in `../rtthread/` as a reference and fallback.

## Workspace

```text
rust/
├─ crates/kylin-fw/     # no_std Rust firmware for STM32F103RET6
├─ crates/kylin-boot/   # no_std Rust Ymodem/OTA bootloader
├─ crates/kylin-host/   # Tokio + Axum TCP collector and dashboard
└─ crates/kylin-ota/    # Rust OTA pack/verify/send CLI
```

## Build

Requires Rust with `thumbv7m-none-eabi`:

```bash
rustup target add thumbv7m-none-eabi
```

Build the firmware, bootloader, and host tools separately:

```bash
source "$HOME/.cargo/env"
cd firmware/rust

cargo build -p kylin-fw   --release --target thumbv7m-none-eabi
cargo build -p kylin-boot --release --target thumbv7m-none-eabi
cargo build -p kylin-host -p kylin-ota --release
```

`kylin-boot` intentionally links without the STM32 PAC device feature. Build it
in its own Cargo invocation so the workspace feature unification of
`cortex-m-rt/device` does not affect its vector table.

## Flash

```bash
arm-none-eabi-objcopy -O ihex target/thumbv7m-none-eabi/release/kylin-boot target/kylin-boot.hex
arm-none-eabi-objcopy -O ihex target/thumbv7m-none-eabi/release/kylin-fw   target/kylin-fw.hex
```

Flash the bootloader at `0x08000000` and the firmware at `0x08004000` with the
existing ST-LINK CLI. The firmware links at the app slot and relies on the
bootloader to set `VTOR`; the Rust bootloader uses the same layout:

```text
0x08000000  bootloader (16 KB, code 14 KB + metadata page 2 KB)
0x08004000  app (232 KB)
0x0803E000  download (232 KB)
0x08078000  persistent configuration (32 KB)
```

## Host

```bash
cargo run -p kylin-host --release
```

The Rust host listens on TCP `9000` for board NDJSON frames and HTTP `8080`
for the dashboard/API. The dashboard HTML is shared with the original UI and
also understands the desk-companion fields and commands.

## Firmware shell

Serial console: USART1, PA9/PA10, 115200 8N1.

```text
help
version
reboot
led <0-3> <on|off|toggle>       # manual LED override
led auto                        # resume desk status LEDs
key
beep <ms>                       # explicit manual beep; desk alarm defaults muted
sensor
i2c scan
at24 read <addr> <len>
at24 write <addr> <byte...>
adxl [read|id|cal|reset|irq|fifo]
cfg
cfg set <key> <value>
cfg save
cfg reset
net stat
desk
desk mode env|pomo|sit
desk start|pause|reset|ack|mute|beep
desk test <focus_s> <break_s> <sit_s>
ota
ota status
```

Supported configuration keys:

- `wifi_ssid`
- `wifi_pwd`
- `srv_host`
- `srv_port`
- `upload_period`

The buzzer in the desk companion is muted at boot. Use `KEY4` or
`desk mute 0` when sound is wanted.

Web and shell LED commands hold a manual LED mask so the desk status renderer
does not immediately overwrite them. The override clears on a physical key
press, a desk mode/phase control command, or `led auto`.

## OTA

```bash
cargo run -p kylin-ota --release -- pack target/kylin-fw.bin -o kylin-fw.ota --version 0x1234
cargo run -p kylin-ota --release -- verify kylin-fw.ota
cargo run -p kylin-ota --release -- send COM3 kylin-fw.ota
```

The OTA container format is the same `KYOTA1` header + CRC32 layout used by the
original bootloader. The firmware `ota` command writes the metadata request and
resets into the Ymodem bootloader.

## Notes

- The firmware uses `stm32f1xx-hal` only for clocks/serial/I2C setup; the
  STM32F1 register blocks are used directly for GPIO, SPI, ADC, DMA and Flash.
- The app keeps the current feature set: environment, Pomodoro, sedentary
  reminders, ADXL362 calibration/FIFO/DMA/tilt, NDJSON, reconnect/backoff,
  watchdog, persistent settings, OTA request and dashboard commands.
- USART1 and USART2 use interrupt-driven RX ring buffers, so shell input and
  ESP8266 downlink `+IPD` commands are preserved across sensor, flash and
  network operations; incoming commands are not lost while waiting for AT
  responses.
- Host-side Ymodem sending uses the `serialport` crate with Linux udev support
  disabled; use the Windows or Linux serial port name appropriate to your host.
