# ioscpy

## ToDo
- [ ] https://github.com/lautarovculic/ioscpy/issues/7
- [ ] Research: Providing support for Windows with a GUI as well, installer (Reserved, Author will implement this fully)
- [ ] Add a notification on the device that `ioscpy` is running (Reserved, Author will implement this fully)
- [x] Make `ioscpy` wireless over Wi-Fi (USB still the default)
- [ ] Custom Buttons Actions (Macros) (In phases, concept coming soon)

A macOS, Linux, and Windows CLI that mirrors and controls a jailbroken iPhone over
USB, or over Wi-Fi with no cable attached.

With one device attached, that is all you need. It connects on its own.

<p align="center">
  <img src="docs/assets/ioscpy-demo.gif" width="720" alt="ioscpy demo">
</p>

## Install

There are two sides. The Mac app runs the mirror, the iPhone package lets the
phone be controlled. Install both.

On the Mac, with Homebrew:

```bash
brew tap lautarovculic/ioscpy   # the Mac app
brew trust lautarovculic/ioscpy
brew install ioscpy
ioscpy --version
```

On the jailbroken iPhone, add this repository in Sileo or Zebra, then install
ioscpy from it and respring:

```text
https://lautarovculic.github.io/ioscpy-repo/
```

The repository carries both rootless and rootful builds, and the package manager
picks the one that matches the jailbreak.

```bash
ioscpy --device <UDID>   # pick a device when several are attached
ioscpy --list            # list devices on USB and on the network
ioscpy --wifi            # connect over Wi-Fi instead of the cable
ioscpy --host <ADDR>     # Wi-Fi, to a specific address (implies --wifi)
ioscpy --code <CODE>     # Wi-Fi pairing code, needed once per device
ioscpy --no-keyboard     # hide the on-screen keyboard, type from the Mac
ioscpy --mjpeg           # force MJPEG video instead of the default H.264
ioscpy --record out.mp4  # record the mirrored screen while mirroring (video only)
ioscpy --debug           # full diagnostics
ioscpy --version
```

## Wi-Fi

The cable is still the default. Wi-Fi is opt-in on both sides, because enabling it
on the phone means the daemon listens on the network, and that is not something to
turn on for someone who never asked.

On the phone, in **Settings → ioscpy** (installed with the package):

- **Enable Wi-Fi** turns the daemon's network listener on or off.
- **Pairing code** is what a host has to present; **New pairing code** rotates it,
  which unpairs every host.

The same switch is available over SSH if you prefer a shell:

```bash
ioscpyctl wifi on       # listen for Wi-Fi hosts, prints the pairing code
ioscpyctl wifi pair     # print the code again
ioscpyctl wifi off      # back to USB only
ioscpyctl wifi rotate-pair
```

The Settings pane talks to the daemon over loopback with the same handshake a host
uses, so it needs no privileges and keeps no second copy of the state: what it
shows is what the daemon is doing. Its Connection section reports the daemon
version, the jailbreak layout, and whether the tweak is loaded, which is usually
the fastest way to see why a session isn't working.

The pane is localized (English, Simplified Chinese) and follows the system language.
The command line stays English on purpose: its output is what people paste into bug
reports and grep in logs.

On the Mac, with no cable attached:

```bash
ioscpy --list                       # the phone now shows up as [Wi-Fi]
ioscpy --wifi                       # find it and connect
ioscpy --wifi --code 6aa852ca29fec599   # first time: present the code
ioscpy --host 192.168.1.42          # skip discovery, go straight to an address
```

The pairing code is asked for once and then remembered per UDID
(`~/Library/Application Support/ioscpy/pairings.json`, mode 0600; on Linux
`$XDG_CONFIG_HOME/ioscpy`, on Windows `%APPDATA%\ioscpy`). Rotating it on the phone
(`ioscpyctl wifi rotate-pair`) invalidates the saved one, and ioscpy notices and
drops it so the next launch asks again.

How it works, and why the code exists:

- The daemon keeps its USB listener on `127.0.0.1` and adds a second one on `[::]`
  only while Wi-Fi is enabled. The network mux reaches device services over IPv6,
  so that second socket is what makes the phone reachable without a cable.
- Anything arriving on the USB listener is trusted: reaching it requires a cable.
  Anything arriving on the network listener must present the code in its `HELLO`,
  before the daemon sends a capability map, accepts input, or streams a frame. The
  session token that already guarded input is still there, on top of this.
- Video and input over Wi-Fi are the same wire protocol as over USB: a Wi-Fi
  session runs H.264 at the same frame size and rate, and touch, keys, clipboard,
  and system actions all work.

What you need for Wi-Fi:

- The phone unlocked, on the same network as the host, with Wi-Fi on for ioscpy.
- On the host, either a network mux or `--host`:

  - **`--host ADDR` needs nothing at all.** The daemon's network listener is dual
    stack, so a plain TCP connection to the phone's LAN address works: no usbmuxd,
    no netmuxd, no `iproxy`. This is the simplest path on a machine without iOS
    tooling, and the only one on Windows without extra setup.
  - **Discovery (`--wifi` with no `--host`)** goes through a network mux. On macOS
    that is usbmuxd, already there from libimobiledevice. On Linux and Windows
    usbmuxd only knows about USB, so install
    [netmuxd](https://github.com/jkcoxson/netmuxd), pair the phone with it once over
    Wi-Fi, and keep it running.

```bash
ioscpy --host 192.168.1.42                # direct, no mux
ioscpy --host 192.168.1.42 --code 6aa8... # direct, first time
ioscpy --wifi                             # through the mux, by UDID
```

If the connection fails, run with `--debug`: it prints which transport was chosen
and the local port that was forwarded, and the daemon logs `client connected
(wifi)` or the reason it refused on the phone
(`/var/jb/var/log/ioscpy/ioscpyd.log`).

## Recording

`--record PATH` writes what is on the mirrored screen to an MP4 while the session
runs. The H.264 stream the phone already sends is muxed straight into the file, so
nothing is re-encoded and recording costs a buffered write per frame; the window
stays as responsive as it was. The stream carries no audio, so recordings are
silent. A reconnect starts a new file (`out-2.mp4`, `out-3.mp4`, …) instead of
overwriting the one the dropped session wrote.

The track starts at the first keyframe after the session starts, and the file is
finalized when the window closes. Recording follows the stream's own orientation,
so a session captured with the phone held in landscape is stored rotated;
QuickTime's rotate, or one `ffmpeg -display_rotation 90 -i out.mp4 -c copy` pass,
fixes that up without re-encoding either.

## Linux

There is no prebuilt for Linux yet. Build the host from source. The device
package is the same as on macOS, installed from the Sileo/Zebra repo above.

Clone this repo, then run the installer:

```bash
./install.sh
```

`--yes` skips the confirmation prompts. `--prefix DIR` installs to `DIR` instead of `/usr/local` and omits `sudo` when the directory is under `$HOME`. `--uninstall` removes the installed binary.

### Manual install

Prereqs on Debian/Ubuntu:

```bash
sudo apt install build-essential pkg-config nasm \
                 libimobiledevice-utils usbmuxd \
                 libxkbcommon-dev libwayland-dev \
                 libxcb1-dev libxkbcommon-x11-dev
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Make sure `usbmuxd` is running so the device shows up:

```bash
sudo systemctl enable --now usbmuxd
idevice_id -l   # should print the UDID with the phone attached
```

Build the host as your user, then install:

```bash
make host-release
sudo make install-host    # installs to /usr/local/bin/ioscpy
ioscpy --version
```

## For Arch Linux

`./install.sh` also works on Arch Linux.

```bash
sudo pacman -S --needed \
  base-devel pkgconf nasm \
  libimobiledevice usbmuxd \
  libxkbcommon wayland libxcb libxkbcommon-x11 \
  rustup curl git
```

```bash
rustup default stable
```

Enable the service

```bash
sudo systemctl enable --now usbmuxd.service
```

Check if device is connected

```bash
idevice_id -l
```

Then run the binary

```bash
cd host/target/release && chmod +x ioscpy
```

```bash
./ioscpy
```

The build step stays as your user so a rustup-installed `cargo` is found.
`install-host` is a separate target that just copies the built binary, so it
runs fine under `sudo` without needing `cargo` on root's PATH. For a no-sudo
install in your home, use `make install-host PREFIX=$HOME/.local` and make
sure `$HOME/.local/bin` is on your `PATH`.

H.264 decoding works on Linux through the `openh264` software decoder. Pass
`--mjpeg` if you prefer the MJPEG path.

On Wayland compositors that refuse server-side decorations (GNOME/mutter),
ioscpy automatically falls back to X11/XWayland so the window gets a normal
titlebar. Pass `--wayland` to stay on native Wayland instead.

## Windows

There is no prebuilt for Windows yet. Build the host from source. The device package is the same as on macOS and Linux, installed from the Sileo/Zebra repo.

ioscpy on Windows reuses the USB tooling an iOS setup already has, and does **not** replace any driver, so Frida, objection, grapefruit, ideviceinfo, iTunes, and any other usbmux tool keep working while it runs.

### 1. USB stack

- **Apple Mobile Device Support**: installed with iTunes from apple.com (get the
  Apple-website build, not the Microsoft Store one), or the standalone AMDS
  package. This provides the USB driver and usbmuxd. iTunes must see the phone.
- **libimobiledevice-win32**: provides `iproxy.exe`, `idevice_id.exe`,
  `ideviceinfo.exe`. Install with [Scoop](https://scoop.sh):

      scoop install libimobiledevice

  or with MSYS2:

      pacman -S mingw-w64-x86_64-libimobiledevice

  Make sure the three `.exe` files are on your `PATH` (or drop them next to
  `ioscpy.exe`). Check with `idevice_id -l`, which should print your device UDID.

### 2. Build toolchain

- **Rust** with the MSVC toolchain: install from [rustup.rs](https://rustup.rs).
- **Visual Studio Build Tools** with the C++ workload (the `openh264` decoder
  compiles a small C library through `cc`).
- **nasm** on `PATH`: `openh264`'s assembler (`scoop install nasm`).

### 3. Build and run

    git clone https://github.com/lautarovculic/ioscpy
    cd ioscpy
    cargo build --release --manifest-path host/Cargo.toml
    .\host\target\release\ioscpy.exe --list      # confirms the device is seen
    .\host\target\release\ioscpy.exe             # opens the mirror window

Pass `--mjpeg` if you prefer the MJPEG path over H.264. If `openh264` fails to
build, confirm `nasm` is on `PATH`.

## First touch

> After a respring or a fresh connection, give the phone one physical tap on its
> screen before driving it from the host. iOS only trusts touch events that come
> from the real digitizer, so that first real tap is what lets the injected ones
> through. You do it once, then the host takes over.

## Controls

- Mouse: click to tap, click and drag to swipe.
- Typing: keystrokes go to the focused field, in any Mac keyboard layout. Accents
  and emoji go through the clipboard.
- Esc: go back.
- Cmd+J, Cmd+L, Cmd+T, Cmd+R: Home, Lock, App Switcher, Rotate.
- Cmd+A, Cmd+C, Cmd+V, Cmd+X, Cmd+Z: Select All, Copy, Paste, Cut, Undo. The
  clipboard syncs both ways, so Cmd+C on the phone reaches the Mac.
- Enter, Backspace, Tab, arrows: the matching editing keys.

On Linux and Windows, use **Ctrl** in place of Cmd for these shortcuts (Ctrl+C,
Ctrl+V, and so on); the clipboard still syncs both ways.

Rotating the phone rotates and resizes the mirror.

## Tested on

Hosts:
- Debian, KDE/Wayland
- Ubuntu 26.04, GNOME/Wayland
- Arch Linux, BSPWM
- Windows 11 x64

Devices:

| layout | device | iOS | injection |
| --- | --- | --- | --- |
| roothide | iPhone11,2 | 15.5 | ElleKit |
| roothide | iPhone10,4 | 16.7.12 | ElleKit |
| roothide | iPhone10,3 | 16.7.10 | ElleKit |
| roothide | iPhone14 | 16.3 | ------- |
| rootless | iPhone13 | 15.5 | ElleKit |
| rootful | iPhone12,8 | 14.7 | Substitute |

The deployment floor is per scheme: **iOS 13** for rootful and **iOS 15** for
rootless and roothide. Every scheme builds both arm64 and arm64e slices: arm64 for
A11 and older devices, arm64e for A12 and newer devices, whose arm64e processes
(SpringBoard included) refuse to load an arm64 dylib. Nothing in the tree calls an
API newer than iOS 13 without a runtime fallback; the
two features that need a newer OS stay off below it: the blocking cross-app paste
prompt (iOS 16+) and hardware-keyboard software-keyboard suppression (iOS 16+).

ioscpy is developed and tested on the devices above. Coverage by layout is still
incomplete for every iOS version:

| layout   | status                                          |
|----------|-------------------------------------------------|
| rootless | builds; runs on the roothide unit via `/var/jb` |
| roothide | working (rootless `.deb` via `/var/jb`)         |
| rootful  | working on iOS 14.7 (iPhone SE 2, Taurine)        |

If you run ioscpy on a different iPhone, iOS version, or jailbreak, please help fill
this in. Rootful on iOS 13 still needs testing.

- If it works, add a row with your device, iOS version, layout, and injection
  framework, and open a pull request.
- If it fails, open an issue with enough detail to fix it:
  - iPhone model and iOS version
  - jailbreak and layout (Dopamine, palera1n rootless or rootful, roothide)
  - injection framework (ElleKit, Substitute, Substrate)
  - the output of `ioscpy --debug`
  - what broke (screen, touch, keyboard, clipboard, install, and so on)

## Layout

```text
host/       Rust host CLI (macOS, Linux, and Windows)
device/     iOS package (Theos): daemon, ctl, tweak, jbcompat, packaging
protocol/   wire format docs, kept in lockstep with the code
scripts/    device deploy, respring, log, and diagnostics helpers
docs/       architecture, jailbreak compatibility, troubleshooting, release
```

## Building

```bash
make host-release        # macOS host binary
make device-rootless     # rootless .deb (Dopamine, palera1n-rootless, /var/jb)
make device-rootful      # rootful .deb (palera1n-rootful, /)
make release             # host plus both device variants
```

Requires Rust, Theos (`$THEOS`), libimobiledevice (`idevice_id`, `iproxy`), `ldid`,
and `dpkg-deb`.

## Scope

ioscpy is for controlling your own jailbroken iPhone from your Mac, Linux (Debian,
Ubuntu, Arch) or Windows machine: over the USB cable, or over Wi-Fi once you turn
that on at both ends.

For Linux hosts, same external requirement as macOS: libimobiledevice tools (`iproxy`,
  `idevice_id`, `ideviceinfo`) and `usbmuxd`. Add `netmuxd` for Wi-Fi.

It now runs on Windows too, reusing the standard iOS USB tools without replacing
any driver. It is still **ONLY** jailbroken iPhones.
