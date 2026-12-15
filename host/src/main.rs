//! ioscpy: mirror and control a jailbroken iPhone over USB or Wi-Fi.
//!
//! With no arguments it picks the single attached device, sets up the USB link,
//! handshakes with the daemon, and opens the session. `--wifi` (or `--host`)
//! swaps the USB forward for a network one; everything above the transport is
//! identical. Flags only pick a device, pick a transport, or turn on diagnostics.

mod cli;
mod clipboard;
mod config;
mod device;
mod h264;
mod health;
mod input;
mod installer;
mod keyboard;
mod logging;
mod mouse;
mod pairing;
mod platform;
mod protocol;
mod record;
mod sidebar;
mod transport;
mod update;
mod usbmux;
mod video;
#[cfg(all(unix, not(target_os = "macos")))]
mod wayland_compat;
mod wifi;
mod window;

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::cli::Cli;

const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    let cli = Cli::parse_args();
    logging::set_debug(cli.debug);

    // Must run before any thread is spawned or window/clipboard is created:
    // it may unset WAYLAND_DISPLAY for this process (issue #4).
    #[cfg(all(unix, not(target_os = "macos")))]
    wayland_compat::apply_decoration_workaround(cli.wayland);

    if let Err(e) = run(&cli) {
        eprintln!("ioscpy: error: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: &Cli) -> Result<()> {
    if cli.list {
        return cmd_list();
    }
    if let Some(mode) = cli.wifi_mode.clone() {
        return cmd_wifi_mode(cli, &mode);
    }
    cmd_connect(cli)
}

/// `--wifi-mode on|off`: flip the phone's network listener over the loopback
/// socket, which in practice means the cable.
///
/// It always takes the USB path even when the Wi-Fi flags are set: asking a host
/// that may only be reachable *because* the listener is open to close that same
/// listener is a good way to lose the phone mid-toggle.
fn cmd_wifi_mode(cli: &Cli, mode: &str) -> Result<()> {
    let enable = match mode.trim().to_ascii_lowercase().as_str() {
        "on" | "enable" | "true" | "1" => true,
        "off" | "disable" | "false" | "0" => false,
        other => bail!("--wifi-mode takes `on` or `off`, not `{other}`"),
    };

    // Force the USB path regardless of the Wi-Fi flags.
    let mut usb_cli = cli.clone();
    usb_cli.wifi = false;
    usb_cli.host = None;
    usb_cli.wifi_mode = None;
    if usb_cli.addr.is_some() {
        // --addr is the raw go-directly-to-a-socket escape hatch (a forward the
        // user set up by hand, an SSH tunnel, a test daemon). It is still a
        // loopback connection to ioscpyd, which is all this command needs, and
        // refusing it would only make the toggle untestable without a cable.
        info!("sending the Wi-Fi change over --addr");
    }

    // With --addr there is no device to resolve: the socket is the whole story.
    // Mutable so a rejected pairing code can be replaced by one typed in.
    let mut target = if usb_cli.addr.is_some() {
        None
    } else {
        Some(transport::Target::resolve(&usb_cli)?)
    };
    let port = cli.port.unwrap_or(protocol::DEFAULT_PORT);
    let mut forward: Option<transport::Forward> = None;
    let mut stream = establish(&usb_cli, port, target.as_ref(), &mut forward)?;
    stream.set_read_timeout(Some(Duration::from_secs(8))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(8))).ok();

    // The handshake already refuses a daemon whose protocol version differs
    // (protocol::read_frame rejects it before we get here), so reaching this point
    // means the daemon understands WIFI_MODE.
    let _ack = handshake(&mut stream, target.as_mut())?;

    protocol::write_frame(
        &mut stream,
        protocol::MessageType::WifiMode,
        protocol::CHANNEL_CONTROL,
        0,
        &[enable as u8],
    )?;

    // Wait for the daemon's ack (a LOG line) or an error.
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        let frame = match protocol::read_frame(&mut stream) {
            Ok(f) => f,
            Err(e) => bail!("the phone didn't confirm the change: {e}"),
        };
        match frame.message_type() {
            Some(protocol::MessageType::Log) => {
                if let Ok(log) = serde_json::from_slice::<protocol::LogMessage>(&frame.payload) {
                    println!("{}", log.message);
                }
                if enable {
                    println!("Wi-Fi is on for this phone.");
                    println!(
                        "Start a session with `ioscpy --wifi`; pair with the code from \
`ioscpyctl wifi pair` on the device."
                    );
                } else {
                    println!("Wi-Fi is off for this phone; USB still works.");
                }
                return Ok(());
            }
            Some(protocol::MessageType::Error) => {
                if let Ok(e) = serde_json::from_slice::<protocol::DaemonError>(&frame.payload) {
                    bail!("the phone refused the change: {}", e.message);
                }
                bail!("the phone refused the change");
            }
            _ => continue,
        }
    }
    bail!("the phone didn't confirm the change in time")
}

/// Print attached devices, one per line.
fn cmd_list() -> Result<()> {
    transport::list_all()
}

/// Default flow: open the device window and keep it live. All the networking runs
/// on a background thread since the window has to own the main thread.
fn cmd_connect(cli: &Cli) -> Result<()> {
    // Show a one line notice if a newer release is out, then kick off the
    // background refresh for next time. Opt out with IOSCPY_NO_UPDATE_CHECK.
    if std::env::var_os("IOSCPY_NO_UPDATE_CHECK").is_none() {
        if let Some(notice) = update::pending_notice(HOST_VERSION) {
            println!("{notice}");
        }
        update::refresh_in_background();
    }

    let banner = format!("ioscpy v{HOST_VERSION} - lautarovculic.com");
    println!("{banner}");

    let port = cli.port.unwrap_or(protocol::DEFAULT_PORT);

    if cli.debug {
        print_debug_header(cli);
    }

    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        let _ = ctrlc::set_handler(move || {
            stop.store(true, Ordering::Relaxed);
            // The pairing prompt is a blocking read in the middle of the run; it
            // can only see Ctrl-C through this flag (see transport::PROMPT_CANCEL).
            transport::PROMPT_CANCEL.store(true, Ordering::Relaxed);
        });
    }

    // Handshake-only diagnostic path, no window.
    if cli.handshake_only {
        return run_connection_loop(
            cli,
            port,
            &stop,
            None,
            #[cfg(target_os = "macos")]
            None,
            None,
            None,
        );
    }

    // Grab one frame for testing the stream path.
    if let Some(path) = cli.snapshot.clone() {
        return cmd_snapshot(cli, port, &path);
    }

    // Throughput measurement.
    if let Some(secs) = cli.bench {
        return cmd_bench(cli, port, secs);
    }

    // System-action test.
    if let Some(code) = cli.action {
        return cmd_action(cli, port, code);
    }

    // Run the real session loop headless for a while.
    if let Some(secs) = cli.soak {
        let stop = Arc::new(AtomicBool::new(false));
        {
            let stop = stop.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(secs));
                stop.store(true, Ordering::Relaxed);
            });
        }
        println!("soak: running the streaming session for {secs}s, watching for reconnects…");
        let slot = window::new_frame_slot();
        return run_connection_loop(
            cli,
            port,
            &stop,
            Some(slot),
            #[cfg(target_os = "macos")]
            None,
            None,
            None,
        );
    }

    // Set the Dock icon on the main thread before the window opens, otherwise the
    // default executable icon flashes for a moment.
    window::set_app_icon();

    // The window takes the GPU path: frames stay on the surface and the renderer
    // samples them directly, which is where the CPU cost used to go. The bytes
    // slot stays empty here; it is what --record and --snapshot feed.
    #[cfg(target_os = "macos")]
    let surface_slot = window::new_surface_slot();
    let slot = window::new_frame_slot();
    let (input_tx, input_rx) = mpsc::channel::<input::InputFrame>();
    // iPhone to Mac clipboard text goes from the net thread to the window thread,
    // which owns the pasteboard (and the main thread).
    let (clip_in_tx, clip_in_rx) = mpsc::channel::<String>();
    let net_slot = slot.clone();
    #[cfg(target_os = "macos")]
    let net_surface = surface_slot.clone();
    let net_stop = stop.clone();
    let net_cli = cli.clone();
    let net = thread::spawn(move || {
        if let Err(e) = run_connection_loop(
            &net_cli,
            port,
            &net_stop,
            Some(net_slot),
            #[cfg(target_os = "macos")]
            Some(net_surface),
            Some(input_rx),
            Some(clip_in_tx),
        ) {
            eprintln!("ioscpy: error: {e:#}");
        }
        net_stop.store(true, Ordering::Relaxed);
    });

    let window_title = format!("ioscpy v{HOST_VERSION}");
    #[cfg(target_os = "macos")]
    let result = window::run_window(
        &window_title,
        surface_slot,
        stop.clone(),
        input_tx,
        clip_in_rx,
    );
    #[cfg(not(target_os = "macos"))]
    let result = window::run_window(&window_title, slot, stop.clone(), input_tx, clip_in_rx);
    stop.store(true, Ordering::Relaxed);
    let _ = net.join();
    result
}

/// Connect, handshake, run the session, and reconnect on drops until `stop` is set.
/// With a frame sink the session streams video; without one it just holds the
/// control channel. The `--handshake-only` path returns right after the handshake.
#[allow(clippy::too_many_arguments)]
fn run_connection_loop(
    cli: &Cli,
    port: u16,
    stop: &Arc<AtomicBool>,
    frame_sink: Option<window::FrameSlot>,
    #[cfg(target_os = "macos")] surface_sink: Option<window::SurfaceSlot>,
    input_rx: Option<mpsc::Receiver<input::InputFrame>>,
    clip_in: Option<mpsc::Sender<String>>,
) -> Result<()> {
    // Resolve the device and transport once. A reconnect then reuses the same
    // target instead of re-browsing for the phone (and, over Wi-Fi, instead of
    // asking for the pairing code again).
    let mut target = match (&cli.addr, transport::Target::resolve(cli)) {
        (Some(_), _) => None, // --addr talks to a socket, no device is involved
        (None, Ok(t)) => Some(t),
        (None, Err(e)) => return Err(e),
    };
    if let Some(t) = &target {
        info!("connecting over {}, {}", t.transport.name(), t.udid);
    }

    let mut first = true;
    // Counts the files a single `--record` run has written, so a reconnect picks
    // up in a new file instead of overwriting the one the dropped session left.
    let mut record_session = 0usize;
    while !stop.load(Ordering::Relaxed) {
        // The forward has to outlive the session, so keep it in scope here.
        let mut forward: Option<transport::Forward> = None;

        let mut stream = match establish(cli, port, target.as_ref(), &mut forward) {
            Ok(s) => s,
            Err(e) => {
                if cli.addr.is_some() {
                    return Err(e);
                }
                warn!("{e:#}");
                if !reconnect_wait(stop) {
                    break;
                }
                continue;
            }
        };

        stream.set_nodelay(true).ok();
        // Time-bound the handshake so a daemon that accepts but never answers
        // errors out instead of hanging. The session loop drops the read timeout after.
        stream.set_read_timeout(Some(Duration::from_secs(8))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(8))).ok();

        let ack = match handshake(&mut stream, target.as_mut()) {
            Ok(ack) => ack,
            // A code typed in at the prompt was accepted, but on the connection
            // the prompt opened, not this one. Reconnect and go straight back
            // through the handshake, which now presents the code it just saved.
            Err(e)
                if e.downcast_ref::<transport::RetryWithNewConnection>()
                    .is_some() =>
            {
                info!("pairing code accepted, reconnecting");
                continue;
            }
            Err(e) => {
                // A handshake that was refused cannot succeed on a retry: the
                // pairing code is wrong, or the two sides speak different
                // protocols. Looping would just hide the explanation behind
                // repeated warnings.
                //
                // Ctrl-C during the pairing prompt means "stop", so it ends the run
                // too. Without this the loop would print the error and ask again,
                // which is the opposite of what cancelling asked for.
                if cli.addr.is_some()
                    || is_permanent_handshake_failure(&e)
                    || transport::PROMPT_CANCEL.load(Ordering::Relaxed)
                {
                    return Err(e);
                }
                warn!("{e:#}");
                if !reconnect_wait(stop) {
                    break;
                }
                continue;
            }
        };

        check_versions(&ack)?;
        if first {
            if let Some(notice) = update::phone_behind_notice(&ack.daemon_version, HOST_VERSION) {
                println!("{notice}");
            }
        }
        if first || cli.debug {
            health::print_capabilities(&ack);
        }
        if frame_sink.is_some() && ack.capabilities.stream_backends.is_empty() {
            warn!("the phone side isn't fully up yet, so the screen might not show. Respring the phone (or reinstall ioscpy from Sileo) and reconnect.");
        }

        // Recording needs the H.264 stream: the MP4 track is that stream muxed
        // as-is, and no player takes the MJPEG fallback inside an MP4. So
        // `--record` overrides `--mjpeg` and requires the device to offer H.264.
        let record_path = cli
            .record
            .as_ref()
            .map(|base| recording_path(Path::new(base), record_session));
        if record_path.is_some() {
            record_session += 1;
        }
        let have_h264 = ack.capabilities.stream_backends.iter().any(|b| b == "h264");
        if record_path.is_some() && !have_h264 {
            bail!("--record needs the device's H.264 stream, but this daemon only offers MJPEG");
        }
        if record_path.is_some() && cli.mjpeg && first {
            warn!("--mjpeg is ignored while recording: an MP4 track needs the H.264 stream");
        }
        first = false;

        if cli.handshake_only {
            return Ok(());
        }

        if frame_sink.is_some() {
            info!("session live. Close the window or press Ctrl-C to quit");
        } else {
            info!("session live. Press Ctrl-C to quit");
        }

        // Use H.264 when the device offers it and the user didn't force MJPEG.
        // The daemon also falls back to MJPEG if it can't honor the request.
        let codec = if have_h264 && (!cli.mjpeg || record_path.is_some()) {
            protocol::VIDEO_CODEC_H264
        } else {
            protocol::VIDEO_CODEC_MJPEG
        };

        // Only hide the device keyboard if asked and the tweak can do it.
        let suppress_keyboard = cli.no_keyboard && ack.capabilities.keyboard;

        match health::run_session(
            stream,
            stop.clone(),
            frame_sink.clone(),
            #[cfg(target_os = "macos")]
            surface_sink.clone(),
            input_rx.as_ref(),
            clip_in.as_ref(),
            codec,
            cli.bitrate.unwrap_or(0),
            suppress_keyboard,
            record_path,
        )? {
            health::SessionEnd::Quit => break,
            health::SessionEnd::Lost => {
                warn!("connection lost, reconnecting…");
                if !reconnect_wait(stop) {
                    break;
                }
            }
        }
    }

    Ok(())
}

/// Where the given recording session writes. The first session uses the path the
/// user asked for; later ones (after a reconnect) get a `-2`, `-3`, … suffix so
/// a dropped link can't clobber video that is already on disk.
fn recording_path(base: &Path, session: usize) -> PathBuf {
    if session == 0 {
        return base.to_path_buf();
    }
    let stem = base
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ioscpy".to_string());
    let name = match base.extension().map(|e| e.to_string_lossy().into_owned()) {
        Some(ext) => format!("{stem}-{}.{ext}", session + 1),
        None => format!("{stem}-{}", session + 1),
    };
    base.with_file_name(name)
}

/// Connect, stream, save the first frame's JPEG to `path`, then exit.
fn cmd_snapshot(cli: &Cli, port: u16, path: &str) -> Result<()> {
    let mut forward: Option<transport::Forward> = None;
    let mut target = transport_target(cli)?;
    let mut stream = establish(cli, port, target.as_ref(), &mut forward)?;
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(Duration::from_secs(15))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(8))).ok();

    let ack = handshake(&mut stream, target.as_mut())?;
    health::print_capabilities(&ack);
    if ack.capabilities.stream_backends.is_empty() {
        warn!("the phone side isn't fully up yet, so the screen might not show. Respring the phone (or reinstall ioscpy from Sileo) and reconnect.");
    }

    // Always ask for MJPEG: a snapshot is a file, and a JPEG is what a file can
    // hold. Requesting H.264 here (as an empty payload used to do) handed the loop
    // an H.264 frame that isn't a valid image, so the "saved" file was unopenable.
    protocol::write_frame(
        &mut stream,
        protocol::MessageType::StartStream,
        protocol::CHANNEL_CONTROL,
        0,
        &[protocol::VIDEO_CODEC_MJPEG, 0, 0],
    )?;

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if Instant::now() > deadline {
            bail!("no video frame within 15s (is the tweak streaming and the screen on?)");
        }
        let frame = protocol::read_frame(&mut stream)?;
        if frame.message_type() == Some(protocol::MessageType::VideoFrame) {
            if let Some((w, h, flags, data)) = protocol::parse_video_payload(&frame.payload) {
                if flags & protocol::VIDEO_FLAG_H264 != 0 {
                    // The daemon answered with H.264 anyway (it honors the codec
                    // byte, but don't trust it blindly): a screenshot has to be an
                    // image, so keep reading rather than writing a broken file.
                    continue;
                }
                let jpeg = data;
                std::fs::write(path, jpeg).with_context(|| format!("could not write {path}"))?;
                println!("saved {w}x{h} frame ({} bytes) to {path}", jpeg.len());
                let _ = protocol::write_frame(
                    &mut stream,
                    protocol::MessageType::StopStream,
                    protocol::CHANNEL_CONTROL,
                    0,
                    &[],
                );
                return Ok(());
            }
        }
    }
}

/// Stream for `secs` seconds with no window and print the numbers.
fn cmd_bench(cli: &Cli, port: u16, secs: u64) -> Result<()> {
    let mut forward: Option<transport::Forward> = None;
    let mut target = transport_target(cli)?;
    let mut stream = establish(cli, port, target.as_ref(), &mut forward)?;
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();

    let ack = handshake(&mut stream, target.as_mut())?;
    if ack.capabilities.stream_backends.is_empty() {
        warn!("the phone side isn't fully up yet, so the screen might not show. Respring the phone (or reinstall ioscpy from Sileo) and reconnect.");
    }
    let codec = if !cli.mjpeg && ack.capabilities.stream_backends.iter().any(|b| b == "h264") {
        protocol::VIDEO_CODEC_H264
    } else {
        protocol::VIDEO_CODEC_MJPEG
    };
    println!(
        "bench: requesting {} stream",
        if codec == protocol::VIDEO_CODEC_H264 {
            "h264"
        } else {
            "mjpeg"
        }
    );
    protocol::write_frame(
        &mut stream,
        protocol::MessageType::StartStream,
        protocol::CHANNEL_CONTROL,
        0,
        &[codec],
    )?;
    // Ask for a keyframe so H.264 decodes from the first frame.
    let _ = protocol::write_frame(
        &mut stream,
        protocol::MessageType::RequestKeyframe,
        protocol::CHANNEL_CONTROL,
        0,
        &[],
    );

    let start = Instant::now();
    let window = Duration::from_secs(secs);
    let (mut frames, mut bytes, mut decoded, mut h264_frames, mut keyframes) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut decode_total = Duration::ZERO;
    let mut read_total = Duration::ZERO;
    let (mut w, mut h) = (0u32, 0u32);
    let mut h264_dec: Option<h264::H264Decoder> = None;

    while start.elapsed() < window {
        let rt = Instant::now();
        let frame = protocol::read_frame(&mut stream)?;
        read_total += rt.elapsed();
        if frame.message_type() == Some(protocol::MessageType::VideoFrame) {
            if let Some((fw, fh, flags, data)) = protocol::parse_video_payload(&frame.payload) {
                frames += 1;
                bytes += data.len() as u64;
                (w, h) = (fw, fh);
                if flags & protocol::VIDEO_FLAG_H264 != 0 {
                    h264_frames += 1;
                    if flags & protocol::VIDEO_FLAG_KEYFRAME != 0 {
                        keyframes += 1;
                    }
                    // Run the real VideoToolbox decode so we exercise the whole
                    // pipeline, and time it.
                    if h264_dec.is_none() {
                        h264_dec = h264::H264Decoder::new();
                    }
                    if let Some(d) = h264_dec.as_mut() {
                        let t = Instant::now();
                        if let h264::Decoded::Frame(f) = d.decode(data) {
                            decode_total += t.elapsed();
                            decoded += 1;
                            (w, h) = (f.width as u32, f.height as u32);
                        }
                    }
                } else {
                    // MJPEG frame: decode to check it's valid and time it.
                    let t = Instant::now();
                    if video::decode_jpeg(data).is_some() {
                        decode_total += t.elapsed();
                        decoded += 1;
                    }
                }
            }
        }
    }
    let _ = protocol::write_frame(
        &mut stream,
        protocol::MessageType::StopStream,
        protocol::CHANNEL_CONTROL,
        0,
        &[],
    );

    let elapsed = start.elapsed().as_secs_f64();
    let n = frames.max(1) as f64;
    let kind = if h264_frames > 0 { "h264" } else { "mjpeg" };
    println!(
        "bench: {frames} {kind} frames in {elapsed:.1}s = {:.1} fps",
        frames as f64 / elapsed
    );
    println!(
        "  {w}x{h}, avg {:.1} KB/frame, ~{:.2} MB/s over the wire",
        bytes as f64 / n / 1024.0,
        bytes as f64 / elapsed / 1024.0 / 1024.0
    );
    if h264_frames > 0 {
        println!("  h264: {h264_frames} frames, {keyframes} keyframes");
    }
    if decoded > 0 {
        println!(
            "  read {:.1} ms/frame, host decode {:.1} ms/frame",
            read_total.as_secs_f64() * 1000.0 / n,
            decode_total.as_secs_f64() * 1000.0 / decoded as f64
        );
    }
    Ok(())
}

/// Send one system action and report whether the stream survives it.
fn cmd_action(cli: &Cli, port: u16, code: u16) -> Result<()> {
    let mut forward: Option<transport::Forward> = None;
    let mut target = transport_target(cli)?;
    let mut stream = establish(cli, port, target.as_ref(), &mut forward)?;
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(Duration::from_secs(6))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(6))).ok();

    let ack = handshake(&mut stream, target.as_mut())?;
    println!("input backends: {:?}", ack.capabilities.input_backends);
    protocol::write_frame(
        &mut stream,
        protocol::MessageType::StartStream,
        protocol::CHANNEL_CONTROL,
        0,
        &[],
    )?;

    // Warm up: count frames for about 2s.
    let mut before = 0u32;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(2) {
        let f = protocol::read_frame(&mut stream)?;
        if f.message_type() == Some(protocol::MessageType::VideoFrame) {
            before += 1;
        }
    }
    println!("frames in 2s before action: {before}");

    println!("sending SYSTEM_ACTION {code}");
    protocol::write_frame(
        &mut stream,
        protocol::MessageType::SystemAction,
        protocol::CHANNEL_CONTROL,
        1,
        &code.to_be_bytes(),
    )?;

    // Watch for about 6s: does the stream keep flowing or drop?
    let mut after = 0u32;
    let t1 = Instant::now();
    while t1.elapsed() < Duration::from_secs(6) {
        match protocol::read_frame(&mut stream) {
            Ok(f) => {
                if f.message_type() == Some(protocol::MessageType::VideoFrame) {
                    after += 1;
                }
            }
            Err(e) => {
                println!(
                    "!! connection DROPPED {:.1}s after action: {e}",
                    t1.elapsed().as_secs_f32()
                );
                return Ok(());
            }
        }
    }
    println!("connection survived; frames in 6s after action: {after}");
    Ok(())
}

/// Resolve the device/transport for the one-shot diagnostic commands, which park
/// the target on the stack rather than keeping it across reconnects.
fn transport_target(cli: &Cli) -> Result<Option<transport::Target>> {
    if cli.addr.is_some() {
        return Ok(None);
    }
    transport::Target::resolve(cli).map(Some)
}

/// Open the transport for one connection attempt. Stashes the forward in
/// `forward_slot` so the caller can keep it alive for the session.
fn establish(
    cli: &Cli,
    port: u16,
    target: Option<&transport::Target>,
    forward_slot: &mut Option<transport::Forward>,
) -> Result<TcpStream> {
    if let Some(addr) = &cli.addr {
        info!("connecting directly to {addr}");
        return TcpStream::connect(addr).with_context(|| format!("could not connect to {addr}"));
    }

    let target = target.context("no device to connect to")?;
    let (forward, stream) = target.establish(port)?;
    *forward_slot = Some(forward);
    Ok(stream)
}

/// Handshake, presenting the Wi-Fi pairing code when the transport needs one.
fn handshake(
    stream: &mut TcpStream,
    target: Option<&mut transport::Target>,
) -> Result<protocol::HelloAck> {
    match target {
        Some(target) => transport::handshake(stream, target, HOST_VERSION),
        None => protocol::handshake(stream, HOST_VERSION, None).map_err(anyhow::Error::new),
    }
}

/// Whether a handshake failure will reproduce identically on the next attempt.
///
/// Matched on the daemon's error code, not on message text: the text is translated,
/// so string matching would silently stop working in another language.
fn is_permanent_handshake_failure(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<protocol::ProtocolError>(),
            Some(protocol::ProtocolError::Daemon { code, .. })
                if code == "PAIRING_REQUIRED" || code == "BAD_TOKEN"
                    || code == "BAD_HANDSHAKE"
        )
    }) || e.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<protocol::ProtocolError>(),
            Some(protocol::ProtocolError::BadVersion(_))
        )
    })
}

/// The protocol version must match. A different build version is just noted under
/// `--debug`.
fn check_versions(ack: &protocol::HelloAck) -> Result<()> {
    if ack.protocol_version != protocol::PROTOCOL_VERSION {
        bail!(
            "the Mac and the phone are running different ioscpy versions (Mac speaks v{}, phone speaks v{}). \
             Update both: run `brew upgrade ioscpy` here, and update ioscpy from your Sileo or Zebra repo on the phone.",
            protocol::PROTOCOL_VERSION,
            ack.protocol_version
        );
    }
    if ack.daemon_version != HOST_VERSION {
        debug!(
            "version note: host {HOST_VERSION}, daemon {}",
            ack.daemon_version
        );
    }
    Ok(())
}

/// Short pause between reconnect attempts, interruptible with Ctrl-C. Returns false
/// if the user asked to quit during the wait.
fn reconnect_wait(stop: &Arc<AtomicBool>) -> bool {
    for _ in 0..15 {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
    !stop.load(Ordering::Relaxed)
}

/// Diagnostics header for `--debug`.
fn print_debug_header(cli: &Cli) {
    eprintln!("ioscpy {HOST_VERSION}");
    eprintln!("os     {}", platform::os_version());
    let transport = match (&cli.addr, cli.wifi || cli.host.is_some()) {
        (Some(addr), _) => format!("direct to {addr}"),
        (None, true) => "Wi-Fi".to_string(),
        (None, false) => "USB".to_string(),
    };
    eprintln!("link   {transport}");
    eprintln!(
        "target {}",
        cli.addr
            .clone()
            .or_else(|| cli.host.clone())
            .or_else(|| cli.device.clone())
            .unwrap_or_else(|| "auto (single attached device)".to_string())
    );
}
