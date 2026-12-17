// Typed client for the daemon's control socket, shared by ioscpyctl and the
// Settings pane so both speak the protocol the same way.
//
// Both callers are ordinary processes on the device talking to a root daemon over
// loopback. That is the same path a USB host takes after usbmuxd forwards it, so
// nothing here needs privileges of its own: the daemon decides, and every request
// goes through the handshake and the session token like any other client.

#import <Foundation/Foundation.h>

#ifdef __cplusplus
extern "C" {
#endif

// What the daemon reports about the Wi-Fi transport and the session state.
@interface IOSPYDaemonStatus : NSObject
@property (nonatomic) BOOL reachable;
@property (nonatomic, copy) NSString *daemonVersion;
@property (nonatomic) NSInteger protocolVersion;
// The persisted switch, read from the same file the daemon uses. This is what the
// Settings toggle reflects, because it is what survives a respring.
@property (nonatomic) BOOL wifiEnabled;
// True when the daemon is actually holding the network listener right now. This
// can lag `wifiEnabled` if the daemon was started while Wi-Fi was off.
@property (nonatomic) BOOL wifiListening;
@property (nonatomic, copy) NSString *pairingCode;
// Whether the SpringBoard tweak is attached, i.e. screen and input will work.
@property (nonatomic) BOOL tweakConnected;
@property (nonatomic, copy) NSString *jailbreakLayout;
@property (nonatomic, copy) NSString *injectionFramework;
@end

// Open the control socket, handshake and authenticate.
//
// Returns a connected fd the caller owns (and must `close()`), or -1 with `error`
// set. Kept separate from the requests below so a caller that needs two round
// trips pays for one handshake.
int IOSPYDaemonConnect(NSString **error);

// Send CAPABILITIES_REQUEST and read the reply. Requires a connected fd from
// IOSPYDaemonConnect. Returns the parsed status, or nil with `error` set.
IOSPYDaemonStatus *IOSPYDaemonReadStatus(int fd, NSString **error);

// Turn the network listener on or off. Returns YES once the daemon confirms.
BOOL IOSPYDaemonSetWifiEnabled(int fd, BOOL enabled, NSString **error);

// Mint a fresh pairing code, invalidating every paired host.
//
// This is local state: the daemon compares against whatever the file says on each
// connection, so rewriting it takes effect immediately, needs no restart, and
// works even while the daemon is down.
NSString *IOSPYDaemonRotatePairingCode(NSString **error);

// Store a caller-chosen pairing code, so it can be typed in rather than read off
// the device. Returns the stored code (normalised to lower case), or nil if the
// daemon rejected it or could not write it. Needs an authenticated session: the
// config file is root-owned and the Settings pane runs as `mobile`.
NSString *IOSPYDaemonSetPairingCode(NSString *code, NSString **error);

// One-shot convenience wrappers that connect, do the work and disconnect.
IOSPYDaemonStatus *IOSPYDaemonFetchStatus(NSString **error);
BOOL IOSPYDaemonApplyWifiEnabled(BOOL enabled, NSString **error);

// Read the live transport state (persisted switch, listener state, pairing code).
// All of it comes from the daemon, because the config file is root-only.
BOOL IOSPYDaemonFetchWifiInfo(BOOL *enabled, BOOL *listening, NSString **pairingCode,
                              NSString **error);

// Human-readable one-liner for the last error the daemon sent on a given fd, used
// to avoid repeating the JSON parsing everywhere.
NSString *IOSPYDaemonErrorText(NSData *payload, NSString *fallback);

#ifdef __cplusplus
}
#endif
