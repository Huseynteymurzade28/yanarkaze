<p align="center">
  <img src="assets/logo.png" alt="yanarkaze logo: a flame and a gust of wind in a circle" width="200">
</p>

<h1 align="center">yanarkaze</h1>

<p align="center"><em>A tiny async OS in Rust that keeps burning wherever the wind takes it.</em></p>

A tiny async operating system written in Rust on top of the [Embassy](https://embassy.dev)
executor. The same shell, tasks and commands run on an STM32, an RP2040, an nRF52840, an
ESP32, an ESP32-C3, and even in your desktop terminal.

## Platforms

| Board                    | Chip / core                    | Console                 | Status                   |
|--------------------------|--------------------------------|-------------------------|--------------------------|
| Desktop simulator        | your PC (Linux, macOS, Windows)| the terminal            | tested                   |
| ST NUCLEO-L452RE         | STM32L452, Cortex-M4F 80 MHz   | ST-LINK VCP (USART2)    | tested on hardware       |
| Raspberry Pi Pico        | RP2040, Cortex-M0+ 125 MHz     | native USB (CDC-ACM)    | builds, awaiting testing |
| Raspberry Pi Pico 2      | RP2350, Cortex-M33F 150 MHz    | native USB (CDC-ACM)    | tested on hardware       |
| Nordic nRF52840-DK       | nRF52840, Cortex-M4F 64 MHz    | J-Link VCP (UARTE0)     | builds, untested         |
| ESP32 DevKit (classic)   | Xtensa LX6 240 MHz             | USB-UART chip (UART0)   | tested on hardware       |
| ESP32-C3                 | RISC-V RV32IMC 160 MHz         | built-in USB Serial/JTAG| builds, untested         |

## Architecture

```
core/                    yanarkaze-core: no_std, no hardware
  platform.rs            the traits a board implements: Led, Button, Sensor, Watchdog, System
  shell.rs               command table, built-in commands, event printing
  editor.rs              line editor: cursor keys, history, tab completion (pure, unit tested)
  keys.rs                decodes terminal bytes into keys for full-screen programs
  snake.rs               the rules of Snake, reporting only the cells that changed
  game2048.rs            the rules of 2048
  calc.rs                expression evaluator for `calc` (C operators, hex, binary)
  oled.rs                SSD1306 128x64 framebuffer, 5x7 font, text fitting, Game of Life
  hw.rs                  hardware commands: gpio, pwm, adc, i2c, oled
  fun.rs                 reaction game, snake, dice, timers, mandelbrot, life, matrix, dump, ferris
  led.rs button.rs       task logic, generic over the traits
  sensor.rs watchdog.rs
  state.rs               shared state: Signal, Channel, Mutex, task statistics
boards/
  sim/                   std: raw-mode terminal, threads stand in for hardware
  nucleo-l452re/         embassy-stm32
  rp-pico/               embassy-rp + embassy-usb (RP2040)
  rp-pico2/              embassy-rp + embassy-usb (RP2350, Arm cores)
  nrf52840-dk/           embassy-nrf
  esp32/                 esp-hal + esp-rtos + esp-storage (Xtensa toolchain)
  esp32c3/               esp-hal + esp-rtos
```

The core never touches a register. A board crate implements five small traits and spawns
thin `#[embassy_executor::task]` wrappers around the core task functions:

```rust
#[embassy_executor::task]
async fn led_task(led: PicoLed) {
    yanarkaze_core::led::run(led).await
}
```

Porting to a new board is usually 200 to 300 lines: pick a console (anything implementing
`embedded_io_async::Read + Write`), an LED, a button, a temperature source and a watchdog.

### Tasks

| Task        | What it does                                           |
|-------------|--------------------------------------------------------|
| `shell`     | interactive command line                               |
| `led`       | LED patterns: blink, heartbeat, morse code             |
| `button`    | debounced button, cycles LED modes or feeds the game   |
| `sensor`    | samples the die temperature, raises threshold alerts   |
| `watchdog`  | feeds the hardware watchdog (2 s timeout)              |
| `countdown` | up to 4 spawned at runtime by the `timer` command      |

They talk through `embassy-sync` primitives: a `Signal` for the LED mode, a `Channel` of events
that the shell prints asynchronously, and mutex-protected shared readings.

## Shell commands

```
System:
  help [command]       show this help, or the help for one command
  info                 board, chip, clock, uptime and reset reason
  ps                   list running tasks and their wakeups
  top                  live task monitor with wakeups per second (any key stops)
  led <mode>           on | off | blink [ms] | heartbeat | morse <text>
  temp                 on-chip temperature (and supply voltage)
  watch                live temperature bar (press any key to stop)
  graph                live chart of the last minute's temperature (any key stops)
  alert <celsius>      set the temperature alert threshold
  uptime               time since boot
  history              list the previous command lines
  echo <text>          print the text
  calc <expr>          calculator: 0xff & ~0x0f, 1 << 12, 7 / 2, (3 + 4) * 2
  repeat <n> <cmd>     run a command n times (any key stops)
  every <s> <cmd>      run a command every s seconds (any key stops)
  alias [name cmd]     list aliases, or make one: alias hot alert 30; temp
  unalias <name>       remove an alias
  autorun [cmd|off]    a command line to run at boot
  save                 keep the aliases and the autorun across reboots (in flash)
  forget               erase the saved settings
  sleep                deep sleep until the button or a key; info shows a power estimate
  log [start|show|csv] temperature log in flash: log start 5m, log show, log csv, log stop,
                       log clear (NUCLEO: 4096 records, about 68 h at one a minute)
  menu                 use the board without a computer: OLED menu, tap the button = next,
                       hold = run, press again = back (arrows, Enter and q work too)
  hang                 freeze the executor -> watchdog resets the system
  reboot               restart
  bootloader           restart into the USB bootloader, ready for new firmware (RP boards)
  clear                clear the screen

Hardware (Pico 2, NUCLEO-L452RE and the simulator):
  pins                 which pins can do what on this board
  gpio <pin> <action>  on | off | toggle | read [up|down]   e.g. gpio 16 on
  pwm <pin> <%> [hz]   PWM output, e.g. LED brightness: pwm 16 25   (pwm 16 off)
  fade <pin> [ms]      make an LED breathe (any key stops)
  adc <pin> [watch]    read an analog pin in millivolts, e.g. a potentiometer
  knob <adc> <pwm>     a potentiometer dims an LED, live: knob 26 16 (NUCLEO: knob A0 D3)
  i2c scan|read|write  find I2C devices (and name the common ones), read or write registers
  env [watch]          room temperature, humidity, pressure: BME280/BMP280, SHT3x, AHT20
  plot <what> [ms]     live chart on the OLED: temp | env | rh | hpa | <adc pin>  (plot A0 50)
  scope <pin> [us]     oscilloscope on the OLED: frequency, duty, Vpp; + / - change the time
                       base, a third argument sets the trigger level (scope A0 20 1500)
  oled <action>        SSD1306 OLED at 0x3C (and a colour SSD1351): text <msg> | temp | dash |
                       life | video | logo | preview | clear | invert | contrast <0-255> | on |
                       off | color on|off|test|mandel

Files (ember, in flash: NUCLEO and the simulator):
  ls                   list the files
  cat <file>...        print files
  rm <file>...         delete files
  mv <file> <name>     rename a file
  df                   how much room the files take
  hex <file>           a file as hex, with its size and CRC-32 (tools/yanarkaze.py get)
  recv <file> n crc    take a file of n bytes from the PC (tools/yanarkaze.py send)
  format yes           erase every file and start ember afresh
  run <file> [args]    run a script (or just type its name: boot runs boot.ynk, or boot.ylk)
  yeloka <file>        run a program in yeloka, the built-in language (early days)
  edit <file>          full-screen editor: arrows, Home/End, PgUp/PgDn; ^S saves, ^X quits

Fun:
  reaction             reflex game: hit the button when the LED turns on
  roll [N]dM           roll dice with the RNG (roll 2d6, roll d20)
  timer <s> [label]    spawn a new countdown task at runtime
  mandel               Mandelbrot set, timed in CPU cycles
  life                 Conway's Game of Life
  matrix               digital rain
  snake                the classic, with arrow keys (the button pauses)
  2048                 slide and merge tiles with the arrow keys
  dump <addr> [len]    hex dump of real memory (dump with no args for examples)
  say <text>           Ferris the crab says it
  fortune              words of wisdom
```

Line editing keys:

| Key                          | Action                                   |
|------------------------------|------------------------------------------|
| Tab                          | complete commands and arguments (`led he<Tab>`) |
| left / right                 | move the cursor                          |
| Home, Ctrl+A / End, Ctrl+E   | jump to the start / end of the line      |
| Backspace / Delete           | delete before / under the cursor         |
| Ctrl+W / Ctrl+U / Ctrl+K     | delete the word before / to start / to end |
| up, Ctrl+P / down, Ctrl+N    | browse the history (the half-typed line is kept) |
| Ctrl+L                       | clear the screen                         |
| Ctrl+C                       | cancel the line                          |

Commands can be chained with `;` (`led on; temp`), and `repeat` / `every` wrap one
(`every 1 temp`, `repeat 5 roll d20`).

Aliases name a command line, `;` and all, and take extra arguments at the end:

```
yanarkaze> alias hot alert 30; temp
yanarkaze> alias hi echo hello
yanarkaze> hi there                    -> hello there
yanarkaze> autorun led heartbeat; oled dash
yanarkaze> save                        -> kept in flash, loaded and run at the next boot
```

With an OLED and `autorun menu; save`, the board works on its own from a USB charger: the
menu offers `top`, `mandel`, charts of the chip temperature and the first analog pin, the
room sensor if one is attached, `life`, the dashboard and the logo. A tap on the button
stops what is running and brings the menu back.

`log start 1m; save` keeps a temperature record every minute, from the room sensor if there
is one, and carries on after resets (each one is marked in the log). `log show` charts it
all, oldest to newest, in the terminal and on the OLED; `log csv` prints it for a
spreadsheet. When the log is full, the oldest records make room.

`sleep` puts the NUCLEO in Stop 2, where the chip draws about a microampere instead of
about 8 mA (typical datasheet figures; the board's ST-LINK draws far more, so this shows on
the board's IDD jumper, not on the USB cable). The RTC wakes it once a second to feed the
watchdog. The button or a key on the console wakes it for good; that key is not typed, the
UART is asleep when it arrives. Other boards wait in the executor's normal idle sleep.

For `scope`, wire a PWM output to an analog pin: `pwm D3 25 1000; scope A0 20` shows a
1 kHz square wave at 25 % duty (in the simulator, PWM output reaches every analog pin).

Any command's output can go into a file: `echo hello > notes.txt` writes one, `temp >>
notes.txt` adds to it. Files live in ember, a small flat file system in flash (160 KB on the
NUCLEO, 32 files of up to 8 KB) on top of
[sequential-storage](https://github.com/tweedegolf/sequential-storage), which spreads the
wear and survives a reset in the middle of a write. Names start with a letter, so `calc 256
>> 2` is still a shift.

Scripts are files of command lines, named `.ynk`. Each line runs as if typed (aliases, `;`,
`>` and `>>` included), `#` starts a comment, `$1`..`$9` and `$*` are the arguments and `$0`
the script's own name. A script can run other scripts (four deep), a key stops it, and the
menu lists them, so the board can run them on its own:

```
yanarkaze> edit greet.ynk              # echo hello $1; temp
yanarkaze> greet Ayse                  -> hello Ayse, then the temperature
yanarkaze> autorun greet world; save   -> runs at every boot
yanarkaze> run greet Ayse > out.txt    -> what it printed, in a file
```

yeloka is a small language for scripts that need logic, just begun: integers, floats and
strings, variables, `+ - * / %`, comparisons, `and` / `or` / `not`, `print`, `if` / `else if` / `else` and
`while` and `for` (with `break` and `continue`), functions, lists, `#` comments. Each line prints as soon as `print` runs it, and a key stops the
program, so a loop that never ends is fine. Its files end in `.ylk`, and start like scripts:
`yeloka blink.ylk`, `run blink` or just `blink` (when there is no `blink.ynk`), from a script
too, and at every boot with `autorun blink; save`. It reaches the hardware through calls:

| call                       | does                                                       |
|----------------------------|------------------------------------------------------------|
| `sleep(ms)`                | waits                                                      |
| `gpio(pin)`                | reads a pin: 0 or 1                                        |
| `gpio(pin, v)`             | sets a pin low (0) or high (anything else)                 |
| `adc(pin)`                 | the voltage on a pin, in mV                                |
| `pwm(pin, percent[, hz])`  | PWM, 0-100 % (1000 Hz unless given; 12.5 % works too)      |
| `temp()`                   | the chip's temperature in degrees C, a float (23.4)        |
| `room_temp()`              | the room sensor's temperature, degrees C                   |
| `humidity()`               | the room sensor's relative humidity, %                     |
| `pressure()`               | the room sensor's air pressure, hPa                        |
| `button()`                 | 1 if the button was pressed since it was last asked        |
| `oled(...)`                | shows its arguments on the display, joined like `print`    |
| `append(file, line)`       | adds a line to a file, making it if needed                 |
| `write(file, text)`        | replaces a file (or makes it) with the text                |
| `read(file)`               | the file's text, as a string (1 KB at most)                |

The room sensor is a BME280, BMP280, SHT3x or AHT20, found at the first call (`env` shows
which). Not every one measures everything: the BMP280 has no humidity, the SHT3x and AHT20
no pressure. A line for `append` is cut at 128 bytes.

A pin is its name in quotes (`"PA5"`, `"GP16"`, `"A0"`) or its number. Strings can be kept
in variables, passed around and compared with `==` / `!=`: `let led = "D2"`. `+` with a
string on either side joins, writing numbers the way `print` does:
`oled("temp: " + temp() + " C")`. Joined strings share 1 KB; the ones no longer in use are
cleared away when it fills up.

Numbers are whole (`7`) or floats (`7.0`, `0.25`). Two whole numbers give a whole number, so
`7 / 2` is 3; a float on either side gives a float, so `7.0 / 2` is 3.5. A whole float prints
as `7.0`. `int(x)` cuts a float toward zero, `round(x)` rounds it (`round(2.5)` is 3), `round(x, digits)` to so many decimals
(`round(50.387, 1)` is 50.4) and
`float(x)` makes a whole number a float. Where the shell needs a whole number (`sleep`,
`gpio`, ...), a float is rounded.

Lists hold numbers and strings: `let t = [21.5, 22.0]`. `t[0]` is the first, `t[-1]` the
last, `t[1] = 3` changes one, `len(t)` counts them, `push(t, x)` adds one at the end and
`pop(t)` takes the last off and gives it, `del(t, i)` takes item `i` out and gives it.
`for x in t { ... }` goes round once for each item. A list is shared, not copied: after `let u = t`,
pushing to `u` shows in `t` too. `print t` shows `[21.5, 22.0]`, and a list passed to the
shell (`append("log.txt", t)`) goes as that text. All lists share room for 256 items; the
ones no longer in use are cleared away when it fills up. A list cannot hold another list.

```
# the last 10 readings, and their average
let last = []
let n = 0
while 1 {
    if len(last) < 10 { push(last, temp()) } else { last[n % 10] = temp() }   # the oldest goes
    n = n + 1
    let sum = 0.0
    for x in last { sum = sum + x }
    print "avg", round(sum / len(last), 1), "of", len(last)
    sleep(1000)
}
```

Functions are defined with `fn`, at the top level, and can be called before their
definition. Their parameters and `let`s are their own; the top level's variables can be read
and changed. Without a `return` a function returns 0:

```
fn fact(n) {
    if n <= 1 { return 1 }
    return n * fact(n - 1)
}
print fact(10)                        # 3628800
```

```
# blink.ylk: blinks an LED on D2 until the button is pressed, then shows the temperature
let n = 0
while not button() {
    gpio("D2", n % 2)
    sleep(250)
    n = n + 1
}
print "blinked", n / 2, "times"
oled("temp", temp(), "C")
```

```
# logger.ylk: the room, once a minute, into a file and on the display.
# 'autorun logger; save' and the board does it on its own from then on.
while 1 {
    let line = "t=" + round(room_temp(), 1) + " h=" + round(humidity(), 1)
    append("room.txt", line)
    oled(line)
    sleep(60000)
}
```

Programs and scripts can be written on the PC, in any editor, and sent to the board
(the NUCLEO, or the simulator) over the same USB cable as the console. Close the terminal
program first, since only one program can have the port:

```sh
tools/yanarkaze.py send blink.ylk            # -> received blink.ylk: 109 bytes
tools/yanarkaze.py send blink.ylk --run      # and run it, showing what it prints (Ctrl+C stops)
tools/yanarkaze.py send notes.md --as n.txt --port /dev/ttyACM0
tools/yanarkaze.py get room.txt              # and back: a log, say, byte for byte
tools/yanarkaze.py get room.txt -o -         # or straight to the terminal
tools/yanarkaze.py ls                        # the files on the board
```

It finds the port itself when there is one board plugged in, and needs only Python. It types
`recv <file> <size> <crc32>` and sends the file as hex; the board keeps it only if all of it
came and the checksum matches. `get` uses `hex <file>` the same way the other way round.

The autorun is skipped after a watchdog reset, in case it is what hung the board. Settings
are stored on the NUCLEO (last flash page) and in the simulator (`~/.yanarkaze-settings`, or
`$YANARKAZE_SETTINGS`); other boards keep them until reboot.

`help` and tab completion are generated from the command tables in `core/src/shell.rs`; a
test fails if a table entry has no handler.

## Running it

### Desktop simulator (no hardware)

```sh
cargo run -p yanarkaze-sim
```

Ctrl+B presses the button, Ctrl+T puts your finger on the chip (the simulated temperature
rises, try `alert 30` first), Ctrl+D quits. The LED blinks in the terminal's title bar, and
`hang` really freezes the executor: a watchdog thread restarts the process.

### NUCLEO-L452RE

Requires [probe-rs](https://probe.rs) (`cargo install probe-rs-tools --locked`).

```sh
cd boards/nucleo-l452re
cargo run --release              # flash and stream defmt logs
picocom -b 115200 /dev/ttyACM0   # in a second terminal: the shell
```

I2C1 is on the Arduino header, so an SSD1306 OLED (or any I2C sensor) plugs straight in:

| OLED pin | NUCLEO pin                                              |
|----------|---------------------------------------------------------|
| GND      | GND (CN6 power header, or CN5 just below AREF)          |
| VCC      | 3V3 (CN6 power header)                                  |
| SCL      | D15 = PB8 (CN5, the top pin, above SDA)                 |
| SDA      | D14 (CN5, the second pin from the top)                  |

D14 is PB9 on the NUCLEO-L452RE but PB7 on the NUCLEO-L452RE-P; the firmware finds out at
boot from the module's pull-ups, so attach the display before powering up.

Then `i2c scan` should find the display at 0x3C, the logo appears at the next boot, and
`oled dash`, `snake`, `2048`, `top`, `mandel`, `knob`, `plot` and `menu` draw on it.
The blue USER button (PC13) drives `menu`. I2C is blocking on this
board, so a full OLED frame pauses the other tasks for about 25 ms (DMA I2C was tried and
runs into two bugs in embassy-stm32 0.6, see `boards/nucleo-l452re/src/main.rs`).

The hardware commands use the Arduino pins that are wired the same on the NUCLEO-L452RE and
the -P (many others differ between the two). Type them by Arduino name or MCU name:

| Pin       | Can do      | Arduino name |
|-----------|-------------|--------------|
| PA0, PA1  | GPIO, ADC   | A0, A1       |
| PC1, PC0  | GPIO, ADC   | A4, A5       |
| PA10, PB5 | GPIO        | D2, D4       |
| PB3, PB10 | GPIO, PWM   | D3, D6 (both on TIM2, so they share one frequency) |

A colour OLED, the 1.5" 128x128 SSD1351 on SPI, works too (seven pins):

| OLED | NUCLEO      |
|------|-------------|
| GND  | GND         |
| VCC  | 3V3         |
| SCL  | D3 (SPI1 SCK, PB3) |
| SDA  | D4 (SPI1 MOSI, PB5) |
| RES  | D2          |
| DC   | A4          |
| CS   | A5          |

An SPI display cannot say it is there, so switch it on with `oled color on` (and `save` to
keep it on). Every `oled` screen (`dash`, `top`, `plot`, `scope`, `snake`, the menu...)
then shows on it as well, twice as tall and in the colours of a fire; with only the colour
one attached, that is enough. `oled color test` shows colour bars, `oled color mandel` a
full-colour Mandelbrot. While it is on, D2, D3, D4, A4 and A5 belong to it.

For `knob A0 D3`: a potentiometer's outer legs to 3V3 and GND and its middle leg to A0, and
an LED from D3 through a 220-330 ohm resistor to GND.

### Raspberry Pi Pico

Requires [picotool](https://github.com/raspberrypi/picotool). Hold BOOTSEL while plugging the
Pico in, then:

```sh
cd boards/rp-pico
cargo run --release              # flashes over USB and reboots
picocom /dev/ttyACM0             # the Pico shows up as a USB serial port
```

The Pico has no user button, so BOOTSEL doubles as the button once the firmware runs.

### Raspberry Pi Pico 2

Requires `rustup target add thumbv8m.main-none-eabihf`. Hold BOOTSEL while plugging the Pico 2
in, then either:

```sh
cd boards/rp-pico2
cargo run --release              # flashes with picotool
```

or, if picotool cannot reach the board (no udev rule), drag and drop a UF2:

```sh
cargo build --release
picotool uf2 convert target/thumbv8m.main-none-eabihf/release/yanarkaze-rp-pico2 -t elf \
    pico2.uf2 --family rp2350-arm-s
cp pico2.uf2 /run/media/$USER/RP2350/  # the drive the Pico 2 shows in BOOTSEL mode
picocom /dev/ttyACM0
```

Wiring for the hardware commands (`pins` prints the full list):

| Part                | Connect                                                             |
|---------------------|---------------------------------------------------------------------|
| LED                 | GP16 (pin 21) -> 220-330 ohm resistor -> LED long leg; short leg to GND (pin 23) |
| Potentiometer       | outer legs to 3V3 (pin 36) and AGND (pin 33), middle leg to GP26 (pin 31) |
| I2C (OLED, sensors) | SDA to GP4 (pin 6), SCL to GP5 (pin 7), VCC to 3V3 (pin 36), GND to GND (pin 38) |

Then try `fade 16`, `adc 26 watch`, `knob 26 16` and `i2c scan`. With a 128x64 SSD1306
OLED attached the logo appears at boot; try `oled text hello`, `oled dash` and `oled life`
(`oled preview` draws the framebuffer in the terminal, so it works without a display too).
`snake` and `2048` play on the OLED as well, alongside the terminal.

`oled video` plays a 1-bit video at 30 fps (Bad Apple fits in 770 KB of flash). The video
is not in git: make it with `tools/badapple.py <video file>`, which writes
`core/assets/badapple.bin`, then build. Boards without the `video` feature leave it out.

The RP2350's internal pull-downs suffer from erratum E9 (a pin that has been high holds
itself at about 2 V); `gpio <pin> read down` works around it by briefly disabling the input
buffer before reading.

After the first flash, the `bootloader` shell command brings the board back to BOOTSEL mode,
so updates need no replugging.

embassy-rp can only read the BOOTSEL button on the RP2040, so on the Pico 2 the button is
GPIO15 (pin 20) with the internal pull-up: touch it to GND (pin 18), or wire a push button
between them. `mandel` measures in CPU cycles here too, and the M33's FPU makes it fast
(about 9 ms for the whole set).

### nRF52840-DK

```sh
cd boards/nrf52840-dk
cargo run --release              # probe-rs through the on-board J-Link
picocom -b 115200 /dev/ttyACM0
```

### ESP32 (classic, Xtensa)

The classic ESP32 needs Espressif's Rust toolchain for Xtensa, and espflash:

```sh
cargo install espup espflash --locked
espup install --targets esp32
. ~/export-esp.sh                # in every new terminal
cd boards/esp32
cargo run --release              # flashes and opens the serial monitor
```

The console is UART0 through the board's USB-UART chip (CP2102 or CH340, /dev/ttyUSB*),
115200 baud. Opening the port resets the board on most DevKits (DTR/RTS drive EN and
GPIO0), so the banner shows each time. The LED is GPIO2 and the button is BOOT (GPIO0).
`pins` lists the rest: GPIO4/5, 12-19, 23 and 25-27 for gpio and PWM (up to 8 pins at
once, each at its own frequency, 1 Hz to 10 MHz), ADC1 on GPIO32-36 and 39,
I2C on GPIO21 (SDA) and GPIO22 (SCL). The files (384 KB), the temperature log and the
saved settings live at the end of the 4 MB flash, so reflashing the program keeps them.
The die temperature comes from the chip's own sensor, uncalibrated: it reads high.

WiFi (2.4 GHz, WPA/WPA2 with a password, or open): `wifi scan`, `wifi join <name>` (it asks
the password without showing it; `wifi join "Cafe Wifi" pass` works too), `wifi status`,
`wifi off`. A network joined is remembered and joined again at boot. Once the board has an
address, `telnet <ip>` reaches the same shell over the network. Networks that want a user
name (WPA2-Enterprise) or a login page cannot be joined; a phone hotspot can.

### ESP32-C3

Requires `rustup target add riscv32imc-unknown-none-elf` and
[espflash](https://github.com/esp-rs/espflash) (`cargo install espflash --locked`).

```sh
cd boards/esp32c3
cargo run --release              # flashes and opens the serial monitor
```

The LED pin (GPIO8, active low) matches the common "SuperMini" boards; change `EspLed` in
`boards/esp32c3/src/main.rs` for other boards.

## Tests

```sh
cargo test -p yanarkaze-core
```

## Demo ideas

1. `led morse HELLO` and keep typing commands while the LED blinks: tasks run concurrently.
2. `alert 30`, then put your finger on the MCU: an `[alert]` event pops up in the shell.
3. `timer 5 tea`, `timer 8 coffee`, then `ps`: new tasks spawned while the system runs.
4. `mandel` on the Pico 2 and on the Pico: hardware FPU vs. software floats.
5. `snake`, then press the board's button: it pauses the game and the LED starts blinking.
   `top` in between shows which tasks woke up and how often.
6. `hang` blocks the cooperative executor. Nobody feeds the watchdog, the system resets and
   the banner reports why.

## Notes

- `stm32-metapac` 21.0 swaps the `CH17SEL`/`CH18SEL` bits of `ADC_CCR` for STM32L4. Per RM0394
  the temperature sensor is bit 23, so the Nucleo board sets it by hand.
- The Nucleo console uses DMA for TX and a circular DMA buffer for RX, so no input bytes are
  lost while a command is running.
