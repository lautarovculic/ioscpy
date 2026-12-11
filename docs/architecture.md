# Architecture

ioscpy consists of two halves connected over a forwarded socket: a host on macOS,
Linux, or Windows, and a set of components on the device. The forward runs over USB
by default, or over the network when Wi-Fi is enabled at both ends.

## Host (macOS, Rust)

The host is a single `ioscpy` binary. It discovers attached devices, manages the USB
forwarding, implements the wire protocol, renders the screen, and forwards input. Its
modules correspond to distinct responsibilities:

- `device`: enumeration and selection of USB devices through libimobiledevice.
- `usbmux`: establishment and teardown of the USB port forward.
- `wifi`: network device discovery (through the network mux and Bonjour) and the
  Wi-Fi port forward.
- `transport`: picks USB or Wi-Fi once, and hands the session an opaque forward;
  also carries the Wi-Fi pairing code through the handshake.
- `pairing`: remembers the Wi-Fi pairing code per device.
- `protocol`: the frame codec, the handshake, and the capability map.
- `health`: connection state and the capability report.
- `video`, `window`, `input`, `keyboard`, `clipboard`: the interactive session,
  layered on top of the transport.

## Device (iOS, Theos)

The device side comprises three components, each with a single responsibility:

- `ioscpyd`: the root daemon, started by launchd. It owns the listeners, the
  handshake, the capability map, and command routing. It performs no UI work. It
  holds a loopback listener always, and a network listener only while Wi-Fi is
  enabled (`WifiConfig`), which requires a pairing code before serving a peer.
- `ioscpyhook`: the tweak injected into SpringBoard. It performs the privileged
  interactions: touch and key injection, pasteboard access, system actions, and
  orientation tracking.
- `ioscpyctl`: a small root helper for status, diagnostics, and maintenance.
- `IOSCPYPrefs`: the Settings bundle (loaded by PreferenceLoader). Its pane owns the
  Wi-Fi switch and reports daemon/tweak state. It goes through the daemon's control
  socket like any other client, via the shared `DaemonClient`, so it holds no state
  of its own.

All knowledge of a specific jailbreak is confined to `jbcompat`. It resolves the
filesystem prefix and detects the layout and injection framework; every other
component derives its paths and capabilities from it.

## Flow

```text
ioscpy: discover the device, forward localhost:N to device:27183 (USB via iproxy -l,
        or Wi-Fi via iproxy -n against the network mux)
        HELLO and HELLO_ACK (capability map, session token)
        AUTHENTICATE (echo the token), then start the stream, send input, sync clipboard
device: ioscpyd routes commands to ioscpyhook, which injects them.
```

## Transport and protocol

A single TCP connection carries two multiplexed channels, control and video. Over
USB the daemon binds the loopback interface only. Over Wi-Fi it adds a second,
dual-stack listener on `[::]`, and a peer arriving there must present the device's
pairing code in the handshake before the daemon sends anything back. Because that
listener is dual stack, a host can also skip the network mux entirely and connect
straight to the phone's LAN address (`--host`). Either way the host must
also echo the session token before the daemon honors any input. The framing,
message numbers, and the trust model for both listeners are specified under
`protocol/`.
