//! yanarkaze on the classic ESP32 (Xtensa LX6, 240 MHz; it runs on the first core).
//!
//!   console  -> UART0 on GPIO1 (TX) / GPIO3 (RX), 115200 baud, through the board's USB-UART
//!               chip (CP2102 or CH340): it shows up as /dev/ttyUSB*
//!   LED      -> GPIO2 (the blue LED on most DevKit boards, active high)
//!   button   -> the BOOT button on GPIO0 (active low, GPIO interrupt)
//!   sensor   -> the on-chip temperature sensor, read through its registers (esp-hal has no
//!               driver for it on this chip). It is uncalibrated: good for "warmer / colder".
//!   watchdog -> TIMG1 main watchdog, 2 s timeout
//!   RNG      -> hardware RNG
//!   pins     -> GPIO4/5, 12-19, 23, 25-27 for gpio and PWM (LEDC, up to 8 pins at once);
//!               GPIO32-36 and 39 for adc (ADC1, which keeps working once WiFi is on);
//!               I2C0 on GPIO21 (SDA) and GPIO22 (SCL)
//!   flash    -> the files, the temperature log and the settings sit at the end of the 4 MB
//!               flash, past the program; reflashing the program leaves them alone
//!
//! The executor and the embassy-time driver come from esp-rtos.

#![no_std]
#![no_main]

use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_executor::Spawner;
use embassy_time::{Duration as EmbassyDuration, Timer, with_timeout};
use esp_hal::analog::adc::{Adc, AdcCalLine, AdcConfig, AdcPin, Attenuation};
use esp_hal::gpio::{Flex, Input, InputConfig, Level, Output, OutputConfig, OutputSignal, Pull};
use esp_hal::i2c::master::{self as i2c, I2c};
use esp_hal::peripherals::{ADC1, GPIO32, GPIO33, GPIO34, GPIO35, GPIO36, GPIO39, LEDC, SENS, TIMG1};
use esp_hal::rng::Rng;
use esp_hal::time::{Duration, Rate};
use esp_hal::timer::timg::{MwdtStage, TimerGroup, Wdt};
use esp_hal::uart::{self, Uart};
use esp_hal::{Async, Blocking, efuse};
use esp_storage::FlashStorage;
use heapless::String;
use static_cell::StaticCell;
use yanarkaze_core::{
    Area, BoardInfo, Button, HwError, Led, MemRegion, NetError, PinInfo, Reading, Sensor, System, Watchdog,
    WifiNetwork, WifiStatus,
};

mod wifi;

esp_bootloader_esp_idf::esp_app_desc!();

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    // Nobody feeds the watchdog any more, so the chip resets itself shortly.
    loop {
        core::hint::spin_loop();
    }
}

static INFO: BoardInfo = BoardInfo {
    board: "ESP32 DevKit",
    chip: "ESP32",
    cpu: "Xtensa LX6",
    cpu_mhz: Some(240),
    fpu: true,
    flash_kib: Some(4096),
    ram_kib: Some(520),
    button: "the BOOT button",
    hints: &[
        "console over the USB-UART chip (UART0, 115200 baud); the LED is on GPIO2",
        "'pins' shows what each pin can do; I2C is on GPIO21 (SDA) and GPIO22 (SCL)",
    ],
};

static REGIONS: [MemRegion; 2] = [
    MemRegion { start: 0x3FF9_0000, end: 0x3FFA_0000, name: "internal ROM (data bus)" },
    MemRegion { start: 0x3FFA_E000, end: 0x4000_0000, name: "internal SRAM (data bus)" },
];

static PINS: [PinInfo; 20] = [
    PinInfo { pin: 4, gpio: true, pwm: true, adc: false, note: "" },
    PinInfo { pin: 5, gpio: true, pwm: true, adc: false, note: "strapping pin: keep it high at boot" },
    PinInfo { pin: 12, gpio: true, pwm: true, adc: false, note: "strapping pin: keep it low at boot" },
    PinInfo { pin: 13, gpio: true, pwm: true, adc: false, note: "" },
    PinInfo { pin: 14, gpio: true, pwm: true, adc: false, note: "" },
    PinInfo { pin: 15, gpio: true, pwm: true, adc: false, note: "strapping pin" },
    PinInfo { pin: 16, gpio: true, pwm: true, adc: false, note: "" },
    PinInfo { pin: 17, gpio: true, pwm: true, adc: false, note: "" },
    PinInfo { pin: 18, gpio: true, pwm: true, adc: false, note: "" },
    PinInfo { pin: 19, gpio: true, pwm: true, adc: false, note: "" },
    PinInfo { pin: 23, gpio: true, pwm: true, adc: false, note: "" },
    PinInfo { pin: 25, gpio: true, pwm: true, adc: false, note: "" },
    PinInfo { pin: 26, gpio: true, pwm: true, adc: false, note: "" },
    PinInfo { pin: 27, gpio: true, pwm: true, adc: false, note: "" },
    PinInfo { pin: 32, gpio: false, pwm: false, adc: true, note: "ADC1 ch4" },
    PinInfo { pin: 33, gpio: false, pwm: false, adc: true, note: "ADC1 ch5" },
    PinInfo { pin: 34, gpio: false, pwm: false, adc: true, note: "ADC1 ch6, input only" },
    PinInfo { pin: 35, gpio: false, pwm: false, adc: true, note: "ADC1 ch7, input only" },
    PinInfo { pin: 36, gpio: false, pwm: false, adc: true, note: "ADC1 ch0 (VP), input only" },
    PinInfo { pin: 39, gpio: false, pwm: false, adc: true, note: "ADC1 ch3 (VN), input only" },
];

static RESERVED: [(&str, &str); 6] = [
    ("GP0", "the BOOT button"),
    ("GP1, GP3", "the console (UART0 TX / RX)"),
    ("GP2", "the LED"),
    ("GP6-11", "the SPI flash"),
    ("GP21, GP22", "I2C0 SDA / SCL"),
    ("GP37, GP38", "not on the header"),
];

// ---------------------------------------------------------------------------
// Flash layout
// ---------------------------------------------------------------------------

const FLASH_SIZE: u32 = 4 * 1024 * 1024;
/// The ESP32 erases its flash 4 KB at a time.
const SECTOR: u32 = FlashStorage::SECTOR_SIZE;
/// ember is built for 2 KB pages. Each of its pages gets a sector of its own (the second
/// half stays unused), so erasing one page never touches another.
const FILE_PAGE: u32 = yanarkaze_core::ember::PAGE as u32;
const FILES_PAGES: u32 = 192;
const LOG_PAGES: u32 = 16;
const SETTINGS_OFFSET: u32 = FLASH_SIZE - SECTOR;
const LOG_OFFSET: u32 = SETTINGS_OFFSET - LOG_PAGES * SECTOR;
const FILES_OFFSET: u32 = LOG_OFFSET - FILES_PAGES * SECTOR;
/// The remembered WiFi network, in the sector below the files: "YWF1", joined at boot (0 or
/// 1), the name's length, the password's length, a spare byte, the name (32 bytes), the
/// password (64 bytes).
const WIFI_OFFSET: u32 = FILES_OFFSET - SECTOR;
const WIFI_MAGIC: &[u8; 4] = b"YWF1";
const WIFI_RECORD: usize = 104;

/// The network remembered in flash, if there is one, and whether to join it at boot.
fn wifi_load(flash: &mut FlashStorage) -> Option<(wifi::Network, bool)> {
    let mut record = [0u8; WIFI_RECORD];
    flash.read(WIFI_OFFSET, &mut record).ok()?;
    if &record[..4] != WIFI_MAGIC || record[5] as usize > 32 || record[6] as usize > 64 {
        return None;
    }
    let ssid = core::str::from_utf8(&record[8..8 + record[5] as usize]).ok()?;
    let password = core::str::from_utf8(&record[40..40 + record[6] as usize]).ok()?;
    Some((wifi::Network::new(ssid, password).ok()?, record[4] == 1))
}
/// Where the program starts: the app partition of espflash's default partition table.
const APP_OFFSET: u32 = 0x1_0000;

/// Set at boot if the program ends before the files start; nothing touches the flash
/// areas otherwise, should the firmware ever grow that far.
static AREAS_FREE: AtomicBool = AtomicBool::new(false);

/// The end of the program image in flash, from the segment table in its header (the ESP
/// app image format: a 24-byte header, then each segment's 8-byte header and its data).
fn image_end(flash: &mut FlashStorage) -> Option<u32> {
    let mut header = [0u8; 24];
    flash.read(APP_OFFSET, &mut header).ok()?;
    if header[0] != 0xE9 {
        return None;
    }
    let mut at = APP_OFFSET + 24;
    for _ in 0..header[1] {
        let mut seg = [0u8; 8];
        flash.read(at, &mut seg).ok()?;
        at += 8 + u32::from_le_bytes([seg[4], seg[5], seg[6], seg[7]]);
    }
    // The checksum byte and padding, and the SHA-256 digest after it.
    Some(at + 16 + 32)
}

// ---------------------------------------------------------------------------
// Trait implementations
// ---------------------------------------------------------------------------

struct EspLed(Output<'static>);

impl Led for EspLed {
    fn set(&mut self, on: bool) {
        self.0.set_level(if on { Level::High } else { Level::Low });
    }
}

struct BootButton(Input<'static>);

impl Button for BootButton {
    async fn wait_for_press(&mut self) {
        self.0.wait_for_falling_edge().await;
    }

    async fn wait_for_release(&mut self) {
        self.0.wait_for_high().await;
    }
}

/// The ESP32's internal temperature sensor, driven the way ESP-IDF's old
/// `temprature_sens_read()` does. It gives raw degrees Fahrenheit with a large per-chip offset.
struct DieSensor(SENS<'static>);

impl DieSensor {
    fn new(sens: SENS<'static>) -> Self {
        let r = sens.register_block();
        r.sar_meas_wait2().modify(|_, w| unsafe { w.force_xpd_sar().bits(3) });
        r.sar_tsens_ctrl().modify(|_, w| unsafe {
            w.tsens_clk_div().bits(10);
            w.tsens_power_up().clear_bit();
            w.tsens_dump_out().clear_bit();
            w.tsens_power_up_force().set_bit()
        });
        r.sar_tsens_ctrl().modify(|_, w| w.tsens_power_up().set_bit());
        DieSensor(sens)
    }
}

impl Sensor for DieSensor {
    async fn read(&mut self) -> Reading {
        let r = self.0.register_block();
        r.sar_tsens_ctrl().modify(|_, w| w.tsens_dump_out().clear_bit());
        r.sar_tsens_ctrl().modify(|_, w| w.tsens_dump_out().set_bit());
        Timer::after_micros(50).await;
        let fahrenheit = r.sar_slave_addr3().read().tsens_out().bits() as f32;
        Reading { temp_c: (fahrenheit - 32.0) / 1.8, vdda_mv: None }
    }
}

struct EspWatchdog(Wdt<TIMG1<'static>>);

impl Watchdog for EspWatchdog {
    fn start(&mut self) {
        self.0.set_timeout(MwdtStage::Stage0, Duration::from_millis(2000));
        self.0.enable();
    }

    fn feed(&mut self) {
        self.0.feed();
    }
}

type Cal = AdcCalLine<ADC1<'static>>;

/// The ADC1 pins. Each has a type of its own in esp-hal, hence one field each.
struct AdcBank {
    adc: Adc<'static, ADC1<'static>, Blocking>,
    p32: AdcPin<GPIO32<'static>, ADC1<'static>, Cal>,
    p33: AdcPin<GPIO33<'static>, ADC1<'static>, Cal>,
    p34: AdcPin<GPIO34<'static>, ADC1<'static>, Cal>,
    p35: AdcPin<GPIO35<'static>, ADC1<'static>, Cal>,
    p36: AdcPin<GPIO36<'static>, ADC1<'static>, Cal>,
    p39: AdcPin<GPIO39<'static>, ADC1<'static>, Cal>,
}

impl AdcBank {
    /// One conversion, in millivolts (the line calibration from eFuse already applied).
    async fn read(&mut self, pin: u8) -> Option<u16> {
        macro_rules! sample {
            ($p:expr) => {
                loop {
                    match self.adc.read_oneshot($p) {
                        Ok(mv) => break mv,
                        Err(nb::Error::WouldBlock) => Timer::after_micros(20).await,
                        Err(nb::Error::Other(())) => return None,
                    }
                }
            };
        }
        Some(match pin {
            32 => sample!(&mut self.p32),
            33 => sample!(&mut self.p33),
            34 => sample!(&mut self.p34),
            35 => sample!(&mut self.p35),
            36 => sample!(&mut self.p36),
            39 => sample!(&mut self.p39),
            _ => return None,
        })
    }
}

const I2C_TIMEOUT: EmbassyDuration = EmbassyDuration::from_millis(50);

// ---------------------------------------------------------------------------
// PWM: the LED controller (LEDC), driven through its registers
// ---------------------------------------------------------------------------

/// LEDC counts the 80 MHz APB clock.
const PWM_CLOCK_HZ: u64 = 80_000_000;
const PWM_HZ: core::ops::RangeInclusive<u32> = 1..=10_000_000;
/// As many pins as LEDC has channels and timers: eight, four high-speed and four low-speed.
/// Each pin gets a channel and a timer of its own, so each keeps its own frequency.
const PWM_SLOTS: usize = 8;

const PWM_SIGNALS: [OutputSignal; PWM_SLOTS] = [
    OutputSignal::LEDC_HS_SIG0,
    OutputSignal::LEDC_HS_SIG1,
    OutputSignal::LEDC_HS_SIG2,
    OutputSignal::LEDC_HS_SIG3,
    OutputSignal::LEDC_LS_SIG0,
    OutputSignal::LEDC_LS_SIG1,
    OutputSignal::LEDC_LS_SIG2,
    OutputSignal::LEDC_LS_SIG3,
];

/// The timer settings for `freq_hz`: (divider in 1/256ths, duty resolution in bits, the
/// frequency that gives). Of the finest few resolutions that let the divider be at least
/// 1, the one that comes closest to `freq_hz`: the divider has only 8 fractional bits, so
/// 1 kHz at 16 bits would be 1001.6 Hz, but at 14 bits exactly 1000.
fn pwm_timing(freq_hz: u32) -> (u32, u8, u32) {
    let freq = freq_hz as u64;
    let ticks = PWM_CLOCK_HZ / freq; // per period, undivided
    let finest = (63 - ticks.max(2).leading_zeros()).min(20) as u8;
    let mut best = (0, 0, 0, u64::MAX);
    for bits in (finest.saturating_sub(4).max(1)..=finest).rev() {
        // The divider has 10 integer bits and 8 fractional ones.
        let div = ((PWM_CLOCK_HZ << 8) + (freq << bits) / 2) / (freq << bits);
        let div = div.clamp(256, (1 << 18) - 1);
        let actual = (PWM_CLOCK_HZ << 8) / (div << bits);
        let error = actual.abs_diff(freq);
        if error < best.3 {
            best = (div as u32, bits, actual as u32, error);
        }
    }
    (best.0, best.1, best.2)
}

/// Sets up channel and timer `slot` (0-3 high-speed, 4-7 low-speed) for `freq_hz` at
/// `duty` per mille; returns the frequency set.
fn pwm_configure(slot: usize, freq_hz: u32, duty: u16) -> u32 {
    let (div, bits, actual) = pwm_timing(freq_hz);
    // Full on is 2^bits; the duty register has 4 fractional bits below that.
    let level = ((1u64 << bits) * duty as u64 / 1000) as u32;
    let ledc = LEDC::regs();
    let n = slot % 4;
    if slot < 4 {
        ledc.hstimer(n).conf().write(|w| unsafe {
            w.tick_sel().set_bit(); // APB
            // Its reset value holds the timer in reset; write() starts from that.
            w.rst().clear_bit();
            w.pause().clear_bit();
            w.div_num().bits(div);
            w.duty_res().bits(bits)
        });
        let ch = ledc.hsch(n);
        ch.hpoint().write(|w| unsafe { w.hpoint().bits(0) });
        ch.duty().write(|w| unsafe { w.duty().bits(level << 4) });
        ch.conf0().write(|w| unsafe { w.timer_sel().bits(n as u8).sig_out_en().set_bit() });
        ch.conf1().write(|w| unsafe {
            w.duty_start().set_bit();
            w.duty_inc().set_bit();
            w.duty_num().bits(1);
            w.duty_cycle().bits(1);
            w.duty_scale().bits(0)
        });
    } else {
        ledc.lstimer(n).conf().write(|w| unsafe {
            w.tick_sel().set_bit(); // SLOW_CLK, which is APB (set in main)
            w.rst().clear_bit();
            w.pause().clear_bit();
            w.div_num().bits(div);
            w.duty_res().bits(bits)
        });
        ledc.lstimer(n).conf().modify(|_, w| w.para_up().set_bit());
        let ch = ledc.lsch(n);
        ch.hpoint().write(|w| unsafe { w.hpoint().bits(0) });
        ch.duty().write(|w| unsafe { w.duty().bits(level << 4) });
        ch.conf0().write(|w| unsafe { w.timer_sel().bits(n as u8).sig_out_en().set_bit() });
        ch.conf1().write(|w| unsafe {
            w.duty_start().set_bit();
            w.duty_inc().set_bit();
            w.duty_num().bits(1);
            w.duty_cycle().bits(1);
            w.duty_scale().bits(0)
        });
        ch.conf0().modify(|_, w| w.para_up().set_bit());
    }
    actual
}

/// Stops channel `slot`, its output idle low.
fn pwm_stop(slot: usize) {
    let ledc = LEDC::regs();
    let n = slot % 4;
    if slot < 4 {
        ledc.hsch(n).conf0().write(|w| w.sig_out_en().clear_bit());
        ledc.hstimer(n).conf().modify(|_, w| w.pause().set_bit());
    } else {
        ledc.lsch(n).conf0().write(|w| w.sig_out_en().clear_bit().para_up().set_bit());
        ledc.lstimer(n).conf().modify(|_, w| w.pause().set_bit().para_up().set_bit());
    }
}

struct EspSystem {
    rng: Rng,
    reset_reason: &'static str,
    flash: FlashStorage<'static>,
    /// The user pins, indexed by GPIO number.
    gpios: [Option<Flex<'static>>; 40],
    adc: AdcBank,
    i2c: I2c<'static, Async>,
    i2c_config: i2c::Config,
    /// Which pin each LEDC channel drives.
    pwm: [Option<u8>; PWM_SLOTS],
    /// Kept so LEDC stays clocked.
    _ledc: esp_hal::ledc::Ledc<'static>,
    /// Whether the radio started; without it there is no WiFi task to ask.
    wifi_up: bool,
    /// The network remembered in flash, and whether it is joined at boot.
    wifi_saved: Option<(wifi::Network, bool)>,
}

impl EspSystem {
    fn flex(&mut self, pin: u8) -> Result<&mut Flex<'static>, HwError> {
        let is_adc = PINS.iter().any(|p| p.pin == pin && p.adc);
        match self.gpios.get_mut(pin as usize).and_then(Option::as_mut) {
            Some(flex) => Ok(flex),
            None if is_adc => Err(HwError::WrongPin),
            None => Err(HwError::NoSuchPin),
        }
    }

    /// Remembers `net` in flash (and whether to join it at boot).
    fn wifi_remember(&mut self, net: wifi::Network, at_boot: bool) {
        self.wifi_saved = Some((net.clone(), at_boot));
        if !AREAS_FREE.load(Ordering::Relaxed) {
            return;
        }
        let mut record = [0xFFu8; WIFI_RECORD];
        record[..4].copy_from_slice(WIFI_MAGIC);
        record[4] = at_boot as u8;
        record[5] = net.ssid.len() as u8;
        record[6] = net.password.len() as u8;
        record[8..8 + net.ssid.len()].copy_from_slice(net.ssid.as_bytes());
        record[40..40 + net.password.len()].copy_from_slice(net.password.as_bytes());
        if self.flash.erase(WIFI_OFFSET, WIFI_OFFSET + SECTOR).is_ok() {
            let _ = self.flash.write_nor(WIFI_OFFSET, &record);
        }
    }

    /// Asks the WiFi task to do `command` and waits for its answer.
    async fn wifi_ask(&mut self, command: wifi::Command) -> Result<wifi::Reply, NetError> {
        if !self.wifi_up {
            return Err(NetError::Failed);
        }
        wifi::COMMANDS.send(command).await;
        Ok(wifi::REPLIES.receive().await)
    }

    /// Hands a pin back to the GPIO block after it was used for PWM, and frees its channel.
    fn unmux_pwm(&mut self, pin: u8) {
        if let Some(slot) = self.pwm.iter().position(|&p| p == Some(pin)) {
            pwm_stop(slot);
            self.pwm[slot] = None;
            if let Some(flex) = self.gpios[pin as usize].as_ref() {
                PWM_SIGNALS[slot].disconnect_from(flex);
            }
        }
    }

    fn area_span(area: Area) -> (u32, u32) {
        match area {
            Area::Log => (LOG_OFFSET, LOG_PAGES),
            Area::Files => (FILES_OFFSET, FILES_PAGES),
        }
    }

    /// The page size the core sees for `area`.
    fn page_size(area: Area) -> u32 {
        match area {
            Area::Log => SECTOR,
            Area::Files => FILE_PAGE,
        }
    }

    /// The flash address of `len` bytes at `offset` in `area`, checked to stay inside one
    /// page of it, clear of the program.
    fn area_addr(area: Area, offset: usize, len: usize) -> Result<u32, HwError> {
        let (start, pages) = Self::area_span(area);
        let page_size = Self::page_size(area) as usize;
        let (page, within) = (offset / page_size, offset % page_size);
        if !AREAS_FREE.load(Ordering::Relaxed) || page >= pages as usize || within + len > page_size {
            return Err(HwError::OutOfRange);
        }
        Ok(start + page as u32 * SECTOR + within as u32)
    }

    /// Runs `f` on each part of `len` bytes at `offset` that stays within one page.
    fn per_page(
        area: Area,
        offset: usize,
        len: usize,
        mut f: impl FnMut(u32, core::ops::Range<usize>) -> Result<(), HwError>,
    ) -> Result<(), HwError> {
        let page_size = Self::page_size(area) as usize;
        let mut done = 0;
        while done < len {
            let at = offset + done;
            let n = (page_size - at % page_size).min(len - done);
            f(Self::area_addr(area, at, n)?, done..done + n)?;
            done += n;
        }
        Ok(())
    }
}

fn i2c_error(e: i2c::Error) -> HwError {
    match e {
        i2c::Error::AcknowledgeCheckFailed(_) => HwError::Nack,
        i2c::Error::Timeout => HwError::Timeout,
        i2c::Error::AddressInvalid(_) => HwError::OutOfRange,
        _ => HwError::Bus,
    }
}

fn i2c_result(r: Result<Result<(), i2c::Error>, embassy_time::TimeoutError>) -> Result<(), HwError> {
    match r {
        Ok(r) => r.map_err(i2c_error),
        Err(_) => Err(HwError::Timeout),
    }
}

impl System for EspSystem {
    fn info(&self) -> &BoardInfo {
        &INFO
    }

    fn reset_reason(&self) -> &'static str {
        self.reset_reason
    }

    fn random_u32(&mut self) -> u32 {
        self.rng.random()
    }

    fn unique_id(&self) -> Option<String<32>> {
        // The factory-programmed base MAC address is unique per chip.
        let mut id = String::new();
        for byte in efuse::base_mac_address().as_bytes() {
            let _ = write!(id, "{byte:02X}");
        }
        Some(id)
    }

    fn memory_regions(&self) -> &[MemRegion] {
        &REGIONS
    }

    fn reset(&mut self) -> ! {
        esp_hal::system::software_reset()
    }

    fn pins(&self) -> &[PinInfo] {
        &PINS
    }

    fn reserved_pins(&self) -> &[(&'static str, &'static str)] {
        &RESERVED
    }

    fn gpio_write(&mut self, pin: u8, high: bool) -> Result<(), HwError> {
        self.flex(pin)?;
        self.unmux_pwm(pin);
        let flex = self.flex(pin)?;
        flex.set_level(if high { Level::High } else { Level::Low });
        flex.set_output_enable(true);
        Ok(())
    }

    fn gpio_read(&mut self, pin: u8, pull: yanarkaze_core::Pull) -> Result<bool, HwError> {
        self.flex(pin)?;
        self.unmux_pwm(pin);
        let flex = self.flex(pin)?;
        flex.set_output_enable(false);
        flex.apply_input_config(&InputConfig::default().with_pull(match pull {
            yanarkaze_core::Pull::None => Pull::None,
            yanarkaze_core::Pull::Up => Pull::Up,
            yanarkaze_core::Pull::Down => Pull::Down,
        }));
        flex.set_input_enable(true);
        // ~10 us for the pull to charge the pin.
        let start = esp_hal::time::Instant::now();
        while start.elapsed() < Duration::from_micros(10) {}
        Ok(flex.is_high())
    }

    fn pwm_set(&mut self, pin: u8, freq_hz: u32, duty: u16) -> Result<u32, HwError> {
        self.flex(pin)?;
        if !PWM_HZ.contains(&freq_hz) || duty > 1000 {
            return Err(HwError::OutOfRange);
        }
        let slot = match self.pwm.iter().position(|&p| p == Some(pin)) {
            Some(slot) => slot,
            // All eight channels busy: a ninth pin cannot have one.
            None => self.pwm.iter().position(Option::is_none).ok_or(HwError::OutOfRange)?,
        };
        let actual = pwm_configure(slot, freq_hz, duty);
        if self.pwm[slot].is_none() {
            self.pwm[slot] = Some(pin);
            let flex = self.flex(pin)?;
            flex.set_output_enable(true);
            PWM_SIGNALS[slot].connect_to(flex);
        }
        Ok(actual)
    }

    async fn adc_read(&mut self, pin: u8) -> Result<u32, HwError> {
        if PINS.iter().any(|p| p.pin == pin && p.adc) {
            self.adc.read(pin).await.map(u32::from).ok_or(HwError::Bus)
        } else if self.gpios.get(pin as usize).is_some_and(Option::is_some) {
            Err(HwError::WrongPin)
        } else {
            Err(HwError::NoSuchPin)
        }
    }

    fn i2c_pins(&self) -> Option<&'static str> {
        Some("SDA GPIO21, SCL GPIO22")
    }

    fn i2c_set_speed(&mut self, hz: u32) -> Result<u32, HwError> {
        let config = self.i2c_config.with_frequency(Rate::from_hz(hz));
        self.i2c.apply_config(&config).map_err(|_| HwError::OutOfRange)?;
        self.i2c_config = config;
        Ok(hz)
    }

    async fn i2c_write(&mut self, addr: u8, bytes: &[u8]) -> Result<(), HwError> {
        i2c_result(with_timeout(I2C_TIMEOUT, self.i2c.write_async(addr, bytes)).await)
    }

    async fn i2c_read(&mut self, addr: u8, buf: &mut [u8]) -> Result<(), HwError> {
        i2c_result(with_timeout(I2C_TIMEOUT, self.i2c.read_async(addr, buf)).await)
    }

    async fn i2c_write_read(&mut self, addr: u8, bytes: &[u8], buf: &mut [u8]) -> Result<(), HwError> {
        i2c_result(with_timeout(I2C_TIMEOUT, self.i2c.write_read_async(addr, bytes, buf)).await)
    }

    fn flash_area(&self, area: Area) -> Option<(usize, usize)> {
        let (_, pages) = Self::area_span(area);
        AREAS_FREE.load(Ordering::Relaxed).then_some((pages as usize, Self::page_size(area) as usize))
    }

    fn area_read(&mut self, area: Area, offset: usize, buf: &mut [u8]) -> Result<(), HwError> {
        let flash = &mut self.flash;
        Self::per_page(area, offset, buf.len(), |addr, part| flash.read(addr, &mut buf[part]).map_err(|_| HwError::Bus))
    }

    fn area_write(&mut self, area: Area, offset: usize, data: &[u8]) -> Result<(), HwError> {
        let flash = &mut self.flash;
        Self::per_page(area, offset, data.len(), |addr, part| {
            flash.write_nor(addr, &data[part]).map_err(|_| HwError::Bus)
        })
    }

    fn area_erase(&mut self, area: Area, page: usize) -> Result<(), HwError> {
        let addr = Self::area_addr(area, page * Self::page_size(area) as usize, 0)?;
        self.flash.erase(addr, addr + SECTOR).map_err(|_| HwError::Bus)
    }

    async fn wifi_scan(&mut self, out: &mut heapless::Vec<WifiNetwork, 16>) -> Result<(), NetError> {
        match self.wifi_ask(wifi::Command::Scan).await? {
            wifi::Reply::Scanned(found) => {
                *out = found;
                Ok(())
            }
            wifi::Reply::Failed(e) => Err(e),
            _ => Err(NetError::Failed),
        }
    }

    async fn wifi_join(&mut self, network: Option<(&str, &str)>) -> Result<[u8; 4], NetError> {
        let net = match network {
            Some((ssid, password)) => wifi::Network::new(ssid, password)?,
            None => self.wifi_saved.as_ref().map(|(net, _)| net.clone()).ok_or(NetError::NothingSaved)?,
        };
        match self.wifi_ask(wifi::Command::Join(net.clone())).await? {
            wifi::Reply::Joined(ip) => {
                self.wifi_remember(net, true);
                Ok(ip)
            }
            wifi::Reply::Failed(NetError::NoAddress) => {
                self.wifi_remember(net, true);
                Err(NetError::NoAddress)
            }
            wifi::Reply::Failed(e) => Err(e),
            _ => Err(NetError::Failed),
        }
    }

    fn wifi_status(&mut self) -> Option<WifiStatus> {
        let mut status = wifi::status();
        status.remembered = self.wifi_saved.as_ref().is_some_and(|(_, at_boot)| *at_boot);
        // When off, the name shown is the remembered network's (not one that failed to join).
        if status.state == yanarkaze_core::WifiState::Off {
            status.ssid = self.wifi_saved.as_ref().map(|(net, _)| net.ssid.clone()).unwrap_or_default();
        }
        Some(status)
    }

    async fn wifi_off(&mut self) -> Result<(), NetError> {
        self.wifi_ask(wifi::Command::Off).await?;
        if let Some((net, _)) = self.wifi_saved.take() {
            self.wifi_remember(net, false);
        }
        Ok(())
    }

    fn settings_load(&mut self, buf: &mut [u8]) -> Result<(), HwError> {
        let n = buf.len().min(SECTOR as usize);
        self.flash.read(SETTINGS_OFFSET, &mut buf[..n]).map_err(|_| HwError::Bus)
    }

    fn settings_store(&mut self, data: &[u8]) -> Result<(), HwError> {
        if !AREAS_FREE.load(Ordering::Relaxed) || data.len() > SECTOR as usize {
            return Err(HwError::OutOfRange);
        }
        self.flash.erase(SETTINGS_OFFSET, SETTINGS_OFFSET + SECTOR).map_err(|_| HwError::Bus)?;
        // The flash is written a 4-byte word at a time; pad the tail with the erased value.
        let whole = data.len() / 4 * 4;
        self.flash.write_nor(SETTINGS_OFFSET, &data[..whole]).map_err(|_| HwError::Bus)?;
        if whole < data.len() {
            let mut word = [0xFFu8; 4];
            word[..data.len() - whole].copy_from_slice(&data[whole..]);
            self.flash.write_nor(SETTINGS_OFFSET + whole as u32, &word).map_err(|_| HwError::Bus)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

#[embassy_executor::task]
async fn shell_task(sys: EspSystem, rx: wifi::ConsoleRx, tx: wifi::ConsoleTx, spawner: Spawner) {
    yanarkaze_core::shell::run(sys, rx, tx, spawner).await
}

#[embassy_executor::task]
async fn led_task(led: EspLed) {
    yanarkaze_core::led::run(led).await
}

#[embassy_executor::task]
async fn button_task(button: BootButton) {
    yanarkaze_core::button::run(button).await
}

#[embassy_executor::task]
async fn sensor_task(sensor: DieSensor) {
    yanarkaze_core::sensor::run(sensor).await
}

#[embassy_executor::task]
async fn watchdog_task(watchdog: EspWatchdog) {
    yanarkaze_core::watchdog::run(watchdog).await
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(esp_hal::clock::CpuClock::max()));

    // The WiFi driver allocates; its heap sits in the RAM the ROM bootloader used (DRAM2).
    esp_alloc::heap_allocator!(#[unsafe(link_section = ".dram2_uninit")] size: 98_000);

    let timg0 = TimerGroup::new(p.TIMG0);
    esp_rtos::start(timg0.timer0, p.FROM_CPU_INTR0);

    static RESET_REASON: StaticCell<String<32>> = StaticCell::new();
    let reason = RESET_REASON.init(String::new());
    match esp_hal::system::reset_reason() {
        Some(r) => {
            let _ = write!(reason, "{r:?}");
        }
        None => {
            let _ = reason.push_str("unknown");
        }
    }

    // The die idles at 45-55 C (and the sensor reads high), so alert only well above that.
    yanarkaze_core::set_alert_limit_c(70.0);

    let (rx, tx) = Uart::new(p.UART0, uart::Config::default().with_baudrate(115_200))
        .unwrap()
        .with_tx(p.GPIO1)
        .with_rx(p.GPIO3)
        .into_async()
        .split();
    let led = EspLed(Output::new(p.GPIO2, Level::Low, OutputConfig::default()));
    let button = BootButton(Input::new(p.GPIO0, InputConfig::default().with_pull(Pull::Up)));
    let sensor = DieSensor::new(p.SENS);
    let watchdog = EspWatchdog(TimerGroup::new(p.TIMG1).wdt);

    // ADC1 only: ADC2 cannot be used while the WiFi radio is on.
    let att = Attenuation::_11dB; // about 0.15 to 2.45 V measured well, up to 3.3 V roughly
    let mut cfg = AdcConfig::new();
    let p32 = cfg.enable_pin_with_cal(p.GPIO32, att);
    let p33 = cfg.enable_pin_with_cal(p.GPIO33, att);
    let p34 = cfg.enable_pin_with_cal(p.GPIO34, att);
    let p35 = cfg.enable_pin_with_cal(p.GPIO35, att);
    let p36 = cfg.enable_pin_with_cal(p.GPIO36, att);
    let p39 = cfg.enable_pin_with_cal(p.GPIO39, att);
    let adc = AdcBank { adc: Adc::new(p.ADC1, cfg), p32, p33, p34, p35, p36, p39 };

    // I2C0 on GPIO21/22. Most breakout boards have pull-ups; the internal ones help if not.
    let i2c_config = i2c::Config::default().with_frequency(Rate::from_khz(400));
    let i2c = I2c::new(p.I2C0, i2c_config).unwrap().with_sda(p.GPIO21).with_scl(p.GPIO22).into_async();

    let mut gpios: [Option<Flex<'static>>; 40] = core::array::from_fn(|_| None);
    macro_rules! user_pins {
        ($($n:literal => $pin:ident),* $(,)?) => {
            $( gpios[$n] = Some(Flex::new(p.$pin)); )*
        };
    }
    user_pins!(
        4 => GPIO4, 5 => GPIO5, 12 => GPIO12, 13 => GPIO13, 14 => GPIO14, 15 => GPIO15,
        16 => GPIO16, 17 => GPIO17, 18 => GPIO18, 19 => GPIO19, 23 => GPIO23, 25 => GPIO25,
        26 => GPIO26, 27 => GPIO27,
    );

    let mut flash = FlashStorage::new(p.FLASH);
    AREAS_FREE.store(image_end(&mut flash).is_some_and(|end| end <= WIFI_OFFSET), Ordering::Relaxed);

    // LEDC for PWM; its low-speed half counts APB too.
    let ledc = esp_hal::ledc::Ledc::new(p.LEDC);
    LEDC::regs().conf().write(|w| w.apb_clk_sel().set_bit());

    // WiFi: the radio, the network stack on top of it, and the shell over telnet.
    let wifi_saved = wifi_load(&mut flash);
    let wifi_up = match esp_radio::wifi::WifiController::new(p.WIFI, Default::default()) {
        Ok(controller) => {
            let rng = Rng::new();
            let seed = (rng.random() as u64) << 32 | rng.random() as u64;
            static RESOURCES: StaticCell<embassy_net::StackResources<4>> = StaticCell::new();
            let (stack, runner) = embassy_net::new(
                esp_radio::wifi::Interface::station(),
                embassy_net::Config::dhcpv4(Default::default()),
                RESOURCES.init(embassy_net::StackResources::new()),
                seed,
            );
            let at_boot = wifi_saved.as_ref().filter(|(_, at_boot)| *at_boot).map(|(net, _)| net.clone());
            spawner.spawn(wifi::net_task(runner).unwrap());
            spawner.spawn(wifi::wifi_task(controller, stack, at_boot).unwrap());
            spawner.spawn(wifi::telnet_task(stack).unwrap());
            true
        }
        Err(_) => false,
    };

    let sys = EspSystem {
        rng: Rng::new(),
        reset_reason: reason.as_str(),
        flash,
        gpios,
        adc,
        i2c,
        i2c_config,
        pwm: [None; PWM_SLOTS],
        _ledc: ledc,
        wifi_up,
        wifi_saved,
    };

    spawner.spawn(wifi::uart_rx_task(rx).unwrap());
    spawner.spawn(shell_task(sys, wifi::ConsoleRx, wifi::ConsoleTx(tx), spawner).unwrap());
    spawner.spawn(led_task(led).unwrap());
    spawner.spawn(button_task(button).unwrap());
    spawner.spawn(sensor_task(sensor).unwrap());
    spawner.spawn(watchdog_task(watchdog).unwrap());
}
