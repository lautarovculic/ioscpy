# Troubleshooting

## `ioscpy --list` reports no devices

The device is not visible to usbmuxd (USB) or to the network mux (Wi-Fi). Verify the
cable, unlock the iPhone, accept the trust prompt, and confirm that `idevice_id -l`
lists the device. A Wi-Fi-only phone shows up when `idevice_id -n` lists it and Wi-Fi
is enabled in ioscpy on the device. If `idevice_id` is not present, install the USB
tools with `brew install libimobiledevice`.

## `--wifi` reports the iPhone isn't reachable over Wi-Fi

Wi-Fi has to be turned on at both ends, and the failure is usually one of these:

- Wi-Fi isn't enabled for ioscpy on the phone. Over SSH, `ioscpyctl wifi on`; it
  prints the pairing code and restarts the daemon with the network listener.
- The phone and the host aren't on the same network, or the phone is asleep with
  Wi-Fi off.
- The phone is listed but the forward fails: on Linux and Windows the network mux is
  missing or not running. usbmuxd only knows about USB, so install `netmuxd`, pair
  the phone with it once over Wi-Fi, and keep it running. `idevice_id -n` should then
  print the UDID; if it prints nothing, discovery can't see the phone.

Run `ioscpy --list`: the phone appears as `[Wi-Fi]` once the network side is up.

If discovery is the problem rather than the phone, skip it entirely and connect
straight to the address:

```bash
ioscpy --host 192.168.1.42 --code <CODE>
```

That path uses no mux and no `iproxy`: the daemon's network listener is dual stack,
so a plain TCP connection to the phone's LAN address is enough.

## The ioscpy row is missing from Settings, or the pane is empty

The pane is a PreferenceLoader bundle. If Settings was open while the package was
installed, force-quit Settings and reopen it so PreferenceLoader rescans. If the row
is still missing, check that both halves are installed:

```bash
ls /var/jb/Library/PreferenceLoader/Preferences/ioscpy.plist
ls /var/jb/Library/PreferenceBundles/IOSCPYPrefs.bundle/Info.plist
```

A missing entry means PreferenceLoader or the package is incomplete; reinstall from
your Sileo or Zebra repo. An empty pane with the row present means the bundle failed
to load, which `idevicesyslog | grep IOSCPY` shows.

## SpringBoard resprings after installing (iOS 14, rootful)

The iPhone resprings in a loop with no crash report. On iOS 14 an arm64e
SpringBoard needs the arm64e slice of the tweak, and Apple Clang 21 (Xcode 26.4+)
signs the Objective-C class pointers in `__objc_data` by default; the linker
encodes them as arm64e auth-rebase chained fixups, which iOS 14's dyld does not
complete, so libobjc crashes in `readClass()` and SpringBoard is relaunched
forever. `device/Makefile` passes `-fno-ptrauth-objc-class-ro -fno-ptrauth-objc-isa
-fno-ptrauth-objc-interface-sel` to a compiler that accepts them, and falls back to
rewriting any remaining slots and re-signing the staged binaries, so use a rootful
`.deb` built from this tree rather than an older build. To check a package from the
tree on the computer before installing it:

```bash
dpkg-deb -x ioscpy-<tag>-ios-rootful.deb /tmp/ioscpy-rootful
python3 device/packaging/patch_arm64e_fixups.py --check \
  /tmp/ioscpy-rootful/usr/bin/ioscpyd \
  /tmp/ioscpy-rootful/usr/bin/ioscpyctl \
  /tmp/ioscpy-rootful/Library/MobileSubstrate/DynamicLibraries/ioscpyhook.dylib \
  /tmp/ioscpy-rootful/Library/PreferenceBundles/IOSCPYPrefs.bundle/IOSCPYPrefs
```

It exits non-zero if any slot remains. See
[`jailbreak-compatibility.md`](jailbreak-compatibility.md#arm64e-on-ios-14) for the
mechanism.

## `PAIRING_REQUIRED` over Wi-Fi

The network listener only answers a peer that presents the phone's pairing code.
Read the current code with `ioscpyctl wifi pair` over SSH, then start ioscpy with
`--code <CODE>`. It is remembered after the first successful connection.

If a code that used to work stops working, it was rotated on the phone
(`ioscpyctl wifi rotate-pair`). ioscpy drops a remembered code the phone rejects, so
the next launch asks again instead of retrying a dead one.

## The device is connected but the daemon does not respond

The USB forward is established, but the daemon returned no reply. Confirm that ioscpy
is installed on the device through a Sileo or Zebra repository, then inspect the
device:

```bash
ioscpyctl status                        # daemon running, tweak loaded
tail /var/jb/var/log/ioscpy/ioscpyd.log
ioscpyctl restart-daemon                # reload the daemon if required
```

The log resides under the active jailbreak prefix; `/var/jb` is the rootless and
roothide location.

## "couldn't set up the USB link to the iPhone"

`iproxy` failed to establish the forward. Confirm that libimobiledevice is installed
(`brew install libimobiledevice`) and that no other process holds the port. ioscpy
selects a free local port automatically, so this condition usually indicates that the
device has disconnected from the USB bus. Reconnect it.

## "couldn't set up the Wi-Fi link to the iPhone"

`iproxy -n` failed to establish the network forward. ioscpy prints whatever the
forwarder said, which is usually `Connection refused`: the network mux could not see
the device. Check `idevice_id -n`, confirm the phone is unlocked and on the same
network, and confirm Wi-Fi is enabled for ioscpy on the device.

## The screen renders but input has no effect

The daemon and the video stream can operate while injection is unavailable; this path
is designed to degrade rather than fail. Respring the device (or reinstall ioscpy from
Sileo), confirm that the injection framework matches the installed package, and review
`ioscpyctl status`, which reports the tweak state. After a respring, a single physical
tap on the screen is required before injected touches are accepted.

## The host and device report different versions

A version mismatch is resolved by updating both sides: `brew upgrade ioscpy` on the
Mac, and an update of ioscpy from the Sileo or Zebra repository on the device.

## Reading the capability map

```bash
ioscpyctl capabilities    # on the device
ioscpy --debug            # from the Mac
```

Both report the layout, prefix, injection framework, and the backends that are live.
