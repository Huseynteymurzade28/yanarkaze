//! # yanarkaze-core
//!
//! A tiny async operating system on top of the Embassy executor.
//!
//! This crate contains everything that does not depend on hardware: the shell, the
//! commands, the LED patterns, the button / sensor / watchdog task logic and the shared
//! state between tasks. A board crate implements the small traits in [`platform`] and
//! runs the task functions ([`shell::run`], [`led::run`], ...) on its executor.

#![no_std]
#![allow(async_fn_in_trait)]

#[macro_use]
mod term;
mod calc;
mod editor;
pub mod ember;
pub mod env;
mod files;
mod fun;
mod game2048;
mod hw;
mod keys;
mod log;
mod logcmd;
mod net;
mod oled;
mod rgb;
mod scope;
mod screens;
mod script;
pub mod settings;
mod snake;
mod state;
mod textedit;
mod video;
mod yeloka;
mod yeloka_host;

pub mod button;
pub mod led;
pub mod platform;
pub mod sensor;
pub mod shell;
pub mod watchdog;

pub use platform::{
    Area, BoardInfo, Button, HwError, Led, MemRegion, NetError, PinInfo, PinStyle, Pull, Reading, Sensor, Slept,
    System, Wake, Watchdog, WifiNetwork, WifiState, WifiStatus,
};
pub use state::set_alert_limit_c;

/// Version of the core, shown by `info`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
