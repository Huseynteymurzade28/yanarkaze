//! yeloka: a small language for scripts with logic, run with `yeloka <file>` (`.ylk`).
//!
//! ```text
//! let n = 1
//! while n <= 5 {
//!     if n % 2 == 0 { print n, "is even" } else { print n, "is odd" }
//!     gpio("D2", n % 2)
//!     sleep(200)
//!     n = n + 1
//! }
//! ```
//!
//! So far: integers, floats and strings, variables, `+ - * / %`, comparisons, `and` / `or` / `not`, `print`,
//! `if` / `else`, `while` and `for` with `break` / `continue`, functions (`fn sq(x) { return x * x }`) and calls like
//! `sleep(500)` or `temp()`, which the shell answers.
//!
//! A `fn` is defined at the top level and can be called from anywhere, before its
//! definition too. Its parameters and `let`s are its own; it can read and change the top
//! level's variables, not another `fn`'s. Without a `return` it returns 0.
//!
//! Two whole numbers make a whole number (`7 / 2` is 3), a float on either side a float
//! (`7.0 / 2` is 3.5; a literal with a dot is a float). `int`, `round` and `float` convert;
//! the language answers them itself.
//!
//! Strings can be kept in variables, passed to calls and printed, and compared with `==` and
//! `!=`, so a pin can have a name: `let led = "D2"`. `+` with a string on either side joins
//! (`"temp: " + t`); they do no other arithmetic. A string written in the program is only
//! where it is in the source; a joined one is in a room of [`STRINGS`] bytes, which is
//! compacted when it fills up (see [`Program::step`]).
//!
//! Lists hold numbers and strings (not other lists): `let t = [21.5, 22.0]`, `t[0]`,
//! `t[-1]` (the last), `t[1] = 3`, `len(t)`, `push(t, x)` adds at the end, `pop(t)` takes
//! the last off and gives it, `del(t, i)` takes item `i` out and gives it. `for x in t { }`
//! goes round once for each item, `x` being the item (`break` and `continue` work in it). A list is shared, not copied: after `let u = t`, a `push(u, 1)`
//! shows in `t` too. `print t` shows `[21.5, 22.0]`, and a list given to the shell (to
//! `append`, say) goes as that text. All lists share a room of [`LIST_ITEMS`] items, which
//! is compacted like the strings' when it fills up. `len` of a string counts its characters.
//!
//! It runs straight from the source text (no syntax tree, so no heap), one statement per
//! [`Program::step`], so the shell prints each line as it comes and a key stops a program
//! that does not end. The blocks it is inside are a small stack: at the `}` of a loop it
//! goes back to the `while`, a block that is not taken is skipped by matching braces.
//!
//! The program keeps no reference to its source, which the caller passes to every step:
//! between steps the caller is free to use the buffer the source lives in, and itself.
//!
//! A call to a `fn` stops the step too: the program goes into its body, and when it
//! returns, the statement that called it runs again with the result as a reply, the way the
//! shell's calls do (below). So `fn`s recurse on a stack of their own, not Rust's.
//!
//! A call to the shell stops the step: [`Step::Call`] hands it to the caller, which does it (it may take
//! time, like `sleep`) and gives the result to [`Program::reply`]. The statement then runs
//! again from its start, and the calls it has already made answer from their replies, in
//! order, so each one happens exactly once. That is safe because only whole statements
//! change anything: a `let` stores its value after working it out, a block is entered after
//! its condition.

use core::fmt::Write as _;

use heapless::String;

/// The file name ending of yeloka programs; `blink` runs `blink.ylk`.
pub const EXTENSION: &str = ".ylk";
/// Variables, all functions' together.
const MAX_VARS: usize = 128;
/// Blocks inside blocks, and calls to `fn`s inside calls.
const MAX_DEPTH: usize = 64;
/// Calls in one statement.
const MAX_CALLS: usize = 8;
/// The replies kept for the statements waiting on a `fn`, all together.
const MAX_REPLIES: usize = 64;
/// `fn` definitions.
const MAX_FNS: usize = 16;
/// Arguments to one call.
pub const MAX_ARGS: usize = 4;
/// The longest line one `print` makes; the rest is cut off.
pub const LINE: usize = 128;
/// The longest string given to the shell in a call (a line for a file, say); the rest is
/// cut off.
pub const ARG: usize = LINE;
/// The room for strings made by joining (`"temp: " + t`), all of them together.
pub const STRINGS: usize = 1024;
/// Function names are cut to this (the shell's are all shorter).
const NAME: usize = 16;
/// The room for the items of all lists together.
pub const LIST_ITEMS: usize = 256;
/// Lists, counting the ones no variable holds any more until they are cleared away.
const MAX_LISTS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Syntax,
    UnknownVariable,
    DivideByZero,
    TooManyVariables,
    TooDeep,
    TooManyArguments,
    TooManyCalls,
    TooManyFunctions,
    SameFunctionTwice,
    /// A `fn` inside a block or another `fn`.
    FnNotAtTop,
    ReturnOutside,
    BreakOutside,
    WrongArgumentCount,
    /// A string or a list where a number is needed.
    NotANumber,
    /// Something else where a list is needed (or, for `len`, a list or a string).
    NotAList,
    /// An index that is not a whole number inside the list.
    BadIndex,
    /// `pop` on an empty list.
    EmptyList,
    /// A list put into a list.
    ListInList,
    /// The lists do not fit in [`LIST_ITEMS`] items and [`MAX_LISTS`] lists, even after the
    /// ones no longer used have gone.
    ListsFull,
    /// `round`'s digits are not 0 to 6.
    BadDigits,
    /// The strings made by joining do not fit in [`STRINGS`], even after the ones no longer
    /// used have gone.
    StringsFull,
    /// Not an error: a call is waiting for its reply. Never leaves [`Program::step`].
    Pending,
    /// Not an error: a call to a `fn` has just entered it. Never leaves [`Program::step`].
    Entered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    /// 1-based line of the source.
    pub line: usize,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let what = match self.kind {
            ErrorKind::Syntax => "syntax error",
            ErrorKind::UnknownVariable => "unknown variable (give it a value with let first)",
            ErrorKind::DivideByZero => "division by zero",
            ErrorKind::TooManyVariables => "too many variables (128 at most, counting every fn call's own)",
            ErrorKind::TooDeep => "nested too deep (64 blocks and fn calls at most)",
            ErrorKind::TooManyArguments => "too many arguments (4 at most)",
            ErrorKind::TooManyCalls => "too many calls in one statement (8 at most)",
            ErrorKind::TooManyFunctions => "too many functions (16 at most)",
            ErrorKind::SameFunctionTwice => "a function with this name is already defined",
            ErrorKind::FnNotAtTop => "fn can only be at the top level, outside any block",
            ErrorKind::ReturnOutside => "return outside a function",
            ErrorKind::BreakOutside => "break or continue outside a loop",
            ErrorKind::WrongArgumentCount => "wrong number of arguments for this function",
            ErrorKind::NotANumber => "a string or a list where a number is needed",
            ErrorKind::NotAList => "a list is needed here (len takes a string too)",
            ErrorKind::BadIndex => "no such place in the list (0 to len - 1, or -1 for the last)",
            ErrorKind::EmptyList => "pop from an empty list",
            ErrorKind::ListInList => "a list cannot hold another list",
            ErrorKind::ListsFull => "out of room for lists (256 items in 32 lists)",
            ErrorKind::BadDigits => "round(x, digits): digits must be 0 to 6",
            ErrorKind::StringsFull => "out of room for strings (1024 bytes for joined text)",
            ErrorKind::Pending | ErrorKind::Entered => "a call is waiting",
        };
        write!(f, "line {}: {what}", self.line)
    }
}

/// What a step did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Ran,
    /// A `print`: its line is in [`Program::output`].
    Printed,
    /// A call, in [`Program::call`]: do it, then [`Program::reply`] before the next step.
    Call,
    Done,
}

/// A call the program makes, for the caller to carry out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    pub name: String<NAME>,
    pub args: heapless::Vec<Arg, MAX_ARGS>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    Int(i32),
    Float(f32),
    Str(String<ARG>),
}

/// A number the shell gives back for a call: [`Program::reply`] takes either kind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Num {
    Int(i32),
    Float(f32),
}

impl From<i32> for Num {
    fn from(n: i32) -> Self {
        Num::Int(n)
    }
}

impl From<f32> for Num {
    fn from(x: f32) -> Self {
        Num::Float(x)
    }
}

/// A value: a whole number, a float, or a string. A string written in the program is where
/// its text is in the source (it needs no room of its own); one made by joining is in
/// [`Program::strings`]. Neither is ever empty as a `Joined`: an empty one is `Str(0, 0)`.
/// A list is its place in [`Program::lists`].
#[derive(Clone, Copy, Debug, PartialEq)]
enum Value {
    Int(i32),
    Float(f32),
    Str(usize, usize),
    Joined(usize, usize),
    List(usize),
}

impl Value {
    fn num(self) -> R<Num> {
        match self {
            Value::Int(n) => Ok(Num::Int(n)),
            Value::Float(x) => Ok(Num::Float(x)),
            Value::Str(..) | Value::Joined(..) | Value::List(_) => Err(ErrorKind::NotANumber),
        }
    }

    fn is_str(self) -> bool {
        matches!(self, Value::Str(..) | Value::Joined(..))
    }

    fn float(self) -> R<f32> {
        Ok(match self.num()? {
            Num::Int(n) => n as f32,
            Num::Float(x) => x,
        })
    }

    /// As a condition: a number other than 0 is true.
    fn truth(self) -> R<bool> {
        Ok(match self.num()? {
            Num::Int(n) => n != 0,
            Num::Float(x) => x != 0.0,
        })
    }
}

impl From<Num> for Value {
    fn from(n: Num) -> Self {
        match n {
            Num::Int(n) => Value::Int(n),
            Num::Float(x) => Value::Float(x),
        }
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Int(b as i32)
    }
}

/// Where a list's items are in [`Program::items`]: `len` of them from `start`, in a place
/// with room for `cap`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    start: usize,
    len: usize,
    cap: usize,
}

/// A block the program is inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Frame {
    /// A branch of an `if`: when it ends, any `else` after it is skipped.
    Branch,
    /// The body of the `while` at this position: when it ends, the `while` runs again.
    Loop(usize),
    /// The body of a `for`: when it ends, it runs again for the next item.
    For(ForLoop),
    /// The body of a `fn`, and what to go back to when it returns.
    Call(Caller),
}

/// A `for x in list` going round: its body (after the `{`), the variable `x` is (by its
/// place in [`Program::vars`]), the list (held here, so it is not cleared away while the
/// loop runs) and the item it is at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ForLoop {
    body: usize,
    var: usize,
    list: usize,
    at: usize,
}

/// Where a call to a `fn` came from: what the program goes back to when it returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Caller {
    /// The statement that made the call, which runs again with the result as a reply.
    statement: usize,
    vars_base: usize,
    reply_base: usize,
    globals: usize,
}

/// A `fn`: where its name, its parameters (after the `(`) and its body (after the `{`) are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FnDef {
    name: (usize, usize),
    params: usize,
    body: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tok<'a> {
    Num(i32),
    Float(f32),
    Ident(&'a str),
    Str(&'a str),
    /// One or two characters: `+`, `==`, `{`, ...
    Op(&'a str),
    /// A newline or `;`: the end of a statement.
    End,
    Eof,
}

/// A program being run, one step at a time. It takes a few KB, so the shell keeps one in a
/// static and [`Program::reset`]s it for every run.
pub struct Program {
    pos: usize,
    /// Each variable: where its name is in the source (start, end), and its value. The
    /// running `fn`'s own are from `vars_base` on; the top level's are below `globals` (all
    /// of them, outside any `fn`).
    vars: heapless::Vec<(usize, usize, Value), MAX_VARS>,
    vars_base: usize,
    globals: usize,
    /// How many `fn` calls the program is inside.
    depth: usize,
    frames: heapless::Vec<Frame, MAX_DEPTH>,
    fns: heapless::Vec<FnDef, MAX_FNS>,
    /// The `fn`s have been found (before the first step).
    scanned: bool,
    out: String<LINE>,
    /// The text of the strings made by joining, one after another. When it is full, the
    /// ones no variable or reply holds any more are dropped ([`Program::compact`]).
    strings: heapless::Vec<u8, STRINGS>,
    /// The items of the lists, each list's in one place. A list grows where it is: the
    /// items after it move up to make room.
    items: heapless::Vec<Value, LIST_ITEMS>,
    /// The lists, by number; `None` for a free number.
    lists: [Option<Span>; MAX_LISTS],
    /// The results of the calls the statements made so far, in order: the running
    /// statement's are from `reply_base` on, the ones below belong to statements waiting
    /// for a `fn` to return.
    replies: heapless::Vec<Value, MAX_REPLIES>,
    reply_base: usize,
    /// The next step runs the same statement again, with the replies it has.
    again: bool,
    /// Where the running statement starts.
    statement: usize,
    /// How many calls the current run of the statement has come to.
    calls: usize,
    call: Call,
}

impl Program {
    pub const fn new() -> Self {
        Program {
            pos: 0,
            vars: heapless::Vec::new(),
            vars_base: 0,
            globals: 0,
            depth: 0,
            frames: heapless::Vec::new(),
            fns: heapless::Vec::new(),
            scanned: false,
            out: String::new(),
            strings: heapless::Vec::new(),
            items: heapless::Vec::new(),
            lists: [None; MAX_LISTS],
            replies: heapless::Vec::new(),
            reply_base: 0,
            again: false,
            statement: 0,
            calls: 0,
            call: Call { name: String::new(), args: heapless::Vec::new() },
        }
    }

    /// Back to the start, for another program (in place: a new one would be built on the
    /// stack first).
    pub fn reset(&mut self) {
        self.pos = 0;
        self.vars.clear();
        self.vars_base = 0;
        self.globals = 0;
        self.depth = 0;
        self.frames.clear();
        self.fns.clear();
        self.scanned = false;
        self.out.clear();
        self.strings.clear();
        self.items.clear();
        self.lists = [None; MAX_LISTS];
        self.replies.clear();
        self.reply_base = 0;
        self.again = false;
        self.statement = 0;
        self.calls = 0;
        self.call.name.clear();
        self.call.args.clear();
    }

    /// Runs one statement (or the end of a block) of `src`, which must be the same source
    /// every time.
    pub fn step(&mut self, src: &str) -> Result<Step, Error> {
        if !self.scanned {
            self.scanned = true;
            Interp { src, p: self }.scan().map_err(|kind| Error { kind, line: self.line(src) })?;
        }
        if !self.again {
            self.replies.truncate(self.reply_base);
        }
        self.again = false;
        self.statement = self.pos;
        self.calls = 0;
        let mut result = (Interp { src, p: self }).step();
        if matches!(result, Err(ErrorKind::StringsFull | ErrorKind::ListsFull)) {
            // Nothing the statement did has been kept (only whole statements change
            // anything, and its calls' replies stay; a `push` or `pop` is one of those calls,
            // so it is not done twice), so it can run again with more room.
            self.compact();
            self.pos = self.statement;
            self.calls = 0;
            result = (Interp { src, p: self }).step();
        }
        match result {
            Err(ErrorKind::Pending) => {
                self.pos = self.statement;
                self.again = true;
                Ok(Step::Call)
            }
            Err(ErrorKind::Entered) => Ok(Step::Ran),
            result => result.map_err(|kind| Error { kind, line: self.line(src) }),
        }
    }

    /// What the last `print` printed (without the newline).
    pub fn output(&self) -> &str {
        &self.out
    }

    /// The call a [`Step::Call`] is waiting on.
    pub fn call(&self) -> &Call {
        &self.call
    }

    /// The result of the call a [`Step::Call`] asked for.
    pub fn reply(&mut self, value: impl Into<Num>) {
        let _ = self.replies.push(value.into().into()); // there is room: `reply_slot` checked
    }

    /// A string as the result of the call a [`Step::Call`] asked for (what `read` read). It
    /// goes with the joined strings; `false` if there is no room for it even after the ones
    /// no longer used are cleared away.
    pub fn reply_str(&mut self, s: &str) -> bool {
        if self.strings.len() + s.len() > STRINGS {
            self.compact(); // between steps, so every value is in `vars` and `replies`
        }
        let start = self.strings.len();
        if self.strings.extend_from_slice(s.as_bytes()).is_err() {
            return false;
        }
        let v = if s.is_empty() { Value::Str(0, 0) } else { Value::Joined(start, self.strings.len()) };
        let _ = self.replies.push(v); // there is room: `reply_slot` checked
        true
    }

    /// Where the joined strings the variables, replies and list items hold are.
    fn joined(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        let values = self.vars.iter().map(|v| v.2).chain(self.replies.iter().copied());
        values.chain(self.items.iter().copied()).filter_map(|v| match v {
            Value::Joined(a, b) => Some((a, b)),
            _ => None,
        })
    }

    /// Clears away the lists and joined strings that nothing holds any more. Between
    /// statements, the variables and replies are all the values there are.
    fn compact(&mut self) {
        self.compact_lists();
        self.compact_strings();
    }

    /// Frees the lists no variable or reply holds (a list holds no lists), and moves the
    /// items of the rest down to the start of [`Program::items`], without the room they had
    /// to spare.
    fn compact_lists(&mut self) {
        let mut live = [false; MAX_LISTS];
        for v in self.vars.iter().map(|v| v.2).chain(self.replies.iter().copied()) {
            if let Value::List(id) = v {
                live[id] = true;
            }
        }
        for f in &self.frames {
            if let Frame::For(f) = f {
                live[f.list] = true;
            }
        }
        let mut moved = [false; MAX_LISTS];
        let mut kept = 0;
        // Lowest place first, so each one moves down over places already moved or free.
        loop {
            let next = (0..MAX_LISTS)
                .filter(|&i| live[i] && !moved[i])
                .filter_map(|i| self.lists[i].map(|s| (s.start, i)))
                .min();
            let Some((_, i)) = next else { break };
            let Some(s) = self.lists[i] else { break };
            self.items.copy_within(s.start..s.start + s.len, kept);
            self.lists[i] = Some(Span { start: kept, len: s.len, cap: s.len });
            moved[i] = true;
            kept += s.len;
        }
        for (slot, live) in self.lists.iter_mut().zip(live) {
            if !live {
                *slot = None;
            }
        }
        self.items.truncate(kept);
    }

    /// Drops the joined strings that no value holds any more, moving the rest down to the
    /// start of [`Program::strings`].
    fn compact_strings(&mut self) {
        let mut kept = 0;
        let mut from = 0;
        // Strings that start in the same place are one growing string (`t = s + "!"` grows
        // `s` where it is): each is the start of the longest. Others never overlap.
        loop {
            // The lowest string still to move, and the end of the longest that starts there.
            let Some(a) = self.joined().map(|(a, _)| a).filter(|&a| a >= from).min() else { break };
            let b = self.joined().filter(|&(s, _)| s == a).map(|(_, e)| e).max().unwrap_or(a);
            self.strings.copy_within(a..b, kept);
            let values = self.vars.iter_mut().map(|v| &mut v.2).chain(self.replies.iter_mut());
            for v in values.chain(self.items.iter_mut()) {
                if let Value::Joined(s, e) = *v
                    && s == a
                {
                    *v = Value::Joined(kept, kept + e - s);
                }
            }
            kept += b - a;
            from = b;
        }
        self.strings.truncate(kept);
    }

    /// The 1-based source line the program is at (for the caller's own errors, about a call).
    pub fn line(&self, src: &str) -> usize {
        src[..self.pos.min(src.len())].matches('\n').count() + 1
    }
}

type R<T> = Result<T, ErrorKind>;

/// A program and its source, for the length of one step.
struct Interp<'a, 'p> {
    src: &'a str,
    p: &'p mut Program,
}

impl<'a> Interp<'a, '_> {
    /// The next token, without consuming it.
    fn peek(&self) -> (Tok<'a>, usize) {
        let b = self.src.as_bytes();
        let mut i = self.p.pos;
        // Spaces, tabs and comments (`#` to the end of the line).
        loop {
            while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r') {
                i += 1;
            }
            if i < b.len() && b[i] == b'#' {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            break;
        }
        if i >= b.len() {
            return (Tok::Eof, i);
        }
        let start = i;
        match b[i] {
            b'\n' | b';' => (Tok::End, i + 1),
            b'0'..=b'9' => {
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                // A dot with a digit after it makes a float: `2.5`, `7.0`.
                if i + 1 < b.len() && b[i] == b'.' && b[i + 1].is_ascii_digit() {
                    i += 1;
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1;
                    }
                    return (Tok::Float(self.src[start..i].parse().unwrap_or(f32::INFINITY)), i);
                }
                (Tok::Num(self.src[start..i].parse().unwrap_or(i32::MAX)), i)
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                (Tok::Ident(&self.src[start..i]), i)
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                    i += 1;
                }
                (Tok::Str(&self.src[start + 1..i]), (i + 1).min(b.len()))
            }
            _ => {
                let two = self.src.get(i..i + 2).unwrap_or("");
                if matches!(two, "==" | "!=" | "<=" | ">=") {
                    (Tok::Op(two), i + 2)
                } else {
                    let len = self.src[i..].chars().next().map_or(1, char::len_utf8);
                    (Tok::Op(&self.src[i..i + len]), i + len)
                }
            }
        }
    }

    fn next(&mut self) -> Tok<'a> {
        let (t, end) = self.peek();
        self.p.pos = end;
        t
    }

    fn expect(&mut self, op: &str) -> R<()> {
        match self.next() {
            Tok::Op(o) if o == op => Ok(()),
            _ => Err(ErrorKind::Syntax),
        }
    }

    fn skip_ends(&mut self) {
        while self.peek().0 == Tok::End {
            self.next();
        }
    }

    // --- expressions, lowest precedence first

    fn expr(&mut self) -> R<Value> {
        let mut v = self.and()?;
        while self.peek().0 == Tok::Ident("or") {
            self.next();
            let r = self.and()?;
            v = Value::from(v.truth()? || r.truth()?);
        }
        Ok(v)
    }

    fn and(&mut self) -> R<Value> {
        let mut v = self.not()?;
        while self.peek().0 == Tok::Ident("and") {
            self.next();
            let r = self.not()?;
            v = Value::from(v.truth()? && r.truth()?);
        }
        Ok(v)
    }

    fn not(&mut self) -> R<Value> {
        if self.peek().0 == Tok::Ident("not") {
            self.next();
            return Ok(Value::from(!self.not()?.truth()?));
        }
        self.compare()
    }

    fn compare(&mut self) -> R<Value> {
        let l = self.sum()?;
        let op = match self.peek().0 {
            Tok::Op(o @ ("==" | "!=" | "<" | "<=" | ">" | ">=")) => o,
            _ => return Ok(l),
        };
        self.next();
        let r = self.sum()?;
        let list = |v| matches!(v, Value::List(_));
        if matches!(op, "==" | "!=") && (l.is_str() || r.is_str() || list(l) || list(r)) {
            return Ok(Value::from(self.same(l, r) == (op == "==")));
        }
        // Two whole numbers compare as they are, a float with anything as floats.
        let order = match (l.num()?, r.num()?) {
            (Num::Int(l), Num::Int(r)) => l.partial_cmp(&r),
            _ => l.float()?.partial_cmp(&r.float()?),
        };
        // NaN is in no order with anything: only `!=` is true for it.
        let Some(order) = order else { return Ok(Value::from(op == "!=")) };
        use core::cmp::Ordering::*;
        Ok(Value::from(match op {
            "==" => order == Equal,
            "!=" => order != Equal,
            "<" => order == Less,
            "<=" => order != Greater,
            ">" => order == Greater,
            _ => order != Less,
        }))
    }

    fn sum(&mut self) -> R<Value> {
        let mut v = self.product()?;
        loop {
            let op = match self.peek().0 {
                Tok::Op(o @ ("+" | "-")) => o,
                _ => return Ok(v),
            };
            self.next();
            let r = self.product()?;
            v = if op == "+" && (v.is_str() || r.is_str()) { self.join(v, r)? } else { arith(op, v, r)? };
        }
    }

    fn product(&mut self) -> R<Value> {
        let mut v = self.unary()?;
        loop {
            let op = match self.peek().0 {
                Tok::Op(o @ ("*" | "/" | "%")) => o,
                _ => return Ok(v),
            };
            self.next();
            let r = self.unary()?;
            v = arith(op, v, r)?;
        }
    }

    fn unary(&mut self) -> R<Value> {
        if self.peek().0 == Tok::Op("-") {
            self.next();
            return Ok(match self.unary()?.num()? {
                Num::Int(n) => Value::Int(n.wrapping_neg()),
                Num::Float(x) => Value::Float(-x),
            });
        }
        let mut v = self.primary()?;
        // `t[i]`
        while self.peek().0 == Tok::Op("[") {
            self.next();
            let i = self.expr()?;
            self.expect("]")?;
            v = self.p.items[self.place(v, i)?];
        }
        Ok(v)
    }

    fn primary(&mut self) -> R<Value> {
        match self.next() {
            Tok::Num(n) => Ok(Value::Int(n)),
            Tok::Float(x) => Ok(Value::Float(x)),
            Tok::Str(s) => {
                let start = self.offset(s);
                Ok(Value::Str(start, start + s.len()))
            }
            Tok::Ident(name) if self.peek().0 == Tok::Op("(") => self.call(name),
            Tok::Ident(name) => self.var(name).map(|i| self.p.vars[i].2).ok_or(ErrorKind::UnknownVariable),
            Tok::Op("(") => {
                let v = self.expr()?;
                self.expect(")")?;
                Ok(v)
            }
            Tok::Op("[") => self.literal(),
            _ => Err(ErrorKind::Syntax),
        }
    }

    /// `[a, b, ...]` (the `[` was just read): a new list. It may go over several lines.
    fn literal(&mut self) -> R<Value> {
        let mut start = self.p.items.len();
        let mut n = 0;
        self.skip_ends();
        if self.peek().0 != Tok::Op("]") {
            loop {
                let v = self.expr()?;
                let v = self.item(v)?;
                let items = &mut self.p.items;
                if start + n != items.len() {
                    // The item made a list of its own (`[len([1, 2])]`) after the ones so
                    // far: they move past it, to stay in one place.
                    let at = items.len();
                    for k in start..start + n {
                        items.push(items[k]).map_err(|_| ErrorKind::ListsFull)?;
                    }
                    start = at;
                }
                items.push(v).map_err(|_| ErrorKind::ListsFull)?;
                n += 1;
                self.skip_ends();
                if self.peek().0 != Tok::Op(",") {
                    break;
                }
                self.next();
                self.skip_ends();
            }
        }
        self.expect("]")?;
        let id = self.p.lists.iter().position(Option::is_none).ok_or(ErrorKind::ListsFull)?;
        self.p.lists[id] = Some(Span { start, len: n, cap: n });
        Ok(Value::List(id))
    }

    /// A value that can go into a list: anything but a list.
    fn item(&self, v: Value) -> R<Value> {
        match v {
            Value::List(_) => Err(ErrorKind::ListInList),
            v => Ok(v),
        }
    }

    /// The list a value is, and where it is.
    fn span(&self, v: Value) -> R<(usize, Span)> {
        match v {
            Value::List(id) => self.p.lists[id].map(|s| (id, s)).ok_or(ErrorKind::NotAList),
            _ => Err(ErrorKind::NotAList),
        }
    }

    /// Where `list[i]` is in [`Program::items`]; `-1` is the last.
    fn place(&self, list: Value, i: Value) -> R<usize> {
        let (_, s) = self.span(list)?;
        let Num::Int(i) = i.num()? else { return Err(ErrorKind::BadIndex) };
        let i = if i < 0 { i as isize + s.len as isize } else { i as isize };
        if i < 0 || i >= s.len as isize {
            return Err(ErrorKind::BadIndex);
        }
        Ok(s.start + i as usize)
    }

    /// `push(list, v)`.
    fn push_item(&mut self, list: Value, v: Value) -> R<()> {
        let (id, mut s) = self.span(list)?;
        let v = self.item(v)?;
        if s.len < s.cap {
            self.p.items[s.start + s.len] = v;
        } else {
            // No room to spare: the items after it move up by one (at the end, none do).
            let at = s.start + s.cap;
            self.p.items.insert(at, v).map_err(|_| ErrorKind::ListsFull)?;
            for (other, slot) in self.p.lists.iter_mut().enumerate() {
                if let Some(o) = slot
                    && other != id
                    && o.start >= at
                {
                    o.start += 1;
                }
            }
            s.cap += 1;
        }
        s.len += 1;
        self.p.lists[id] = Some(s);
        Ok(())
    }

    /// `del(list, i)`: the items after it move down.
    fn del_item(&mut self, list: Value, i: Value) -> R<Value> {
        let at = self.place(list, i)?;
        let (id, mut s) = self.span(list)?;
        let v = self.p.items[at];
        self.p.items.copy_within(at + 1..s.start + s.len, at);
        s.len -= 1;
        self.p.lists[id] = Some(s);
        Ok(v)
    }

    /// `pop(list)`.
    fn pop_item(&mut self, list: Value) -> R<Value> {
        let (id, mut s) = self.span(list)?;
        if s.len == 0 {
            return Err(ErrorKind::EmptyList);
        }
        s.len -= 1;
        self.p.lists[id] = Some(s);
        Ok(self.p.items[s.start + s.len])
    }

    /// The calls about lists, which the language answers itself unless a `fn` has the
    /// name. `push`, `pop` and `del` change a list, so each is kept as a reply like the shell's
    /// calls: when the statement runs again, it is not done again.
    fn list_call(&mut self, name: &str, args: &[Value]) -> Option<R<Value>> {
        Some(match (name, args) {
            ("len", [v]) => match (self.span(*v), self.text(*v)) {
                (Ok((_, s)), _) => Ok(Value::Int(s.len as i32)),
                (_, Some(t)) => Ok(Value::Int(t.chars().count() as i32)),
                _ => Err(ErrorKind::NotAList),
            },
            ("push", [list, v]) => self.changing(|i| i.push_item(*list, *v).map(|()| Value::Int(0))),
            ("pop", [list]) => self.changing(|i| i.pop_item(*list)),
            ("del", [list, at]) => self.changing(|i| i.del_item(*list, *at)),
            ("len" | "push" | "pop" | "del", _) => Err(ErrorKind::WrongArgumentCount),
            _ => return None,
        })
    }

    /// A call that changes something, done once however often its statement runs.
    fn changing(&mut self, f: impl FnOnce(&mut Self) -> R<Value>) -> R<Value> {
        if let Some(v) = self.reply_slot()? {
            return Ok(v);
        }
        let v = f(self)?;
        let _ = self.p.replies.push(v); // room: `reply_slot` checked
        Ok(v)
    }

    /// Whether two values are equal: numbers by value, strings by text, lists item by item.
    fn same(&self, l: Value, r: Value) -> bool {
        match (l, r) {
            (Value::List(_), Value::List(_)) => {
                let (Ok((_, a)), Ok((_, b))) = (self.span(l), self.span(r)) else { return false };
                let items = &self.p.items;
                a.len == b.len && (0..a.len).all(|k| self.same(items[a.start + k], items[b.start + k]))
            }
            (Value::List(_), _) | (_, Value::List(_)) => false,
            _ if l.is_str() || r.is_str() => matches!((self.text(l), self.text(r)), (Some(a), Some(b)) if a == b),
            _ => match (l.num(), r.num()) {
                (Ok(Num::Int(a)), Ok(Num::Int(b))) => a == b,
                _ => l.float().ok() == r.float().ok(),
            },
        }
    }

    /// Writes a value as `print` shows it, cut where `out` is full. A string in a list is in
    /// quotes: `[1, "a"]`.
    fn show<const N: usize>(&self, out: &mut String<N>, v: Value, quoted: bool) {
        match v {
            Value::Int(n) => {
                let _ = write!(out, "{n}");
            }
            Value::Float(x) => write_float(out, x),
            Value::List(_) => {
                let Ok((_, s)) = self.span(v) else { return };
                push_cut(out, "[");
                for k in 0..s.len {
                    if k > 0 {
                        push_cut(out, ", ");
                    }
                    self.show(out, self.p.items[s.start + k], true);
                }
                push_cut(out, "]");
            }
            Value::Str(..) | Value::Joined(..) => {
                let q = if quoted { "\"" } else { "" };
                push_cut(out, q);
                push_cut(out, self.text(v).unwrap_or(""));
                push_cut(out, q);
            }
        }
    }

    /// A string's text; `None` for a number.
    fn text(&self, v: Value) -> Option<&str> {
        text(self.src, &self.p.strings, v)
    }

    /// `l + r` with a string on either side: the two joined, a number written as `print`
    /// writes it (`"temp: " + 23.4` is `"temp: 23.4"`).
    fn join(&mut self, l: Value, r: Value) -> R<Value> {
        // A string at the end of the room grows where it is: `s = s + "x"` copies only "x".
        let start = match l {
            Value::Joined(a, b) if b == self.p.strings.len() => a,
            _ => {
                let start = self.p.strings.len();
                self.push_text(l)?;
                start
            }
        };
        self.push_text(r)?;
        let end = self.p.strings.len();
        Ok(if end == start { Value::Str(0, 0) } else { Value::Joined(start, end) })
    }

    /// Adds a value's text to the end of the strings.
    fn push_text(&mut self, v: Value) -> R<()> {
        let (a, b, joined) = match v {
            Value::Str(a, b) => (a, b, false),
            Value::Joined(a, b) => (a, b, true),
            Value::Int(_) | Value::Float(_) | Value::List(_) => {
                let mut text: String<LINE> = String::new();
                self.show(&mut text, v, false);
                return self.p.strings.extend_from_slice(text.as_bytes()).map_err(|_| ErrorKind::StringsFull);
            }
        };
        if self.p.strings.len() + (b - a) > STRINGS {
            return Err(ErrorKind::StringsFull);
        }
        for i in a..b {
            let c = if joined { self.p.strings[i] } else { self.src.as_bytes()[i] };
            let _ = self.p.strings.push(c); // room: checked above
        }
        Ok(())
    }

    /// Where a slice of the source starts in it.
    fn offset(&self, part: &str) -> usize {
        part.as_ptr() as usize - self.src.as_ptr() as usize
    }

    /// A call (its name was just read, `(` is next): its reply if it has been made in an
    /// earlier run of this statement, otherwise it is made.
    fn call(&mut self, name: &str) -> R<Value> {
        self.expect("(")?;
        let mut args: heapless::Vec<Value, MAX_ARGS> = heapless::Vec::new();
        if self.peek().0 != Tok::Op(")") {
            loop {
                let v = self.expr()?;
                args.push(v).map_err(|_| ErrorKind::TooManyArguments)?;
                if self.peek().0 != Tok::Op(",") {
                    break;
                }
                self.next();
            }
        }
        self.expect(")")?;
        let user = self.p.fns.iter().position(|f| &self.src[f.name.0..f.name.1] == name);
        if user.is_none()
            && let Some(v) = builtin(name, &args).or_else(|| self.list_call(name, &args))
        {
            return v;
        }
        if let Some(v) = self.reply_slot()? {
            return Ok(v);
        }
        if let Some(f) = user {
            return self.enter(f, &args);
        }
        let args = args
            .iter()
            .map(|&v| match v {
                Value::Int(n) => Arg::Int(n),
                Value::Float(x) => Arg::Float(x),
                v => {
                    let mut text = String::new();
                    self.show(&mut text, v, false);
                    Arg::Str(text)
                }
            })
            .collect();
        self.p.call = Call { name: cut(name), args };
        Err(ErrorKind::Pending)
    }

    /// Counts a call: its reply, if an earlier run of the statement got one.
    fn reply_slot(&mut self) -> R<Option<Value>> {
        let n = self.p.reply_base + self.p.calls;
        self.p.calls += 1;
        if let Some(&v) = self.p.replies.get(n) {
            return Ok(Some(v));
        }
        if self.p.calls > MAX_CALLS || n >= MAX_REPLIES {
            return Err(ErrorKind::TooManyCalls);
        }
        Ok(None)
    }

    /// Calls the `fn` `f`: its parameters become its first variables, and its body the next
    /// steps. Ends the step (with [`ErrorKind::Entered`]).
    fn enter(&mut self, f: usize, args: &[Value]) -> R<Value> {
        let def = self.p.fns[f];
        let caller = Caller {
            statement: self.p.statement,
            vars_base: self.p.vars_base,
            reply_base: self.p.reply_base,
            globals: self.p.globals,
        };
        if self.p.depth == 0 {
            self.p.globals = self.p.vars.len();
        }
        self.p.vars_base = self.p.vars.len();
        self.p.reply_base = self.p.replies.len();
        self.p.depth += 1;
        self.p.frames.push(Frame::Call(caller)).map_err(|_| ErrorKind::TooDeep)?;
        self.p.pos = def.params;
        let mut args = args.iter();
        if self.peek().0 == Tok::Op(")") {
            self.next();
        } else {
            loop {
                let Tok::Ident(param) = self.next() else { return Err(ErrorKind::Syntax) };
                let Some(&v) = args.next() else { return Err(ErrorKind::WrongArgumentCount) };
                self.new_var(param, v)?;
                if self.next() == Tok::Op(")") {
                    break;
                }
            }
        }
        if args.next().is_some() {
            return Err(ErrorKind::WrongArgumentCount);
        }
        self.p.pos = def.body;
        Err(ErrorKind::Entered)
    }

    /// Returns from the `fn` that `caller` called: its variables and replies go, and the
    /// statement that called it runs again, with `value` as the call's reply.
    fn leave(&mut self, caller: Caller, value: Value) {
        self.p.vars.truncate(self.p.vars_base);
        self.p.replies.truncate(self.p.reply_base);
        self.p.vars_base = caller.vars_base;
        self.p.reply_base = caller.reply_base;
        self.p.globals = caller.globals;
        self.p.depth -= 1;
        let _ = self.p.replies.push(value); // room: the call counted in `reply_slot`
        self.p.pos = caller.statement;
        self.p.again = true;
    }

    /// Finds the `fn`s, so they can be called from anywhere, before their definitions too.
    fn scan(&mut self) -> R<()> {
        let mut depth = 0;
        loop {
            match self.next() {
                Tok::Eof => break,
                Tok::Op("{") => depth += 1,
                Tok::Op("}") => depth -= 1,
                Tok::Ident("fn") if depth == 0 => {
                    let Tok::Ident(name) = self.next() else { return Err(ErrorKind::Syntax) };
                    self.expect("(")?;
                    let params = self.p.pos;
                    loop {
                        match self.next() {
                            Tok::Op(")") => break,
                            Tok::Ident(_) | Tok::Op(",") => {}
                            _ => return Err(ErrorKind::Syntax),
                        }
                    }
                    self.expect("{")?;
                    depth += 1;
                    let start = self.offset(name);
                    let def = FnDef { name: (start, start + name.len()), params, body: self.p.pos };
                    if self.p.fns.iter().any(|f| &self.src[f.name.0..f.name.1] == name) {
                        return Err(ErrorKind::SameFunctionTwice);
                    }
                    self.p.fns.push(def).map_err(|_| ErrorKind::TooManyFunctions)?;
                }
                _ => {}
            }
        }
        self.p.pos = 0;
        Ok(())
    }

    // --- statements

    /// The index of a variable: the running `fn`'s own, or else the top level's.
    fn var(&self, name: &str) -> Option<usize> {
        let find = |r: core::ops::Range<usize>| r.into_iter().find(|&i| self.var_is(i, name));
        find(self.p.vars_base..self.p.vars.len()).or_else(|| find(0..self.p.globals))
    }

    fn var_is(&self, i: usize, name: &str) -> bool {
        let (s, e, _) = self.p.vars[i];
        &self.src[s..e] == name
    }

    /// `let`: sets the running `fn`'s own variable (the top level's, outside any), making it
    /// if it is not there yet.
    fn let_var(&mut self, name: &str, v: Value) -> R<()> {
        match (self.p.vars_base..self.p.vars.len()).find(|&i| self.var_is(i, name)) {
            Some(i) => {
                self.p.vars[i].2 = v;
                Ok(())
            }
            None => self.new_var(name, v),
        }
    }

    fn new_var(&mut self, name: &str, v: Value) -> R<()> {
        let start = self.offset(name);
        self.p.vars.push((start, start + name.len(), v)).map_err(|_| ErrorKind::TooManyVariables)
    }

    /// At the end of a `for`'s body (just past its `}`): round again with the next item, or
    /// on past the loop. The list is looked at afresh, so a `push` in the body is gone round
    /// too.
    fn for_next(&mut self, f: ForLoop) -> R<()> {
        let at = f.at + 1;
        match self.p.lists[f.list] {
            Some(s) if at < s.len => {
                self.p.vars[f.var].2 = self.p.items[s.start + at];
                let _ = self.p.frames.push(Frame::For(ForLoop { at, ..f })); // room: it was just popped
                self.p.pos = f.body;
                Ok(())
            }
            _ => self.end_statement(),
        }
    }

    /// Skips a `{ ... }` block (the `{` is next).
    fn skip_block(&mut self) -> R<()> {
        self.expect("{")?;
        let mut depth = 1;
        while depth > 0 {
            match self.next() {
                Tok::Op("{") => depth += 1,
                Tok::Op("}") => depth -= 1,
                Tok::Eof => return Err(ErrorKind::Syntax),
                _ => {}
            }
        }
        Ok(())
    }

    /// Enters a `{ ... }` block (the `{` is next); its statements are the next steps.
    fn open(&mut self, frame: Frame) -> R<()> {
        self.expect("{")?;
        self.p.frames.push(frame).map_err(|_| ErrorKind::TooDeep)
    }

    /// A statement ends at a newline, `;`, `}` or the end.
    fn end_statement(&mut self) -> R<()> {
        match self.peek().0 {
            Tok::End => {
                self.next();
                Ok(())
            }
            Tok::Op("}") | Tok::Eof => Ok(()),
            _ => Err(ErrorKind::Syntax),
        }
    }

    /// After a branch that was taken: skips the `else if ...` / `else` that follow. Their
    /// conditions are not worked out.
    fn skip_else_chain(&mut self) -> R<()> {
        while self.peek().0 == Tok::Ident("else") {
            self.next();
            while self.peek().0 != Tok::Op("{") {
                if matches!(self.next(), Tok::End | Tok::Eof) {
                    return Err(ErrorKind::Syntax);
                }
            }
            self.skip_block()?;
        }
        Ok(())
    }

    /// The rest of an `if` (its condition is next): enters the branch that is taken, if any.
    fn if_rest(&mut self) -> R<()> {
        loop {
            if self.expr()?.truth()? {
                return self.open(Frame::Branch);
            }
            self.skip_block()?;
            if self.peek().0 != Tok::Ident("else") {
                return self.end_statement();
            }
            self.next();
            if self.peek().0 != Tok::Ident("if") {
                return self.open(Frame::Branch);
            }
            self.next();
        }
    }

    fn step(&mut self) -> R<Step> {
        self.skip_ends();
        let here = self.p.pos;
        match self.next() {
            Tok::Eof if self.p.frames.is_empty() => return Ok(Step::Done),
            Tok::Eof => return Err(ErrorKind::Syntax), // a `{` that is never closed
            Tok::Op("}") => match self.p.frames.pop() {
                None => return Err(ErrorKind::Syntax),
                Some(Frame::Branch) => {
                    self.skip_else_chain()?;
                    self.end_statement()?;
                }
                Some(Frame::Loop(at)) => self.p.pos = at,
                Some(Frame::For(f)) => self.for_next(f)?,
                Some(Frame::Call(caller)) => self.leave(caller, Value::Int(0)), // the end: returns 0
            },
            Tok::Ident("fn") => {
                if !self.p.frames.is_empty() {
                    return Err(ErrorKind::FnNotAtTop);
                }
                // Found before the first step: here it is only skipped.
                while self.peek().0 != Tok::Op("{") {
                    if self.next() == Tok::Eof {
                        return Err(ErrorKind::Syntax);
                    }
                }
                self.skip_block()?;
                self.end_statement()?;
            }
            Tok::Ident("return") => {
                let v = match self.peek().0 {
                    Tok::End | Tok::Eof | Tok::Op("}") => Value::Int(0),
                    _ => self.expr()?,
                };
                loop {
                    match self.p.frames.pop() {
                        Some(Frame::Call(caller)) => break self.leave(caller, v),
                        Some(_) => {}
                        None => return Err(ErrorKind::ReturnOutside),
                    }
                }
            }
            Tok::Ident(word @ ("break" | "continue")) => {
                self.end_statement()?;
                // The innermost loop, if no `fn` call is in the way.
                let frames = &mut self.p.frames;
                let Some(i) = frames.iter().rposition(|f| !matches!(f, Frame::Branch)) else {
                    return Err(ErrorKind::BreakOutside);
                };
                let frame = frames[i];
                if matches!(frame, Frame::Call(_)) {
                    return Err(ErrorKind::BreakOutside);
                }
                // Out of the branches it is in, and the loop's body: past as many `}`s.
                let mut open = frames.len() - i;
                frames.truncate(i);
                while open > 0 {
                    match self.next() {
                        Tok::Op("{") => open += 1,
                        Tok::Op("}") => open -= 1,
                        Tok::Eof => return Err(ErrorKind::Syntax),
                        _ => {}
                    }
                }
                match frame {
                    // The `while`, so its condition is worked out again.
                    Frame::Loop(at) if word == "continue" => self.p.pos = at,
                    Frame::For(f) if word == "continue" => self.for_next(f)?,
                    _ => self.end_statement()?,
                }
            }
            Tok::Ident("let") => {
                let Tok::Ident(name) = self.next() else { return Err(ErrorKind::Syntax) };
                self.expect("=")?;
                let v = self.expr()?;
                self.let_var(name, v)?;
                self.end_statement()?;
            }
            Tok::Ident("print") => {
                let mut out: String<LINE> = String::new();
                let mut first = true;
                loop {
                    if !first {
                        let _ = out.push(' ');
                    }
                    first = false;
                    if !matches!(self.peek().0, Tok::End | Tok::Eof | Tok::Op("}")) {
                        let v = self.expr()?;
                        self.show(&mut out, v, false);
                    }
                    if self.peek().0 != Tok::Op(",") {
                        break;
                    }
                    self.next();
                }
                self.end_statement()?;
                self.p.out = out;
                return Ok(Step::Printed);
            }
            Tok::Ident("if") => self.if_rest()?,
            Tok::Ident("for") => {
                let Tok::Ident(name) = self.next() else { return Err(ErrorKind::Syntax) };
                if self.next() != Tok::Ident("in") {
                    return Err(ErrorKind::Syntax);
                }
                let list = self.expr()?;
                let (id, s) = self.span(list)?;
                if s.len == 0 {
                    self.skip_block()?;
                    self.end_statement()?;
                } else {
                    self.let_var(name, self.p.items[s.start])?;
                    let var = self.var(name).ok_or(ErrorKind::UnknownVariable)?;
                    self.expect("{")?;
                    let f = ForLoop { body: self.p.pos, var, list: id, at: 0 };
                    self.p.frames.push(Frame::For(f)).map_err(|_| ErrorKind::TooDeep)?;
                }
            }
            Tok::Ident("while") => {
                if self.expr()?.truth()? {
                    self.open(Frame::Loop(here))?;
                } else {
                    self.skip_block()?;
                    self.end_statement()?;
                }
            }
            Tok::Ident(name) if self.peek().0 == Tok::Op("(") => {
                self.call(name)?;
                self.end_statement()?;
            }
            Tok::Ident(name) if self.peek().0 == Tok::Op("[") => {
                // `t[i] = v`
                let list = self.var(name).map(|i| self.p.vars[i].2).ok_or(ErrorKind::UnknownVariable)?;
                self.next();
                let i = self.expr()?;
                self.expect("]")?;
                self.expect("=")?;
                let v = self.expr()?;
                let at = self.place(list, i)?;
                self.p.items[at] = self.item(v)?;
                self.end_statement()?;
            }
            Tok::Ident(name) => {
                self.expect("=")?;
                let v = self.expr()?;
                let i = self.var(name).ok_or(ErrorKind::UnknownVariable)?;
                self.p.vars[i].2 = v;
                self.end_statement()?;
            }
            _ => return Err(ErrorKind::Syntax),
        }
        Ok(Step::Ran)
    }
}

/// A string's text, in the source or among the joined strings; `None` for a number.
fn text<'s>(src: &'s str, strings: &'s [u8], v: Value) -> Option<&'s str> {
    match v {
        Value::Str(a, b) => Some(&src[a..b]),
        // Only ever whole `str`s are put there, so this never fails.
        Value::Joined(a, b) => core::str::from_utf8(&strings[a..b]).ok(),
        _ => None,
    }
}

/// `+ - * / %` on two numbers: whole numbers give a whole number (`7 / 2` is 3), a float
/// on either side a float (`7.0 / 2` is 3.5).
fn arith(op: &str, l: Value, r: Value) -> R<Value> {
    Ok(match (l.num()?, r.num()?) {
        (Num::Int(l), Num::Int(r)) => Value::Int(match op {
            "+" => l.wrapping_add(r),
            "-" => l.wrapping_sub(r),
            "*" => l.wrapping_mul(r),
            _ if r == 0 => return Err(ErrorKind::DivideByZero),
            "/" => l.wrapping_div(r),
            _ => l.wrapping_rem(r),
        }),
        _ => {
            let (l, r) = (l.float()?, r.float()?);
            Value::Float(match op {
                "+" => l + r,
                "-" => l - r,
                "*" => l * r,
                _ if r == 0.0 => return Err(ErrorKind::DivideByZero),
                "/" => l / r,
                _ => l % r,
            })
        }
    })
}

/// The calls the language answers itself, unless a `fn` has the name: `int(x)` cuts a
/// float toward zero, `round(x)` rounds it (halves away from zero), `round(x, digits)` to
/// that many decimals, as a float (`round(50.387, 1)` is 50.4), `float(x)` makes a whole
/// number a float. `None` for any other name.
fn builtin(name: &str, args: &[Value]) -> Option<R<Value>> {
    if let ("round", [x, digits]) = (name, args) {
        return Some(round_to(*x, *digits));
    }
    let f: fn(Num) -> Value = match name {
        "int" => |n| match n {
            Num::Int(n) => Value::Int(n),
            Num::Float(x) => Value::Int(x as i32),
        },
        "round" => |n| match n {
            Num::Int(n) => Value::Int(n),
            Num::Float(x) => Value::Int(if x < 0.0 { x - 0.5 } else { x + 0.5 } as i32),
        },
        "float" => |n| match n {
            Num::Int(n) => Value::Float(n as f32),
            Num::Float(x) => Value::Float(x),
        },
        _ => return None,
    };
    Some(match args {
        [v] => v.num().map(f),
        _ => Err(ErrorKind::WrongArgumentCount),
    })
}

/// `round(x, digits)`.
fn round_to(x: Value, digits: Value) -> R<Value> {
    let Num::Int(digits @ 0..=6) = digits.num()? else { return Err(ErrorKind::BadDigits) };
    let scale = 10i32.pow(digits as u32) as f32;
    let y = x.float()? * scale;
    // From 2^23 on, an f32 has no decimals left to round away.
    let rounded =
        if y.abs() >= 8_388_608.0 || y.is_nan() { y } else { (if y < 0.0 { y - 0.5 } else { y + 0.5 }) as i32 as f32 };
    Ok(Value::Float(rounded / scale))
}

/// A float as `print` shows it: as short as it can be and still read back the same, and
/// with a `.0` if it is whole, so it never looks like an int (`3.5`, `0.1`, `7.0`).
pub fn write_float<const N: usize>(out: &mut String<N>, x: f32) {
    let start = out.len();
    let _ = write!(out, "{x}");
    if out[start..].bytes().all(|c| c.is_ascii_digit() || c == b'-') {
        let _ = out.push_str(".0");
    }
}

/// The longest start of `s` that fits in `n` bytes, on a character boundary.
fn floor_char(s: &str, n: usize) -> usize {
    (0..=s.len().min(n)).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0)
}

/// Adds as much of `s` as fits.
fn push_cut<const N: usize>(out: &mut String<N>, s: &str) {
    let room = N - out.len();
    let _ = out.push_str(&s[..floor_char(s, room)]);
}

fn cut<const N: usize>(s: &str) -> String<N> {
    let mut out = String::new();
    let _ = out.push_str(&s[..floor_char(s, N)]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    extern crate std;
    use std::string::String as Out;
    use std::vec::Vec;

    /// Runs a program to the end (or 10000 steps): what it printed, and how it ended. Calls
    /// are answered by `host`, which also writes them to the output.
    fn run_with<T: Into<Num>>(src: &str, mut host: impl FnMut(&Call) -> T) -> (Out, Result<(), Error>) {
        let mut p = Program::new();
        let mut out = Out::new();
        for _ in 0..10_000 {
            match p.step(src) {
                Ok(Step::Ran) => {}
                Ok(Step::Printed) => {
                    out += p.output();
                    out.push('\n');
                }
                Ok(Step::Call) => {
                    let v = host(p.call());
                    p.reply(v);
                }
                Ok(Step::Done) => return (out, Ok(())),
                Err(e) => return (out, Err(e)),
            }
        }
        panic!("still running: {src}");
    }

    fn run(src: &str) -> (Out, Result<(), Error>) {
        run_with(src, |c| -> i32 { panic!("unexpected call {c:?}") })
    }

    fn out(src: &str) -> Out {
        let (out, result) = run(src);
        assert_eq!(result, Ok(()), "{src}");
        out
    }

    #[test]
    fn arithmetic_and_precedence() {
        assert_eq!(out("print 1 + 2 * 3, (1 + 2) * 3, 7 / 2, 7 % 3, -2 * -3"), "7 9 3 1 6\n");
        assert_eq!(out("print 1 < 2 and 2 < 3, 1 == 2 or not 0, 3 >= 3"), "1 1 1\n");
    }

    #[test]
    fn variables_loops_and_branches() {
        let src = "let n = 1\nwhile n <= 4 {\n  if n % 2 == 0 { print n, \"even\" } else { print n, \"odd\" }\n  n = n + 1\n}\n";
        assert_eq!(out(src), "1 odd\n2 even\n3 odd\n4 even\n");
        assert_eq!(out("let x = 5; if x > 9 { print 1 } else if x > 3 { print 2 } else { print 3 }"), "2\n");
        assert_eq!(out("let x = 10; if x > 9 { print 1 } else if x > 3 { print 2 } else { print 3 }"), "1\n");
        assert_eq!(
            out("# a comment\nlet s = 0; let i = 1\nwhile i <= 100 { s = s + i; i = i + 1 }\nprint \"sum\", s"),
            "sum 5050\n"
        );
    }

    #[test]
    fn errors_say_where() {
        assert_eq!(run("let a = 1\nprint b").1, Err(Error { kind: ErrorKind::UnknownVariable, line: 2 }));
        assert_eq!(run("print 1 / 0").1.unwrap_err().kind, ErrorKind::DivideByZero);
        assert_eq!(run("let = 3").1.unwrap_err().kind, ErrorKind::Syntax);
        assert_eq!(run("if 1 { print 1").1.unwrap_err().kind, ErrorKind::Syntax);
        assert_eq!(run("print 1 }").1.unwrap_err().kind, ErrorKind::Syntax);
        assert_eq!(run("x = 1").1.unwrap_err().kind, ErrorKind::UnknownVariable);
        assert_eq!(run("f(1, 2, 3, 4, 5)").1.unwrap_err().kind, ErrorKind::TooManyArguments);
        assert_eq!(run("f(1").1.unwrap_err().kind, ErrorKind::Syntax);
    }

    #[test]
    fn prints_as_it_goes_and_never_has_to_end() {
        let src = "let i = 0\nwhile 1 {\n  i = i + 1\n  if i % 1000 == 0 { print \"at\", i }\n}";
        let mut p = Program::new();
        let mut lines = 0;
        for _ in 0..100_000 {
            if p.step(src) == Ok(Step::Printed) {
                lines += 1;
                if lines == 3 {
                    assert_eq!(p.output(), "at 3000");
                    return;
                }
            }
        }
        panic!("printed {lines} lines");
    }

    #[test]
    fn nesting_and_skipped_branches() {
        let src = "let i = 0\nwhile i < 3 {\n  let j = 0\n  while j < i { j = j + 1 }\n  if i == 0 { print \"zero\" } else if 1 / 0 { print \"never\" } else { print i, j }\n  i = i + 1\n}\nprint \"end\"";
        // Skipped while the branch before it is taken, worked out (and failing) once not.
        let (o, r) = run(src);
        assert_eq!(r.unwrap_err().kind, ErrorKind::DivideByZero, "{o}");
        assert_eq!(o, "zero\n");
        assert_eq!(out(&src.replace("1 / 0", "0")), "zero\n1 1\n2 2\nend\n");
        let deep = "if 1 { ".repeat(70) + &"} ".repeat(70);
        assert_eq!(run(&deep).1.unwrap_err().kind, ErrorKind::TooDeep);
        assert_eq!(out(&("if 1 { ".repeat(60) + "print 7 " + &"} ".repeat(60))), "7\n");
    }

    #[test]
    fn long_lines_are_cut() {
        let long = "x".repeat(300);
        assert_eq!(out(&std::format!("print \"{long}\"")).len(), LINE + 1);
    }

    #[test]
    fn each_call_happens_once_in_order() {
        let mut log = Vec::new();
        let mut n = 0;
        let src =
            "let x = f(1) + f(2) * 10\nprint x\ng(\"PA5\", f(x), 7)\nlet i = 0\nwhile f(i) < 2 { i = i + 1 }\nprint i";
        let (o, r) = run_with(src, |c| {
            log.push(c.clone());
            n += 1;
            match c.args.first() {
                Some(Arg::Int(v)) if c.name == "f" => *v,
                _ => -1,
            }
        });
        assert_eq!(r, Ok(()));
        assert_eq!(o, "21\n2\n");
        let names: Vec<_> = log.iter().map(|c| c.name.as_str()).collect();
        // f(1), f(2); f(21), g; then the loop checks f(0), f(1), f(2).
        assert_eq!(names, ["f", "f", "f", "g", "f", "f", "f"]);
        assert_eq!(log[3].args.as_slice(), [Arg::Str(cut("PA5")), Arg::Int(21), Arg::Int(7)].as_slice());
        assert_eq!(n, 7);
    }

    #[test]
    fn calls_in_conditions_and_branches() {
        // The condition is asked once per pass; the call in the branch only when it is taken.
        let mut left = 3;
        let src = "while ready() { if left() == 1 { print \"last\" } else { print \"more\" } }";
        let (o, r) = run_with(src, |c| match c.name.as_str() {
            "ready" => (left > 0) as i32,
            _ => {
                left -= 1;
                left + 1
            }
        });
        assert_eq!(r, Ok(()));
        assert_eq!(o, "more\nmore\nlast\n");
        assert_eq!(
            run_with("let a = f() + f() + f() + f() + f() + f() + f() + f() + f()", |_| 1).1.unwrap_err().kind,
            ErrorKind::TooManyCalls
        );
    }

    #[test]
    fn functions() {
        // Called before its definition; recursion; a call as a statement; implicit return 0.
        let src = "print fact(5), fib(10), sq(3) + sq(4)\nfn fact(n) {\n  if n <= 1 { return 1 }\n  return n * fact(n - 1)\n}\nfn fib(n) { if n < 2 { return n } else { return fib(n - 1) + fib(n - 2) } }\nfn sq(x) { return x * x }\nfn hi() { print \"hi\" }\nhi()\nprint hi()";
        assert_eq!(out(src), "120 55 25\nhi\nhi\n0\n");
        // A loop inside a fn, left by return.
        assert_eq!(
            out(
                "fn first_over(n) {\n  let i = 0\n  while 1 { if i * i > n { return i }; i = i + 1 }\n}\nprint first_over(50)"
            ),
            "8\n"
        );
    }

    #[test]
    fn function_variables() {
        // Parameters and lets are the fn's own; the top level's can be read and changed.
        let src = "let count = 0\nlet x = 100\nfn f(x) {\n  let y = x * 2\n  count = count + 1\n  return y\n}\nprint f(1), f(2), x, count\nfn g() { let x = 5; return x }\nprint g(), x";
        assert_eq!(out(src), "2 4 100 2\n5 100\n");
        // One fn does not see another's variables.
        assert_eq!(
            run("fn a() { let secret = 1; return b() }\nfn b() { return secret }\nprint a()").1.unwrap_err().kind,
            ErrorKind::UnknownVariable
        );
        // A variable made inside a fn is gone after it.
        assert_eq!(run("fn a() { let t = 1 }\na()\nprint t").1.unwrap_err().kind, ErrorKind::UnknownVariable);
    }

    #[test]
    fn functions_and_calls_to_the_shell() {
        // A fn that calls the shell, and a shell call that is given a fn's result.
        let mut log = Vec::new();
        let src = "fn blink(pin) {\n  gpio(pin, 1)\n  sleep(10)\n  return pin + 1\n}\nsleep(blink(3) * 2)";
        let (_, r) = run_with(src, |c| {
            log.push(std::format!("{}{:?}", c.name, c.args.as_slice()));
            0
        });
        assert_eq!(r, Ok(()));
        assert_eq!(log, ["gpio[Int(3), Int(1)]", "sleep[Int(10)]", "sleep[Int(8)]"]);
    }

    #[test]
    fn function_errors() {
        let kind = |src: &str| run(src).1.unwrap_err().kind;
        assert_eq!(kind("fn f(a) { return a }\nprint f(1, 2)"), ErrorKind::WrongArgumentCount);
        assert_eq!(kind("fn f(a, b) { return a }\nprint f(1)"), ErrorKind::WrongArgumentCount);
        assert_eq!(kind("fn f(a) { return a * 2 }\nprint f(\"x\")"), ErrorKind::NotANumber);
        assert_eq!(kind("if \"x\" { }"), ErrorKind::NotANumber);
        assert_eq!(kind("print \"x\" < \"y\""), ErrorKind::NotANumber);
        assert_eq!(kind("return 1"), ErrorKind::ReturnOutside);
        assert_eq!(kind("if 1 { fn f() { } }"), ErrorKind::FnNotAtTop);
        assert_eq!(kind("fn f() { }\nfn f() { }"), ErrorKind::SameFunctionTwice);
        assert_eq!(kind("fn f(n) { return f(n + 1) }\nf(0)"), ErrorKind::TooDeep);
        assert_eq!(run("let a = 1\nfn f( { }").1, Err(Error { kind: ErrorKind::Syntax, line: 2 }));
    }

    #[test]
    fn reset_starts_over() {
        let mut p = Program::new();
        let a = "fn f(x) { return x }\nlet v = 1\nprint f(2)";
        while p.step(a) != Ok(Step::Done) {}
        p.reset();
        // Nothing of the first program is left: not its fn, not its variable.
        assert_eq!(p.step("print v").unwrap_err().kind, ErrorKind::UnknownVariable);
        p.reset();
        assert_eq!(p.step("print f(1)"), Ok(Step::Call));
        assert_eq!(p.call().name.as_str(), "f");
    }

    #[test]
    fn strings_as_values() {
        let src = "let led = \"D2\"\nfn name(pin) { return pin }\nprint name(led), led == \"D2\", led != \"D2\", led == 2, \"a\" == \"a\"\nlet who = \"world\"\nprint \"hello\", who";
        assert_eq!(out(src), "D2 1 0 0 1\nhello world\n");
        // Passed on to the shell as strings.
        let mut seen = Vec::new();
        let (_, r) = run_with("fn on(pin) { gpio(pin, 1) }\nlet led = \"D2\"\non(led)", |c| {
            seen.push(c.args.clone());
            0
        });
        assert_eq!(r, Ok(()));
        assert_eq!(seen[0].as_slice(), [Arg::Str(cut("D2")), Arg::Int(1)].as_slice());
    }

    #[test]
    fn floats() {
        // Whole numbers stay whole; a dot makes a float, and a float on either side of an
        // operator makes the result one.
        assert_eq!(out("print 7 / 2, 7.0 / 2, 7 / 2.0, 1.5 + 1, 2 * 0.25, 7.5 % 2"), "3 3.5 3.5 2.5 0.5 1.5\n");
        // A whole float prints with `.0`, so it never looks like an int.
        assert_eq!(out("print 7.0, 0.1, -2.5, 3.0 * 2, -(1.25), 100000.0"), "7.0 0.1 -2.5 6.0 -1.25 100000.0\n");
        // Comparisons work across both kinds; 0.0 is false.
        assert_eq!(out("print 1 == 1.0, 2 < 2.5, 3.5 >= 4, 0.1 + 0.2 > 0.3 or 1"), "1 1 0 1\n");
        assert_eq!(out("if 0.0 { print 1 } else if 0.5 { print 2 }"), "2\n");
        // Floats in variables and functions.
        let src = "fn area(r) { return 3.14159 * r * r }\nlet a = area(2)\nprint a > 12.56 and a < 12.57, int(a)";
        assert_eq!(out(src), "1 12\n");
        assert_eq!(run("print 1.0 / 0").1.unwrap_err().kind, ErrorKind::DivideByZero);
        assert_eq!(run("print 2.5 - \"x\"").1.unwrap_err().kind, ErrorKind::NotANumber);
        // `7.` is not a float: the dot needs a digit after it.
        assert_eq!(run("print 7.").1.unwrap_err().kind, ErrorKind::Syntax);
    }

    #[test]
    fn conversions() {
        assert_eq!(out("print int(3.9), int(-3.9), int(5), round(2.5), round(-2.5), round(2.4)"), "3 -3 5 3 -3 2\n");
        assert_eq!(out("print float(7), float(7) / 2, float(1.5)"), "7.0 3.5 1.5\n");
        assert_eq!(run("print int(1, 2)").1.unwrap_err().kind, ErrorKind::WrongArgumentCount);
        // To so many decimals, as a float.
        let src = "print round(50.387695, 1), round(1001.8378, 2), round(-2.25, 1), round(7, 2), round(2.5, 0), round(3.14159, 4)";
        assert_eq!(out(src), "50.4 1001.84 -2.3 7.0 3.0 3.1416\n");
        assert_eq!(out("print round(\"x\" + 1 == \"x1\", 1)"), "1.0\n");
        assert_eq!(run("print round(1.5, 7)").1.unwrap_err().kind, ErrorKind::BadDigits);
        assert_eq!(run("print round(1.5, -1)").1.unwrap_err().kind, ErrorKind::BadDigits);
        assert_eq!(run("print round(1.5, 1.0)").1.unwrap_err().kind, ErrorKind::BadDigits);
        assert_eq!(run("print round(1.5, 1, 2)").1.unwrap_err().kind, ErrorKind::WrongArgumentCount);
        assert_eq!(run("print round(\"a\")").1.unwrap_err().kind, ErrorKind::NotANumber);
        // A `fn` of the same name comes first.
        assert_eq!(out("fn round(x) { return 42 }\nprint round(1.5)"), "42\n");
    }

    #[test]
    fn floats_and_the_shell() {
        // The shell can reply with a float (temp), and is given floats as they are.
        let mut seen = Vec::new();
        let (o, r) = run_with("let t = temp()\nprint t, round(t)\npwm(\"D3\", t * 2)", |c| {
            seen.push(c.clone());
            if c.name == "temp" { Num::Float(23.4) } else { Num::Int(0) }
        });
        assert_eq!(r, Ok(()));
        assert_eq!(o, "23.4 23\n");
        assert_eq!(seen[1].args.as_slice(), [Arg::Str(cut("D3")), Arg::Float(46.8)].as_slice());
    }

    #[test]
    fn joining_strings() {
        // A string on either side of `+` joins; numbers are written as `print` writes them.
        let src = "let t = 23.4\nprint \"temp: \" + t + \" C\", 1 + 2 + \"x\", \"x\" + 1 + 2, \"\" + \"\" == \"\"";
        assert_eq!(out(src), "temp: 23.4 C 3x x12 1\n");
        // Joined strings are kept, compared and passed on like written ones.
        let src =
            "fn greet(who) { return \"hi \" + who }\nlet g = greet(\"ayse\")\nprint g, g == \"hi ayse\", g != \"hi\"";
        assert_eq!(out(src), "hi ayse 1 1\n");
        let mut seen = Vec::new();
        let (_, r) = run_with("let n = 7\noled(\"n=\" + n)", |c| {
            seen.push(c.args.clone());
            0
        });
        assert_eq!(r, Ok(()));
        assert_eq!(seen[0].as_slice(), [Arg::Str(cut("n=7"))].as_slice());
        assert_eq!(run("print \"a\" - 1").1.unwrap_err().kind, ErrorKind::NotANumber);
    }

    #[test]
    fn strings_that_are_no_longer_used_make_room() {
        // Far more than 1024 bytes are joined in all; only the live ones are kept.
        let src = "let keep = \"k\" + 1\nlet i = 0\nwhile i < 500 {\n  let s = \"line \" + i + \": \" + i * i\n  i = i + 1\n}\nprint s, keep";
        assert_eq!(out(src), "line 499: 249001 k1\n");
        // Growing a string at the end of the room copies nothing; past the room, it stops.
        let src = "let s = \"\"\nlet i = 0\nwhile i < 110 { s = s + \"0123456789\"; i = i + 1 }\nprint s == s, i";
        assert_eq!(run(src).1.unwrap_err().kind, ErrorKind::StringsFull);
        let src = "let s = \"\"\nlet i = 0\nwhile i < 50 { s = s + \"0123456789\"; i = i + 1 }\nlet t = s + \"!\"\nprint i, t == s + \"!\"";
        assert_eq!(out(src), "50 1\n");
    }

    #[test]
    fn strings_that_share_a_start_move_together() {
        // `t` grows `s` where it is; then garbage fills the room, and compacting must keep
        // both whole.
        let src = "let s = \"ab\" + 1\nlet t = s + \"cd\"\nlet u = t + \"ef\"\nlet i = 0\nwhile i < 300 { let g = \"garbage \" + i; i = i + 1 }\nprint s, t, u";
        assert_eq!(out(src), "ab1 ab1cd ab1cdef\n");
    }

    #[test]
    fn break_and_continue() {
        // From inside branches, out of the innermost loop only.
        let src = "let i = 0\nwhile 1 {\n  i = i + 1\n  if i % 2 == 0 { continue }\n  if i > 7 {\n    print \"out at\", i\n    break\n  } else { print i }\n}\nprint \"after\"";
        assert_eq!(out(src), "1\n3\n5\n7\nout at 9\nafter\n");
        let src = "let a = 0\nwhile a < 3 {\n  a = a + 1\n  let b = 0\n  while 1 { b = b + 1; if b == a { break } }\n  print a, b\n}";
        assert_eq!(out(src), "1 1\n2 2\n3 3\n");
        // `continue` checks the condition again.
        assert_eq!(out("let i = 0\nwhile i < 3 { i = i + 1; continue; print \"never\" }\nprint i"), "3\n");
        // A loop inside a fn is the fn's own; a fn cannot leave its caller's loop.
        let src = "fn first_over(n) {\n  let i = 0\n  while 1 { i = i + 1; if i * i > n { break } }\n  return i\n}\nprint first_over(50)";
        assert_eq!(out(src), "8\n");
        let kind = |src: &str| run(src).1.unwrap_err().kind;
        assert_eq!(kind("break"), ErrorKind::BreakOutside);
        assert_eq!(kind("if 1 { continue }"), ErrorKind::BreakOutside);
        assert_eq!(kind("fn f() { break }\nwhile 1 { f() }"), ErrorKind::BreakOutside);
        assert_eq!(kind("while 1 { break 2 }"), ErrorKind::Syntax);
    }

    #[test]
    fn a_string_as_a_reply() {
        // `read` gives text: it is kept like a joined string, and makes room for itself.
        let src = "let keep = \"k\" + 1\nlet i = 0\nwhile i < 40 {\n  let s = read(\"f\") + i\n  i = i + 1\n}\nprint s, keep, read(\"f\") == \"0123456789012345678901234567890123456789\"";
        let text = "0123456789012345678901234567890123456789";
        let mut p = Program::new();
        let mut out = Out::new();
        loop {
            match p.step(src).unwrap() {
                Step::Call => assert!(p.reply_str(text)),
                Step::Printed => out += p.output(),
                Step::Ran => {}
                Step::Done => break,
            }
        }
        assert_eq!(out, std::format!("{text}39 k1 1"));
        // Too big even when everything else is cleared away.
        let mut p = Program::new();
        assert_eq!(p.step("let s = read(\"f\")"), Ok(Step::Call));
        assert!(!p.reply_str(&"x".repeat(STRINGS + 1)));
    }

    #[test]
    fn lists() {
        assert_eq!(out("let t = [21.5, 22, \"x\"]\nprint t, len(t), t[0], t[-1]"), "[21.5, 22, \"x\"] 3 21.5 x\n");
        assert_eq!(
            out("let t = []\npush(t, 1); push(t, 2)\nt[0] = 5\nprint t, pop(t), t, len(\"ğün\")"),
            "[5, 2] 2 [5] 3\n"
        );
        // Over several lines, and shared, not copied.
        assert_eq!(out("let t = [\n  1,\n  2\n]\nlet u = t\npush(u, 3)\nprint t"), "[1, 2, 3]\n");
        // Summing with a loop, and joining into text.
        let src = "let t = [3, 4.5, 2]\nlet s = 0\nlet i = 0\nwhile i < len(t) { s = s + t[i]; i = i + 1 }\nprint \"sum \" + s + \" of \" + t";
        assert_eq!(out(src), "sum 9.5 of [3, 4.5, 2]\n");
        assert_eq!(out("print [1, \"a\"] == [1, \"a\"], [1] == [1.0], [1] != [2], [] == 0"), "1 1 1 0\n");
        // A fn can fill a list it is given, and give one back.
        let src = "fn up_to(n) {\n  let t = []\n  let i = 1\n  while i <= n { push(t, i); i = i + 1 }\n  return t\n}\nprint up_to(4)";
        assert_eq!(out(src), "[1, 2, 3, 4]\n");
        // An item that makes a list of its own.
        assert_eq!(out("let a = [1, len([7, 8, 9]), 2]\npush(a, 3)\nprint a"), "[1, 3, 2, 3]\n");
        let kind = |src: &str| run(src).1.unwrap_err().kind;
        assert_eq!(kind("let t = [1]\nprint t[1]"), ErrorKind::BadIndex);
        assert_eq!(kind("let t = [1]\nprint t[-2]"), ErrorKind::BadIndex);
        assert_eq!(kind("let t = [1]\nprint t[0.5]"), ErrorKind::BadIndex);
        assert_eq!(kind("let t = []\npop(t)"), ErrorKind::EmptyList);
        assert_eq!(kind("let t = [[1]]"), ErrorKind::ListInList);
        assert_eq!(kind("let t = [1]\nt[0] = t"), ErrorKind::ListInList);
        assert_eq!(kind("let n = 1\nprint n[0]"), ErrorKind::NotAList);
        assert_eq!(kind("print len(5)"), ErrorKind::NotAList);
        assert_eq!(kind("print [1] + 1"), ErrorKind::NotANumber);
        assert_eq!(kind("push([1])"), ErrorKind::WrongArgumentCount);
    }

    #[test]
    fn push_and_pop_happen_once() {
        // The statement runs again for each call to the shell: the push and pop are not
        // done again.
        let src = "let t = [10, 20]\npush(t, temp())\nprint pop(t) + temp(), t";
        let (out, result) = run_with(src, |_| 1);
        assert_eq!(result, Ok(()));
        assert_eq!(out, "2 [10, 20]\n");
        // A list goes to the shell as its text.
        let mut seen = Vec::new();
        let (_, result) = run_with("append(\"log\", [1, \"a\"])", |c| {
            seen.push(c.args.clone());
            0
        });
        assert_eq!(result, Ok(()));
        assert_eq!(seen[0][1], Arg::Str(String::try_from("[1, \"a\"]").unwrap()));
    }

    #[test]
    fn lists_no_longer_used_make_room() {
        // A new list every time round, far more than fit: the old ones are cleared away,
        // and the kept one, with the joined strings in it, stays whole.
        let src = "let keep = [\"k\" + 1, 2]\nlet i = 0\nwhile i < 500 {\n  let g = [i, i, i, i]\n  push(g, \"x\" + i)\n  i = i + 1\n}\npush(keep, 3)\nprint keep, g";
        assert_eq!(out(src), "[\"k1\", 2, 3] [499, 499, 499, 499, \"x499\"]\n");
        // One list growing while others are made around it.
        let src = "let t = []\nlet i = 0\nwhile i < 200 {\n  push(t, i)\n  let g = [1, 2, 3]\n  i = i + 1\n}\nprint len(t), t[0], t[199]";
        assert_eq!(out(src), "200 0 199\n");
        // Too many items kept at once.
        assert_eq!(
            run(&std::format!("let t = []\nlet i = 0\nwhile i <= {LIST_ITEMS} {{ push(t, i); i = i + 1 }}"))
                .1
                .unwrap_err()
                .kind,
            ErrorKind::ListsFull
        );
    }

    #[test]
    fn the_last_ten_readings() {
        // The example in the README, ending after 13 readings of 1, 2, 3, ...
        let src = "let last = []\nlet n = 0\nwhile n < 13 {\n    if len(last) < 10 { push(last, temp()) } else { last[n % 10] = temp() }   # the oldest goes\n    n = n + 1\n    let sum = 0.0\n    for x in last { sum = sum + x }\n    print \"avg\", round(sum / len(last), 1), \"of\", len(last)\n}\nprint last";
        let mut reading = 0;
        let (out, result) = run_with(src, |_| {
            reading += 1;
            reading
        });
        assert_eq!(result, Ok(()));
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "avg 1.0 of 1");
        assert_eq!(lines[12], "avg 8.5 of 10"); // 4 to 13
        assert_eq!(lines[13], "[11, 12, 13, 4, 5, 6, 7, 8, 9, 10]");
    }

    #[test]
    fn for_loops() {
        assert_eq!(
            out("let s = 0\nfor x in [1, 2, 3] { s = s + x; print x }\nprint \"sum\", s, x"),
            "1\n2\n3\nsum 6 3\n"
        );
        assert_eq!(out("for x in [] { print \"never\" }\nprint \"after\""), "after\n");
        // break and continue, inside branches, and loops inside loops.
        let src = "for x in [1, 2, 3, 4, 5] {\n  if x == 2 { continue }\n  if x == 4 { break }\n  for y in [\"a\", \"b\"] { print x, y }\n}\nprint \"done\"";
        assert_eq!(out(src), "1 a\n1 b\n3 a\n3 b\ndone\n");
        // The list is worked out once, even when it comes from a fn or the shell...
        let src = "fn three() {\n  print \"made\"\n  return [7, 8, 9]\n}\nfor x in three() { print x }";
        assert_eq!(out(src), "made\n7\n8\n9\n");
        // ...and is kept while the loop goes round, though no variable holds it.
        let src = "for x in [1, 2, 3] {\n  let i = 0\n  while i < 40 { let g = [i, i, i, i, i, i, i, i]; i = i + 1 }\n  print x\n}";
        assert_eq!(out(src), "1\n2\n3\n");
        // What the body pushes is gone round too.
        assert_eq!(out("let t = [1]\nfor x in t { if x < 3 { push(t, x + 1) }; print x }"), "1\n2\n3\n");
        // Inside a fn, with return from the middle.
        let src = "fn find(t, v) {\n  let i = 0\n  for x in t {\n    if x == v { return i }\n    i = i + 1\n  }\n  return -1\n}\nprint find([\"a\", \"b\", \"c\"], \"c\"), find([1], 2)";
        assert_eq!(out(src), "2 -1\n");
        let kind = |src: &str| run(src).1.unwrap_err().kind;
        assert_eq!(kind("for x in 5 { }"), ErrorKind::NotAList);
        assert_eq!(kind("for x [1] { }"), ErrorKind::Syntax);
        assert_eq!(kind("for x in [1] {\n  fn f() { }\n}"), ErrorKind::FnNotAtTop);
    }

    #[test]
    fn del() {
        assert_eq!(
            out("let t = [1, 2, 3, 4]\nprint del(t, 1), t, del(t, -1), t, del(t, 0), t"),
            "2 [1, 3, 4] 4 [1, 3] 1 [3]\n"
        );
        // Done once, though the statement runs again for the call after it.
        let (out, result) = run_with("let t = [5, 6, 7]\nprint del(t, 0) + temp(), t", |_| 10);
        assert_eq!(result, Ok(()));
        assert_eq!(out, "15 [6, 7]\n");
        // The room it leaves is used again.
        assert_eq!(super::tests::out("let t = [1, 2, 3]\ndel(t, 0)\npush(t, 9)\nprint t"), "[2, 3, 9]\n");
        let kind = |src: &str| run(src).1.unwrap_err().kind;
        assert_eq!(kind("let t = [1]\ndel(t, 1)"), ErrorKind::BadIndex);
        assert_eq!(kind("let t = []\ndel(t, 0)"), ErrorKind::BadIndex);
        assert_eq!(kind("del([1])"), ErrorKind::WrongArgumentCount);
    }
}
