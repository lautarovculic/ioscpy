
include $(THEOS)/makefiles/common.mk

BUNDLE_NAME = IOSCPYPrefs
IOSCPYPrefs_BUNDLE_EXTENSION = bundle
IOSCPYPrefs_INSTALL_PATH = /Library/PreferenceBundles

IOSCPYPrefs_FILES = IOSCPYRootListController.mm ../daemon/DaemonClient.mm ../daemon/WifiConfig.mm ../daemon/Protocol.mm ../jbcompat/Detect.mm ../jbcompat/Paths.mm
IOSCPYPrefs_CFLAGS = -fobjc-arc -I../jbcompat -I../daemon -Wno-deprecated-declarations
IOSCPYPrefs_FRAMEWORKS = UIKit
# Preferences.framework isn't in the current SDK (its headers and .tbd are gone, and
# iOS keeps the private frameworks off the public SDK entirely), so don't link it.
#
# That is safe, and it is how preference bundles normally do it: this bundle is
# loaded *into* the Settings app, which already has Preferences.framework mapped and
# PSListController loaded. Leaving the symbols undefined lets them bind to that
# existing copy at load time. Linking a copy of our own would risk two
# PSListController classes in one process.
IOSCPYPrefs_LDFLAGS = -undefined dynamic_lookup

# PreferenceLoader hides a bundle whose MinimumOSVersion is above the running OS, so
# a value baked into Resources/Info.plist has to match the scheme: a rootful build
# runs on iOS 13 while rootless and roothide start at 15. Rewritten into the staged
# copy rather than in the source, so the source stays the single readable template.
include $(THEOS)/makefiles/bundle.mk

# Ordering: the bundle's own staging rule copies Resources/Info.plist into the
# staging dir, so our rewrite has to run after it. `internal-stage::` in a
# different file can be ordered either way; the double-colon rules here run in
# file order, and bundle.mk is included first, so this appends after.
internal-stage::
	@f="$(THEOS_STAGING_DIR)$(IOSCPYPrefs_INSTALL_PATH)/$(BUNDLE_NAME).bundle/Info.plist"; \
	if [ -f "$$f" ]; then \
	    perl -0pi -e 's|(<key>MinimumOSVersion</key>\s*<string>)[^<]*(</string>)|$${1}$(IOSCPY_MIN_IOS)$${2}|' "$$f"; \
	    echo "ioscpy: prefs MinimumOSVersion -> $(IOSCPY_MIN_IOS)"; \
	fi
