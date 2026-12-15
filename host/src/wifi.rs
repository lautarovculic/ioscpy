//! Wi-Fi transport: reach the iPhone over the network instead of the cable.
//!
//! Two things make this different from the USB path:
//!
//! * **Discovery.** There is no `idevice_id -l` equivalent that lists network
//!   devices on every platform, so the phone is found either by the address the
//!   user gave (`--host`) or by the Bonjour record iOS publishes
//!   (`_apple-mobdev2._tcp`). The record's instance name carries the UDID and the
//!   MAC, which is enough to show something useful before connecting.
//! * **Pairing.** The daemon only answers a network peer that presents its
//!   pairing code, so the code is part of the session, not an afterthought.
//!
//! The tunnel itself is still `iproxy -n`, the same forwarder the USB path uses:
//! it speaks the usbmux protocol to the local network mux (usbmuxd on macOS,
//! netmuxd elsewhere) and picks the device's IPv6 listener. Driving the mux
//! directly would mean shipping a usbmux client for no gain.

use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

/// A live network port forward from a local TCP port to a device port over Wi-Fi.
pub struct WifiForward {
    child: Child,
    pub local_port: u16,
}

impl WifiForward {
    /// Spawn `iproxy -n` for `udid` and wait until the local port accepts.
    ///
    /// `iproxy -n` needs the device to be visible to the network mux. That is a
    /// different condition from "the phone is on the same Wi-Fi as this Mac", and
    /// the error says so, because it is the step people get stuck on.
    pub fn start(udid: &str, device_port: u16) -> Result<Self> {
        let mut last_err = None;
        for attempt in 1..=3 {
            match Self::start_once(udid, device_port) {
                Ok(forward) => return Ok(forward),
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 3 {
                        sleep(Duration::from_millis(200));
                    }
                }
            }
        }
        Err(last_err.expect("retry loop ran at least once"))
    }

    fn start_once(udid: &str, device_port: u16) -> Result<Self> {
        let local_port = free_local_port()?;
        let pair = format!("{local_port}:{device_port}");

        let iproxy = crate::platform::tool_path("iproxy")
            .ok_or_else(|| anyhow::anyhow!("{}", crate::platform::missing_tools_hint()))?;
        let mut child = Command::new(&iproxy)
            .arg(&pair)
            .arg("-u")
            .arg(udid)
            .arg("-n") // network device, the Wi-Fi counterpart of -l
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| {
                format!(
                    "couldn't start the Wi-Fi link. {}",
                    crate::platform::missing_tools_hint()
                )
            })?;

        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                // iproxy exits immediately when the network mux can't see the
                // device, which is by far the most common failure here. Its
                // stderr is the only place that says why.
                let mut why = String::new();
                if let Some(mut err) = child.stderr.take() {
                    use std::io::Read;
                    let _ = err.read_to_string(&mut why);
                }
                let why = why.trim();
                let hint = if why.is_empty() {
                    String::new()
                } else {
                    format!("\n  iproxy: {why}")
                };
                bail!(
                    "the iPhone isn't reachable over Wi-Fi ({status}).{hint}\n\
                     The phone has to be on the same network, unlocked, and Wi-Fi has to be \
                     on for ioscpy on the device (`ioscpyctl wifi on` over SSH). \
                     On Linux and Windows the network mux (netmuxd) also has to be installed \
                     and running, and the phone has to be paired with it over the network."
                );
            }
            if TcpStream::connect(("127.0.0.1", local_port)).is_ok() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                bail!(
                    "couldn't reach the iPhone over Wi-Fi. Check that the phone is on the same \
                     network and unlocked, and that `--host` points at it."
                );
            }
            sleep(Duration::from_millis(100));
        }

        Ok(Self { child, local_port })
    }

    /// Open a new connection to the device through the forward.
    pub fn connect(&self) -> Result<TcpStream> {
        let s = TcpStream::connect(("127.0.0.1", self.local_port))
            .with_context(|| format!("connect 127.0.0.1:{}", self.local_port))?;
        s.set_nodelay(true).ok();
        Ok(s)
    }
}

impl Drop for WifiForward {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Get a free loopback port by binding to port 0 and reading it back.
fn free_local_port() -> Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).context("reserve a local port")?;
    Ok(listener.local_addr()?.port())
}

/// A direct TCP connection to the phone, with no forwarder in between.
///
/// This is what `--host` uses. It only works because the daemon's Wi-Fi listener
/// is dual stack: a plain IPv4 connect to the phone's LAN address lands on the
/// same socket a network mux would reach over IPv6, and the same pairing code
/// gates it. It needs no usbmuxd, no netmuxd, and no `iproxy`, which makes it the
/// simplest path on a machine that has no iOS tooling at all.
pub struct DirectLink {
    address: String,
    port: u16,
}

impl DirectLink {
    pub fn new(address: String, port: u16) -> Self {
        Self { address, port }
    }

    pub fn connect(&self) -> Result<TcpStream> {
        // A bare IPv6 literal needs brackets back on to be a valid socket address.
        let target = if self.address.contains(':') {
            format!("[{}]:{}", self.address, self.port)
        } else {
            format!("{}:{}", self.address, self.port)
        };
        let stream = TcpStream::connect(&target).with_context(|| {
            format!(
                "couldn't reach {target}. Check that ioscpy's Wi-Fi is on for the phone \
                 (`ioscpyctl wifi on`) and that nothing blocks port {} on the network",
                self.port
            )
        })?;
        stream.set_nodelay(true).ok();
        shrink_receive_buffer(&stream);
        Ok(stream)
    }
}

/// Keep the receive buffer small on a streaming socket.
///
/// A mirror has no use for old frames. A 128 KB receive buffer holds a second of
/// compressed video at the bitrates used here, so a consumer that falls behind
/// makes the picture lag instead of dropping anything. Letting the kernel's window
/// stay small forces the sender to wait, which is what keeps latency flat.
fn shrink_receive_buffer(stream: &TcpStream) {
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux"))]
    {
        use std::os::unix::io::AsRawFd;
        extern "C" {
            fn setsockopt(
                fd: i32,
                level: i32,
                name: i32,
                value: *const std::ffi::c_void,
                len: u32,
            ) -> i32;
        }
        // SOL_SOCKET and SO_RCVBUF differ between macOS and Linux.
        #[cfg(target_os = "linux")]
        const SOL_SOCKET: i32 = 1;
        #[cfg(target_os = "linux")]
        const SO_RCVBUF: i32 = 8;
        #[cfg(not(target_os = "linux"))]
        const SOL_SOCKET: i32 = 0xffff;
        #[cfg(not(target_os = "linux"))]
        const SO_RCVBUF: i32 = 0x1002;
        // 32 KB: a few frames, not a second of video.
        let size: i32 = 32 * 1024;
        unsafe {
            setsockopt(
                stream.as_raw_fd(),
                SOL_SOCKET,
                SO_RCVBUF,
                (&size as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            );
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "linux")))]
    {
        let _ = stream;
    }
}

/// One device seen on the network.
#[derive(Debug, Clone)]
pub struct NetworkDevice {
    /// UDID, when the record carried one (it is in the instance name).
    pub udid: String,
    /// Address the device advertises, when the record resolved one.
    pub address: String,
}

/// Find iPhones that are reachable over the network.
///
/// `idevice_id -n` is the authoritative list: it asks the local network mux for
/// the devices it has paired and can see, which is exactly the set `iproxy -n`
/// can forward to. Bonjour browsing is layered on top only to fill in an
/// address for display, and it is strictly optional: when nothing answers, or
/// the helper isn't installed, the device is still listed by UDID.
pub fn browse(seconds: u64) -> Vec<NetworkDevice> {
    let mut found = list_network_udids();

    let addresses = browse_addresses(seconds);
    for device in &mut found {
        if let Some(address) = addresses.get(&device.udid) {
            device.address = address.clone();
        }
    }

    // A Bonjour record whose UDID the mux did not report is still worth showing:
    // it means the phone is on the network but not paired with this host's mux
    // yet, which is the usual first-run state on Linux and Windows.
    for (udid, address) in &addresses {
        if !found.iter().any(|d| &d.udid == udid) {
            found.push(NetworkDevice {
                udid: udid.clone(),
                address: address.clone(),
            });
        }
    }

    found.sort_by(|a, b| a.udid.cmp(&b.udid));
    found.dedup_by(|a, b| a.udid == b.udid);
    found
}

/// `idevice_id -n` -> one entry per device, with no address yet.
fn list_network_udids() -> Vec<NetworkDevice> {
    let Some(exe) = crate::platform::tool_path("idevice_id") else {
        return Vec::new();
    };
    let out = match Command::new(exe).arg("-n").output() {
        Ok(out) if out.status.success() => out,
        _ => return Vec::new(),
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let udid = line.split_whitespace().next()?;
            if udid.is_empty() {
                None
            } else {
                Some(NetworkDevice {
                    udid: udid.to_string(),
                    address: String::new(),
                })
            }
        })
        .collect()
}

fn browse_addresses(seconds: u64) -> std::collections::BTreeMap<String, String> {
    // Both helpers stream forever, so they run on a worker thread and the result
    // is collected after `seconds`. Waiting on the thread would reintroduce the
    // hang, so only its already-parsed output is taken.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let map = imp::browse();
        let _ = tx.send(map);
    });
    rx.recv_timeout(Duration::from_secs(seconds.max(1)))
        .unwrap_or_default()
}

#[cfg(target_os = "macos")]
mod imp {
    use super::parse_instance;
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    /// Read `dns-sd` output until the caller stops listening.
    pub fn browse() -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        let child = Command::new("dns-sd")
            .args(["-B", "_apple-mobdev2._tcp", "local"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            return map;
        };
        if let Some(stdout) = child.stdout.take() {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if !line.contains("_apple-mobdev2._tcp.") || !line.contains(" Add ") {
                    continue;
                }
                if let Some(instance) = line.split_whitespace().last() {
                    if let Some((udid, address)) = parse_instance(instance) {
                        map.insert(udid, address);
                    }
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        map
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use super::parse_instance;
    use std::collections::BTreeMap;
    use std::process::Command;

    /// Resolve once through avahi; it exits on its own with `-t`.
    pub fn browse() -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        let out = Command::new("avahi-browse")
            .args(["-ptr", "_apple-mobdev2._tcp"])
            .output();
        let Ok(out) = out else {
            return map;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            // =;en0;IPv4;<instance>;_apple-mobdev2._tcp;local;host;192.168.1.5;49152;
            let fields: Vec<&str> = line.split(';').collect();
            if fields.len() < 9 || !line.starts_with('=') {
                continue;
            }
            if let Some((udid, _)) = parse_instance(fields[3]) {
                map.insert(udid, fields[8].to_string());
            }
        }
        map
    }
}

#[cfg(not(any(target_os = "macos", unix)))]
mod imp {
    use std::collections::BTreeMap;
    pub fn browse() -> BTreeMap<String, String> {
        BTreeMap::new()
    }
}

/// `<mac>@<ipv6>-supportsRP-<n>` -> (udid, address).
///
/// The instance name carries the UDID (that MAC-shaped prefix is the device's
/// Wi-Fi MAC, which is what the mux keys on) and the address it advertises.
fn parse_instance(instance: &str) -> Option<(String, String)> {
    let without_suffix = instance
        .rsplit_once("-supportsRP-")
        .map(|(head, _)| head)
        .unwrap_or(instance);
    let (udid, address) = without_suffix.split_once('@')?;
    let udid = udid.trim();
    let address = address.trim().trim_end_matches('.');
    if udid.is_empty() || address.is_empty() {
        return None;
    }
    Some((udid.to_string(), address.to_string()))
}

/// Parse what the user gave to `--host`: a bare address, `host:port`, or a
/// bracketed IPv6 literal.
pub fn parse_host(input: &str) -> Result<(String, Option<u16>)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("--host needs an address, e.g. --host 192.168.1.42");
    }
    // [::1]:27183
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((addr, tail)) = rest.split_once(']') {
            let port = tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            if tail.is_empty() || port.is_some() {
                return Ok((addr.to_string(), port));
            }
        }
        bail!("couldn't read `{input}` as a host. Try [::1]:27183");
    }
    // A bare IPv6 literal has several colons and no port.
    if trimmed.matches(':').count() > 1 {
        return Ok((trimmed.to_string(), None));
    }
    match trimmed.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => Ok((
            host.to_string(),
            Some(port.parse().context("--host port isn't a number")?),
        )),
        _ => Ok((trimmed.to_string(), None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bonjour_instance() {
        let (udid, address) =
            parse_instance("80:0c:67:d4:4e:48@fe80::820c:67ff:fed4:4e48-supportsRP-17")
                .expect("instance should parse");
        assert_eq!(udid, "80:0c:67:d4:4e:48");
        assert_eq!(address, "fe80::820c:67ff:fed4:4e48");
    }

    #[test]
    fn rejects_garbage_instance() {
        assert!(parse_instance("nonsense").is_none());
        assert!(parse_instance("@fe80::1").is_none());
        assert!(parse_instance("aa:bb@").is_none());
    }

    #[test]
    fn parses_host_forms() {
        assert_eq!(
            parse_host("192.168.1.42").unwrap(),
            ("192.168.1.42".into(), None)
        );
        assert_eq!(
            parse_host("192.168.1.42:27183").unwrap(),
            ("192.168.1.42".into(), Some(27183))
        );
        assert_eq!(parse_host("fe80::1").unwrap(), ("fe80::1".into(), None));
        assert_eq!(
            parse_host("[fe80::1]:27183").unwrap(),
            ("fe80::1".into(), Some(27183))
        );
        assert!(parse_host("").is_err());
    }
}
