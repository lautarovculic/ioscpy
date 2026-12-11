THEOS_DEVICE_IP=192.168.0.219
THEOS_DEVICE_PORT=22
# Package scheme. It decides the install prefix, the linked libraries, and the
# architecture:
#
#   (unset)                            rootful  - real root, iOS 13 floor
#   make package THEOS_PACKAGE_SCHEME=rootless    /var/jb, arm64
#   make package THEOS_PACKAGE_SCHEME=roothide    random jbroot, arm64e
#
# These are exactly the schemes Theos ships (vendor/mod/). Anything else is a typo
# and Theos rejects it on its own.
#
# ALWAYS run `make clean` when changing scheme. The scheme is baked into the
# install prefix and the linked libraries, but not into the object file names, so a
# stale `.theos/obj` from another scheme gets relinked against the wrong prefix and
# the result is a package that installs to one layout while expecting another.
# That failure looks like a code bug, which is why it is called out here.
ifeq ($(THEOS_PACKAGE_SCHEME),rootless)
	# Rootless doesn't exist before iOS 15.
	export IOSCPY_MIN_IOS = 15.0
	export ARCHS = arm64
else ifeq ($(THEOS_PACKAGE_SCHEME),roothide)
	export IOSCPY_MIN_IOS = 15.0
	export ARCHS = arm64e
else
	# Rootful is the default and the only layout that reaches iOS 13, which is the
	# reason it is still built: checkra1n on A7-A11.
	export IOSCPY_MIN_IOS = 13.0
	export ARCHS = arm64
endif

export TARGET = iphone:clang:latest:$(IOSCPY_MIN_IOS)

export FINALPACKAGE = 1

include $(THEOS)/makefiles/common.mk

SUBPROJECTS = daemon ctl tweak prefs

include $(THEOS)/makefiles/aggregate.mk
