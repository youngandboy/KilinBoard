#!/usr/bin/env bash
set -euo pipefail
source "$HOME/.cargo/env"
cd "$(dirname "$0")"

cargo build -p kylin-fw --release --target thumbv7m-none-eabi
cargo build -p kylin-boot --release --target thumbv7m-none-eabi
cargo build -p kylin-host -p kylin-ota --release

arm-none-eabi-objcopy -O binary target/thumbv7m-none-eabi/release/kylin-fw target/kylin-fw.bin
arm-none-eabi-objcopy -O ihex target/thumbv7m-none-eabi/release/kylin-fw target/kylin-fw.hex
arm-none-eabi-objcopy -O binary target/thumbv7m-none-eabi/release/kylin-boot target/kylin-boot.bin
arm-none-eabi-objcopy -O ihex target/thumbv7m-none-eabi/release/kylin-boot target/kylin-boot.hex

arm-none-eabi-size target/thumbv7m-none-eabi/release/kylin-fw target/thumbv7m-none-eabi/release/kylin-boot
