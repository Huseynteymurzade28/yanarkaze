//! The interactive shell: line editing, history, built-in commands and event printing.

use core::fmt::Write as _;

use embassy_executor::Spawner;
use embassy_futures::select::{Either, Either3, select, select3};
use embassy_time::{Instant, Timer};
use embedded_io_async::{Read, Write};
use heapless::String;
use portable_atomic::Ordering;

use crate::editor::{Editor, Out};
use crate::oled::Display;
use crate::platform::System;
use crate::settings::{self, Settings};
use crate::state::{
    BUTTON_PRESSES, BUTTON_RELEASE, BUTTON_SIGNAL, EVENTS, Event, GAME_ACTIVE, HISTORY_SECS, LedMode, MORSE_MAX,
    SAMPLE, STAT_SHELL, STATS, TEMP_HISTORY, alert_limit_c, current_led_mode, set_led_mode,
};
use crate::term::Term;
use crate::{VERSION, calc, fun, screens};

const PROMPT: &str = "\x1b[1;38;5;208myanarkaze\x1b[0m\x1b[1;38;5;51m>\x1b[0m ";

const LOGO: &[&str] = &[
    "  \x1b[1;38;5;196m      \x1b[1;38;5;202m      \x1b[1;38;5;208m      \x1b[1;38;5;214m      \x1b[1;38;5;220m     \x1b[1;38;5;159m _   \x1b[1;38;5;123m      \x1b[1;38;5;87m     \x1b[1;38;5;51m     \x1b[0m",
    "  \x1b[1;38;5;196m _  _ \x1b[1;38;5;202m __ _ \x1b[1;38;5;208m _ _  \x1b[1;38;5;214m __ _ \x1b[1;38;5;220m _ _ \x1b[1;38;5;159m| |__\x1b[1;38;5;123m __ _ \x1b[1;38;5;87m ___ \x1b[1;38;5;51m ___ \x1b[0m",
    "  \x1b[1;38;5;196m| || |\x1b[1;38;5;202m/ _` |\x1b[1;38;5;208m| ' \\ \x1b[1;38;5;214m/ _` |\x1b[1;38;5;220m| '_|\x1b[1;38;5;159m| / /\x1b[1;38;5;123m/ _` |\x1b[1;38;5;87m|_ / \x1b[1;38;5;51m/ -_)\x1b[0m",
    "  \x1b[1;38;5;196m \\_, |\x1b[1;38;5;202m\\__,_|\x1b[1;38;5;208m|_||_|\x1b[1;38;5;214m\\__,_|\x1b[1;38;5;220m|_|  \x1b[1;38;5;159m|_\\_\\\x1b[1;38;5;123m\\__,_|\x1b[1;38;5;87m/__| \x1b[1;38;5;51m\\___|\x1b[0m",
    "  \x1b[1;38;5;196m |__/ \x1b[1;38;5;202m      \x1b[1;38;5;208m      \x1b[1;38;5;214m      \x1b[1;38;5;220m     \x1b[1;38;5;159m     \x1b[1;38;5;123m      \x1b[1;38;5;87m     \x1b[1;38;5;51m     \x1b[0m",
    "",
];

/// One shell command: its name, how to call it and what it does. `help` and tab completion
/// are generated from these tables; `Shell::run_command` dispatches on the name.
pub(crate) struct Command {
    pub name: &'static str,
    pub args: &'static str,
    pub help: &'static str,
    /// Words that tab completion offers for the first argument.
    pub completions: &'static [&'static str],
}

const fn cmd(name: &'static str, args: &'static str, help: &'static str) -> Command {
    Command { name, args, help, completions: &[] }
}

const LED_MODES: &[&str] = &["on", "off", "blink", "heartbeat", "morse"];

pub(crate) const SYSTEM_COMMANDS: &[Command] = &[
    cmd("help", "[command]", "show this help, or the help for one command"),
    cmd("info", "", "board, chip, clock, uptime and reset reason"),
    cmd("ps", "", "list running tasks and their wakeups"),
    cmd("top", "", "live task monitor with wakeups per second (any key stops)"),
    Command { completions: LED_MODES, ..cmd("led", "<mode>", "on | off | blink [ms] | heartbeat | morse <text>") },
    cmd("temp", "", "on-chip temperature (and supply voltage)"),
    cmd("watch", "", "live temperature bar (press any key to stop)"),
    cmd("graph", "", "live chart of the last minute's temperature (any key stops)"),
    cmd("alert", "<celsius>", "set the temperature alert threshold"),
    cmd("uptime", "", "time since boot"),
    cmd("history", "", "list the previous command lines"),
    cmd("echo", "<text>", "print the text"),
    cmd("calc", "<expr>", "calculator: 0xff & ~0x0f, 1 << 12, 7 / 2, (3 + 4) * 2"),
    cmd("repeat", "<n> <cmd>", "run a command n times (any key stops)"),
    cmd("every", "<s> <cmd>", "run a command every s seconds (any key stops)"),
    cmd("alias", "[name cmd]", "list aliases, or make one: alias hot alert 30; temp"),
    cmd("unalias", "<name>", "remove an alias"),
    Command { completions: &["off"], ..cmd("autorun", "[cmd|off]", "a command line to run at boot") },
    cmd("save", "", "keep the aliases and the autorun across reboots (in flash)"),
    cmd("forget", "", "erase the saved settings"),
    Command {
        completions: &["start", "stop", "show", "csv", "clear"],
        ..cmd("log", "[start|show|csv]", "temperature log in flash: log start 5m, log show, log csv")
    },
    cmd("menu", "", "use the board without a computer: OLED menu, tap the button = next, hold = run"),
    cmd("sleep", "", "deep sleep until the button or a key; 'info' shows the power estimate"),
    cmd("hang", "", "freeze the executor -> watchdog resets the system"),
    cmd("reboot", "", "restart"),
    cmd("bootloader", "", "restart into the USB bootloader, ready for new firmware"),
    cmd("clear", "", "clear the screen"),
];

const GPIO_ACTIONS: &[&str] = &["on", "off", "toggle", "read"];
pub(crate) const OLED_ACTIONS: &[&str] =
    &["text", "temp", "dash", "life", "video", "logo", "preview", "clear", "invert", "contrast", "on", "off", "color"];

pub(crate) const HW_COMMANDS: &[Command] = &[
    cmd("pins", "", "which pins can do what on this board"),
    cmd("gpio", "<pin> <action>", "on | off | toggle | read [up|down]   e.g. gpio 16 on"),
    cmd("pwm", "<pin> <%> [hz]", "PWM output, e.g. LED brightness: pwm 16 25   (pwm 16 off)"),
    cmd("fade", "<pin> [ms]", "make an LED breathe (any key stops)"),
    cmd("adc", "<pin> [watch]", "read an analog pin in millivolts, e.g. a potentiometer"),
    cmd("knob", "<adc> <pwm>", "a potentiometer dims an LED, live: knob 26 16"),
    Command {
        completions: &["scan", "read", "write", "speed", "reset"],
        ..cmd("i2c", "scan|read|write", "find I2C devices, read or write registers")
    },
    Command {
        completions: &["watch"],
        ..cmd("env", "[watch]", "room temperature, humidity, pressure (BME280, SHT3x, AHT20)")
    },
    Command {
        completions: &["temp", "env", "rh", "hpa"],
        ..cmd("plot", "<what> [ms]", "live chart on the OLED: temp | env | rh | hpa | <adc pin>")
    },
    cmd("scope", "<pin> [us]", "oscilloscope on the OLED: frequency, duty, Vpp (scope A0 20 [trig mV])"),
    Command {
        completions: OLED_ACTIONS,
        ..cmd("oled", "<action>", "displays: text <msg> | temp | dash | life | video | logo | preview | clear | color")
    },
];

pub(crate) const NET_COMMANDS: &[Command] = &[Command {
    completions: &["scan", "join", "status", "off"],
    ..cmd("wifi", "<action>", "scan | join [name] | status | off; once joined: telnet <ip> for this shell")
}];

pub(crate) const FILE_COMMANDS: &[Command] = &[
    cmd("ls", "", "list the files (ember, in flash)"),
    cmd("cat", "<file>...", "print files"),
    cmd("rm", "<file>...", "delete files"),
    cmd("mv", "<file> <name>", "rename a file"),
    cmd("df", "", "how much room the files take"),
    cmd("hex", "<file>", "a file as hex, with its size and CRC-32 (tools/yanarkaze.py get)"),
    cmd("recv", "<file> n crc", "take a file of n bytes from the PC, as hex (tools/yanarkaze.py send)"),
    cmd("edit", "<file>", "full-screen editor: arrows move, ^S saves, ^X quits"),
    cmd("format", "yes", "erase every file and start ember afresh"),
    cmd(
        "yeloka",
        "<file>",
        "run a yeloka program (.ylk): let, print, if/else, while, for, fn, floats, lists, sleep(), gpio(), ...",
    ),
    cmd("run", "<file> [args]", "run a script: a command per line, # comments, $1..$9 (or just: boot); or a .ylk"),
];

pub(crate) const FUN_COMMANDS: &[Command] = &[
    cmd("reaction", "", "reflex game: hit the button when the LED turns on"),
    Command {
        completions: &["d6", "2d6", "d20"],
        ..cmd("roll", "[N]dM", "roll dice with the RNG (roll 2d6, roll d20)")
    },
    cmd("timer", "<s> [label]", "spawn a new countdown task at runtime"),
    cmd("mandel", "", "Mandelbrot set, timed in CPU cycles"),
    cmd("life", "", "Conway's Game of Life"),
    cmd("matrix", "", "digital rain"),
    cmd("snake", "", "the classic, with arrow keys (the button pauses)"),
    cmd("2048", "", "slide and merge tiles with the arrow keys"),
    cmd("dump", "<addr> [len]", "hex dump of real memory (dump with no args for examples)"),
    cmd("say", "<text>", "Ferris the crab says it"),
    cmd("fortune", "", "words of wisdom"),
];

/// Names of every command, in help order (for tab completion of the first word).
/// Every command table, in help order.
const SECTIONS: [(&str, &[Command]); 5] = [
    ("System:", SYSTEM_COMMANDS),
    ("Files:", FILE_COMMANDS),
    ("Hardware:", HW_COMMANDS),
    ("Network:", NET_COMMANDS),
    ("Fun:", FUN_COMMANDS),
];

const COMMAND_COUNT: usize =
    SYSTEM_COMMANDS.len() + FILE_COMMANDS.len() + HW_COMMANDS.len() + NET_COMMANDS.len() + FUN_COMMANDS.len();

/// Names of every command, in help order (for tab completion of the first word).
const COMMAND_NAMES: [&str; COMMAND_COUNT] = {
    let mut names = [""; COMMAND_COUNT];
    let mut n = 0;
    let mut s = 0;
    while s < SECTIONS.len() {
        let table = SECTIONS[s].1;
        let mut i = 0;
        while i < table.len() {
            names[n] = table[i].name;
            n += 1;
            i += 1;
        }
        s += 1;
    }
    names
};

fn all_commands() -> impl Iterator<Item = &'static Command> {
    SECTIONS.iter().flat_map(|(_, table)| table.iter())
}

/// A built-in command's name (scripts and aliases do not count).
pub(crate) fn is_command(name: &str) -> bool {
    COMMAND_NAMES.contains(&name)
}

pub(crate) fn find_command(name: &str) -> Option<&'static Command> {
    all_commands().find(|c| c.name == name)
}

/// Tab completion: command names for the first word, the command's own list after it.
pub(crate) fn complete(context: &str) -> &'static [&'static str] {
    // Only the last command of a `a; b` chain matters, minus any `repeat 3` / `every 2`.
    let mut context = context.rsplit(';').next().unwrap_or("");
    loop {
        let (first, rest) = split_word(context);
        let (count, inner) = split_word(rest);
        if matches!(first, "repeat" | "every") && !count.is_empty() && (!inner.is_empty() || rest.ends_with(' ')) {
            context = inner;
        } else {
            break;
        }
    }
    let mut words = context.split_whitespace();
    match (words.next(), words.next()) {
        (None, _) => &COMMAND_NAMES,
        (Some("help"), None) => &COMMAND_NAMES,
        (Some(name), None) => find_command(name).map_or(&[], |c| c.completions),
        (Some("gpio"), Some(_pin)) if words.next().is_none() => GPIO_ACTIONS,
        _ => &[],
    }
}

/// Edit distance between two short words: insertions, deletions, substitutions and
/// swapped neighbours ("tmep" is one step from "temp"), the most common typo.
fn distance(a: &str, b: &str) -> usize {
    const MAX: usize = 24;
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() > MAX || b.len() > MAX {
        return usize::MAX;
    }
    let mut d = [[0usize; MAX + 1]; MAX + 1];
    for (i, row) in d.iter_mut().enumerate().take(a.len() + 1) {
        row[0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    d[a.len()][b.len()]
}

/// The closest of `choices` to a mistyped `word`, if it is close enough to be a typo.
pub(crate) fn suggest<'a>(word: &str, choices: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let limit = if word.len() <= 3 { 1 } else { 2 };
    choices
        .into_iter()
        .map(|c| (distance(word, c), c))
        .filter(|&(d, _)| d <= limit)
        .min_by_key(|&(d, _)| d)
        .map(|(_, c)| c)
}

/// Resolves `word` against `choices`: an exact match, or an unambiguous prefix (`tex` -> `text`).
pub(crate) fn resolve<'a>(word: &str, choices: &[&'a str]) -> Option<&'a str> {
    if let Some(&exact) = choices.iter().find(|&&c| c == word) {
        return Some(exact);
    }
    let mut matches = choices.iter().filter(|c| !word.is_empty() && c.starts_with(word));
    match (matches.next(), matches.next()) {
        (Some(&only), None) => Some(only),
        _ => None,
    }
}

/// Splits off the first word: `"led  on x"` -> `("led", "on x")`.
pub(crate) fn split_word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    match s.find(' ') {
        Some(i) => (&s[..i], s[i..].trim_start()),
        None => (s, ""),
    }
}

/// Which of the 8 block heights to draw for `value` in chart row `row` (0 = bottom) of a
/// chart `rows` high spanning `lo..hi`.
pub(crate) fn chart_level(value: f32, lo: f32, hi: f32, row: usize, rows: usize) -> usize {
    let eighths = ((value - lo) / (hi - lo) * (rows * 8) as f32) as i32;
    (eighths - row as i32 * 8).clamp(0, 8) as usize
}

/// Appended to messages about changes that only `save` makes permanent.
pub(crate) const UNSAVED: &str = " (until reboot; 'save' keeps it)";

const KEYS_HELP: &str = "Keys: Tab = complete, up/down = history, left/right/Home/End = move,\r\n      \
                         Ctrl+W/U/K = delete word/to start/to end, Ctrl+L = clear, Ctrl+C = cancel\r\n";

/// [`Shell::key_or_timeout_byte`] on just the input, for a command that holds a borrow of
/// another part of the shell (`yeloka` runs from the file buffer).
pub(crate) async fn key_or_timeout_in<R: Read>(rx: &mut R, in_menu: bool, ms: u64) -> Option<u8> {
    let mut buf = [0u8; 8];
    if in_menu {
        return match select3(rx.read(&mut buf), Timer::after_millis(ms), BUTTON_SIGNAL.wait()).await {
            Either3::First(Ok(n)) if n > 0 => Some(buf[0]),
            Either3::First(_) => {
                Timer::after_millis(ms).await;
                None
            }
            Either3::Second(()) => None,
            Either3::Third(_) => Some(0),
        };
    }
    match select(rx.read(&mut buf), Timer::after_millis(ms)).await {
        Either::First(Ok(n)) if n > 0 => Some(buf[0]),
        Either::First(_) => {
            // Disconnected or a read error: still honour the delay.
            Timer::after_millis(ms).await;
            None
        }
        Either::Second(()) => None,
    }
}

/// Shell state. The fun commands live in `fun.rs` as another `impl` block.
pub struct Shell<S: System, R: Read, W: Write> {
    pub(crate) sys: S,
    pub(crate) rx: R,
    pub(crate) term: Term<W>,
    pub(crate) spawner: Spawner,
    pub(crate) editor: Editor,
    /// Last level written to each pin by `gpio`, for `gpio <pin> toggle`.
    pub(crate) gpio_levels: u64,
    pub(crate) oled: Display,
    pub(crate) oled_ready: bool,
    /// The colour OLED is switched on (see [`crate::rgb`]).
    pub(crate) rgb_on: bool,
    pub(crate) oled_inverted: bool,
    pub(crate) settings: Settings,
    /// While the button menu runs, a button press also stops a running command, the way a
    /// key does. `menu_stopped` records that a command was stopped (rather than finishing).
    pub(crate) in_menu: bool,
    pub(crate) menu_stopped: bool,
    /// The temperature log, once found in flash; when the next record is due; whether one
    /// has been written since boot; and the room sensor it reads, if there is one.
    pub(crate) log: Option<crate::log::Log>,
    pub(crate) log_due: Option<Instant>,
    pub(crate) log_since_boot: bool,
    pub(crate) log_room: Option<crate::env::Found>,
    /// The room sensor a yeloka program reads, once found.
    pub(crate) yeloka_room: Option<crate::env::Found>,
    /// Big buffers, in a static rather than in the futures of the commands that use them.
    pub(crate) bufs: &'static mut Bufs,
    /// Deep sleeps since boot, and the seconds spent in them.
    sleeps: u32,
    sleep_secs: u64,
}

/// The shell's big buffers. They are in a static, built in place: a value made on the stack
/// and moved (into a future, into the shell) costs its size in stack, and async code does a
/// lot of that; 8 KB arrays in command futures overflowed the stack.
pub(crate) struct Bufs {
    /// A whole file: `cat`, loading `edit`, `save`.
    pub file: [u8; crate::ember::MAX_SIZE],
    /// The script `run` is reading (nested scripts re-read their line, so one is enough).
    pub script: [u8; crate::ember::MAX_SIZE],
    /// What `edit` is editing.
    pub text: crate::textedit::Text,
    /// The yeloka program `yeloka` is running.
    pub program: crate::yeloka::Program,
}

impl Bufs {
    const fn new() -> Self {
        Self {
            file: [0; crate::ember::MAX_SIZE],
            script: [0; crate::ember::MAX_SIZE],
            text: crate::textedit::Text::empty(),
            program: crate::yeloka::Program::new(),
        }
    }
}

struct Statics {
    bufs: Bufs,
    capture: crate::term::CaptureBufs,
}

static mut STATICS: Statics = Statics { bufs: Bufs::new(), capture: crate::term::CaptureBufs::new() };
static STATICS_TAKEN: portable_atomic::AtomicBool = portable_atomic::AtomicBool::new(false);

/// The statics, handed out once (there is one shell).
fn take_statics() -> &'static mut Statics {
    assert!(!STATICS_TAKEN.swap(true, Ordering::AcqRel), "only one shell can run");
    // SAFETY: the flag above makes this the only reference ever made.
    unsafe { &mut *core::ptr::addr_of_mut!(STATICS) }
}

/// The shell task body. Run it from a board's `#[embassy_executor::task]`.
///
/// `rx` must be cancel-safe: dropping a pending `read` must not lose bytes (ring buffers,
/// pipes and buffered UARTs are fine).
pub async fn run<S: System, R: Read, W: Write>(sys: S, rx: R, tx: W, spawner: Spawner) -> ! {
    let statics = take_statics();
    let bufs = &mut statics.bufs;
    let mut shell = Shell {
        sys,
        rx,
        term: Term::new(tx, &mut statics.capture),
        spawner,
        editor: Editor::new(PROMPT, complete),
        gpio_levels: 0,
        oled: Display::new(),
        oled_ready: false,
        rgb_on: false,
        oled_inverted: false,
        settings: Settings::default(),
        in_menu: false,
        menu_stopped: false,
        log: None,
        log_due: None,
        log_since_boot: false,
        log_room: None,
        yeloka_room: None,
        sleeps: 0,
        sleep_secs: 0,
        bufs,
    };
    shell.main_loop().await
}

fn uptime_parts() -> (u64, u64, u64, u64) {
    let ms = Instant::now().as_millis();
    (ms / 3_600_000, (ms / 60_000) % 60, (ms / 1000) % 60, ms % 1000)
}

impl<S: System, R: Read, W: Write> Shell<S, R, W> {
    /// Waits `ms` milliseconds. Returns true if a key was pressed in the meantime (or, in
    /// the menu, the button).
    pub(crate) async fn key_or_timeout(&mut self, ms: u64) -> bool {
        let pressed = self.key_or_timeout_byte(ms).await.is_some();
        if pressed && self.in_menu {
            self.menu_stopped = true;
        }
        pressed
    }

    /// Like [`Self::key_or_timeout`], but returns the first byte typed. The button, while the
    /// menu runs, reads as `0`.
    pub(crate) async fn key_or_timeout_byte(&mut self, ms: u64) -> Option<u8> {
        key_or_timeout_in(&mut self.rx, self.in_menu, ms).await
    }

    async fn banner(&mut self) {
        self.term.print("\r\n").await;
        self.term.print_lines(LOGO).await;
        let info = self.sys.info();
        let (board, chip, hints) = (info.board, info.chip, info.hints);
        out!(self.term, "  running on \x1b[1m{board}\x1b[0m ({chip}), yanarkaze v{VERSION}\r\n");
        for hint in hints {
            out!(self.term, "  \x1b[2m{hint}\x1b[0m\r\n");
        }
        let reason = self.sys.reset_reason();
        out!(self.term, "  last reset: {reason}\r\n");
        self.term.print("  type 'help' to get started\r\n\r\n").await;
    }

    /// Prints the output of the line editor.
    async fn emit(&mut self, out: &Out) {
        self.term.print(out).await;
    }

    async fn main_loop(&mut self) -> ! {
        self.oled_boot().await;
        self.banner().await;
        self.load_settings().await;
        self.log_resume().await;
        self.term.print(PROMPT).await;
        self.term.flush().await;

        let mut buf = [0u8; 32];
        loop {
            // Wait for whichever comes first: keyboard input, an event from another task, or
            // the next temperature log record.
            let due = self.log_due;
            let log_timer = async move {
                match due {
                    Some(t) => Timer::at(t).await,
                    None => core::future::pending().await,
                }
            };
            match select3(self.rx.read(&mut buf), EVENTS.receive(), log_timer).await {
                Either3::Third(()) => {}
                Either3::First(Ok(n)) => {
                    STAT_SHELL.tick();
                    for &b in &buf[..n] {
                        let mut out = Out::new();
                        let submitted = self.editor.feed(b, &mut out);
                        self.emit(&out).await;
                        if let Some(line) = submitted {
                            self.run_command(line.trim()).await;
                            self.term.print(PROMPT).await;
                        }
                    }
                }
                Either3::First(Err(_)) => {}
                Either3::Second(event) => {
                    STAT_SHELL.tick();
                    self.print_event(event).await;
                    let mut out = Out::new();
                    self.editor.redraw(&mut out);
                    self.emit(&out).await;
                }
            }
            // Also after a long-running command, which kept the timer above from firing.
            self.log_tick().await;
            self.term.flush().await;
        }
    }

    async fn print_event(&mut self, event: Event) {
        let t = &mut self.term;
        match event {
            Event::Button { presses, mode } => {
                out!(t, "\r\n\x1b[1;33m[event]\x1b[0m button pressed (#{presses}), led mode -> {mode}\r\n")
            }
            Event::TempAlert { temp_c, limit_c } => {
                out!(t, "\r\n\x1b[1;31m[alert]\x1b[0m temperature {temp_c:.1} C is above {limit_c:.1} C\r\n")
            }
            Event::TempNormal { temp_c } => {
                out!(t, "\r\n\x1b[1;32m[ok]\x1b[0m temperature back to normal ({temp_c:.1} C)\r\n")
            }
            Event::Timer { id, secs, label } => {
                out!(t, "\x07\r\n\x1b[1;35m[timer]\x1b[0m countdown#{id} '{}' done after {secs} s\r\n", label.as_str())
            }
        }
    }

    /// Loads the saved settings and runs the autorun command, unless the watchdog just
    /// reset the board: then the autorun may be what hung it, and running it again would
    /// make a reset loop.
    async fn load_settings(&mut self) {
        let mut blob = [0u8; settings::BLOB_MAX];
        if self.sys.settings_load(&mut blob).is_err() {
            return; // no storage on this board
        }
        let Some(saved) = Settings::decode(&blob) else { return };
        self.settings = saved;
        let n = self.settings.aliases.len();
        if n > 0 {
            out!(self.term, "  {n} alias{} loaded ('alias' lists them)\r\n", if n == 1 { "" } else { "es" });
        }
        if self.settings.oled_color && self.rgb_start().await.is_ok() {
            self.term.print("  colour OLED on\r\n").await;
        }
        if self.settings.autorun.is_empty() {
            return;
        }
        let reason = self.sys.reset_reason();
        if reason.starts_with("watchdog") || reason.starts_with("window watchdog") {
            self.term.print("  \x1b[1;33mautorun skipped\x1b[0m: the watchdog reset the board\r\n\r\n").await;
            return;
        }
        let cmd: heapless::String<{ settings::BODY_LEN }> = self.settings.autorun.clone();
        out!(self.term, "{PROMPT}{} \x1b[2m(autorun)\x1b[0m\r\n", cmd.as_str());
        self.run_command(&cmd).await;
    }

    /// Runs a command line: aliases are filled in, `;` separates commands, `repeat` and
    /// `every` wrap one.
    async fn run_command(&mut self, line: &str) {
        // `alias` and `autorun` take the rest of the line as it is, `;` included: they
        // store a command line rather than run one.
        if matches!(split_word(line).0, "alias" | "autorun") {
            self.run_single(line).await;
            return;
        }
        let line = match settings::expand(line, &self.settings) {
            Ok(expanded) => expanded,
            Err(e) => {
                out!(self.term, "error: {e}\r\n");
                return;
            }
        };
        for part in line.split(';').map(str::trim).filter(|p| !p.is_empty()) {
            let (cmd, redirect) = crate::files::split_redirect(part);
            if let Some((script, args)) = self.script_of(cmd).await {
                match redirect {
                    Some((file, append)) => {
                        self.term.start_capture();
                        self.run_script(&script, &args).await;
                        self.finish_redirect(file, append).await;
                    }
                    None => self.run_script(&script, &args).await,
                }
                continue;
            }
            match redirect {
                Some((file, append)) => self.run_redirected(cmd, file, append).await,
                None => self.run_part(cmd).await,
            }
        }
    }

    /// One `;`-separated part of a command line: a command, or `repeat` / `every` around one.
    pub(crate) async fn run_part(&mut self, part: &str) {
        let (first, rest) = split_word(part);
        let (count, inner) = split_word(rest);
        match first {
            "repeat" => match count.parse::<u32>() {
                Ok(n @ 1..=1000) if Self::wrappable(inner) => {
                    for i in 0..n {
                        self.run_single(inner).await;
                        if i + 1 < n && self.key_or_timeout(1).await {
                            out!(self.term, "stopped after {} of {n}\r\n", i + 1);
                            break;
                        }
                    }
                }
                _ => self.term.print("usage: repeat <1..1000> <command>\r\n").await,
            },
            "every" => match count.parse::<f32>() {
                Ok(s) if (0.1..=3600.0).contains(&s) && Self::wrappable(inner) => loop {
                    self.run_single(inner).await;
                    self.term.flush().await;
                    if self.key_or_timeout((s * 1000.0) as u64).await {
                        break;
                    }
                },
                _ => self.term.print("usage: every <0.1..3600 seconds> <command>\r\n").await,
            },
            "menu" => self.cmd_menu().await,
            _ => self.run_single(part).await,
        }
    }

    /// A menu for using the board without a computer: on the OLED (and the terminal), driven
    /// by the button. A tap moves to the next item, holding the button runs it, and a press
    /// stops what is running. The terminal works too: arrows or j/k, Enter, q to leave.
    async fn cmd_menu(&mut self) {
        const HOLD_MS: u64 = 500;
        const TITLE: &str = "tap: next  hold: run";
        type Label = heapless::String<16>;
        type Line = heapless::String<24>;
        let mut items: heapless::Vec<(Label, Line), 20> = heapless::Vec::new();
        let mut add = |label: &str, cmd: &str| {
            let _ = items.push((label.try_into().unwrap_or_default(), cmd.try_into().unwrap_or_default()));
        };
        add("top", "top");
        add("mandel", "mandel");
        add("plot chip temp", "plot temp");
        // The first analog pin, for a potentiometer.
        if let Some(pin) = self.sys.pins().iter().find(|p| p.adc).map(|p| p.pin) {
            let name = crate::hw::pin_name(self.sys.pin_style(), pin);
            let mut label = Label::new();
            let mut cmd = Line::new();
            let _ = write!(label, "plot {}", name.as_str());
            let _ = write!(cmd, "plot {}", name.as_str());
            add(&label, &cmd);
            label.clear();
            cmd.clear();
            let _ = write!(label, "scope {}", name.as_str());
            let _ = write!(cmd, "scope {}", name.as_str());
            add(&label, &cmd);
        }
        if !crate::env::detect(&mut self.sys).await.is_empty() {
            add("room sensor", "env watch");
            add("plot room temp", "plot env");
        }
        if self.sys.flash_area(crate::platform::Area::Log).is_some() {
            add("log chart", "log show");
        }
        // The scripts, so the board can run them on its own.
        let scripts = match crate::files::ember(&mut self.sys) {
            Ok(mut fs) => fs.list().await.unwrap_or_default(),
            Err(_) => heapless::Vec::new(),
        };
        let runnable =
            |name: &str| name.ends_with(crate::script::EXTENSION) || name.ends_with(crate::yeloka::EXTENSION);
        for f in scripts.iter().filter(|f| runnable(&f.name)).take(4) {
            let stem = &f.name[..f.name.len() - 4]; // .ynk and .ylk alike
            let mut label = Label::new();
            let mut cmd = Line::new();
            let _ = write!(label, "> {}", stem.get(..14).unwrap_or(stem));
            let _ = write!(cmd, "run {}", f.name.as_str());
            add(&label, &cmd);
        }
        add("life", "oled life");
        add("dashboard", "oled dash");
        add("logo", "oled logo");
        add("sleep", "sleep");
        add("exit", "");

        let mut on_oled = self.oled_init().await.is_ok();
        self.term.print("menu: tap the button for the next item, hold it to run; or arrows, Enter, q\r\n").await;
        if !on_oled {
            self.term.print("(no OLED: the menu is only here in the terminal)\r\n").await;
        }
        GAME_ACTIVE.store(true, Ordering::Relaxed);
        self.in_menu = true;
        let mut keys = crate::keys::KeyDecoder::new();
        let mut selected = 0;
        loop {
            // Show the menu.
            let labels: heapless::Vec<&str, 20> = items.iter().map(|(l, _)| l.as_str()).collect();
            out!(self.term, "\r> {}  ({}/{})\x1b[K", labels[selected], selected + 1, labels.len());
            self.term.flush().await;
            if on_oled {
                screens::menu(&mut self.oled, TITLE, &labels, selected);
                self.oled_mirror(&mut on_oled).await;
            }

            // Wait for a choice.
            enum Choice {
                Next,
                Run,
                Leave,
            }
            let mut buf = [0u8; 8];
            let choice = match select(BUTTON_SIGNAL.wait(), self.rx.read(&mut buf)).await {
                Either::First(pressed_at) => {
                    // Released before HOLD_MS is a tap. A release from before this press
                    // (one that stopped a command) is stale and does not count.
                    let deadline = pressed_at + embassy_time::Duration::from_millis(HOLD_MS);
                    loop {
                        match select(BUTTON_RELEASE.wait(), Timer::at(deadline)).await {
                            Either::First(released) if released >= pressed_at => break Choice::Next,
                            Either::First(_) => continue,
                            Either::Second(()) => break Choice::Run,
                        }
                    }
                }
                Either::Second(Ok(n)) => {
                    // Moves take effect one by one (several keys can come in one read);
                    // Enter or q ends the batch.
                    use crate::keys::Key;
                    let mut choice = None;
                    for &b in &buf[..n] {
                        match keys.feed(b) {
                            Some(Key::Down | Key::Char(b'j' | b' ')) => selected = (selected + 1) % items.len(),
                            Some(Key::Up | Key::Char(b'k')) => selected = (selected + items.len() - 1) % items.len(),
                            Some(Key::Enter) => choice = Some(Choice::Run),
                            Some(Key::Interrupt | Key::Char(b'q')) => choice = Some(Choice::Leave),
                            _ => {}
                        }
                        if choice.is_some() {
                            break;
                        }
                    }
                    match choice {
                        Some(c) => c,
                        None => continue,
                    }
                }
                Either::Second(Err(_)) => {
                    Timer::after_millis(100).await;
                    continue;
                }
            };
            match choice {
                Choice::Next => selected = (selected + 1) % items.len(),
                Choice::Leave => break,
                Choice::Run => {
                    let cmd = items[selected].1.clone();
                    if cmd.is_empty() {
                        break;
                    }
                    out!(self.term, "\r\n{PROMPT}{} \x1b[2m(menu)\x1b[0m\r\n", cmd.as_str());
                    BUTTON_SIGNAL.reset();
                    self.menu_stopped = false;
                    self.run_single(&cmd).await;
                    GAME_ACTIVE.store(true, Ordering::Relaxed); // in case the command handed it back
                    on_oled = self.display_ready();
                    // A command that ends by itself (mandel, logo) leaves its picture up
                    // until the next press.
                    if !self.menu_stopped {
                        self.term.print("\x1b[2m(press the button or a key for the menu)\x1b[0m").await;
                        self.term.flush().await;
                        let mut buf = [0u8; 8];
                        let _ = select(BUTTON_SIGNAL.wait(), self.rx.read(&mut buf)).await;
                    }
                    self.term.print("\r\n").await;
                }
            }
        }
        self.in_menu = false;
        GAME_ACTIVE.store(false, Ordering::Relaxed);
        self.term.print("\r\nmenu closed\r\n").await;
        if on_oled {
            self.oled.clear();
            self.oled_mirror(&mut on_oled).await;
        }
    }

    async fn cmd_alias(&mut self, rest: &str) {
        let (name, body) = split_word(rest);
        if name.is_empty() {
            if self.settings.aliases.is_empty() {
                self.term.print("no aliases. e.g.: alias hot alert 30; temp\r\n").await;
            }
            for i in 0..self.settings.aliases.len() {
                let (n, b) = self.settings.aliases[i].clone();
                out!(self.term, "  {:<16} {}\r\n", n.as_str(), b.as_str());
            }
            return;
        }
        if body.is_empty() {
            match self.settings.alias(name) {
                Some(b) => {
                    let b: heapless::String<{ settings::BODY_LEN }> = b.try_into().unwrap_or_default();
                    out!(self.term, "  {name:<16} {}\r\n", b.as_str());
                }
                None => out!(self.term, "no alias '{name}'. usage: alias <name> <command; command...>\r\n"),
            }
            return;
        }
        match self.settings.set_alias(name, body, |n| COMMAND_NAMES.contains(&n)) {
            Ok(()) => out!(self.term, "alias '{name}' set{UNSAVED}\r\n"),
            Err(e) => out!(self.term, "error: {e}\r\n"),
        }
    }

    async fn cmd_autorun(&mut self, rest: &str) {
        match rest.trim() {
            "" if self.settings.autorun.is_empty() => {
                self.term.print("no autorun. e.g.: autorun led heartbeat; oled dash\r\n").await
            }
            "" => {
                let cmd = self.settings.autorun.clone();
                out!(self.term, "at boot: {}\r\n", cmd.as_str());
            }
            "off" | "none" => {
                self.settings.autorun.clear();
                out!(self.term, "autorun off{UNSAVED}\r\n");
            }
            cmd => match self.settings.set_autorun(cmd) {
                Ok(()) => out!(self.term, "at boot: {cmd}{UNSAVED}\r\n"),
                Err(e) => out!(self.term, "error: {e}\r\n"),
            },
        }
    }

    async fn cmd_save(&mut self) {
        let blob = &mut self.bufs.file[..settings::BLOB_MAX];
        let len = self.settings.encode(blob);
        match self.sys.settings_store(&self.bufs.file[..len]) {
            Ok(()) => {
                let n = self.settings.aliases.len();
                let autorun = if self.settings.autorun.is_empty() { "no autorun" } else { "an autorun" };
                out!(self.term, "saved {n} alias(es) and {autorun} ({len} bytes)\r\n");
            }
            Err(e) => out!(self.term, "error: {e}\r\n"),
        }
    }

    /// `repeat` and `every` take one plain command (nesting them would need async recursion).
    fn wrappable(cmd: &str) -> bool {
        !cmd.is_empty() && !matches!(split_word(cmd).0, "repeat" | "every")
    }

    async fn run_single(&mut self, line: &str) {
        let rest = split_word(line).1;
        let mut args = line.split_whitespace();
        let Some(cmd) = args.next() else { return };

        match cmd {
            "help" => self.cmd_help(args.next()).await,
            "history" => {
                for (i, entry) in self.editor.history().enumerate() {
                    out!(self.term, "  {:>2}  {entry}\r\n", i + 1);
                }
            }
            "echo" => {
                for (i, word) in args.enumerate() {
                    if i > 0 {
                        self.term.print(" ").await;
                    }
                    self.term.print(word).await;
                }
                self.term.print("\r\n").await;
            }
            "info" => self.cmd_info().await,
            "ps" => self.cmd_ps().await,
            "top" => self.cmd_top().await,
            "led" => self.cmd_led(args).await,
            "temp" => {
                let sample = SAMPLE.lock(|s| s.get());
                out!(self.term, "temperature : {:.1} C\r\n", sample.reading.temp_c);
                if let Some(mv) = sample.reading.vdda_mv {
                    out!(self.term, "supply      : {mv} mV\r\n");
                }
                out!(self.term, "alert above : {:.1} C\r\n", alert_limit_c());
                out!(self.term, "samples     : {}\r\n", sample.count);
            }
            "watch" => self.cmd_watch().await,
            "graph" => self.cmd_graph().await,
            "pins" => self.cmd_pins().await,
            "gpio" => self.cmd_gpio(args).await,
            "pwm" => self.cmd_pwm(args).await,
            "fade" => self.cmd_fade(args).await,
            "adc" => self.cmd_adc(args).await,
            "knob" => self.cmd_knob(args).await,
            "i2c" => self.cmd_i2c(args).await,
            "wifi" => self.cmd_wifi(rest).await,
            "env" => self.cmd_env(args).await,
            "plot" => self.cmd_plot(args).await,
            "ls" => self.cmd_ls().await,
            "cat" => self.cmd_cat(args).await,
            "rm" => self.cmd_rm(args).await,
            "mv" => self.cmd_mv(args).await,
            "df" => self.cmd_df().await,
            "recv" => self.cmd_recv(args).await,
            "hex" => self.cmd_hex(args.next()).await,
            "edit" => self.cmd_edit(args).await,
            "format" => self.cmd_format(args.next()).await,
            "yeloka" => self.cmd_yeloka(args.next()).await,
            "sleep" => self.cmd_sleep().await,
            "log" => self.cmd_log(args).await,
            "scope" => self.cmd_scope(args).await,
            "alias" => self.cmd_alias(rest).await,
            "unalias" => match args.next() {
                Some(name) if self.settings.remove_alias(name) => out!(self.term, "removed '{name}'{UNSAVED}\r\n"),
                Some(name) => out!(self.term, "no alias '{name}'\r\n"),
                None => self.term.print("usage: unalias <name>\r\n").await,
            },
            "autorun" => self.cmd_autorun(rest).await,
            "save" => self.cmd_save().await,
            "forget" => match self.sys.settings_store(&[]) {
                Ok(()) => self.term.print("saved settings erased (the current ones stay until reboot)\r\n").await,
                Err(e) => out!(self.term, "error: {e}\r\n"),
            },
            "oled" => self.cmd_oled(rest).await,
            "calc" => self.cmd_calc(rest).await,
            // Reached only for misuse like `repeat 2 repeat 3 x`; run_command handles the rest.
            "repeat" | "every" => self.term.print("repeat and every cannot be nested\r\n").await,
            "menu" => self.term.print("the menu runs commands itself, so it cannot run inside one\r\n").await,
            "run" => self.term.print("run cannot go inside repeat or every (a script can use them)\r\n").await,
            "alert" => match args.next().and_then(|v| v.parse::<f32>().ok()) {
                Some(c) => {
                    crate::state::set_alert_limit_c(c);
                    out!(self.term, "temperature alert threshold set to {c:.1} C\r\n");
                }
                None => self.term.print("usage: alert <celsius>\r\n").await,
            },
            "uptime" => {
                let (h, m, s, ms) = uptime_parts();
                out!(self.term, "up {h:02}:{m:02}:{s:02}.{ms:03}\r\n");
            }
            "hang" => {
                self.term.print("\x1b[1;31mfreezing the executor with a blocking loop...\x1b[0m\r\n").await;
                self.term.print("no task can run now, so nobody feeds the watchdog. bye!\r\n").await;
                self.term.flush().await;
                Timer::after_millis(20).await; // let the output drain
                // A busy loop never yields back to the executor: exactly the bug a
                // watchdog protects against in a cooperative system.
                self.sys.hang();
            }
            "reboot" => {
                self.term.print("rebooting...\r\n").await;
                self.term.flush().await;
                Timer::after_millis(20).await;
                self.sys.reset();
            }
            "bootloader" => {
                self.term.print("restarting into the bootloader, see you after the update...\r\n").await;
                self.term.flush().await;
                Timer::after_millis(50).await; // let the output drain
                self.sys.enter_bootloader();
                self.term.print("this board has no bootloader the shell can start\r\n").await;
            }
            "clear" => self.term.print("\x1b[2J\x1b[H").await,
            "reaction" => self.cmd_reaction().await,
            "roll" => self.cmd_roll(args.next()).await,
            "timer" => self.cmd_timer(args).await,
            "mandel" => self.cmd_mandel().await,
            "life" => self.cmd_life().await,
            "matrix" => self.cmd_matrix().await,
            "snake" => self.cmd_snake().await,
            "2048" => self.cmd_2048().await,
            "dump" => self.cmd_dump(args).await,
            "say" => fun::say(&mut self.term, args).await,
            "fortune" => self.cmd_fortune().await,
            other => match suggest(other, COMMAND_NAMES) {
                Some(close) => out!(self.term, "unknown command: '{other}' - did you mean '{close}'?\r\n"),
                None => out!(self.term, "unknown command: '{other}' (try 'help')\r\n"),
            },
        }
    }

    async fn cmd_help(&mut self, topic: Option<&str>) {
        if let Some(topic) = topic {
            match find_command(topic) {
                Some(c) => self.print_usage(c).await,
                None => out!(self.term, "no such command: '{topic}'\r\n"),
            }
            return;
        }
        for (title, commands) in SECTIONS {
            out!(self.term, "{title}\r\n");
            for c in commands {
                self.print_usage(c).await;
            }
            self.term.print("\r\n").await;
        }
        self.term.print(KEYS_HELP).await;
        let button = self.sys.info().button;
        out!(self.term, "Press {button} to cycle LED modes.\r\n");
    }

    async fn print_usage(&mut self, c: &Command) {
        let mut call: String<32> = String::new();
        let _ = call.push_str(c.name);
        if !c.args.is_empty() {
            let _ = call.push(' ');
            let _ = call.push_str(c.args);
        }
        out!(self.term, "  {:<20} {}\r\n", call.as_str(), c.help);
    }

    async fn cmd_info(&mut self) {
        let (h, m, s, _) = uptime_parts();
        let reason = self.sys.reset_reason();
        let uid = self.sys.unique_id();
        let info = self.sys.info();
        let (board, chip, cpu, fpu) = (info.board, info.chip, info.cpu, info.fpu);
        let (mhz, flash, ram) = (info.cpu_mhz, info.flash_kib, info.ram_kib);
        let t = &mut self.term;

        out!(t, "board     : {board}\r\n");
        out!(t, "chip      : {chip}\r\n");
        match mhz {
            Some(mhz) => out!(t, "cpu       : {cpu} @ {mhz} MHz{}\r\n", if fpu { ", hardware FPU" } else { "" }),
            None => out!(t, "cpu       : {cpu}\r\n"),
        }
        if let (Some(flash), Some(ram)) = (flash, ram) {
            out!(t, "memory    : {flash} KiB flash, {ram} KiB RAM\r\n");
        }
        if let Some(uid) = uid {
            out!(t, "uid       : {}\r\n", uid.as_str());
        }
        out!(t, "runtime   : yanarkaze v{VERSION} on embassy-executor (cooperative async)\r\n");
        out!(t, "uptime    : {h:02}:{m:02}:{s:02}\r\n");
        out!(t, "reset     : {reason}\r\n");
        if let Some((used, total)) = self.sys.stack_usage() {
            out!(t, "stack     : {} of {} KB at most so far\r\n", used.div_ceil(1024), total / 1024);
        }
        if self.sleeps > 0 {
            let (n, secs) = (self.sleeps, self.sleep_secs);
            out!(t, "sleep     : {n} time(s), {secs} s in all (not counted in the uptime)\r\n");
        }
        if let Some((awake_ua, asleep_ua)) = self.sys.power_estimate() {
            // Uptime is the time awake: the clock behind it stops in deep sleep.
            let awake_s = Instant::now().as_secs() as f32;
            let asleep_s = self.sleep_secs as f32;
            let average_ua = (awake_ua as f32 * awake_s + asleep_ua as f32 * asleep_s) / (awake_s + asleep_s).max(1.0);
            out!(
                t,
                "power     : ~{:.1} mA awake, ~{asleep_ua} uA asleep: ~{:.2} mA on average since boot\r\n",
                awake_ua as f32 / 1000.0,
                average_ua / 1000.0
            );
            out!(t, "            (chip alone, typical datasheet figures; the board's other parts draw more)\r\n");
        }
    }

    /// Puts the board to sleep until the button or a key.
    async fn cmd_sleep(&mut self) {
        use crate::platform::Wake;
        self.term.print("going to sleep: the button or a key wakes it (that key is not typed)\r\n").await;
        self.term.flush().await;
        Timer::after_millis(20).await; // let the output drain
        let led = current_led_mode();
        set_led_mode(LedMode::Off);
        Timer::after_millis(10).await; // the LED task switches it off
        let oled = self.oled_ready && self.oled_cmds(&[0xAE]).await.is_ok(); // display off
        if self.rgb_on {
            let _ = self.sys.rgb_command(0xAE, &[]);
        }
        // A press that wakes the board must not also change the LED mode.
        GAME_ACTIVE.store(true, Ordering::Relaxed);
        BUTTON_SIGNAL.reset();
        let started = Instant::now();
        let (secs, woke_by, deep) = match self.sys.deep_sleep() {
            Ok(slept) => (slept.secs, slept.woke_by, true),
            Err(_) => {
                // The executor already sleeps between events; just wait for one.
                let mut buf = [0u8; 8];
                let woke_by = match select(BUTTON_SIGNAL.wait(), self.rx.read(&mut buf)).await {
                    Either::First(_) => Wake::Button,
                    Either::Second(_) => Wake::Key,
                };
                (started.elapsed().as_secs() as u32, woke_by, false)
            }
        };
        if deep {
            match woke_by {
                // Let the button task see the press that woke us, so it goes to the signal.
                Wake::Button => {
                    let _ = select(BUTTON_SIGNAL.wait(), Timer::after_millis(200)).await;
                }
                // The UART woke up in the middle of that key (and the clocks were still slow
                // for a moment): drop the garbage and the errors it made, until it has been
                // quiet for 50 ms.
                Wake::Key => {
                    let mut buf = [0u8; 16];
                    let give_up = Instant::now() + embassy_time::Duration::from_millis(500);
                    while Instant::now() < give_up {
                        if let Either::Second(()) = select(self.rx.read(&mut buf), Timer::after_millis(50)).await {
                            break;
                        }
                    }
                }
            }
        }
        BUTTON_SIGNAL.reset();
        GAME_ACTIVE.store(self.in_menu, Ordering::Relaxed);
        if self.in_menu {
            self.menu_stopped = true; // the wake-up press does not count as a menu press
        }
        set_led_mode(led);
        if oled {
            let _ = self.oled_cmds(&[0xAF]).await;
        }
        if self.rgb_on {
            let _ = self.sys.rgb_command(0xAF, &[]);
        }
        if deep {
            // Only deep sleep stops the uptime clock (and saves real power).
            self.sleeps += 1;
            self.sleep_secs += secs as u64;
        }
        let how = if woke_by == Wake::Button { "the button" } else { "a key" };
        out!(self.term, "awake again after {secs} s, woken by {how}");
        if !deep {
            self.term.print(" (light sleep: this board cannot stop its clocks)").await;
        }
        self.term.print("\r\n").await;
    }

    async fn cmd_ps(&mut self) {
        let t = &mut self.term;
        out!(t, "  {:<10} {:>10}  {}\r\n", "TASK", "WAKEUPS", "STATE");
        for stat in STATS.iter() {
            let state = match stat.name {
                "shell" => "running",
                "led" => current_led_mode().name(),
                _ => "waiting",
            };
            out!(t, "  {:<10} {:>10}  {}\r\n", stat.name, stat.wakeups(), state);
        }
        let timers = fun::ACTIVE_TIMERS.load(Ordering::Relaxed);
        out!(t, "  {:<10} {:>10}  {}/{} slots running\r\n", "countdown", "-", timers, fun::TIMER_SLOTS);
        out!(t, "  button presses: {}\r\n", BUTTON_PRESSES.load(Ordering::Relaxed));
    }

    async fn cmd_top(&mut self) {
        const REFRESH_MS: u64 = 1000;
        let mut previous = [0u32; STATS.len()];
        for (prev, stat) in previous.iter_mut().zip(STATS.iter()) {
            *prev = stat.wakeups();
        }
        let mut last = Instant::now();
        let mut on_oled = self.display_ready();
        self.term.print("\x1b[2J\x1b[?25l").await;
        for frame in 0u32.. {
            let mut rates = [None; STATS.len()];
            let (h, m, s, _) = uptime_parts();
            let elapsed_ms = last.elapsed().as_millis().max(1);
            last = Instant::now();
            let sample = SAMPLE.lock(|s| s.get());
            let led = current_led_mode();
            let board = self.sys.info().board;
            let t = &mut self.term;

            out!(t, "\x1b[H\x1b[1;38;5;208myanarkaze\x1b[0m top - {board} - up {h:02}:{m:02}:{s:02}\x1b[K\r\n");
            out!(
                t,
                "temp {:.1} C (alert {:.1} C)   led {}   button presses {}\x1b[K\r\n\x1b[K\r\n",
                sample.reading.temp_c,
                alert_limit_c(),
                led.name(),
                BUTTON_PRESSES.load(Ordering::Relaxed)
            );
            out!(t, "\x1b[7m  {:<10} {:>10} {:>8}  {:<22}\x1b[0m\r\n", "TASK", "WAKEUPS", "PER SEC", "ACTIVITY");
            for ((prev, stat), rate_out) in previous.iter_mut().zip(STATS.iter()).zip(rates.iter_mut()) {
                let now = stat.wakeups();
                let delta = now.wrapping_sub(*prev);
                *prev = now;
                let per_sec = delta as u64 * 1000 / elapsed_ms;
                let mut rate: String<12> = String::new();
                if frame == 0 {
                    let _ = rate.push('-'); // no interval to measure yet
                } else {
                    let _ = write!(rate, "{per_sec}");
                    *rate_out = Some(per_sec.min(u32::MAX as u64) as u32);
                }
                // Log-ish bar: 1, 2, 4, 8, ... wakeups per second each add one block.
                let mut bar: String<64> = String::new();
                let mut v = per_sec;
                while v > 0 && bar.len() < 60 {
                    let _ = bar.push('\u{25a0}');
                    v /= 2;
                }
                out!(
                    t,
                    "  {:<10} {:>10} {:>8}  \x1b[36m{}\x1b[0m\x1b[K\r\n",
                    stat.name,
                    now,
                    rate.as_str(),
                    bar.as_str()
                );
            }
            let timers = fun::ACTIVE_TIMERS.load(Ordering::Relaxed);
            out!(t, "  {:<10} {:>10} {:>8}  {}/{} running\x1b[K\r\n", "countdown", "-", "-", timers, fun::TIMER_SLOTS);
            out!(t, "\x1b[K\r\n\x1b[2many key stops\x1b[0m\x1b[K");
            self.term.flush().await;
            if on_oled {
                let rows: heapless::Vec<screens::TopRow, { STATS.len() }> = STATS
                    .iter()
                    .zip(rates)
                    .map(|(stat, per_sec)| screens::TopRow { name: stat.name, per_sec })
                    .collect();
                screens::top(&mut self.oled, h * 3600 + m * 60 + s, &rows);
                self.oled_mirror(&mut on_oled).await;
            }
            if self.key_or_timeout(REFRESH_MS).await {
                break;
            }
        }
        self.term.print("\x1b[?25h\r\n").await;
    }

    async fn cmd_led<'a>(&mut self, mut args: impl Iterator<Item = &'a str>) {
        const USAGE: &str = "usage: led on | off | blink [ms] | heartbeat | morse <text>\r\n";
        let mode = match args.next() {
            Some("on") => LedMode::On,
            Some("off") => LedMode::Off,
            Some("heartbeat") => LedMode::Heartbeat,
            Some("blink") => {
                let ms = args.next().and_then(|v| v.parse().ok()).unwrap_or(500u32);
                LedMode::Blink(ms.clamp(20, 10_000))
            }
            Some("morse") => {
                let mut text: String<MORSE_MAX> = String::new();
                for (i, word) in args.enumerate() {
                    if i > 0 {
                        let _ = text.push(' ');
                    }
                    let _ = text.push_str(word);
                }
                if text.is_empty() {
                    self.term.print("usage: led morse <text>\r\n").await;
                    return;
                }
                LedMode::Morse(text)
            }
            _ => {
                self.term.print(USAGE).await;
                return;
            }
        };
        out!(self.term, "led mode -> {}\r\n", mode.name());
        set_led_mode(mode);
    }

    async fn cmd_calc(&mut self, expr: &str) {
        if expr.is_empty() {
            self.term.print("usage: calc <expression>, e.g. calc 0x1F << 4 | 3\r\n").await;
            return;
        }
        match calc::eval(expr) {
            Ok(calc::Value::Int(i)) => {
                out!(self.term, "= {i}  ({i:#x}");
                if (0..=0xFFFF_FFFF).contains(&i) {
                    out!(self.term, ", {i:#b}");
                }
                self.term.print(")\r\n").await;
            }
            Ok(calc::Value::Float(f)) => out!(self.term, "= {f}\r\n"),
            Err(e) => {
                out!(self.term, "error: {e}\r\n");
                if let calc::Error::Syntax(at) = e {
                    // Echo the expression and point at the problem.
                    out!(self.term, "  {expr}\r\n  {:>w$}\r\n", "^", w = at + 1);
                }
            }
        }
    }

    async fn cmd_graph(&mut self) {
        const ROWS: usize = 10;
        const BLOCKS: [char; 9] =
            [' ', '\u{2581}', '\u{2582}', '\u{2583}', '\u{2584}', '\u{2585}', '\u{2586}', '\u{2587}', '\u{2588}'];
        self.term.print("\x1b[2J\x1b[?25l").await;
        loop {
            let data: heapless::Vec<f32, HISTORY_SECS> = TEMP_HISTORY.lock(|h| h.borrow().iter().collect());
            let limit = alert_limit_c();
            self.term.print("\x1b[H").await;
            let Some(&now) = data.last() else {
                self.term.print("collecting samples...\x1b[K\r\n").await;
                if self.key_or_timeout(500).await {
                    break;
                }
                continue;
            };
            let (mut lo, mut hi) = data.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
            out!(
                self.term,
                "\x1b[1mtemperature\x1b[0m, last {} s   now {now:.2} C   min {lo:.2}   max {hi:.2}   alert {limit:.1}\x1b[K\r\n\r\n",
                data.len()
            );
            // At least one degree of range, so sensor noise does not fill the whole chart.
            if hi - lo < 1.0 {
                let mid = (hi + lo) / 2.0;
                (lo, hi) = (mid - 0.5, mid + 0.5);
            }
            for row in (0..ROWS).rev() {
                let mut line: String<512> = String::new();
                let label = lo + (hi - lo) * (row + 1) as f32 / ROWS as f32;
                let _ = write!(line, "{label:7.2} \u{2502}");
                // Right-align, so the newest point is always under "now".
                for _ in data.len()..HISTORY_SECS {
                    let _ = line.push(' ');
                }
                let mut red = false;
                for &v in &data {
                    let hot = v > limit;
                    if hot != red {
                        let _ = line.push_str(if hot { "\x1b[31m" } else { "\x1b[36m" });
                        red = hot;
                    } else if line.ends_with('\u{2502}') {
                        let _ = line.push_str("\x1b[36m");
                    }
                    let _ = line.push(BLOCKS[chart_level(v, lo, hi, row, ROWS)]);
                }
                let _ = line.push_str("\x1b[0m\x1b[K\r\n");
                self.term.print(&line).await;
            }
            let mut axis: String<256> = String::new();
            let _ = axis.push_str("        \u{2514}");
            for _ in 0..HISTORY_SECS {
                let _ = axis.push('\u{2500}');
            }
            // Printed in two parts: the box-drawing axis alone nearly fills out!'s buffer.
            self.term.print(&axis).await;
            out!(self.term, "\r\n         -{HISTORY_SECS}s{:>w$}\x1b[K\r\n", "now", w = HISTORY_SECS - 3);
            out!(self.term, "\r\n\x1b[2mone point per second, any key stops\x1b[0m\x1b[K");
            self.term.flush().await;
            if self.key_or_timeout(1000).await {
                break;
            }
        }
        self.term.print("\x1b[?25h\r\n").await;
    }

    async fn cmd_watch(&mut self) {
        self.term.print("live temperature - press any key to stop\r\n").await;
        loop {
            let reading = SAMPLE.lock(|s| s.get()).reading;
            let limit = alert_limit_c();
            // Map 20..45 C onto a 40 character bar.
            let len = (((reading.temp_c - 20.0) / 25.0 * 40.0) as i32).clamp(0, 40) as usize;
            let color = if reading.temp_c > limit { "31" } else { "36" };
            let mut bar: String<48> = String::new();
            for i in 0..40 {
                let _ = bar.push(if i < len { '#' } else { '.' });
            }
            out!(self.term, "\r  {:6.2} C  \x1b[{}m{}\x1b[0m ", reading.temp_c, color, bar.as_str());
            if self.key_or_timeout(250).await {
                break;
            }
        }
        self.term.print("\r\n").await;
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::format;

    #[test]
    fn command_names_are_unique() {
        for (i, a) in COMMAND_NAMES.iter().enumerate() {
            assert!(!COMMAND_NAMES[i + 1..].contains(a), "'{a}' is listed twice");
        }
    }

    #[test]
    fn every_listed_command_is_dispatched() {
        // Cheap guard against adding a table entry but forgetting the `match` arm.
        let source = include_str!("shell.rs");
        let dispatch = &source[source.find("async fn run_single").unwrap()..];
        for name in COMMAND_NAMES {
            let arm = format!("\"{name}\" =>");
            let first_of_several = format!("\"{name}\" |");
            let last_of_several = format!("| \"{name}\" =>");
            assert!(
                [arm, first_of_several, last_of_several].iter().any(|p| dispatch.contains(p.as_str())),
                "'{name}' is not handled by run_single"
            );
        }
    }

    #[test]
    fn usage_fits_the_help_column() {
        for c in all_commands() {
            assert!(c.name.len() + 1 + c.args.len() <= 20, "usage of '{}' is too long", c.name);
        }
    }

    #[test]
    fn typos_and_prefixes() {
        assert_eq!(distance("tex", "text"), 1);
        assert_eq!(distance("tmep", "temp"), 1);
        assert_eq!(distance("tmep", "top"), 2);
        assert_eq!(suggest("tmep", COMMAND_NAMES), Some("temp"));
        assert_eq!(suggest("hlep", COMMAND_NAMES), Some("help"));
        assert_eq!(suggest("xyzzy", COMMAND_NAMES), None);
        assert_eq!(resolve("tex", OLED_ACTIONS), Some("text"));
        assert_eq!(resolve("text", OLED_ACTIONS), Some("text"));
        assert_eq!(resolve("te", OLED_ACTIONS), None); // text or temp
        assert_eq!(resolve("on", OLED_ACTIONS), Some("on")); // exact beats the prefix of nothing else
        assert_eq!(resolve("o", OLED_ACTIONS), None); // on or off
    }

    #[test]
    fn splitting_words() {
        assert_eq!(split_word("  led  on x"), ("led", "on x"));
        assert_eq!(split_word("ps"), ("ps", ""));
        assert_eq!(split_word(""), ("", ""));
    }

    #[test]
    fn chart_levels() {
        // A 2-row chart from 0 to 2: 1.0 fills the bottom row and leaves the top empty.
        assert_eq!(chart_level(1.0, 0.0, 2.0, 0, 2), 8);
        assert_eq!(chart_level(1.0, 0.0, 2.0, 1, 2), 0);
        assert_eq!(chart_level(1.5, 0.0, 2.0, 1, 2), 4);
        assert_eq!(chart_level(-5.0, 0.0, 2.0, 0, 2), 0);
        assert_eq!(chart_level(9.0, 0.0, 2.0, 1, 2), 8);
    }

    #[test]
    fn completion_contexts() {
        assert_eq!(complete("").len(), COMMAND_NAMES.len());
        assert_eq!(complete("help ").len(), COMMAND_NAMES.len());
        assert_eq!(complete("led "), LED_MODES);
        assert!(complete("led blink ").is_empty());
        assert!(complete("nope ").is_empty());
        // After `;` and inside repeat / every, completion starts over with a command.
        assert_eq!(complete("temp; ").len(), COMMAND_NAMES.len());
        assert_eq!(complete("repeat 3 ").len(), COMMAND_NAMES.len());
        assert_eq!(complete("every 2 led "), LED_MODES);
        assert_eq!(complete("gpio 16 "), GPIO_ACTIONS);
        assert!(complete("gpio 16 read ").is_empty());
        assert_eq!(complete("ps; repeat 3 led "), LED_MODES);
        assert!(complete("repeat ").is_empty()); // the count comes first
    }
}
