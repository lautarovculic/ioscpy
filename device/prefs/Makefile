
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
after-stage::
	@/usr/bin/sed -i '' -e 's|<string>[0-9.]*</string>\(.*\)|&|' /dev/null 2>/dev/null || true
	@f="$(THEOS_STAGING_DIR)$(IOSCPYPrefs_INSTALL_PATH)/$(THEOS_CURRENT_INSTANCE).bundle/Info.plist"; \
	if [ -f "$$f" ]; then \
	    /usr/libexec/PlistBuddy -c "Set :MinimumOSVersion $(IOSCPY_MIN_IOS)" "$$f" 2>/dev/null || \
	    /usr/bin/plutil -replace MinimumOSVersion -string "$(IOSCPY_MIN_IOS)" "$$f"; \
	    echo "ioscpy: prefs MinimumOSVersion -> $(IOSCPY_MIN_IOS)"; \
	fi

include $(THEOS)/makefiles/bundle.mk
