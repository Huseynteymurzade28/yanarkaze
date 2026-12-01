//! yeloka: a small language for scripts with logic, run with `yeloka <file>`.
//!
//! ```text
//! let n = 1
//! while n <= 5 {
//!     if n % 2 == 0 { print n, "is even" } else { print n, "is odd" }
//!     n = n + 1
//! }
//! ```
//!
//! So far: integers, variables, `+ - * / %`, comparisons, `and` / `or` / `not`, `print`,
//! `if` / `else` and `while`. It runs straight from the source text (no syntax tree, so no
//! heap), one statement per [`Program::step`], so the shell prints each line as it comes and
//! a key stops a program that does not end. The blocks it is inside are a small stack: at
//! the `}` of a loop it jumps back to the condition, a block that is not taken is skipped by
//! matching braces.

use core::fmt::Write as _;

use heapless::String;

const MAX_VARS: usize = 32;
/// Blocks inside blocks.
const MAX_DEPTH: usize = 32;
/// The longest line one `print` makes; the rest is cut off.
pub const LINE: usize = 128;

/// What a step did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Ran,
    /// A `print`: its line is in [`Program::output`].
    Printed,
    Done,
}

/// A block the program is inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Frame {
    /// A branch of an `if`: when it ends, any `else` after it is skipped.
    Branch,
    /// The body of a `while` whose condition starts here: when it ends, it is checked again.
    Loop(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Syntax,
    UnknownVariable,
    DivideByZero,
    TooManyVariables,
    TooDeep,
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
        };
        write!(f, "line {}: {what}", self.line)
    }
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

struct Interp<'a> {
    src: &'a str,
    pos: usize,
    vars: heapless::Vec<(&'a str, i32), MAX_VARS>,
    frames: heapless::Vec<Frame, MAX_DEPTH>,
    out: String<LINE>,
}

type R<T> = Result<T, ErrorKind>;

impl<'a> Interp<'a> {
    fn line(&self) -> usize {
        self.src[..self.pos.min(self.src.len())].matches('\n').count() + 1
    }

    /// The next token, without consuming it.
    fn peek(&self) -> (Tok<'a>, usize) {
        let b = self.src.as_bytes();
        let mut i = self.pos;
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
        self.pos = end;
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
            Tok::Ident(name) => {
                self.vars.iter().find(|(n, _)| *n == name).map(|&(_, v)| v).ok_or(ErrorKind::UnknownVariable)
            }
            Tok::Op("(") => {
                let v = self.expr()?;
                self.expect(")")?;
                Ok(v)
            }
            _ => Err(ErrorKind::Syntax),
        }
    }

    // --- statements

    fn set(&mut self, name: &'a str, v: i32) -> R<()> {
        if let Some(slot) = self.vars.iter_mut().find(|(n, _)| *n == name) {
            slot.1 = v;
            return Ok(());
        }
        self.vars.push((name, v)).map_err(|_| ErrorKind::TooManyVariables)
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
        self.frames.push(frame).map_err(|_| ErrorKind::TooDeep)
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

    /// Checks a `while`'s condition, which starts at `start`: enters the body, or skips it.
    fn while_at(&mut self, start: usize) -> R<()> {
        self.pos = start;
        if self.expr()? != 0 {
            self.open(Frame::Loop(start))
        } else {
            self.skip_block()?;
            self.end_statement()
        }
    }

    fn step(&mut self) -> R<Step> {
        self.skip_ends();
        match self.next() {
            Tok::Eof if self.frames.is_empty() => {
                self.pos = self.src.len();
                return Ok(Step::Done);
            }
            Tok::Eof => return Err(ErrorKind::Syntax), // a `{` that is never closed
            Tok::Op("}") => match self.frames.pop() {
                None => return Err(ErrorKind::Syntax),
                Some(Frame::Branch) => {
                    self.skip_else_chain()?;
                    self.end_statement()?;
                }
                Some(Frame::Loop(start)) => self.while_at(start)?,
            },
            Tok::Ident("let") => {
                let Tok::Ident(name) = self.next() else { return Err(ErrorKind::Syntax) };
                self.expect("=")?;
                let v = self.expr()?;
                self.set(name, v)?;
                self.end_statement()?;
            }
            Tok::Ident("print") => {
                self.out.clear();
                let mut first = true;
                loop {
                    if !first {
                        let _ = self.out.push(' ');
                    }
                    first = false;
                    if let Tok::Str(s) = self.peek().0 {
                        self.next();
                        // Cut to fit, on a character boundary.
                        let room = LINE - self.out.len();
                        let cut = (0..=s.len().min(room)).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0);
                        let _ = self.out.push_str(&s[..cut]);
                    } else if !matches!(self.peek().0, Tok::End | Tok::Eof | Tok::Op("}")) {
                        let v = self.expr()?;
                        let _ = write!(self.out, "{v}");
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
                let start = self.pos;
                self.while_at(start)?;
            }
            Tok::Ident(name) => {
                self.expect("=")?;
                let v = self.expr()?;
                if !self.vars.iter().any(|(n, _)| *n == name) {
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

/// A program being run, one step at a time, so the caller can print as it goes, let other
/// tasks run and stop it.
pub struct Program<'a>(Interp<'a>);

impl<'a> Program<'a> {
    pub fn new(src: &'a str) -> Self {
        Program(Interp { src, pos: 0, vars: heapless::Vec::new(), frames: heapless::Vec::new(), out: String::new() })
    }

    /// Runs one statement (or the check at the top of a loop).
    pub fn step(&mut self) -> Result<Step, Error> {
        self.0.step().map_err(|kind| Error { kind, line: self.0.line() })
    }

    /// What the last `print` printed (without the newline).
    pub fn output(&self) -> &str {
        &self.0.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern crate std;
    use std::string::String as Out;

    /// Runs a program to the end (or 10000 steps): what it printed, and how it ended.
    fn run(src: &str) -> (Out, Result<(), Error>) {
        let mut p = Program::new(src);
        let mut out = Out::new();
        for _ in 0..10_000 {
            match p.step() {
                Ok(Step::Ran) => {}
                Ok(Step::Printed) => {
                    out += p.output();
                    out.push('\n');
                }
                Ok(Step::Done) => return (out, Ok(())),
                Err(e) => return (out, Err(e)),
            }
        }
        panic!("still running: {src}");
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
    }

    #[test]
    fn prints_as_it_goes_and_never_has_to_end() {
        let mut p = Program::new("let i = 0\nwhile 1 {\n  i = i + 1\n  if i % 1000 == 0 { print \"at\", i }\n}");
        let mut lines = 0;
        for _ in 0..100_000 {
            if p.step() == Ok(Step::Printed) {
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
}
