//! The hardware abstraction: the only things a board has to provide.

use core::fmt;

use heapless::String;

/// A single on/off indicator LED.
pub trait Led {
    fn set(&mut self, on: bool);
}

/// A push button. Implementations should resolve `wait_for_press` as soon as the
/// button goes down (debouncing is handled by the core).
pub trait Button {
    async fn wait_for_press(&mut self);
    async fn wait_for_release(&mut self);
}

/// One sample from the on-chip sensors.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    pub temp_c: f32,
    /// Supply voltage, if the chip can measure it.
    pub vdda_mv: Option<u32>,
}

/// A temperature sensor (usually the one inside the MCU).
pub trait Sensor {
    async fn read(&mut self) -> Reading;
}

/// A watchdog that resets the system if it is not fed in time.
pub trait Watchdog {
    fn start(&mut self);
    fn feed(&mut self);
}

/// A readable memory region, used by the `dump` command to avoid faulting addresses.
#[derive(Clone, Copy, Debug)]
pub struct MemRegion {
    pub start: usize,
    pub end: usize,
    pub name: &'static str,
}

/// Why a pin or bus operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwError {
    /// The board does not offer this at all.
    Unsupported,
    /// No such pin on this board, or not one the shell may touch.
    NoSuchPin,
    /// The pin exists but is not able to do that (e.g. ADC on a digital-only pin).
    WrongPin,
    /// A value outside what the hardware can do (frequency, duty, ...).
    OutOfRange,
    /// No I2C device answered at that address.
    Nack,
    /// The bus did not complete (lost arbitration: noise, missing pull-ups, a short).
    Bus,
    /// The transfer never finished, usually because a device holds SDA or SCL low.
    Timeout,
    /// The pin is taken by something else right now (the colour OLED).
    InUse,
}

impl fmt::Display for HwError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            HwError::Unsupported => "this board does not support that",
            HwError::NoSuchPin => "no such pin (see 'pins')",
            HwError::WrongPin => "that pin cannot do this (see 'pins')",
            HwError::OutOfRange => "value out of range",
            HwError::Nack => "no answer from the device",
            HwError::Bus => "bus error (check wiring and pull-ups)",
            HwError::Timeout => "bus timed out (a device may be holding a line low; try 'i2c reset')",
            HwError::InUse => "that pin is in use by the colour OLED ('oled color off' frees it)",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pull {
    None,
    Up,
    Down,
}

/// How a board names its pins; the shell parses and prints pin numbers this way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinStyle {
    /// `GP16`: the number is the GPIO number (Raspberry Pi Pico).
    Gp,
    /// `PA5`: the number is port * 16 + bit, so PA5 is 5 and PB3 is 19 (STM32).
    Port,
}

/// What a header pin can do, for the `pins` command.
#[derive(Clone, Copy, Debug)]
pub struct PinInfo {
    pub pin: u8,
    pub gpio: bool,
    pub pwm: bool,
    pub adc: bool,
    /// Board-specific remark, e.g. "PWM 3A" or "pin 21".
    pub note: &'static str,
}

/// Static facts about the board, shown by `info` and the boot banner.
pub struct BoardInfo {
    pub board: &'static str,
    pub chip: &'static str,
    pub cpu: &'static str,
    pub cpu_mhz: Option<u32>,
    pub fpu: bool,
    pub flash_kib: Option<u32>,
    pub ram_kib: Option<u32>,
    /// What the user presses for the "button", e.g. "the blue USER button".
    pub button: &'static str,
    /// Extra lines printed under the boot banner.
    pub hints: &'static [&'static str],
}

/// A region of flash a board lends to the core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Area {
    /// The temperature log.
    Log,
    /// The file system.
    Files,
}

/// What ended a [`System::deep_sleep`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    Button,
    /// A key on the console. Its byte is lost: the UART was asleep when it arrived.
    Key,
}

/// The result of a [`System::deep_sleep`].
#[derive(Clone, Copy, Debug)]
pub struct Slept {
    /// Seconds asleep, counted by a clock that keeps running in deep sleep.
    pub secs: u32,
    pub woke_by: Wake,
}

/// A WiFi network found by [`System::wifi_scan`].
#[derive(Clone, Debug)]
pub struct WifiNetwork {
    pub ssid: String<32>,
    /// Signal strength in dBm: -50 is strong, -80 weak.
    pub rssi: i8,
    pub channel: u8,
    /// No password needed.
    pub open: bool,
    /// Asks for a user name as well (WPA2-Enterprise), which `wifi join` cannot do.
    pub enterprise: bool,
}

/// Where the WiFi connection stands, for `wifi status`.
#[derive(Clone, Debug)]
pub struct WifiStatus {
    pub state: WifiState,
    /// The network joined or being joined; empty when there is none.
    pub ssid: String<32>,
    /// The signal of the network joined, in dBm.
    pub rssi: Option<i8>,
    /// The TCP port the shell listens on, once there is an address.
    pub shell_port: Option<u16>,
    /// Whether someone is using the shell over the network right now.
    pub client: bool,
    /// Whether the board joins `ssid` by itself at boot.
    pub remembered: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiState {
    Off,
    /// Joining, or waiting for an address; it keeps trying after a lost connection.
    Joining,
    /// On the network with this IPv4 address.
    Up([u8; 4]),
}

/// Why a WiFi operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetError {
    /// The board has no WiFi.
    Unsupported,
    /// No network by that name answered.
    NotFound,
    /// The network turned the password down.
    WrongPassword,
    /// Joined, but no address came from the router (DHCP).
    NoAddress,
    /// `wifi join` with no name, and no network remembered.
    NothingSaved,
    /// The name or the password is too long (32 and 64 bytes at most).
    TooLong,
    /// The network wants a user name too (WPA2-Enterprise), which the board cannot do.
    Enterprise,
    /// Anything else the radio reported.
    Failed,
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NetError::Unsupported => "this board has no WiFi",
            NetError::NotFound => "no network by that name answered (check the name; 'wifi scan' lists them)",
            NetError::WrongPassword => "the network turned the password down",
            NetError::NoAddress => "joined, but the router gave no address (DHCP)",
            NetError::NothingSaved => "no network remembered yet: wifi join <name> <password>",
            NetError::TooLong => "the name can be 32 bytes and the password 64 at most",
            NetError::Enterprise => {
                "this network asks for a user name as well (WPA2-Enterprise, like an ID number and a \
                 password), which the board cannot do; a phone hotspot works"
            }
            NetError::Failed => "the radio could not do that",
        })
    }
}

/// Everything else the shell needs from the platform.
pub trait System {
    fn info(&self) -> &BoardInfo;

    /// Why the system last reset, e.g. "power on" or "watchdog".
    fn reset_reason(&self) -> &'static str;

    /// A random number, from a hardware RNG where available.
    fn random_u32(&mut self) -> u32;

    /// A unique ID of the chip, as hex.
    fn unique_id(&self) -> Option<String<32>> {
        None
    }

    /// A free-running CPU cycle counter, if the core has one.
    fn cycle_counter(&self) -> Option<u32> {
        None
    }

    /// Memory regions that are safe to read with `dump`.
    fn memory_regions(&self) -> &[MemRegion] {
        &[]
    }

    /// Reads one byte of memory.
    ///
    /// # Safety
    /// `addr` must lie inside one of [`System::memory_regions`].
    unsafe fn read_byte(&self, addr: usize) -> u8 {
        unsafe { core::ptr::read_volatile(addr as *const u8) }
    }

    /// Restarts the system.
    fn reset(&mut self) -> !;

    /// Restarts into the chip's bootloader so new firmware can be flashed without pressing
    /// any buttons. Returns only if the board cannot do that.
    fn enter_bootloader(&mut self) {}

    // -- Pins and buses for the hardware commands. All optional: a board that does not
    // -- implement them simply reports `HwError::Unsupported`.

    /// The header pins the shell may use.
    fn pins(&self) -> &[PinInfo] {
        &[]
    }

    /// How this board names its pins.
    fn pin_style(&self) -> PinStyle {
        PinStyle::Gp
    }

    /// Other names users may type for pins, such as Arduino header labels: `("A0", 0)`.
    fn pin_aliases(&self) -> &[(&'static str, u8)] {
        &[]
    }

    /// Pins the board keeps for itself, with what they do (shown by `pins`).
    fn reserved_pins(&self) -> &[(&'static str, &'static str)] {
        &[]
    }

    /// Drives a pin as a push-pull output.
    fn gpio_write(&mut self, _pin: u8, _high: bool) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    /// Turns a pin into an input with the given pull and reads it.
    fn gpio_read(&mut self, _pin: u8, _pull: Pull) -> Result<bool, HwError> {
        Err(HwError::Unsupported)
    }

    /// Starts PWM on a pin, `duty` in per mille (0..=1000). Returns the frequency actually set.
    fn pwm_set(&mut self, _pin: u8, _freq_hz: u32, _duty: u16) -> Result<u32, HwError> {
        Err(HwError::Unsupported)
    }

    /// Reads an analog pin, in millivolts.
    async fn adc_read(&mut self, _pin: u8) -> Result<u32, HwError> {
        Err(HwError::Unsupported)
    }

    /// Where the I2C bus is, e.g. "SDA GP4 (pin 6), SCL GP5 (pin 7)".
    /// Samples an analog pin `buf.len()` times, `interval_us` apart (or as fast as the board
    /// can, if that is slower), in millivolts, for `scope`. Returns the interval it really
    /// managed, in nanoseconds. Boards with a cycle counter should override this: the default
    /// paces samples with the async timer, which is too coarse for fast signals.
    async fn adc_capture(&mut self, pin: u8, buf: &mut [u16], interval_us: u32) -> Result<u32, HwError> {
        let start = embassy_time::Instant::now();
        for v in buf.iter_mut() {
            *v = self.adc_read(pin).await?.min(u16::MAX as u32) as u16;
            embassy_time::Timer::after_micros(interval_us as u64).await;
        }
        let elapsed_ns = start.elapsed().as_micros() * 1000;
        Ok((elapsed_ns / buf.len().max(1) as u64).min(u32::MAX as u64) as u32)
    }

    /// Flash set aside for `area`: (pages, bytes per page). `None` (the default) means the
    /// board has none. The log ([`crate::log`]) and the files ([`crate::ember`]) each get one.
    fn flash_area(&self, _area: Area) -> Option<(usize, usize)> {
        None
    }

    /// Reads `buf.len()` bytes at `offset` in `area`.
    fn area_read(&mut self, _area: Area, _offset: usize, _buf: &mut [u8]) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    /// Writes `data` at `offset` in `area`. Both are multiples of 8, and the bytes have been
    /// erased since they were last written.
    fn area_write(&mut self, _area: Area, _offset: usize, _data: &[u8]) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    /// Erases page `page` of `area` to 0xFF.
    fn area_erase(&mut self, _area: Area, _page: usize) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    /// Stops the CPU and most clocks until the button is pressed or a key arrives on the
    /// console, and returns when awake again with every clock back. This blocks: nothing
    /// runs while the chip sleeps, and the time it slept does not count as uptime. The board
    /// keeps its watchdog fed meanwhile. The default is `Unsupported`, and `sleep` then
    /// waits in the executor's ordinary idle sleep instead.
    fn deep_sleep(&mut self) -> Result<Slept, HwError> {
        Err(HwError::Unsupported)
    }

    /// The deepest the stack has gone since boot, and its size, in bytes: (used, total).
    /// A board that paints its stack at boot can tell; `None` otherwise.
    fn stack_usage(&self) -> Option<(usize, usize)> {
        None
    }

    /// Typical current drawn by the microcontroller alone, awake and in [`Self::deep_sleep`],
    /// in microamps, for the estimate in `info`.
    fn power_estimate(&self) -> Option<(u32, u32)> {
        None
    }

    /// Takes (`true`) or releases the pins of a colour OLED on SPI (an SSD1351, 128x128),
    /// and pulses its reset line. See [`crate::rgb`].
    fn rgb_enable(&mut self, _on: bool) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    /// Sends a command to the colour OLED, with its parameters (DC low for the command byte,
    /// high for the rest).
    fn rgb_command(&mut self, _cmd: u8, _params: &[u8]) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    /// Sends pixel data to the colour OLED (DC high).
    fn rgb_data(&mut self, _data: &[u8]) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    /// How to wire the colour OLED, for messages; `None` if the board has no pins for it.
    fn rgb_pins(&self) -> Option<&'static str> {
        None
    }

    fn i2c_pins(&self) -> Option<&'static str> {
        None
    }

    /// Changes the I2C clock; returns the frequency set.
    fn i2c_set_speed(&mut self, _hz: u32) -> Result<u32, HwError> {
        Err(HwError::Unsupported)
    }

    /// Frees a stuck bus (clocks SCL until a device lets go of SDA, then sends a STOP) and
    /// resets the controller. Returns whether (SDA, SCL) are high (free) afterwards.
    fn i2c_recover(&mut self) -> Result<(bool, bool), HwError> {
        Err(HwError::Unsupported)
    }

    /// With the board's own pull-ups off and weak pull-downs on, whether (SDA, SCL) still
    /// read high: then a powered module's pull-up resistors are on that line.
    fn i2c_pulled_up(&mut self) -> Result<(bool, bool), HwError> {
        Err(HwError::Unsupported)
    }

    async fn i2c_write(&mut self, _addr: u8, _bytes: &[u8]) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    async fn i2c_read(&mut self, _addr: u8, _buf: &mut [u8]) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    /// Writes `bytes` (usually a register number), then reads `buf` in one transaction.
    async fn i2c_write_read(&mut self, _addr: u8, _bytes: &[u8], _buf: &mut [u8]) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    // -- Settings storage (aliases, autorun). Optional too.

    /// Reads the stored settings into `buf` (the whole area; erased flash reads as 0xFF).
    /// The shell checks the content itself, so this does not need to.
    fn settings_load(&mut self, _buf: &mut [u8]) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    /// Replaces the stored settings with `data` (at most `settings::BLOB_MAX` bytes); an
    /// empty slice just erases them.
    fn settings_store(&mut self, _data: &[u8]) -> Result<(), HwError> {
        Err(HwError::Unsupported)
    }

    // -- WiFi. Optional: the defaults say the board has none.

    /// Looks for networks and fills `out`, strongest first.
    async fn wifi_scan(&mut self, _out: &mut heapless::Vec<WifiNetwork, 16>) -> Result<(), NetError> {
        Err(NetError::Unsupported)
    }

    /// Joins `network` (name, password; an empty password for an open network), or the
    /// remembered one for `None`, and waits for an address. The board remembers a network
    /// it joined and joins it by itself at boot.
    async fn wifi_join(&mut self, _network: Option<(&str, &str)>) -> Result<[u8; 4], NetError> {
        Err(NetError::Unsupported)
    }

    /// Where the connection stands; `None` if the board has no WiFi.
    fn wifi_status(&mut self) -> Option<WifiStatus> {
        None
    }

    /// Leaves the network and stops joining it at boot (it stays remembered for
    /// `wifi join` with no arguments).
    async fn wifi_off(&mut self) -> Result<(), NetError> {
        Err(NetError::Unsupported)
    }

    /// Blocks forever without yielding to the executor, so the watchdog fires.
    fn hang(&mut self) -> ! {
        loop {
            core::hint::spin_loop();
        }
    }
}
