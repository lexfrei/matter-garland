# Matter Garland

Matter-over-Thread RGB garland for ESP32-C6, written in Rust on [rs-matter-espidf](https://github.com/sysgrok/rs-matter-espidf).

To a controller it is an Extended Color Light: on/off, brightness, hue and saturation, xy and colour temperature, scenes and groups. A ModeSelect cluster on the same endpoint picks the effect. State is saved 3 s after it last changes and survives a power cycle.

## Hardware

- An ESP32-C6 board with 16 MB of flash
- A garland of 100 WS2812 pixels with its data on GPIO10, see [Wiring the garland](#wiring-the-garland)
- A button to ground on GPIO9, the BOOT button of the board
- Console on UART0 at 115200 baud

The firmware does not drive the LED that C6 dev boards have on GPIO8.

The settings of the garland are in `src/main.rs`: `PIXELS`, `COLOR_ORDER` for a garland that swaps colours, `STRIP_BUDGET_MA` and, in `matter`, `strip_data_pin`.

## Wiring the garland

![Wiring diagram](docs/wiring.svg)

1. Unplug the USB cable.
2. Connect GND of the board to GND of the garland.
3. Connect pin 10 of the board (GPIO10) to SDATA through a resistor of 330 to 470 Ω.
4. Connect 5V of the board to the supply pad of the garland, the one without a marking in the diagram.
5. Put a capacitor of 470 to 1000 µF, rated for 6.3 V or more, across the supply wires near the garland, plus on 5 V.

At full white 100 pixels would draw about 6 A, and a USB 2.0 port gives 0.5 A for the board and the garland together. The firmware therefore estimates the current of every frame, 1 mA for each pixel and 20 mA more for each colour channel at its maximum, and dims the whole frame when the sum is above 400 mA. With 100 pixels that leaves white at about 5% of its maximum and a single primary colour at about 15%: raising the brightness further changes what the controller shows, but not the light.

The limit is an estimate, not a fuse. A garland that has to be longer or brighter than the budget allows needs a 5 V supply of its own, with its ground connected to the ground of the board and without the wire from the 5V pin. Then raise `STRIP_BUDGET_MA` to what that supply can give.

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

If the console shows that Matter does not start after an update, the stored state may not suit the new firmware. The button does not work then, so erase the flash, firmware included, and flash again:

```bash
espflash erase-flash --port /dev/cu.usbmodemXXXX
```

## Pair

1. Reset the board. While it belongs to no fabric, every boot opens a commissioning window of 15 minutes and prints the QR code and the manual pairing code on the console.
2. Add the accessory in the controller, by the QR code or by the manual code. Commissioning runs over Bluetooth, and the network needs a Thread border router.
3. Accept the warning about an uncertified accessory: the firmware uses the Matter test credentials. Developers [report](https://github.com/espressif/esp-matter/issues/246) that Apple Home takes the suggested name from the public registry of Matter products (DCL) and falls back to "Matter Accessory" for vendor and product IDs without an entry there, such as the test IDs used here: set the name in Apple Home.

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

## Known limitations

The cluster logic is rs-matter 0.5.1. This firmware has not been through Matter conformance tests, and this list is not complete:

- OnWithRecallGlobalScene can only turn the light on. It does not bring back the colour or the brightness if they were changed after OffWithEffect.
- A scene recall changes the colour at once, whatever its transition time. The brightness does follow the transition time.
- After a scene turned the light on, Off and OffWithEffect can be ignored until another command, such as On or Toggle, updates the On/Off cluster. After a scene turned it off, On and the level commands with on/off can leave it off in the same way until a command such as Off or Toggle. An On, Off or Toggle that does this does not switch the light itself.
- When a scene turns the light off while the time of an OnWithTimedOff runs, a level command that would turn it on can restart the firmware within the next tenth of a second.
- OffWithEffect does not stop a running brightness transition, and neither does a scene that turns the light off, unless it applies a brightness of its own. After OffWithEffect, a transition with on/off can turn the light on again at its end.
- MoveWithOnOff upwards turns on a light that is off only when it starts at the minimum level or reaches the maximum, and not at all when the brightness is at the maximum already.
- Level commands with on/off do not turn the light on while `OffWaitTime` runs.
- Recalling a scene that was stored with the light off turns the light off, but leaves the brightness as it is, unless the `Options` of Level Control have `ExecuteIfOff` set.
- Subscribers are not told when a change of the light, such as a new colour, makes the current scene no longer current.
- `RemainingTime` of Level Control and of Color Control can keep an old value when another command replaces a running transition.
- A fade to the minimum level with MoveToLevelWithOnOff can light a light that is off for the time of the fade.
- A Step command of Level Control that would go past the end of the range can run much faster than its transition time asks.
- After an OnWithTimedOff with both times at 0xFFFF turned the light on, Off and OffWithEffect can be ignored until another command, such as On or Toggle, updates the On/Off cluster.
- `StartUpCurrentLevel` does not accept 0, which stands for the minimum level.
- The `CoupleColorTempToLevel` option can be set, but the colour temperature does not follow the brightness.
- There are no transition times for On and Off, the light switches at once. With them, an On received during a fade-out would be ignored.

OffWithEffect does not show its effect. Scenes do not store the effect of the garland.

## Log

The light prints its state when it changes, with the colour of the first pixel at that moment, leaving out the blinking of Identify and the current limit. Changes within one frame, about 30 ms, make one line:

```text
light: on=true level=128 mode=Static rgb0=129,53,13
```

## Tests

`effects` renders the frames, `light` holds the state of the light and wraps the rs-matter handlers. Both are crates without hardware dependencies, tested on the host with one command. The tests of `light` run the real rs-matter handlers on a simulated clock:

```bash
cargo test --package effects --package light --target "$(rustc -vV | sed -n 's/host: //p')"
```

## License

BSD-3-Clause
