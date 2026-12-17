// Control server. Owns the socket the host connects to, answers the handshake
// with the capability map, and keeps the control channel alive (ping/pong,
// capability refresh).
//
// Two listeners feed it:
//   * 127.0.0.1:PORT  the USB path. usbmuxd forwards a cable session here, so a
//                     loopback peer is already trusted and keeps the plain
//                     handshake.
//   * [::]:PORT       the Wi-Fi path, only while Wi-Fi is enabled (-wifi). The
//                     device's network mux connects over IPv6, which no IPv4
//                     listener can receive. Anyone on the network could reach
//                     this port, so a non-loopback peer must prove it knows the
//                     pairing code before it gets a capability map or a session.

#import <Foundation/Foundation.h>

extern NSString *const IOSPYDaemonVersion;

@interface IOSPYControlServer : NSObject

- (instancetype)initWithPort:(uint16_t)port;

// Bind and listen. Returns NO with *error set on failure. The loopback listener
// is required; the Wi-Fi listener is best effort (a device with Wi-Fi off, or a
// family that won't bind, still comes up over USB).
- (BOOL)startAndReturnError:(NSError **)error;

// Accept connections forever. Blocks the calling thread.
- (void)runLoop;

// Open or close the network listener on a running daemon. Returns NO with
// *error set when opening fails. USB is never affected.
- (BOOL)setWifiListenerEnabled:(BOOL)enabled error:(NSString **)error;

@end
