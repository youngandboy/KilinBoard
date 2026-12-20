# kyLin-V3.1 Rust RT-Thread-style firmware

This is an independent Rust workspace that reimplements the C/RT-Thread
application in `../rtthread/` with a real multi-task kernel and IPC layer.
The original C/RT-Thread tree is untouched.

## Workspace

```text
rust-rtthread/
├─ crates/kylin-rtos/    # preemptive priority RTOS: tasks, PendSV, time slice, IPC, PI mutex
├─ crates/kylin-fw/      # RT-Thread-style application (tasks + services)
├─ crates/kylin-boot/    # Rust Ymodem OTA bootloader
├─ crates/kylin-host/    # Rust TCP collector + dashboard HTTP server
├─ crates/kylin-ota/     # Rust OTA pack/verify/send CLI
└─ scripts/regression.ps1 # host-only or board ST-LINK + selftest + Ymodem OTA regression
```

The application uses the same flash layout and persistent configuration format
as the existing Rust/C projects:

```text
0x08000000  bootloader (16 KB: code 14 KB + OTA metadata page at 0x08003800)
0x08004000  app (232 KB)
0x0803E000  OTA download slot (232 KB)
0x08078000  persistent configuration (32 KB)
```

Configuration uses two alternating 2 KB slots inside that region
(`0x08078000` and `0x08078800`). Each saved image carries a wrapping sequence
number and CRC; save erases/programs the inactive slot, verifies the readback,
and only then updates RAM. Boot loads the newest valid slot, so a power loss
during save falls back to the previous configuration. Legacy single-slot images
in slot A decode as sequence 0 and remain readable.

## Kernel (`kylin-rtos`)

- Cortex-M3 tasks with separate PSP stacks and saved `r4-r11` + hardware
  exception frames; PendSV performs the actual context switch.
- Preemptive fixed-priority scheduler with round-robin time slicing among equal
  priorities (`TIME_SLICE_TICKS = 10 ms` at 1 kHz SysTick). Lower numeric value
  is higher priority.
- SysTick preempts Thread mode tasks, wakes timed-out tasks, and rotates equal
  priority tasks when a time slice expires. SysTick and PendSV share the lowest
  exception priority so a tick cannot interrupt a context switch in progress.
- IPC wakeups immediately preempt the current task if the woken task has higher
  priority. Blocking calls (`sleep_ms`, semaphore, message queue, event, mutex)
  still yield the CPU until the wait condition is satisfied.
- Synchronization primitives:
  - `Semaphore` (counter + priority wakeup)
  - `MessageQueue<T, N>` (fixed-capacity, blocking push/pop with timeouts)
  - `EventGroup` (wait-all bits, optional clear)
  - `Mutex<T>` (recursive lock with RAII guard, blocking lock/timeout and
    transitive priority inheritance across nested mutex waits)
- Built-in idle task (priority 255, selectable when all other tasks block),
  periodic tick, and diagnostic `ps` command support.
- Static stack high-water tracking: every task stack is filled with a known
  pattern at boot; `ps` reports `stack_free`, `stack_used`, and an `OVERFLOW`
  marker when the 32-byte guard area is touched. The supervisor treats a
  touched guard as a fatal health fault and stops feeding IWDG.
- Fair round-robin bookkeeping preserves remaining slice across higher-priority
  preemption and uses a per-task start stamp so a busy higher-priority peer
  cannot repeatedly starve another equal-priority task.
- No heap allocation; task table is sized for the 6 active tasks
  (`MAX_TASKS = 6`).

## Application tasks (`kylin-fw`)

| Task | Priority | Owner / responsibility |
| --- | --- | --- |
| `supervisor` | 2 | Waits on sensor health events; feeds the independent watchdog only when healthy |
| `sensor` | 3 | Owns I2C/ADC/ADXL362/AT24; samples once per second; serves shell sensor requests over `SENSOR_REQ`/`SENSOR_RESP` |
| `desk` | 3 | Owns desk state machine, manual LED override, keys, buzzer/LED rendering; serves `DESK_CMD`/`DESK_REPLY`; publishes `DESK_PUBLIC` |
| `net` | 4 | Owns ESP8266; reconnects, sends NDJSON telemetry, receives commands; publishes `NET_PUBLIC`; config reload via `NET_RECFG` |
| `shell` | 4 | Owns USART1 console and msh-style commands; converts commands into IPC requests |
| `idle` | 255 | `wfi` + yield loop |

Sensor, desk and network state are shared through `Mutex<T>` snapshots;
persistent configuration is protected by a recursive priority-inheriting
`Mutex<()>` in `storage.rs` because tasks may now be preempted at any point.
Commands are delivered by message queues, mirroring the RT-Thread service/task
architecture. Web and shell LED commands keep a manual mask until a key press,
a desk mode/action command, or `led auto`.

The ESP8266 UART2 path has a 1 KB RX ring and a streaming `+IPD` parser: payload
bytes are emitted incrementally across polls (up to a 4 KB length guard), split
markers/headers are preserved, and NDJSON commands are reassembled across
packets in a static 512-byte line buffer. Unsolicited `CLOSED`, `WIFI
DISCONNECT`, `ERROR`, `busy` and `FAIL` lines outside IPD payloads explicitly
mark the socket failed (`last_error = -5` for async errors) so reconnect logic
does not wait for a failed transmit. The net task borrows the static `Esp`
object in place instead of copying it to its stack, and `net tcp` can return up
to 512 received bytes.

## Build

```bash
source "$HOME/.cargo/env"
cd firmware/rust-rtthread

cargo build -p kylin-rtos -p kylin-fw --release --target thumbv7m-none-eabi
cargo build -p kylin-boot --release --target thumbv7m-none-eabi
cargo build -p kylin-host -p kylin-ota --release
```

Build `kylin-boot` in its own invocation so workspace feature unification does
not change its vector table. `kylin-fw` links at `0x08004000` and relies on the
bootloader to set `VTOR`.

## Host unit tests

The pure firmware logic (fixed NDJSON parser/encoder, ring buffer, desk state
machine/raw beep, dual-slot config CRC/selection/partial-write recovery,
pending-boot policy, Ymodem CRC/header-size parsing and OTA image validation
including corrupted header/payload/truncated cases) is tested on the host
without hardware:

```bash
cargo test -p kylin-fw-tests
```

### Optional on-board kernel/IPC self-test

The default firmware stays at 6 task slots. A dedicated build enables eight
extra helper tasks, raises the selftest slot budget, and compiles the `selftest`
shell command: primitives, blocking queue stress, priority
inheritance/preemption, equal-priority time slicing, primitive timeouts, mutex
timeout/priority rollback, multi-level priority-inheritance chain, and a
non-destructive stack-guard detection roundtrip:

```bash
cargo build --release -p kylin-fw --target thumbv7m-none-eabi --features selftest
# flash target/thumbv7m-none-eabi/release/kylin-fw, then send: selftest
```

Expected output: `selftest: PASS (primitives=1 ipc=1 priority_inherit=1 time_slice=1 timeouts=1 mutex_timeout=1 pi_chain=1 guard=1 ...)`.

## Automated regression

`scripts/regression.ps1` runs formatting, Clippy with `-D warnings`, host unit
tests, bootloader/host/OTA builds, selftest and default firmware builds, and OTA
pack/verify. On a real board it additionally flashes the selftest image with
ST-LINK, captures the serial `selftest: PASS ...` result, sends the default
firmware OTA over Ymodem on the same COM port, and verifies the bootloader
`update OK` message, OTA version, 6 default tasks, disabled selftest command and
`net tcp` usage line after reboot. It then sends a corrupted `.ota` payload to
verify the bootloader reports `image validation failed`, never copies it, and
the old app keeps its metadata/version. Next it starts a temporary Windows TCP
responder and runs real `net tcp <local-ip> <port>` transactions: a small
chunked reply, a 402-byte multi-chunk reply, and a connection to an unbound
port that must report failure. Telemetry reconnect recovery is checked
afterward.

```powershell
# no board attached: checks, tests and builds only
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\regression.ps1 -HostOnly

# full board regression (ST-LINK + COM3 + 115200 8N1)
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\regression.ps1 -ComPort COM3 -OtaVersion 0x00000019

# full board regression plus telemetry fragmentation test and a soak sample
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\regression.ps1 -ComPort COM3 -OtaVersion 0x00000019 -TestTelemetryRx -SoakMinutes 5 -SoakIntervalSeconds 10
```

Useful options:
- `-StLinkCli <path>`: ST-LINK Utility CLI path if installed elsewhere.
- `-TcpTestHost <ip>`: override auto-detected local IPv4 address for `net tcp`.
- `-SkipNetTcp`: skip the real TCP transaction tests.
- `-SkipOtaNegative`: skip the corrupted-image OTA rejection test.
- `-TestTelemetryRx`: opt-in normal telemetry path test. Temporarily points the
  board at a local fake telemetry server, sends a fragmented JSON command, two
  coalesced commands, an oversized 600-byte line and one valid command, asserts
  `rx_commands +4` and `rx_errors +1`, then restores the original server
  target from `cfg` and verifies reconnect. `-TelemetryTestPort` selects the
  temporary listening port (default 19003).
- `-SoakMinutes <minutes>` / `-SoakIntervalSeconds <seconds>`: periodic `ps`
  and `net stat` sampling, stack watermarks, no-`OVERFLOW` check and `soak.csv`
  / `soak-summary.txt` output.

Logs and a summary are written to `logs/regression-<timestamp>/` (ignored by
Git). The default OTA version is `0x00000019`; pass a new value for subsequent
images.

## OTA boot confirmation

After copying a verified OTA image, the bootloader records a pending
confirmation state and the first boot attempt in the metadata page. The app's
supervisor clears that state only after the sensor health event is alive and no
stack-guard overflow is present. If the app resets before confirming, the
bootloader increments the attempt counter and retries up to 3 attempts; after
that it enters recovery mode and waits for a fresh Ymodem image instead of
repeatedly booting a broken app. Holding the key during a pending boot also
forces recovery. A failed staged copy enters recovery rather than booting a
possibly corrupted application. `ota` update requests preserve the current
version/image metadata, so a rejected or cancelled Ymodem transfer still
reports the last applied image after restart. Bootloader Ymodem/OTA parsing
lives in a pure `proto.rs` module covered by host negative tests.

## Flash and run

```bash
arm-none-eabi-objcopy -O ihex target/thumbv7m-none-eabi/release/kylin-fw   target/kylin-fw.hex
arm-none-eabi-objcopy -O ihex target/thumbv7m-none-eabi/release/kylin-boot target/kylin-boot.hex
arm-none-eabi-objcopy -O binary target/thumbv7m-none-eabi/release/kylin-fw target/kylin-fw.bin
```

Flash the bootloader at `0x08000000` if needed and the app at `0x08004000`
using ST-LINK. The existing Rust bootloader and configuration/ADXL calibration
data remain compatible.

## Shell (`msh >`)

USART1, PA9/PA10, 115200 8N1:

```text
help
version
ps
reboot
led <0-3> <on|off|toggle>
led auto
key
beep <ms>                       # explicit manual beep only; desk defaults muted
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
net tcp <host> <port>           # temporary ESP8266 TCP test: sends greeting, prints reply, reconnects telemetry
desk
desk mode env|pomo|sit
desk start|pause|reset|ack|mute|beep|test
desk test <focus_s> <break_s> <sit_s>
ota
ota status
wdt test                        # stops supervisor feeding; resets in ~5 s (deliberate)
```

`ps` prints active tasks, effective/base priorities, time slice, stack free/used
bytes (plus `OVERFLOW` if the guard is touched), scheduler state and PSP stack
pointers. The desk alert patterns are muted at boot (`mute=1`); `beep <ms>` and
the dashboard beep button are explicit test beeps that honor the requested
duration and sound even while desk alerts are muted.

## Host and OTA

```bash
cargo run -p kylin-host --release
cargo run -p kylin-ota --release -- pack target/kylin-fw.bin -o rtthread.ota --version 0x10
cargo run -p kylin-ota --release -- verify rtthread.ota
cargo run -p kylin-ota --release -- send COM3 rtthread.ota
```

Host TCP is `9000`, Dashboard/HTTP is `8080`, and the protocol/OTA container
are identical to the existing Rust project.
