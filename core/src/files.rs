//! The file commands (`ls`, `cat`, `rm`, `mv`, `df`, `recv`, `hex`) and `>` / `>>` redirection, on
//! ember.

use embassy_futures::select::{Either, select};
use embassy_time::Timer;
use embedded_io_async::{Read, Write};

use crate::ember::{self, AreaFlash, Ember, FsError};
use crate::platform::System;
use crate::shell::Shell;

/// The file system on the board's file area.
pub(crate) fn ember<S: System>(sys: &mut S) -> Result<Ember<AreaFlash<'_, S>>, FsError> {
    AreaFlash::new(sys).map(Ember::new).ok_or(FsError::Unsupported)
}

/// Splits `echo hi > notes.txt` into the command and where its output goes: (`echo hi`,
/// `Some(("notes.txt", false))`); `>>` appends (`true`). Only a valid file name counts as a
/// target, so `calc 256 >> 2` stays a shift.
pub(crate) fn split_redirect(part: &str) -> (&str, Option<(&str, bool)>) {
    let Some(i) = part.rfind('>') else { return (part, None) };
    let target = part[i + 1..].trim();
    let append = part[..i].ends_with('>');
    let cmd = part[..if append { i - 1 } else { i }].trim_end();
    if !ember::valid_name(target) || cmd.is_empty() || cmd.ends_with('>') {
        return (part, None);
    }
    (cmd, Some((target, append)))
}

impl<S: System, R: Read, W: Write> Shell<S, R, W> {
    async fn fs_error(&mut self, e: FsError) {
        out!(self.term, "error: {e}\r\n");
    }

    /// Runs `cmd` with its output going into `file`.
    pub(crate) async fn run_redirected(&mut self, cmd: &str, file: &str, append: bool) {
        self.term.start_capture();
        self.run_part(cmd).await;
        self.finish_redirect(file, append).await;
    }

    /// Ends the capture `start_capture` began and writes what it caught into `file`.
    pub(crate) async fn finish_redirect(&mut self, file: &str, append: bool) {
        let Some((level, overflowed)) = self.term.end_capture() else { return };
        let text = self.term.captured(level);
        let len = text.len();
        let result = match ember(&mut self.sys) {
            Ok(mut fs) if append => fs.append(file, text).await,
            Ok(mut fs) => fs.write(file, text).await,
            Err(e) => Err(e),
        };
        match result {
            Ok(()) if overflowed => out!(self.term, "note: only the first {len} bytes went to {file}\r\n"),
            Ok(()) => {}
            Err(e) => self.fs_error(e).await,
        }
    }

    pub(crate) async fn cmd_ls(&mut self) {
        let files = match ember(&mut self.sys) {
            Ok(mut fs) => fs.list().await,
            Err(e) => Err(e),
        };
        match files {
            Ok(files) if files.is_empty() => self.term.print("no files yet. try: echo hello > hello.txt\r\n").await,
            Ok(files) => {
                let total: usize = files.iter().map(|f| f.size).sum();
                for f in &files {
                    out!(self.term, "  {:<24} {:>5}\r\n", f.name.as_str(), f.size);
                }
                out!(self.term, "{} file(s), {total} bytes\r\n", files.len());
            }
            Err(e) => self.fs_error(e).await,
        }
    }

    pub(crate) async fn cmd_cat<'a>(&mut self, names: impl Iterator<Item = &'a str>) {
        let mut any = false;
        for name in names {
            any = true;
            let read = match ember(&mut self.sys) {
                Ok(mut fs) => fs.read(name, &mut self.bufs.file).await,
                Err(e) => Err(e),
            };
            match read {
                Ok(n) => {
                    // The terminal wants \r\n; files keep \n.
                    for line in self.bufs.file[..n].split_inclusive(|&b| b == b'\n') {
                        match line.strip_suffix(b"\n") {
                            Some(text) => {
                                self.term.write_bytes(text).await;
                                self.term.print("\r\n").await;
                            }
                            None => {
                                self.term.write_bytes(line).await;
                                self.term.print("\r\n").await; // no newline at the end of the file
                            }
                        }
                    }
                }
                Err(e) => out!(self.term, "{name}: {e}\r\n"),
            }
        }
        if !any {
            self.term.print("usage: cat <file>...\r\n").await;
        }
    }

    /// `hex <file>`: the file as hex, for the PC (`tools/yanarkaze.py get`) or a look at a
    /// binary file: `size <n> crc <crc32>`, then 32 bytes a line.
    pub(crate) async fn cmd_hex(&mut self, name: Option<&str>) {
        let Some(name) = name else {
            self.term.print("usage: hex <file>   (tools/yanarkaze.py get takes it to the PC)\r\n").await;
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
        out!(self.term, "size {n} crc {:08x}\r\n", crc32(&self.bufs.file[..n]));
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        for i in (0..n).step_by(32) {
            let mut line = [0u8; 66];
            let bytes = &self.bufs.file[i..n.min(i + 32)];
            for (j, &b) in bytes.iter().enumerate() {
                line[2 * j] = DIGITS[(b >> 4) as usize];
                line[2 * j + 1] = DIGITS[(b & 15) as usize];
            }
            let len = 2 * bytes.len();
            line[len..len + 2].copy_from_slice(b"\r\n");
            self.term.write_bytes(&line[..len + 2]).await;
        }
    }

    pub(crate) async fn cmd_rm<'a>(&mut self, names: impl Iterator<Item = &'a str>) {
        let mut any = false;
        for name in names {
            any = true;
            let result = match ember(&mut self.sys) {
                Ok(mut fs) => fs.remove(name).await,
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                out!(self.term, "{name}: {e}\r\n");
            }
        }
        if !any {
            self.term.print("usage: rm <file>...\r\n").await;
        }
    }

    pub(crate) async fn cmd_mv<'a>(&mut self, mut args: impl Iterator<Item = &'a str>) {
        let (Some(from), Some(to)) = (args.next(), args.next()) else {
            self.term.print("usage: mv <file> <new name>\r\n").await;
            return;
        };
        let result = match ember(&mut self.sys) {
            Ok(mut fs) => fs.rename(from, to).await,
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            self.fs_error(e).await;
        }
    }

    pub(crate) async fn cmd_format(&mut self, confirm: Option<&str>) {
        if confirm != Some("yes") {
            self.term.print("this erases every file. type 'format yes' to go ahead\r\n").await;
            return;
        }
        let result = match ember(&mut self.sys) {
            Ok(mut fs) => fs.format().await.map(|()| fs.capacity()),
            Err(e) => Err(e),
        };
        match result {
            Ok(capacity) => out!(self.term, "ember is empty and ready: {} KB of flash\r\n", capacity / 1024),
            Err(e) => self.fs_error(e).await,
        }
    }

    /// `recv <file> <size> <crc32>`: takes a file from the PC (`tools/yanarkaze.py send`).
    /// After `ready`, the file comes as hex (so no terminal or console between can change a
    /// byte: line ends and control keys go through as two letters), whitespace ignored.
    /// It is kept only if it is all there and its CRC-32 matches.
    pub(crate) async fn cmd_recv<'a>(&mut self, mut args: impl Iterator<Item = &'a str>) {
        const USAGE: &str = "usage: recv <file> <size> <crc32 in hex>   (tools/yanarkaze.py send does this)\r\n";
        let (Some(name), Some(size), Some(crc), None) = (args.next(), args.next(), args.next(), args.next()) else {
            self.term.print(USAGE).await;
            return;
        };
        let (Ok(size), Ok(crc)) = (size.parse::<usize>(), u32::from_str_radix(crc, 16)) else {
            self.term.print(USAGE).await;
            return;
        };
        if !ember::valid_name(name) {
            return self.fs_error(FsError::BadName).await;
        }
        if size > ember::MAX_SIZE {
            out!(self.term, "recv: {size} bytes is too big (files are up to {} KB)\r\n", ember::MAX_SIZE / 1024);
            return;
        }
        self.term.print("ready\r\n").await;
        self.term.flush().await;
        let mut got = 0;
        let mut high: Option<u8> = None;
        let mut chunk = [0u8; 64];
        while got < size {
            let n = match select(self.rx.read(&mut chunk), Timer::after_secs(3)).await {
                Either::First(Ok(n)) if n > 0 => n,
                Either::First(_) => continue,
                Either::Second(()) => {
                    out!(self.term, "recv: timed out after {got} of {size} bytes; nothing written\r\n");
                    return;
                }
            };
            for &c in &chunk[..n] {
                let nibble = match c {
                    b'0'..=b'9' => c - b'0',
                    b'a'..=b'f' => c - b'a' + 10,
                    b'A'..=b'F' => c - b'A' + 10,
                    b' ' | b'\t' | b'\r' | b'\n' => continue,
                    _ => {
                        out!(self.term, "recv: not hex after {got} bytes; nothing written\r\n");
                        return;
                    }
                };
                match high.take() {
                    None => high = Some(nibble),
                    Some(h) if got < size => {
                        self.bufs.file[got] = h << 4 | nibble;
                        got += 1;
                    }
                    Some(_) => {}
                }
            }
        }
        let data = &self.bufs.file[..size];
        if crc32(data) != crc {
            self.term.print("recv: checksum mismatch (a byte was lost or changed); nothing written\r\n").await;
            return;
        }
        let result = match ember(&mut self.sys) {
            Ok(mut fs) => fs.write(name, data).await,
            Err(e) => Err(e),
        };
        match result {
            Ok(()) => out!(self.term, "received {name}: {size} bytes\r\n"),
            Err(e) => self.fs_error(e).await,
        }
    }

    pub(crate) async fn cmd_df(&mut self) {
        let result = match ember(&mut self.sys) {
            Ok(mut fs) => fs.list().await.map(|files| (files, fs.capacity())),
            Err(e) => Err(e),
        };
        match result {
            Ok((files, capacity)) => {
                let used: usize = files.iter().map(|f| f.size).sum();
                out!(
                    self.term,
                    "ember: {} of {} files, {used} bytes, in {} KB of flash\r\n",
                    files.len(),
                    ember::MAX_FILES,
                    capacity / 1024
                );
                out!(
                    self.term,
                    "(files are up to {} KB each; old versions are cleared out as space is needed)\r\n",
                    ember::MAX_SIZE / 1024
                );
            }
            Err(e) => self.fs_error(e).await,
        }
    }
}

/// CRC-32 (IEEE, as zlib and Python's `zlib.crc32` work it out), bit by bit: no table to
/// keep in flash, and fast enough for a few KB.
pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { crc >> 1 ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_zlib() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b"hello\n"), 0x363A_3020);
    }

    #[test]
    fn redirections() {
        assert_eq!(split_redirect("echo hi > notes.txt"), ("echo hi", Some(("notes.txt", false))));
        assert_eq!(split_redirect("temp >> log.txt"), ("temp", Some(("log.txt", true))));
        assert_eq!(split_redirect("echo a>b"), ("echo a", Some(("b", false))));
        assert_eq!(split_redirect("calc 256 >> 2"), ("calc 256 >> 2", None));
        assert_eq!(split_redirect("echo hi"), ("echo hi", None));
        assert_eq!(split_redirect("> x"), ("> x", None));
        assert_eq!(split_redirect("echo >>> x"), ("echo >>> x", None));
    }
}
