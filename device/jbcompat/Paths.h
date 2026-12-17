// Filesystem path resolution across jailbreak layouts.
//
// Paths are written rootful-style ("/var/lib/ioscpy") and converted by libroot, so
// one code path covers rootful (prefix ""), rootless ("/var/jb"), and roothide
// (random jbroot directory). See Paths.mm.

#import <Foundation/Foundation.h>

#ifdef __cplusplus
extern "C" {
#endif

// The active jailbreak prefix: "" on rootful, "/var/jb" on rootless, or the random
// jbroot directory on roothide. Used for display and for layout detection; prefer
// IOSPYPath() when building a path.
NSString *IOSPYJBPrefix(void);

// A path inside the jailbreak bootstrap, e.g. IOSPYPath(@"/usr/bin/ioscpyd").
// Written as if on a rootful device; converted for the active layout.
NSString *IOSPYPath(NSString *relative);

// The inverse: a bootstrap path converted back to something the system can use.
// Needed when handing a path to a tool that knows nothing about the jailbreak.
NSString *IOSPYRootfsPath(NSString *path);

#ifdef __cplusplus
}
#endif
