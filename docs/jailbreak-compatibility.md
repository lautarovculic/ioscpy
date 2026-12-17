# Jailbreak compatibility

ioscpy targets iOS 13 and later on rootful jailbreaks, and iOS 15 and later on
rootless and roothide. All layout specific logic is confined to a single
location, `device/jbcompat`, rather than distributed through the code.

The deployment floor is `IOSCPY_MIN_IOS` in `device/Makefile`, which every
subproject inherits. Rootful keeps an iOS 13 floor for checkra1n and palera1n on
A7-A11; rootless and roothide target iOS 15, the first release they exist for.
Every scheme builds both arm64 and arm64e slices: arm64 for A11 and older devices
(and arm64 processes), arm64e for A12 and newer devices, whose arm64e processes
refuse to load an arm64 dylib. Nothing in the tree calls an API newer than iOS 13
with no fallback:

- The Settings pane uses `PSListController` and `PSSwitchCell` from
  Preferences.framework, both predating iOS 14, and `UIAlertController`.
- Screen capture goes through `CARenderServerRenderDisplay` and `IOSurface`, resolved
  with `dlsym` rather than linked.
- Touch injection uses the IOKit digitizer SPI
  (`IOHIDEventCreateDigitizerEvent`), present since iOS 11.
- The two behaviors that do need a newer OS are gated at runtime: suppressing the
  blocking cross-app paste prompt is iOS 16+, and the hardware-keyboard software
  keyboard suppression is iOS 16+. Both check `operatingSystemVersion` and stay inert
  below it, so they degrade to "the prompt appears" / "the keyboard stays visible"
  rather than failing.

## Path resolution

All paths go through `jbroot()` from `<roothide.h>`, which Theos ships. Code writes
paths the way they look on a rootful device (`"/var/lib/ioscpy/wifi.plist"`) and
`jbroot()` converts them for whatever layout the build targets:

| build | `jbroot("/var/lib/ioscpy")` |
| --- | --- |
| rootful (no scheme) | `/var/lib/ioscpy` (identity) |
| `THEOS_PACKAGE_SCHEME=rootless` | `/var/jb/var/lib/ioscpy` |
| `THEOS_PACKAGE_SCHEME=roothide` | `<random jbroot>/var/lib/ioscpy` |

There is no runtime prefix detection and nothing is guarded by a layout check: the
layout is decided at build time, so `jbroot()` is the only thing that needs to know
about it. `IOSPYRootfsPath()` is the inverse, for handing a bootstrap path to a tool
that knows nothing about the jailbreak.

On a roothide build the binary links
`@loader_path/.jbroot/usr/lib/libroothide.dylib`. That resolves through
`/usr/bin/.jbroot -> ../../.jbroot`, so **a binary copied out of its install location
fails to load**. Test roothide builds in place, under `<jbroot>/usr/bin/`, or you will
get a false negative that looks like a missing library.

## arm64e on iOS 14

Every package ships both slices: arm64 for A11 and older devices (and any arm64
process), arm64e for A12 and newer devices, whose SpringBoard runs as an arm64e
process and refuses to load an arm64 dylib (`arm64 dylibs cannot be loaded into
arm64e processes`). Rootful sets the 13.0 floor; its arm64 slice is 13.0 and its
arm64e slice is 13.0 with the Linux toolchain or 14.0 with Xcode's newer arm64e
ABI. Rootless and roothide are 15.0 on both slices.

Rootful's arm64e slices also need a repair for iOS 14. The trigger on the compiler side
is Apple Clang 21, first shipped with Xcode 26.4 (Swift 6.3, 24 March 2026): on
arm64e it enables the Objective-C pointer-authentication flags
(`-fptrauth-objc-class-ro`, `-fptrauth-objc-isa`, `-fptrauth-objc-interface-sel`)
by default, regardless of deployment target. Upstream Clang 21.1.0 has the same
defaults (PR #153722, merged 20 August 2025); Xcode 26.0-26.3 (Swift 6.2.x, Apple
Clang 17) and the older clang in the Linux toolchain do not pass them, so their
arm64e output carries no signed Objective-C pointers. Chained fixups themselves
are older: ld64 enabled them by default in Xcode 13.3 for deployment targets at
least iOS 13.4, and the new `ld_prime` shipped in Xcode 15 (ld-1015.7) and is
ld-1115 in Xcode 16. The linker formats the signed pointers as arm64e
`auth_rebase` chained fixups in `__objc_data` (`isa` and the `class_ro_t *`
behind `class->data()`).

iOS 14's dyld does not leave those slots in the form libobjc expects:
`readClass()` then dereferences a pointer whose PAC diversity and key bits are
still in place, the process crashes, and in SpringBoard that becomes an endless
respring loop rather than a missing-library error.

`device/Makefile` disables the Objective-C signing at the compiler
(`-fno-ptrauth-objc-class-ro -fno-ptrauth-objc-isa -fno-ptrauth-objc-interface-sel`)
for rootful builds, probing first because older clang releases do not know the
options (and do not sign those pointers anyway). As a fallback,
`device/packaging/patch_arm64e_fixups.py` rewrites any remaining `__objc_data`
auth-rebases to ordinary rebases during `internal-stage`, and `device/Makefile`
signs the patched binaries again with ldid (keeping `ioscpyd`'s entitlements),
because the code signature covers the changed bytes. Rootless and roothide start
at iOS 15, where signed metadata loads fine, so their arm64e slices are left
alone. The CI device job checks that the shipped rootful binaries carry no
`__objc_data` auth-rebases.

Only rootful's arm64e slices are touched; arm64 never used PAC fixups.

## Detected at runtime

- Injection framework: ElleKit, Substitute, or Substrate. ElleKit provides a
  Substrate compatible shim, so it is checked first in order to report the framework
  that is actually in control.
- Device facts: the model and the OS version, reported in the capability map.

The layout is reported too, derived from the resolved prefix (`""` rootful,
`"/var/jb"` rootless, anything else roothide). It is informational: nothing branches
on it.

## Capability negotiation

During the handshake the daemon transmits a capability map that describes the
injection framework, the available stream and input backends, and the features that
are live (clipboard, keyboard, orientation), plus the resolved prefix for display.
The host selects backends from this map and assumes no capability that is not
advertised.

## Packaging

A separate package variant is published per layout, rather than a single package that
rewrites itself at install time. One `device/control` and `device/layout` drive all
three. `device/Makefile` picks the iOS floor and package architecture per scheme (all
three compile both arm64 and arm64e slices), and Theos relocates the install path
under the active prefix:

| scheme | arch | min iOS | package |
| --- | --- | --- | --- |
| (none) rootful | arm64 + arm64e | 13.0 | `iphoneos-arm` |
| `rootless` | arm64 + arm64e | 15.0 | `iphoneos-arm64` |
| `roothide` | arm64 + arm64e | 15.0 | `iphoneos-arm64e` |

Rootful is the default and the only layout that reaches iOS 13 and 14.
All schemes build both arm64 and arm64e so they load on A11-and-older devices and
in A12-and-newer arm64e processes; rootful's arm64e slice is also what injects
into SpringBoard on iOS 14.

Always run `make clean` when changing scheme: the scheme changes the install prefix
and the linked libraries but not the object file names, so a stale `.theos/obj` from
another scheme gets relinked against the wrong prefix.

`postinst` re-derives the prefix at install time to generate the launchd plist,
testing the real root first (`/usr/bin/ioscpyd`, a rootful install), then a `jbroot`
probe and `JBROOT` for roothide, then `/var/jb` for rootless. That order matters on
rootful: a device that once had a rootless bootstrap can still have `/var/jb` sitting
there, and probing it first would point the launchd job at a stale binary.

The roothide variant (`make package THEOS_PACKAGE_SCHEME=roothide`) requires the
roothide Theos fork, which rewrites the dyld install names to the
`@loader_path/.jbroot/...` form. Without that fork the build falls back to a rootful
package. A rootless `.deb` still installs and runs on a roothide device that retains
the `/var/jb` symlink, as the test unit does.

## Tested devices

The tested devices table is maintained in the root `README.md`, where contributors
may add their results. The test unit, on which `/var/jb` points to
`/private/preboot/.../jb-XXXX/procursus`, is roothide, and the same host binary and
rootless package operate on it unchanged. Rootful has been exercised on an
iPhone SE 2 (iPhone12,8) running iOS 14.7 with Taurine.

Contributions that extend coverage to other iOS versions and jailbreaks are welcome.
See the contribution note under "Tested devices" in the root `README.md`.
