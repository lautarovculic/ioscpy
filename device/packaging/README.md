# Packaging

The device package is built with Theos. The build runs from `device/` and produces
a single combined `.deb` for the chosen jailbreak layout.

## Building

```bash
# rootful (/), iOS 14+, the default
make package FINALPACKAGE=1

# rootless (/var/jb), for Dopamine and palera1n-rootless, iOS 15+
make package THEOS_PACKAGE_SCHEME=rootless FINALPACKAGE=1

# roothide (random jbroot), iOS 15+
make package THEOS_PACKAGE_SCHEME=roothide FINALPACKAGE=1
```

**Run `make clean` whenever the scheme changes.** The scheme decides the install
prefix and the linked libraries but not the object file names, so a stale
`.theos/obj` from another scheme gets relinked against the wrong prefix.

The finished `.deb` is written to `device/packages/`.

## What goes into the package

The package bundles four components, each built from its own subproject under
`device/`:

- `daemon` (`ioscpyd`): the root daemon that owns the connection, the video
  stream, and command routing.
- `ctl` (`ioscpyctl`): a small root helper for status checks and maintenance.
- `tweak` (`ioscpyhook`): the SpringBoard injection that performs touch, keyboard,
  clipboard, and system actions.
- `prefs` (`IOSCPYPrefs.bundle`): the Settings pane, installed into
  `/Library/PreferenceBundles` with a PreferenceLoader entry in
  `/Library/PreferenceLoader/Preferences/ioscpy.plist`. Built as a Theos bundle; its
  resources (including `Info.plist` and the row icons) live in `prefs/Resources/`,
  which Theos copies into the bundle. `Preferences.framework` is private and has no
  headers in the SDK, so the few selectors the pane uses are declared by hand in
  `prefs/PreferencesHeaders.h` and the bundle links with `-undefined dynamic_lookup`
  against the copy Settings already has loaded.

### Translating the Settings pane

The pane follows the system language through the standard `.lproj` mechanism. Add a
language by copying `prefs/Resources/en.lproj/Localizable.strings` to
`prefs/Resources/<tag>.lproj/` and translating the values; no code changes and no
registration step. Two rules keep this maintainable:

- **Keys are symbolic, never English prose.** `STATUS_LISTENING`, not
  `"Listening for hosts"`. Rewording a label then can't silently orphan the other
  languages.
- **Keys must match across languages.** A missing key falls back to English, then to
  the key itself, so a mistake shows readable English rather than `STATUS_LISTENING`.
  Keep format placeholders (`%@`, `%ld`) identical between languages.

`en.lproj` is the development language and must always ship: it is the fallback.
Theos compiles the `.strings` files to binary plists on its own; edit the UTF-8
sources in `Resources/`, never the built bundle.

The daemon's own diagnostics stay English on purpose. They are what people paste into
issue reports and grep in logs, so the pane quotes them verbatim under a translated
label (`ERROR_DETAIL`) instead of pretending to translate them.

The daemon keeps its Wi-Fi settings and pairing code in
`<prefix>/var/lib/ioscpy/wifi.plist` (mode 0600), created on first use. It is not
part of the package, and it survives an upgrade so a paired host keeps working;
`ioscpyctl wifi off` disables the listener and `ioscpyctl wifi rotate-pair`
invalidates every paired host.

Package metadata (name, version, dependencies, maintainer) lives in
`device/control`. The dependency line accepts either ElleKit or Substrate, so a
single package installs across the common injection setups.

## Install scripts

`device/layout/DEBIAN/postinst` and `prerm` manage the launchd service. On install,
`postinst` detects the active jailbreak prefix, writes the launchd plist for that
prefix, and starts the daemon. On removal, `prerm` stops it and cleans up. Writing
the plist at install time, rather than baking in an absolute path, keeps one
package correct across every layout.

Every path used at runtime goes through `jbroot()` in `device/jbcompat`. Code writes
paths rootful-style and the build decides how they resolve, so there is no runtime
prefix detection to get wrong.

## Variants

| variant  | scheme       | prefix      | architecture     | min iOS | injection            |
|----------|--------------|-------------|------------------|---------|----------------------|
| rootful  | (none)       | `/`         | arm64 + arm64e   | 13.0    | Substrate or ElleKit |
| rootless | `rootless`   | `/var/jb`   | arm64 + arm64e   | 15.0    | ElleKit              |
| roothide | `roothide`   | random      | arm64 + arm64e   | 15.0    | ElleKit              |

Every scheme builds both slices: arm64 for A11 and older devices (and arm64
processes), arm64e for A12 and newer devices, whose arm64e processes (SpringBoard
included) refuse to load an arm64 dylib. Rootful keeps the 13.0 floor on arm64 and
allows 13.0 (old Linux toolchain) or 14.0 (Xcode's arm64e ABI) on arm64e; rootless
and roothide are 15.0 on both.

Those slots appear when the compiler signs the Objective-C class pointers, which
Apple Clang 21 (Swift 6.3, first in Xcode 26.4) does by default on arm64e:
`-fptrauth-objc-class-ro`, `-fptrauth-objc-isa` and
`-fptrauth-objc-interface-sel`. On iOS 14 they crash SpringBoard, so for rootful
builds `device/Makefile` passes the matching `-fno-` flags, probing first because
older clang releases (Xcode 26.0-26.3 / Apple Clang 17, the Linux toolchain) do not
know them and do not sign those pointers anyway. As a fallback, during
`internal-stage` `packaging/patch_arm64e_fixups.py` rewrites any remaining
`__objc_data` auth-rebases into plain rebases and the staged binaries are signed
again with ldid (`ioscpyd` keeps its entitlements); iOS 14's dyld cannot complete
those PAC fixups, and libobjc's `readClass()` crashes on the result — in
SpringBoard, an endless respring loop. When nothing needed patching the staged
binaries and their existing signatures are left untouched. Rootless and roothide
run on iOS 15 and later, where signed metadata loads fine, so their arm64e slices
keep the default signing. The CI device job checks every scheme ships both slices
in all four binaries and the packaged rootful binaries have no auth-rebases left.

A roothide build links `@loader_path/.jbroot/usr/lib/libroothide.dylib`, which
resolves through `/usr/bin/.jbroot -> ../../.jbroot`. A binary copied out of its
install location therefore fails to load; test roothide builds in place.
