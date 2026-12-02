//! Runs yeloka programs (`yeloka <file>`) in the shell, and answers their calls to the
//! hardware:
//!
//! ```text
//! sleep(ms)               waits (a key stops the program meanwhile)
//! gpio(pin)               reads a pin: 0 or 1
//! gpio(pin, v)            sets a pin low (0) or high (anything else)
//! adc(pin)                the voltage on a pin, in mV
//! pwm(pin, percent[, hz]) PWM on a pin, 0-100 % (1000 Hz unless given)
//! temp()                  the chip's temperature, in whole degrees C
//! button()                1 if the button was pressed since the last time it was asked
//! oled(...)               shows its arguments on the display, the way print joins them
//! ```
//!
//! A pin is its name as a string, `"PA5"`, `"GP16"` or an alias like `"A0"`, or its number.

use core::fmt::Write as _;

use embedded_io_async::{Read, Write};
use heapless::String;
use portable_atomic::Ordering;

use crate::files::ember;
use crate::hw::parse_pin;
use crate::platform::{HwError, Pull, System};
use crate::shell::{Shell, key_or_timeout_in};
use crate::state::{BUTTON_SIGNAL, GAME_ACTIVE, SAMPLE};
use crate::yeloka::{Arg, Call, LINE, Num, Step, write_float};

/// Why a call could not be answered.
enum CallError {
    /// A key (or the button, in the menu) stopped the program during the call.
    Stopped,
    Unknown,
    /// The arguments do not fit: what they should be.
    Usage(&'static str),
    Hw(HwError),
    Fs(crate::ember::FsError),
    Env(crate::env::EnvError),
    /// What went wrong, in words.
    Says(&'static str),
}

impl From<HwError> for CallError {
    fn from(e: HwError) -> Self {
        CallError::Hw(e)
    }
}

const FUNCTIONS: &str = "sleep, gpio, adc, pwm, temp, room_temp, humidity, pressure, button, oled, append, write, \
                         read, int, float, round";

/// What a call gives back.
enum Reply {
    Num(Num),
    /// Text, for `read`: it is in `bufs.script`, this long.
    Text(usize),
}

impl<T: Into<Num>> From<T> for Reply {
    fn from(n: T) -> Self {
        Reply::Num(n.into())
    }
}

impl<S: System, R: Read, W: Write> Shell<S, R, W> {
    /// Runs a yeloka program from a file.
    pub(crate) async fn cmd_yeloka(&mut self, name: Option<&str>) {
        let Some(name) = name else {
            out!(self.term, "usage: yeloka <file>   (a small language: let, print, if, while, fn, {FUNCTIONS})\r\n");
            return;
        };
        let read = match ember(&mut self.sys) {
            Ok(mut fs) => fs.read(name, &mut self.bufs.file).await,
            Err(e) => Err(e),
        };
        let n = match read {
            Ok(n) => n,
            Err(e) => {
                out!(self.term, "{name}: {e}\r\n");
                return;
            }
        };
        if core::str::from_utf8(&self.bufs.file[..n]).is_err() {
            out!(self.term, "{name}: not text\r\n");
            return;
        }
        // The program owns the button: presses are kept for `button()` instead of changing
        // the LED.
        let owned_button = GAME_ACTIVE.swap(true, Ordering::Relaxed);
        BUTTON_SIGNAL.reset();
        self.bufs.program.reset();
        self.yeloka_room = None; // looked for again, at the first call that needs it
        let mut steps = 0u32;
        loop {
            // A run of steps with the source and the program borrowed from the static
            // buffers; the borrow ends with it, so a call can use the whole shell.
            let bufs = &mut *self.bufs;
            let program = &mut bufs.program;
            let src = core::str::from_utf8(&bufs.file[..n]).unwrap_or("");
            let step = loop {
                match program.step(src) {
                    Ok(Step::Ran) => {
                        steps += 1;
                        if steps.is_multiple_of(256) {
                            break Ok(Step::Ran);
                        }
                    }
                    other => break other,
                }
            };
            match step {
                Ok(Step::Ran) => {}
                Ok(Step::Printed) => {
                    self.term.print(self.bufs.program.output()).await;
                    self.term.print("\r\n").await;
                }
                Ok(Step::Call) => match self.yeloka_call().await {
                    Ok(v) => {
                        match v {
                            Reply::Num(v) => self.bufs.program.reply(v),
                            Reply::Text(len) => {
                                let text = core::str::from_utf8(&self.bufs.script[..len]).unwrap_or("");
                                if !self.bufs.program.reply_str(text) {
                                    let line = self
                                        .bufs
                                        .program
                                        .line(core::str::from_utf8(&self.bufs.file[..n]).unwrap_or(""));
                                    out!(
                                        self.term,
                                        "{name}: line {line}: read: the file does not fit in yeloka's {} bytes for strings\r\n",
                                        crate::yeloka::STRINGS
                                    );
                                    break;
                                }
                            }
                        }
                        // Calls count as steps, so a loop of nothing but calls gets checked too.
                        steps += 1;
                        if !steps.is_multiple_of(256) {
                            continue;
                        }
                    }
                    Err(CallError::Stopped) => {
                        self.term.print("stopped\r\n").await;
                        break;
                    }
                    Err(e) => {
                        let program = &self.bufs.program;
                        let line = program.line(core::str::from_utf8(&self.bufs.file[..n]).unwrap_or(""));
                        let call = program.call().name.as_str();
                        match e {
                            CallError::Unknown => {
                                out!(
                                    self.term,
                                    "{name}: line {line}: unknown function '{call}' (there are {FUNCTIONS})\r\n"
                                )
                            }
                            CallError::Usage(usage) => out!(self.term, "{name}: line {line}: usage: {usage}\r\n"),
                            CallError::Hw(e) => out!(self.term, "{name}: line {line}: {call}: {e}\r\n"),
                            CallError::Fs(e) => out!(self.term, "{name}: line {line}: {call}: {e}\r\n"),
                            CallError::Env(e) => out!(self.term, "{name}: line {line}: {call}: {e}\r\n"),
                            CallError::Says(what) => out!(self.term, "{name}: line {line}: {call}: {what}\r\n"),
                            CallError::Stopped => {}
                        }
                        break;
                    }
                },
                Ok(Step::Done) => break,
                Err(e) => {
                    out!(self.term, "{name}: {e}\r\n");
                    break;
                }
            }
            // Other tasks get a turn, and a key stops the program (a loop may never end).
            embassy_futures::yield_now().await;
            if key_or_timeout_in(&mut self.rx, self.in_menu, 0).await.is_some() {
                self.menu_stopped |= self.in_menu;
                self.term.print("stopped\r\n").await;
                break;
            }
        }
        GAME_ACTIVE.store(owned_button, Ordering::Relaxed);
    }

    fn call_pin(&self, arg: Option<&Arg>, usage: &'static str) -> Result<u8, CallError> {
        match arg {
            Some(Arg::Str(s)) => {
                parse_pin(self.sys.pin_style(), self.sys.pin_aliases(), s).ok_or(CallError::Hw(HwError::NoSuchPin))
            }
            Some(&Arg::Int(n)) => u8::try_from(n).map_err(|_| CallError::Hw(HwError::NoSuchPin)),
            Some(Arg::Float(_)) | None => Err(CallError::Usage(usage)),
        }
    }

    /// Carries out the call the program is waiting on.
    async fn yeloka_call(&mut self) -> Result<Reply, CallError> {
        // A copy (a few hundred bytes), so the call can use the whole shell.
        let call: Call = self.bufs.program.call().clone();
        let args = call.args.as_slice();
        // A number where the shell wants a whole one: a float is rounded.
        let int = |i: usize, usage| match args.get(i) {
            Some(&Arg::Int(v)) => Ok(v),
            Some(&Arg::Float(x)) => Ok(round(x)),
            _ => Err(CallError::Usage(usage)),
        };
        match call.name.as_str() {
            "sleep" => {
                const USAGE: &str = "sleep(ms)";
                let ms = int(0, USAGE)?;
                if args.len() != 1 || ms < 0 {
                    return Err(CallError::Usage(USAGE));
                }
                if key_or_timeout_in(&mut self.rx, self.in_menu, ms as u64).await.is_some() {
                    self.menu_stopped |= self.in_menu;
                    return Err(CallError::Stopped);
                }
                Ok(0.into())
            }
            "gpio" => {
                const USAGE: &str = "gpio(pin) reads it, gpio(pin, 0 or 1) sets it";
                let pin = self.call_pin(args.first(), USAGE)?;
                match args.len() {
                    1 => Ok((self.sys.gpio_read(pin, Pull::None)? as i32).into()),
                    2 => {
                        let high = int(1, USAGE)? != 0;
                        self.sys.gpio_write(pin, high)?;
                        let bit = 1u64 << (pin % 64);
                        if high {
                            self.gpio_levels |= bit;
                        } else {
                            self.gpio_levels &= !bit;
                        }
                        Ok((high as i32).into())
                    }
                    _ => Err(CallError::Usage(USAGE)),
                }
            }
            "adc" => {
                const USAGE: &str = "adc(pin), in mV";
                let pin = self.call_pin(args.first(), USAGE)?;
                if args.len() != 1 {
                    return Err(CallError::Usage(USAGE));
                }
                Ok((self.sys.adc_read(pin).await? as i32).into())
            }
            "pwm" => {
                const USAGE: &str = "pwm(pin, percent) or pwm(pin, percent, hz)";
                let pin = self.call_pin(args.first(), USAGE)?;
                // In tenths of a percent, so a float like 12.5 is kept.
                let permille = match args.get(1) {
                    Some(&Arg::Float(x)) => round(x * 10.0),
                    _ => int(1, USAGE)?.saturating_mul(10),
                };
                let hz = if args.len() == 3 { int(2, USAGE)? } else { 1000 };
                if !(2..=3).contains(&args.len()) {
                    return Err(CallError::Usage(USAGE));
                }
                if !(0..=1000).contains(&permille) || hz <= 0 {
                    return Err(CallError::Hw(HwError::OutOfRange));
                }
                self.sys.pwm_set(pin, hz as u32, permille as u16)?;
                Ok(match args[1] {
                    Arg::Float(x) => x.into(),
                    _ => (permille / 10).into(),
                })
            }
            "temp" if args.is_empty() => Ok(SAMPLE.lock(|s| s.get()).reading.temp_c.into()),
            "button" if args.is_empty() => Ok((BUTTON_SIGNAL.try_take().is_some() as i32).into()),
            "room_temp" | "humidity" | "pressure" if args.is_empty() => {
                let sensor = match self.yeloka_room {
                    Some(sensor) => sensor,
                    None => {
                        let found = crate::env::detect(&mut self.sys).await.first().copied();
                        let Some(sensor) = found else {
                            return Err(CallError::Says("no room sensor found (BME280, BMP280, SHT3x or AHT20)"));
                        };
                        self.yeloka_room = Some(sensor);
                        sensor
                    }
                };
                let r = crate::env::read(&mut self.sys, sensor).await.map_err(CallError::Env)?;
                let value = match call.name.as_str() {
                    "room_temp" => Some(r.temp_c),
                    "humidity" => r.humidity,
                    _ => r.pressure_hpa,
                };
                value.map(Reply::from).ok_or(CallError::Says(
                    "the room sensor cannot measure this (the BMP280 has no humidity, the SHT3x and AHT20 no pressure)",
                ))
            }
            "append" | "write" => {
                const USAGE: &str = "append(file, line) adds a line, write(file, text) replaces the file";
                let (Some(Arg::Str(file)), Some(text), 2) = (args.first(), args.get(1), args.len()) else {
                    return Err(CallError::Usage(USAGE));
                };
                let mut data: String<LINE> = String::new();
                let _ = match text {
                    Arg::Int(v) => write!(data, "{v}"),
                    Arg::Float(x) => {
                        write_float(&mut data, *x);
                        Ok(())
                    }
                    Arg::Str(s) => data.push_str(s).map_err(|_| core::fmt::Error),
                };
                let mut fs = ember(&mut self.sys).map_err(CallError::Fs)?;
                if call.name == "write" {
                    fs.write(file, data.as_bytes()).await.map_err(CallError::Fs)?;
                } else {
                    // The line, then its end, so nothing can come between them.
                    let mut line = [0u8; LINE + 1];
                    line[..data.len()].copy_from_slice(data.as_bytes());
                    line[data.len()] = b'\n';
                    fs.append(file, &line[..=data.len()]).await.map_err(CallError::Fs)?;
                }
                Ok(0.into())
            }
            "read" => {
                let (Some(Arg::Str(file)), 1) = (args.first(), args.len()) else {
                    return Err(CallError::Usage("read(file), its text as a string"));
                };
                // The script buffer is free during a command: a script reads its file again
                // for each line.
                let n = match ember(&mut self.sys) {
                    Ok(mut fs) => fs.read(file, &mut self.bufs.script).await,
                    Err(e) => Err(e),
                }
                .map_err(CallError::Fs)?;
                if core::str::from_utf8(&self.bufs.script[..n]).is_err() {
                    return Err(CallError::Says("not text"));
                }
                Ok(Reply::Text(n))
            }
            "temp" => Err(CallError::Usage("temp()")),
            "room_temp" | "humidity" | "pressure" => {
                Err(CallError::Usage("room_temp(), humidity() and pressure() take nothing"))
            }
            "button" => Err(CallError::Usage("button()")),
            "oled" => {
                let mut text: String<LINE> = String::new();
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        let _ = text.push(' ');
                    }
                    match arg {
                        Arg::Int(v) => {
                            let _ = write!(text, "{v}");
                        }
                        Arg::Float(x) => write_float(&mut text, *x),
                        Arg::Str(s) => {
                            let _ = text.push_str(s);
                        }
                    }
                }
                self.oled.clear();
                self.oled.text_fit(&text);
                self.oled_flush().await?;
                Ok(0.into())
            }
            _ => Err(CallError::Unknown),
        }
    }
}

/// Rounds to the nearest whole number (no `f32::round` without std).
fn round(x: f32) -> i32 {
    if x < 0.0 { (x - 0.5) as i32 } else { (x + 0.5) as i32 }
}
