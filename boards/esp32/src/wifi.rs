//! WiFi for the ESP32: a task that owns the radio and keeps the board on the network, and
//! the shell over the network (telnet, port 23).
//!
//! The console is shared: what comes in on the UART and over the network goes into one
//! pipe that the shell reads, and what the shell prints goes to the UART and, while a
//! client is connected, to the network as well. So it is one shell, seen from both sides.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_futures::select::{Either, select};
use embassy_net::tcp::TcpSocket;
use embassy_net::{Runner, Stack};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::pipe::Pipe;
use embassy_time::{Duration, Timer, with_timeout};
use embedded_io_async::Write as _;
use esp_hal::Async;
use esp_hal::uart::{UartRx, UartTx};
use esp_radio::wifi::scan::{ScanConfig, ScanTypeConfig};
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{
    AuthenticationMethod, AuthenticationMethodConfig, Config, ConnectionError, DisconnectReason, Interface,
    WifiController,
};
use heapless::String;
use yanarkaze_core::{NetError, WifiNetwork, WifiState, WifiStatus};

/// The shell's port: plain `telnet <ip>` finds it.
pub const SHELL_PORT: u16 = 23;
/// How long `wifi join` waits for the router to hand out an address.
const DHCP_WAIT: Duration = Duration::from_secs(15);
/// Between attempts to get back on a network that went away.
const RETRY: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// The shared console
// ---------------------------------------------------------------------------

/// Everything typed, on the UART or over the network, for the shell to read.
static CONSOLE_IN: Pipe<CriticalSectionRawMutex, 256> = Pipe::new();
/// What the shell prints, on its way to the network client.
static NET_OUT: Pipe<CriticalSectionRawMutex, 2048> = Pipe::new();
/// Whether a network client is connected (and so wants the output).
static CLIENT: AtomicBool = AtomicBool::new(false);

/// The shell's input: both consoles.
pub struct ConsoleRx;

impl embedded_io_async::ErrorType for ConsoleRx {
    type Error = core::convert::Infallible;
}

impl embedded_io_async::Read for ConsoleRx {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        Ok(CONSOLE_IN.read(buf).await)
    }
}

/// The shell's output: the UART, and the network client if there is one.
pub struct ConsoleTx(pub UartTx<'static, Async>);

impl embedded_io_async::ErrorType for ConsoleTx {
    type Error = core::convert::Infallible;
}

impl embedded_io_async::Write for ConsoleTx {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        let n = embedded_io_async::Write::write(&mut self.0, buf).await.unwrap_or(buf.len());
        if CLIENT.load(Ordering::Relaxed) {
            // A client that stops reading must not stop the shell: after a while its
            // output is dropped (the connection itself times out soon after).
            let _ = with_timeout(Duration::from_millis(500), NET_OUT.write_all(&buf[..n])).await;
        }
        Ok(n)
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        let _ = embedded_io_async::Write::flush(&mut self.0).await;
        Ok(())
    }
}

/// Moves what arrives on the UART into the shared input.
#[embassy_executor::task]
pub async fn uart_rx_task(mut rx: UartRx<'static, Async>) {
    let mut buf = [0u8; 64];
    loop {
        if let Ok(n) = rx.read_async(&mut buf).await {
            CONSOLE_IN.write_all(&buf[..n]).await;
        }
    }
}

// ---------------------------------------------------------------------------
// Telnet
// ---------------------------------------------------------------------------

const IAC: u8 = 255;
const WILL: u8 = 251;
const ECHO: u8 = 1;
const SUPPRESS_GO_AHEAD: u8 = 3;

/// Takes the telnet commands out of what a client sends, and the extra byte a telnet
/// client sends after Enter (`\r\n` or `\r\0`), so the shell sees what was typed.
#[derive(Default)]
struct TelnetFilter {
    /// Bytes of a command still to skip: 1 after IAC, 2 after IAC WILL/WONT/DO/DONT.
    skip: u8,
    /// Inside a subnegotiation (IAC SB ... IAC SE).
    sub: bool,
    after_cr: bool,
}

impl TelnetFilter {
    fn take(&mut self, b: u8) -> Option<u8> {
        if self.skip > 0 {
            self.skip -= 1;
            match b {
                251..=254 if self.skip == 0 => self.skip = 1, // IAC WILL x: skip x as well
                250 if self.skip == 0 => self.sub = true,     // IAC SB
                240 if self.skip == 0 => self.sub = false,    // IAC SE
                IAC if self.skip == 0 && !self.sub => return Some(IAC), // IAC IAC: a 255 byte
                _ => {}
            }
            return None;
        }
        if b == IAC {
            self.skip = 1;
            return None;
        }
        if self.sub {
            return None;
        }
        let after_cr = core::mem::replace(&mut self.after_cr, b == b'\r');
        if after_cr && (b == b'\n' || b == 0) {
            return None;
        }
        Some(b)
    }
}

/// Serves the shell to one telnet client at a time.
#[embassy_executor::task]
pub async fn telnet_task(stack: Stack<'static>) {
    let mut rx_buf = [0u8; 512];
    let mut tx_buf = [0u8; 2048];
    loop {
        let mut socket = TcpSocket::new(stack, &mut rx_buf, &mut tx_buf);
        socket.set_timeout(Some(Duration::from_secs(600)));
        socket.set_keep_alive(Some(Duration::from_secs(30)));
        if socket.accept(SHELL_PORT).await.is_err() {
            Timer::after_secs(1).await;
            continue;
        }
        // The board echoes and edits the line itself: put the client in character mode.
        let _ = socket.write_all(&[IAC, WILL, ECHO, IAC, WILL, SUPPRESS_GO_AHEAD]).await;
        NET_OUT.clear();
        CLIENT.store(true, Ordering::Relaxed);
        // An Enter of our own, so the shell shows a fresh prompt to the newcomer.
        CONSOLE_IN.write_all(b"\r").await;

        let mut filter = TelnetFilter::default();
        let mut inbuf = [0u8; 64];
        let mut outbuf = [0u8; 256];
        loop {
            match select(socket.read(&mut inbuf), NET_OUT.read(&mut outbuf)).await {
                Either::First(Ok(0) | Err(_)) => break,
                Either::First(Ok(n)) => {
                    for &b in &inbuf[..n] {
                        if let Some(b) = filter.take(b) {
                            CONSOLE_IN.write_all(&[b]).await;
                        }
                    }
                }
                Either::Second(n) => {
                    if socket.write_all(&outbuf[..n]).await.is_err() {
                        break;
                    }
                }
            }
        }
        CLIENT.store(false, Ordering::Relaxed);
        socket.close();
        let _ = with_timeout(Duration::from_secs(1), socket.flush()).await;
        socket.abort();
    }
}

#[embassy_executor::task]
pub async fn net_task(mut runner: Runner<'static, Interface>) {
    runner.run().await
}

// ---------------------------------------------------------------------------
// The radio
// ---------------------------------------------------------------------------

/// A network to join: its name and password (empty for an open one).
#[derive(Clone)]
pub struct Network {
    pub ssid: String<32>,
    pub password: String<64>,
}

impl Network {
    pub fn new(ssid: &str, password: &str) -> Result<Self, NetError> {
        Ok(Network {
            ssid: String::try_from(ssid).map_err(|_| NetError::TooLong)?,
            password: String::try_from(password).map_err(|_| NetError::TooLong)?,
        })
    }
}

pub enum Command {
    Scan,
    Join(Network),
    Off,
}

pub enum Reply {
    Scanned(heapless::Vec<WifiNetwork, 16>),
    Joined([u8; 4]),
    Off,
    Failed(NetError),
}

pub static COMMANDS: Channel<CriticalSectionRawMutex, Command, 1> = Channel::new();
pub static REPLIES: Channel<CriticalSectionRawMutex, Reply, 1> = Channel::new();

/// What `wifi status` shows, kept up to date by the WiFi task.
struct Shared {
    state: WifiState,
    ssid: String<32>,
    rssi: Option<i8>,
}

static SHARED: Mutex<CriticalSectionRawMutex, RefCell<Shared>> =
    Mutex::new(RefCell::new(Shared { state: WifiState::Off, ssid: String::new(), rssi: None }));

fn set_state(state: WifiState, ssid: Option<&str>) {
    SHARED.lock(|s| {
        let mut s = s.borrow_mut();
        s.state = state;
        if let Some(ssid) = ssid {
            s.ssid.clear();
            let _ = s.ssid.push_str(ssid);
        }
        if !matches!(state, WifiState::Up(_)) {
            s.rssi = None;
        }
    });
}

/// The status, with `remembered` (which only the shell side knows) filled in by the caller.
pub fn status() -> WifiStatus {
    SHARED.lock(|s| {
        let s = s.borrow();
        WifiStatus {
            state: s.state,
            ssid: s.ssid.clone(),
            rssi: s.rssi,
            shell_port: matches!(s.state, WifiState::Up(_)).then_some(SHELL_PORT),
            client: CLIENT.load(Ordering::Relaxed),
            remembered: false,
        }
    })
}

fn connection_error(e: ConnectionError) -> NetError {
    match e {
        ConnectionError::Failed(info) => match info.reason {
            DisconnectReason::NoAccessPointFound
            | DisconnectReason::NoAccessPointFoundWithCompatibleSecurity
            | DisconnectReason::NoAccessPointFoundInAuthmodeThreshold
            | DisconnectReason::NoAccessPointFoundInRssiThreshold => NetError::NotFound,
            DisconnectReason::AuthenticationFailed
            | DisconnectReason::FourWayHandshakeTimeout
            | DisconnectReason::HandshakeTimeout
            | DisconnectReason::MicFailure => NetError::WrongPassword,
            _ => NetError::Failed,
        },
        _ => NetError::Failed,
    }
}

/// One attempt to join `net`: associate, then wait for an address.
async fn join(
    controller: &mut WifiController<'static>,
    stack: Stack<'static>,
    net: &Network,
) -> Result<[u8; 4], NetError> {
    set_state(WifiState::Joining, Some(&net.ssid));
    if controller.is_connected() {
        let _ = controller.disconnect_async().await;
    }
    let auth = if net.password.is_empty() {
        AuthenticationMethodConfig::Open
    } else {
        // Works for WPA and WPA2 networks alike.
        AuthenticationMethodConfig::WpaWpa2Personal(net.password.as_str().try_into().map_err(|_| NetError::TooLong)?)
    };
    let ssid = net.ssid.as_str().try_into().map_err(|_| NetError::TooLong)?;
    let config = Config::Station(StationConfig::default().with_ssid(ssid).with_authentication(auth));
    controller.set_config(&config).map_err(|_| NetError::Failed)?;
    controller.connect_async().await.map_err(connection_error)?;

    if with_timeout(DHCP_WAIT, stack.wait_config_up()).await.is_err() {
        return Err(NetError::NoAddress);
    }
    let ip = stack.config_v4().map(|c| c.address.address().octets()).ok_or(NetError::NoAddress)?;
    let rssi = controller.rssi().ok().map(|r| r.clamp(-128, 0) as i8);
    set_state(WifiState::Up(ip), None);
    SHARED.lock(|s| s.borrow_mut().rssi = rssi);
    Ok(ip)
}

fn is_enterprise(auth: Option<AuthenticationMethod>) -> bool {
    matches!(auth, Some(AuthenticationMethod::Wpa2Enterprise | AuthenticationMethod::Wpa3EntSuiteB192Bit))
}

/// After a failed join: whether `ssid` turned out to be a network that wants a user name.
async fn wants_user_name(controller: &mut WifiController<'static>, ssid: &str) -> bool {
    let Ok(ssid) = ssid.try_into() else { return false };
    let config = ScanConfig::default().with_ssid(ssid);
    match controller.scan_async(&config).await {
        Ok(found) => found.iter().any(|ap| is_enterprise(ap.auth_method)),
        Err(_) => false,
    }
}

async fn scan(controller: &mut WifiController<'static>) -> Result<heapless::Vec<WifiNetwork, 16>, NetError> {
    // The driver's default listens only 10-20 ms per channel and misses most networks;
    // ESP-IDF's own default is up to 120 ms.
    let listen = ScanTypeConfig::Active {
        min: esp_hal::time::Duration::from_millis(50),
        max: esp_hal::time::Duration::from_millis(150),
    };
    let config = ScanConfig::default().with_scan_type(listen);
    let found = controller.scan_async(&config).await.map_err(|_| NetError::Failed)?;
    let mut out: heapless::Vec<WifiNetwork, 16> = heapless::Vec::new();
    for ap in found {
        // The same network is often seen on several access points: keep the strongest.
        if let Some(seen) = out.iter_mut().find(|n| n.ssid.as_str() == ap.ssid.as_str()) {
            seen.rssi = seen.rssi.max(ap.signal_strength);
            continue;
        }
        let mut ssid = String::new();
        let _ = ssid.push_str(ap.ssid.as_str());
        let open = matches!(ap.auth_method, None | Some(AuthenticationMethod::None));
        let enterprise = is_enterprise(ap.auth_method);
        let _ = out.push(WifiNetwork { ssid, rssi: ap.signal_strength, channel: ap.channel, open, enterprise });
    }
    out.sort_unstable_by(|a, b| b.rssi.cmp(&a.rssi));
    Ok(out)
}

/// Owns the radio: answers the shell's commands and keeps the board on the network it
/// wants to be on, joining again whenever it drops out.
#[embassy_executor::task]
pub async fn wifi_task(mut controller: WifiController<'static>, stack: Stack<'static>, saved: Option<Network>) {
    let mut wanted = saved;
    let mut retry_now = true;
    loop {
        if let Some(net) = wanted.as_ref().filter(|_| retry_now && !controller.is_connected()) {
            let net = net.clone();
            if join(&mut controller, stack, &net).await.is_err() {
                // It stays "joining": the next attempt comes after RETRY.
                set_state(WifiState::Joining, Some(&net.ssid));
            }
        }
        retry_now = false;

        let connected = controller.is_connected();
        let waiting = wanted.is_some();
        let event = select(COMMANDS.receive(), async {
            if connected {
                let _ = controller.wait_for_disconnect_async().await;
            } else if waiting {
                Timer::after(RETRY).await;
            } else {
                core::future::pending::<()>().await;
            }
        })
        .await;

        match event {
            Either::Second(()) => {
                if let Some(net) = &wanted {
                    set_state(WifiState::Joining, Some(&net.ssid));
                }
                retry_now = true;
            }
            Either::First(Command::Scan) => {
                let reply = match scan(&mut controller).await {
                    Ok(found) => Reply::Scanned(found),
                    Err(e) => Reply::Failed(e),
                };
                REPLIES.send(reply).await;
            }
            Either::First(Command::Join(net)) => match join(&mut controller, stack, &net).await {
                Ok(ip) => {
                    wanted = Some(net);
                    REPLIES.send(Reply::Joined(ip)).await;
                }
                Err(NetError::NoAddress) => {
                    // On the network, the router just has not answered: keep at it.
                    wanted = Some(net);
                    REPLIES.send(Reply::Failed(NetError::NoAddress)).await;
                }
                Err(e) => {
                    let e = if e != NetError::WrongPassword && wants_user_name(&mut controller, &net.ssid).await {
                        NetError::Enterprise
                    } else {
                        e
                    };
                    // Back to the network the board was on before, if any.
                    match &wanted {
                        Some(old) => set_state(WifiState::Joining, Some(&old.ssid)),
                        None => set_state(WifiState::Off, None),
                    }
                    retry_now = true;
                    REPLIES.send(Reply::Failed(e)).await;
                }
            },
            Either::First(Command::Off) => {
                wanted = None;
                if controller.is_connected() {
                    let _ = controller.disconnect_async().await;
                }
                set_state(WifiState::Off, None);
                REPLIES.send(Reply::Off).await;
            }
        }
    }
}
