# Package scheme. It decides the install prefix, the linked libraries, and the iOS
# floor:
#
#   (unset)                            rootful  - real root, iOS 13 floor
#   make package THEOS_PACKAGE_SCHEME=rootless    /var/jb, iOS 15 floor
#   make package THEOS_PACKAGE_SCHEME=roothide    random jbroot, iOS 15 floor
#
# These are exactly the schemes Theos ships (vendor/mod/). Anything else is a typo
# and Theos rejects it on its own.
#
# Every scheme compiles both arm64 and arm64e: arm64 for A11 and older devices (and
# any arm64 process), arm64e for A12 and newer devices, whose arm64e processes
# (SpringBoard among them) refuse to load an arm64 dylib. This is separate from the
# package Architecture, which the scheme still sets.
#
# ALWAYS run `make clean` when changing scheme. The scheme is baked into the
# install prefix and the linked libraries, but not into the object file names, so a
# stale `.theos/obj` from another scheme gets relinked against the wrong prefix and
# the result is a package that installs to one layout while expecting another.
# That failure looks like a code bug, which is why it is called out here.
ifeq ($(THEOS_PACKAGE_SCHEME),rootless)
	# Rootless doesn't exist before iOS 15.
	export IOSCPY_MIN_IOS = 15.0
else ifeq ($(THEOS_PACKAGE_SCHEME),roothide)
	export IOSCPY_MIN_IOS = 15.0
else
	# Rootful is the default and the only layout that reaches iOS 13, which is the
	# reason it is still built: checkra1n on A7-A11.
	export IOSCPY_MIN_IOS = 13.0
endif

export ARCHS = arm64 arm64e

export TARGET = iphone:clang:latest:$(IOSCPY_MIN_IOS)

export FINALPACKAGE = 1

include $(THEOS)/makefiles/common.mk

SUBPROJECTS = daemon ctl tweak prefs

include $(THEOS)/makefiles/aggregate.mk

# Only rootful reaches iOS 14; rootless and roothide start at 15, where dyld
# handles signed Objective-C metadata.
ifeq ($(THEOS_PACKAGE_SCHEME),)
# Apple Clang 21 (Xcode 26.4+, Swift 6.3) enables Objective-C pointer
# authentication by default on arm64e regardless of deployment target. Its signed
# class pointers become arm64e "auth rebase" chained fixups in __objc_data, which
# iOS 14's dyld does not finish; libobjc's readClass() then sees a pointer with
# the PAC bits still in it and SpringBoard respring-loops. Ask the compiler not
# to sign them. The options do not exist in older clang (Xcode 26.3-, the Linux
# toolchain), which also do not sign those pointers by default, so probe for the
# options and only pass them when accepted.
IOSCPY_OBJC_PTRAUTH_OPTOUT := $(shell "$(TARGET_CC)" -target arm64e-apple-ios13.0 -fno-ptrauth-objc-class-ro -fno-ptrauth-objc-isa -fno-ptrauth-objc-interface-sel -x c -fsyntax-only /dev/null >/dev/null 2>&1 && echo "-fno-ptrauth-objc-class-ro -fno-ptrauth-objc-isa -fno-ptrauth-objc-interface-sel")
ifneq ($(strip $(IOSCPY_OBJC_PTRAUTH_OPTOUT)),)
ADDITIONAL_CFLAGS += $(IOSCPY_OBJC_PTRAUTH_OPTOUT)
export ADDITIONAL_CFLAGS
endif

# Fallback for a toolchain whose compiler still emits the signed slots despite
# the opt-out above: rewrite __objc_data auth-rebases to plain rebases and sign
# the staged binaries again, since the code signature covers those bytes. ldid
# keeps the daemon's entitlements. A build that had nothing to patch (the normal
# case now) leaves the staged binaries and their existing signatures untouched.
IOSCPY_ARM64E_FIXUPS = packaging/patch_arm64e_fixups.py
IOSCPY_STAGED_BINARIES = \
	$(THEOS_STAGING_DIR)/usr/bin/ioscpyd \
	$(THEOS_STAGING_DIR)/usr/bin/ioscpyctl \
	$(THEOS_STAGING_DIR)/Library/MobileSubstrate/DynamicLibraries/ioscpyhook.dylib \
	$(THEOS_STAGING_DIR)/Library/PreferenceBundles/IOSCPYPrefs.bundle/IOSCPYPrefs

internal-stage::
	@set -e; \
	for f in $(IOSCPY_STAGED_BINARIES); do \
		[ -f "$$f" ] || { echo "ioscpy: missing staged file: $$f" >&2; exit 1; }; \
	done; \
	status=0; \
	python3 $(IOSCPY_ARM64E_FIXUPS) --status $(IOSCPY_STAGED_BINARIES) || status=$$?; \
	if [ "$$status" -eq 0 ]; then \
		CODESIGN_ALLOCATE="$(TARGET_CODESIGN_ALLOCATE)" $(TARGET_CODESIGN) -Sdaemon/entitlements.plist "$(THEOS_STAGING_DIR)/usr/bin/ioscpyd"; \
		for f in $(filter-out $(THEOS_STAGING_DIR)/usr/bin/ioscpyd,$(IOSCPY_STAGED_BINARIES)); do \
			CODESIGN_ALLOCATE="$(TARGET_CODESIGN_ALLOCATE)" $(TARGET_CODESIGN) -S "$$f"; \
		done; \
	elif [ "$$status" -ne 3 ]; then \
		exit "$$status"; \
	fi
endif
