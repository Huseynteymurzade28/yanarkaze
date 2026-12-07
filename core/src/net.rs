//! `wifi`: scan, join, status and off, through the optional WiFi methods of [`System`].
//!
//! Once the board has an address, the board's own code offers this same shell over the
//! network (`telnet <ip>`); the core only drives the radio.

use core::fmt::Write as _;

use embedded_io_async::{Read, Write};
use heapless::String;

use crate::platform::{NetError, System, WifiState};
use crate::shell::Shell;

const USAGE: &str = "wifi scan | join [<name> [<password>]] | status | off\r\n";

/// Splits `s` into words, keeping "quoted words" together, so a network name may have
/// spaces in it: `wifi join "Cafe Wifi" secret`. Up to three words; `None` for a quote left
/// open or a fourth word.
fn words(s: &str) -> Option<heapless::Vec<&str, 3>> {
    let mut out = heapless::Vec::new();
    let mut rest = s.trim_start();
    while !rest.is_empty() {
        let (word, after) = if let Some(quoted) = rest.strip_prefix('"') {
            let end = quoted.find('"')?;
            (&quoted[..end], &quoted[end + 1..])
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        };
        out.push(word).ok()?;
        rest = after.trim_start();
    }
    Some(out)
}

/// A bar of four for a signal strength in dBm.
fn bars(rssi: i8) -> &'static str {
    match rssi {
        -55.. => "####",
        -67..=-56 => "###.",
        -75..=-68 => "##..",
        -85..=-76 => "#...",
        _ => "....",
    }
}

fn ip_string(ip: [u8; 4]) -> String<16> {
    let mut s = String::new();
    let _ = write!(s, "{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]);
    s
}

impl<S: System, R: Read, W: Write> Shell<S, R, W> {
    pub(crate) async fn cmd_wifi(&mut self, rest: &str) {
        let Some(words) = words(rest) else {
            self.term.print("a quote is left open, or there are too many words\r\n").await;
            self.term.print(USAGE).await;
            return;
        };
        match words.as_slice() {
            ["scan"] => self.wifi_scan().await,
            ["join"] => self.wifi_join(None).await,
            ["join", name] => {
                let Some(password) = self.read_secret("password (Enter for an open network): ").await else {
                    return;
                };
                self.wifi_join(Some((name, password.as_str()))).await;
            }
            ["join", name, password] => {
                // Keep the password out of the history.
                self.editor.forget_last_if(|line| line.trim_start().starts_with("wifi join"));
                self.wifi_join(Some((name, password))).await;
            }
            ["off"] => match self.sys.wifi_off().await {
                Ok(()) => self.term.print("WiFi off; it stays off after a reboot ('wifi join' turns it on)\r\n").await,
                Err(e) => out!(self.term, "error: {e}\r\n"),
            },
            [] | ["status"] => self.wifi_status().await,
            _ => self.term.print(USAGE).await,
        }
    }

    async fn wifi_scan(&mut self) {
        self.term.print("scanning...\r\n").await;
        let mut found = heapless::Vec::new();
        if let Err(e) = self.sys.wifi_scan(&mut found).await {
            out!(self.term, "error: {e}\r\n");
            return;
        }
        if found.is_empty() {
            self.term.print("no networks found\r\n").await;
            return;
        }
        out!(self.term, "  {:<32}  {:>4}  {:<4}  {:>2}\r\n", "NAME", "dBm", "", "CH");
        for net in &found {
            let name = if net.ssid.is_empty() { "(hidden)" } else { net.ssid.as_str() };
            let lock = if net.open {
                "  open"
            } else if net.enterprise {
                "  user name + password (cannot join)"
            } else {
                ""
            };
            out!(self.term, "  {name:<32}  {:>4}  {}  {:>2}{lock}\r\n", net.rssi, bars(net.rssi), net.channel);
        }
    }

    async fn wifi_join(&mut self, network: Option<(&str, &str)>) {
        match network {
            Some((name, _)) => out!(self.term, "joining {name}...\r\n"),
            None => self.term.print("joining the remembered network...\r\n").await,
        }
        match self.sys.wifi_join(network).await {
            Ok(ip) => {
                let ip = ip_string(ip);
                out!(self.term, "joined, address {ip}\r\n");
                if let Some(port) = self.sys.wifi_status().and_then(|s| s.shell_port) {
                    let port = if port == 23 { String::<8>::new() } else { port_suffix(port) };
                    out!(self.term, "this shell over the network: telnet {ip}{port}\r\n");
                }
                self.term.print("(remembered: the board joins it by itself at boot)\r\n").await;
            }
            Err(e @ NetError::NoAddress) => out!(self.term, "error: {e}; it keeps trying\r\n"),
            Err(e) => out!(self.term, "error: {e}\r\n"),
        }
    }

    async fn wifi_status(&mut self) {
        let Some(status) = self.sys.wifi_status() else {
            out!(self.term, "error: {}\r\n", NetError::Unsupported);
            return;
        };
        let ssid = if status.ssid.is_empty() { "-" } else { status.ssid.as_str() };
        match status.state {
            WifiState::Off => out!(self.term, "wifi    : off\r\n"),
            WifiState::Joining => out!(self.term, "wifi    : joining {ssid}\r\n"),
            WifiState::Up(ip) => {
                out!(self.term, "wifi    : on {ssid}\r\n");
                out!(self.term, "address : {}\r\n", ip_string(ip).as_str());
                if let Some(rssi) = status.rssi {
                    out!(self.term, "signal  : {rssi} dBm {}\r\n", bars(rssi));
                }
                if let Some(port) = status.shell_port {
                    let port = if port == 23 { String::<8>::new() } else { port_suffix(port) };
                    let who = if status.client { " (someone is connected now)" } else { "" };
                    out!(self.term, "shell   : telnet {}{port}{who}\r\n", ip_string(ip).as_str());
                }
            }
        }
        if status.remembered {
            out!(self.term, "at boot : joins {ssid}\r\n");
        } else if !status.ssid.is_empty() {
            out!(self.term, "at boot : stays off ('wifi join' joins {ssid} again)\r\n");
        }
    }

    /// Reads a line without showing it (each key prints `*`); `None` if Ctrl+C or the
    /// console went away.
    async fn read_secret(&mut self, prompt: &str) -> Option<String<64>> {
        self.term.print(prompt).await;
        let mut secret = String::new();
        let mut buf = [0u8; 1];
        loop {
            match self.rx.read(&mut buf).await {
                Ok(1) => {}
                _ => return None,
            }
            match buf[0] {
                b'\r' | b'\n' => {
                    self.term.print("\r\n").await;
                    return Some(secret);
                }
                0x03 => {
                    self.term.print("^C\r\n").await;
                    return None;
                }
                0x08 | 0x7f if secret.pop().is_some() => self.term.print("\x08 \x08").await,
                b @ 0x20..=0x7e if secret.push(b as char).is_ok() => self.term.print("*").await,
                _ => {}
            }
        }
    }
}

fn port_suffix(port: u16) -> String<8> {
    let mut s = String::new();
    let _ = write!(s, " {port}");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_keep_quoted_names_together() {
        assert_eq!(words("join \"Cafe Wifi\" secret").unwrap().as_slice(), ["join", "Cafe Wifi", "secret"]);
        assert_eq!(words("  join home  ").unwrap().as_slice(), ["join", "home"]);
        assert_eq!(words("").unwrap().as_slice(), [] as [&str; 0]);
        assert!(words("join \"open").is_none());
        assert!(words("a b c d").is_none());
    }

    #[test]
    fn bars_follow_the_signal() {
        assert_eq!(bars(-40), "####");
        assert_eq!(bars(-70), "##..");
        assert_eq!(bars(-95), "....");
    }
}
