# Jailbreak compatibility

ioscpy targets iOS 14 and later across the common jailbreak layouts. All layout
specific logic is confined to a single location, `device/jbcompat`, rather than
distributed through the code.

The deployment floor is `IOSCPY_MIN_IOS` in `device/Makefile`, which every
subproject inherits. It is 14.0 because iOS 14 on arm64 is a real, still-used
target: rootful jailbreaks on A11 and older devices (checkra1n, palera1n) run there.
Nothing in the tree calls an API newer than iOS 14 with no fallback:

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
three. `device/Makefile` picks the architecture and the iOS floor per scheme, and
Theos relocates the install path under the active prefix:

| scheme | arch | min iOS | package |
| --- | --- | --- | --- |
| (none) rootful | arm64 + arm64e | 14.0 | `iphoneos-arm` |
| `rootless` | arm64 | 15.0 | `iphoneos-arm64` |
| `roothide` | arm64e | 15.0 | `iphoneos-arm64e` |

Rootful is the default and the only layout that reaches iOS 14, which is why it is
still built.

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
rootless package operate on it unchanged. Rootful runtime remains untested and
requires a palera1n-rootful device; the package builds with the correct paths
(`/usr/bin`, `Library/MobileSubstrate/DynamicLibraries`) and architecture.

Contributions that extend coverage to other iOS versions and jailbreaks are welcome.
See the contribution note under "Tested devices" in the root `README.md`.
