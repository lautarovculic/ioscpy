// Loopback channel the SpringBoard tweak connects to. The tweak pushes captured
// frames in, the daemon pushes start/stop commands out. Capture stays off unless
// a host is actually watching.

#import <Foundation/Foundation.h>

@interface IOSPYFrameIngest : NSObject

+ (instancetype)shared;

// Bind the loopback frame port and start accepting the tweak connection.
- (BOOL)startOnPort:(uint16_t)port;

// Whether a tweak is currently connected and able to stream.
- (BOOL)tweakConnected;

// Tell the tweak to begin capturing with a codec (0 = MJPEG, 1 = H.264) / stop.
/// codec: 0 = MJPEG, 1 = H.264. bitrateKbps: 0 for the tweak's default.
- (void)tellTweakStartCodec:(uint8_t)codec bitrateKbps:(uint16_t)kbps;
- (void)tellTweakStop;

// Choose how incoming video frames reach the host. MJPEG (NO) keeps only the
// latest frame and drops under backpressure. H.264 (YES) forwards every frame in
// order so the inter-frame stream stays intact.
- (void)setVideoReliable:(BOOL)reliable;

// Forward a control frame (e.g. input/system action) to the tweak.
- (void)forwardToTweak:(uint16_t)type payload:(NSData *)payload;

// Register or clear the connected host's control socket so the tweak->host
// direction (e.g. clipboard changes) can be relayed. The write lock is the
// control server's per-connection lock, shared so writes don't interleave with
// the video pump.
// Take ownership of the host socket that receives video and clipboard frames.
// Returns NO when another session already owns it, so a second connection cannot
// steal the relay from the one that is streaming.
- (BOOL)claimHostFd:(int)fd writeLock:(NSLock *)lock;

// Give ownership back, but only if `fd` is still the owner.
- (void)releaseHostFd:(int)fd;

@end
