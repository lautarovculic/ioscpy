#import "ControlServer.h"
#import "Protocol.h"
#import "Detect.h"
#import "Paths.h"
#import "FrameStore.h"
#import "FrameIngest.h"
#import "WifiConfig.h"

#import <sys/socket.h>
#import <sys/time.h>
#import <netinet/in.h>
#import <netinet/tcp.h>
#import <arpa/inet.h>
#import <unistd.h>
#import <errno.h>
#import <poll.h>

NSString *const IOSPYDaemonVersion = @"0.2.0";

// How long the daemon waits for the first message (or any later one) before
// giving up on a connection whose identity it doesn't know yet.
static const int kNetworkHandshakeTimeout = 4;
// How long an established session may sit idle before the connection is dropped.
static const int kSessionTimeout = 30;

@implementation IOSPYControlServer {
    uint16_t _port;
    int _listenFd;      // 127.0.0.1, the USB path (loopback, already trusted)
    int _wifiListenFd;  // [::], the Wi-Fi path (needs pairing)
    int _pairingFailures;
    // "usb" or "wifi" for the session being served. The accept loop is
}

- (instancetype)initWithPort:(uint16_t)port {
    if ((self = [super init])) {
        _port = port;
        _listenFd = -1;
        _wifiListenFd = -1;
        _pairingFailures = 0;
    }
    return self;
}

- (BOOL)startAndReturnError:(NSError **)error {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) {
        return [self failWith:error message:@"socket() failed"];
    }

    int yes = 1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof(yes));

    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_port = htons(_port);
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK); // 127.0.0.1 only, never public

    if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        close(fd);
        return [self failWith:error message:[NSString stringWithFormat:@"bind 127.0.0.1:%u failed (%s)", _port, strerror(errno)]];
    }
    if (listen(fd, 4) != 0) {
        close(fd);
        return [self failWith:error message:@"listen() failed"];
    }

    _listenFd = fd;
    NSLog(@"[ioscpyd] listening on 127.0.0.1:%u (USB)", _port);
    printf("[ioscpyd] listening on 127.0.0.1:%u (USB)\n", _port);
    fflush(stdout);

    // Wi-Fi is opt-in, and a failure here must not take the USB path down with
    // it: a phone with no IPv6 stack still has to work over the cable.
    if (IOSPYWifiEnabled()) {
        NSString *wifiError = nil;
        if ([self startWifiListenerWithError:&wifiError]) {
            NSLog(@"[ioscpyd] listening on [::]:%u (Wi-Fi)", _port);
            printf("[ioscpyd] listening on [::]:%u (Wi-Fi, pairing required)\n", _port);
            fflush(stdout);
        } else {
            NSLog(@"[ioscpyd] Wi-Fi listener unavailable: %@", wifiError);
            fprintf(stderr, "[ioscpyd] Wi-Fi listener unavailable: %s\n", wifiError.UTF8String);
        }
    } else {
        NSLog(@"[ioscpyd] Wi-Fi disabled; USB only");
    }
    return YES;
}

- (BOOL)startWifiListenerWithError:(NSString **)error {
    // The network mux (netmuxd, and Apple's own over Wi-Fi path) reaches device
    // services over IPv6, so the listener has to be an IPv6 socket. It binds the
    // wildcard address because the device's address changes with the network.
    int no = 0;
    int fd = socket(AF_INET6, SOCK_STREAM, 0);
    if (fd < 0) {
        if (error) *error = @"socket(AF_INET6) failed";
        return NO;
    }
    int yes = 1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof(yes));
    // Dual stack on purpose: the same socket then also accepts IPv4, so a host
    // can reach the phone directly at its LAN address with no mux in between.
    // Both address families hit the same pairing-code check below; the code is
    // the gate, not the address family.
    setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &no, sizeof(no));

    struct sockaddr_in6 addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin6_family = AF_INET6;
    addr.sin6_port = htons(_port);
    addr.sin6_addr = in6addr_any;

    if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        if (error) *error = [NSString stringWithFormat:@"bind [::]:%u failed (%s)", _port, strerror(errno)];
        close(fd);
        return NO;
    }
    if (listen(fd, 4) != 0) {
        if (error) *error = @"listen() failed on the Wi-Fi socket";
        close(fd);
        return NO;
    }
    _wifiListenFd = fd;
    return YES;
}

- (void)runLoop {
    // The listener set can change while we run (`wifi on|off` on a live daemon),
    // so poll a short timeout rather than forever: the cost is one wakeup every
    // 250 ms, and it avoids having to wake the thread to re-read the fd set.
    while (1) {
        struct pollfd fds[2];
        nfds_t count = 0;
        @synchronized(self) {
            fds[count].fd = _listenFd;
            fds[count].events = POLLIN;
            fds[count].revents = 0;
            count++;
            if (_wifiListenFd >= 0) {
                fds[count].fd = _wifiListenFd;
                fds[count].events = POLLIN;
                fds[count].revents = 0;
                count++;
            }
        }

        int ready = poll(fds, count, 250);
        if (ready == 0) {
            continue; // idle tick, re-read the listener set
        }
        if (ready < 0) {
            if (errno == EINTR) {
                continue;
            }
            // Something is wrong with the listen set itself. Let launchd
            // relaunch us cleanly rather than spin.
            NSLog(@"[ioscpyd] poll() failed: %s; stopping accept loop", strerror(errno));
            break;
        }

        for (nfds_t i = 0; i < count; i++) {
            if (!(fds[i].revents & POLLIN)) {
                continue;
            }
            int listenFd = fds[i].fd;
            BOOL wifi;
            @synchronized(self) {
                wifi = (listenFd == _wifiListenFd);
            }
            [self acceptOneFrom:listenFd wifi:wifi];
        }
    }
}

- (BOOL)setWifiListenerEnabled:(BOOL)enabled error:(NSString **)error {
    @synchronized(self) {
        if (enabled) {
            if (_wifiListenFd >= 0) {
                return YES; // already open
            }
            return [self startWifiListenerWithError:error];
        }
        if (_wifiListenFd >= 0) {
            close(_wifiListenFd);
            _wifiListenFd = -1;
            NSLog(@"[ioscpyd] Wi-Fi listener closed");
        }
        return YES;
    }
}

- (void)acceptOneFrom:(int)listenFd wifi:(BOOL)wifi {
    struct sockaddr_storage peer;
    socklen_t plen = sizeof(peer);
    int client = accept(listenFd, (struct sockaddr *)&peer, &plen);
    if (client < 0) {
        if (errno == EINTR) {
            return;
        }
        if (errno == EBADF || errno == EINVAL) {
            NSLog(@"[ioscpyd] listen socket invalid (%s); stopping accept loop", strerror(errno));
            return;
        }
        // Transient fd or buffer pressure, back off so we don't spin a core.
        NSLog(@"[ioscpyd] accept() failed: %s", strerror(errno));
        usleep(100 * 1000);
        return;
    }
    int yes = 1;
    setsockopt(client, IPPROTO_TCP, TCP_NODELAY, &yes, sizeof(yes));
    // Don't let a stalled/half-open client wedge the single-threaded loop.
    //
    // A network peer gets a much shorter leash until it has proved it holds the
    // pairing code: the accept loop serves one connection at a time, so a LAN
    // host that connects and says nothing would otherwise hold the USB path for
    // the full timeout just by sitting there. Once the code checks out the
    // timeout is raised to the normal value for the session.
    struct timeval tv = {(time_t)(wifi ? kNetworkHandshakeTimeout : kSessionTimeout), 0};
    setsockopt(client, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    // The send buffer is sized in frames, not in "keep the link busy".
    //
    // Measured on the Wi-Fi path: a 1 MB buffer turned the control channel's ping
    // round trip from 10 ms into 1.7 s. The buffer fills with video before the
    // radio has sent any of it, and every later byte - including a touch event's
    // reply - waits behind that backlog. That queue is the latency: it is not the
    // link being slow, it is the socket holding a second of stale frames. Smaller
    // is strictly better here; when the buffer is full the writer blocks, which is
    // the backpressure that makes the encoder skip frames instead of ageing them.
    int sndbuf = wifi ? 64 * 1024 : 256 * 1024;
    setsockopt(client, SOL_SOCKET, SO_SNDBUF, &sndbuf, sizeof(sndbuf));
#ifdef TCP_NOTSENT_LOWAT
    if (wifi) {
        // Cap the bytes the kernel may hold that it has not put on the wire yet.
        // Without this, the send buffer is a queue of pictures the user is
        // waiting to see; with it, TCP applies backpressure to the writer instead.
        int lowat = 16 * 1024;
        setsockopt(client, IPPROTO_TCP, TCP_NOTSENT_LOWAT, &lowat, sizeof(lowat));
    }
#endif

    // Trust is decided by which listener accepted, never by the peer address: a
    // network mux hands the connection over from the device itself, so a Wi-Fi
    // session can arrive looking like loopback. Only the USB listener is
    // trusted, because reaching it at all requires the cable.
    //
    // Each client gets its own thread so the accept loop goes straight back to
    // waiting. It used to call handleClient inline, which meant a streaming
    // session held the only slot until the host left: the Settings pane could
    // connect (the kernel queues it) but nobody accepted it, so it timed out and
    // reported "the daemon isn't running" while the daemon was in fact busy.
    //
    // The pieces that are genuinely per-session (the write lock, the session
    // token, the streaming flag) are already locals inside handleClient. What is
    // shared is the frame relay, and that is handled by FrameIngest refusing a
    // second owner rather than by serialising every connection here.
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        [self handleClient:client trusted:!wifi];
        close(client);
    });
}

// Pull the pairing code out of a HELLO payload. Nil when the host sent none,
// which is what an older host does and what a network peer must not get away
// with.
- (NSString *)pairingCodeInHello:(NSData *)payload {
    if (payload.length == 0) {
        return nil;
    }
    id object = [NSJSONSerialization JSONObjectWithData:payload options:0 error:nil];
    if (![object isKindOfClass:[NSDictionary class]]) {
        return nil;
    }
    id code = ((NSDictionary *)object)[@"pairing_code"];
    return [code isKindOfClass:[NSString class]] ? code : nil;
}

- (void)handleClient:(int)fd trusted:(BOOL)trusted {
    IOSPYFrameHeader hdr;
    NSData *payload = nil;

    // First frame must be HELLO. Anything else (including a probe that closes
    // right away) just drops the connection.
    if (!IOSPYReadFrame(fd, &hdr, &payload)) {
        return;
    }
    if (hdr.type != IOSPYMsgHello) {
        [self sendError:fd code:@"BAD_HANDSHAKE" message:@"expected HELLO"];
        return;
    }

    if (!trusted) {
        // Consume the code from the HELLO it arrived in, then forget it: the
        // daemon keeps no per-connection copy, and logging never sees it.
        NSString *presented = [self pairingCodeInHello:payload];
        NSString *expected = IOSPYWifiPairingCode();
        if (presented.length == 0 || !IOSPYConstantTimeEqual(presented, expected)) {
            // Reject and move on immediately. Deliberately no sleep or backoff here:
            // this runs on the single accept loop, so anything that stalls it also
            // stalls the USB listener, and a host on the LAN could then wedge the
            // cable path just by retrying bad codes. The 64-bit code is what makes
            // guessing impractical; a delay would only hand an attacker an
            // amplification primitive.
            _pairingFailures++;
            NSLog(@"[ioscpyd] rejected a pairing attempt from the network (total %d)",
                  _pairingFailures);
            [self sendError:fd code:@"PAIRING_REQUIRED" fatal:YES
                    message:@"this iPhone only accepts Wi-Fi connections that present its pairing code"];
            return;
        }
        _pairingFailures = 0;
        NSLog(@"[ioscpyd] Wi-Fi host paired");
        // Verified: this peer is allowed the normal session timeout from here on.
        struct timeval tv = {kSessionTimeout, 0};
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    }

    // Per connection now that sessions run concurrently: this used to be an ivar,
    // which would report whichever session wrote it last.
    NSString *transport = trusted ? @"usb" : @"wifi";
    NSLog(@"[ioscpyd] client connected (%s), sending HELLO_ACK", trusted ? "usb" : "wifi");
    // Serialize every write to this socket: control replies run on this read
    // thread while video frames come from the pump thread.
    NSLock *writeLock = [[NSLock alloc] init];
    // Try to own the frame relay. A second connection (the Settings pane while a
    // stream is running) gets NO and simply serves its own request/response: it
    // never asked for frames, and stealing the socket would black out the session
    // that is actually streaming.
    BOOL ownsRelay = [[IOSPYFrameIngest shared] claimHostFd:fd writeLock:writeLock];
    // Per-connection secret the host must echo before we honor any privileged
    // message. Tied to this socket only, a new connection gets a fresh one.
    NSString *sessionToken = [self randomToken];
    __block BOOL authenticated = NO;
    [writeLock lock];
    [self sendHelloAck:fd token:sessionToken transport:transport];
    [self sendLog:fd
            level:@"info"
          message:[NSString stringWithFormat:@"ioscpyd %@ ready, %@ (%@)", IOSPYDaemonVersion,
                                              IOSPYLayoutName(IOSPYDetectLayout()),
                                              IOSPYInjectionFramework()]];
    [writeLock unlock];

    __block BOOL alive = YES;
    __block BOOL streaming = NO;
    dispatch_semaphore_t pumpDone = NULL;

    BOOL connected = YES;
    while (connected) {
      @autoreleasepool {
        if (!IOSPYReadFrame(fd, &hdr, &payload)) {
            connected = NO;
            continue;
        }
        switch (hdr.type) {
            case IOSPYMsgPing:
                [writeLock lock];
                IOSPYWriteFrame(fd, IOSPYMsgPong, IOSPY_CHANNEL_CONTROL, hdr.seq, nil);
                [writeLock unlock];
                break;
            case IOSPYMsgCapabilitiesRequest:
                [writeLock lock];
                [self sendCapabilities:fd transport:transport];
                [writeLock unlock];
                break;
            case IOSPYMsgAuthenticate: {
                NSString *got = payload.length
                                    ? [[NSString alloc] initWithData:payload
                                                            encoding:NSUTF8StringEncoding]
                                    : @"";
                if (got && [got isEqualToString:sessionToken]) {
                    authenticated = YES;
                    NSLog(@"[ioscpyd] client authenticated");
                } else {
                    // Wrong token: not the host we handed the token to, so drop
                    // it rather than take input from it.
                    [writeLock lock];
                    [self sendError:fd code:@"BAD_TOKEN" fatal:YES
                            message:@"session token mismatch"];
                    [writeLock unlock];
                    connected = NO;
                }
                break;
            }
            case IOSPYMsgStartStream:
                if (!ownsRelay) {
                    // Refuse rather than hijack: the tweak has one stream, and it
                    // belongs to whichever session claimed the relay. This is the
                    // Settings pane or a second host; neither should move it.
                    [writeLock lock];
                    [self sendError:fd code:@"STREAM_BUSY" fatal:NO
                            message:@"another session is already streaming"];
                    [writeLock unlock];
                    break;
                }
                if (!streaming) {
                    // Payload: codec (0/empty = MJPEG, 1 = H.264), then optional
                    // 2-byte big-endian bitrate in kbit/s, 0 meaning default.
                    const uint8_t *bytes = (const uint8_t *)payload.bytes;
                    uint8_t codec = (payload.length >= 1) ? bytes[0] : 0;
                    uint16_t kbps = 0;
                    if (payload.length >= 3) {
                        kbps = (uint16_t)((bytes[1] << 8) | bytes[2]);
                    }
                    BOOL h264 = (codec == IOSPY_VIDEO_CODEC_H264);
                    streaming = YES;
                    [[IOSPYFrameIngest shared] setVideoReliable:h264];
                    [[IOSPYFrameIngest shared] tellTweakStartCodec:codec bitrateKbps:kbps];
                    NSLog(@"[ioscpyd] stream started (codec=%s, %u kbit/s)",
                          h264 ? "h264" : "mjpeg", (unsigned)kbps);
                    if (!h264) {
                        // MJPEG: latest-only pump that drops stale frames under
                        // backpressure so motion stays smooth. H.264 goes out in
                        // order straight from the ingest thread instead.
                        pumpDone = dispatch_semaphore_create(0);
                        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                            uint64_t lastSeq = 0;
                            while (alive && streaming) {
                                // Drain the frame payloads each iteration so memory
                                // doesn't climb on this long-lived block, or jetsam
                                // kills the daemon.
                                @autoreleasepool {
                                    // Blocks until a new frame is ready, or a short
                                    // timeout so we can re-check the run state.
                                    NSData *frame =
                                        [[IOSPYFrameStore shared] payloadNewerThan:&lastSeq];
                                    if (!frame) {
                                        continue;
                                    }
                                    [writeLock lock];
                                    // Non-blocking: if the host is behind, this
                                    // frame is dropped (rc == 0) and the loop grabs
                                    // the newest next, so latency stays about a frame.
                                    int rc = IOSPYTryWriteFrame(fd, IOSPYMsgVideoFrame,
                                                                IOSPY_CHANNEL_VIDEO, lastSeq, frame);
                                    [writeLock unlock];
                                    if (rc < 0) {
                                        break;
                                    }
                                }
                            }
                            dispatch_semaphore_signal(pumpDone);
                        });
                    }
                }
                break;
            case IOSPYMsgStopStream:
                if (streaming) {
                    streaming = NO;
                    [[IOSPYFrameIngest shared] setVideoReliable:NO];
                    [[IOSPYFrameIngest shared] tellTweakStop];
                    NSLog(@"[ioscpyd] stream stopped");
                }
                break;
            case IOSPYMsgWifiMode: {
                // Toggle the network listener without restarting the daemon. This
                // exists because reloading through launchd is unreliable on some
                // jailbreaks, and a transport envelope this small does not need a
                // process restart anyway.
                if (!authenticated) {
                    [writeLock lock];
                    [self sendError:fd code:@"UNAUTHENTICATED" fatal:NO
                            message:@"authenticate before changing the transport"];
                    [writeLock unlock];
                    break;
                }
                BOOL enable = payload.length >= 1 && ((const uint8_t *)payload.bytes)[0] != 0;
                NSString *why = nil;
                BOOL ok = [self setWifiListenerEnabled:enable error:&why];
                if (ok) {
                    BOOL persisted = IOSPYWifiSetEnabled(enable);
                    if (enable) {
                        IOSPYWifiPairingCode(); // make sure one exists
                    }
                    NSMutableString *note = [NSMutableString
                        stringWithFormat:@"Wi-Fi %@", enable ? @"enabled" : @"disabled"];
                    if (!persisted) {
                        // The listener changed but the setting didn't stick, so the
                        // next launch or respring goes back to the old value. Say
                        // so rather than let it silently revert later.
                        [note appendString:@" (not saved; this reverts on restart)"];
                    }
                    [writeLock lock];
                    [self sendLog:fd level:persisted ? @"info" : @"warning" message:note];
                    [writeLock unlock];
                } else {
                    [writeLock lock];
                    [self sendError:fd code:@"WIFI_LISTEN_FAILED" fatal:NO
                            message:why ?: @"couldn't open the network listener"];
                    [writeLock unlock];
                }
                break;
            }
            case IOSPYMsgWifiInfoRequest: {
                // Answer with the transport state and the pairing code. This exists
                // because the Settings pane runs as `mobile` and the config file is
                // 0600 root, so the pane can't read either the switch or the code
                // itself; the daemon is the only process that may.
                if (!authenticated) {
                    [writeLock lock];
                    [self sendError:fd code:@"UNAUTHENTICATED" fatal:NO
                            message:@"authenticate before reading the transport state"];
                    [writeLock unlock];
                    break;
                }
                NSDictionary *info = @{
                    @"wifi_enabled": @(IOSPYWifiEnabled()),
                    @"wifi_listening": @(_wifiListenFd >= 0),
                    @"pairing_code": IOSPYWifiPairingCode() ?: @"",
                };
                NSError *jsonErr = nil;
                NSData *body = [NSJSONSerialization dataWithJSONObject:info options:0 error:&jsonErr];
                [writeLock lock];
                if (body) {
                    IOSPYWriteFrame(fd, IOSPYMsgWifiInfo, IOSPY_CHANNEL_CONTROL, 0, body);
                }
                [writeLock unlock];
                break;
            }
            case IOSPYMsgWifiRotateCode: {
                if (!authenticated) {
                    [writeLock lock];
                    [self sendError:fd code:@"UNAUTHENTICATED" fatal:NO
                            message:@"authenticate before rotating the pairing code"];
                    [writeLock unlock];
                    break;
                }
                // Runs as root, which is what lets the write succeed at all.
                NSString *code = IOSPYWifiRotatePairingCode();
                [writeLock lock];
                if (code) {
                    NSDictionary *info = @{
                        @"wifi_enabled": @(IOSPYWifiEnabled()),
                        @"wifi_listening": @(_wifiListenFd >= 0),
                        @"pairing_code": code,
                    };
                    NSData *body = [NSJSONSerialization dataWithJSONObject:info options:0 error:nil];
                    if (body) {
                        IOSPYWriteFrame(fd, IOSPYMsgWifiInfo, IOSPY_CHANNEL_CONTROL, 0, body);
                    }
                } else {
                    [self sendError:fd code:@"ROTATE_FAILED" fatal:NO
                            message:@"couldn't write the new pairing code"];
                }
                [writeLock unlock];
                break;
            }
            case IOSPYMsgWifiSetCode: {
                if (!authenticated) {
                    [writeLock lock];
                    [self sendError:fd code:@"UNAUTHENTICATED" fatal:NO
                            message:@"authenticate before changing the pairing code"];
                    [writeLock unlock];
                    break;
                }
                // Lets the code be typed in instead of read off the device. Same
                // path as rotate, so the reply is a WIFI_INFO either way and the
                // caller never has to merge two shapes.
                NSString *requested = nil;
                if (payload.length) {
                    NSError *parseErr = nil;
                    id obj = [NSJSONSerialization JSONObjectWithData:payload options:0 error:&parseErr];
                    if ([obj isKindOfClass:[NSDictionary class]]) {
                        id value = ((NSDictionary *)obj)[@"pairing_code"];
                        if ([value isKindOfClass:[NSString class]]) {
                            requested = value;
                        }
                    }
                }
                if (!requested) {
                    [writeLock lock];
                    [self sendError:fd code:@"BAD_REQUEST" fatal:NO
                            message:@"expected {\"pairing_code\": \"<hex>\"}"];
                    [writeLock unlock];
                    break;
                }
                if (!IOSPYWifiPairingCodeIsValid(requested)) {
                    [writeLock lock];
                    [self sendError:fd code:@"BAD_PAIRING_CODE" fatal:NO
                            message:@"a pairing code must be 4-128 characters"];
                    [writeLock unlock];
                    break;
                }
                NSString *stored = IOSPYWifiSetPairingCode(requested);
                [writeLock lock];
                if (stored) {
                    NSDictionary *info = @{
                        @"wifi_enabled": @(IOSPYWifiEnabled()),
                        @"wifi_listening": @(_wifiListenFd >= 0),
                        @"pairing_code": stored,
                    };
                    NSData *body = [NSJSONSerialization dataWithJSONObject:info options:0 error:nil];
                    if (body) {
                        IOSPYWriteFrame(fd, IOSPYMsgWifiInfo, IOSPY_CHANNEL_CONTROL, 0, body);
                    }
                } else {
                    [self sendError:fd code:@"SET_CODE_FAILED" fatal:NO
                            message:@"couldn't write the pairing code"];
                }
                [writeLock unlock];
                break;
            }
            case IOSPYMsgRequestKeyframe:
                // Host wants a fresh keyframe, e.g. it just connected mid-stream.
                [[IOSPYFrameIngest shared] forwardToTweak:hdr.type payload:payload];
                break;
            case IOSPYMsgInputTouch:
            case IOSPYMsgInputKey:
            case IOSPYMsgInputText:
            case IOSPYMsgClipboardSet:
            case IOSPYMsgSystemAction:
            case IOSPYMsgKeyboardMode:
                // Privileged interaction lives in the tweak, so hand it off, but
                // only once the peer has proved it holds this session's token.
                if (!authenticated) {
                    [writeLock lock];
                    [self sendError:fd code:@"UNAUTHENTICATED" fatal:NO
                            message:@"authenticate before sending input"];
                    [writeLock unlock];
                    break;
                }
                [[IOSPYFrameIngest shared] forwardToTweak:hdr.type payload:payload];
                break;
            default:
                break;
        }
      }
    }

    // Client gone: stop the pump and wait for it before closing the socket.
    alive = NO;
    streaming = NO;
    // Only the owner stops the tweak's stream; a session that never claimed the
    // relay must not interrupt the one that did.
    if (ownsRelay) {
        [[IOSPYFrameIngest shared] releaseHostFd:fd];
        [[IOSPYFrameIngest shared] tellTweakStop];
    }
    // Restore the on-screen keyboard in case this session hid it. Covers an
    // abrupt host loss (kill -9, cable pull) where no explicit disable arrives.
    uint8_t keyboardOff = 0;
    [[IOSPYFrameIngest shared] forwardToTweak:IOSPYMsgKeyboardMode
                                      payload:[NSData dataWithBytes:&keyboardOff length:1]];
    if (pumpDone) {
        dispatch_semaphore_wait(pumpDone,
                                dispatch_time(DISPATCH_TIME_NOW, (int64_t)(0.5 * NSEC_PER_SEC)));
    }
    NSLog(@"[ioscpyd] client disconnected");
}

- (NSDictionary *)capabilityMapForTransport:(NSString *)transport {
    NSString *prefix = IOSPYJBPrefix();
    return @{
        @"ios_version": IOSPYSystemVersion(),
        @"device_model": IOSPYDeviceModel(),
        @"jailbreak_layout": IOSPYLayoutName(IOSPYDetectLayout()),
        @"jb_prefix": prefix.length ? prefix : @"/",
        @"injection_framework": IOSPYInjectionFramework(),
        @"daemon_uid": @(getuid()),
        // Backends are live whenever the tweak is attached. H.264 is preferred;
        // if a device can't encode it the tweak streams MJPEG and the host follows
        // the per-frame codec flag, so this stays a safe default.
        @"stream_backends": [[IOSPYFrameIngest shared] tweakConnected] ? @[@"h264", @"mjpeg"] : @[],
        @"input_backends": [[IOSPYFrameIngest shared] tweakConnected] ? @[@"iohid"] : @[],
        @"clipboard": @([[IOSPYFrameIngest shared] tweakConnected]),
        @"keyboard": @([[IOSPYFrameIngest shared] tweakConnected]),
        @"orientation": @NO,
        // 'usb' when the session arrived through usbmuxd, 'wifi' when it came in
        // over the network. The host uses it only for the session report.
        @"transport": transport,
        // Whether this daemon is reachable over the network, so the host can tell
        // the user how to pair instead of guessing from a connection failure.
        // The live listener state, not the persisted setting: the Settings pane
        // shows both and warns when they disagree.
        @"wifi_enabled": @(_wifiListenFd >= 0),
        // Build info, so on-device clients (the Settings pane, ioscpyctl) can show
        // versions without a second round trip.
        @"daemon_version": IOSPYDaemonVersion,
        @"protocol_version": @(IOSPY_PROTOCOL_VERSION),
    };
}

- (void)sendHelloAck:(int)fd token:(NSString *)token transport:(NSString *)transport {
    NSDictionary *ack = @{
        @"daemon_version": IOSPYDaemonVersion,
        @"protocol_version": @(IOSPY_PROTOCOL_VERSION),
        @"session_token": token,
        @"capabilities": [self capabilityMapForTransport:transport],
    };
    [self sendJSON:fd type:IOSPYMsgHelloAck object:ack];
}

- (void)sendCapabilities:(int)fd transport:(NSString *)transport {
    [self sendJSON:fd type:IOSPYMsgCapabilitiesResponse object:[self capabilityMapForTransport:transport]];
}

- (void)sendLog:(int)fd level:(NSString *)level message:(NSString *)message {
    [self sendJSON:fd type:IOSPYMsgLog object:@{@"level": level, @"message": message}];
}

- (void)sendError:(int)fd code:(NSString *)code message:(NSString *)message {
    [self sendError:fd code:code fatal:YES message:message];
}

- (void)sendError:(int)fd code:(NSString *)code fatal:(BOOL)fatal message:(NSString *)message {
    NSDictionary *err = @{
        @"code": code,
        @"component": @"ioscpyd",
        @"fatal": @(fatal),
        @"message": message,
        @"suggestion": @"",
    };
    [self sendJSON:fd type:IOSPYMsgError object:err];
}

- (void)sendJSON:(int)fd type:(IOSPYMessageType)type object:(id)object {
    NSError *jsonErr = nil;
    NSData *body = [NSJSONSerialization dataWithJSONObject:object options:0 error:&jsonErr];
    if (!body) {
        NSLog(@"[ioscpyd] JSON encode failed: %@", jsonErr);
        return;
    }
    IOSPYWriteFrame(fd, type, IOSPY_CHANNEL_CONTROL, 0, body);
}

- (NSString *)randomToken {
    uint8_t bytes[16];
    arc4random_buf(bytes, sizeof(bytes));
    NSMutableString *hex = [NSMutableString stringWithCapacity:sizeof(bytes) * 2];
    for (size_t i = 0; i < sizeof(bytes); i++) {
        [hex appendFormat:@"%02x", bytes[i]];
    }
    return hex;
}

- (BOOL)failWith:(NSError **)error message:(NSString *)message {
    if (error) {
        *error = [NSError errorWithDomain:@"com.ioscpy.daemon"
                                     code:1
                                 userInfo:@{NSLocalizedDescriptionKey: message}];
    }
    return NO;
}

@end
