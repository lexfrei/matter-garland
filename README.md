# Matter Garland

Matter-over-Thread RGB garland for ESP32-C6, written in Rust on [rs-matter-espidf](https://github.com/sysgrok/rs-matter-espidf).

To a controller it is an Extended Color Light: on/off, brightness, hue and saturation, xy and colour temperature, scenes and groups. A ModeSelect cluster on the same endpoint picks the effect. State is saved 3 s after it last changes and survives a power cycle.

## Hardware

- An ESP32-C6 board with 16 MB of flash
- WS2812 data on GPIO8, where C6 dev boards have their on-board LED
- A button to ground on GPIO9, the BOOT button of the board
- Console on UART0 at 115200 baud

The firmware drives one pixel. For a strip, change `PIXELS` in `src/main.rs`; the pin is where `spawn_render` is called and in its signature.

## Build

You need [rustup](https://rustup.rs), CMake, Python 3 and two cargo tools:

```bash
cargo install espflash ldproxy
```

The first build downloads ESP-IDF v5.5.3 and its toolchain, several gigabytes, into `.embuild`; the build tree is `target`. To keep both elsewhere, create `.cargo/local.toml`, which git ignores:

```toml
[build]
target-dir = "/path/to/target"

[env]
ESP_IDF_TOOLS_INSTALL_DIR = "custom:/path/to/espressif"
```

`rust-toolchain.toml` pins the nightly.

```bash
cargo build --release
```

## Flash

```bash
cargo run --release -- --port /dev/cu.usbmodemXXXX
```

## Pair

1. Reset the board. While it belongs to no fabric, every boot opens a commissioning window of 15 minutes and prints the QR code and the manual pairing code on the console.
2. Add the accessory in the controller, by the QR code or by the manual code. Commissioning runs over Bluetooth, and the network needs a Thread border router.
3. Accept the warning about an uncertified accessory: the firmware uses the Matter test credentials.

When the window closes, Bluetooth advertising stops until the next reset.

## Test over Wi-Fi

With the `wifi` feature the board joins a 2.4 GHz WPA2 or WPA3 network with credentials given at build time instead of Thread, and is commissioned over the network. That needs neither Bluetooth nor a border router, so it suits testing with any controller on the same network. The credentials end up in the image.

```bash
export GARLAND_WIFI_SSID=... GARLAND_WIFI_PASS=...
cargo run --release --features wifi -- --port /dev/cu.usbmodemXXXX
```

The QR code differs from the Thread one, the manual pairing code is the same. Do a factory reset before going back to the Thread firmware: with a fabric but no Thread network the board is neither reachable nor ready to pair.

## Effects

| Mode | Name | What it does |
| --- | --- | --- |
| 0 | Static | The selected colour |
| 1 | Breathe | The selected colour, fading in and out every 4 s |
| 2 | Blink | The selected colour, on and off every second |
| 3 | Rainbow | The colour wheel, one turn in 6 s |
| 4 | Jump | Seven fixed colours, 0.5 s each |

Brightness applies to every effect. Rainbow and Jump have colours of their own.

Apple Home has no control for the effect: Mode Select is not among the [accessory types it supports](https://support.apple.com/en-us/102135). Use the button there, or a controller that shows ModeSelect.

## Button

- Short press: next effect, wrapping after Jump
- Hold for 5 s: factory reset. The board leaves its fabrics, forgets its state and restarts ready to pair

## Log

The light prints its state when it changes, with the colour of the first pixel at that moment. Changes within one frame of 20 ms make one line:

```text
light: on=true level=128 mode=Static rgb0=129,53,13
```

## Tests

The effects are a crate without hardware dependencies, tested on the host:

```bash
cargo test --manifest-path effects/Cargo.toml --target "$(rustc -vV | sed -n 's/host: //p')"
```

## License

BSD-3-Clause
