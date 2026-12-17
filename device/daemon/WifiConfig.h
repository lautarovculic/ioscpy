// Wi-Fi transport settings, persisted next to the daemon under the active
// jailbreak prefix (/etc/ioscpy/wifi.plist).
//
// Two facts live here: whether the daemon should listen on the network at all,
// and the pairing code a host must prove it knows before the daemon will answer
// it. USB sessions never touch either: a loopback peer keeps the old behavior.

#import <Foundation/Foundation.h>

#ifdef __cplusplus
extern "C" {
#endif

// Path of the settings file, under the active jailbreak prefix.
NSString *IOSPYWifiConfigPath(void);

// YES when the daemon should accept connections from the network.
BOOL IOSPYWifiEnabled(void);

// Turn the network listener on or off. Does not reload the daemon; the caller
// restarts it so the new bind takes effect.
BOOL IOSPYWifiSetEnabled(BOOL enabled);

// The pairing code, generating and persisting one on first use. 16 hex chars
// (64 bits), so a LAN peer cannot guess it. Empty only if the file could not be
// written.
NSString *IOSPYWifiPairingCode(void);

// Replace the pairing code with a fresh random one, invalidating every host that
// was paired before. Returns the new code, or nil on failure.
NSString *IOSPYWifiRotatePairingCode(void);

// Set the pairing code to a caller-supplied value, so it can be typed in rather
// than read off the device. Accepts any text of 4-128 characters, trimmed;
// returns the stored code, or nil if the input was rejected or the file could not
// be written.
//
// No character restriction: the code is compared as a string, so hex bought
// nothing. The floor of 4 is not a security guarantee, it just refuses the
// obviously guessable. The code travels in a plaintext HELLO, so it is a
// convenience gate, not encryption.
NSString *IOSPYWifiSetPairingCode(NSString *code);

// YES if `code` is acceptable to IOSPYWifiSetPairingCode. Exposed so the caller
// can explain a rejection instead of just failing.
BOOL IOSPYWifiPairingCodeIsValid(NSString *code);

// Constant-time comparison, so a wrong code cannot be found a byte at a time.
BOOL IOSPYConstantTimeEqual(NSString *a, NSString *b);

#ifdef __cplusplus
}
#endif
