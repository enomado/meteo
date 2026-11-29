# meteo

ESP32-C3 weather station in Rust (esp-hal, embassy).

## Dependencies

```sh
rustup toolchain install nightly
rustup target add riscv32imc-unknown-none-elf
cargo install espflash
```

## Configuration

Copy `config.toml.template` to `config.toml` and fill in:

```toml
[firmware]
wifi_ssid = "..."
wifi_passwd = "..."
# optional second network (both keys or neither)
wifi2_ssid = "..."
wifi2_passwd = "..."
secret_key = "..."  # 16-byte hex (128-bit AES-GCM key)
server_ip = "..."
server_port = 1234
```

With `wifi2_*` set, the firmware scans before every (re)connect and joins whichever
of the two SSIDs has the stronger RSSI. If the scan fails or neither SSID is on air,
it alternates between the configured networks on successive attempts. With a single
network configured, no scan is performed.

## Build & Flash

```sh
# build + flash + open serial monitor
cargo run --release

# build only
cargo build --release
```

`cargo run` uses the runner from `.cargo/config.toml`:
```
espflash flash --monitor --chip esp32c3
```

`espflash` will auto-detect the USB port. If multiple devices are connected, specify the port explicitly:
```sh
espflash flash --monitor --chip esp32c3 --port /dev/ttyUSB0 target/riscv32imc-unknown-none-elf/release/meteo
```

Both `meteo` and `bus_fuzz` send defmt logs over UART0 TX (GPIO21) at 115200 baud.
`espflash` reads the log format from the ELF. When attaching separately, pass the
matching ELF with `espflash monitor --elf`. Logging starts after the firmware
initializes UART0. A panic before then still triggers a software reset.

## Tests

This crate builds only for riscv. Hardware-independent logic — the UDP
protocol (datagram, reading codec, receive window, sender state machine,
receiver side), LED palette, watchdog decision, WiFi choice — lives in
[`../meteo_core`](../meteo_core) and is tested on the host:

```sh
cd ../meteo_core && cargo test --release
```

The sender test is a deterministic simulation (fixed-seed proptest, virtual
clock) of datagram loss, duplicates, reordering, socket errors, database
outages, receiver restarts and live-mode requests, against the real receiver
code. It checks that every reading is stored exactly as produced or counted
as evicted from a full backlog, that no nonce repeats, and that the traffic
per reading stays within budget.

The NTP test runs the real `sntpc` client with the firmware clock against a
simulated server through 2140, across the NTP era rollover (2036) and the
2^31-second Unix mark (2038), with asymmetric network delays. It checks that
every sync recovers the boot epoch within half the path asymmetry and that
untrusted replies (Kiss-o'-Death, unsynchronized server, foreign source, stale
origin, truncated packet, time before the firmware build) never move the clock.

## SPI Pinout (BMP390)

| ESP32-C3 | Signal | Pin    |
|----------|--------|--------|
| IO14     | CS     | SPICS0 |
| IO15     | CLK    | SPICLK |
| IO16     | MISO   | SPID   |
| IO17     | MOSI   | SPIQ   |

> IO13, IO14 are reserved for debugging — do not use.

## Links

- [ESP32-C3 TRM](https://www.espressif.com/sites/default/files/documentation/esp32-c3_technical_reference_manual_en.pdf#iomuxgpio)
- [Hardware design guidelines](https://docs.espressif.com/projects/esp-hardware-design-guidelines/en/latest/esp32c3/schematic-checklist.html#fig-rf-tuning)
- [Dev board](https://botland.store/withdrawn-products/21026-esp-c3-32s-kit-wifi-bluetooth-development-board-with-esp-c3-32s-module.html)
