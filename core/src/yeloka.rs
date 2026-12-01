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
//! So far: integers, variables, `+ - * / %`, comparisons, `and` / `or` / `not`, `print`,
//! `if` / `else`, `while` and calls like `sleep(500)` or `temp()`, which the shell answers.
//!
//! It runs straight from the source text (no syntax tree, so no heap), one statement per
//! [`Program::step`], so the shell prints each line as it comes and a key stops a program
//! that does not end. The blocks it is inside are a small stack: at the `}` of a loop it
//! goes back to the `while`, a block that is not taken is skipped by matching braces.
//!
//! The program keeps no reference to its source, which the caller passes to every step:
//! between steps the caller is free to use the buffer the source lives in, and itself.
//!
//! A call stops the step: [`Step::Call`] hands it to the caller, which does it (it may take
//! time, like `sleep`) and gives the result to [`Program::reply`]. The statement then runs
//! again from its start, and the calls it has already made answer from their replies, in
//! order, so each one happens exactly once. That is safe because only whole statements
//! change anything: a `let` stores its value after working it out, a block is entered after
//! its condition.

use core::fmt::Write as _;

use heapless::String;

const MAX_VARS: usize = 32;
/// Blocks inside blocks.
const MAX_DEPTH: usize = 32;
/// Calls in one statement.
const MAX_CALLS: usize = 8;
/// Arguments to one call.
pub const MAX_ARGS: usize = 4;
/// The longest line one `print` makes, and the longest string argument; the rest is cut off.
pub const LINE: usize = 128;
/// Function names are cut to this (the shell's are all shorter).
const NAME: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Syntax,
    UnknownVariable,
    DivideByZero,
    TooManyVariables,
    TooDeep,
    TooManyArguments,
    TooManyCalls,
    /// Not an error: a call is waiting for its reply. Never leaves [`Program::step`].
    Pending,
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
            ErrorKind::TooManyVariables => "too many variables (32 at most)",
            ErrorKind::TooDeep => "blocks nested too deep (32 at most)",
            ErrorKind::TooManyArguments => "too many arguments (4 at most)",
            ErrorKind::TooManyCalls => "too many calls in one statement (8 at most)",
            ErrorKind::Pending => "a call is waiting",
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
    Str(String<LINE>),
}

/// A block the program is inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Frame {
    /// A branch of an `if`: when it ends, any `else` after it is skipped.
    Branch,
    /// The body of the `while` at this position: when it ends, the `while` runs again.
    Loop(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tok<'a> {
    Num(i32),
    Ident(&'a str),
    Str(&'a str),
    /// One or two characters: `+`, `==`, `{`, ...
    Op(&'a str),
    /// A newline or `;`: the end of a statement.
    End,
    Eof,
}

/// A program being run, one step at a time.
#[derive(Default)]
pub struct Program {
    pos: usize,
    /// Each variable: where its name is in the source (start, end), and its value.
    vars: heapless::Vec<(usize, usize, i32), MAX_VARS>,
    frames: heapless::Vec<Frame, MAX_DEPTH>,
    out: String<LINE>,
    /// The results of the calls the current statement has made so far, in order.
    replies: heapless::Vec<i32, MAX_CALLS>,
    /// How many calls the current run of the statement has come to.
    calls: usize,
    call: Call,
}

impl Program {
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs one statement (or the end of a block) of `src`, which must be the same source
    /// every time.
    pub fn step(&mut self, src: &str) -> Result<Step, Error> {
        let start = self.pos;
        self.calls = 0;
        let result = Interp { src, p: self }.step();
        if result == Err(ErrorKind::Pending) {
            self.pos = start;
            return Ok(Step::Call);
        }
        self.replies.clear();
        result.map_err(|kind| Error { kind, line: self.line(src) })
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
    pub fn reply(&mut self, value: i32) {
        let _ = self.replies.push(value); // there is room: `call` checked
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

    fn expr(&mut self) -> R<i32> {
        let mut v = self.and()?;
        while self.peek().0 == Tok::Ident("or") {
            self.next();
            let r = self.and()?;
            v = (v != 0 || r != 0) as i32;
        }
        Ok(v)
    }

    fn and(&mut self) -> R<i32> {
        let mut v = self.not()?;
        while self.peek().0 == Tok::Ident("and") {
            self.next();
            let r = self.not()?;
            v = (v != 0 && r != 0) as i32;
        }
        Ok(v)
    }

    fn not(&mut self) -> R<i32> {
        if self.peek().0 == Tok::Ident("not") {
            self.next();
            return Ok((self.not()? == 0) as i32);
        }
        self.compare()
    }

    fn compare(&mut self) -> R<i32> {
        let l = self.sum()?;
        let op = match self.peek().0 {
            Tok::Op(o @ ("==" | "!=" | "<" | "<=" | ">" | ">=")) => o,
            _ => return Ok(l),
        };
        self.next();
        let r = self.sum()?;
        Ok(match op {
            "==" => l == r,
            "!=" => l != r,
            "<" => l < r,
            "<=" => l <= r,
            ">" => l > r,
            _ => l >= r,
        } as i32)
    }

    fn sum(&mut self) -> R<i32> {
        let mut v = self.product()?;
        loop {
            match self.peek().0 {
                Tok::Op("+") => {
                    self.next();
                    v = v.wrapping_add(self.product()?);
                }
                Tok::Op("-") => {
                    self.next();
                    v = v.wrapping_sub(self.product()?);
                }
                _ => return Ok(v),
            }
        }
    }

    fn product(&mut self) -> R<i32> {
        let mut v = self.unary()?;
        loop {
            let op = match self.peek().0 {
                Tok::Op(o @ ("*" | "/" | "%")) => o,
                _ => return Ok(v),
            };
            self.next();
            let r = self.unary()?;
            v = match op {
                "*" => v.wrapping_mul(r),
                _ if r == 0 => return Err(ErrorKind::DivideByZero),
                "/" => v.wrapping_div(r),
                _ => v.wrapping_rem(r),
            };
        }
    }

    fn unary(&mut self) -> R<i32> {
        if self.peek().0 == Tok::Op("-") {
            self.next();
            return Ok(self.unary()?.wrapping_neg());
        }
        match self.next() {
            Tok::Num(n) => Ok(n),
            Tok::Ident(name) if self.peek().0 == Tok::Op("(") => self.call(name),
            Tok::Ident(name) => self.var(name).map(|i| self.p.vars[i].2).ok_or(ErrorKind::UnknownVariable),
            Tok::Op("(") => {
                let v = self.expr()?;
                self.expect(")")?;
                Ok(v)
            }
            _ => Err(ErrorKind::Syntax),
        }
    }

    /// A call (its name was just read, `(` is next): its reply if it has been made in an
    /// earlier run of this statement, otherwise it is handed to the caller.
    fn call(&mut self, name: &str) -> R<i32> {
        self.expect("(")?;
        let mut args = heapless::Vec::new();
        if self.peek().0 != Tok::Op(")") {
            loop {
                let arg = match self.peek().0 {
                    Tok::Str(s) => {
                        self.next();
                        Arg::Str(cut(s))
                    }
                    _ => Arg::Int(self.expr()?),
                };
                args.push(arg).map_err(|_| ErrorKind::TooManyArguments)?;
                if self.peek().0 != Tok::Op(",") {
                    break;
                }
                self.next();
            }
        }
        self.expect(")")?;
        let n = self.p.calls;
        self.p.calls += 1;
        if let Some(&v) = self.p.replies.get(n) {
            return Ok(v);
        }
        if n >= MAX_CALLS {
            return Err(ErrorKind::TooManyCalls);
        }
        self.p.call = Call { name: cut(name), args };
        Err(ErrorKind::Pending)
    }

    // --- statements

    /// The index of a variable.
    fn var(&self, name: &str) -> Option<usize> {
        self.p.vars.iter().position(|&(s, e, _)| &self.src[s..e] == name)
    }

    fn set(&mut self, name: &str, v: i32) -> R<()> {
        if let Some(i) = self.var(name) {
            self.p.vars[i].2 = v;
            return Ok(());
        }
        // `name` is a slice of the source: where it starts tells where it is.
        let start = name.as_ptr() as usize - self.src.as_ptr() as usize;
        self.p.vars.push((start, start + name.len(), v)).map_err(|_| ErrorKind::TooManyVariables)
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
            if self.expr()? != 0 {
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
            },
            Tok::Ident("let") => {
                let Tok::Ident(name) = self.next() else { return Err(ErrorKind::Syntax) };
                self.expect("=")?;
                let v = self.expr()?;
                self.set(name, v)?;
                self.end_statement()?;
            }
            Tok::Ident("print") => {
                self.p.out.clear();
                let mut first = true;
                loop {
                    if !first {
                        let _ = self.p.out.push(' ');
                    }
                    first = false;
                    if let Tok::Str(s) = self.peek().0 {
                        self.next();
                        let room = LINE - self.p.out.len();
                        let _ = self.p.out.push_str(&s[..floor_char(s, room)]);
                    } else if !matches!(self.peek().0, Tok::End | Tok::Eof | Tok::Op("}")) {
                        let v = self.expr()?;
                        let _ = write!(self.p.out, "{v}");
                    }
                    if self.peek().0 != Tok::Op(",") {
                        break;
                    }
                    self.next();
                }
                self.end_statement()?;
                return Ok(Step::Printed);
            }
            Tok::Ident("if") => self.if_rest()?,
            Tok::Ident("while") => {
                if self.expr()? != 0 {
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
            Tok::Ident(name) => {
                self.expect("=")?;
                let v = self.expr()?;
                if self.var(name).is_none() {
                    return Err(ErrorKind::UnknownVariable);
                }
                self.set(name, v)?;
                self.end_statement()?;
            }
            _ => return Err(ErrorKind::Syntax),
        }
        Ok(Step::Ran)
    }
}

/// The longest start of `s` that fits in `n` bytes, on a character boundary.
fn floor_char(s: &str, n: usize) -> usize {
    (0..=s.len().min(n)).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0)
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
    fn run_with(src: &str, mut host: impl FnMut(&Call) -> i32) -> (Out, Result<(), Error>) {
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
        run_with(src, |c| panic!("unexpected call {c:?}"))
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
        let deep = "if 1 { ".repeat(40) + &"} ".repeat(40);
        assert_eq!(run(&deep).1.unwrap_err().kind, ErrorKind::TooDeep);
        assert_eq!(out(&("if 1 { ".repeat(30) + "print 7 " + &"} ".repeat(30))), "7\n");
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
}
