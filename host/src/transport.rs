//! Where the session connects. Everything above this module is transport
//! agnostic: the session loop asks for a stream, gets one, and puts it back when
//! the link drops.
//!
//! Two transports exist:
//!
//! * **USB.** `iproxy -l` forwards a local port to the device over usbmuxd. The
//!   cable is the trust boundary, so no pairing is involved.
//! * **Wi-Fi.** `iproxy -n` forwards over the network mux. The device only answers
//!   a network peer that presents its pairing code, so a Wi-Fi session carries
//!   one.
//!
//! A target is resolved once and reused for every reconnect attempt, so a code
//! the user types is not asked for again on each drop.

use std::net::TcpStream;

use anyhow::{bail, Context, Result};

use crate::cli::Cli;
use crate::device;
use crate::pairing;
use crate::protocol;
use crate::usbmux::UsbForward;
use crate::wifi::{self, DirectLink, WifiForward};

/// A live forward of a local port to the device.
pub enum Forward {
    Usb(UsbForward),
    Wifi(WifiForward),
    /// Straight to the phone's own Wi-Fi listener: no forwarder process at all.
    Direct(DirectLink),
}

impl Forward {
    fn local_port(&self) -> Option<u16> {
        match self {
            Forward::Usb(f) => Some(f.local_port),
            Forward::Wifi(f) => Some(f.local_port),
            Forward::Direct(_) => None,
        }
    }

    fn connect(&self) -> Result<TcpStream> {
        match self {
            Forward::Usb(f) => f.connect(),
            Forward::Wifi(f) => f.connect(),
            Forward::Direct(d) => d.connect(),
        }
    }
}

/// What to connect to, and how, decided once up front.
#[derive(Debug, Clone)]
pub struct Target {
    pub transport: Transport,
    /// The device's UDID, used to look up and remember the pairing code.
    pub udid: String,
    /// Wi-Fi pairing code, when this target goes over the network.
    pub pairing_code: Option<String>,
    /// Set when the host should connect straight to this address instead of
    /// going through a network mux. Filled in from `--host`.
    pub direct_address: Option<String>,
    /// Port to reach the direct address on.
    pub direct_port: u16,
    /// True when `pairing_code` came from the saved store rather than the
    /// command line. Only a remembered code is forgotten on rejection; a code
    /// the user typed this run says nothing about the one already saved.
    pub code_from_store: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Usb,
    Wifi,
}

impl Transport {
    pub fn name(self) -> &'static str {
        match self {
            Transport::Usb => "USB",
            Transport::Wifi => "Wi-Fi",
        }
    }
}

impl Target {
    /// Decide the device and transport from the flags, once, before the session.
    pub fn resolve(cli: &Cli) -> Result<Self> {
        // --host implies --wifi: naming an address only makes sense over the
        // network, and requiring both flags would be busywork.
        let want_wifi = cli.wifi || cli.host.is_some();

        if want_wifi {
            return Self::resolve_wifi(cli);
        }
        Self::resolve_usb(cli)
    }

    fn resolve_usb(cli: &Cli) -> Result<Self> {
        let devices = device::list_devices()?;
        let dev = device::select_device(devices, cli.device.as_deref())?;
        Ok(Target {
            transport: Transport::Usb,
            udid: dev.udid,
            pairing_code: None,
            direct_address: None,
            direct_port: protocol::DEFAULT_PORT,
            code_from_store: false,
        })
    }

    fn resolve_wifi(cli: &Cli) -> Result<Self> {
        // An explicit code wins, then the one remembered for this device. The
        // code is only meaningful with a known UDID, so look that up first.
        let udid = match (&cli.device, &cli.host) {
            (Some(u), _) => {
                // An explicit --device still has to be reachable over the network,
                // but don't block on discovery: `iproxy -n` reports the same
                // condition with a better message a moment later.
                u.clone()
            }
            (None, Some(host)) => {
                // Addressing one specific phone. The UDID keys the saved pairing
                // code, so try to learn it: match what discovery reported, then
                // fall back to the only device on the network, then to the
                // address itself (a phone whose UDID we can't learn still works,
                // it just needs --code each time).
                let (addr, _) = wifi::parse_host(host)?;
                let found = wifi::browse(2);
                if let Some(d) = found
                    .iter()
                    .find(|d| d.address == addr || d.udid == addr)
                    .filter(|d| !d.udid.is_empty())
                {
                    d.udid.clone()
                } else if found.len() == 1 && !found[0].udid.is_empty() {
                    crate::debug!(
                        "using {} for {addr}: it is the only device on the network",
                        found[0].udid
                    );
                    found[0].udid.clone()
                } else {
                    addr.clone()
                }
            }
            (None, None) => {
                let found = wifi::browse(3);
                match found.len() {
                    0 => bail!(
                        "no iPhone found on the network. Either pass --host with its address \
                         (e.g. --host 192.168.1.42), or check that Wi-Fi is on for ioscpy on the \
                         device: over SSH, `ioscpyctl wifi on`."
                    ),
                    1 => {
                        let d = found.into_iter().next().unwrap();
                        if d.udid.is_empty() {
                            d.address
                        } else {
                            d.udid
                        }
                    }
                    _ => {
                        let list = found
                            .iter()
                            .map(|d| format!("  {}  {}", d.address, d.udid))
                            .collect::<Vec<_>>()
                            .join("\n");
                        bail!(
                            "more than one iPhone is on the network. Pick one with --host <ADDR>:\n{list}"
                        );
                    }
                }
            }
        };

        // `--host` means "connect here directly": no mux, no forwarder. Fall back
        // to the address as the pairing key when the device isn't in the mux
        // list, so a phone that was never paired with a mux still works.
        let direct = match &cli.host {
            Some(host) => {
                let (addr, port) = wifi::parse_host(host)?;
                Some((addr, port.unwrap_or(protocol::DEFAULT_PORT)))
            }
            None => None,
        };

        let mut code_from_store = false;
        let code = match cli.code.clone() {
            Some(code) => {
                if !pairing::looks_valid(&code) {
                    bail!("`{code}` doesn't look like a pairing code (at least 4 characters)");
                }
                // Deliberately not saved yet: an unverified code must not overwrite
                // a good one. `remember_pairing_code` saves it once the daemon
                // accepts it.
                Some(code)
            }
            None => {
                code_from_store = true;
                pairing::load(&udid)
            }
        };

        Ok(Target {
            transport: Transport::Wifi,
            udid,
            pairing_code: code,
            direct_address: direct.as_ref().map(|(a, _)| a.clone()),
            direct_port: direct.map(|(_, p)| p).unwrap_or(protocol::DEFAULT_PORT),
            code_from_store,
        })
    }

    /// Open a forward and one connection for a single session attempt.
    ///
    /// The forward is returned alongside the stream: it has to stay alive for as
    /// long as the session uses it, and dies when the caller drops it.
    pub fn establish(&self, device_port: u16) -> Result<(Forward, TcpStream)> {
        let forward = match self.transport {
            Transport::Usb => Forward::Usb(
                UsbForward::start(&self.udid, device_port)
                    .context("couldn't set up the USB link to the iPhone")?,
            ),
            Transport::Wifi => match &self.direct_address {
                Some(address) => {
                    Forward::Direct(DirectLink::new(address.clone(), self.direct_port))
                }
                None => Forward::Wifi(
                    WifiForward::start(&self.udid, device_port)
                        .context("couldn't set up the Wi-Fi link to the iPhone")?,
                ),
            },
        };
        match forward.local_port() {
            Some(port) => crate::debug!(
                "{} 127.0.0.1:{} -> device :{}",
                self.transport.name(),
                port,
                device_port
            ),
            None => crate::debug!("Wi-Fi direct to the phone's own listener"),
        }
        let stream = forward.connect()?;
        Ok((forward, stream))
    }

    /// The pairing code this target presents, if it has one.
    pub fn pairing_code(&self) -> Option<&str> {
        self.pairing_code.as_deref()
    }

    /// Remember a code that turned out to work, so the next launch doesn't ask.
    pub fn remember_pairing_code(&self, code: &str) {
        if self.transport == Transport::Wifi {
            let _ = pairing::save(&self.udid, code);
        }
    }
}

/// What the user sees when the phone rejects their pairing code and can't be asked
/// for a new one (no terminal, or the prompt was skipped).
///
/// The daemon's own message is kept as the first line (it names the transport and is
/// what a bug report should quote); the steps below are the part people actually
/// need and can't infer from "pairing required".
const PAIRING_REQUIRED_HINT: &str = "The pairing code changed (or was never saved). \
Run `ioscpyctl wifi pair` on the phone over SSH to read the current one, then start \
with --code <CODE>. USB is unaffected: run ioscpy without --wifi to use the cable.";

/// Set by the Ctrl-C handler while the pairing prompt is waiting.
///
/// The prompt has to poll this instead of relying on EINTR: `ctrlc` installs its
/// SIGINT handler with `SA_RESTART`, so a blocking `read` is resumed automatically
/// and the signal is invisible to it.
pub static PROMPT_CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Ask for the pairing code on the terminal.
///
/// Only used when the phone rejected what we presented, so the common path (a
/// saved code that still works) never prompts. Returns `None` when stdin isn't a
/// terminal, which is what keeps this from hanging a script or a CI run.
///
/// The code is echoed back as `*` rather than left visible: it is a credential, and
/// someone may be typing it while sharing a screen. Ctrl-C works during the prompt
/// for the same reason people expect it to — this is a blocking read in the middle
/// of a long-running command, and the only way out should not be killing the
/// terminal.
fn prompt_for_pairing_code() -> Option<String> {
    use std::io::{IsTerminal, Write};

    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return None;
    }
    PROMPT_CANCEL.store(false, std::sync::atomic::Ordering::Relaxed);

    // Three tries: enough for a typo, not so many that a wrong phone looks like a
    // hang. The code is shown on the phone, so mistyping is the expected failure.
    for attempt in 1..=3 {
        print!("\nThis iPhone's pairing code (Settings > ioscpy, or `ioscpyctl wifi pair`): ");
        let _ = std::io::stdout().flush();

        let code = match read_secret_line() {
            SecretRead::Line(line) => line,
            SecretRead::Aborted => {
                // Ctrl-C: say so and leave, rather than pretending the prompt was
                // answered. The caller turns this into the original pairing error.
                println!("\nCancelled.");
                return None;
            }
            SecretRead::Eof => {
                println!();
                return None;
            }
        };

        if code.is_empty() {
            return None; // a bare Enter means "give up", don't burn an attempt
        }
        if !pairing::looks_valid(&code) {
            if attempt < 3 {
                println!(
                    "That is too short to be a pairing code. Try again, or press Enter to skip."
                );
            }
            continue;
        }
        return Some(code);
    }
    None
}

enum SecretRead {
    Line(String),
    Aborted,
    Eof,
}

/// Read one line with echo off.
///
/// Uses `read` directly instead of `std::io::BufRead::read_line` because the std
/// version retries on `EINTR`, so Ctrl-C would be swallowed and the prompt would
/// keep waiting. Here EINTR aborts.
#[cfg(unix)]
fn read_secret_line() -> SecretRead {
    use std::io::Write;

    let fd = libc::STDIN_FILENO;
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    let have_termios = unsafe { libc::tcgetattr(fd, &mut saved) } == 0;

    if have_termios {
        let mut raw = saved;
        raw.c_lflag &= !(libc::ECHO | libc::ECHONL);
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) };
    }

    let mut line = String::new();
    let mut buf = [0u8; 1];
    let outcome = loop {
        // Wait for a byte, but wake up often enough to notice Ctrl-C. A plain
        // blocking read would never return: the SIGINT handler is installed with
        // SA_RESTART, so the kernel restarts the read instead of failing it.
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, 100) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                if PROMPT_CANCEL.load(std::sync::atomic::Ordering::Relaxed) {
                    break SecretRead::Aborted;
                }
                continue;
            }
            break SecretRead::Eof;
        }
        if PROMPT_CANCEL.load(std::sync::atomic::Ordering::Relaxed) {
            break SecretRead::Aborted;
        }
        if ready == 0 {
            continue; // timeout, nothing typed yet
        }
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, 1) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                if PROMPT_CANCEL.load(std::sync::atomic::Ordering::Relaxed) {
                    break SecretRead::Aborted;
                }
                continue;
            }
            break SecretRead::Eof;
        }
        if n == 0 {
            break SecretRead::Eof;
        }
        match buf[0] {
            b'\n' => break SecretRead::Line(line.trim().to_string()),
            b'\r' => {}                     // CRLF from a pasted line
            3 => break SecretRead::Aborted, // Ctrl-C delivered as a byte
            127 | 8 => {
                // Backspace: keep the buffer and the display in step. Without this
                // the `*`s would drift from what is actually being read.
                if line.pop().is_some() {
                    print!("\u{8} \u{8}");
                    let _ = std::io::stdout().flush();
                }
            }
            byte => {
                // Enough for any code; the validator caps it anyway.
                if line.len() < 256 {
                    line.push(byte as char);
                    print!("*");
                    let _ = std::io::stdout().flush();
                }
            }
        }
    };

    if have_termios {
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &saved) };
    }
    println!();
    outcome
}

#[cfg(not(unix))]
fn read_secret_line() -> SecretRead {
    use std::io::BufRead;
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) => SecretRead::Eof,
        Ok(_) => SecretRead::Line(line.trim().to_string()),
        Err(_) => SecretRead::Eof,
    }
}

/// The handshake plus the friendly failure text the reconnect loop prints.
///
/// On a Wi-Fi rejection this offers to take the code on the terminal and retries
/// with it, so a rotated code doesn't force a trip to the phone. A retry needs a
/// fresh TCP connection because the daemon closes the rejected one, so this takes
/// `&mut Target` and reconnects itself; the caller's stream is dead afterwards,
/// which is signalled with `RetryWithNewConnection`.
pub fn handshake(
    stream: &mut TcpStream,
    target: &mut Target,
    host_version: &str,
) -> Result<protocol::HelloAck> {
    match handshake_once(stream, target, host_version) {
        Ok(ack) => Ok(ack),
        Err(e) if is_pairing_rejection(&e, target) => {
            // The phone refused. Ask for a code; if we get one, reconnect and try
            // it. A refusal with no prompt available falls through to the original
            // error, which already carries the instructions.
            let Some(code) = prompt_for_pairing_code() else {
                return Err(e);
            };
            // Only success matters here; the caller reconnects and gets its own ack.
            retry_with_code(target, &code, host_version)?;
            target.pairing_code = Some(code.clone());
            target.code_from_store = false;
            target.remember_pairing_code(&code);
            Err(anyhow::Error::new(RetryWithNewConnection))
        }
        Err(e) => Err(e),
    }
}

/// Marker error: the pairing code was accepted, but on a different connection than
/// the caller holds, so the session has to be started again.
///
/// Carries no data on purpose: the caller reconnects and handshakes again, and the
/// ack from the throwaway connection would describe a stream that no longer exists.
#[derive(Debug)]
pub struct RetryWithNewConnection;

impl std::fmt::Display for RetryWithNewConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "pairing code accepted, reconnecting")
    }
}

impl std::error::Error for RetryWithNewConnection {}

/// True when the daemon refused specifically because of the pairing code, on a
/// transport that has one.
fn is_pairing_rejection(e: &anyhow::Error, target: &Target) -> bool {
    target.transport == Transport::Wifi
        && e.chain().any(|cause| {
            matches!(
                cause.downcast_ref::<protocol::ProtocolError>(),
                Some(protocol::ProtocolError::Daemon { code, .. }) if code == "PAIRING_REQUIRED"
            )
        })
}

/// Open a new connection with `code` and complete the handshake.
fn retry_with_code(target: &Target, code: &str, host_version: &str) -> Result<protocol::HelloAck> {
    let (forward, mut stream) = target
        .establish(protocol::DEFAULT_PORT)
        .context("couldn't reopen the connection to try the new pairing code")?;
    stream.set_nodelay(true).ok();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(8)))
        .ok();
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(8)))
        .ok();
    let result = protocol::handshake(&mut stream, host_version, Some(code));
    drop(forward);
    result.map_err(anyhow::Error::new)
}

fn handshake_once(
    stream: &mut TcpStream,
    target: &Target,
    host_version: &str,
) -> Result<protocol::HelloAck> {
    match protocol::handshake(stream, host_version, target.pairing_code()) {
        Ok(ack) => {
            // The daemon accepted us, so this code is the right one. Saving it
            // here (and not on input) keeps a typo from clobbering a good code.
            if let Some(code) = target.pairing_code() {
                target.remember_pairing_code(code);
            }
            Ok(ack)
        }
        Err(protocol::ProtocolError::Daemon { code, message })
            if code == "PAIRING_REQUIRED" && target.transport == Transport::Wifi =>
        {
            // A remembered code the phone no longer accepts has been rotated
            // there, so drop it and the next launch asks cleanly. A code the
            // user typed this run is just wrong (or for another phone): leave
            // whatever is saved alone.
            if target.code_from_store {
                pairing::forget(&target.udid);
            }
            // Keep the typed error rather than flattening it into a string: the
            // reconnect loop reads the error code to tell a permanent failure from a
            // transient one, so a wrong code stops instead of retrying forever.
            Err(anyhow::Error::new(protocol::ProtocolError::Daemon {
                code,
                message: format!("{message}\n\n{PAIRING_REQUIRED_HINT}"),
            }))
        }
        Err(e) => Err(anyhow::Error::new(e)),
    }
}

/// Show every device ioscpy could talk to, USB first, then Wi-Fi.
pub fn list_all() -> Result<()> {
    let devices = device::list_devices()?;
    let network = wifi::browse(2);

    if devices.is_empty() && network.is_empty() {
        println!("No devices attached.");
        return Ok(());
    }

    for d in &devices {
        println!("{}  [USB]", d.summary());
    }
    // Don't repeat a phone that is on both: the USB entry already names it.
    let usb_udids: std::collections::BTreeSet<&str> =
        devices.iter().map(|d| d.udid.as_str()).collect();
    for n in &network {
        if !n.udid.is_empty() && usb_udids.contains(n.udid.as_str()) {
            continue;
        }
        let pairable = if pairing::load(&n.udid).is_some() {
            "paired"
        } else {
            "not paired (pass --code)"
        };
        let where_ = if n.address.is_empty() {
            String::new()
        } else {
            format!("  {}", n.address)
        };
        println!("{}  [Wi-Fi]{where_}  {pairable}", n.udid);
    }
    Ok(())
}
