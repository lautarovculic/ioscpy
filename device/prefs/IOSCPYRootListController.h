// Settings bundle for ioscpy. Loaded by PreferenceLoader into the Settings app.
//
// Preferences.framework is private, so it is linked with PRIVATE_FRAMEWORKS. The
// selectors this uses are declared by hand in PreferencesHeaders.h, since the SDK
// ships no headers for it.

#import <UIKit/UIKit.h>
#import "PreferencesHeaders.h"
#import "DaemonClient.h"

// Settings > ioscpy. See IOSCPYRootListController.mm for the implementation.
@interface IOSCPYRootListController : PSListController
// Refreshed from the daemon on every appearance; read by the specifier getters.
@property (nonatomic) BOOL wifiEnabled;
@property (nonatomic) BOOL wifiListening;
@property (nonatomic) BOOL daemonReachable;
@property (nonatomic) BOOL tweakConnected;
@property (nonatomic, copy) NSString *pairingCode;
@property (nonatomic, copy) NSString *daemonText;
@property (nonatomic, copy) NSString *deviceText;
@property (nonatomic, copy) NSString *tweakText;
@property (nonatomic, copy) NSString *statusNote;
@end
