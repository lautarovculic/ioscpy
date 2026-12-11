#import "Paths.h"

#import <stdlib.h>
#import <limits.h>
#import <string.h>

// Path handling across jailbreak layouts.
//
// Every layout gets its own build, and the build decides what jbroot() does:
//
//   rootful   jbroot("/var/lib/ioscpy") -> "/var/lib/ioscpy"        (identity)
//   rootless  jbroot("/var/lib/ioscpy") -> "/var/jb/var/lib/ioscpy"
//   roothide  jbroot("/var/lib/ioscpy") -> "<random jbroot>/var/lib/ioscpy"
//
// So callers always write paths rootful-style and never ask which layout they are
// on. That is the whole point: one code path, no runtime branching, no compiling a
// prefix guess into the daemon.
//
// This mirrors how Pusher-rootless resolves paths (`jbroot("/Library/...")`
// everywhere, no prefix arithmetic), which is the convention roothide documents:
// "use jbroot() to convert jbroot-based paths to rootfs-based paths for use by the
// system API".
//
// The `<roothide.h>` header is what makes this portable. Theos ships it and picks
// the implementation from the build:
//
//   THEOS_PACKAGE_SCHEME=roothide  -> the real libroothide, whose jbroot() reads the
//                                     compiled-in __roothideinit_JBROOT
//   anything else                  -> <rootless.h>, whose ROOT_PATH_VAR() prefixes
//                                     THEOS_PACKAGE_INSTALL_PREFIX ("/var/jb") or is
//                                     the identity when that prefix is empty
//
// Do not replace this with a hand-rolled `_NSGetExecutablePath` prefix: that only
// works when the binary happens to live at <prefix>/usr/bin/<tool>, and it has to
// re-implement the layout rules that libroot already owns.
#include <roothide.h>

NSString *IOSPYJBPrefix(void) {
    static NSString *cached = nil;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        // The prefix is jbroot("/") minus its trailing slash. Keeping it as an
        // explicit value (rather than only ever concatenating) is what lets callers
        // display it and lets Detect.mm name the layout.
        NSString *value = IOSPYPath(@"/");
        while (value.length > 1 && [value hasSuffix:@"/"]) {
            value = [value substringToIndex:value.length - 1];
        }
        // jbroot("/") is "/" on a rootful build (empty prefix + absolute path);
        // report that as the empty prefix so callers can concatenate onto it.
        cached = [value isEqualToString:@"/"] ? @"" : value;
    });
    return cached;
}

NSString *IOSPYPath(NSString *relative) {
    if (relative.length == 0) {
        return IOSPYJBPrefix();
    }
    if (![relative hasPrefix:@"/"]) {
        relative = [@"/" stringByAppendingString:relative];
    }
    const char *resolved = jbroot(relative.UTF8String);
    if (resolved && resolved[0]) {
        return [NSString stringWithUTF8String:resolved];
    }
    // jbroot() gives NULL for an empty path and can fail on allocation. Falling back
    // to a plain concatenation keeps the caller running instead of handing it nil;
    // on a rootful build the two are the same answer anyway.
    return [IOSPYJBPrefix() stringByAppendingString:relative];
}

NSString *IOSPYRootfsPath(NSString *path) {
    // The inverse conversion, for handing a bootstrap path to a tool that knows
    // nothing about the jailbreak.
    if (path.length == 0) {
        return path;
    }
    const char *resolved = rootfs(path.UTF8String);
    if (resolved && resolved[0]) {
        return [NSString stringWithUTF8String:resolved];
    }
    return path;
}
